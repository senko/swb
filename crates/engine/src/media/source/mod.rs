//! Media Source Extensions in the engine (M15 step 3a, ADR 0048 sections 1,
//! 4, 5 and 7; <https://w3c.github.io/media-source/>): the records of the
//! `MediaSource` and `SourceBuffer` objects of a document ([`Sources`]),
//! the commands of scripts, the attachment to a media element through its
//! resource selection, the detaching, the append and removal tasks, and
//! what the element shows of them (`duration`, `buffered`, `seekable`, the
//! metadata).
//!
//! The module is `source` because it holds the records of the MSE sources and
//! buffers (`MediaSource`, `SourceBuffer`); its items are named `mse_*`
//! ([`MseOp`], `Media::mse_attach`, ...) so that they read as one group
//! next to the media element's own (`select.rs`, `load.rs`, `playback.rs`).
//! The parts, all `impl Media`:
//!
//! - this file: the records ([`Sources`], `SourceRecord`, `BufferRecord`),
//!   the limits, the error constructors, `type_supported`, and the members
//!   that read or release the records and queue the events;
//! - `commands.rs`: the commands of scripts on a source (`addSourceBuffer`,
//!   `removeSourceBuffer`, `endOfStream`, `duration`, the live seekable
//!   range) and on a buffer (`appendBuffer`, `abort`, `remove`, the setters);
//! - `tasks.rs`: the markers of the queue ([`MseOp`]): `mse_step`, the append
//!   and removal tasks, "initialization segment received", the duration
//!   growth, `progress`, and the failure of the element;
//! - `element.rs`: the element's side: attaching and detaching, the metadata,
//!   the packet feed, the natural size, and what the element reports
//!   (`buffered`, `seekable`, `duration`).
//!
//! **Tasks.** `appendBuffer()` and `remove()` check what the specification
//! checks, set `updating`, queue `updatestart` and then a marker
//! ([`super::Entry::Mse`]) in the queue of media element tasks. The page's
//! pump delivers the events before the marker and then runs it as a task of
//! its own ([`Media::mse_step`]): the segment parser loop and the coded
//! frame processing of `swb_media::mse` over at most
//! [`mse::limits::FRAMES_PER_TASK`] frames and about
//! [`mse::limits::TASK_WORK`] steps of the track buffers (more go on in a
//! continuation marker), then `update` and `updateend`. So an append completes at the
//! page time of its call in virtual time. The element's metadata
//! (`durationchange`, `resize`, `loadedmetadata`, `readyState` 1) comes in
//! a marker after the `updateend` of the append that brought the last
//! initialization segment: Chromium's `readyState` is still 0 in the
//! `updateend` listeners (measured, `mux-segments-in-media-source`).
//!
//! **Events** go to the objects as media element tasks
//! ([`swb_web::MediaTask::Mse`]); a load of the element does not drop them.
//!
//! **Playback** (M15 step 3b1, ADR 0048 section 6): with the metadata the
//! element gets a pipeline over the track buffers of its active buffers
//! (the packet feed of `swb_media`; `Fetch::start_feed`) and plays as for a
//! file: the pipeline's notes give `loadeddata`, `canplay`,
//! `canplaythrough`, the underruns (`waiting`, `readyState` 2) at the end
//! of the data and before gaps, the end of seeks and the end after
//! `endOfStream()` (`step.rs`, `playback.rs`). The `progress` of an append
//! that brings the data that playback waits for comes after those events
//! (`Element::mse_progress_held`). In virtual time the page's network
//! completions wait while the pipeline decodes an append
//! (`Media::source_pending`), so the events of the data come before the
//! page's next fetch completes on every run. A failure of the element stops
//! the pipeline; an idle pipeline gives its place to one that waits.

mod commands;
mod element;
mod tasks;

use std::collections::BTreeMap;
use std::sync::Arc;

use swb_dom::NodeId;
use swb_hash::HashMap;
use swb_media::mse::{self, AppendMode, ByteLease, ParseError, SourceBufferCore, TrackKind};
use swb_web::{
    EndOfStreamKind, MediaTask, MseError, MseId, MseTarget, SourceBufferInfo, SourceInfo,
    SourceState,
};

use super::Media;

/// The most `SourceBuffer` objects of one `MediaSource` (ADR 0048 section
/// 8: swb's choice; Chromium took 35 in the probe).
pub(crate) const MAX_BUFFERS: usize = 32;

/// The most `MediaSource` records of a document; `new MediaSource()` past
/// it makes a source that stays closed and cannot attach (one warning).
pub(crate) const MAX_SOURCES: usize = 65_536;

/// The most `SourceBuffer` objects of a document that are in a source
/// (`addSourceBuffer` past it throws `QuotaExceededError`, as it does at
/// [`MAX_BUFFERS`] in one source).
pub(crate) const MAX_BUFFERS_PER_DOCUMENT: usize = 4_096;

/// `progress` comes at most this often after appends (HTML: about every
/// 350 ms while data arrives).
const PROGRESS_EVERY_US: i64 = 350_000;

/// The prefix of the messages of Chromium's append errors (measured).
const APPEND_FAILED: &str = "PipelineStatus::CHUNK_DEMUXER_ERROR_APPEND_FAILED: ";

/// A marker of the queue of media element tasks: work of Media Source
/// Extensions that runs as a task of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MseOp {
    /// The append of the buffer (`serial` tells a dropped one).
    Append { buffer: MseId, serial: u64 },
    /// `remove(start, end)` of the buffer (microseconds; `end` `i64::MAX`
    /// for +Infinity).
    Remove {
        buffer: MseId,
        serial: u64,
        start: i64,
        end: i64,
    },
    /// Every buffer of the source has an initialization segment: the
    /// element's metadata.
    Metadata { source: MseId },
    /// The element fails after the end of the stream with an error
    /// (`SourceRecord::failure`).
    Fail { source: MseId },
}

/// The record of a `MediaSource`.
#[derive(Debug)]
struct SourceRecord {
    state: SourceState,
    /// `duration` in seconds (NaN, +Infinity or a finite value).
    duration: f64,
    /// `sourceBuffers` and `activeSourceBuffers`, in order.
    buffers: Vec<MseId>,
    active: Vec<MseId>,
    /// The attached element, and the last one (the owner of the events
    /// after a detach).
    element: Option<NodeId>,
    owner: Option<NodeId>,
    /// A source can be attached once (measured).
    was_attached: bool,
    live_range: Option<(f64, f64)>,
    /// The element's failure that waits for its task: the code and the
    /// message.
    failure: Option<(u16, String)>,
}

/// The record of a `SourceBuffer`.
#[derive(Debug)]
struct BufferRecord {
    source: MseId,
    removed: bool,
    updating: bool,
    /// A `remove()` runs (`abort()` throws then).
    removing: bool,
    /// Counts the appends and removals; a marker of another one does
    /// nothing.
    serial: u64,
    core: SourceBufferCore,
    /// `timestampOffset` and the append window as the page set them.
    window: (f64, f64),
    /// The first initialization segment came.
    has_init: bool,
    /// The kinds of the tracks of its initialization segment.
    track_kinds: (bool, bool),
}

/// The engine's share of the media byte budget for one buffer.
#[derive(Debug)]
struct Lease(Arc<swb_net::MediaLease>);

impl ByteLease for Lease {
    fn try_grow(&self, bytes: usize) -> bool {
        self.0.try_grow(bytes)
    }

    fn grow(&self, bytes: usize) {
        self.0.grow(bytes);
    }

    fn shrink(&self, bytes: usize) {
        self.0.shrink(bytes);
    }
}

/// The Media Source Extensions records of a document.
#[derive(Debug, Default)]
pub(crate) struct Sources {
    next: MseId,
    #[allow(clippy::struct_field_names, reason = "the `MediaSource` records")]
    sources: BTreeMap<MseId, SourceRecord>,
    buffers: BTreeMap<MseId, BufferRecord>,
    /// The records of `buffers` that are not removed (removed records stay
    /// until their wrappers are collected, so they are not bounded).
    live_buffers: usize,
    /// The object URLs of the sources.
    urls: HashMap<String, MseId>,
    warned: bool,
}

impl Sources {
    fn new_id(&mut self) -> MseId {
        self.next += 1;
        self.next
    }

    /// The source whose object URL is `url`.
    fn by_url(&self, url: &str) -> Option<MseId> {
        self.urls.get(url.split('#').next().unwrap_or(url)).copied()
    }
}

/// Seconds that a page set as microseconds; a positive value that does not
/// fit is the largest time (not 0: an `appendWindowStart` or `remove()`
/// start of 1e13 is after every frame).
fn us_saturating(seconds: f64) -> i64 {
    mse::seconds_to_us(seconds).unwrap_or(if seconds > 0.0 { i64::MAX } else { 0 })
}

/// The exception for a removed buffer.
fn removed() -> MseError {
    MseError::InvalidState(
        "This SourceBuffer has been removed from the parent media source.".to_owned(),
    )
}

fn busy() -> MseError {
    MseError::InvalidState(
        "This SourceBuffer is still processing an 'appendBuffer' or 'remove' operation.".to_owned(),
    )
}

fn not_open() -> MseError {
    MseError::InvalidState("The MediaSource's readyState is not 'open'.".to_owned())
}

fn not_found() -> MseError {
    MseError::NotFound("The SourceBuffer provided is not contained in this MediaSource.".to_owned())
}

fn in_segment() -> MseError {
    MseError::InvalidState(
        "The SourceBuffer is in the middle of parsing a media segment.".to_owned(),
    )
}

/// Seconds as Chromium writes them in an append error's message.
fn seconds_text(s: f64) -> String {
    if s.is_infinite() {
        if s > 0.0 { "inf" } else { "-inf" }.to_owned()
    } else {
        format!("{s}")
    }
}

/// What the element reports of an append error (Chromium's messages,
/// measured in `append-errors`).
fn append_error_message(error: &ParseError, window: (f64, f64)) -> String {
    let detail = match error {
        ParseError::BadSample(TrackKind::Video) => {
            "Failed to prepare video sample for decode".to_owned()
        }
        ParseError::BadSample(TrackKind::Audio) => {
            "Failed to prepare audio sample for decode".to_owned()
        }
        ParseError::TrackMismatch(message) => message.clone(),
        ParseError::BaseDataOffset => "Failure parsing MP4: TFHD base-data-offset not allowed by MSE. See https://www.w3.org/TR/mse-byte-stream-format-isobmff/#movie-fragment-relative-addressing".to_owned(),
        _ => format!(
            "RunSegmentParserLoop: stream parsing failed. append_window_start={} append_window_end={}",
            seconds_text(window.0),
            seconds_text(window.1)
        ),
    };
    log::warn!("a media source append failed: {error}");
    format!("{APPEND_FAILED}{detail}")
}

/// The frames of a buffer's track buffers.
fn frame_total(core: &SourceBufferCore) -> usize {
    core.store()
        .lock()
        .map_or(0, |s| s.tracks().map(mse::TrackBuffer::frame_count).sum())
}

/// Why the source ends with an error.
enum EndError {
    /// `endOfStream("network" | "decode")`.
    Called(EndOfStreamKind),
    /// The append error algorithm, with the element's message.
    Append(String),
}

/// Microsecond ranges as seconds.
fn ranges_to_seconds(ranges: &[(i64, i64)]) -> Vec<(f64, f64)> {
    ranges
        .iter()
        .map(|&(a, b)| (mse::us_to_seconds(a), mse::us_to_seconds(b)))
        .collect()
}

/// `MediaSource.isTypeSupported(type)`.
pub(crate) fn type_supported(type_: &str) -> bool {
    mse::is_type_supported(type_)
}

/// What `attach` made of a resource URL.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Attach {
    /// The URL is not a `MediaSource`'s.
    NotSource,
    /// The source is attached.
    Attached,
    /// The source cannot be attached (attached elsewhere, or once before).
    Failed,
}

impl Media {
    // ----- Records -----

    /// `new MediaSource()`.
    pub(crate) fn mse_new(&mut self) -> MseId {
        let id = self.sources.new_id();
        if self.sources.sources.len() >= MAX_SOURCES {
            if !self.sources.warned {
                self.sources.warned = true;
                log::warn!("more than {MAX_SOURCES} MediaSource objects; further ones stay closed");
            }
            return id;
        }
        self.sources.sources.insert(
            id,
            SourceRecord {
                state: SourceState::Closed,
                duration: f64::NAN,
                buffers: Vec::new(),
                active: Vec::new(),
                element: None,
                owner: None,
                was_attached: false,
                live_range: None,
                failure: None,
            },
        );
        id
    }

    /// What the source `id` reports.
    pub(crate) fn mse_source_info(&self, id: MseId) -> SourceInfo {
        match self.sources.sources.get(&id) {
            Some(s) => SourceInfo {
                state: s.state,
                duration: s.duration,
                buffers: s.buffers.clone(),
                active: s.active.clone(),
            },
            None => SourceInfo {
                state: SourceState::Closed,
                duration: f64::NAN,
                buffers: Vec::new(),
                active: Vec::new(),
            },
        }
    }

    /// What the buffer `id` reports.
    pub(crate) fn mse_buffer_info(&self, id: MseId) -> SourceBufferInfo {
        match self.sources.buffers.get(&id) {
            Some(b) => SourceBufferInfo {
                removed: b.removed,
                updating: b.updating && !b.removed,
                sequence: b.core.mode() == AppendMode::Sequence,
                timestamp_offset: mse::us_to_seconds(b.core.timestamp_offset()),
                window_start: b.window.0,
                window_end: b.window.1,
                quota: b.core.quota(),
            },
            None => SourceBufferInfo {
                removed: true,
                updating: false,
                sequence: false,
                timestamp_offset: 0.0,
                window_start: 0.0,
                window_end: f64::INFINITY,
                quota: usize::MAX,
            },
        }
    }

    /// `buffered` of the buffer `id` (seconds).
    pub(crate) fn mse_buffered(&self, id: MseId) -> Result<Vec<(f64, f64)>, MseError> {
        let buffer = self
            .sources
            .buffers
            .get(&id)
            .filter(|b| !b.removed)
            .ok_or_else(removed)?;
        let ended = self
            .sources
            .sources
            .get(&buffer.source)
            .is_some_and(|s| s.state == SourceState::Ended);
        Ok(ranges_to_seconds(&buffer.core.buffered(ended)))
    }

    /// `URL.createObjectURL(source)` made `url`.
    pub(crate) fn mse_url(&mut self, id: MseId, url: &str) {
        self.sources.urls.insert(url.to_owned(), id);
    }

    /// `URL.revokeObjectURL(url)`.
    pub(crate) fn mse_url_revoked(&mut self, url: &str) {
        self.sources
            .urls
            .remove(url.split('#').next().unwrap_or(url));
    }

    /// The wrappers of `ids` were collected: closed sources and removed
    /// buffers lose their records.
    pub(crate) fn mse_released(&mut self, ids: &[MseId]) {
        for id in ids {
            if self
                .sources
                .sources
                .get(id)
                .is_some_and(|s| s.state == SourceState::Closed && s.element.is_none())
            {
                self.sources.sources.remove(id);
                self.sources.urls.retain(|_, s| s != id);
            }
            if self.sources.buffers.get(id).is_some_and(|b| b.removed) {
                self.sources.buffers.remove(id);
            }
        }
    }

    // ----- Events -----

    /// Queues the event `name` at `target` for the source `source`'s
    /// element.
    fn mse_event(&mut self, source: MseId, target: MseTarget, name: &'static str) {
        let Some(owner) = self
            .sources
            .sources
            .get(&source)
            .and_then(|s| s.element.or(s.owner))
        else {
            return;
        };
        self.push_task(owner, owner, MediaTask::Mse(target, name));
    }

    /// An `ended` source opens again (`appendBuffer`, `remove` and the
    /// setters of an `ended` source; MSE "prepare append").
    fn reopen(&mut self, source: MseId) {
        if let Some(s) = self.sources.sources.get_mut(&source)
            && s.state == SourceState::Ended
        {
            s.state = SourceState::Open;
            self.mse_event(source, MseTarget::Source(source), "sourceopen");
            self.mse_feed_ended(source, false);
        }
    }

    /// A buffer leaves its source: it is removed and its frames go.
    fn drop_buffer(&mut self, id: MseId) {
        if let Some(buffer) = self.sources.buffers.get_mut(&id) {
            if !buffer.removed {
                self.sources.live_buffers = self.sources.live_buffers.saturating_sub(1);
            }
            buffer.removed = true;
            buffer.updating = false;
            buffer.removing = false;
            buffer.serial += 1;
            buffer.core.reset_parser();
            buffer.core.remove(0, i64::MAX, None);
        }
    }

    /// The element of the buffer's source.
    fn element_of(&self, source: MseId) -> Option<NodeId> {
        self.sources.sources.get(&source).and_then(|s| s.element)
    }

    /// MSE "duration change": the source's duration and the element's,
    /// with `durationchange` at the element.
    fn duration_change(&mut self, id: MseId, seconds: f64) {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        if source.duration == seconds || (source.duration.is_nan() && seconds.is_nan()) {
            return;
        }
        source.duration = seconds;
        if let Some(node) = source.element {
            self.queue(node, "durationchange");
            self.mse_duration_changed(node, seconds);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_error_messages_are_chromiums() {
        assert_eq!(
            append_error_message(&ParseError::MediaBeforeInit, (0.0, f64::INFINITY)),
            "PipelineStatus::CHUNK_DEMUXER_ERROR_APPEND_FAILED: RunSegmentParserLoop: stream parsing failed. append_window_start=0 append_window_end=inf"
        );
        assert_eq!(
            append_error_message(&ParseError::BadSample(TrackKind::Video), (0.0, 1.5)),
            "PipelineStatus::CHUNK_DEMUXER_ERROR_APPEND_FAILED: Failed to prepare video sample for decode"
        );
        assert_eq!(seconds_text(0.5), "0.5");
        assert_eq!(seconds_text(f64::INFINITY), "inf");
    }

    #[test]
    fn seconds_that_do_not_fit_are_the_largest_time() {
        assert_eq!(us_saturating(1.5), 1_500_000);
        assert_eq!(us_saturating(1e13), i64::MAX);
        assert_eq!(us_saturating(f64::INFINITY), i64::MAX);
        assert_eq!(us_saturating(0.0), 0);
    }
}
