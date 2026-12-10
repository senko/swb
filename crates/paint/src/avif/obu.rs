//! A scan of the AV1 OBUs of an image item, before the decoder sees them
//! (ADR 0055 section 5). The decoder decodes every frame of the data until
//! one is shown, and its size limit counts one frame, so an item that holds
//! many hidden frames would cost many decodes. The syntax is section 5.3 of
//! the AV1 specification (<https://aomediacodec.github.io/av1-spec/>): an
//! OBU header, an optional extension byte, an optional `leb128` size.

use super::AvifError;

/// `OBU_FRAME_HEADER`.
const FRAME_HEADER: u8 = 3;
/// `OBU_FRAME`.
const FRAME: u8 = 6;
/// `OBU_TILE_LIST`.
const TILE_LIST: u8 = 8;

/// Checks that the OBUs of `data` parse and hold at most one frame (a frame
/// header or a frame OBU; a redundant frame header repeats one and does
/// not count) and no tile list.
pub(super) fn check_one_frame(data: &[u8]) -> Result<(), AvifError> {
    let mut rest = data;
    let mut frames = 0u32;
    while let Some((&header, tail)) = rest.split_first() {
        // forbidden bit, type (4 bits), extension flag, has-size flag, reserved.
        if header & 0x80 != 0 {
            return Err(AvifError::Invalid("an OBU with the forbidden bit set"));
        }
        let kind = (header >> 3) & 0xF;
        let extension = header & 0x04 != 0;
        let has_size = header & 0x02 != 0;
        let tail = if extension {
            tail.get(1..)
                .ok_or(AvifError::Invalid("a truncated OBU header"))?
        } else {
            tail
        };
        let (size, tail) = if has_size {
            leb128(tail)?
        } else {
            // Without a size field the OBU extends to the end of the data.
            (tail.len(), tail)
        };
        rest = tail
            .get(size..)
            .ok_or(AvifError::Invalid("an OBU larger than the data"))?;
        match kind {
            FRAME_HEADER | FRAME => frames += 1,
            TILE_LIST => return Err(AvifError::Unsupported("a tile list OBU")),
            _ => {}
        }
        if frames > 1 {
            return Err(AvifError::Unsupported(
                "an image item with more than one frame",
            ));
        }
    }
    Ok(())
}

/// Reads a `leb128` number (at most 8 bytes, section 4.10.5) and returns it
/// with the data after it.
fn leb128(data: &[u8]) -> Result<(usize, &[u8]), AvifError> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            let size = usize::try_from(value)
                .map_err(|_| AvifError::Invalid("an OBU size that does not fit"))?;
            return Ok((size, &data[i + 1..]));
        }
    }
    Err(AvifError::Invalid("a bad OBU size"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An OBU with a size field.
    fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![kind << 3 | 0x02, u8::try_from(payload.len()).unwrap()];
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn one_frame_passes() {
        let data = [obu(1, &[0; 5]), obu(6, &[0; 9])].concat();
        assert!(check_one_frame(&data).is_ok());
        // A frame header and its tile groups are one frame.
        let split = [
            obu(1, &[0; 5]),
            obu(3, &[0; 4]),
            obu(4, &[0; 9]),
            obu(4, &[1]),
        ]
        .concat();
        assert!(check_one_frame(&split).is_ok());
    }

    #[test]
    fn two_frames_fail() {
        let data = [obu(6, &[0; 3]), obu(6, &[0; 3])].concat();
        assert!(check_one_frame(&data).is_err());
        let mixed = [obu(3, &[0; 3]), obu(4, &[0]), obu(3, &[0; 3])].concat();
        assert!(check_one_frame(&mixed).is_err());
    }

    #[test]
    fn a_redundant_frame_header_does_not_count() {
        let data = [obu(6, &[0; 3]), obu(7, &[0; 3])].concat();
        assert!(check_one_frame(&data).is_ok());
    }

    #[test]
    fn a_tile_list_fails() {
        assert!(check_one_frame(&obu(8, &[0; 3])).is_err());
    }

    #[test]
    fn a_bad_size_fails() {
        // The size field is missing, or its last byte continues.
        assert!(check_one_frame(&[6 << 3 | 0x02]).is_err());
        assert!(check_one_frame(&[6 << 3 | 0x02, 0x80]).is_err());
        // Nine bytes of size.
        let mut long = vec![6 << 3 | 0x02];
        long.extend([0x80; 8]);
        long.push(1);
        assert!(check_one_frame(&long).is_err());
        // A size past the end of the data, and a size of 2^40.
        assert!(check_one_frame(&[6 << 3 | 0x02, 5, 0, 0]).is_err());
        assert!(check_one_frame(&[6 << 3 | 0x02, 0x80, 0x80, 0x80, 0x80, 0x80, 0x20, 0]).is_err());
    }

    #[test]
    fn truncated_headers_fail() {
        // The extension byte is missing; the forbidden bit is set.
        assert!(check_one_frame(&[6 << 3 | 0x06]).is_err());
        assert!(check_one_frame(&[0x80 | 6 << 3 | 0x02, 0]).is_err());
    }

    #[test]
    fn an_extension_and_a_missing_size_field() {
        // Extension byte, then size 2.
        let data = [6 << 3 | 0x06, 0x20, 2, 0, 0];
        assert!(check_one_frame(&data).is_ok());
        // Without a size field the OBU takes the rest of the data.
        let data = [6 << 3, 1, 2, 3, 4];
        assert!(check_one_frame(&data).is_ok());
        let data = [obu(6, &[0]), vec![6 << 3, 1, 2]].concat();
        assert!(check_one_frame(&data).is_err());
    }
}
