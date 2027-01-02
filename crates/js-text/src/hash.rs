//! The engine's two keyed hashes.
//!
//! [`KeyedHasher`] is for tables whose keys are small integers or handles:
//! the scope analysis (scope and name ids) and the heap (transitions, root
//! shapes, shape and dictionary indices). The keys are indices that the
//! engine assigns, not text from the network, so a multiply-rotate hash is
//! enough. Its key is random per process.
//!
//! [`TextHash`] is for the content of strings, which a page chooses (the
//! atom table, `Map` and `Set`; ADR 0026 sections 7 and 20; the names and
//! the string constants of a compile, [`TextMap`]).

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;

use crate::Str16;

/// A map with the keyed hasher.
pub type KeyedMap<K, V> = HashMap<K, V, BuildKeyedHasher>;

/// Builds [`KeyedHasher`]s with the process's random key.
#[derive(Clone, Copy, Debug)]
pub struct BuildKeyedHasher {
    key: u64,
}

impl Default for BuildKeyedHasher {
    fn default() -> Self {
        static KEY: OnceLock<u64> = OnceLock::new();
        let key = *KEY.get_or_init(|| RandomState::new().hash_one(0x5EED_u64));
        BuildKeyedHasher { key }
    }
}

impl BuildHasher for BuildKeyedHasher {
    type Hasher = KeyedHasher;

    fn build_hasher(&self) -> KeyedHasher {
        KeyedHasher(self.key)
    }
}

/// A multiply-rotate hasher over 64-bit words, with a final mix.
pub struct KeyedHasher(u64);

impl KeyedHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95);
    }
}

impl Hasher for KeyedHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn write_isize(&mut self, value: isize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        // The final mix of MurmurHash3, so that the high bits (which the
        // table uses for its control bytes) depend on all input bits.
        let mut x = self.0;
        x ^= x >> 33;
        x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        x ^= x >> 33;
        x
    }
}

/// A hash of text with a random key, against pages that choose strings
/// which collide.
///
/// It takes eight bytes at a time: the state and the word, combined,
/// times a secret number, and the two halves of the 128-bit product
/// combined. Each bit of the state after a step depends on all bits before
/// it and on the secret factor, so the difference of two texts cannot be
/// undone by a later word without the key. (A multiplication by a known
/// constant that keeps the low half, as in [`KeyedHasher`], has differences
/// that cancel for every key.)
#[derive(Clone, Copy, Debug)]
pub struct TextHash {
    start: u64,
    factor: u64,
}

impl TextHash {
    /// A hash with a new random key.
    pub fn random() -> Self {
        let random = RandomState::new();
        TextHash {
            start: random.hash_one(1_u64),
            factor: random.hash_one(2_u64) | 1,
        }
    }

    #[inline]
    fn step(self, state: u64, word: u64) -> u64 {
        let product = u128::from(state ^ word) * u128::from(self.factor);
        (product as u64) ^ ((product >> 64) as u64)
    }

    /// The hash of `text`, never 0. Equal content gives the same hash in
    /// both widths.
    #[inline]
    pub fn hash(self, text: Str16<'_>) -> u32 {
        // The length goes first, so that the zeros that fill the last word
        // are no content.
        let state = self.step(self.start, text.len() as u64);
        let state = match text {
            Str16::Latin1(bytes) => self.bytes(state, bytes),
            Str16::Wide(units) => self.wide(state, units),
        };
        ((self.step(state, self.start) >> 32) as u32).max(1)
    }

    #[inline]
    fn bytes(self, mut state: u64, bytes: &[u8]) -> u64 {
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            state = self.step(state, u64::from_le_bytes(word));
        }
        if !rest.is_empty() {
            let word = rest
                .iter()
                .rev()
                .fold(0, |word, &byte| word << 8 | u64::from(byte));
            state = self.step(state, word);
        }
        state
    }

    /// Text of the wide width: as bytes if all units fit, else four units
    /// at a time.
    #[inline(never)]
    fn wide(self, mut state: u64, units: &[u16]) -> u64 {
        let narrow = units.iter().all(|&unit| unit < 256);
        let (per_word, bits) = if narrow { (8, 8) } else { (4, 16) };
        for chunk in units.chunks(per_word) {
            let word = chunk
                .iter()
                .rev()
                .fold(0, |word, &unit| word << bits | u64::from(unit));
            state = self.step(state, word);
        }
        if narrow { state } else { self.step(state, 1) }
    }
}

/// A map whose keys are text that a page chooses, with [`TextHash`].
pub type TextMap<K, V> = HashMap<K, V, BuildTextHasher>;

/// Builds [`TextHasher`]s with a random key of the process.
#[derive(Clone, Copy, Debug)]
pub struct BuildTextHasher(TextHash);

impl Default for BuildTextHasher {
    fn default() -> Self {
        static HASH: OnceLock<TextHash> = OnceLock::new();
        BuildTextHasher(*HASH.get_or_init(TextHash::random))
    }
}

impl BuildHasher for BuildTextHasher {
    type Hasher = TextHasher;

    #[inline]
    fn build_hasher(&self) -> TextHasher {
        TextHasher {
            hash: self.0,
            state: self.0.start,
        }
    }
}

/// [`TextHash`] as a [`Hasher`]: the steps over what the key writes. (The
/// standard keys of text write their length first, as [`TextHash::hash`]
/// does. Keys of different widths are different keys.)
pub struct TextHasher {
    hash: TextHash,
    state: u64,
}

impl Hasher for TextHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.state = self.hash.bytes(self.state, bytes);
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.state = self.hash.step(self.state, value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    #[inline]
    fn write_isize(&mut self, value: isize) {
        self.write_u64(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash.step(self.state, self.hash.start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::String16;

    #[test]
    fn a_text_map_finds_its_texts() {
        let mut map: TextMap<String16, u32> = TextMap::default();
        let build = BuildTextHasher::default();
        let mut hashes = std::collections::HashSet::new();
        let texts = (0..20_000).map(|i| match i % 3 {
            0 => format!("name{i}"),
            1 => format!("{i}"),
            _ => format!("\u{11f}{i}"),
        });
        for (index, text) in texts.clone().enumerate() {
            let text = String16::from(text.as_str());
            hashes.insert(build.hash_one(&text));
            map.insert(text, index as u32);
        }
        for (index, text) in texts.enumerate() {
            let text = String16::from(text.as_str());
            assert_eq!(map.get(&text), Some(&(index as u32)));
        }
        assert_eq!(hashes.len(), 20_000);
        // The zeros that fill the last word are no content.
        assert_ne!(
            build.hash_one("a".as_bytes()),
            build.hash_one("a\0".as_bytes())
        );
        let wide: [&[u16]; 2] = [&[1, 2], &[1, 2, 0]];
        assert_ne!(build.hash_one(wide[0]), build.hash_one(wide[1]));
    }

    #[test]
    fn a_text_hash_sees_the_content_and_not_the_width() {
        let hash = TextHash::random();
        for text in ["", "a", "length", "twelve chars", "sixteen chars ok"] {
            let wide: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(
                hash.hash(Str16::Latin1(text.as_bytes())),
                hash.hash(Str16::Wide(&wide))
            );
        }
        assert_ne!(
            hash.hash(Str16::Latin1(b"a")),
            hash.hash(Str16::Latin1(b"a\0"))
        );
        assert_ne!(
            hash.hash(Str16::Wide(&[0x100, 0x200])),
            hash.hash(Str16::Latin1(&[0x00, 0x01, 0x00, 0x02]))
        );
    }

    #[test]
    fn text_hashes_do_not_collide_in_numbers() {
        // Names with a counter, and texts that differ in the bits that a
        // multiply-rotate hash cancels: bit 63 of one word and bit 4 of the
        // next.
        let hash = TextHash::random();
        let mut seen = std::collections::HashSet::new();
        for i in 0..20_000 {
            seen.insert(hash.hash(Str16::Latin1(format!("name{i}").as_bytes())));
        }
        for pattern in 0..4096_u32 {
            let mut words = [0x6161_6161_6161_6161_u64; 24];
            for (bit, pair) in words.chunks_mut(2).enumerate() {
                if pattern >> bit & 1 == 1 {
                    pair[0] ^= 1 << 63;
                    pair[1] ^= 1 << 4;
                }
            }
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            seen.insert(hash.hash(Str16::Latin1(&bytes)));
        }
        // (Of 24,096 random values of 32 bits, 0.07 pairs are equal.)
        assert!(seen.len() >= 24_096 - 4, "{}", seen.len());
    }

    #[test]
    fn a_keyed_map_stores_integer_and_pair_keys() {
        let mut ids: KeyedMap<u64, u32> = KeyedMap::default();
        for key in 0..1000_u64 {
            ids.insert(key << 32 | (key % 7), key as u32);
        }
        assert_eq!(ids.len(), 1000);
        assert_eq!(ids.get(&(5 << 32 | 5)), Some(&5));
        assert_eq!(ids.get(&6), None);
    }

    #[test]
    fn the_key_is_shared_by_all_builders() {
        let one = BuildKeyedHasher::default();
        let two = BuildKeyedHasher::default();
        assert_eq!(one.hash_one(42_u64), two.hash_one(42_u64));
        assert_ne!(one.hash_one(1_u64), one.hash_one(2_u64));
    }
}
