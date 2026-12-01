//! Media Source Extensions without FFmpeg (ADR 0048 sections 2, 3, 5 and
//! 8; MSE, <https://w3c.github.io/media-source/>): the segment parser of
//! the ISO BMFF byte stream ([`SegmentParser`]), the track buffers
//! ([`TrackBuffer`]), the coded frame processing, `remove()`, eviction and
//! the quota of one `SourceBuffer` ([`SourceBufferCore`]), and the type
//! strings of `isTypeSupported` ([`parse_type`]).
//!
//! All of it is plain safe Rust and compiles in every build; the engine
//! (`engine/src/media/source.rs`) holds one [`SourceBufferCore`] per
//! `SourceBuffer` and runs it on the page thread.
//!
//! **Times** are integer microseconds everywhere (ADR 0048 section 3): a
//! frame's times convert from its own tick counts with [`ticks_to_us`]
//! (never by adding rounded values), and the times that a page sets
//! (`timestampOffset`, the append window, `remove()`) convert once with
//! [`seconds_to_us`].

mod boxes;
mod buffer;
mod init;
mod lease;
mod mime;
mod moof;
mod parser;
mod ranges;
mod signal;
mod track;

#[cfg(test)]
pub(crate) mod tests;

pub use buffer::{
    AppendMode, AppendStep, InitReceived, QuotaExceeded, SourceBufferCore, TrackStore, TypeKinds,
    intersect_tracks,
};
pub use init::{ColourBox, EntryDetail, InitSegment, TrackConfig, TrackDefaults};
pub use lease::{ByteLease, FrameBytes, NoLease};
pub use mime::{ParsedType, is_type_supported, parse_type};
pub use parser::{Parsed, ParsedFrame, SegmentParser};
pub use ranges::{intersect, union_ranges};
pub use signal::{FeedHandle, FeedSignal, FeedWaker, TooManyFeeds};
pub use track::{Frame, TrackBuffer};
#[cfg(feature = "ffmpeg")]
pub(crate) use track::{GopKey, GopSnapshot, NextGop};

/// The kind of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrackKind {
    /// A `vide` track.
    Video,
    /// A `soun` track.
    Audio,
}

/// The limits for hostile appends (ADR 0048 section 8).
pub mod limits {
    /// The most bytes of a `moov` or `moof` box that the parser holds.
    pub const MAX_HELD_BOX: u64 = 16 << 20;
    /// The most frames of one `moof`.
    pub const MAX_FRAMES_PER_MOOF: usize = 100_000;
    /// The most `trun` boxes of one `traf`.
    pub const MAX_TRUNS: usize = 64;
    /// The most bytes of one frame (the packet bound of ADR 0047's
    /// pipeline).
    pub const MAX_FRAME_BYTES: usize = 16 << 20;
    /// The most bytes of an `avcC` or `AudioSpecificConfig`.
    pub const MAX_CONFIG_BYTES: usize = 64 << 10;
    /// The most sample entries of an `stsd` that are looked at.
    pub const MAX_SAMPLE_ENTRIES: usize = 4;
    /// The most tracks of an initialization segment that are read.
    pub const MAX_TRACKS: usize = 16;
    /// The most frames of a track buffer.
    pub const MAX_FRAMES_PER_TRACK: usize = 1_000_000;
    /// The most ranges of a track buffer.
    pub const MAX_RANGES: usize = 4_096;
    /// The most decoder configurations alive in a track buffer.
    pub const MAX_CONFIGS: usize = 64;
    /// The memory of a frame beyond its bytes, charged with them (the
    /// `Arc`, the table entry).
    pub const FRAME_OVERHEAD: usize = 64;
    /// The most frames of one append task; more go on in a continuation
    /// task (ADR 0048 section 4).
    pub const FRAMES_PER_TASK: usize = 100_000;
    /// The steps that a frame of an append counts for itself (its parse,
    /// its copy, the updates of the maps of its track buffer): about 0.4
    /// µs in a release build, the time of 30 to 40 steps of the track
    /// buffers.
    pub const FRAME_STEPS: usize = 32;
    /// The steps (the frames, and the GOPs, frames and ranges that the
    /// track buffers visit: see `track.rs`) after which an append task
    /// stops at the next frame boundary and goes on in a continuation task
    /// (ADR 0048 section 4): about 6 ms at the slowest measured rate (about
    /// 100 million steps a second, recomputes over one-frame GOPs; release
    /// build). With the worst case of one frame (a recompute over
    /// 1,000,000 one-frame GOPs: 4 million steps, 35 to 38 ms) a task takes
    /// at most about 50 ms.
    pub const TASK_WORK: usize = 500_000;
    /// The most steps of one append, over all its tasks: past it the append
    /// fails (ADR 0048 section 8). About 8 to 10 s of work at the slowest
    /// measured rate; real streams take at most 1/800 of it.
    pub const APPEND_WORK: usize = 1_000_000_000;
    /// The most frame bytes that one call of the parser gives out (it is
    /// called again after the coded frame processing took them): this
    /// bounds the frames that wait uncharged.
    pub const PARSE_CALL_BYTES: usize = 8 << 20;
    /// The largest presentation time after the offset, in microseconds
    /// (the page sees `f64` seconds, exact in this range).
    pub const MAX_TIME_US: i64 = 1 << 53;
    /// The quota of a `SourceBuffer` whose type names a video codec: 150
    /// MiB (Chromium accepted 149.3 MiB of segment bytes and refused the
    /// next 3.2 MB; probe `quota-video-bytes`).
    pub const VIDEO_QUOTA: usize = 150 << 20;
    /// The quota of an audio-only `SourceBuffer`, calibrated on the probe
    /// row `quota-audio-bytes`: with the noise stream's frames (about 690
    /// bytes each, so the 64 bytes of overhead add 9 %) 334 appends of 31.9
    /// KB fit and the 335th does not, as in Chromium (which counts 10.4
    /// MiB of segment bytes); any value from 11,812,663 to 11,847,999
    /// gives that (the test `the_quotas_give_chromiums_counts`).
    pub const AUDIO_QUOTA: usize = 11_830_000;
}

/// Why an append fails: the append error algorithm of MSE runs (ADR 0048
/// section 2).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// A box header with the size 0 or a size below the header.
    #[error("the box {} has the size {}", fourcc(.0), .1)]
    BoxSize([u8; 4], u64),
    /// A box or field that is shorter than its content.
    #[error("{0} is truncated")]
    Truncated(&'static str),
    /// A top-level box of a type that the byte stream format does not have.
    #[error("a top-level box of the unknown type {}", fourcc(.0))]
    UnknownBox([u8; 4]),
    /// A media segment before the first initialization segment.
    #[error("a media segment before the initialization segment")]
    MediaBeforeInit,
    /// A value that the byte stream format does not allow.
    #[error("{0}")]
    Invalid(String),
    /// A codec, an encryption or a layout that swb does not read.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// A limit of ADR 0048 section 8.
    #[error("{0} passes swb's limit")]
    Limit(&'static str),
    /// A time that does not fit (ticks, or microseconds after the offset).
    #[error("a time stamp is out of range")]
    TimeOverflow,
    /// A frame that its decoder could not take: H.264 NAL units that do not
    /// fill the sample, an empty AAC frame.
    #[error("a {0:?} frame is malformed")]
    BadSample(TrackKind),
    /// An initialization segment whose tracks do not match the type of the
    /// `SourceBuffer` (or the first initialization segment).
    #[error("{0}")]
    TrackMismatch(String),
    /// A `tfhd` with `base-data-offset-present` (MSE ISO BMFF byte stream
    /// format, "movie fragment relative addressing").
    #[error("a tfhd with base-data-offset")]
    BaseDataOffset,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "the messages of thiserror pass the field by reference"
)]
fn fourcc(kind: &[u8; 4]) -> String {
    boxes::fourcc_text(*kind)
}

/// `round(ticks × 10^6 / scale)`, rounding half away from zero; `None` if
/// the scale is 0 or the result does not fit `i64`.
pub fn ticks_to_us(ticks: i128, scale: u32) -> Option<i64> {
    if scale == 0 {
        return None;
    }
    let scale = i128::from(scale);
    let n = ticks.checked_mul(1_000_000)?;
    let q = n / scale;
    let r = n % scale;
    let q = if 2 * r.abs() >= scale {
        q + n.signum()
    } else {
        q
    };
    i64::try_from(q).ok()
}

/// A time that a page sets in microseconds: the nearest one, halves
/// rounded up (an offset of -0.0800005 s is -80000 µs: Chromium keeps a
/// frame at 0.08 s with it, measured in `offset-just-below-zero`); `None`
/// for a value that is not finite or does not fit.
pub fn seconds_to_us(seconds: f64) -> Option<i64> {
    let us = (seconds * 1e6 + 0.5).floor();
    (us.is_finite() && us.abs() <= 9.0e18).then_some(us as i64)
}

/// Microseconds as the seconds that a page reads.
pub fn us_to_seconds(us: i64) -> f64 {
    us as f64 / 1e6
}
