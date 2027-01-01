//! Arenas of heap slots and the typed handles into them (ADR 0026
//! section 8, memo 4.4).
//!
//! An arena is a vector of slots. A slot holds the data of one heap
//! thing or is free. A handle ([`Gc`]) is the slot index and the slot's
//! generation at the time of the allocation. Freeing a slot increments
//! its generation, so every older handle to it becomes stale. Every
//! access compares the generations; a stale handle gives an internal
//! error, never a panic and never the data of another thing.
//!
//! A slot whose generation reaches `u32::MAX` is retired: it is never
//! reused, so generations never wrap around.
//!
//! Memory rule (ADR 0026 section 8): the heap limit bounds the capacity of
//! the slot vectors, free slots included, not only the live slots. After a
//! sweep, [`Arena::sweep`] truncates the trailing free slots and shrinks
//! the vector when more than half of its capacity is unused. Free slots
//! inside the vector stay (they are reused, the lowest index first). One bit
//! per slot says whether it is in use, so a collection passes 64 free slots
//! with one test. A truncated slot leaves its
//! generation behind in `floor`, so a new slot at the same index never
//! accepts an old handle.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU64;

use crate::error::{Error, InternalError, Result, Termination};

/// A handle to a heap thing of type `T`: a slot index and a generation.
///
/// Handles are plain data (`Copy`, 8 bytes). A handle keeps nothing
/// alive: the thing lives while the collector can reach it from a root
/// (ADR 0026 section 8).
///
/// The two numbers are one word (the index in its low half), so that a
/// handle is written and read at once: a processor that reads a word
/// which two stores of half a word just wrote has to wait for both. The
/// word is not zero (generations start at 1), so an `Option` of a handle
/// has the size of the handle. The alignment of 4 keeps the structures
/// that hold handles beside small numbers small.
#[repr(Rust, packed(4))]
pub struct Gc<T> {
    bits: NonZeroU64,
    kind: PhantomData<fn() -> T>,
}

impl<T> Gc<T> {
    /// A handle for the slot `index` in the generation `generation`, which
    /// is not 0. (With 0, the handle can be one that fits no slot.)
    pub(crate) const fn new(index: u32, generation: u32) -> Self {
        let bits = match NonZeroU64::new(((generation as u64) << 32) | index as u64) {
            Some(bits) => bits,
            None => NonZeroU64::MAX,
        };
        Gc {
            bits,
            kind: PhantomData,
        }
    }

    /// The handle with the word `bits` of another one ([`Gc::bits`]).
    #[inline]
    pub(crate) const fn from_bits(bits: u64) -> Option<Self> {
        match NonZeroU64::new(bits) {
            Some(bits) => Some(Gc {
                bits,
                kind: PhantomData,
            }),
            None => None,
        }
    }

    /// The handle as one word, for a structure that packs it.
    #[inline]
    pub(crate) const fn bits(self) -> u64 {
        self.bits.get()
    }

    /// The slot index.
    pub const fn index(self) -> u32 {
        self.bits.get() as u32
    }

    /// The generation of the slot when the thing was allocated.
    pub const fn generation(self) -> u32 {
        (self.bits.get() >> 32) as u32
    }
}

impl<T> Clone for Gc<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Gc<T> {}

impl<T> PartialEq for Gc<T> {
    fn eq(&self, other: &Self) -> bool {
        self.bits.get() == other.bits.get()
    }
}

impl<T> Eq for Gc<T> {}

impl<T> Hash for Gc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.bits.get());
    }
}

impl<T> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Gc({}#{})", self.index(), self.generation())
    }
}

/// The index that no slot has, so that the number of slots fits in `u32`.
const NO_SLOT: u32 = u32::MAX;

struct Slot<T> {
    generation: u32,
    state: State<T>,
}

enum State<T> {
    Live(T),
    Free,
    /// The generation is exhausted; the slot is never used again.
    Retired,
}

/// The slots of one kind of heap thing.
pub(crate) struct Arena<T> {
    /// The kind name, for error messages.
    name: &'static str,
    slots: Vec<Slot<T>>,
    /// One bit per slot: set when the slot is not free (live or retired)
    /// or in `free_bits`. The bits above the number of slots are clear.
    used: Vec<u64>,
    /// The free slots of the word of `used` before `next_word`, to be
    /// given out.
    free_bits: u64,
    /// The first word of `used` whose free slots were not given out since
    /// the last sweep.
    next_word: usize,
    live: usize,
    /// The generation of slots created by growing the vector: at least
    /// the generation of every slot that a sweep truncated.
    floor: u32,
}

impl<T> Arena<T> {
    /// An empty arena; `name` shows in the messages of the heap.
    pub(crate) const fn new(name: &'static str) -> Self {
        Arena {
            name,
            slots: Vec::new(),
            used: Vec::new(),
            free_bits: 0,
            next_word: 0,
            live: 0,
            floor: 1,
        }
    }

    /// The bytes that one slot costs, without the data it owns.
    pub(crate) const fn slot_size() -> usize {
        size_of::<Slot<T>>()
    }

    /// The number of live slots.
    pub(crate) fn len(&self) -> usize {
        self.live
    }

    /// The number of slots, live or not (the size of the mark bits).
    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// The bytes of all slots below the length, live or free, which the
    /// heap limit counts (the data the slots own is counted separately).
    /// The reserved capacity above the length is not counted: its pages
    /// become resident only when slots are written, so counting it would
    /// end scripts with only half the limit in use after the vector
    /// doubles. The sweep gives back the free slots at the end.
    pub(crate) fn slot_bytes(&self) -> usize {
        self.slots.len() * Self::slot_size()
    }

    /// The part of [`Arena::slot_bytes`] that holds no live thing.
    pub(crate) fn free_bytes(&self) -> usize {
        self.slots.len().saturating_sub(self.live) * Self::slot_size()
    }

    fn stale(&self) -> Error {
        Error::Internal(InternalError::StaleHandle(self.name))
    }

    /// Stores `value` in a free slot and returns its handle.
    pub(crate) fn insert(&mut self, value: T) -> Result<Gc<T>> {
        if self.free_bits == 0 && !self.take_free_word() {
            return self.grow(value);
        }
        let index = (self.next_word * 64 - 64) as u32 + self.free_bits.trailing_zeros();
        let slot = self
            .slots
            .get_mut(index as usize)
            .ok_or(Error::invariant("a free bit outside the arena"))?;
        let State::Free = slot.state else {
            return Err(Error::invariant("a free bit of a used slot"));
        };
        self.free_bits &= self.free_bits - 1;
        slot.state = State::Live(value);
        self.live += 1;
        Ok(Gc::new(index, slot.generation))
    }

    /// Takes the free slots of the next word that has some into
    /// `free_bits`; `false` when there is no free slot.
    #[inline(never)]
    fn take_free_word(&mut self) -> bool {
        while let Some(word) = self.used.get_mut(self.next_word) {
            let slots = self.slots.len() - self.next_word * 64;
            self.next_word += 1;
            let valid = if slots < 64 {
                (1 << slots) - 1
            } else {
                u64::MAX
            };
            self.free_bits = !*word & valid;
            if self.free_bits != 0 {
                *word |= valid;
                return true;
            }
        }
        false
    }

    /// Stores `value` in a new slot at the end.
    #[inline(never)]
    fn grow(&mut self, value: T) -> Result<Gc<T>> {
        let index = u32::try_from(self.slots.len())
            .ok()
            .filter(|&index| index != NO_SLOT)
            .ok_or(Termination::OutOfMemory)?;
        self.slots.try_reserve(1)?;
        let (word, bit) = (self.slots.len() / 64, self.slots.len() % 64);
        if word == self.used.len() {
            self.used.try_reserve(1)?;
            self.used.push(0);
        }
        if let Some(word) = self.used.get_mut(word) {
            *word |= 1 << bit;
        }
        let generation = self.floor;
        self.slots.push(Slot {
            generation,
            state: State::Live(value),
        });
        self.live += 1;
        Ok(Gc::new(index, generation))
    }

    /// The data of a live handle.
    #[inline]
    pub(crate) fn get(&self, handle: Gc<T>) -> Result<&T> {
        match self.slots.get(handle.index() as usize) {
            Some(Slot {
                generation,
                state: State::Live(value),
            }) if *generation == handle.generation() => Ok(value),
            _ => Err(self.stale()),
        }
    }

    /// The data of a live handle, for writing.
    #[inline]
    pub(crate) fn get_mut(&mut self, handle: Gc<T>) -> Result<&mut T> {
        let name = self.name;
        match self.slots.get_mut(handle.index() as usize) {
            Some(Slot {
                generation,
                state: State::Live(value),
            }) if *generation == handle.generation() => Ok(value),
            _ => Err(Error::Internal(InternalError::StaleHandle(name))),
        }
    }

    /// Gives the live slot of `handle` its next generation: every handle to
    /// it is stale from now on, except the one that this returns. `None`,
    /// with nothing changed, when the slot has no generation left.
    pub(crate) fn renew(&mut self, handle: Gc<T>) -> Result<Option<Gc<T>>> {
        self.get(handle)?;
        let Some(slot) = self.slots.get_mut(handle.index() as usize) else {
            return Err(Error::Internal(InternalError::StaleHandle(self.name)));
        };
        if slot.generation >= u32::MAX - 1 {
            return Ok(None);
        }
        slot.generation += 1;
        Ok(Some(Gc::new(handle.index(), slot.generation)))
    }

    /// Whether the handle refers to a live slot.
    pub(crate) fn contains(&self, handle: Gc<T>) -> bool {
        self.get(handle).is_ok()
    }

    /// The data at a slot index if the slot is live, with no generation
    /// check (the marker checked it when it set the mark bit).
    #[inline]
    pub(crate) fn at(&self, index: u32) -> Option<&T> {
        match self.slots.get(index as usize) {
            Some(Slot {
                state: State::Live(value),
                ..
            }) => Some(value),
            _ => None,
        }
    }

    /// The data at a slot index if the slot is live, for writing, with no
    /// generation check (the sweep of the weak objects, which the marker
    /// found live).
    #[inline]
    pub(crate) fn at_mut(&mut self, index: u32) -> Option<&mut T> {
        match self.slots.get_mut(index as usize) {
            Some(Slot {
                state: State::Live(value),
                ..
            }) => Some(value),
            _ => None,
        }
    }

    /// The handle of the live slot at an index.
    pub(crate) fn handle_at(&self, index: u32) -> Option<Gc<T>> {
        match self.slots.get(index as usize) {
            Some(Slot {
                generation,
                state: State::Live(_),
            }) => Some(Gc::new(index, *generation)),
            _ => None,
        }
    }

    /// The live slots with their indices.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| match &slot.state {
                State::Live(value) => Some((index as u32, value)),
                _ => None,
            })
    }

    /// Frees every live slot whose mark bit is clear: drops its data and
    /// increments its generation. Returns the number of freed slots and the
    /// bytes of the data that surviving slots own (`size` of the data; the
    /// slots themselves are counted by [`Arena::slot_bytes`]). Then gives
    /// back the trailing free slots.
    ///
    /// The walk is over the words of `used`, so 64 slots that are free cost
    /// one test: a burst of garbage that left a large arena does not make the
    /// later sweeps slow.
    pub(crate) fn sweep(&mut self, marks: &MarkBits, size: impl Fn(&T) -> usize) -> (usize, usize) {
        let mut freed = 0;
        let mut live_bytes = 0;
        // The slots that were not given out are free.
        if self.free_bits != 0
            && let Some(word) = self.used.get_mut(self.next_word - 1)
        {
            *word &= !self.free_bits;
        }
        self.free_bits = 0;
        self.next_word = 0;
        for (at, word) in self.used.iter_mut().enumerate() {
            let marked = marks.words.get(at).copied().unwrap_or(0);
            let mut left = *word;
            while left != 0 {
                let bit = left.trailing_zeros();
                left &= left - 1;
                let Some(slot) = self.slots.get_mut(at * 64 + bit as usize) else {
                    break;
                };
                let State::Live(value) = &slot.state else {
                    continue;
                };
                if marked & (1 << bit) != 0 {
                    live_bytes += size(value);
                    continue;
                }
                slot.generation = slot.generation.wrapping_add(1);
                if slot.generation == u32::MAX {
                    slot.state = State::Retired;
                } else {
                    slot.state = State::Free;
                    *word &= !(1 << bit);
                }
                freed += 1;
            }
        }
        self.live -= freed;
        self.trim_tail();
        (freed, live_bytes)
    }

    /// Truncates the trailing free slots and shrinks the vectors when more
    /// than half of the capacity is unused.
    fn trim_tail(&mut self) {
        let mut len = self.slots.len();
        let mut floor = self.floor;
        while let Some(Slot {
            generation,
            state: State::Free,
        }) = len.checked_sub(1).and_then(|last| self.slots.get(last))
            && *generation < u32::MAX - 1
        {
            floor = floor.max(*generation);
            len -= 1;
        }
        if len < self.slots.len() {
            self.slots.truncate(len);
            self.used.truncate(len.div_ceil(64));
            self.floor = floor;
        }
        if self.slots.capacity() > 64 && self.slots.capacity() / 2 > self.slots.len() {
            self.slots
                .shrink_to(self.slots.len() + self.slots.len() / 4);
            self.used.shrink_to(self.used.len() + self.used.len() / 4);
        }
    }
}

/// Mark bits beside an arena: one bit per slot.
#[derive(Default)]
pub(crate) struct MarkBits {
    words: Vec<u64>,
}

impl MarkBits {
    /// Clears all bits and makes room for `len` slots.
    pub(crate) fn reset(&mut self, len: usize) {
        self.words.clear();
        self.words.resize(len.div_ceil(64), 0);
    }

    /// Sets the bit of `index`; returns whether it was clear before.
    #[inline]
    pub(crate) fn set(&mut self, index: usize) -> bool {
        match self.words.get_mut(index / 64) {
            Some(word) => {
                let bit = 1u64 << (index % 64);
                let was_clear = *word & bit == 0;
                *word |= bit;
                was_clear
            }
            None => false,
        }
    }

    /// Whether the bit of `index` is set.
    #[inline]
    pub(crate) fn get(&self, index: usize) -> bool {
        self.words
            .get(index / 64)
            .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freed_slots_make_old_handles_stale() {
        let mut arena = Arena::new("test");
        let a = arena.insert(1u32).unwrap();
        let b = arena.insert(2u32).unwrap();
        let mut marks = MarkBits::default();
        marks.reset(arena.capacity());
        marks.set(b.index() as usize);
        let (freed, _) = arena.sweep(&marks, |_| 0);
        assert_eq!(freed, 1);
        assert_eq!(
            arena.get(a),
            Err(Error::Internal(InternalError::StaleHandle("test")))
        );
        assert_eq!(arena.get(b), Ok(&2));
        // The slot is reused with a new generation; the old handle stays
        // stale.
        let c = arena.insert(3u32).unwrap();
        assert_eq!(c.index(), a.index());
        assert_ne!(c.generation(), a.generation());
        assert!(arena.get(a).is_err());
        assert_eq!(arena.get(c), Ok(&3));
        assert_eq!(arena.len(), 2);
    }

    /// Free slots across the words of the bits: the sweep frees the right
    /// ones, they are used again from the lowest index on, and the free
    /// ones at the end are given back.
    #[test]
    fn free_slots_are_reused_from_the_lowest_index() {
        let mut arena = Arena::new("test");
        let handles: Vec<_> = (0..200u32).map(|n| arena.insert(n).unwrap()).collect();
        let kept = [3, 63, 64, 130];
        let mut marks = MarkBits::default();
        marks.reset(arena.capacity());
        for index in kept {
            marks.set(index);
        }
        assert_eq!(arena.sweep(&marks, |_| 1), (196, 4));
        assert_eq!((arena.len(), arena.capacity()), (4, 131));
        for (index, handle) in handles.iter().enumerate() {
            assert_eq!(arena.contains(*handle), kept.contains(&index), "{index}");
        }
        // The same again: the walk passes the free slots.
        assert_eq!(arena.sweep(&marks, |_| 1), (0, 4));
        let mut expected = (0..200).filter(|index| !kept.contains(index));
        for n in 0..150 {
            let handle = arena.insert(n).unwrap();
            assert_eq!(Some(handle.index() as usize), expected.next());
            assert_eq!(arena.get(handle), Ok(&n));
            let old = handles[handle.index() as usize];
            assert!(arena.get(old).is_err());
        }
        assert_eq!((arena.len(), arena.capacity()), (154, 154));
        // A sweep after only some of the free slots of a word were used.
        let mut marks = MarkBits::default();
        marks.reset(arena.capacity());
        marks.set(100);
        assert_eq!(arena.sweep(&marks, |_| 1), (153, 1));
        arena.insert(7).unwrap();
        arena.insert(8).unwrap();
        assert_eq!(arena.sweep(&marks, |_| 1), (2, 1));
        assert_eq!(arena.insert(9).unwrap().index(), 0);
        let marks = MarkBits::default();
        assert_eq!(arena.sweep(&marks, |_| 1), (2, 0));
        assert_eq!((arena.len(), arena.capacity()), (0, 0));
    }

    #[test]
    fn exhausted_generations_retire_the_slot() {
        let mut arena = Arena::new("test");
        let a = arena.insert(1u8).unwrap();
        if let Some(slot) = arena.slots.get_mut(0) {
            slot.generation = u32::MAX - 1;
        }
        let marks = MarkBits::default();
        arena.sweep(&marks, |_| 0);
        let b = arena.insert(2u8).unwrap();
        assert_ne!(b.index(), a.index());
        assert!(arena.get(a).is_err());
        assert!(arena.at(0).is_none());
    }

    #[test]
    fn a_renewed_slot_has_one_valid_handle() {
        let mut arena = Arena::new("test");
        let a = arena.insert(1u8).unwrap();
        let b = arena.renew(a).unwrap().unwrap();
        assert!(arena.get(a).is_err());
        assert_eq!(arena.get(b), Ok(&1));
        assert!(arena.renew(a).is_err());
        arena.slots[0].generation = u32::MAX - 1;
        let last = Gc::new(0, u32::MAX - 1);
        assert_eq!(arena.renew(last), Ok(None));
        assert_eq!(arena.get(last), Ok(&1));
    }

    #[test]
    fn handles_out_of_range_are_stale() {
        let arena: Arena<u8> = Arena::new("test");
        assert!(arena.get(Gc::new(5, 0)).is_err());
    }
}
