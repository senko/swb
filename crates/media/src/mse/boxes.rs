//! The box layer of ISO BMFF (ISO/IEC 14496-12 section 4.2): box headers
//! (a 32-bit size, the type, a 64-bit size when the size is 1, a 16-byte
//! user type for `uuid`), the child boxes of a complete box payload, and a
//! reader of big-endian fields that fails instead of reading past its
//! slice.

use super::ParseError;

/// A box type (four bytes).
pub(crate) type FourCc = [u8; 4];

/// The bytes of a box type as text, with `?` for bytes that are not
/// printable ASCII (for messages).
pub(crate) fn fourcc_text(kind: FourCc) -> String {
    kind.iter()
        .map(|&b| {
            if b.is_ascii_graphic() {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect()
}

/// A box header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::struct_field_names, reason = "the length of the header")]
pub(crate) struct Header {
    /// The box type.
    pub(crate) kind: FourCc,
    /// The bytes of the header (8, 16, or 24 and 32 for `uuid`).
    pub(crate) header_len: u64,
    /// The size of the whole box, with the header.
    pub(crate) size: u64,
}

/// The most bytes that a header can have (a 64-bit size and a `uuid`).
pub(crate) const MAX_HEADER: usize = 32;

/// The header at the start of `buf`: `Ok(None)` when `buf` is too short to
/// tell. A size of 0 (the box runs to the end of the file, which a byte
/// stream does not have) and a size below the header are errors.
pub(crate) fn header(buf: &[u8]) -> Result<Option<Header>, ParseError> {
    let (Some(size), Some(kind)) = (be_u32(buf, 0), buf.get(4..8)) else {
        return Ok(None);
    };
    let mut kind4 = [0; 4];
    kind4.copy_from_slice(kind);
    let (size, mut header_len) = match size {
        0 => return Err(ParseError::BoxSize(kind4, 0)),
        1 => match be_u64(buf, 8) {
            Some(large) => (large, 16),
            None => return Ok(None),
        },
        n => (u64::from(n), 8),
    };
    if &kind4 == b"uuid" {
        header_len += 16;
        if buf.len() < header_len as usize {
            return Ok(None);
        }
    }
    if size < header_len {
        return Err(ParseError::BoxSize(kind4, size));
    }
    Ok(Some(Header {
        kind: kind4,
        header_len,
        size,
    }))
}

fn be_u32(buf: &[u8], at: usize) -> Option<u32> {
    let b = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn be_u64(buf: &[u8], at: usize) -> Option<u64> {
    let b = buf.get(at..at.checked_add(8)?)?;
    let mut a = [0; 8];
    a.copy_from_slice(b);
    Some(u64::from_be_bytes(a))
}

/// The child boxes of a complete payload, each as its type and payload. A
/// child that does not fit is an error ([`ParseError::Truncated`]).
pub(crate) fn children(buf: &[u8]) -> Children<'_> {
    Children { rest: buf }
}

/// The iterator of [`children`].
pub(crate) struct Children<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Children<'a> {
    type Item = Result<(FourCc, &'a [u8]), ParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let item = match header(self.rest) {
            Ok(Some(h)) => usize::try_from(h.size)
                .ok()
                .zip(usize::try_from(h.header_len).ok())
                .and_then(|(size, head)| {
                    let payload = self.rest.get(head..size)?;
                    let rest = self.rest.get(size..)?;
                    Some((payload, rest))
                })
                .map(|(payload, rest)| {
                    self.rest = rest;
                    (h.kind, payload)
                })
                .ok_or(ParseError::Truncated("a child box")),
            Ok(None) => Err(ParseError::Truncated("a child box header")),
            Err(e) => Err(e),
        };
        if item.is_err() {
            self.rest = &[];
        }
        Some(item)
    }
}

/// A reader of big-endian fields of a box payload.
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    what: &'static str,
}

impl<'a> Reader<'a> {
    /// A reader of `buf`, which is the payload of `what` (for messages).
    pub(crate) fn new(buf: &'a [u8], what: &'static str) -> Reader<'a> {
        Reader { buf, pos: 0, what }
    }

    /// The next `n` bytes.
    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8], ParseError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(ParseError::Truncated(self.what))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or(ParseError::Truncated(self.what))?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, ParseError> {
        Ok(self.bytes(1)?.first().copied().unwrap_or(0))
    }

    pub(crate) fn u16(&mut self) -> Result<u16, ParseError> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, ParseError> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, ParseError> {
        let b = self.bytes(8)?;
        let mut a = [0; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }

    /// The version and the flags of a full box.
    pub(crate) fn full(&mut self) -> Result<(u8, u32), ParseError> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00ff_ffff))
    }

    /// The bytes after the current position.
    pub(crate) fn rest(&self) -> &'a [u8] {
        self.buf.get(self.pos..).unwrap_or(&[])
    }

    /// The bytes that are left.
    pub(crate) fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_of_every_form() {
        assert_eq!(header(b"\0\0\0\x08fre").unwrap(), None);
        let h = header(b"\0\0\0\x10free").unwrap().unwrap();
        assert_eq!((h.kind, h.header_len, h.size), (*b"free", 8, 16));
        let mut large = b"\0\0\0\x01mdat".to_vec();
        assert_eq!(header(&large).unwrap(), None);
        large.extend_from_slice(&40u64.to_be_bytes());
        let h = header(&large).unwrap().unwrap();
        assert_eq!((h.header_len, h.size), (16, 40));
        let mut uuid = b"\0\0\0\x20uuid".to_vec();
        assert_eq!(header(&uuid).unwrap(), None);
        uuid.extend_from_slice(&[7; 16]);
        assert_eq!(header(&uuid).unwrap().unwrap().header_len, 24);
        assert_eq!(
            header(b"\0\0\0\0moof"),
            Err(ParseError::BoxSize(*b"moof", 0))
        );
        assert_eq!(
            header(b"\0\0\0\x07moof"),
            Err(ParseError::BoxSize(*b"moof", 7))
        );
    }

    #[test]
    fn children_stop_at_a_box_that_does_not_fit() {
        let mut buf = b"\0\0\0\x09abcdX".to_vec();
        buf.extend_from_slice(b"\0\0\0\x20efgh");
        let mut it = children(&buf);
        assert_eq!(it.next().unwrap().unwrap(), (*b"abcd", &b"X"[..]));
        assert!(it.next().unwrap().is_err());
        assert!(it.next().is_none());
    }

    #[test]
    fn the_reader_fails_past_its_slice() {
        let mut r = Reader::new(&[1, 2, 3], "x");
        assert_eq!(r.u16().unwrap(), 0x0102);
        assert!(r.u16().is_err());
        assert_eq!(r.u8().unwrap(), 3);
        assert!(r.bytes(usize::MAX).is_err());
    }
}
