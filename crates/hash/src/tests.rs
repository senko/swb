//! Tests of the keyed hash.

use super::*;

/// Builders with secrets that do not change from run to run.
fn builders() -> impl Iterator<Item = BuildKeyed> {
    let mut state = 1_u64;
    let mut next = move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        fold(state, 0xD1B5_4A32_D192_ED03)
    };
    (0..32).map(move |_| BuildKeyed {
        start: next(),
        factor: next() | 1,
    })
}

/// How many different values `hashes` have in the low 12 bits, which choose the
/// place in a table, and in the high 19, of which the tables keep 7.
fn places(hashes: &[u64]) -> [usize; 2] {
    [0, 45].map(|shift| {
        hashes
            .iter()
            .map(|hash| hash >> shift & 0x7_FFFF & if shift == 0 { 0xFFF } else { !0 })
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    })
}

/// 4,096 random values have about 2,590 different ones in 12 bits and 4,080 in 19.
fn assert_spread(hashes: &[u64], what: &str) {
    assert_eq!(hashes.len(), 4096);
    let [low, high] = places(hashes);
    assert!(low > 2300 && high > 3900, "{what}: {low}, {high}");
}

#[test]
fn numbers_with_any_distance_spread() {
    for build in builders() {
        for shift in 0..=52 {
            let hashes: Vec<u64> = (0..4096_u64).map(|i| build.hash_one(i << shift)).collect();
            assert_spread(&hashes, &format!("{build:?}, distance 1 << {shift}"));
        }
        let doubles: Vec<u64> = (0..4096)
            .map(|i| build.hash_one(f64::from(i).to_bits()))
            .collect();
        assert_spread(&doubles, "doubles");
        let pairs: Vec<u64> = (0..4096_u32)
            .map(|i| build.hash_one((i >> 6, i & 63)))
            .collect();
        assert_spread(&pairs, "pairs");
    }
}

#[test]
fn names_with_a_counter_spread() {
    for build in builders() {
        for name in ["a", "name-", "a-long-class-name-with-a-number--"] {
            let hashes: Vec<u64> = (0..4096)
                .map(|i| build.hash_one(format!("{name}{i}")))
                .collect();
            assert_spread(&hashes, name);
        }
    }
}

/// Texts that differ in the bits that a multiply and rotate hash with a known
/// factor cancels: bit 63 of one word and bit 4 of the next.
#[test]
fn differences_do_not_cancel() {
    for build in builders() {
        for distance in [1, 2] {
            let hashes: Vec<u64> = (0..4096_u32)
                .map(|pattern| {
                    let mut words = [0x6161_6161_6161_6161_u64; 48];
                    for bit in 0..12 {
                        if pattern >> bit & 1 == 1 {
                            words[4 * bit] ^= 1 << 63;
                            words[4 * bit + distance] ^= 1 << 4;
                        }
                    }
                    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
                    build.hash_one(bytes)
                })
                .collect();
            assert_spread(&hashes, "patterns");
        }
    }
}

/// The ends of texts of all lengths count, also zeros, and no byte is read twice
/// or left out.
#[test]
fn every_byte_and_the_length_count() {
    for build in builders().take(4) {
        let mut hashes = std::collections::BTreeSet::new();
        let mut count = 0;
        let mut add = |text: &[u8]| {
            let mut hasher = build.build_hasher();
            hasher.write(text);
            count += 1;
            hashes.insert(hasher.finish())
        };
        assert!(add(&[]));
        for len in 1..50 {
            for fill in [0, 1, b'a'] {
                let text = vec![fill; len];
                assert!(add(&text), "{len} times {fill}");
                // (From the second byte: one `x` alone is the same text for
                // every `fill`.)
                for at in 1..len {
                    let mut other = text.clone();
                    other[at] = b'x';
                    assert!(add(&other), "{len} times {fill}, x at {at}");
                }
            }
        }
        assert_eq!(hashes.len(), count);
    }
}

#[test]
fn blocks_and_a_rest_are_one_text() {
    let text: Vec<u8> = (0..100).collect();
    for len in 0..=text.len() {
        let mut whole = Keyed::default();
        whole.write(&text[..len]);
        let mut parts = Keyed::default();
        let (blocks, rest) = text[..len].as_chunks();
        for block in blocks {
            parts.write_block(block);
        }
        parts.write(rest);
        assert_eq!(whole.finish(), parts.finish());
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

#[test]
fn fingerprints_are_equal_in_the_process_and_tables_differ() {
    let one = fingerprint("name");
    let on_another_thread = std::thread::spawn(|| fingerprint("name"));
    assert_eq!(one, on_another_thread.join().unwrap());
    assert_ne!(one, fingerprint("Name"));
    let tables: [BuildKeyed; 2] = std::array::from_fn(|_| BuildKeyed::default());
    assert_ne!(tables[0].hash_one("name"), tables[1].hash_one("name"));
}
