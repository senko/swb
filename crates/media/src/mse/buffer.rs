//! The algorithms of one `SourceBuffer` that need no engine (MSE,
//! <https://w3c.github.io/media-source/>; ADR 0048 sections 3 and 5): the
//! segment parser loop over the bytes of an append, the "initialization
//! segment received" checks, "coded frame processing" (offsets, `mode`,
//! discontinuities, the append window, overlaps), "range removal" and
//! "coded frame removal", "coded frame eviction" with the quota, and
//! `buffered`.
//!
//! The engine owns the state that the page sees (`updating`, the events,
//! the duration, the element); it calls [`SourceBufferCore`] in the order
//! of the specification.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::init::{EntryDetail, InitSegment};
use super::lease::{ByteLease, FrameBytes};
use super::parser::{Parsed, ParsedFrame, SegmentParser};
use super::ranges::intersect;
use super::signal::{FeedHandle, FeedSignal};
use super::track::{Frame, GopKey, TrackBuffer};
use super::{ParseError, TrackKind, limits};

/// `SourceBuffer.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendMode {
    /// `"segments"`: the times of the byte stream.
    Segments,
    /// `"sequence"`: each coded frame group follows the previous one.
    Sequence,
}

/// The kinds of the codecs that a `SourceBuffer`'s type names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeKinds {
    /// A video codec.
    pub video: bool,
    /// An audio codec.
    pub audio: bool,
}

/// What a call of [`SourceBufferCore::run`] reached.
#[derive(Debug, PartialEq, Eq)]
pub enum AppendStep {
    /// The frame limit or the work budget of the task is used up: the
    /// append goes on in a continuation task.
    More,
    /// The append is complete.
    Done,
    /// The append failed: the engine runs the append error algorithm
    /// ([`SourceBufferCore::reset_parser`] is done).
    Error(ParseError),
}

/// The append does not fit the quota after eviction: `QuotaExceededError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaExceeded;

/// The first initialization segment of a buffer was received in an append
/// (MSE "initialization segment received", the part for the media
/// element): the engine takes it with [`SourceBufferCore::take_first_init`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitReceived {
    /// The segment.
    pub init: Arc<InitSegment>,
}

/// The coded frame processing variables of a track buffer (MSE "track
/// buffer"), times in microseconds.
#[derive(Debug, Default)]
struct TrackState {
    last_decode: Option<i64>,
    last_duration: Option<i64>,
    highest_end: Option<i64>,
    need_rap: bool,
    /// The GOP that the next frame that is not a random access point
    /// joins.
    open: Option<GopKey>,
    /// The first frame of the track in the current media segment came.
    in_segment: bool,
}

/// The track buffers of a `SourceBuffer`, shared with the packet feed of
/// step 3b (ADR 0048 section 6) behind a mutex.
#[derive(Debug, Default)]
pub struct TrackStore {
    /// The video track buffer, once an initialization segment made it.
    pub video: Option<TrackBuffer>,
    /// The audio track buffer.
    pub audio: Option<TrackBuffer>,
}

impl TrackStore {
    fn get_mut(&mut self, kind: TrackKind) -> Option<&mut TrackBuffer> {
        match kind {
            TrackKind::Video => self.video.as_mut(),
            TrackKind::Audio => self.audio.as_mut(),
        }
    }

    /// The track buffers that exist.
    pub fn tracks(&self) -> impl Iterator<Item = &TrackBuffer> {
        self.video.iter().chain(self.audio.iter())
    }

    fn tracks_mut(&mut self) -> impl Iterator<Item = &mut TrackBuffer> {
        self.video.iter_mut().chain(self.audio.iter_mut())
    }

    /// The bytes of all frames with their overhead.
    pub fn bytes(&self) -> usize {
        self.tracks().map(TrackBuffer::bytes).sum()
    }

    fn frames(&self) -> usize {
        self.tracks()
            .map(TrackBuffer::frame_count)
            .max()
            .unwrap_or(0)
    }

    /// The steps that the track buffers counted since the last call.
    fn take_work(&mut self) -> usize {
        self.tracks_mut().map(TrackBuffer::take_work).sum()
    }
}

/// The most batches of one eviction ([`SourceBufferCore::prepare_append`]).
const EVICTION_BATCHES: usize = 4;

/// What an eviction must free: bytes, and frames of the lead track and of
/// the other track (the frame limit).
#[derive(Debug)]
struct Need {
    bytes: usize,
    lead_frames: usize,
    other_frames: usize,
}

impl Need {
    fn met(&self, bytes: usize, lead_frames: usize, other_frames: usize) -> bool {
        bytes >= self.bytes && lead_frames >= self.lead_frames && other_frames >= self.other_frames
    }
}

/// The track whose GOPs eviction takes: the video track, unless it has no
/// GOP (a muxed buffer that got only audio segments, or after a
/// `remove()`).
fn lead_track(store: &TrackStore) -> TrackKind {
    if store
        .video
        .as_ref()
        .is_some_and(|v| v.gops().next().is_some())
    {
        TrackKind::Video
    } else {
        TrackKind::Audio
    }
}

/// The GOPs that one eviction batch takes from the start of `lead`: their
/// count and the end of the time that they free (the audio frames of
/// `other` before it go with them), or `None` if none can go. A GOP that
/// ends after the playhead stops the batch; so does `need` once the GOPs
/// so far free it. The frames of `other` count only in whole GOPs whose
/// first frame is before the end (they surely go: a lower bound).
fn plan_eviction(
    lead: &TrackBuffer,
    other: Option<&TrackBuffer>,
    need: &Need,
    current_time: i64,
) -> Option<(usize, i64)> {
    let mut gops = lead.gops().peekable();
    let mut others = other.into_iter().flat_map(TrackBuffer::gops).peekable();
    let (mut count, mut end) = (0, i64::MIN);
    let (mut bytes, mut lead_frames, mut other_frames) = (0usize, 0, 0);
    while !need.met(bytes, lead_frames, other_frames) {
        let Some((_, gop)) = gops.next() else {
            break;
        };
        if gop.max_end > current_time {
            break;
        }
        count += 1;
        bytes = bytes.saturating_add(gop.charge());
        lead_frames += gop.frames.len();
        // The GOP's time ends at the next GOP's start or its frames' end.
        let next = gops.peek().map(|(k, _)| k.0);
        end = end.max(next.map_or(gop.max_end, |s| s.min(gop.max_end)));
        while let Some((key, g)) = others.peek()
            && key.0 < end
        {
            if g.frames.first().is_some_and(|f| f.pts < end) {
                bytes = bytes.saturating_add(g.charge());
                other_frames += g.frames.len();
            }
            others.next();
        }
    }
    (count > 0).then_some((count, end))
}

/// One `SourceBuffer`'s parser, track buffers and coded frame processing.
#[derive(Debug)]
pub struct SourceBufferCore {
    kinds: TypeKinds,
    parser: SegmentParser,
    mode: AppendMode,
    offset: i64,
    window_start: i64,
    window_end: Option<i64>,
    group_start: Option<i64>,
    group_end: i64,
    /// The kinds of the first initialization segment, once received.
    first_kinds: Option<(bool, bool)>,
    /// The first initialization segment came in the current append.
    first_init: Option<Arc<InitSegment>>,
    /// A media segment needs a new initialization segment (`changeType`).
    pending_change_type: bool,
    video: TrackState,
    audio: TrackState,
    store: Arc<Mutex<TrackStore>>,
    /// Wakes the packet feeds when the frames change (ADR 0048 section 6).
    signal: Arc<FeedSignal>,
    /// The bytes of the current append and how far they were parsed.
    input: Vec<u8>,
    input_pos: usize,
    /// The bytes of the lease that the current append holds.
    input_charge: usize,
    /// The bytes of the parser's held bytes that the lease holds.
    held_charge: usize,
    /// The frames of the current append that the coded frame processing
    /// took (for the byte bound of [`Self::process_frame`]).
    append_frames: usize,
    /// The steps of the track buffers in the current append, and their cap
    /// ([`limits::APPEND_WORK`]).
    append_work: usize,
    work_cap: usize,
    /// What the parser gave out and the coded frame processing has not
    /// taken yet, and the error after it.
    pending: VecDeque<Parsed>,
    pending_error: Option<ParseError>,
    /// The lowest presentation time of the current media segment (before
    /// the offset).
    segment_start: Option<i64>,
    lease: Arc<dyn ByteLease>,
    quota: usize,
}

impl SourceBufferCore {
    /// A buffer for a type that names `kinds`, whose bytes are charged to
    /// `lease`.
    pub fn new(kinds: TypeKinds, lease: Arc<dyn ByteLease>) -> SourceBufferCore {
        let quota = if kinds.video {
            limits::VIDEO_QUOTA
        } else {
            limits::AUDIO_QUOTA
        };
        SourceBufferCore {
            kinds,
            parser: SegmentParser::new(),
            mode: AppendMode::Segments,
            offset: 0,
            window_start: 0,
            window_end: None,
            group_start: None,
            group_end: 0,
            first_kinds: None,
            first_init: None,
            pending_change_type: false,
            video: TrackState::default(),
            audio: TrackState::default(),
            store: Arc::new(Mutex::new(TrackStore::default())),
            signal: Arc::new(FeedSignal::default()),
            input: Vec::new(),
            input_pos: 0,
            input_charge: 0,
            held_charge: 0,
            append_frames: 0,
            append_work: 0,
            work_cap: limits::APPEND_WORK,
            pending: VecDeque::new(),
            pending_error: None,
            segment_start: None,
            lease,
            quota,
        }
    }

    /// The track buffers (step 3b's feed shares them).
    pub fn store(&self) -> &Arc<Mutex<TrackStore>> {
        &self.store
    }

    /// The track buffers and the signal that wakes a packet feed when their
    /// frames change (an append task, a removal, an eviction).
    pub fn feed_handle(&self) -> FeedHandle {
        FeedHandle {
            store: Arc::clone(&self.store),
            signal: Arc::clone(&self.signal),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TrackStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The quota of the buffer in bytes.
    pub fn quota(&self) -> usize {
        self.quota
    }

    /// Sets the quota (the unit tests of this crate).
    #[cfg(test)]
    pub fn set_quota(&mut self, quota: usize) {
        self.quota = quota;
    }

    /// Sets the cap of the steps of an append (the unit tests of this
    /// crate: the hostile cases reach a smaller cap in less time).
    #[cfg(test)]
    pub fn set_work_cap(&mut self, cap: usize) {
        self.work_cap = cap;
    }

    /// The bytes that count against the quota: the frames with their
    /// overhead and the bytes that the parser holds.
    pub fn used_bytes(&self) -> usize {
        self.lock().bytes() + self.parser.held_bytes()
    }

    /// The last initialization segment.
    pub fn init(&self) -> Option<&Arc<InitSegment>> {
        self.parser.init()
    }

    /// True once an initialization segment was received.
    pub fn has_init(&self) -> bool {
        self.first_kinds.is_some()
    }

    /// The first initialization segment, if the last append brought it.
    pub fn take_first_init(&mut self) -> Option<InitReceived> {
        self.first_init.take().map(|init| InitReceived { init })
    }

    /// `mode`.
    pub fn mode(&self) -> AppendMode {
        self.mode
    }

    /// `mode = m` (the engine checked the other conditions): false while a
    /// media segment is parsed in part (`InvalidStateError`).
    pub fn set_mode(&mut self, mode: AppendMode) -> bool {
        if self.parser.in_media_segment() {
            return false;
        }
        if mode == AppendMode::Sequence {
            self.group_start = Some(self.group_end);
        }
        self.mode = mode;
        true
    }

    /// `timestampOffset` in microseconds.
    pub fn timestamp_offset(&self) -> i64 {
        self.offset
    }

    /// `timestampOffset = us`: false while a media segment is parsed in
    /// part (`InvalidStateError`).
    pub fn set_timestamp_offset(&mut self, us: i64) -> bool {
        if self.parser.in_media_segment() {
            return false;
        }
        self.offset = us;
        if self.mode == AppendMode::Sequence {
            self.group_start = Some(us);
        }
        true
    }

    /// The append window: start and end (`None` for +Infinity).
    pub fn append_window(&self) -> (i64, Option<i64>) {
        (self.window_start, self.window_end)
    }

    /// Sets the append window (the engine checked the values).
    pub fn set_append_window(&mut self, start: i64, end: Option<i64>) {
        self.window_start = start;
        self.window_end = end;
    }

    /// `changeType(type)` with the kinds of the new type: MSE "reset parser
    /// state", and the next media segment needs an initialization
    /// segment.
    pub fn change_type(&mut self, kinds: TypeKinds) {
        self.reset_parser();
        self.parser.forget_init();
        self.kinds = kinds;
        self.pending_change_type = true;
        if self.mode == AppendMode::Sequence {
            self.group_start = Some(self.group_end);
        }
    }

    /// The group end timestamp (MSE): the duration grows to it when the
    /// frames pass the duration.
    pub fn group_end(&self) -> i64 {
        self.group_end
    }

    /// MSE "coded frame eviction" and the quota check of "prepare append"
    /// for an append of `len` bytes, with the playhead at `current_time`
    /// (microseconds): whole GOPs go from the start of the buffer, never
    /// the one that contains the playhead or a later one, until the bytes
    /// fit the buffer's quota and the lease. On success the lease holds
    /// the bytes of the append until it is parsed.
    ///
    /// The GOPs go in batches (see [`Self::evict`]): one batch frees what
    /// the quota needs; when the lease (the page's budget) still refuses
    /// the bytes, the next batch frees the size of the append again. At
    /// most [`EVICTION_BATCHES`] batches, each linear in the frames that it
    /// removes plus one recompute of the ranges per track.
    pub fn prepare_append(&mut self, len: usize, current_time: i64) -> Result<(), QuotaExceeded> {
        for _ in 0..EVICTION_BATCHES {
            if self.take_append_bytes(len) {
                return Ok(());
            }
            let mut need = self.need(len);
            if need.met(0, 0, 0) {
                need.bytes = len;
            }
            if !self.evict(&need, current_time) {
                return Err(QuotaExceeded);
            }
            self.signal.notify();
        }
        if self.take_append_bytes(len) {
            return Ok(());
        }
        Err(QuotaExceeded)
    }

    /// The bytes of an append of `len` bytes fit the quota, the frame limit
    /// and the lease: the lease takes them.
    fn take_append_bytes(&mut self, len: usize) -> bool {
        let fits = self.used_bytes().saturating_add(len) <= self.quota
            && self.lock().frames() < limits::MAX_FRAMES_PER_TRACK;
        if fits && self.lease.try_grow(len) {
            self.input_charge = len;
            return true;
        }
        false
    }

    /// What an eviction must free so that an append of `len` bytes fits
    /// the quota and the frame limit.
    fn need(&self, len: usize) -> Need {
        let bytes = self
            .used_bytes()
            .saturating_add(len)
            .saturating_sub(self.quota);
        let store = self.lock();
        let over = |t: Option<&TrackBuffer>| {
            t.map_or(0, |t| {
                (t.frame_count() + 1).saturating_sub(limits::MAX_FRAMES_PER_TRACK)
            })
        };
        let (video, audio) = (over(store.video.as_ref()), over(store.audio.as_ref()));
        let (lead, other) = match lead_track(&store) {
            TrackKind::Video => (video, audio),
            TrackKind::Audio => (audio, video),
        };
        Need {
            bytes,
            lead_frames: lead,
            other_frames: other,
        }
    }

    /// Evicts one batch: the fewest GOPs from the start of the lead track
    /// that free `need`, none that ends after the playhead (the video track
    /// leads in a muxed buffer: the audio frames before the end of those
    /// GOPs go with them). The cuts, then one recompute of the ranges per
    /// track. False if nothing can go.
    fn evict(&mut self, need: &Need, current_time: i64) -> bool {
        let mut store = self.lock();
        let lead = lead_track(&store);
        let plan = match lead {
            TrackKind::Video => store
                .video
                .as_ref()
                .and_then(|v| plan_eviction(v, store.audio.as_ref(), need, current_time)),
            TrackKind::Audio => store
                .audio
                .as_ref()
                .and_then(|a| plan_eviction(a, None, need, current_time)),
        };
        let Some((count, end)) = plan else {
            return false;
        };
        if let Some(buffer) = store.get_mut(lead) {
            buffer.evict_first(count);
        }
        if lead == TrackKind::Video
            && let Some(audio) = store.audio.as_mut()
        {
            audio.remove_before(end);
        }
        true
    }

    /// Takes the bytes of an append (after [`Self::prepare_append`]).
    pub fn begin_append(&mut self, bytes: Vec<u8>) {
        self.input = bytes;
        self.input_pos = 0;
        self.first_init = None;
        self.append_frames = 0;
        // The work of the eviction and of `remove()` is not the append's.
        self.take_work();
        self.append_work = 0;
    }

    /// The steps of the track buffers (ADR 0048 section 8) that the current
    /// (or the last) append took so far, in all its tasks.
    pub fn append_work(&self) -> usize {
        self.append_work
    }

    /// The steps that the track buffers counted since the last call.
    pub(crate) fn take_work(&self) -> usize {
        self.lock().take_work()
    }

    /// True while an append has bytes or frames left.
    pub fn appending(&self) -> bool {
        self.input_pos < self.input.len()
            || !self.pending.is_empty()
            || self.pending_error.is_some()
            || self.parser.has_ready_frames()
    }

    /// The segment parser loop and the coded frame processing over the
    /// current append, at most `max_frames` frames and about
    /// [`limits::TASK_WORK`] steps of the track buffers: the call stops at
    /// the first frame boundary past either (`More`). An append whose steps
    /// pass [`limits::APPEND_WORK`] fails. The packet feeds are woken at the
    /// end of the call (once per task, not per frame).
    pub fn run(&mut self, max_frames: usize) -> AppendStep {
        let step = self.run_task(max_frames);
        self.signal.notify();
        step
    }

    /// [`Self::run`] without the wake-up.
    fn run_task(&mut self, max_frames: usize) -> AppendStep {
        let mut frames = 0;
        let mut steps = 0usize;
        loop {
            if let Some(item) = self.pending.pop_front() {
                let frame = matches!(item, Parsed::Frame(_));
                if let Err(error) = self.take(item, &mut frames) {
                    return self.fail(error);
                }
                if !frame {
                    continue;
                }
                // The frame itself, and what it cost in the track buffers.
                let work = self.take_work().saturating_add(limits::FRAME_STEPS);
                steps = steps.saturating_add(work);
                self.append_work = self.append_work.saturating_add(work);
                if self.append_work > self.work_cap {
                    return self.fail(ParseError::Limit("the work of an append"));
                }
                if steps > limits::TASK_WORK {
                    return AppendStep::More;
                }
                continue;
            }
            if let Some(error) = self.pending_error.take() {
                return self.fail(error);
            }
            if frames >= max_frames {
                return AppendStep::More;
            }
            if self.input_pos >= self.input.len() && !self.parser.has_ready_frames() {
                self.end_append();
                return AppendStep::Done;
            }
            let mut out = Vec::new();
            let rest = self.input.get(self.input_pos..).unwrap_or(&[]);
            match self.parser.parse(rest, max_frames - frames, &mut out) {
                Ok(n) => self.input_pos += n,
                Err(error) => {
                    // The frames of the media segment that failed are not
                    // buffered (measured: noise in an mdat buffers none of
                    // its frames); those of the segments before it are.
                    let keep = out
                        .iter()
                        .rposition(|p| matches!(p, Parsed::SegmentEnd))
                        .map_or(0, |i| i + 1);
                    out.truncate(keep);
                    self.pending_error = Some(error);
                    self.input_pos = self.input.len();
                }
            }
            self.pending.extend(out);
            self.sync_held();
        }
    }

    /// Puts the change of the parser's held bytes on the lease (the page's
    /// budget sees them: ADR 0048 section 5).
    fn sync_held(&mut self) {
        let now = self.parser.held_bytes();
        if now > self.held_charge {
            self.lease.grow(now - self.held_charge);
        } else {
            self.lease.shrink(self.held_charge - now);
        }
        self.held_charge = now;
    }

    /// The end of an append: its bytes and their charge go.
    fn end_append(&mut self) {
        self.input = Vec::new();
        self.input_pos = 0;
        self.lease.shrink(std::mem::take(&mut self.input_charge));
    }

    /// The append error algorithm's part here: reset the parser state.
    fn fail(&mut self, error: ParseError) -> AppendStep {
        self.pending.clear();
        self.pending_error = None;
        self.reset_parser();
        AppendStep::Error(error)
    }

    /// MSE "reset parser state" (also `abort()`): the bytes of the append
    /// and the partial segment go; the last decode times are unset and
    /// every track needs a random access point; in sequence mode the next
    /// group starts at the group end.
    pub fn reset_parser(&mut self) {
        self.pending.clear();
        self.pending_error = None;
        self.end_append();
        self.parser.reset();
        self.sync_held();
        self.segment_start = None;
        for track in [&mut self.video, &mut self.audio] {
            track.last_decode = None;
            track.need_rap = true;
            track.in_segment = false;
        }
        if self.mode == AppendMode::Sequence {
            self.group_start = Some(self.group_end);
        }
    }

    /// True while a media segment is parsed in part.
    pub fn in_media_segment(&self) -> bool {
        self.parser.in_media_segment()
    }

    fn take(&mut self, item: Parsed, frames: &mut usize) -> Result<(), ParseError> {
        match item {
            Parsed::Init(init) => self.init_received(init),
            Parsed::SegmentStart(start) => {
                if self.pending_change_type {
                    return Err(ParseError::MediaBeforeInit);
                }
                self.segment_start = Some(start);
                self.video.in_segment = false;
                self.audio.in_segment = false;
                Ok(())
            }
            Parsed::SegmentEnd => {
                self.segment_start = None;
                Ok(())
            }
            Parsed::Frame(frame) => {
                *frames += 1;
                if self.pending_change_type {
                    return Err(ParseError::MediaBeforeInit);
                }
                self.process_frame(frame)
            }
        }
    }

    /// MSE "initialization segment received": the tracks must match the
    /// type (the first segment) or the first segment (later ones); the
    /// track buffers take the decoder configurations.
    fn init_received(&mut self, init: Arc<InitSegment>) -> Result<(), ParseError> {
        let count = |kind| init.tracks.iter().filter(|t| t.kind == kind).count();
        let (videos, audios) = (count(TrackKind::Video), count(TrackKind::Audio));
        if videos > 1 || audios > 1 {
            return Err(ParseError::Limit("tracks of one kind in a SourceBuffer"));
        }
        let kinds = (videos == 1, audios == 1);
        if kinds == (false, false) {
            return Err(ParseError::Invalid(
                "the initialization segment has no audio or video track".to_owned(),
            ));
        }
        match self.first_kinds {
            None => {
                if kinds.1 && !self.kinds.audio {
                    let object_type = init.track(TrackKind::Audio).map_or(0, |t| match t.detail {
                        EntryDetail::Audio { object_type, .. } => object_type,
                        EntryDetail::Video { .. } => 0,
                    });
                    return Err(ParseError::TrackMismatch(format!(
                        "audio object type {object_type:#x} does not match what is specified in the mimetype."
                    )));
                }
                if kinds != (self.kinds.video, self.kinds.audio) {
                    return Err(ParseError::TrackMismatch(
                        "the tracks of the initialization segment do not match the type".to_owned(),
                    ));
                }
            }
            Some(first) if first != kinds => {
                return Err(ParseError::TrackMismatch(
                    "the tracks differ from the first initialization segment".to_owned(),
                ));
            }
            Some(_) => {}
        }
        {
            let mut store = self.lock();
            for track in &init.tracks {
                let slot = match track.kind {
                    TrackKind::Video => &mut store.video,
                    TrackKind::Audio => &mut store.audio,
                };
                slot.get_or_insert_with(|| TrackBuffer::new(track.kind))
                    .set_config(track)?;
            }
        }
        self.pending_change_type = false;
        // Every initialization segment, not only the first, sets the need
        // random access point flag of each track buffer (MSE
        // "initialization segment received",
        // https://w3c.github.io/media-source/#sourcebuffer-init-segment-received):
        // the frames after it start a new GOP with its configuration, and
        // the feed switches decoders at that random access point (ADR 0048
        // section 6).
        self.video.need_rap = true;
        self.audio.need_rap = true;
        if self.first_kinds.is_none() {
            self.first_kinds = Some(kinds);
            self.first_init = Some(init);
        }
        Ok(())
    }

    fn state(&mut self, kind: TrackKind) -> &mut TrackState {
        match kind {
            TrackKind::Video => &mut self.video,
            TrackKind::Audio => &mut self.audio,
        }
    }

    /// A decode time discontinuity: a new coded frame group starts at `pts`
    /// (MSE "coded frame processing", step 1.6).
    fn discontinuity(&mut self, pts: i64) {
        match self.mode {
            AppendMode::Segments => self.group_end = pts,
            AppendMode::Sequence => self.group_start = Some(self.group_end),
        }
        for track in [&mut self.video, &mut self.audio] {
            track.last_decode = None;
            track.last_duration = None;
            track.highest_end = None;
            track.need_rap = true;
        }
    }

    /// MSE "coded frame processing" for one frame.
    fn process_frame(&mut self, frame: ParsedFrame) -> Result<(), ParseError> {
        let kind = frame.kind;
        loop {
            if self.mode == AppendMode::Sequence
                && let Some(start) = self.group_start.take()
            {
                self.offset = start.saturating_sub(frame.pts);
                self.group_end = start;
                self.video.need_rap = true;
                self.audio.need_rap = true;
            }
            let pts = shifted(frame.pts, self.offset)?;
            let dts = shifted(frame.dts, self.offset)?;
            let duration = frame.duration;
            let state = self.state(kind);
            if let (Some(last), Some(last_duration)) = (state.last_decode, state.last_duration)
                && (dts < last || dts.saturating_sub(last) > last_duration.saturating_mul(2))
            {
                self.discontinuity(pts);
                continue;
            }
            let end = pts.saturating_add(duration);
            let first_in_segment = !state.in_segment;
            state.in_segment = true;
            // An audio frame across `appendWindowStart` is trimmed to it, not
            // dropped (measured, `audio-window-and-overlap`: the window 0.01
            // gives [0.01, 1.003]); the decoder drops the trimmed part (step
            // 3b).
            let (pts, duration, trim) =
                if kind == TrackKind::Audio && pts < self.window_start && end > self.window_start {
                    (
                        self.window_start,
                        end - self.window_start,
                        self.window_start - pts,
                    )
                } else {
                    (pts, duration, 0)
                };
            if pts < self.window_start || self.window_end.is_some_and(|we| end > we) {
                self.state(kind).need_rap = true;
                return Ok(());
            }
            let state = self.state(kind);
            if state.need_rap {
                if !frame.key {
                    return Ok(());
                }
                state.need_rap = false;
            }
            let highest_end = state.highest_end;
            let open = state.open;
            // The range of the first frame of a track in a media segment
            // starts at the segment's start (measured with muxed segments).
            let range_start = match self.segment_start {
                Some(start) if first_in_segment => {
                    shifted(start, self.offset)?.max(self.window_start).min(pts)
                }
                _ => pts,
            };
            let lease = Arc::clone(&self.lease);
            self.append_frames += 1;
            let (quota, append_frames) = (self.quota, self.append_frames);
            let added = {
                let mut store = self.lock();
                let stored = store.bytes();
                let Some(buffer) = store.get_mut(kind) else {
                    return Err(ParseError::MediaBeforeInit);
                };
                // Overlaps: the frames that start in this frame's interval
                // (after the frames of this coded frame group) go, with the
                // frames that depend on them.
                match highest_end {
                    None => {
                        buffer.remove_pts(pts, end);
                    }
                    Some(h) if h <= pts => {
                        buffer.remove_pts(h, end);
                    }
                    Some(_) => {}
                }
                check_quota(stored, frame.data.len(), quota, append_frames)?;
                let new = Frame {
                    dts,
                    pts,
                    duration,
                    key: frame.key,
                    config: 0,
                    bytes: FrameBytes::new(frame.data, &lease),
                    range_start,
                    trim_us: trim,
                    seq: 0,
                };
                buffer.add(new, if frame.key { None } else { open })?
            };
            let state = self.state(kind);
            let Some(key) = added else {
                // The GOP that the frame belonged to went: wait for the
                // next random access point.
                state.need_rap = true;
                return Ok(());
            };
            state.open = Some(key);
            state.last_decode = Some(dts);
            // The whole frame's duration (also of a trimmed one) for the
            // discontinuity check of the next frame.
            state.last_duration = Some(frame.duration);
            state.highest_end = Some(state.highest_end.map_or(end, |h| h.max(end)));
            self.group_end = self.group_end.max(end);
            return Ok(());
        }
    }

    /// MSE "coded frame removal" for `remove(start, end)`: in each track
    /// the frames from `start` to the first random access point at or after
    /// `end` (or to `duration`, `None` for +Infinity, when there is none)
    /// go, with the frames that depend on them.
    pub fn remove(&mut self, start: i64, end: i64, duration: Option<i64>) {
        {
            let mut store = self.lock();
            for buffer in store.tracks_mut() {
                let remove_end = buffer.rap_at_or_after(end).or(duration).unwrap_or(i64::MAX);
                if start <= 0 && remove_end == i64::MAX {
                    buffer.clear();
                } else {
                    buffer.remove_pts(start, remove_end);
                }
            }
        }
        self.signal.notify();
    }

    /// `buffered` of the buffer (MSE `SourceBuffer.buffered`): the
    /// intersection of the ranges of its track buffers, from 0; with
    /// `ended` the last range of each track runs to the highest end of
    /// the buffer.
    pub fn buffered(&self, ended: bool) -> Vec<(i64, i64)> {
        let store = self.lock();
        let tracks: Vec<&[(i64, i64)]> = store.tracks().map(TrackBuffer::ranges).collect();
        intersect_tracks(&tracks, ended)
    }

    /// The highest end of the buffered ranges of the buffer's tracks.
    pub fn highest_end(&self) -> Option<i64> {
        self.lock()
            .tracks()
            .filter_map(TrackBuffer::highest_end)
            .max()
    }
}

/// The intersection of range lists from 0 to their highest end (MSE
/// `SourceBuffer.buffered` and `HTMLMediaElement.buffered`); with `ended`
/// the last range of each list runs to the highest end. An empty list of
/// lists gives no ranges; an empty list in it makes the result empty.
pub fn intersect_tracks(lists: &[&[(i64, i64)]], ended: bool) -> Vec<(i64, i64)> {
    let Some(highest) = lists.iter().filter_map(|l| l.last().map(|r| r.1)).max() else {
        return Vec::new();
    };
    let mut result = vec![(0, highest)];
    for list in lists {
        let mut list = list.to_vec();
        if ended && let Some(last) = list.last_mut() {
            last.1 = highest;
        }
        result = intersect(&result, &list);
    }
    result
}

/// The frames of one append stay within the quota that `prepare_append`
/// checked, but for the overhead of each frame of the append (`stored`
/// bytes in the track buffers, a frame of `len` bytes, `frames` frames of
/// the append so far, this one included).
fn check_quota(stored: usize, len: usize, quota: usize, frames: usize) -> Result<(), ParseError> {
    let charge = len.saturating_add(limits::FRAME_OVERHEAD);
    let allowed = quota.saturating_add(limits::FRAME_OVERHEAD.saturating_mul(frames));
    if stored.saturating_add(charge) > allowed {
        return Err(ParseError::Limit("the bytes of a buffer"));
    }
    Ok(())
}

/// `t + offset`, within [`limits::MAX_TIME_US`].
fn shifted(t: i64, offset: i64) -> Result<i64, ParseError> {
    t.checked_add(offset)
        .filter(|v| v.abs() <= limits::MAX_TIME_US)
        .ok_or(ParseError::TimeOverflow)
}

impl Drop for SourceBufferCore {
    fn drop(&mut self) {
        // Give the bytes that the lease holds for the buffer back.
        self.lease.shrink(std::mem::take(&mut self.input_charge));
        self.lease.shrink(std::mem::take(&mut self.held_charge));
    }
}
