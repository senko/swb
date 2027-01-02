//! The hash of swb's tables (ADR 0083): [`HashMap`] and [`HashSet`] are the
//! tables of the standard library with a keyed hash that is several times
//! faster than its default, `SipHash`.
//!
//! **Rule.** The crates in which a page's content decides about the number of
//! hashes use these types for all tables. There is no second, cheaper hash for
//! keys that a page cannot choose: this one costs two multiplications for an
//! integer, and nobody has to decide whether a page can choose a key (`Map`
//! keys, timer ids and `z-index` are integers that it chooses).
//!
//! **The hash.** The state and eight or sixteen bytes of the key, combined with
//! two secret random numbers, are multiplied to 128 bits, and the two halves
//! are combined ("folded multiply", a known construction). Both factors depend
//! on a secret, so the difference of two keys cannot be undone by a later word
//! without the secret. (A multiplication by a known constant that keeps the low
//! half has differences that cancel for every start value.) It has no proof
//! like that of `SipHash`. The tables compare the keys after the hash, so a
//! collision costs time and never gives a wrong result.
//!
//! **Order.** The secrets are random per process, as those of the standard
//! library are, so the order of a table differs from run to run and must not
//! reach a result.
//!
//! [`Keyed`] is also for fingerprints: numbers that stand for a larger value.
//! They are equal only within one process.

use std::cell::Cell;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::sync::LazyLock;

/// A map with the keyed hash. Make one with `HashMap::default()`.
pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildKeyed>;

/// A set with the keyed hash. Make one with `HashSet::default()`.
pub type HashSet<K> = std::collections::HashSet<K, BuildKeyed>;

/// A map with room for `capacity` entries.
pub fn map_with_capacity<K, V>(capacity: usize) -> HashMap<K, V> {
    HashMap::with_capacity_and_hasher(capacity, BuildKeyed::default())
}

/// A set with room for `capacity` values.
pub fn set_with_capacity<K>(capacity: usize) -> HashSet<K> {
    HashSet::with_capacity_and_hasher(capacity, BuildKeyed::default())
}

/// Builds the [`Keyed`] hashers of one table.
#[derive(Clone, Copy, Debug)]
pub struct BuildKeyed {
    start: u64,
    factor: u64,
}

impl BuildKeyed {
    /// The secrets of the process.
    #[inline]
    fn of_the_process() -> Self {
        static SECRETS: LazyLock<BuildKeyed> = LazyLock::new(|| {
            let random = RandomState::new();
            BuildKeyed {
                start: random.hash_one(1_u64),
                // Odd, so never zero.
                factor: random.hash_one(2_u64) | 1,
            }
        });
        *SECRETS
    }
}

impl Default for BuildKeyed {
    /// For a new table: each has another start value. With the same one, a table
    /// that is filled in the order of another one fills one end first, and its
    /// probes get longer (a copy of 300,000 numbers took more than three times as
    /// long).
    #[inline]
    fn default() -> Self {
        thread_local!(static TABLES: Cell<u64> = const { Cell::new(0) });
        let secrets = Self::of_the_process();
        // (A table that is made while the thread ends gets the first value.)
        let number = TABLES
            .try_with(|tables| tables.replace(tables.get().wrapping_add(1)))
            .unwrap_or(0);
        BuildKeyed {
            start: fold(secrets.start ^ number, secrets.factor),
            factor: secrets.factor,
        }
    }
}

impl BuildHasher for BuildKeyed {
    type Hasher = Keyed;

    #[inline]
    fn build_hasher(&self) -> Keyed {
        Keyed {
            state: self.start,
            secrets: *self,
        }
    }
}

/// The hasher (see the crate comment).
#[derive(Clone, Copy, Debug)]
pub struct Keyed {
    state: u64,
    secrets: BuildKeyed,
}

impl Default for Keyed {
    /// For a fingerprint: the same for all in the process.
    #[inline]
    fn default() -> Self {
        BuildKeyed::of_the_process().build_hasher()
    }
}

/// The hash of `value` for a fingerprint: equal values have the same one
/// everywhere in the process.
#[inline]
pub fn fingerprint(value: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = Keyed::default();
    value.hash(&mut hasher);
    hasher.finish()
}

/// The product of `a` and `b`, its halves combined.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> 64) as u64)
}

/// At most seven bytes as a number, the first one lowest, and a one above the
/// last one. So no two texts give the same number, also not if one of them ends
/// in zeros.
#[inline]
fn last_word(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    // (The two halves of a word overlap in equal bytes.)
    let word = if let (Some(first), Some(last)) =
        (bytes.first_chunk::<4>(), bytes.last_chunk::<4>())
    {
        u64::from(u32::from_le_bytes(*first))
            | u64::from(u32::from_le_bytes(*last)) << (8 * (len - 4))
    } else if let (Some(first), Some(last)) = (bytes.first_chunk::<2>(), bytes.last_chunk::<2>()) {
        u64::from(u16::from_le_bytes(*first))
            | u64::from(u16::from_le_bytes(*last)) << (8 * (len - 2))
    } else {
        bytes.first().map_or(0, |&byte| u64::from(byte))
    };
    word | 1 << (8 * len)
}

impl Keyed {
    #[inline]
    fn words(&mut self, low: u64, high: u64) {
        self.state = fold(self.state ^ low, self.secrets.factor ^ high);
    }

    /// Adds sixteen bytes of a longer text. [`Hasher::write`] with the rest, which
    /// can be empty, ends the text: the result is that of one `write` of the
    /// whole.
    #[inline]
    pub fn write_block(&mut self, bytes: &[u8; 16]) {
        let number = u128::from_le_bytes(*bytes);
        self.words(number as u64, (number >> 64) as u64);
    }
}

impl Hasher for Keyed {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (blocks, rest) = bytes.as_chunks::<16>();
        for block in blocks {
            self.write_block(block);
        }
        match rest.split_first_chunk::<8>() {
            Some((low, high)) => self.words(u64::from_le_bytes(*low), last_word(high)),
            None => self.words(last_word(rest), 0),
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.words(value, 0);
    }

    #[inline]
    fn write_u128(&mut self, value: u128) {
        self.words(value as u64, (value >> 64) as u64);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    /// One more step: after the last word alone, numbers with a common distance
    /// would share the low bits with some secrets.
    #[inline]
    fn finish(&self) -> u64 {
        fold(self.state ^ self.secrets.start, self.secrets.factor)
    }
}

#[cfg(test)]
mod tests;
