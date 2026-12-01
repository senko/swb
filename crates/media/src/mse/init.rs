//! The initialization segment of the ISO BMFF byte stream format (MSE
//! "ISO BMFF Byte Stream Format", <https://w3c.github.io/mse-byte-stream-format-isobmff/>,
//! section 3; ISO/IEC 14496-12): a `moov` box with `mvex`/`trex` (a
//! fragmented file) and, per track, `tkhd` (the track id), `mdhd` (the
//! time scale), `hdlr` (`vide` or `soun`) and the first sample entry of
//! `stsd`: `avc1`/`avc3` with `avcC` (and `pasp`, `colr`), or `mp4a` with
//! `esds` (ISO/IEC 14496-1 descriptors). Tracks of other kinds are ignored;
//! other codecs and encrypted entries are errors (ADR 0048 section 2).

use std::sync::Arc;

use super::boxes::{Reader, children};
use super::{ParseError, TrackKind, limits};

/// The `trex` defaults of a track (ISO/IEC 14496-12 8.8.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackDefaults {
    /// `default_sample_duration`.
    pub duration: u32,
    /// `default_sample_size`.
    pub size: u32,
    /// `default_sample_flags`.
    pub flags: u32,
}

/// The `colr` box of type `nclx` of a video sample entry (ISO/IEC
/// 14496-12 12.1.5): the code points of ISO/IEC 23091-2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColourBox {
    /// `colour_primaries`.
    pub primaries: u16,
    /// `transfer_characteristics`.
    pub transfer: u16,
    /// `matrix_coefficients`.
    pub matrix: u16,
    /// `full_range_flag`.
    pub full_range: bool,
}

/// What the sample entry of a track says beyond its codec configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryDetail {
    /// `avc1` or `avc3`.
    Video {
        /// The sample entry type (`avc1` or `avc3`).
        entry: [u8; 4],
        /// The coded width and height.
        width: u32,
        height: u32,
        /// `pasp`: the pixel aspect ratio (horizontal, vertical spacing).
        pixel_aspect: Option<(u32, u32)>,
        /// `colr` of type `nclx`.
        colour: Option<ColourBox>,
        /// The bytes of a NAL unit length field (`lengthSizeMinusOne` + 1
        /// of the `avcC`): 1, 2 or 4.
        nal_length_size: u8,
    },
    /// `mp4a`.
    Audio {
        /// The channel count and the sample rate of the entry.
        channels: u16,
        sample_rate: u32,
        /// The `objectTypeIndication` of the `DecoderConfigDescriptor`
        /// (0x40, or 0x66 to 0x68 for MPEG-2 AAC).
        object_type: u8,
        /// The audio object type of the `AudioSpecificConfig` (2 for
        /// AAC-LC).
        audio_object_type: u8,
    },
}

/// One track of an initialization segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackConfig {
    /// `track_ID`.
    pub id: u32,
    /// Video or audio.
    pub kind: TrackKind,
    /// The media time scale (ticks per second, above 0).
    pub timescale: u32,
    /// The decoder configuration: the `avcC` payload or the
    /// `AudioSpecificConfig` (the `DecoderSpecificInfo` of the `esds`).
    pub config: Arc<[u8]>,
    /// The rest of the sample entry.
    pub detail: EntryDetail,
    /// The `trex` defaults.
    pub defaults: TrackDefaults,
    /// What the edit list (`edts`/`elst`) adds to the times of the frames,
    /// in microseconds: the empty edits before the first one that shows
    /// media, minus that one's `media_time` (Chromium applies it, measured
    /// in `init-edit-list-and-mehd`: a `media_time` of 0.08 s puts a range
    /// that starts at 0.08 s at 0).
    pub edit_shift_us: i64,
}

impl TrackConfig {
    /// The natural size of a video track: the coded size scaled by the
    /// pixel aspect ratio (`pasp`).
    pub fn natural_size(&self) -> Option<(u32, u32)> {
        match &self.detail {
            EntryDetail::Video {
                width,
                height,
                pixel_aspect,
                ..
            } => Some(crate::natural_size((*width, *height), *pixel_aspect)),
            EntryDetail::Audio { .. } => None,
        }
    }
}

/// A parsed initialization segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitSegment {
    /// The video and audio tracks, in the order of the `moov`.
    pub tracks: Vec<TrackConfig>,
    /// The duration of the presentation in microseconds: the `mehd`
    /// fragment duration, else a `mvhd` duration that is neither 0 nor all
    /// ones; `None` for an unknown duration (MSE "initialization segment
    /// received": the duration is then +Infinity).
    pub duration_us: Option<i64>,
}

impl InitSegment {
    /// The track of `kind`, if any.
    pub fn track(&self, kind: TrackKind) -> Option<&TrackConfig> {
        self.tracks.iter().find(|t| t.kind == kind)
    }

    /// The track with the id `id`, if any.
    pub fn track_by_id(&self, id: u32) -> Option<&TrackConfig> {
        self.tracks.iter().find(|t| t.id == id)
    }
}

/// Parses the payload of a `moov` box.
pub(crate) fn parse_moov(moov: &[u8]) -> Result<InitSegment, ParseError> {
    let mut tracks = Vec::new();
    let mut trex: Vec<(u32, TrackDefaults)> = Vec::new();
    let mut movie_scale = 0u32;
    let mut movie_duration: Option<u64> = None;
    let mut fragment_duration: Option<u64> = None;
    let mut fragmented = false;
    for child in children(moov) {
        let (kind, payload) = child?;
        match &kind {
            b"mvhd" => {
                let mut r = Reader::new(payload, "mvhd");
                let (version, _) = r.full()?;
                let duration = if version == 1 {
                    r.bytes(16)?;
                    movie_scale = r.u32()?;
                    r.u64()?
                } else {
                    r.bytes(8)?;
                    movie_scale = r.u32()?;
                    let d = r.u32()?;
                    if d == u32::MAX {
                        u64::MAX
                    } else {
                        u64::from(d)
                    }
                };
                movie_duration = Some(duration);
            }
            b"trak" => {
                if let Some(track) = parse_trak(payload, movie_scale)? {
                    if tracks.len() >= limits::MAX_TRACKS {
                        return Err(ParseError::Limit("tracks of an initialization segment"));
                    }
                    tracks.push(track);
                }
            }
            b"mvex" => {
                fragmented = true;
                for child in children(payload) {
                    let (kind, payload) = child?;
                    match &kind {
                        b"trex" => {
                            let mut r = Reader::new(payload, "trex");
                            r.full()?;
                            let id = r.u32()?;
                            let _description_index = r.u32()?;
                            let defaults = TrackDefaults {
                                duration: r.u32()?,
                                size: r.u32()?,
                                flags: r.u32()?,
                            };
                            if trex.len() < limits::MAX_TRACKS {
                                trex.push((id, defaults));
                            }
                        }
                        b"mehd" => {
                            let mut r = Reader::new(payload, "mehd");
                            let (version, _) = r.full()?;
                            fragment_duration = Some(if version == 1 {
                                r.u64()?
                            } else {
                                u64::from(r.u32()?)
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !fragmented {
        return Err(ParseError::Invalid(
            "the initialization segment has no mvex box".to_owned(),
        ));
    }
    for track in &mut tracks {
        if let Some((_, defaults)) = trex.iter().find(|(id, _)| *id == track.id) {
            track.defaults = *defaults;
        }
    }
    let duration = fragment_duration
        .filter(|&d| d > 0 && d != u64::MAX)
        .or_else(|| movie_duration.filter(|&d| d > 0 && d != u64::MAX));
    let duration_us = match duration {
        Some(d) if movie_scale > 0 => super::ticks_to_us(i128::from(d), movie_scale),
        _ => None,
    };
    Ok(InitSegment {
        tracks,
        duration_us,
    })
}

/// A track of a `trak` payload (`movie_scale`: the time scale of the
/// `mvhd`, which comes first); `None` for a track that is neither video nor
/// audio.
fn parse_trak(trak: &[u8], movie_scale: u32) -> Result<Option<TrackConfig>, ParseError> {
    let mut id = None;
    let mut edits: Option<&[u8]> = None;
    let mut media = None;
    for child in children(trak) {
        let (kind, payload) = child?;
        match &kind {
            b"tkhd" => {
                let mut r = Reader::new(payload, "tkhd");
                let (version, _) = r.full()?;
                r.bytes(if version == 1 { 16 } else { 8 })?;
                id = Some(r.u32()?);
            }
            b"edts" => edits = Some(payload),
            b"mdia" => media = parse_mdia(payload)?,
            _ => {}
        }
    }
    let Some((kind, timescale, config, detail)) = media else {
        return Ok(None);
    };
    let id = id.ok_or(ParseError::Truncated("a trak without tkhd"))?;
    let edit_shift_us = match edits {
        Some(edts) => edit_shift(edts, movie_scale, timescale)?,
        None => 0,
    };
    Ok(Some(TrackConfig {
        id,
        kind,
        timescale,
        config,
        detail,
        defaults: TrackDefaults::default(),
        edit_shift_us,
    }))
}

/// The shift of an edit list (ISO/IEC 14496-12 8.6.6): the durations of
/// the empty edits (`media_time` -1, in the movie time scale) before the
/// first edit that shows media, minus that edit's `media_time` (in the
/// track's time scale), in microseconds. Rates and later edits are
/// ignored.
fn edit_shift(edts: &[u8], movie_scale: u32, track_scale: u32) -> Result<i64, ParseError> {
    let Some((_, elst)) = children(edts)
        .filter_map(Result::ok)
        .find(|(kind, _)| kind == b"elst")
    else {
        return Ok(0);
    };
    let mut r = Reader::new(elst, "elst");
    let (version, _) = r.full()?;
    let count = r.u32()?;
    let mut empty: i128 = 0;
    for _ in 0..count.min(64) {
        let (duration, media_time) = if version == 1 {
            (i128::from(r.u64()?), i128::from(r.u64()? as i64))
        } else {
            (i128::from(r.u32()?), i128::from(r.u32()? as i32))
        };
        r.u32()?;
        if media_time == -1 {
            empty += duration;
            continue;
        }
        let empty_us = if movie_scale > 0 {
            super::ticks_to_us(empty, movie_scale).ok_or(ParseError::TimeOverflow)?
        } else {
            0
        };
        let media_us =
            super::ticks_to_us(media_time, track_scale).ok_or(ParseError::TimeOverflow)?;
        return empty_us
            .checked_sub(media_us)
            .ok_or(ParseError::TimeOverflow);
    }
    Ok(0)
}

/// The kind, the time scale, the decoder configuration and the rest of the
/// sample entry of a track.
type Media = (TrackKind, u32, Arc<[u8]>, EntryDetail);

/// The media of an `mdia` payload: the kind, the time scale and the sample
/// entry; `None` for a handler other than `vide` and `soun`.
fn parse_mdia(mdia: &[u8]) -> Result<Option<Media>, ParseError> {
    let mut timescale = None;
    let mut handler = None;
    let mut stbl = None;
    for child in children(mdia) {
        let (kind, payload) = child?;
        match &kind {
            b"mdhd" => {
                let mut r = Reader::new(payload, "mdhd");
                let (version, _) = r.full()?;
                r.bytes(if version == 1 { 16 } else { 8 })?;
                timescale = Some(r.u32()?);
            }
            b"hdlr" => {
                let mut r = Reader::new(payload, "hdlr");
                r.full()?;
                r.u32()?;
                let mut h = [0; 4];
                h.copy_from_slice(r.bytes(4)?);
                handler = Some(h);
            }
            b"minf" => {
                for child in children(payload) {
                    let (kind, payload) = child?;
                    if &kind == b"stbl" {
                        stbl = Some(payload);
                    }
                }
            }
            _ => {}
        }
    }
    let kind = match handler.as_ref() {
        Some(b"vide") => TrackKind::Video,
        Some(b"soun") => TrackKind::Audio,
        _ => return Ok(None),
    };
    let timescale = timescale
        .filter(|&t| t > 0)
        .ok_or_else(|| ParseError::Invalid("a track has the time scale 0".to_owned()))?;
    let stbl = stbl.ok_or(ParseError::Truncated("a track without stbl"))?;
    let mut stsd = None;
    for child in children(stbl) {
        let (kind, payload) = child?;
        if &kind == b"stsd" {
            stsd = Some(payload);
        }
    }
    let stsd = stsd.ok_or(ParseError::Truncated("a track without stsd"))?;
    let (config, detail) = parse_stsd(stsd, kind)?;
    Ok(Some((kind, timescale, config, detail)))
}

/// The first sample entry of an `stsd` payload (at most
/// [`limits::MAX_SAMPLE_ENTRIES`] are looked at; the first is used).
fn parse_stsd(stsd: &[u8], kind: TrackKind) -> Result<(Arc<[u8]>, EntryDetail), ParseError> {
    let mut r = Reader::new(stsd, "stsd");
    r.full()?;
    let count = r.u32()?;
    if count == 0 {
        return Err(ParseError::Truncated("an stsd without entries"));
    }
    let mut entries = children(r.rest()).take(limits::MAX_SAMPLE_ENTRIES);
    let (entry, payload) = entries
        .next()
        .ok_or(ParseError::Truncated("an stsd entry"))??;
    match (&entry, kind) {
        (b"avc1" | b"avc3", TrackKind::Video) => parse_avc(entry, payload),
        (b"mp4a", TrackKind::Audio) => parse_mp4a(payload),
        (b"encv" | b"enca", _) => Err(ParseError::Unsupported(
            "encrypted media (Encrypted Media Extensions)".to_owned(),
        )),
        _ => Err(ParseError::Unsupported(format!(
            "the sample entry {}",
            super::boxes::fourcc_text(entry)
        ))),
    }
}

/// An `avc1` or `avc3` sample entry (ISO/IEC 14496-15 5.4.2).
fn parse_avc(entry: [u8; 4], payload: &[u8]) -> Result<(Arc<[u8]>, EntryDetail), ParseError> {
    let mut r = Reader::new(payload, "avc1");
    // SampleEntry: 6 reserved bytes and the data reference index;
    // VisualSampleEntry: pre-defined and reserved (16 bytes).
    r.bytes(24)?;
    let width = u32::from(r.u16()?);
    let height = u32::from(r.u16()?);
    // Resolutions, reserved, frame count, compressor name, depth, pre-defined.
    r.bytes(50)?;
    if width == 0
        || height == 0
        || width > crate::limits::MAX_DIMENSION
        || height > crate::limits::MAX_DIMENSION
        || u64::from(width) * u64::from(height) > crate::limits::MAX_PIXELS
    {
        return Err(ParseError::Limit("the frame size of the video"));
    }
    let mut config: Option<&[u8]> = None;
    let mut pixel_aspect = None;
    let mut colour = None;
    for child in children(r.rest()) {
        let (kind, payload) = child?;
        match &kind {
            b"avcC" => config = Some(payload),
            b"pasp" => {
                let mut r = Reader::new(payload, "pasp");
                pixel_aspect = Some((r.u32()?, r.u32()?));
            }
            b"colr" => {
                let mut r = Reader::new(payload, "colr");
                if r.bytes(4)? == b"nclx" {
                    colour = Some(ColourBox {
                        primaries: r.u16()?,
                        transfer: r.u16()?,
                        matrix: r.u16()?,
                        full_range: r.u8()? & 0x80 != 0,
                    });
                }
            }
            _ => {}
        }
    }
    let config = config.ok_or(ParseError::Truncated("an avc1 entry without avcC"))?;
    if config.len() > limits::MAX_CONFIG_BYTES {
        return Err(ParseError::Limit("the decoder configuration"));
    }
    // AVCDecoderConfigurationRecord: version 1, profile, compatibility,
    // level, then 6 reserved bits and lengthSizeMinusOne.
    let (Some(&1), Some(&length)) = (config.first(), config.get(4)) else {
        return Err(ParseError::Invalid("the avcC record is invalid".to_owned()));
    };
    let nal_length_size = (length & 3) + 1;
    if nal_length_size == 3 {
        return Err(ParseError::Invalid(
            "the avcC record has NAL unit lengths of 3 bytes".to_owned(),
        ));
    }
    Ok((
        Arc::from(config),
        EntryDetail::Video {
            entry,
            width,
            height,
            pixel_aspect,
            colour,
            nal_length_size,
        },
    ))
}

/// An `mp4a` sample entry with its `esds` (ISO/IEC 14496-14).
fn parse_mp4a(payload: &[u8]) -> Result<(Arc<[u8]>, EntryDetail), ParseError> {
    let mut r = Reader::new(payload, "mp4a");
    // SampleEntry (8 bytes), reserved (8 bytes).
    r.bytes(16)?;
    let channels = r.u16()?;
    // Sample size, pre-defined, reserved.
    r.bytes(6)?;
    let sample_rate = r.u32()? >> 16;
    let mut esds = None;
    for child in children(r.rest()) {
        let (kind, payload) = child?;
        if &kind == b"esds" {
            esds = Some(payload);
        }
    }
    let esds = esds.ok_or(ParseError::Truncated("an mp4a entry without esds"))?;
    let (object_type, config) = parse_esds(esds)?;
    if config.len() > limits::MAX_CONFIG_BYTES {
        return Err(ParseError::Limit("the decoder configuration"));
    }
    // The audio object type: the first 5 bits, 31 escapes to 32 + 6 bits.
    let first = config.first().copied().unwrap_or(0) >> 3;
    let audio_object_type = if first == 31 {
        let b0 = config.first().copied().unwrap_or(0);
        let b1 = config.get(1).copied().unwrap_or(0);
        32 + (((b0 & 0x07) << 3) | (b1 >> 5))
    } else {
        first
    };
    Ok((
        Arc::from(config),
        EntryDetail::Audio {
            channels,
            sample_rate,
            object_type,
            audio_object_type,
        },
    ))
}

/// One descriptor of ISO/IEC 14496-1 (a tag, a length of 1 to 4 bytes of 7
/// bits, the payload).
fn descriptor<'a>(r: &mut Reader<'a>) -> Result<(u8, &'a [u8]), ParseError> {
    let tag = r.u8()?;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = r.u8()?;
        len = (len << 7) | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok((tag, r.bytes(len)?))
}

/// The object type and the `DecoderSpecificInfo` of an `esds` payload:
/// `ES_Descriptor` (tag 3), `DecoderConfigDescriptor` (tag 4),
/// `DecoderSpecificInfo` (tag 5): three levels, the limit of ADR 0048
/// section 8 is four.
fn parse_esds(esds: &[u8]) -> Result<(u8, &[u8]), ParseError> {
    let mut r = Reader::new(esds, "esds");
    r.full()?;
    let (tag, es) = descriptor(&mut r)?;
    if tag != 3 {
        return Err(ParseError::Invalid(
            "the esds has no ES_Descriptor".to_owned(),
        ));
    }
    let mut r = Reader::new(es, "ES_Descriptor");
    r.u16()?;
    let flags = r.u8()?;
    if flags & 0x80 != 0 {
        r.u16()?;
    }
    if flags & 0x40 != 0 {
        let n = r.u8()?;
        r.bytes(usize::from(n))?;
    }
    if flags & 0x20 != 0 {
        r.u16()?;
    }
    let (tag, decoder_config) = descriptor(&mut r)?;
    if tag != 4 {
        return Err(ParseError::Invalid(
            "the esds has no DecoderConfigDescriptor".to_owned(),
        ));
    }
    let mut r = Reader::new(decoder_config, "DecoderConfigDescriptor");
    let object_type = r.u8()?;
    if !matches!(object_type, 0x40 | 0x66..=0x68) {
        return Err(ParseError::Unsupported(format!(
            "the audio object type {object_type:#x}"
        )));
    }
    // Stream type, buffer size, bit rates.
    r.bytes(12)?;
    let (tag, specific) = descriptor(&mut r)?;
    if tag != 5 || specific.is_empty() {
        return Err(ParseError::Invalid(
            "the esds has no DecoderSpecificInfo".to_owned(),
        ));
    }
    Ok((object_type, specific))
}
