//! The hash of the content of JavaScript strings (the atom table, `Map` and
//! `Set`; ADR 0026 section 20), made with the keyed hash of [`swb_hash`].
//!
//! The maps whose keys are [`String16`](crate::String16) do not need it: the
//! two widths are different keys there.

use std::hash::Hasher;

use swb_hash::Keyed;

use crate::Str16;

/// The hash of `text`, never 0. Equal content gives the same hash in both
/// widths.
#[inline]
pub fn text_hash(text: Str16<'_>) -> u32 {
    let hasher = match text {
        Str16::Latin1(bytes) => {
            let mut hasher = Keyed::default();
            hasher.write(bytes);
            hasher
        }
        Str16::Wide(units) => wide(units),
    };
    ((hasher.finish() >> 32) as u32).max(1)
}

/// Text of the wide width: as bytes if all units fit in one, else two bytes for
/// each unit and a mark at the end. The mark is a zero: a text of bytes does not
/// end with one, because its last word has a one bit after the last byte.
#[inline(never)]
fn wide(units: &[u16]) -> Keyed {
    let mut hasher = Keyed::default();
    let mut block = [0; 16];
    if units.iter().all(|&unit| unit < 256) {
        let (blocks, rest) = units.as_chunks::<16>();
        for units in blocks {
            hasher.write_block(&units.map(|unit| unit as u8));
        }
        for (byte, &unit) in block.iter_mut().zip(rest) {
            *byte = unit as u8;
        }
        hasher.write(&block[..rest.len()]);
    } else {
        let bytes_of = |units: &[u16], block: &mut [u8; 16]| {
            for (bytes, unit) in block.as_chunks_mut::<2>().0.iter_mut().zip(units) {
                *bytes = unit.to_le_bytes();
            }
        };
        let (blocks, rest) = units.as_chunks::<8>();
        for units in blocks {
            bytes_of(units, &mut block);
            hasher.write_block(&block);
        }
        bytes_of(rest, &mut block);
        hasher.write(&block[..2 * rest.len()]);
        hasher.write_u8(0);
    }
    hasher
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_hash_sees_the_content_and_not_the_width() {
        let long = "sixteen chars ok".repeat(3);
        for end in 0..=long.len() {
            let text = &long[..end];
            let wide: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(
                text_hash(Str16::Latin1(text.as_bytes())),
                text_hash(Str16::Wide(&wide))
            );
        }
        assert_ne!(
            text_hash(Str16::Latin1(b"a")),
            text_hash(Str16::Latin1(b"a\0"))
        );
        assert_ne!(
            text_hash(Str16::Wide(&[0x100, 0x200])),
            text_hash(Str16::Latin1(&[0x00, 0x01, 0x00, 0x02]))
        );
        // The bytes of a wide text and what could stand for the end of it.
        let wide = [0x100, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68];
        for (length, last) in [(16, 0), (17, 1), (32, 0), (32, 1)] {
            let mut bytes: Vec<u8> = wide
                .iter()
                .flat_map(|unit: &u16| unit.to_le_bytes())
                .collect();
            bytes.resize(length, 0);
            if let Some(byte) = bytes.get_mut(16) {
                *byte = last;
            }
            assert_ne!(
                text_hash(Str16::Wide(&wide)),
                text_hash(Str16::Latin1(&bytes))
            );
        }
    }

    #[test]
    fn different_texts_have_different_hashes() {
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..10_000 {
            seen.insert(text_hash(Str16::Latin1(format!("name{i}").as_bytes())));
            let wide: Vec<u16> = format!("\u{11f}{i}, a longer text")
                .encode_utf16()
                .collect();
            seen.insert(text_hash(Str16::Wide(&wide)));
        }
        // (Of 20,000 random values of 32 bits, 0.05 pairs are equal.)
        assert!(seen.len() >= 20_000 - 4, "{}", seen.len());
    }
}
