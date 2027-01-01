//! Caches of results that layout asks for again in every pass.
//!
//! A document gets many full layout passes over the same text. Three results
//! stay cached in the [`FontContext`](crate::FontContext):
//!
//! - **shaped text** ([`ShapeKey`]), keyed by its content;
//! - **the fonts of a query** ([`QueryEntry`]): the result of
//!   [`select`](crate::FontContext::select) and the family fonts that
//!   itemization tries;
//! - **font metrics** (a plain map in `FontContext`).
//!
//! Every cache has a bound in bytes (metrics: in entries). The first two use
//! [`Bounded`]: entries leave one at a time, in the order in which they
//! came, and an entry that was used since its last turn gets another turn
//! (the "clock" or "second chance" rule). So the entries that the recent
//! passes used stay, and the memory of an entry is free for the next one at
//! once. (Two generations, each freed as a whole, left the allocator with
//! about 250 MiB of free pages on a page with more text than the cache.)
//!
//! # Why the shape key is complete
//!
//! The result of [`shape`](crate::FontContext::shape) depends on:
//!
//! - the [`FontId`]: a font (face, synthesis, variation values) that never
//!   changes its meaning, with one exception: unloading a web font face
//!   turns its fonts into placeholder fonts (`unload_face`), which clears
//!   this cache. A face that loads later gets a new `FontId`.
//! - the size, as given (`size-adjust` belongs to the font);
//! - the text, the direction, `bidi_override`, the language and the
//!   features (the features of an `@font-face` rule belong to the font; a
//!   change of a script face's descriptors unloads it);
//! - of the context, the last five characters before the text and the first
//!   five after it: harfrust keeps no more (`CONTEXT_LENGTH` in its
//!   `buffer.rs`; test `only_five_characters_of_context_count`).
//!
//! Web font sets that come and go (`swap_web_fonts`), generic families,
//! system fallback and the selection of fonts only change which `FontId` a
//! text gets. The page scale is part of the size. Shape plans are a cache of
//! harfrust data and do not change results.
//!
//! # Why the query entries stay valid
//!
//! `select` and the family fonts depend on the query and on the web fonts of
//! the document. System families never change once resolved. So the query
//! cache is part of the web font state: it goes with
//! [`swap_web_fonts`](crate::FontContext::swap_web_fonts), and it is cleared
//! wherever the composite fonts are (every change of a face).
//!
//! The one effect of a selection besides its result is the wish for a face
//! (see [`take_web_font_requests`](crate::FontContext::take_web_font_requests)).
//! A hit does not repeat it, and need not: a wish that was dropped because
//! another face of the composite was busy comes again after that face loads
//! or fails, because that clears the cache.
//!
//! In builds with debug assertions (all tests), every hit is compared with
//! a fresh computation.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};
use std::mem::size_of;
use std::sync::Arc;

use crate::FontId;
use crate::query::{FamilyName, FontQuery, FontStyle, GenericFamily};
use crate::shape::{Direction, Feature, ShapedGlyph, ShapedRun};
use crate::web::FamilySlot;

/// The most bytes of shaped text that a context keeps. The largest page
/// fixtures shape about 1 MiB (youtube-watch and ars-technica with scripts
/// less), and hit as often with this bound as with 32 MiB.
pub(crate) const SHAPE_CACHE_BUDGET: usize = 4 << 20;

/// The most bytes of query results that a context keeps. A page has tens of
/// distinct queries.
pub(crate) const QUERY_CACHE_BUDGET: usize = 512 << 10;

/// The most size and font pairs whose metrics a context keeps.
pub(crate) const MAX_CACHED_METRICS: usize = 4096;

/// The allocator's overhead for one allocation, for the byte counts.
const ALLOCATION: usize = 16;

/// A fast hasher for the borrowed keys (the multiply and rotate step of the
/// Firefox hash, then the finalizer of `splitmix64`), started at a random
/// value per cache. It need not resist a determined attacker: a table keeps
/// one entry per hash, so keys that collide cost a computation and no more.
/// The standard hasher took about 1,000 instructions for the families of one
/// query.
struct KeyHasher(u64);

impl KeyHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            self.add(u64::from_le_bytes(word));
        }
        if !rest.is_empty() {
            let mut w = [0; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(w));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
}

/// A hasher for keys that are hashes already.
#[derive(Default)]
pub(crate) struct Prehashed(u64);

impl Hasher for Prehashed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

struct Slot<E> {
    entry: E,
    /// The bytes that the entry counts for, its places in the table and in
    /// the queue included.
    cost: usize,
    /// A lookup found the entry since it came or had its last turn.
    used: bool,
}

type Table<E> = HashMap<u64, Slot<E>, BuildHasherDefault<Prehashed>>;

/// A cache of entries by a 64-bit hash of their key, bounded in bytes. The
/// caller compares the key on a hit; an entry with an equal hash and another
/// key replaces the old one.
pub(crate) struct Bounded<E> {
    /// The start value of [`KeyHasher`].
    seed: u64,
    table: Table<E>,
    /// The hashes of `table`, each once, the next to leave first.
    queue: VecDeque<u64>,
    bytes: usize,
    budget: usize,
}

impl<E> Bounded<E> {
    pub(crate) fn new(budget: usize) -> Self {
        Bounded {
            seed: RandomState::new().hash_one(0_u8),
            table: Table::default(),
            queue: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }

    /// The hash of a borrowed key. Random per cache, so that content from
    /// the network cannot make many keys collide.
    pub(crate) fn hash(&self, key: &impl Hash) -> u64 {
        let mut hasher = KeyHasher(self.seed);
        key.hash(&mut hasher);
        hasher.finish()
    }

    /// The largest entry (its own bytes) that the cache keeps.
    pub(crate) fn max_entry(&self) -> usize {
        self.budget / 16
    }

    /// The entry with `hash` for which `matches` holds.
    pub(crate) fn get(&mut self, hash: u64, matches: impl Fn(&E) -> bool) -> Option<&E> {
        let slot = self.table.get_mut(&hash)?;
        if !matches(&slot.entry) {
            return None;
        }
        slot.used = true;
        Some(&slot.entry)
    }

    /// Keeps `entry`, which owns `bytes` bytes on the heap, unless it is
    /// larger than [`Bounded::max_entry`].
    pub(crate) fn insert(&mut self, hash: u64, entry: E, bytes: usize) {
        if bytes > self.max_entry() {
            return;
        }
        // A table and a queue have room for up to twice their entries.
        let cost = bytes + 2 * (size_of::<(u64, Slot<E>)>() + size_of::<u64>());
        let slot = Slot {
            entry,
            cost,
            used: false,
        };
        if let Some(old) = self.table.get_mut(&hash) {
            // The hash keeps its place in the queue.
            self.bytes = self.bytes - old.cost + cost;
            *old = slot;
            self.make_room(0);
        } else {
            self.make_room(cost);
            self.bytes += cost;
            self.table.insert(hash, slot);
            self.queue.push_back(hash);
        }
    }

    /// Removes entries until `incoming` more bytes are within the budget.
    fn make_room(&mut self, incoming: usize) {
        while self.bytes + incoming > self.budget {
            let Some(hash) = self.queue.pop_front() else {
                return;
            };
            let Some(slot) = self.table.get_mut(&hash) else {
                continue;
            };
            if std::mem::take(&mut slot.used) {
                self.queue.push_back(hash);
            } else {
                self.bytes -= slot.cost;
                self.table.remove(&hash);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.table = Table::default();
        self.queue = VecDeque::new();
        self.bytes = 0;
    }

    /// The bytes that the entries count for.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.table.len()
    }
}

/// What a shaped run depends on, borrowed from the caller.
#[derive(Copy, Clone, Hash)]
pub(crate) struct ShapeKey<'a> {
    pub(crate) font: FontId,
    pub(crate) size: u32,
    pub(crate) direction: Direction,
    pub(crate) bidi_override: bool,
    pub(crate) language: Option<&'a str>,
    pub(crate) features: &'a [Feature],
    /// Cut to the characters that the shaper reads.
    pub(crate) pre_context: &'a str,
    pub(crate) text: &'a str,
    /// Cut like `pre_context`.
    pub(crate) post_context: &'a str,
}

/// A [`ShapeKey`] that owns its data, and the result.
pub(crate) struct ShapeEntry {
    font: FontId,
    size: u32,
    direction: Direction,
    bidi_override: bool,
    language: Option<Box<str>>,
    features: Box<[Feature]>,
    /// The context before, the text and the context after, joined.
    joined: Box<str>,
    text_start: u32,
    text_end: u32,
    run: Arc<ShapedRun>,
}

impl ShapeEntry {
    fn matches(&self, key: &ShapeKey<'_>) -> bool {
        let (start, end) = (self.text_start as usize, self.text_end as usize);
        self.font == key.font
            && self.size == key.size
            && self.direction == key.direction
            && self.bidi_override == key.bidi_override
            && start == key.pre_context.len()
            && end - start == key.text.len()
            && self.joined.len() - end == key.post_context.len()
            && &self.joined.as_bytes()[..start] == key.pre_context.as_bytes()
            && &self.joined.as_bytes()[start..end] == key.text.as_bytes()
            && &self.joined.as_bytes()[end..] == key.post_context.as_bytes()
            && self.language.as_deref() == key.language
            && *self.features == *key.features
    }
}

/// The shaped text that a context keeps.
pub(crate) struct ShapeCache(pub(crate) Bounded<ShapeEntry>);

impl ShapeCache {
    pub(crate) fn new(budget: usize) -> Self {
        ShapeCache(Bounded::new(budget))
    }

    /// True if `key` is small enough to be kept. The estimate of one glyph
    /// for each byte of text is an upper one (text with several bytes for a
    /// character has fewer), so a long text is not looked up in vain; some
    /// that would fit are refused.
    pub(crate) fn accepts(&self, key: &ShapeKey<'_>) -> bool {
        key.text.len().saturating_mul(size_of::<ShapedGlyph>()) <= self.0.max_entry()
    }

    pub(crate) fn get(&mut self, hash: u64, key: &ShapeKey<'_>) -> Option<Arc<ShapedRun>> {
        self.0
            .get(hash, |e| e.matches(key))
            .map(|e| Arc::clone(&e.run))
    }

    pub(crate) fn insert(&mut self, hash: u64, key: &ShapeKey<'_>, run: &Arc<ShapedRun>) {
        let joined = [key.pre_context, key.text, key.post_context].concat();
        let (Ok(text_start), Ok(text_end)) = (
            u32::try_from(key.pre_context.len()),
            u32::try_from(key.pre_context.len() + key.text.len()),
        ) else {
            return;
        };
        let bytes = joined.len()
            + ALLOCATION
            + key.language.map_or(0, |l| l.len() + ALLOCATION)
            + size_of_val(key.features)
            + ALLOCATION
            // The `Arc` with its counts, and the glyphs.
            + size_of::<ShapedRun>()
            + 2 * size_of::<usize>()
            + run.glyphs.capacity() * size_of::<ShapedGlyph>()
            + 2 * ALLOCATION;
        let entry = ShapeEntry {
            font: key.font,
            size: key.size,
            direction: key.direction,
            bidi_override: key.bidi_override,
            language: key.language.map(Box::from),
            features: Box::from(key.features),
            joined: joined.into_boxed_str(),
            text_start,
            text_end,
            run: Arc::clone(run),
        };
        self.0.insert(hash, entry, bytes);
    }
}

#[derive(PartialEq)]
enum OwnedFamily {
    Named(Box<str>),
    Generic(GenericFamily),
}

/// The results for one [`FontQuery`].
pub(crate) struct QueryEntry {
    families: Box<[OwnedFamily]>,
    weight: u32,
    style: FontStyle,
    stretch: u32,
    variations: Box<[([u8; 4], u32)]>,
    language: Option<Box<str>>,
    /// The result of `select`, once asked.
    pub(crate) selected: Option<FontId>,
    /// The result of `family_slots`, once asked.
    pub(crate) slots: Option<Arc<[FamilySlot]>>,
}

impl QueryEntry {
    fn matches(&self, query: &FontQuery<'_>) -> bool {
        self.weight == query.weight.to_bits()
            && self.style == query.style
            && self.stretch == query.stretch.to_bits()
            && self.language.as_deref() == query.language
            && self.variations.len() == query.variations.len()
            && std::iter::zip(&self.variations, query.variations)
                .all(|(a, b)| a.0 == b.0 && a.1 == b.1.to_bits())
            && self.families.len() == query.families.len()
            && std::iter::zip(&self.families, query.families).all(|(a, b)| match (a, b) {
                (OwnedFamily::Named(a), FamilyName::Named(b)) => **a == **b,
                (OwnedFamily::Generic(a), FamilyName::Generic(b)) => a == b,
                _ => false,
            })
    }
}

/// The query results that a context keeps for the web fonts of one document.
pub(crate) struct QueryCache(pub(crate) Bounded<QueryEntry>);

impl Default for QueryCache {
    fn default() -> Self {
        QueryCache(Bounded::new(QUERY_CACHE_BUDGET))
    }
}

impl std::fmt::Debug for QueryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QueryCache")
    }
}

/// The bytes that the entry of `query` owns, without its family fonts.
fn query_bytes(query: &FontQuery<'_>) -> usize {
    let names: usize = query
        .families
        .iter()
        .map(|f| match f {
            FamilyName::Named(name) => name.len() + ALLOCATION,
            FamilyName::Generic(_) => 0,
        })
        .sum();
    names
        + query.families.len() * size_of::<OwnedFamily>()
        + size_of_val(query.variations)
        + query.language.map_or(0, str::len)
        + 4 * ALLOCATION
}

impl QueryCache {
    /// False for a query so large (hundreds of family names) that its
    /// results are not kept: such a query is not hashed or copied at all.
    /// Half of an entry stays free for the family fonts.
    pub(crate) fn accepts(&self, query: &FontQuery<'_>) -> bool {
        query_bytes(query) <= self.0.max_entry() / 2
    }

    pub(crate) fn hash(&self, query: &FontQuery<'_>) -> u64 {
        struct Borrowed<'a>(&'a FontQuery<'a>);
        impl Hash for Borrowed<'_> {
            fn hash<H: Hasher>(&self, state: &mut H) {
                let query = self.0;
                query.families.hash(state);
                query.weight.to_bits().hash(state);
                query.style.hash(state);
                query.stretch.to_bits().hash(state);
                query.variations.len().hash(state);
                for (tag, value) in query.variations {
                    tag.hash(state);
                    value.to_bits().hash(state);
                }
                query.language.hash(state);
            }
        }
        self.0.hash(&Borrowed(query))
    }

    pub(crate) fn get(&mut self, hash: u64, query: &FontQuery<'_>) -> Option<&QueryEntry> {
        self.0.get(hash, |e| e.matches(query))
    }

    /// Adds `selected` or `slots` to the entry of `query`.
    pub(crate) fn insert(
        &mut self,
        hash: u64,
        query: &FontQuery<'_>,
        selected: Option<FontId>,
        slots: Option<Arc<[FamilySlot]>>,
    ) {
        let (old_selected, old_slots) = self
            .get(hash, query)
            .map_or((None, None), |e| (e.selected, e.slots.clone()));
        let slots = slots.or(old_slots);
        let bytes = query_bytes(query) + slots.as_deref().map_or(0, size_of_val);
        if bytes > self.0.max_entry() {
            return;
        }
        let families: Box<[OwnedFamily]> = query
            .families
            .iter()
            .map(|f| match *f {
                FamilyName::Named(name) => OwnedFamily::Named(name.into()),
                FamilyName::Generic(g) => OwnedFamily::Generic(g),
            })
            .collect();
        let entry = QueryEntry {
            families,
            weight: query.weight.to_bits(),
            style: query.style,
            stretch: query.stretch.to_bits(),
            variations: query
                .variations
                .iter()
                .map(|&(tag, value)| (tag, value.to_bits()))
                .collect(),
            language: query.language.map(Box::from),
            selected: selected.or(old_selected),
            slots,
        };
        self.0.insert(hash, entry, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_stay_within_the_budget() {
        let mut cache: Bounded<u32> = Bounded::new(64 << 10);
        for i in 0..10_000_u32 {
            let hash = cache.hash(&i);
            cache.insert(hash, i, 500);
            // Used entries get another turn, which must end.
            cache.get(hash, |_| true);
            assert!(cache.bytes() <= 64 << 10, "{} at {i}", cache.bytes());
        }
        assert!(cache.len() < 200);
        assert_eq!(cache.queue.len(), cache.len());
        cache.clear();
        assert_eq!((cache.bytes(), cache.len()), (0, 0));
    }

    #[test]
    fn used_entries_stay_and_unused_ones_go() {
        let mut cache: Bounded<u32> = Bounded::new(64 << 10);
        let hot = cache.hash(&"hot");
        let cold = cache.hash(&"cold");
        cache.insert(hot, 1, 100);
        cache.insert(cold, 2, 100);
        for i in 0..1000_u32 {
            let hash = cache.hash(&i);
            cache.insert(hash, i, 900);
            assert_eq!(cache.get(hot, |_| true), Some(&1), "at {i}");
        }
        assert_eq!(cache.get(cold, |_| true), None);
    }

    #[test]
    fn a_large_entry_is_not_kept_and_keys_are_compared() {
        let mut cache: Bounded<u32> = Bounded::new(64 << 10);
        cache.insert(1, 7, cache.max_entry() + 1);
        assert_eq!(cache.len(), 0);
        cache.insert(1, 7, 10);
        assert_eq!(cache.get(1, |&e| e == 8), None);
        assert_eq!(cache.get(1, |&e| e == 7), Some(&7));
        cache.insert(1, 8, 10);
        assert_eq!(cache.get(1, |&e| e == 7), None);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.queue.len(), 1);
    }

    #[test]
    fn a_query_with_thousands_of_families_is_not_kept() {
        let names: Vec<String> = (0..5000).map(|i| format!("missing {i}")).collect();
        let mut families: Vec<FamilyName<'_>> =
            names.iter().map(|n| FamilyName::Named(n)).collect();
        families.push(FamilyName::Generic(GenericFamily::Serif));
        let query = FontQuery::new(&families);
        let mut fonts = crate::FontContext::for_tests();
        let serif = [FamilyName::Generic(GenericFamily::Serif)];
        let expected = fonts.select(&FontQuery::new(&serif));
        let kept = fonts.web.queries.0.len();
        assert!(!fonts.web.queries.accepts(&query));
        assert_eq!(fonts.select(&query), expected);
        assert_eq!(fonts.itemize("abc", &query)[0].font, expected);
        assert_eq!(fonts.web.queries.0.len(), kept);
    }
}
