//! Media Source Extensions in the engine (M15 step 3a, ADR 0048 sections 1,
//! 4, 5 and 7; <https://w3c.github.io/media-source/>): the records of the
//! `MediaSource` and `SourceBuffer` objects of a document ([`Sources`]),
//! the commands of scripts, the attachment to a media element through its
//! resource selection, the detaching, the append and removal tasks, and
//! what the element shows of them (`duration`, `buffered`, `seekable`, the
//! metadata).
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

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use swb_dom::NodeId;
use swb_media::mse::{
    self, AppendMode, AppendStep, ByteLease, ParseError, SourceBufferCore, TrackKind,
};
use swb_web::{
    EndOfStreamKind, MediaInfo, MediaTask, MseError, MseId, MseTarget, SourceBufferCommand,
    SourceBufferInfo, SourceCommand, SourceInfo, SourceState,
};

use super::select::Cx;
use super::{
    Entry, HAVE_ENOUGH_DATA, HAVE_METADATA, HAVE_NOTHING, Media, NETWORK_IDLE, NETWORK_NO_SOURCE,
    Phase,
};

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
        Ok(seconds(&buffer.core.buffered(ended)))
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

    // ----- Attaching and detaching -----

    /// The resource selection chose `url` for `node`: a `MediaSource`'s
    /// URL attaches the source (MSE "attaching to a media element"):
    /// `sourceopen` comes after `loadstart`.
    pub(super) fn mse_attach(&mut self, node: NodeId, url: &str) -> Attach {
        let Some(id) = self.sources.by_url(url) else {
            return Attach::NotSource;
        };
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return Attach::Failed;
        };
        if source.state != SourceState::Closed || source.was_attached {
            return Attach::Failed;
        }
        source.state = SourceState::Open;
        source.element = Some(node);
        source.owner = Some(node);
        source.was_attached = true;
        if let Some(element) = self.elements.get_mut(&node) {
            element.source = Some(id);
            element.phase = Phase::Source;
        }
        self.mse_event(id, MseTarget::Source(id), "sourceopen");
        Attach::Attached
    }

    /// MSE "detaching from a media element" (the element's load algorithm,
    /// or a failure at `HAVE_NOTHING`): the source closes, its buffers go
    /// (`removesourcebuffer` at each list that had some), `sourceclose`.
    pub(super) fn mse_detach(&mut self, node: NodeId, id: MseId) {
        if let Some(element) = self.elements.get_mut(&node) {
            element.source = None;
            // The pipeline of the packet feed closes.
            element.fetch = None;
            element.mse_progress_held = false;
        }
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        source.state = SourceState::Closed;
        source.duration = f64::NAN;
        source.element = None;
        source.owner = Some(node);
        let active = std::mem::take(&mut source.active);
        let buffers = std::mem::take(&mut source.buffers);
        for buffer in &buffers {
            self.drop_buffer(*buffer);
        }
        if !active.is_empty() {
            self.mse_event(id, MseTarget::ActiveBuffers(id), "removesourcebuffer");
        }
        if !buffers.is_empty() {
            self.mse_event(id, MseTarget::Buffers(id), "removesourcebuffer");
        }
        self.mse_event(id, MseTarget::Source(id), "sourceclose");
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

    // ----- MediaSource commands -----

    /// A command of a script on the source `id`.
    pub(crate) fn mse_source_command(
        &mut self,
        cx: &Cx<'_>,
        id: MseId,
        command: SourceCommand,
    ) -> Result<Option<MseId>, MseError> {
        match command {
            SourceCommand::AddSourceBuffer(type_) => {
                self.add_source_buffer(cx, id, &type_).map(Some)
            }
            SourceCommand::RemoveSourceBuffer(buffer) => {
                self.remove_source_buffer(id, buffer).map(|()| None)
            }
            SourceCommand::EndOfStream(kind) => self.end_of_stream_call(id, kind).map(|()| None),
            SourceCommand::SetDuration(seconds) => self.set_duration(id, seconds).map(|()| None),
            SourceCommand::SetLiveSeekableRange(start, end) => {
                let source = self.open_source(id)?;
                if start < 0.0 || start > end {
                    return Err(MseError::Type(
                        "The start provided is outside the range [0, end].".to_owned(),
                    ));
                }
                source.live_range = Some((start, end));
                Ok(None)
            }
            SourceCommand::ClearLiveSeekableRange => {
                self.open_source(id)?.live_range = None;
                Ok(None)
            }
        }
    }

    /// The source `id` if it is open.
    fn open_source(&mut self, id: MseId) -> Result<&mut SourceRecord, MseError> {
        self.sources
            .sources
            .get_mut(&id)
            .filter(|s| s.state == SourceState::Open)
            .ok_or_else(not_open)
    }

    /// `addSourceBuffer(type)`.
    fn add_source_buffer(
        &mut self,
        cx: &Cx<'_>,
        id: MseId,
        type_: &str,
    ) -> Result<MseId, MseError> {
        let kinds = mse::parse_type(type_)
            .filter(|_| mse::is_type_supported(type_))
            .map(|t| t.kinds)
            .ok_or_else(|| {
                MseError::NotSupported(format!("The type provided ('{type_}') is unsupported."))
            })?;
        let count = self.sources.sources.get(&id).map_or(0, |s| s.buffers.len());
        if count >= MAX_BUFFERS {
            return Err(MseError::QuotaExceeded(
                "This MediaSource has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.".to_owned(),
            ));
        }
        if self.sources.live_buffers >= MAX_BUFFERS_PER_DOCUMENT {
            return Err(MseError::QuotaExceeded(
                "This document has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.".to_owned(),
            ));
        }
        self.open_source(id)?;
        let buffer = self.sources.new_id();
        let lease: Arc<dyn ByteLease> =
            Arc::new(Lease(swb_net::MediaLease::new(cx.loader.media_budget())));
        self.sources.buffers.insert(
            buffer,
            BufferRecord {
                source: id,
                removed: false,
                updating: false,
                removing: false,
                serial: 0,
                core: SourceBufferCore::new(kinds, lease),
                window: (0.0, f64::INFINITY),
                has_init: false,
                track_kinds: (false, false),
            },
        );
        self.sources.live_buffers += 1;
        if let Some(source) = self.sources.sources.get_mut(&id) {
            source.buffers.push(buffer);
        }
        self.mse_event(id, MseTarget::Buffers(id), "addsourcebuffer");
        Ok(buffer)
    }

    /// `removeSourceBuffer(buffer)`.
    fn remove_source_buffer(&mut self, id: MseId, buffer: MseId) -> Result<(), MseError> {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return Err(not_found());
        };
        let Some(index) = source.buffers.iter().position(|&b| b == buffer) else {
            return Err(not_found());
        };
        source.buffers.remove(index);
        let was_active = source.active.contains(&buffer);
        source.active.retain(|&b| b != buffer);
        let updating = self
            .sources
            .buffers
            .get(&buffer)
            .is_some_and(|b| b.updating);
        self.drop_buffer(buffer);
        if updating {
            self.mse_event(id, MseTarget::Buffer(buffer), "abort");
            self.mse_event(id, MseTarget::Buffer(buffer), "updateend");
        }
        if was_active {
            self.mse_event(id, MseTarget::ActiveBuffers(id), "removesourcebuffer");
        }
        self.mse_event(id, MseTarget::Buffers(id), "removesourcebuffer");
        Ok(())
    }

    /// True if a buffer of the source `id` updates.
    fn any_updating(&self, id: MseId) -> bool {
        self.sources.sources.get(&id).is_some_and(|s| {
            s.buffers
                .iter()
                .any(|b| self.sources.buffers.get(b).is_some_and(|b| b.updating))
        })
    }

    /// `endOfStream(error)`.
    fn end_of_stream_call(
        &mut self,
        id: MseId,
        kind: Option<EndOfStreamKind>,
    ) -> Result<(), MseError> {
        self.open_source(id)?;
        if self.any_updating(id) {
            return Err(MseError::InvalidState(
                "The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.".to_owned(),
            ));
        }
        self.end_of_stream(id, kind.map(EndError::Called));
        Ok(())
    }

    /// `duration = seconds`.
    fn set_duration(&mut self, id: MseId, seconds: f64) -> Result<(), MseError> {
        if seconds.is_nan() || seconds < 0.0 {
            return Err(MseError::Type(format!(
                "The value provided ({seconds}) is negative or NaN."
            )));
        }
        self.open_source(id)?;
        if self.any_updating(id) {
            return Err(MseError::InvalidState(
                "The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.".to_owned(),
            ));
        }
        let highest = self.highest_pts(id);
        if highest.is_some_and(|h| seconds < mse::us_to_seconds(h)) {
            return Err(MseError::InvalidState(
                "Setting duration below highest presentation timestamp of any buffered coded frames is disallowed. Instead, first do asynchronous remove(newDuration, oldDuration) on all sourceBuffers, where newDuration < oldDuration.".to_owned(),
            ));
        }
        self.duration_change(id, seconds);
        Ok(())
    }

    /// The highest presentation time of a buffered frame of the source.
    fn highest_pts(&self, id: MseId) -> Option<i64> {
        let source = self.sources.sources.get(&id)?;
        source
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .filter_map(|b| {
                let store = b
                    .core
                    .store()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store
                    .tracks()
                    .filter_map(mse::TrackBuffer::highest_pts)
                    .max()
            })
            .max()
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

    /// MSE "end of stream": the source ends (`sourceended`); without an
    /// error the duration becomes the highest buffered end; with one the
    /// element fails in a later task ([`MseOp::Fail`]: Chromium's
    /// `video.error` is still null in the listeners of the `updateend` of
    /// a failed append, measured in `append-busy-and-abort`).
    fn end_of_stream(&mut self, id: MseId, error: Option<EndError>) {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        source.state = SourceState::Ended;
        let node = source.element;
        self.mse_event(id, MseTarget::Source(id), "sourceended");
        self.mse_feed_ended(id, true);
        let ready = node
            .and_then(|n| self.elements.get(&n))
            .map_or(HAVE_NOTHING, |e| e.ready_state);
        let failure = match error {
            None => {
                match self.highest_end(id) {
                    Some(highest) => self.duration_change(id, mse::us_to_seconds(highest)),
                    // Without frames the duration stays, and Chromium fires
                    // `durationchange` anyway (measured: `initOnly` and
                    // `empty` of `end-of-stream`).
                    None => {
                        if let Some(node) = node {
                            self.queue(node, "durationchange");
                        }
                    }
                }
                // No initialization segment: the element fails as an
                // unsupported source (measured, `end-of-stream`).
                let any_init = self.sources.sources.get(&id).is_some_and(|s| {
                    s.buffers
                        .iter()
                        .any(|b| self.sources.buffers.get(b).is_some_and(|b| b.has_init))
                });
                (ready == HAVE_NOTHING && !any_init)
                    .then(|| (4, super::backend::FORMAT_ERROR.to_owned()))
            }
            Some(EndError::Called(EndOfStreamKind::Network)) => Some((
                2,
                "PipelineStatus::CHUNK_DEMUXER_ERROR_EOS_STATUS_NETWORK_ERROR".to_owned(),
            )),
            Some(EndError::Called(EndOfStreamKind::Decode)) => Some((
                3,
                "PipelineStatus::CHUNK_DEMUXER_ERROR_EOS_STATUS_DECODE_ERROR".to_owned(),
            )),
            Some(EndError::Append(message)) => Some((3, message)),
        };
        if let Some(failure) = failure
            && let Some(source) = self.sources.sources.get_mut(&id)
        {
            source.failure = Some(failure);
            self.events
                .push_back(Entry::Mse(MseOp::Fail { source: id }));
        }
    }

    /// The failure that [`Media::end_of_stream`] put off: code 4 while the
    /// element has nothing (the source detaches), else the code it was
    /// given.
    fn run_failure(&mut self, id: MseId) {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        let (Some((code, message)), Some(node)) = (source.failure.take(), source.element) else {
            return;
        };
        let ready = self
            .elements
            .get(&node)
            .map_or(HAVE_NOTHING, |e| e.ready_state);
        let code = if ready == HAVE_NOTHING { 4 } else { code };
        self.mse_fail(node, id, code, &message);
    }

    /// The element fails with `code`: at `HAVE_NOTHING` the source
    /// detaches (HTML "dedicated media source failure steps"); later the
    /// element keeps it, idle.
    fn mse_fail(&mut self, node: NodeId, id: MseId, code: u16, message: &str) {
        let error = self.new_error(code, message);
        let now_ms = self.now_ms();
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        // Playback stops where it is: the pipeline closes, and `readyState`
        // stays (Chromium: 1 after `endOfStream("decode")` right after an
        // append, row `end-of-stream`).
        if element.fetch.is_some() {
            element.frozen = Some(element.position(now_ms));
            element.fetch = None;
            element.mse_progress_held = false;
        }
        element.error = Some(error);
        if code == 4 {
            element.network_state = NETWORK_NO_SOURCE;
            element.phase = Phase::Failed;
            self.queue(node, "error");
            self.mse_detach(node, id);
        } else {
            element.network_state = NETWORK_IDLE;
            self.queue(node, "error");
        }
    }

    /// The highest end of the buffered ranges of the source's buffers.
    fn highest_end(&self, id: MseId) -> Option<i64> {
        let source = self.sources.sources.get(&id)?;
        source
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .filter_map(|b| b.core.highest_end())
            .max()
    }

    // ----- SourceBuffer commands -----

    /// A command of a script on the buffer `id`.
    pub(crate) fn mse_buffer_command(
        &mut self,
        id: MseId,
        command: SourceBufferCommand,
    ) -> Result<(), MseError> {
        let source = {
            let buffer = self.sources.buffers.get(&id).ok_or_else(removed)?;
            if buffer.removed {
                return Err(removed());
            }
            buffer.source
        };
        match command {
            SourceBufferCommand::Append(bytes) => self.append_buffer(id, source, bytes),
            SourceBufferCommand::Abort => self.abort(id, source),
            SourceBufferCommand::Remove(start, end) => self.remove(id, source, start, end),
            SourceBufferCommand::SetSequence(sequence) => {
                self.check_idle(id)?;
                self.reopen(source);
                let mode = if sequence {
                    AppendMode::Sequence
                } else {
                    AppendMode::Segments
                };
                if !self.buffer_mut(id)?.core.set_mode(mode) {
                    return Err(in_segment());
                }
                Ok(())
            }
            SourceBufferCommand::SetTimestampOffset(seconds) => {
                self.check_idle(id)?;
                self.reopen(source);
                let limit = mse::limits::MAX_TIME_US as f64 * 2.0;
                let us = mse::seconds_to_us(seconds.clamp(-limit / 1e6, limit / 1e6))
                    .unwrap_or_default();
                if !self.buffer_mut(id)?.core.set_timestamp_offset(us) {
                    return Err(in_segment());
                }
                Ok(())
            }
            SourceBufferCommand::SetWindowStart(seconds) => {
                self.check_idle(id)?;
                let buffer = self.buffer_mut(id)?;
                if seconds < 0.0 || seconds >= buffer.window.1 {
                    return Err(MseError::Type(format!(
                        "The value provided ({seconds}) is outside the range [0, {}).",
                        buffer.window.1
                    )));
                }
                buffer.window.0 = seconds;
                let end = buffer.core.append_window().1;
                buffer.core.set_append_window(us_saturating(seconds), end);
                Ok(())
            }
            SourceBufferCommand::SetWindowEnd(seconds) => {
                self.check_idle(id)?;
                let buffer = self.buffer_mut(id)?;
                if seconds.is_nan() || seconds <= buffer.window.0 {
                    return Err(MseError::Type(format!(
                        "The value provided ({seconds}) is less than or equal to appendWindowStart."
                    )));
                }
                buffer.window.1 = seconds;
                let start = buffer.core.append_window().0;
                let end = if seconds.is_infinite() {
                    None
                } else {
                    mse::seconds_to_us(seconds)
                };
                buffer.core.set_append_window(start, end);
                Ok(())
            }
            SourceBufferCommand::ChangeType(type_) => {
                self.check_idle(id)?;
                let kinds = mse::parse_type(&type_)
                    .filter(|_| mse::is_type_supported(&type_))
                    .map(|t| t.kinds)
                    .ok_or_else(|| {
                        MseError::NotSupported(format!(
                            "Changing to the type provided ('{type_}') is not supported."
                        ))
                    })?;
                self.reopen(source);
                self.buffer_mut(id)?.core.change_type(kinds);
                Ok(())
            }
        }
    }

    fn buffer_mut(&mut self, id: MseId) -> Result<&mut BufferRecord, MseError> {
        self.sources.buffers.get_mut(&id).ok_or_else(removed)
    }

    /// `InvalidStateError` while the buffer updates.
    fn check_idle(&self, id: MseId) -> Result<(), MseError> {
        if self.sources.buffers.get(&id).is_some_and(|b| b.updating) {
            return Err(busy());
        }
        Ok(())
    }

    /// The element of the buffer's source.
    fn element_of(&self, source: MseId) -> Option<NodeId> {
        self.sources.sources.get(&source).and_then(|s| s.element)
    }

    /// `appendBuffer(data)`: MSE "prepare append" (with the eviction and
    /// the quota), then `updatestart` and the append marker.
    fn append_buffer(&mut self, id: MseId, source: MseId, bytes: Vec<u8>) -> Result<(), MseError> {
        self.check_idle(id)?;
        let node = self.element_of(source);
        if node
            .and_then(|n| self.elements.get(&n))
            .is_some_and(|e| e.error.is_some())
        {
            return Err(MseError::InvalidState(
                "The HTMLMediaElement.error attribute is not null.".to_owned(),
            ));
        }
        if self
            .sources
            .sources
            .get(&source)
            .is_none_or(|s| s.state == SourceState::Closed)
        {
            return Err(removed());
        }
        self.reopen(source);
        let now_ms = self.now_ms();
        let current_us = node
            .and_then(|n| self.elements.get(&n))
            .map_or(0, |e| (e.position(now_ms) * 1e6).round() as i64);
        let buffer = self.buffer_mut(id)?;
        if buffer.core.prepare_append(bytes.len(), current_us).is_err() {
            return Err(MseError::QuotaExceeded(
                "The SourceBuffer is full, and cannot free space to append additional buffers."
                    .to_owned(),
            ));
        }
        buffer.core.begin_append(bytes);
        buffer.updating = true;
        buffer.serial += 1;
        let serial = buffer.serial;
        self.mse_event(source, MseTarget::Buffer(id), "updatestart");
        self.events
            .push_back(Entry::Mse(MseOp::Append { buffer: id, serial }));
        Ok(())
    }

    /// `abort()`.
    fn abort(&mut self, id: MseId, source: MseId) -> Result<(), MseError> {
        if self
            .sources
            .sources
            .get(&source)
            .is_none_or(|s| s.state != SourceState::Open)
        {
            return Err(not_open());
        }
        let buffer = self.buffer_mut(id)?;
        if buffer.removing {
            return Err(MseError::InvalidState(
                "Aborting asynchronous remove() operation is disallowed.".to_owned(),
            ));
        }
        let updating = std::mem::take(&mut buffer.updating);
        buffer.serial += 1;
        buffer.core.reset_parser();
        buffer.window = (0.0, f64::INFINITY);
        buffer.core.set_append_window(0, None);
        if updating {
            self.mse_event(source, MseTarget::Buffer(id), "abort");
            self.mse_event(source, MseTarget::Buffer(id), "updateend");
        }
        Ok(())
    }

    /// `remove(start, end)`: the checks, then `updatestart` and the
    /// removal marker.
    fn remove(&mut self, id: MseId, source: MseId, start: f64, end: f64) -> Result<(), MseError> {
        self.check_idle(id)?;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map_or(f64::NAN, |s| s.duration);
        if duration.is_nan() {
            return Err(MseError::Type(
                "The MediaSource's duration is NaN.".to_owned(),
            ));
        }
        if start < 0.0 || start > duration {
            return Err(MseError::Type(format!(
                "The start provided ({start}) is outside the range (0, {duration})."
            )));
        }
        if end.is_nan() || end <= start {
            return Err(MseError::Type(format!(
                "The end value provided ({end}) must be greater than the start value provided ({start})."
            )));
        }
        self.reopen(source);
        let buffer = self.buffer_mut(id)?;
        buffer.updating = true;
        buffer.removing = true;
        buffer.serial += 1;
        let serial = buffer.serial;
        let start = us_saturating(start);
        let end = if end.is_infinite() {
            i64::MAX
        } else {
            mse::seconds_to_us(end).unwrap_or(i64::MAX)
        };
        self.mse_event(source, MseTarget::Buffer(id), "updatestart");
        self.events.push_back(Entry::Mse(MseOp::Remove {
            buffer: id,
            serial,
            start,
            end,
        }));
        Ok(())
    }

    // ----- The tasks -----

    /// Runs a marker of the queue.
    pub(super) fn mse_step(&mut self, cx: &Cx<'_>, op: MseOp) {
        match op {
            MseOp::Append { buffer, serial } => self.run_append(buffer, serial),
            MseOp::Remove {
                buffer,
                serial,
                start,
                end,
            } => self.run_remove(buffer, serial, start, end),
            MseOp::Metadata { source } => self.mse_metadata(cx, source),
            MseOp::Fail { source } => self.run_failure(source),
        }
    }

    /// The `MediaSource` attached to `node`, if any.
    pub(super) fn mse_of(&self, node: NodeId) -> Option<MseId> {
        self.elements.get(&node).and_then(|e| e.source)
    }

    /// The pipeline of `node`'s `MediaSource` failed before it decoded
    /// anything (a decoder that its configuration does not open): the
    /// element fails with the failure's code (ADR 0048 section 6).
    pub(super) fn mse_pipeline_failed(&mut self, node: NodeId, failure: &super::backend::Failure) {
        let Some(id) = self.mse_of(node) else {
            return;
        };
        if let Some(element) = self.elements.get_mut(&node) {
            element.fetch = None;
        }
        log::warn!("a media source's pipeline failed: {}", failure.message);
        let code = if failure.code == 4 { 3 } else { failure.code };
        self.mse_fail(node, id, code, &failure.message);
    }

    /// The packet feed of `node`'s `MediaSource` starts (M15 step 3b1, ADR
    /// 0048 section 6): a pipeline over the track buffers of the active
    /// buffers (the first with a video track and the first with an audio
    /// track, in `sourceBuffers` order), with the element's volume and
    /// painted state. The element's metadata comes from the initialization
    /// segments (`mse_metadata`).
    fn mse_start_feed(&mut self, cx: &Cx<'_>, node: NodeId, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let (mut video, mut audio) = (None, None);
        for b in record
            .active
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
        {
            if b.track_kinds.0 && video.is_none() {
                video = Some(b.core.feed_handle());
            }
            if b.track_kinds.1 && audio.is_none() {
                audio = Some(b.core.feed_handle());
            }
        }
        let duration = record.duration;
        let ended = record.state == SourceState::Ended;
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        let Some(mut fetch) = super::Fetch::start_feed(
            &self.ctx,
            cx.loader,
            (video, audio),
            element.video,
            duration,
        ) else {
            return;
        };
        fetch.set_gain(if element.muted {
            0.0
        } else {
            element.volume as f32
        });
        if !element.painted {
            fetch.set_painted(false);
        }
        if ended {
            fetch.set_feed_ended(true);
        }
        element.fetch = Some(fetch);
    }

    /// The source's duration changed: the element's timeline and its
    /// pipeline follow.
    fn mse_duration_changed(&mut self, node: NodeId, seconds: f64) {
        if let Some(element) = self.elements.get_mut(&node) {
            if let Some(meta) = &mut element.meta {
                meta.duration = seconds;
            }
            if let Some(fetch) = &mut element.fetch {
                fetch.set_duration(seconds);
            }
        }
    }

    /// `endOfStream()` (or a reopen): the pipeline drains at the end of the
    /// data, or not.
    fn mse_feed_ended(&mut self, source: MseId, ended: bool) {
        let Some(node) = self.element_of(source) else {
            return;
        };
        if let Some(fetch) = self.elements.get_mut(&node).and_then(|e| e.fetch.as_mut()) {
            fetch.set_feed_ended(ended);
        }
    }

    /// The buffer `id` if it still waits for the operation `serial`.
    fn current(&mut self, id: MseId, serial: u64) -> Option<&mut BufferRecord> {
        self.sources
            .buffers
            .get_mut(&id)
            .filter(|b| !b.removed && b.updating && b.serial == serial)
    }

    /// MSE "buffer append": the segment parser loop over the bytes, at most
    /// [`mse::limits::FRAMES_PER_TASK`] frames and about
    /// [`mse::limits::TASK_WORK`] steps in this task.
    fn run_append(&mut self, id: MseId, serial: u64) {
        let Some(buffer) = self.current(id, serial) else {
            return;
        };
        let before = frame_total(&buffer.core);
        let started = std::time::Instant::now();
        let step = buffer.core.run(mse::limits::FRAMES_PER_TASK);
        let after = frame_total(&buffer.core);
        // The cost of the parser and of the coded frame processing in this
        // task, for the measurements of the player (docs/testing.md "The
        // videojs.org player"; the log target `task-time`).
        log::trace!(
            target: "task-time",
            "append of buffer {id:?}: {:.3} ms, {} frames",
            started.elapsed().as_secs_f64() * 1e3,
            after.saturating_sub(before)
        );
        let (source, window) = (buffer.source, buffer.window);
        let first = buffer.core.take_first_init();
        if let Some(first) = &first {
            buffer.has_init = true;
            buffer.track_kinds = (
                first.init.track(TrackKind::Video).is_some(),
                first.init.track(TrackKind::Audio).is_some(),
            );
        }
        if !matches!(step, AppendStep::More) {
            buffer.updating = false;
        }
        if first.is_some() {
            self.init_received(source);
        }
        match step {
            AppendStep::More => {
                self.events
                    .push_back(Entry::Mse(MseOp::Append { buffer: id, serial }));
            }
            AppendStep::Done => {
                self.mse_event(source, MseTarget::Buffer(id), "update");
                self.mse_event(source, MseTarget::Buffer(id), "updateend");
                // The duration grows at once; its `durationchange` comes
                // after `updateend` (Chromium's listeners of `updateend`
                // have not seen it, measured in `end-of-stream`).
                self.grow_duration(source);
                self.after_append(source, after != before);
            }
            AppendStep::Error(error) => {
                let message = append_error_message(&error, window);
                self.mse_event(source, MseTarget::Buffer(id), "error");
                self.mse_event(source, MseTarget::Buffer(id), "updateend");
                self.end_of_stream(source, Some(EndError::Append(message)));
            }
        }
    }

    /// The part of "initialization segment received" for the source: the
    /// active buffers (`addsourcebuffer` at `activeSourceBuffers` for a
    /// buffer that became active).
    fn init_received(&mut self, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let mut active = Vec::new();
        let (mut video, mut audio) = (false, false);
        for b in &record.buffers {
            let Some(buffer) = self.sources.buffers.get(b).filter(|b| b.has_init) else {
                continue;
            };
            let (v, a) = buffer.track_kinds;
            if (v && !video) || (a && !audio) {
                active.push(*b);
                video |= v;
                audio |= a;
            }
        }
        let added = active.iter().any(|b| !record.active.contains(b));
        if let Some(record) = self.sources.sources.get_mut(&source) {
            record.active = active;
        }
        if added {
            self.mse_event(source, MseTarget::ActiveBuffers(source), "addsourcebuffer");
        }
    }

    /// The duration grows to the group end of the buffers when the frames
    /// pass it (MSE "coded frame processing", the last step).
    fn grow_duration(&mut self, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        if !record.duration.is_finite() {
            return;
        }
        let end = record
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .map(|b| b.core.group_end())
            .max()
            .unwrap_or(0);
        let end = mse::us_to_seconds(end);
        if end > record.duration {
            self.duration_change(source, end);
        }
    }

    /// After an append: the metadata marker when every buffer has an
    /// initialization segment, and `progress` after new frames.
    fn after_append(&mut self, source: MseId, new_frames: bool) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let Some(node) = record.element else {
            return;
        };
        let all_init = !record.buffers.is_empty()
            && record
                .buffers
                .iter()
                .all(|b| self.sources.buffers.get(b).is_some_and(|b| b.has_init));
        let now = self.now_us;
        // `progress` when the element's buffered ranges grew: an append to
        // one buffer of two that adds nothing to their intersection fires
        // none (measured, `mux-append-order`: `progress` after the audio
        // segment, not after the video segment before it).
        let buffered = new_frames
            .then(|| self.mse_element_buffered(source))
            .filter(|b| !b.is_empty());
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        if all_init && element.ready_state == HAVE_NOTHING && !element.mse_metadata_queued {
            element.mse_metadata_queued = true;
            self.events
                .push_back(Entry::Mse(MseOp::Metadata { source }));
            return;
        }
        let Some(buffered) = buffered else {
            return;
        };
        if element.ready_state >= HAVE_METADATA
            && element.mse_buffered_seen != buffered
            && element
                .mse_progress_at
                .is_none_or(|t| now.saturating_sub(t) >= PROGRESS_EVERY_US)
        {
            element.mse_progress_at = Some(now);
            element.mse_buffered_seen = buffered;
            // While playback waits for data, the append may bring it: its
            // `progress` comes after `canplay` and `canplaythrough` (or when
            // the pipeline settles without the data).
            if element.ready_state < HAVE_ENOUGH_DATA && element.fetch.is_some() {
                element.mse_progress_held = true;
            } else {
                self.queue(node, "progress");
            }
        }
    }

    /// `remove()`'s task: MSE "range removal".
    fn run_remove(&mut self, id: MseId, serial: u64, start: i64, end: i64) {
        let Some(buffer) = self.current(id, serial) else {
            return;
        };
        let source = buffer.source;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map(|s| s.duration)
            .filter(|d| d.is_finite())
            .and_then(mse::seconds_to_us);
        let Some(buffer) = self.sources.buffers.get_mut(&id) else {
            return;
        };
        buffer.core.remove(start, end, duration);
        buffer.updating = false;
        buffer.removing = false;
        self.mse_event(source, MseTarget::Buffer(id), "update");
        self.mse_event(source, MseTarget::Buffer(id), "updateend");
    }

    /// The element's metadata (HTML "once enough of the media data has been
    /// fetched to determine the duration"): the duration (the
    /// initialization segment's, or +Infinity, when the page set none),
    /// `readyState` 1, the natural size; `durationchange`, `resize` (a video
    /// with a size) and `loadedmetadata`.
    fn mse_metadata(&mut self, cx: &Cx<'_>, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let Some(node) = record.element else {
            return;
        };
        let mut init_duration = None;
        let mut size = None;
        let mut has_audio = false;
        for b in record
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
        {
            if let Some(init) = b.core.init() {
                init_duration = init_duration.or(init.duration_us);
                has_audio |= init.track(TrackKind::Audio).is_some();
                if size.is_none() {
                    size = init
                        .track(TrackKind::Video)
                        .and_then(mse::TrackConfig::natural_size);
                }
            }
        }
        if record.duration.is_nan() {
            let duration = init_duration.map_or(f64::INFINITY, mse::us_to_seconds);
            if let Some(record) = self.sources.sources.get_mut(&source) {
                record.duration = duration;
            }
        }
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        element.mse_metadata_queued = false;
        if element.ready_state != HAVE_NOTHING || element.source != Some(source) {
            return;
        }
        element.ready_state = HAVE_METADATA;
        let size = size.filter(|_| element.video);
        element.mse_size = size;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map_or(f64::NAN, |s| s.duration);
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        // The element's timeline (the playback API reads it): from 0, the
        // source's duration, seekable.
        element.meta = Some(super::backend::Meta {
            duration,
            start: 0.0,
            size,
            seekable: true,
            has_audio,
        });
        let start = element.default_start.take().filter(|&t| t > 0.0);
        self.touched.insert(node);
        self.queue(node, "durationchange");
        if size.is_some() {
            self.queue(node, "resize");
        }
        self.queue(node, "loadedmetadata");
        self.mse_start_feed(cx, node, source);
        if let Some(start) = start {
            self.do_seek(node, start);
        }
    }

    /// A frame of the natural size `size` became current (M15 step 3b2, ADR
    /// 0048 section 6): when it differs from the element's natural size,
    /// `videoWidth` and `videoHeight` take it and `resize` fires (Chromium
    /// changes them at the first frame of a new size, not at the append:
    /// rows `resize-on-new-init` and `resize-with-change-type`). Only a
    /// video with a `MediaSource` and its metadata; the first size came from
    /// the initialization segment.
    pub(super) fn mse_resize(&mut self, node: NodeId, size: (u32, u32)) {
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        if !element.video
            || element.source.is_none()
            || element.ready_state < HAVE_METADATA
            || element.mse_size == Some(size)
            || size.0 == 0
            || size.1 == 0
        {
            return;
        }
        element.mse_size = Some(size);
        if let Some(meta) = &mut element.meta {
            meta.size = Some(size);
        }
        self.touched.insert(node);
        self.queue(node, "resize");
    }

    // ----- What the element shows -----

    /// The element's `buffered` (MSE `HTMLMediaElement.buffered`): the
    /// intersection of the active buffers' ranges, with the ended
    /// extension.
    pub(crate) fn mse_element_buffered(&self, id: MseId) -> Vec<(f64, f64)> {
        let Some(record) = self.sources.sources.get(&id) else {
            return Vec::new();
        };
        let ended = record.state == SourceState::Ended;
        let lists: Vec<Vec<(i64, i64)>> = record
            .active
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .map(|b| b.core.buffered(false))
            .collect();
        let refs: Vec<&[(i64, i64)]> = lists.iter().map(Vec::as_slice).collect();
        seconds(&mse::intersect_tracks(&refs, ended))
    }

    /// Fills the members of `info` that the attached source `id` decides.
    pub(super) fn mse_fill_info(&self, id: MseId, element: &super::Element, info: &mut MediaInfo) {
        let Some(record) = self.sources.sources.get(&id) else {
            return;
        };
        let metadata = element.ready_state >= HAVE_METADATA;
        // The source's duration also before the metadata: Chromium's
        // `video.duration` is 36 right after `ms.duration = 36` at
        // `HAVE_NOTHING` (measured, `mux-append-order`).
        info.duration = record.duration;
        info.buffered = self.mse_element_buffered(id);
        info.seekable = if metadata {
            mse_seekable(record, &info.buffered)
        } else {
            Vec::new()
        };
        let size = element.mse_size.filter(|_| metadata);
        info.video_width = size.map_or(0, |s| s.0);
        info.video_height = size.map_or(0, |s| s.1);
    }

    /// True if virtual time must wait for a marker of Media Source
    /// Extensions.
    pub(super) fn mse_pending(&self) -> bool {
        self.events.iter().any(|e| matches!(e, Entry::Mse(_)))
    }
}

/// MSE `HTMLMediaElement.seekable`: [0, duration] for a finite duration;
/// for +Infinity the live seekable range joined with `buffered`, else [0,
/// the highest buffered end], else nothing.
fn mse_seekable(record: &SourceRecord, buffered: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let duration = record.duration;
    if duration.is_nan() {
        return Vec::new();
    }
    if duration.is_finite() {
        return vec![(0.0, duration)];
    }
    match (record.live_range, buffered.first(), buffered.last()) {
        (Some((a, b)), Some(first), Some(last)) => vec![(a.min(first.0), b.max(last.1))],
        (Some(range), _, _) => vec![range],
        (None, _, Some(last)) => vec![(0.0, last.1)],
        (None, _, None) => Vec::new(),
    }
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

fn not_found() -> MseError {
    MseError::NotFound("The SourceBuffer provided is not contained in this MediaSource.".to_owned())
}

fn in_segment() -> MseError {
    MseError::InvalidState(
        "The SourceBuffer is in the middle of parsing a media segment.".to_owned(),
    )
}

/// Microsecond ranges as seconds.
fn seconds(ranges: &[(i64, i64)]) -> Vec<(f64, f64)> {
    ranges
        .iter()
        .map(|&(a, b)| (mse::us_to_seconds(a), mse::us_to_seconds(b)))
        .collect()
}

/// `MediaSource.isTypeSupported(type)`.
pub(crate) fn type_supported(type_: &str) -> bool {
    mse::is_type_supported(type_)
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
