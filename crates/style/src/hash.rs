//! Hash maps and sets for the tables that the cascade reads for each element:
//! the rule buckets, the keys of the invalidation index, custom properties and
//! sets of nodes.
//!
//! The default hasher of the standard library (`SipHash`) took a third of a
//! restyle (M30 step 8b). This one multiplies 64-bit words to 128 bits and folds
//! the two halves, a known construction. Class names come from the network: the
//! two keys are random per process, so that a page cannot make names that
//! collide, and they enter every multiplication.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::LazyLock;

/// A map with the keyed hasher.
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, BuildKeyed>;

/// A set with the keyed hasher.
pub(crate) type HashSet<K> = std::collections::HashSet<K, BuildKeyed>;

/// Builds [`Keyed`] hashers with the keys of the process.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BuildKeyed {
    keys: [u64; 2],
}

impl Default for BuildKeyed {
    fn default() -> Self {
        static KEYS: LazyLock<[u64; 2]> = LazyLock::new(|| {
            // (Odd: a key is never zero.)
            [0, 1].map(|i: u64| RandomState::new().hash_one(i) | 1)
        });
        BuildKeyed { keys: *KEYS }
    }
}

impl BuildHasher for BuildKeyed {
    type Hasher = Keyed;

    fn build_hasher(&self) -> Keyed {
        let [state, key] = self.keys;
        Keyed { state, key }
    }
}

/// See the module comment.
pub(crate) struct Keyed {
    state: u64,
    key: u64,
}

/// The product of `a` and `b`, its halves folded.
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> 64) as u64)
}

/// The first eight bytes of `bytes` as a word; missing ones are zero.
fn word(bytes: &[u8]) -> u64 {
    if let Some(bytes) = bytes.first_chunk::<8>() {
        return u64::from_le_bytes(*bytes);
    }
    let mut word = [0; 8];
    for (to, from) in word.iter_mut().zip(bytes) {
        *to = *from;
    }
    u64::from_le_bytes(word)
}

impl Hasher for Keyed {
    fn write(&mut self, bytes: &[u8]) {
        // The length tells apart strings that differ in zero bytes at the end.
        self.state = self.state.wrapping_add(bytes.len() as u64);
        for block in bytes.chunks(16) {
            let (low, high) = block.split_at(block.len().min(8));
            self.state = fold(self.state ^ word(low), self.key ^ word(high));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.state = fold(self.state ^ value, self.key);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    fn finish(&self) -> u64 {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_all_lengths_differ() {
        let names: Vec<String> = (0..40)
            .flat_map(|n| ["a", "b", "\0"].map(|c| c.repeat(n)))
            .collect();
        let build = BuildKeyed::default();
        let mut hashes: Vec<u64> = names.iter().map(|n| build.hash_one(n.as_str())).collect();
        hashes.sort_unstable();
        hashes.dedup();
        // The three empty names are the same one.
        assert_eq!(hashes.len(), names.len() - 2);
    }

    /// The low bits choose the place in a table, the high bits tell apart the
    /// entries there: both depend on a small key.
    #[test]
    fn small_numbers_spread() {
        let build = BuildKeyed::default();
        for shift in [0, 57] {
            let places: HashSet<u64> = (0..4096_u32)
                .map(|i| build.hash_one(i) >> shift & 127)
                .collect();
            assert!(places.len() > 100, "{}", places.len());
        }
    }

    #[test]
    fn a_borrowed_name_finds_an_owned_one() {
        let mut map: HashMap<Box<str>, u32> = HashMap::default();
        for i in 0..1000 {
            map.insert(format!("name-{i}").into(), i);
        }
        assert_eq!(map.get("name-700"), Some(&700));
        assert_eq!(map.get("name-7000"), None);
    }
}
