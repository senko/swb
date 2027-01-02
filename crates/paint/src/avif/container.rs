//! The container of AVIF images: the ISO base media file format boxes
//! that a still image needs (ISO/IEC 14496-12), organized as HEIF items
//! (ISO/IEC 23008-12) with the AVIF constraints
//! (<https://aomediacodec.github.io/av1-avif/>).
//!
//! The parser reads `ftyp` and `meta` (`pitm`, `iinf`, `iloc`, `iref`,
//! `iprp` with `ipco` and `ipma`, `idat`) and ignores every other box.
//! It never recurses: the nesting of the boxes that it reads is fixed
//! (top level, `meta`, `iprp`, `ipco`), so a deeply nested file costs
//! nothing. Every size, count and offset is checked against the data
//! before it is used; counts do not allocate before the data backs them.

use swb_hash::HashMap;

use super::AvifError;

/// A box type or a brand.
pub(super) type FourCc = [u8; 4];

/// The most items, and the most extents in total, that a file may
/// declare. Real files have a few items (a grid of tiles has one per
/// tile).
const MAX_ENTRIES: usize = 1 << 16;

/// A parsed container. The data of the items stays in `data`.
#[derive(Debug)]
pub(super) struct Container<'a> {
    data: &'a [u8],
    /// True if `ftyp` names `avif` or `avis` as the major or a compatible
    /// brand.
    pub(super) is_avif: bool,
    /// The item of `pitm`.
    pub(super) primary: Option<u32>,
    /// The items of `iinf`, with their types.
    items: HashMap<u32, FourCc>,
    locations: HashMap<u32, Location>,
    properties: Vec<Property>,
    associations: HashMap<u32, Vec<u16>>,
    references: Vec<Reference>,
    idat: &'a [u8],
}

/// Where the data of an item is (`iloc`).
#[derive(Debug)]
struct Location {
    /// 0: file offsets, 1: the `idat` box, 2: other items (not supported).
    method: u8,
    base: u64,
    /// (offset, length) pairs.
    extents: Vec<(u64, u64)>,
}

/// A reference between items (`iref`): `kind` from `from` to each item
/// of `to`.
#[derive(Debug)]
struct Reference {
    kind: FourCc,
    from: u32,
    to: Vec<u32>,
}

/// An item property (`ipco`) that decoding uses; the others are `Other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Property {
    /// Image spatial extents: width and height before the transformations.
    Ispe(u32, u32),
    /// The AV1 codec configuration: the configuration OBUs.
    Av1c(Vec<u8>),
    /// Colour information of type `nclx`.
    Nclx {
        primaries: u16,
        transfer: u16,
        matrix: u16,
        full_range: bool,
    },
    /// Rotation by this many quarter turns anticlockwise.
    Irot(u8),
    /// Mirroring: 0 reverses the rows, 1 the columns.
    Imir(u8),
    /// The type of an auxiliary image.
    AuxC(String),
    /// Any other property (`pixi`, `pasp`, ICC profiles, ...).
    Other,
}

/// A big-endian reader over a byte slice.
struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], AvifError> {
        if n > self.buf.len() {
            return Err(AvifError::Invalid("a box is truncated"));
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, AvifError> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, AvifError> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, AvifError> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, AvifError> {
        let hi = u64::from(self.u32()?);
        Ok(hi << 32 | u64::from(self.u32()?))
    }

    /// An unsigned integer of 0, 4 or 8 bytes (the field sizes of `iloc`).
    fn sized(&mut self, size: u8) -> Result<u64, AvifError> {
        match size {
            0 => Ok(0),
            4 => Ok(u64::from(self.u32()?)),
            8 => self.u64(),
            _ => Err(AvifError::Invalid("bad field size in iloc")),
        }
    }

    /// An item ID: 16 bits in version 0 boxes, 32 bits after.
    fn item_id(&mut self, wide: bool) -> Result<u32, AvifError> {
        if wide {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    /// The version and flags of a full box.
    fn full_box(&mut self) -> Result<(u8, u32), AvifError> {
        let b = self.bytes(4)?;
        Ok((b[0], u32::from_be_bytes([0, b[1], b[2], b[3]])))
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.buf)
    }

    fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// The boxes in a byte slice, as (type, payload). Ends at the first
/// malformed box, after returning its error.
struct Boxes<'a> {
    reader: Reader<'a>,
    failed: bool,
}

fn boxes(buf: &[u8]) -> Boxes<'_> {
    Boxes {
        reader: Reader::new(buf),
        failed: false,
    }
}

impl<'a> Iterator for Boxes<'a> {
    type Item = Result<(FourCc, &'a [u8]), AvifError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.reader.is_empty() {
            return None;
        }
        let item = self.read_box();
        self.failed = item.is_err();
        Some(item)
    }
}

impl<'a> Boxes<'a> {
    /// ISO/IEC 14496-12 section 4.2: a 32-bit size (0: to the end of the
    /// data; 1: a 64-bit size follows the type) and a type.
    fn read_box(&mut self) -> Result<(FourCc, &'a [u8]), AvifError> {
        let reader = &mut self.reader;
        let size32 = reader.u32()?;
        let kind: FourCc = reader
            .bytes(4)?
            .try_into()
            .map_err(|_| AvifError::Invalid("a box is truncated"))?;
        let (header, size) = match size32 {
            0 => (8, u64::try_from(reader.buf.len() + 8).unwrap_or(u64::MAX)),
            1 => (16, reader.u64()?),
            n => (8, u64::from(n)),
        };
        let payload = size
            .checked_sub(header)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(AvifError::Invalid("a box is smaller than its header"))?;
        if payload > reader.buf.len() {
            return Err(AvifError::Invalid("a box is larger than the file"));
        }
        Ok((kind, reader.bytes(payload)?))
    }
}

impl<'a> Container<'a> {
    /// Parses the boxes of `data`. Returns an error for a malformed
    /// container; a well-formed file without `meta` parses, with no items.
    pub(super) fn parse(data: &'a [u8]) -> Result<Self, AvifError> {
        let mut container = Container {
            data,
            is_avif: false,
            primary: None,
            items: HashMap::default(),
            locations: HashMap::default(),
            properties: Vec::new(),
            associations: HashMap::default(),
            references: Vec::new(),
            idat: &[],
        };
        let mut seen_meta = false;
        for found in boxes(data) {
            let (kind, payload) = found?;
            match &kind {
                b"ftyp" => container.is_avif |= has_avif_brand(payload),
                b"meta" if !seen_meta => {
                    seen_meta = true;
                    container.parse_meta(payload)?;
                }
                _ => {}
            }
        }
        Ok(container)
    }

    fn parse_meta(&mut self, payload: &'a [u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(payload);
        reader.full_box()?;
        for found in boxes(reader.rest()) {
            let (kind, body) = found?;
            match &kind {
                b"pitm" => self.parse_pitm(body)?,
                b"iinf" => self.parse_iinf(body)?,
                b"iloc" => self.parse_iloc(body)?,
                b"iref" => self.parse_iref(body)?,
                b"iprp" => self.parse_iprp(body)?,
                b"idat" => self.idat = body,
                _ => {}
            }
        }
        Ok(())
    }

    /// ISO/IEC 14496-12 section 8.11.4: the primary item.
    fn parse_pitm(&mut self, body: &[u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(body);
        let (version, _) = reader.full_box()?;
        self.primary = Some(reader.item_id(version != 0)?);
        Ok(())
    }

    /// Section 8.11.6: the item information entries (`infe`).
    fn parse_iinf(&mut self, body: &[u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(body);
        let (version, _) = reader.full_box()?;
        // The entry count is not trusted: the boxes that follow are.
        if version == 0 {
            reader.u16()?;
        } else {
            reader.u32()?;
        }
        for found in boxes(reader.rest()) {
            let (kind, entry) = found?;
            if &kind != b"infe" {
                continue;
            }
            let mut entry = Reader::new(entry);
            let (version, _) = entry.full_box()?;
            if version < 2 {
                return Err(AvifError::Unsupported("infe before version 2"));
            }
            let id = entry.item_id(version == 3)?;
            entry.u16()?; // item_protection_index
            let item_type: FourCc = entry
                .bytes(4)?
                .try_into()
                .map_err(|_| AvifError::Invalid("an infe box is truncated"))?;
            if self.items.len() >= MAX_ENTRIES {
                return Err(AvifError::Invalid("too many items"));
            }
            self.items.insert(id, item_type);
        }
        Ok(())
    }

    /// Section 8.11.3: the locations of the item data.
    fn parse_iloc(&mut self, body: &[u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(body);
        let (version, _) = reader.full_box()?;
        if version > 2 {
            return Err(AvifError::Unsupported("iloc version"));
        }
        let sizes = reader.u8()?;
        let (offset_size, length_size) = (sizes >> 4, sizes & 15);
        let sizes = reader.u8()?;
        let base_size = sizes >> 4;
        let index_size = if version == 0 { 0 } else { sizes & 15 };
        let count = if version < 2 {
            u32::from(reader.u16()?)
        } else {
            reader.u32()?
        };
        let mut total_extents = 0usize;
        for _ in 0..count {
            let id = reader.item_id(version == 2)?;
            let method = if version == 0 {
                0
            } else {
                (reader.u16()? & 15) as u8
            };
            reader.u16()?; // data_reference_index
            let base = reader.sized(base_size)?;
            let extent_count = usize::from(reader.u16()?);
            // Each extent takes this many bytes, so a count that the box
            // cannot hold is refused before anything is allocated.
            let entry_bytes = [index_size, offset_size, length_size]
                .iter()
                .map(|&s| usize::from(s))
                .sum::<usize>();
            let needed = extent_count.saturating_mul(entry_bytes);
            if needed > reader.buf.len() || (entry_bytes == 0 && extent_count > 1) {
                return Err(AvifError::Invalid("iloc has more extents than data"));
            }
            total_extents += extent_count;
            if total_extents > MAX_ENTRIES {
                return Err(AvifError::Invalid("too many extents"));
            }
            let mut extents = Vec::with_capacity(extent_count);
            for _ in 0..extent_count {
                reader.sized(index_size)?;
                let offset = reader.sized(offset_size)?;
                let length = reader.sized(length_size)?;
                extents.push((offset, length));
            }
            let location = Location {
                method,
                base,
                extents,
            };
            if self.locations.len() >= MAX_ENTRIES {
                return Err(AvifError::Invalid("too many item locations"));
            }
            if self.locations.insert(id, location).is_some() {
                return Err(AvifError::Invalid("an item has two locations"));
            }
        }
        Ok(())
    }

    /// Section 8.11.12: the references between items.
    fn parse_iref(&mut self, body: &[u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(body);
        let (version, _) = reader.full_box()?;
        let wide = version != 0;
        for found in boxes(reader.rest()) {
            let (kind, entry) = found?;
            let mut entry = Reader::new(entry);
            let from = entry.item_id(wide)?;
            let count = usize::from(entry.u16()?);
            let id_bytes = if wide { 4 } else { 2 };
            if count.saturating_mul(id_bytes) > entry.buf.len() {
                return Err(AvifError::Invalid("iref has more references than data"));
            }
            let to = (0..count)
                .map(|_| entry.item_id(wide))
                .collect::<Result<Vec<_>, _>>()?;
            if self.references.len() >= MAX_ENTRIES {
                return Err(AvifError::Invalid("too many item references"));
            }
            self.references.push(Reference { kind, from, to });
        }
        Ok(())
    }

    /// Section 8.11.14: the item properties (`ipco`) and their
    /// association with items (`ipma`).
    fn parse_iprp(&mut self, body: &[u8]) -> Result<(), AvifError> {
        for found in boxes(body) {
            let (kind, inner) = found?;
            match &kind {
                b"ipco" => {
                    for property in boxes(inner) {
                        let (kind, payload) = property?;
                        if self.properties.len() >= MAX_ENTRIES {
                            return Err(AvifError::Invalid("too many properties"));
                        }
                        self.properties.push(parse_property(kind, payload)?);
                    }
                }
                b"ipma" => self.parse_ipma(inner)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_ipma(&mut self, body: &[u8]) -> Result<(), AvifError> {
        let mut reader = Reader::new(body);
        let (version, flags) = reader.full_box()?;
        let count = reader.u32()?;
        for _ in 0..count {
            let id = reader.item_id(version != 0)?;
            let n = reader.u8()?;
            if self.associations.len() >= MAX_ENTRIES {
                return Err(AvifError::Invalid("too many property associations"));
            }
            let list = self.associations.entry(id).or_default();
            for _ in 0..n {
                // The top bit is the `essential` flag; the rest is the
                // 1-based index into `ipco` (0: no property).
                let index = if flags & 1 != 0 {
                    reader.u16()? & 0x7fff
                } else {
                    u16::from(reader.u8()? & 0x7f)
                };
                list.push(index);
            }
        }
        Ok(())
    }

    /// The type of an item (`av01`, `grid`, ...).
    pub(super) fn item_type(&self, id: u32) -> Option<FourCc> {
        self.items.get(&id).copied()
    }

    /// The properties of an item, in the order of their association (the
    /// order in which the transformations apply).
    pub(super) fn properties(&self, id: u32) -> impl Iterator<Item = &Property> {
        self.associations
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|&index| index.checked_sub(1))
            .filter_map(|index| self.properties.get(usize::from(index)))
    }

    /// The items that `from` refers to with a reference of type `kind`.
    pub(super) fn references_from(&self, from: u32, kind: [u8; 4]) -> Vec<u32> {
        self.references
            .iter()
            .filter(|r| r.from == from && r.kind == kind)
            .flat_map(|r| r.to.iter().copied())
            .collect()
    }

    /// The items that refer to `to` with a reference of type `kind`.
    pub(super) fn references_to(&self, to: u32, kind: [u8; 4]) -> Vec<u32> {
        self.references
            .iter()
            .filter(|r| r.kind == kind && r.to.contains(&to))
            .map(|r| r.from)
            .collect()
    }

    /// The data of an item: its extents, concatenated. Section 8.11.3
    /// (an extent length of 0 reaches the end of the source).
    pub(super) fn item_data(&self, id: u32) -> Result<Vec<u8>, AvifError> {
        let location = self
            .locations
            .get(&id)
            .ok_or(AvifError::Invalid("an item has no location"))?;
        let source = match location.method {
            0 => self.data,
            1 => self.idat,
            _ => return Err(AvifError::Unsupported("item data in another item")),
        };
        let mut out = Vec::new();
        for &(offset, length) in &location.extents {
            let start = location
                .base
                .checked_add(offset)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= source.len())
                .ok_or(AvifError::Invalid("an extent starts past the end"))?;
            let end = if length == 0 {
                source.len()
            } else {
                usize::try_from(length)
                    .ok()
                    .and_then(|n| start.checked_add(n))
                    .filter(|&n| n <= source.len())
                    .ok_or(AvifError::Invalid("an extent ends past the end"))?
            };
            // Overlapping extents must not multiply the data.
            if out.len() + (end - start) > source.len() {
                return Err(AvifError::Invalid("the extents are larger than the file"));
            }
            out.extend_from_slice(&source[start..end]);
        }
        Ok(out)
    }
}

/// True if the brands of an `ftyp` payload (major brand, minor version,
/// compatible brands) include `avif` or `avis`.
fn has_avif_brand(payload: &[u8]) -> bool {
    let brands = payload.get(..4).into_iter().chain(
        payload
            .get(8..)
            .into_iter()
            .flat_map(|rest| rest.as_chunks::<4>().0.iter().map(<[u8; 4]>::as_slice)),
    );
    brands.into_iter().any(|b| b == b"avif" || b == b"avis")
}

/// True if `data` starts with an `ftyp` box that names `avif` or `avis`.
/// Looks at the first box only, so it is cheap.
pub(super) fn sniff(data: &[u8]) -> bool {
    let mut reader = Reader::new(data);
    let Ok(size) = reader.u32() else {
        return false;
    };
    let Ok(kind) = reader.bytes(4) else {
        return false;
    };
    if kind != b"ftyp" {
        return false;
    }
    let size = usize::try_from(size).unwrap_or(0);
    match data.get(8..size.min(data.len()).max(8)) {
        Some(payload) if size >= 16 => has_avif_brand(payload),
        _ => false,
    }
}

fn parse_property(kind: FourCc, payload: &[u8]) -> Result<Property, AvifError> {
    let mut reader = Reader::new(payload);
    Ok(match &kind {
        b"ispe" => {
            reader.full_box()?;
            Property::Ispe(reader.u32()?, reader.u32()?)
        }
        b"av1C" => {
            reader.bytes(4)?;
            Property::Av1c(reader.rest().to_vec())
        }
        b"colr" => match reader.bytes(4)? {
            b"nclx" => Property::Nclx {
                primaries: reader.u16()?,
                transfer: reader.u16()?,
                matrix: reader.u16()?,
                full_range: reader.u8()? & 0x80 != 0,
            },
            _ => Property::Other,
        },
        b"irot" => Property::Irot(reader.u8()? & 3),
        b"imir" => Property::Imir(reader.u8()? & 1),
        b"auxC" => {
            reader.full_box()?;
            let text = reader.rest();
            let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
            Property::AuxC(String::from_utf8_lossy(&text[..end]).into_owned())
        }
        _ => Property::Other,
    })
}

#[cfg(test)]
#[allow(clippy::trivially_copy_pass_by_ref)] // `make_box(b"free", ..)`
mod tests {
    use super::*;

    /// A box: size, type, payload.
    pub(crate) fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn full_box(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        body.extend_from_slice(payload);
        make_box(kind, &body)
    }

    fn ftyp() -> Vec<u8> {
        make_box(b"ftyp", b"avif\0\0\0\0avifmif1")
    }

    #[test]
    fn sniffs_the_brands() {
        assert!(sniff(&ftyp()));
        assert!(sniff(&make_box(b"ftyp", b"mif1\0\0\0\0miafavis")));
        assert!(!sniff(&make_box(b"ftyp", b"heic\0\0\0\0mif1")));
        assert!(!sniff(&make_box(b"moov", b"avif\0\0\0\0")));
        assert!(!sniff(b"\0\0\0"));
        assert!(!sniff(b""));
        // A box size that cuts the brands short.
        let mut cut = ftyp();
        cut[3] = 12;
        assert!(!sniff(&cut));
    }

    #[test]
    fn a_box_larger_than_the_file_is_an_error() {
        let mut data = ftyp();
        data.extend(make_box(b"meta", &[0; 8]));
        // The meta box is the last 16 bytes: set its size to 200.
        let len = data.len();
        data[len - 16 + 3] = 200;
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn a_box_smaller_than_its_header_is_an_error() {
        let mut data = ftyp();
        data.extend_from_slice(&[0, 0, 0, 4, b'f', b'r', b'e', b'e']);
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn a_largesize_box_and_a_box_to_the_end() {
        let mut data = ftyp();
        data.extend_from_slice(&[0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 20]);
        data.extend_from_slice(&[1, 2, 3, 4]);
        data.extend_from_slice(&[0, 0, 0, 0, b'm', b'd', b'a', b't', 9, 9]);
        let container = Container::parse(&data).unwrap();
        assert!(container.is_avif);
        // A largesize that is too small for its header.
        let mut bad = ftyp();
        bad.extend_from_slice(&[0, 0, 0, 1, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 9]);
        assert!(Container::parse(&bad).is_err());
    }

    #[test]
    fn no_meta_is_not_an_error() {
        let data = ftyp();
        let container = Container::parse(&data).unwrap();
        assert!(container.primary.is_none());
    }

    #[test]
    fn deep_nesting_costs_nothing() {
        // The parser does not descend into boxes that it does not read.
        let mut inner = make_box(b"free", &[]);
        for _ in 0..10_000 {
            inner = make_box(b"free", &inner);
        }
        let mut data = ftyp();
        data.extend(inner);
        assert!(Container::parse(&data).is_ok());
        // Nor into the properties, or into the children of meta that it
        // does not know.
        let property = make_box(b"zzzz", &make_box(b"free", &make_box(b"free", &[])));
        let mut meta = make_box(b"iprp", &make_box(b"ipco", &property));
        meta.extend(make_box(b"zzzz", &make_box(b"free", &[])));
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &meta));
        assert!(Container::parse(&data).is_ok());
    }

    /// A `meta` box with one `av01` item (ID 1) at the given extent.
    fn one_item(extent: &[u8]) -> Vec<u8> {
        let mut iloc = vec![0x44, 0x00]; // offset and length of 4 bytes
        iloc.extend_from_slice(&1u16.to_be_bytes()); // item_count
        iloc.extend_from_slice(&1u16.to_be_bytes()); // item_ID
        iloc.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
        iloc.extend_from_slice(&1u16.to_be_bytes()); // extent_count
        iloc.extend_from_slice(extent);
        let mut infe = vec![0, 1, 0, 0]; // item_ID 1, protection 0
        infe.extend_from_slice(b"av01\0");
        let mut iinf = 1u16.to_be_bytes().to_vec();
        iinf.extend(full_box(b"infe", 2, &infe));
        let mut meta = full_box(b"pitm", 0, &[0, 1]);
        meta.extend(full_box(b"iinf", 0, &iinf));
        meta.extend(full_box(b"iloc", 0, &iloc));
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &meta));
        data.extend(make_box(b"mdat", b"0123456789"));
        data
    }

    #[test]
    fn reads_an_item_and_its_data() {
        // The extent points at the mdat payload; its offset does not
        // depend on the extent's value.
        let mdat = one_item(&[0; 8]).len() - 10;
        let extent: Vec<u8> = [(mdat as u32).to_be_bytes(), 6u32.to_be_bytes()].concat();
        let data = one_item(&extent);
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.primary, Some(1));
        assert_eq!(container.item_type(1), Some(*b"av01"));
        assert_eq!(container.item_data(1).unwrap(), b"012345");
        assert!(container.item_data(2).is_err());
    }

    #[test]
    fn an_extent_past_the_end_is_an_error() {
        let data = one_item(&[0, 0, 0, 0, 0, 0, 1, 0]);
        let container = Container::parse(&data).unwrap();
        assert!(container.item_data(1).is_err());
        let data = one_item(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 1]);
        let container = Container::parse(&data).unwrap();
        assert!(container.item_data(1).is_err());
    }

    #[test]
    fn an_extent_length_of_zero_reaches_the_end() {
        let data = one_item(&[0, 0, 0, 0, 0, 0, 0, 0]);
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.item_data(1).unwrap(), data);
    }

    #[test]
    fn iloc_with_more_extents_than_data_is_an_error() {
        let mut iloc = vec![0x44, 0x00, 0, 1, 0, 1, 0, 0, 0xff, 0xff];
        iloc.extend_from_slice(&[0; 16]);
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iloc", 0, &iloc)));
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn iloc_with_a_bad_field_size_is_an_error() {
        let iloc = vec![0x34, 0x00, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iloc", 0, &iloc)));
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn two_locations_for_one_item_are_an_error() {
        let mut iloc = vec![0x44, 0x00, 0, 2];
        for _ in 0..2 {
            iloc.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
        }
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iloc", 0, &iloc)));
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn an_item_count_without_data_is_an_error() {
        let iloc = vec![0x44, 0x00, 0xff, 0xff];
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iloc", 0, &iloc)));
        assert!(Container::parse(&data).is_err());
        let iinf = vec![0xff, 0xff];
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iinf", 0, &iinf)));
        assert!(Container::parse(&data).is_ok());
    }

    #[test]
    fn references_and_properties() {
        let mut iref = Vec::new();
        // dimg from 5 to 1, 2, 3.
        let mut dimg = 5u16.to_be_bytes().to_vec();
        dimg.extend_from_slice(&3u16.to_be_bytes());
        for id in [1u16, 2, 3] {
            dimg.extend_from_slice(&id.to_be_bytes());
        }
        iref.extend(make_box(b"dimg", &dimg));
        let mut ipco = Vec::new();
        ipco.extend(full_box(b"ispe", 0, &[0, 0, 0, 7, 0, 0, 0, 9]));
        ipco.extend(make_box(b"irot", &[1]));
        ipco.extend(make_box(b"zzzz", &[]));
        let ipma_body = [0, 0, 0, 1, 0, 5, 3, 0x81, 2, 0x80 | 3];
        let mut iprp = make_box(b"ipco", &ipco);
        iprp.extend(full_box(b"ipma", 0, &ipma_body));
        let mut meta = full_box(b"iref", 0, &iref);
        meta.extend(make_box(b"iprp", &iprp));
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &meta));
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.references_from(5, *b"dimg"), [1, 2, 3]);
        assert_eq!(container.references_to(2, *b"dimg"), [5]);
        assert_eq!(container.references_from(1, *b"dimg").len(), 0);
        let props: Vec<_> = container.properties(5).cloned().collect();
        assert_eq!(
            props,
            [Property::Ispe(7, 9), Property::Irot(1), Property::Other]
        );
        assert_eq!(container.properties(6).count(), 0);
    }

    #[test]
    fn a_loop_of_references_is_read_and_never_followed() {
        // 1 refers to 2, 2 to 1, 3 to itself.
        let reference = |from: u16, to: u16| {
            let mut payload = from.to_be_bytes().to_vec();
            payload.extend_from_slice(&1u16.to_be_bytes());
            payload.extend_from_slice(&to.to_be_bytes());
            make_box(b"dimg", &payload)
        };
        let mut iref = reference(1, 2);
        iref.extend(reference(2, 1));
        iref.extend(reference(3, 3));
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iref", 0, &iref)));
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.references_from(1, *b"dimg"), [2]);
        assert_eq!(container.references_from(2, *b"dimg"), [1]);
        assert_eq!(container.references_to(3, *b"dimg"), [3]);
    }

    #[test]
    fn a_reference_list_longer_than_its_box_is_an_error() {
        let mut dimg = 5u16.to_be_bytes().to_vec();
        dimg.extend_from_slice(&60_000u16.to_be_bytes());
        let iref = make_box(b"dimg", &dimg);
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &full_box(b"iref", 0, &iref)));
        assert!(Container::parse(&data).is_err());
    }

    #[test]
    fn property_indexes_out_of_range_are_ignored() {
        let ipma_body = [0, 0, 0, 1, 0, 5, 3, 0, 1, 99];
        let mut iprp = make_box(b"ipco", &make_box(b"irot", &[2]));
        iprp.extend(full_box(b"ipma", 0, &ipma_body));
        let mut data = ftyp();
        data.extend(full_box(b"meta", 0, &make_box(b"iprp", &iprp)));
        let container = Container::parse(&data).unwrap();
        assert_eq!(container.properties(5).count(), 1);
    }

    #[test]
    fn colr_and_auxc_properties() {
        let mut colr = b"nclx".to_vec();
        colr.extend_from_slice(&[0, 1, 0, 13, 0, 1, 0x80]);
        assert_eq!(
            parse_property(*b"colr", &colr).unwrap(),
            Property::Nclx {
                primaries: 1,
                transfer: 13,
                matrix: 1,
                full_range: true
            }
        );
        assert_eq!(parse_property(*b"colr", b"prof").unwrap(), Property::Other);
        assert!(parse_property(*b"colr", b"nclx\0").is_err());
        // Chromium ignores the clean aperture: so does the parser.
        assert_eq!(parse_property(*b"clap", &[0; 32]).unwrap(), Property::Other);
        let mut auxc = vec![0, 0, 0, 0];
        auxc.extend_from_slice(b"urn:x\0junk");
        assert_eq!(
            parse_property(*b"auxC", &auxc).unwrap(),
            Property::AuxC("urn:x".into())
        );
        assert_eq!(parse_property(*b"irot", &[7]).unwrap(), Property::Irot(3));
    }
}
