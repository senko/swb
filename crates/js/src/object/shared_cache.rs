//! The cache entries that the property sites share: the second level
//! behind the one entry of each site (ADR 0026 section 20).
//!
//! A site whose receivers have several shapes misses its own entry again
//! and again, and a page runs much of its code only a few times, so that
//! most sites never get an entry that hits. The walk of a miss depends on
//! the receiver's shape and the key alone, not on the site: this table
//! keeps the entries of the last walks of all sites by these two. A miss of
//! a site looks here before it walks.
//!
//! The table holds the same [`SiteCache`] entries as the sites, with the
//! same checks at each hit (`cache.rs`, "Validation"). The key is compared
//! by its handle, which carries the generation of its slot: an entry
//! whose key the collector freed never matches. The entries keep nothing
//! alive.
//!
//! Each place has room for one entry (direct mapped); a later entry takes
//! the place of an earlier one.

use crate::heap::{Gc, Heap};
use crate::object::{Object, Shape, SiteCache};
use crate::string::PropertyKey;

/// The entries of one table: a power of two.
const SIZE: usize = 1 << SIZE_BITS;
const SIZE_BITS: u32 = 10;

/// An entry with its key.
type Entry = (PropertyKey, SiteCache);

/// The entries of reads and of writes, which have different meanings. A
/// table is allocated at its first entry.
#[derive(Default)]
pub(crate) struct SharedCache {
    reads: Vec<Entry>,
    writes: Vec<Entry>,
}

/// What an entry is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedUse {
    /// A read or an `in`.
    Read,
    /// A write.
    Write,
}

/// The place of an entry. Neighbours in the arenas get different places.
#[inline]
fn place(shape: Gc<Shape>, key: PropertyKey) -> usize {
    let key = match key {
        PropertyKey::String(name) => name.index(),
        PropertyKey::Symbol(symbol) => !symbol.index(),
        PropertyKey::Index(index) => index,
    };
    let mixed = shape.index().wrapping_mul(0x9E37_79B1) ^ key.wrapping_mul(0x85EB_CA6B);
    (mixed >> (u32::BITS - SIZE_BITS)) as usize
}

/// The receiver's shape of the entries that the shape and the key
/// determine; `None` for the other entries.
fn entry_shape(entry: SiteCache) -> Option<Gc<Shape>> {
    match entry {
        SiteCache::Own { shape, .. }
        | SiteCache::OwnAccessor { shape, .. }
        | SiteCache::Proto { shape, .. }
        | SiteCache::Absent { shape, .. }
        | SiteCache::Add { shape, .. } => Some(shape),
        _ => None,
    }
}

impl SharedCache {
    /// The bytes of the tables.
    pub(crate) fn bytes(&self) -> usize {
        (self.reads.capacity() + self.writes.capacity()) * size_of::<Entry>()
    }
}

impl Heap {
    /// The shared entry for the key `key` of `object`, or `Empty`. The
    /// caller checks it as it checks the entry of a site.
    #[inline]
    pub(crate) fn shared_entry(
        &self,
        using: SharedUse,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> SiteCache {
        let Ok(record) = self.object(object) else {
            return SiteCache::Empty;
        };
        let table = match using {
            SharedUse::Read => &self.shared_cache.reads,
            SharedUse::Write => &self.shared_cache.writes,
        };
        match table.get(place(record.shape, key)) {
            Some(&(cached, entry)) if cached == key => entry,
            _ => SiteCache::Empty,
        }
    }

    /// Keeps `entry`, which a walk for the key `key` made, for all sites.
    #[inline]
    pub(crate) fn share_entry(&mut self, using: SharedUse, key: PropertyKey, entry: SiteCache) {
        let Some(shape) = entry_shape(entry) else {
            return;
        };
        if entry.exhausted() {
            return;
        }
        let table = match using {
            SharedUse::Read => &mut self.shared_cache.reads,
            SharedUse::Write => &mut self.shared_cache.writes,
        };
        let mut new_bytes = 0;
        if table.is_empty() {
            if table.try_reserve_exact(SIZE).is_err() {
                return;
            }
            table.resize(SIZE, (PropertyKey::Index(0), SiteCache::Empty));
            new_bytes = SIZE * size_of::<Entry>();
        }
        if let Some(stored) = table.get_mut(place(shape, key)) {
            *stored = (key, entry);
        }
        if new_bytes > 0 {
            self.charge(new_bytes);
        }
    }
}
