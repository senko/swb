//! Shapes (hidden classes): the ordered named keys of an object with
//! their attributes and slot positions, and the object's prototype (ADR
//! 0026 section 6, memo 3.1).
//!
//! - Root shapes: each prototype (and `null`) has one empty root shape.
//!   A weak table maps the prototype to it.
//! - Transitions: adding a property moves an object from a shape to a
//!   child shape. The weak transition index maps (parent, key,
//!   attributes) to the child.
//! - Key lists: a shared shape uses a prefix of an ordered key list. A
//!   child that extends the end of its parent's list shares the list; a
//!   second child of the same parent (a branch) copies the prefix.
//! - Lookup: linear search in small shapes; for larger ones the key list
//!   builds one hash index (key to position) on its second lookup, which
//!   all shapes of the list share (a shape of length L accepts the
//!   positions below L).
//! - Dictionary mode: an object leaves the shared shapes when a property
//!   is deleted, when an attribute of a property changes, when its
//!   prototype changes while it has properties, or when it has more than
//!   [`DICTIONARY_LIMIT`] named properties. It then has its own shape with
//!   its prototype and an ordered map (insertion order with tombstones,
//!   plus a hash index). It never returns to shared shapes.
//!
//! The values of named properties are in the object's slots in all
//! modes; an accessor property uses two slots (getter, setter).

use std::cell::{Cell, OnceCell};

use swb_hash::HashMap;

use crate::error::{Error, Result};
use crate::heap::{Arena, Gc, Heap, ROOT_MEMO_SIZE};
use crate::object::Object;
use crate::object::property::Flags;
use crate::string::PropertyKey;
use crate::value::Value;

/// Shapes with at most this many keys are searched linearly.
const LINEAR_SEARCH_LIMIT: u32 = 8;

/// An object with this many named properties goes to dictionary mode
/// when it gets one more (ADR 0026: start at 128, then measure).
pub(crate) const DICTIONARY_LIMIT: u32 = 128;

/// A dictionary compacts when it has at least this many tombstones and
/// they are at least half of its entries.
const COMPACT_MIN: u32 = 8;

/// A named property in a shape: the key, the attributes and the index of
/// its first value slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShapeEntry {
    pub(crate) key: PropertyKey,
    pub(crate) flags: Flags,
    pub(crate) slot: u32,
}

/// An ordered key list that shared shapes use a prefix of.
///
/// The key index belongs to the list, not to a shape: every shape that
/// uses a prefix of the list shares it, and a shape of length L accepts
/// the positions below L. The index follows the list when it is extended
/// and is dropped when the collector trims the list. A lookup builds the
/// index without a charge (it has only `&self`); the next collection
/// counts it through `KeyList::heap_size`, as for all key lists.
pub(crate) struct KeyList {
    entries: Vec<ShapeEntry>,
    /// Scratch for the collector: the longest prefix that a live shape
    /// uses.
    pub(crate) live_len: u32,
    /// Key → entry position, for all entries; built on the list's second
    /// lookup through any of its large shapes. Boxed, so that most lists
    /// stay small.
    index: OnceCell<Box<HashMap<PropertyKey, u32>>>,
    /// Lookups through large shapes of this list before the index exists
    /// (one counter for all shapes of the list).
    lookups: Cell<u8>,
}

impl KeyList {
    fn new(entries: Vec<ShapeEntry>) -> KeyList {
        KeyList {
            entries,
            live_len: 0,
            index: OnceCell::new(),
            lookups: Cell::new(0),
        }
    }

    /// All entries.
    pub(crate) fn entries(&self) -> &[ShapeEntry] {
        &self.entries
    }

    /// The bytes that the list owns: its entries and its index.
    pub(crate) fn heap_size(&self) -> usize {
        self.entries.capacity() * size_of::<ShapeEntry>()
            + self
                .index
                .get()
                .map_or(0, |index| index.capacity() * HASH_ENTRY_BYTES)
    }

    /// Adds an entry at the end (the list must not have the key).
    fn push(&mut self, entry: ShapeEntry) -> Result<()> {
        self.entries.try_reserve(1)?;
        if let Some(index) = self.index.get_mut() {
            index.try_reserve(1)?;
            index.insert(entry.key, self.entries.len() as u32);
        }
        self.entries.push(entry);
        Ok(())
    }

    /// Drops the entries from position `len` on, and the index when it
    /// would hold them.
    pub(crate) fn truncate(&mut self, len: usize) {
        if self.entries.len() > len {
            self.entries.truncate(len);
            self.index = OnceCell::new();
            self.lookups.set(0);
        }
    }

    /// The index, built now if this is the list's second lookup that
    /// wants one.
    fn index_for_lookup(&self) -> Option<&HashMap<PropertyKey, u32>> {
        if let Some(index) = self.index.get() {
            return Some(index);
        }
        let lookups = self.lookups.get().saturating_add(1);
        self.lookups.set(lookups);
        if lookups < 2 {
            return None;
        }
        let index = self.index.get_or_init(|| {
            Box::new(
                self.entries
                    .iter()
                    .enumerate()
                    .map(|(position, entry)| (entry.key, position as u32))
                    .collect(),
            )
        });
        Some(index)
    }

    /// The entry of `key` among the first `len` entries.
    fn find(&self, key: PropertyKey, len: u32) -> Result<Option<ShapeEntry>> {
        let entries = self
            .entries
            .get(..len as usize)
            .ok_or(Error::invariant("a shape is longer than its key list"))?;
        if len > LINEAR_SEARCH_LIMIT
            && let Some(index) = self.index_for_lookup()
        {
            // Positions at or beyond `len` belong to longer shapes.
            return Ok(index
                .get(&key)
                .and_then(|&position| entries.get(position as usize))
                .copied());
        }
        Ok(entries.iter().find(|entry| entry.key == key).copied())
    }
}

/// A shape: the prototype and the named keys of the objects that use it.
pub struct Shape {
    pub(crate) proto: Option<Gc<Object>>,
    pub(crate) kind: ShapeKind,
}

/// The two forms of a shape.
pub(crate) enum ShapeKind {
    /// A shape that objects share (a prefix of a shared key list,
    /// reached by transitions).
    Shared(SharedShape),
    /// A shape of one object, for an object with many keys or with
    /// deletions and attribute changes.
    /// (Boxed: most shapes are shared ones.)
    Dictionary(Box<Dictionary>),
}

/// A shape that many objects can share.
pub(crate) struct SharedShape {
    pub(crate) keys: Gc<KeyList>,
    /// The number of entries of `keys` that this shape uses.
    pub(crate) len: u32,
    /// The number of value slots of an object with this shape.
    pub(crate) slot_count: u32,
    /// The shape this one was derived from; a strong reference, so that a
    /// live shape keeps its chain and its transitions stay canonical.
    pub(crate) parent: Option<Gc<Shape>>,
}

/// The own map of an object in dictionary mode.
pub(crate) struct Dictionary {
    /// Entries in insertion order; removed ones are tombstones.
    pub(crate) entries: Vec<ShapeEntry>,
    /// Key → position in `entries`, for live entries.
    pub(crate) index: HashMap<PropertyKey, u32>,
    /// The number of tombstones in `entries`.
    pub(crate) deleted: u32,
    /// The number of object slots that no entry uses.
    pub(crate) dead_slots: u32,
    /// The kinds of cache entries that were made for the current handle of
    /// the shape ([`CACHED_OWN`], [`CACHED_CHAIN`]; `cache.rs`).
    pub(crate) cached: Cell<u8>,
}

/// A cache entry says where an own property of the object in dictionary
/// mode is. It holds until a property goes away, changes its attributes or
/// gets another slot.
pub(crate) const CACHED_OWN: u8 = 1;

/// A cache entry says that the object in dictionary mode does not have a
/// key. It holds until the object gets a property or another prototype.
pub(crate) const CACHED_CHAIN: u8 = 2;

/// The key of the transition index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Transition {
    pub(crate) parent: Gc<Shape>,
    pub(crate) key: PropertyKey,
    pub(crate) flags: Flags,
}

impl Shape {
    /// The prototype of the objects with this shape.
    pub fn proto(&self) -> Option<Gc<Object>> {
        self.proto
    }

    /// Whether this is the own shape of an object in dictionary mode.
    pub fn is_dictionary(&self) -> bool {
        matches!(self.kind, ShapeKind::Dictionary(_))
    }

    /// The number of named properties. (For embedders and tests; the engine
    /// itself does not call it.)
    pub fn property_count(&self) -> usize {
        match &self.kind {
            ShapeKind::Shared(shared) => shared.len as usize,
            ShapeKind::Dictionary(dictionary) => {
                dictionary.entries.len() - dictionary.deleted as usize
            }
        }
    }

    /// The entries in insertion order. A dictionary's tombstones are
    /// included (their flags say so).
    pub(crate) fn entries<'a>(&'a self, lists: &'a Arena<KeyList>) -> Result<&'a [ShapeEntry]> {
        match &self.kind {
            ShapeKind::Shared(shared) => lists
                .get(shared.keys)?
                .entries()
                .get(..shared.len as usize)
                .ok_or(Error::invariant("a shape is longer than its key list")),
            ShapeKind::Dictionary(dictionary) => Ok(&dictionary.entries),
        }
    }

    /// The entry of `key`, if the shape has it.
    pub(crate) fn find(
        &self,
        key: PropertyKey,
        lists: &Arena<KeyList>,
    ) -> Result<Option<ShapeEntry>> {
        match &self.kind {
            ShapeKind::Shared(shared) => shared.find(key, lists),
            ShapeKind::Dictionary(dictionary) => Ok(dictionary
                .index
                .get(&key)
                .and_then(|&position| dictionary.entries.get(position as usize))
                .copied()),
        }
    }

    /// The bytes that the shape owns outside its slot (not the shared key
    /// list, which owns its index).
    pub(crate) fn heap_size(&self) -> usize {
        match &self.kind {
            ShapeKind::Shared(_) => 0,
            ShapeKind::Dictionary(dictionary) => {
                size_of::<Dictionary>()
                    + dictionary.entries.capacity() * size_of::<ShapeEntry>()
                    + dictionary.index.capacity() * HASH_ENTRY_BYTES
            }
        }
    }
}

/// The approximate bytes of one entry of a `HashMap<PropertyKey, u32>`.
const HASH_ENTRY_BYTES: usize = size_of::<(PropertyKey, u32)>() + 1;

impl SharedShape {
    fn find(&self, key: PropertyKey, lists: &Arena<KeyList>) -> Result<Option<ShapeEntry>> {
        lists.get(self.keys)?.find(key, self.len)
    }
}

impl Dictionary {
    /// Notes that a cache entry was made for the current handle of the
    /// shape: for an own property (`own`) or for a key that the object does
    /// not have.
    #[inline]
    pub(crate) fn note_cached(&self, own: bool) {
        let kind = if own { CACHED_OWN } else { CACHED_CHAIN };
        self.cached.set(self.cached.get() | kind);
    }

    /// Whether enough tombstones or dead slots have collected for a
    /// compaction.
    fn needs_compaction(&self, slot_count: usize) -> bool {
        let (deleted, dead_slots) = (self.deleted as usize, self.dead_slots as usize);
        let min = COMPACT_MIN as usize;
        (deleted >= min && deleted * 2 >= self.entries.len())
            || (dead_slots >= min && dead_slots * 2 >= slot_count)
    }
}

impl Heap {
    /// The root shape of `proto`: the empty shape of the objects that it
    /// is the prototype of.
    pub(crate) fn root_shape(&mut self, proto: Option<Gc<Object>>) -> Result<Gc<Shape>> {
        let memo = proto.map_or(0, |proto| proto.index() as usize % ROOT_MEMO_SIZE);
        if let Some(&Some((last, shape))) = self.root_memo.get(memo)
            && last == proto
            && self.arenas.shapes.contains(shape)
        {
            return Ok(shape);
        }
        if let Some(&shape) = self.root_shapes.get(&proto)
            && self.arenas.shapes.contains(shape)
        {
            if let Some(entry) = self.root_memo.get_mut(memo) {
                *entry = Some((proto, shape));
            }
            return Ok(shape);
        }
        if let Some(proto) = proto {
            // A prototype is watched (the validation of the inline caches,
            // `cache.rs`).
            self.watch(proto)?;
        }
        self.charge(
            Arena::<KeyList>::slot_size() + Arena::<Shape>::slot_size() + ROOT_TABLE_ENTRY_BYTES,
        );
        let keys = self.arenas.key_lists.insert(KeyList::new(Vec::new()))?;
        let shape = self.arenas.shapes.insert(Shape {
            proto,
            kind: ShapeKind::Shared(SharedShape {
                keys,
                len: 0,
                slot_count: 0,
                parent: None,
            }),
        })?;
        self.root_shapes.insert(proto, shape);
        if let Some(entry) = self.root_memo.get_mut(memo) {
            *entry = Some((proto, shape));
        }
        Ok(shape)
    }

    /// The child of the shared shape `parent` with one more key; follows
    /// or creates the transition.
    pub(crate) fn shape_with_added(
        &mut self,
        parent: Gc<Shape>,
        key: PropertyKey,
        flags: Flags,
    ) -> Result<Gc<Shape>> {
        let transition = Transition { parent, key, flags };
        if let Some(&child) = self.transitions.get(&transition)
            && self.arenas.shapes.contains(child)
        {
            return Ok(child);
        }
        let shape = self.arenas.shapes.get(parent)?;
        let ShapeKind::Shared(shared) = &shape.kind else {
            return Err(Error::invariant("a transition from a dictionary shape"));
        };
        let proto = shape.proto;
        let (list_handle, len, slot_count) = (shared.keys, shared.len, shared.slot_count);
        let entry = ShapeEntry {
            key,
            flags,
            slot: slot_count,
        };
        let list = self.arenas.key_lists.get_mut(list_handle)?;
        let keys = if list.entries().len() == len as usize {
            // The parent ends the list: extend it.
            let before = list.heap_size();
            list.push(entry)?;
            let grown = list.heap_size().saturating_sub(before);
            self.charge(grown);
            list_handle
        } else {
            // A branch: copy the parent's prefix.
            let mut entries = Vec::new();
            entries.try_reserve_exact(len as usize + 1)?;
            entries.extend_from_slice(
                list.entries()
                    .get(..len as usize)
                    .ok_or(Error::invariant("a shape is longer than its key list"))?,
            );
            entries.push(entry);
            self.charge(
                Arena::<KeyList>::slot_size() + entries.capacity() * size_of::<ShapeEntry>(),
            );
            self.arenas.key_lists.insert(KeyList::new(entries))?
        };
        self.charge(Arena::<Shape>::slot_size() + TRANSITION_ENTRY_BYTES);
        let child = self.arenas.shapes.insert(Shape {
            proto,
            kind: ShapeKind::Shared(SharedShape {
                keys,
                len: len + 1,
                slot_count: slot_count + flags.width(),
                parent: Some(parent),
            }),
        })?;
        self.transitions.insert(transition, child);
        Ok(child)
    }

    /// Gives the new object `object` (no named properties yet) the shared
    /// shape `shape` with the slot values `values`: the result of adding
    /// the keys of `shape` in their order, for the objects that the engine
    /// makes with the same properties each time (`vm/function.rs` keeps
    /// the shape of an earlier object). Returns false and changes nothing
    /// when `shape` is not alive, not shared, has another prototype or
    /// another number of slots, or the object has properties.
    pub(crate) fn adopt_shape(
        &mut self,
        object: Gc<Object>,
        shape: Gc<Shape>,
        values: &[Value],
    ) -> Result<bool> {
        let record = self.object(object)?;
        let current = self.arenas.shapes.get(record.shape)?;
        let Ok(target) = self.arenas.shapes.get(shape) else {
            return Ok(false);
        };
        let fits = matches!(&current.kind, ShapeKind::Shared(shared) if shared.len == 0)
            && matches!(&target.kind, ShapeKind::Shared(shared) if shared.slot_count as usize == values.len())
            && target.proto == current.proto
            && record.slots.is_empty();
        if !fits {
            return Ok(false);
        }
        self.charge(size_of_val(values));
        let record = self.object_mut(object)?;
        record.shape = shape;
        record.slots = values.to_vec();
        self.layout_changed(object)?;
        Ok(true)
    }

    /// Moves an object to dictionary mode (no change if it is already in
    /// it). The slots keep their positions.
    pub(crate) fn make_dictionary(&mut self, object: Gc<Object>) -> Result<()> {
        let shape_handle = self.object(object)?.shape;
        let shape = self.arenas.shapes.get(shape_handle)?;
        if shape.is_dictionary() {
            return Ok(());
        }
        let proto = shape.proto;
        let mut entries = Vec::new();
        let shared = shape.entries(&self.arenas.key_lists)?;
        entries.try_reserve_exact(shared.len())?;
        entries.extend_from_slice(shared);
        let mut index = HashMap::default();
        index.try_reserve(entries.len())?;
        for (position, entry) in entries.iter().enumerate() {
            index.insert(entry.key, position as u32);
        }
        let dictionary = Shape {
            proto,
            kind: ShapeKind::Dictionary(Box::new(Dictionary {
                entries,
                index,
                deleted: 0,
                dead_slots: 0,
                cached: Cell::new(0),
            })),
        };
        self.charge(Arena::<Shape>::slot_size() + dictionary.heap_size());
        let new_shape = self.arenas.shapes.insert(dictionary)?;
        self.object_mut(object)?.shape = new_shape;
        Ok(())
    }

    /// The dictionary of an object in dictionary mode, and its slots.
    pub(crate) fn dictionary_mut(
        &mut self,
        object: Gc<Object>,
    ) -> Result<(&mut Dictionary, &mut Vec<Value>)> {
        let arenas = &mut self.arenas;
        let object = arenas.objects.get_mut(object)?;
        let shape = arenas.shapes.get_mut(object.shape)?;
        match &mut shape.kind {
            ShapeKind::Dictionary(dictionary) => Ok((dictionary, &mut object.slots)),
            ShapeKind::Shared(_) => Err(Error::invariant("the object is not in dictionary mode")),
        }
    }

    /// Makes the cache entries of the kinds `kinds` for an object in
    /// dictionary mode invalid, before its shape changes in place: if there
    /// are any, the shape gets a new handle (`cache.rs`, "Validation"). No
    /// change for an object with a shared shape.
    pub(crate) fn renew_dictionary(&mut self, object: Gc<Object>, kinds: u8) -> Result<()> {
        let old = self.object(object)?.shape;
        let shape = self.arenas.shapes.get_mut(old)?;
        let ShapeKind::Dictionary(dictionary) = &mut shape.kind else {
            return Ok(());
        };
        if dictionary.cached.get() & kinds == 0 {
            return Ok(());
        }
        dictionary.cached.set(0);
        let renewed = match self.arenas.shapes.renew(old)? {
            Some(renewed) => renewed,
            // The slot has no generation left (after four billion
            // changes): the dictionary moves to another slot.
            None => self.move_dictionary(old)?,
        };
        self.object_mut(object)?.shape = renewed;
        Ok(())
    }

    /// Moves the dictionary of `old` to a new shape and leaves an empty one
    /// that no object uses.
    #[cold]
    #[inline(never)]
    fn move_dictionary(&mut self, old: Gc<Shape>) -> Result<Gc<Shape>> {
        let empty = Shape {
            proto: None,
            kind: ShapeKind::Dictionary(Box::new(Dictionary {
                entries: Vec::new(),
                index: HashMap::default(),
                deleted: 0,
                dead_slots: 0,
                cached: Cell::new(0),
            })),
        };
        self.charge(Arena::<Shape>::slot_size());
        let shape = std::mem::replace(self.arenas.shapes.get_mut(old)?, empty);
        self.arenas.shapes.insert(shape)
    }

    /// Adds an entry to an object in dictionary mode. The caller pushes the
    /// values.
    pub(crate) fn dictionary_insert(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        flags: Flags,
    ) -> Result<()> {
        self.renew_dictionary(object, CACHED_CHAIN)?;
        let (dictionary, slots) = self.dictionary_mut(object)?;
        let entry = ShapeEntry {
            key,
            flags,
            slot: slots.len() as u32,
        };
        dictionary.entries.try_reserve(1)?;
        dictionary.index.try_reserve(1)?;
        dictionary
            .index
            .insert(key, dictionary.entries.len() as u32);
        dictionary.entries.push(entry);
        Ok(())
    }

    /// Compacts the dictionary of an object if it has many tombstones or
    /// dead slots: renumbers the entries and the slots.
    pub(crate) fn compact_if_needed(&mut self, object: Gc<Object>) -> Result<()> {
        let (dictionary, slots) = self.dictionary_mut(object)?;
        if !dictionary.needs_compaction(slots.len()) {
            return Ok(());
        }
        let live = dictionary.entries.len() - dictionary.deleted as usize;
        let mut entries = Vec::with_capacity(live);
        let mut new_slots = Vec::with_capacity(slots.len() - dictionary.dead_slots as usize);
        for entry in dictionary
            .entries
            .iter()
            .filter(|entry| !entry.flags.deleted())
        {
            let start = entry.slot as usize;
            let values = slots
                .get(start..start + entry.flags.width() as usize)
                .ok_or(Error::invariant("a dictionary entry outside the slots"))?;
            entries.push(ShapeEntry {
                slot: new_slots.len() as u32,
                ..*entry
            });
            new_slots.extend_from_slice(values);
        }
        dictionary.index.clear();
        for (position, entry) in entries.iter().enumerate() {
            dictionary.index.insert(entry.key, position as u32);
        }
        dictionary.index.shrink_to_fit();
        dictionary.entries = entries;
        dictionary.deleted = 0;
        dictionary.dead_slots = 0;
        *slots = new_slots;
        Ok(())
    }
}

/// The approximate bytes of an entry of the transition index.
const TRANSITION_ENTRY_BYTES: usize = size_of::<(Transition, Gc<Shape>)>() + 1;

/// The approximate bytes of an entry of the root shape table.
const ROOT_TABLE_ENTRY_BYTES: usize = size_of::<(Option<Gc<Object>>, Gc<Shape>)>() + 1;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::{HeapConfig, NoRoots};
    use crate::value::Value;

    fn object_with(heap: &mut Heap, proto: Option<Gc<Object>>, keys: &[&str]) -> Gc<Object> {
        let object = heap.new_object(proto).unwrap();
        for name in keys {
            let key = heap.key_from_str(name).unwrap();
            assert!(
                heap.create_data_property(object, key, Value::Int(1), &NoRoots)
                    .unwrap()
            );
        }
        object
    }

    fn shared(heap: &Heap, object: Gc<Object>) -> &SharedShape {
        let shape = heap.shape(heap.object(object).unwrap().shape).unwrap();
        match &shape.kind {
            ShapeKind::Shared(shared) => shared,
            ShapeKind::Dictionary(_) => panic!("a shared shape"),
        }
    }

    #[test]
    fn children_share_the_key_list_and_branches_copy_it() {
        let mut heap = Heap::new(HeapConfig::default());
        let abc = object_with(&mut heap, None, &["a", "b", "c"]);
        let ab = object_with(&mut heap, None, &["a", "b"]);
        assert_eq!(shared(&heap, abc).keys, shared(&heap, ab).keys);
        assert_eq!(heap.arenas.key_lists.len(), 1);
        // A branch after "a, b" copies the prefix into a new list.
        let abd = object_with(&mut heap, None, &["a", "b", "d"]);
        assert_ne!(shared(&heap, abd).keys, shared(&heap, abc).keys);
        assert_eq!(heap.arenas.key_lists.len(), 2);
        let slots = heap
            .shape(heap.object(abd).unwrap().shape)
            .unwrap()
            .entries(&heap.arenas.key_lists)
            .unwrap()
            .iter()
            .map(|entry| entry.slot)
            .collect::<Vec<_>>();
        assert_eq!(slots, [0, 1, 2]);
    }

    #[test]
    fn collection_trims_key_lists_so_they_extend_again() {
        let mut heap = Heap::new(HeapConfig::default());
        let a = object_with(&mut heap, None, &["a"]);
        object_with(&mut heap, None, &["a", "b", "c"]);
        let root = heap.persist(a.into());
        heap.collect(&NoRoots);
        let list = shared(&heap, a).keys;
        assert_eq!(heap.arenas.key_lists.get(list).unwrap().entries().len(), 1);
        // "a, x" extends the trimmed list instead of copying it.
        let ax = object_with(&mut heap, None, &["a", "x"]);
        assert_eq!(shared(&heap, ax).keys, list);
        assert_eq!(heap.arenas.key_lists.len(), 1);
        heap.release(root).unwrap();
    }

    #[test]
    fn large_shapes_build_an_index_on_the_second_lookup() {
        let mut heap = Heap::new(HeapConfig::default());
        let names: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let object = object_with(&mut heap, None, &refs);
        let key = heap.key_from_str("k13").unwrap();
        let list = shared(&heap, object).keys;
        let has_index = |heap: &Heap| {
            heap.arenas
                .key_lists
                .get(list)
                .unwrap()
                .index
                .get()
                .is_some()
        };
        // Building the object looked up the keys of its shapes already.
        heap.get_own_property(object, key).unwrap();
        heap.get_own_property(object, key).unwrap();
        assert!(has_index(&heap));
        // A list of at most eight keys has none.
        let small = object_with(&mut heap, None, &["a", "b", "c"]);
        let a = heap.key_from_str("a").unwrap();
        for _ in 0..3 {
            heap.get_own_property(small, a).unwrap();
        }
        let small_list = shared(&heap, small).keys;
        assert!(
            heap.arenas
                .key_lists
                .get(small_list)
                .unwrap()
                .index
                .get()
                .is_none()
        );
        let missing = heap.key_from_str("zz").unwrap();
        assert_eq!(heap.get_own_property(object, missing).unwrap(), None);
        assert!(heap.get_own_property(object, key).unwrap().is_some());
    }

    #[test]
    fn prefix_shapes_share_one_index() {
        let mut heap = Heap::new(HeapConfig::default());
        let names: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let long = object_with(&mut heap, None, &refs);
        // Shapes of 10 and 12 keys: prefixes of the same list.
        let short = object_with(&mut heap, None, &refs[..10]);
        let medium = object_with(&mut heap, None, &refs[..12]);
        let list = shared(&heap, long).keys;
        assert_eq!(shared(&heap, short).keys, list);
        assert_eq!(shared(&heap, medium).keys, list);
        let (k5, k10, k15) = (
            heap.key_from_str("k5").unwrap(),
            heap.key_from_str("k10").unwrap(),
            heap.key_from_str("k15").unwrap(),
        );
        for object in [long, short, medium, long, short, medium] {
            assert!(heap.get_own_property(object, k5).unwrap().is_some());
        }
        // A key beyond the shape's length is absent, with the index built.
        assert!(heap.get_own_property(short, k10).unwrap().is_none());
        assert!(heap.get_own_property(medium, k10).unwrap().is_some());
        assert!(heap.get_own_property(medium, k15).unwrap().is_none());
        assert!(heap.get_own_property(long, k15).unwrap().is_some());
        assert_eq!(heap.arenas.key_lists.len(), 1);
        assert!(
            heap.arenas
                .key_lists
                .get(list)
                .unwrap()
                .index
                .get()
                .is_some()
        );
        // Extending the list updates the index.
        let k20 = heap.key_from_str("k20").unwrap();
        let longer = object_with(&mut heap, None, &[&refs[..], &["k20"]].concat());
        assert_eq!(shared(&heap, longer).keys, list);
        assert!(heap.get_own_property(longer, k20).unwrap().is_some());
        assert!(heap.get_own_property(long, k20).unwrap().is_none());
    }

    #[test]
    fn root_shapes_are_per_prototype() {
        let mut heap = Heap::new(HeapConfig::default());
        let proto = heap.new_object(None).unwrap();
        let a = heap.new_object(Some(proto)).unwrap();
        let b = heap.new_object(Some(proto)).unwrap();
        let c = heap.new_object(None).unwrap();
        let shape = |heap: &Heap, o| heap.object(o).unwrap().shape;
        assert_eq!(shape(&heap, a), shape(&heap, b));
        assert_eq!(shape(&heap, c), shape(&heap, proto));
        assert_ne!(shape(&heap, a), shape(&heap, c));
        assert_eq!(heap.root_shapes.len(), 2);
    }
}
