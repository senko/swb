//! The frame table of a media segment's `moof` (ISO/IEC 14496-12 8.8.4 to
//! 8.8.12 and 8.8.8; MSE "ISO BMFF Byte Stream Format" section 4): per
//! `traf` the `tfhd` (track id, defaults, the base of the data offsets),
//! the `tfdt` (the decode time of the first frame) and the `trun`s (data
//! offset, first sample flags, per-sample duration, size, flags and
//! composition offset).

use super::boxes::{Reader, children};
use super::init::InitSegment;
use super::{ParseError, limits};

/// One frame of the table: times in ticks of its track's time scale, the
/// offset of its bytes from the first byte of the `moof`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sample {
    /// The `track_ID`.
    pub(crate) track: u32,
    /// The decode time.
    pub(crate) dts: u64,
    /// The composition offset (presentation time minus decode time).
    pub(crate) cts: i64,
    /// The duration.
    pub(crate) duration: u32,
    /// The bytes of the frame.
    pub(crate) size: u32,
    /// The sample flags (ISO/IEC 14496-12 8.8.3.1).
    pub(crate) flags: u32,
    /// The offset of the frame's bytes from the start of the `moof`.
    pub(crate) offset: u64,
}

impl Sample {
    /// The offset after the frame's bytes.
    pub(crate) fn end(&self) -> u64 {
        self.offset.saturating_add(u64::from(self.size))
    }

    /// A random access point: `sample_is_non_sync_sample` is clear.
    pub(crate) fn is_sync(&self) -> bool {
        self.flags & 0x0001_0000 == 0
    }
}

/// `tfhd` flags.
const BASE_DATA_OFFSET: u32 = 0x01;
const DESCRIPTION_INDEX: u32 = 0x02;
const DEFAULT_DURATION: u32 = 0x08;
const DEFAULT_SIZE: u32 = 0x10;
const DEFAULT_FLAGS: u32 = 0x20;
const DEFAULT_BASE_IS_MOOF: u32 = 0x02_0000;

/// `trun` flags.
const DATA_OFFSET: u32 = 0x01;
const FIRST_SAMPLE_FLAGS: u32 = 0x04;
const SAMPLE_DURATION: u32 = 0x100;
const SAMPLE_SIZE: u32 = 0x200;
const SAMPLE_FLAGS: u32 = 0x400;
const SAMPLE_CTS: u32 = 0x800;

/// The frame table of a `moof` payload, in the order of its `traf`s and
/// `trun`s.
pub(crate) fn parse_moof(moof: &[u8], init: &InitSegment) -> Result<Vec<Sample>, ParseError> {
    let mut out = Vec::new();
    let mut trafs = 0usize;
    // The end of the data of the previous `traf`: the base of the next one
    // without `default-base-is-moof` (ISO/IEC 14496-12 8.8.7.1).
    let mut previous_end = 0u64;
    for child in children(moof) {
        let (kind, payload) = child?;
        if &kind != b"traf" {
            continue;
        }
        trafs += 1;
        if trafs > init.tracks.len().max(1) {
            return Err(ParseError::Limit("track fragments of a moof"));
        }
        let base = if trafs == 1 { 0 } else { previous_end };
        previous_end = parse_traf(payload, init, base, &mut out)?;
    }
    Ok(out)
}

/// Adds the frames of a `traf` payload to `out`; returns the end of its
/// data.
fn parse_traf(
    traf: &[u8],
    init: &InitSegment,
    implicit_base: u64,
    out: &mut Vec<Sample>,
) -> Result<u64, ParseError> {
    let mut track = None;
    let mut defaults = super::init::TrackDefaults::default();
    let mut base = implicit_base;
    let mut decode_time: Option<u64> = None;
    let mut next_offset: Option<u64> = None;
    let mut truns = 0usize;
    for child in children(traf) {
        let (kind, payload) = child?;
        match &kind {
            b"tfhd" => {
                let mut r = Reader::new(payload, "tfhd");
                let (_, flags) = r.full()?;
                let id = r.u32()?;
                let config = init.track_by_id(id).ok_or_else(|| {
                    ParseError::Invalid(format!(
                        "the track fragment of track {id} is not in the initialization segment"
                    ))
                })?;
                track = Some(id);
                defaults = config.defaults;
                if flags & BASE_DATA_OFFSET != 0 {
                    // An offset into a file, which a byte stream does not
                    // have: the byte stream format forbids it, and Chromium
                    // fails the append (measured, `base-data-offset`).
                    return Err(ParseError::BaseDataOffset);
                }
                if flags & DESCRIPTION_INDEX != 0 {
                    r.u32()?;
                }
                if flags & DEFAULT_DURATION != 0 {
                    defaults.duration = r.u32()?;
                }
                if flags & DEFAULT_SIZE != 0 {
                    defaults.size = r.u32()?;
                }
                if flags & DEFAULT_FLAGS != 0 {
                    defaults.flags = r.u32()?;
                }
                if flags & DEFAULT_BASE_IS_MOOF != 0 {
                    base = 0;
                }
            }
            b"tfdt" => {
                let mut r = Reader::new(payload, "tfdt");
                let (version, _) = r.full()?;
                decode_time = Some(if version == 1 {
                    r.u64()?
                } else {
                    u64::from(r.u32()?)
                });
            }
            b"trun" => {
                truns += 1;
                if truns > limits::MAX_TRUNS {
                    return Err(ParseError::Limit("track runs of a track fragment"));
                }
                let id = track.ok_or(ParseError::Truncated("a traf without tfhd"))?;
                let dts = decode_time
                    .ok_or_else(|| ParseError::Invalid("a traf without tfdt".to_owned()))?;
                let run = Run {
                    track: id,
                    defaults,
                    base,
                    next_offset,
                    dts,
                };
                let (end, dts) = parse_trun(payload, run, out)?;
                next_offset = Some(end);
                decode_time = Some(dts);
            }
            _ => {}
        }
    }
    Ok(next_offset.unwrap_or(base))
}

/// What a `trun` continues from.
#[derive(Clone, Copy)]
struct Run {
    track: u32,
    defaults: super::init::TrackDefaults,
    /// The base of the data offsets.
    base: u64,
    /// The end of the data of the previous `trun` of the `traf`.
    next_offset: Option<u64>,
    /// The decode time of the first frame.
    dts: u64,
}

/// Adds the frames of a `trun` payload; returns the end of its data and
/// the decode time after its last frame.
fn parse_trun(trun: &[u8], run: Run, out: &mut Vec<Sample>) -> Result<(u64, u64), ParseError> {
    let mut r = Reader::new(trun, "trun");
    let (version, flags) = r.full()?;
    let count = r.u32()?;
    let mut offset = run.next_offset.unwrap_or(run.base);
    if flags & DATA_OFFSET != 0 {
        let delta = i64::from(r.u32()? as i32);
        offset = run
            .base
            .checked_add_signed(delta)
            .ok_or_else(|| ParseError::Invalid("a negative data offset".to_owned()))?;
    }
    let first_flags = if flags & FIRST_SAMPLE_FLAGS != 0 {
        Some(r.u32()?)
    } else {
        None
    };
    // Each frame's fields must be in the box.
    let per_sample = [SAMPLE_DURATION, SAMPLE_SIZE, SAMPLE_FLAGS, SAMPLE_CTS]
        .iter()
        .filter(|&&f| flags & f != 0)
        .count()
        * 4;
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    if count.saturating_mul(per_sample) > r.remaining() {
        return Err(ParseError::Truncated("a trun"));
    }
    if out.len().saturating_add(count) > limits::MAX_FRAMES_PER_MOOF {
        return Err(ParseError::Limit("frames of a moof"));
    }
    out.reserve(count);
    let mut dts = run.dts;
    for i in 0..count {
        let duration = if flags & SAMPLE_DURATION != 0 {
            r.u32()?
        } else {
            run.defaults.duration
        };
        let size = if flags & SAMPLE_SIZE != 0 {
            r.u32()?
        } else {
            run.defaults.size
        };
        let sample_flags = if flags & SAMPLE_FLAGS != 0 {
            r.u32()?
        } else if i == 0 {
            first_flags.unwrap_or(run.defaults.flags)
        } else {
            run.defaults.flags
        };
        let cts = if flags & SAMPLE_CTS != 0 {
            let v = r.u32()?;
            if version == 0 {
                i64::from(v)
            } else {
                i64::from(v as i32)
            }
        } else {
            0
        };
        if size as usize > limits::MAX_FRAME_BYTES {
            return Err(ParseError::Limit("the bytes of a frame"));
        }
        out.push(Sample {
            track: run.track,
            dts,
            cts,
            duration,
            size,
            flags: sample_flags,
            offset,
        });
        dts = dts
            .checked_add(u64::from(duration))
            .ok_or_else(|| ParseError::Invalid("the decode time overflows".to_owned()))?;
        offset = offset
            .checked_add(u64::from(size))
            .ok_or_else(|| ParseError::Invalid("the data offset overflows".to_owned()))?;
    }
    Ok((offset, dts))
}
