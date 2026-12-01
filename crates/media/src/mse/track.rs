//! A track buffer (MSE "track buffer", ADR 0048 section 3): the coded
//! frames of one track of a `SourceBuffer`, grouped by random access point.
//!
//! **GOPs.** The frames are kept in groups that each start with a random
//! access point and hold the frames that follow it in decode order. Every
//! removal of the coded frame processing takes a frame "and the frames
//! that depend on it up to the next random access point", so a removal in
//! a group cuts the group at its first removed frame (in decode order). The
//! groups are in a map ordered by their lowest presentation time, which
//! answers the lookups by presentation time (overlaps, `remove()`,
//! eviction, and the packet feed of step 3b) without a scan of all frames.
//!
//! **Ranges.** The buffered ranges are the union of the frames'
//! `[pts, pts + duration)`, where a gap of at most one frame duration (the
//! largest duration that the track has seen; diagnosis 9.3 and the probe
//! rows of step 3a) joins two ranges. They are kept up to date: an insert
//! merges one interval into the sorted list, a removal recomputes only the
//! ranges that it touched. A frame that makes the gap longer sweeps the
//! ranges only when the smallest gap between two of them is within reach.
//!
//! **Lookups by time.** A GOP knows its lowest time (`min`), its highest
//! presentation time (`max_pts`) and the end of its frames (`max_end`, for
//! eviction). The lookups of frames by presentation time need the GOPs with
//! `min < end` and `max_pts >= start`; a long frame duration does not widen
//! them (they use the starts, not the ends). The GOPs are indexed by `min`
//! (the map) and by `max_pts` (a set); a lookup walks both in step until
//! one ends and then visits the GOPs of that one, so that one GOP with a
//! very long span (a frame with a huge composition offset) does not make
//! every later lookup scan all the GOPs. `spans` counts the GOP spans
//! (`max_pts - min`), so that the bound of the walk by `min` falls when a
//! long GOP goes.
//!
//! **The work counter.** These structures keep the work of real streams
//! small, but hostile input can still make one frame visit many GOPs or
//! frames (a long GOP next to many short ones, overlaps that each recompute
//! a large range, cuts of one frame at a time from a large GOP). So the
//! track buffer counts its steps (each GOP that a lookup visits, each frame
//! or range that a cut, a refresh, a recompute or a sweep visits) and
//! `SourceBufferCore::run` spends them against a budget per task and a cap
//! per append (ADR 0048 sections 4 and 8). One frame costs at most a few
//! steps per frame of the track buffer (at most 1,000,000 frames).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::init::TrackConfig;
use super::lease::FrameBytes;
use super::ranges::sweep;
use super::{ParseError, TrackKind, limits};

/// A coded frame in a track buffer. Times are microseconds after the
/// offset.
#[derive(Clone, Debug)]
pub struct Frame {
    /// The decode time.
    pub dts: i64,
    /// The presentation time.
    pub pts: i64,
    /// The duration.
    pub duration: i64,
    /// A random access point.
    pub key: bool,
    /// The id of the decoder configuration of the frame
    /// ([`TrackBuffer::config`]).
    pub config: u32,
    /// The bytes.
    pub bytes: Arc<FrameBytes>,
    /// Where the frame's buffered range starts: its `pts`, or the start of
    /// its media segment when it is the first frame of its track there (a
    /// muxed segment's tracks start their ranges together; measured,
    /// `buffered-muxed`).
    pub range_start: i64,
    /// The microseconds at the start of an audio frame that the append
    /// window cut off (`pts` and `duration` are those of the rest): the
    /// decoder drops the samples of that time (step 3b).
    pub trim_us: i64,
    /// The number of the frame in its track buffer, set when it enters it
    /// (`add`): strictly increasing, starting at 1. The frames of a GOP are
    /// in increasing order of it: a frame joins only at the end of its GOP,
    /// and a cut removes frames from the end (`split_off`), so the packet
    /// feed finds its place in a GOP by this number, not by an index.
    pub seq: u64,
}

impl Frame {
    /// The end of the frame.
    pub fn end(&self) -> i64 {
        self.pts.saturating_add(self.duration)
    }

    fn charge(&self) -> usize {
        self.bytes.charge()
    }
}

/// The key of a GOP: its lowest presentation time and a number that orders
/// GOPs with the same time by their creation.
pub(crate) type GopKey = (i64, u64);

/// The index that a lookup by presentation time walks
/// ([`TrackBuffer::near`]).
#[derive(Clone, Copy, Debug)]
enum Near {
    /// No GOP can match.
    Nothing,
    /// The GOPs by their lowest time, from this time on.
    ByMin(i64),
    /// The GOPs by their highest presentation time.
    ByPts,
}

/// A random access point and the frames after it in decode order.
#[derive(Debug)]
pub(crate) struct Gop {
    pub(crate) frames: Vec<Frame>,
    /// The highest end of its frames.
    pub(crate) max_end: i64,
    /// The lowest start of its frames (the time of its key).
    min: i64,
    /// The highest presentation time of its frames.
    max_pts: i64,
}

impl Gop {
    /// A GOP that its first frame is about to join (`interval_start` is the
    /// start of the frame's range).
    fn new(first: &Frame, interval_start: i64) -> Gop {
        Gop {
            frames: Vec::new(),
            max_end: first.end(),
            min: interval_start,
            max_pts: first.pts,
        }
    }

    /// The presentation span: the bound of the backward walk.
    fn span(&self) -> i64 {
        self.max_pts.saturating_sub(self.min)
    }

    /// The bytes charged for its frames.
    pub(crate) fn charge(&self) -> usize {
        self.frames.iter().map(Frame::charge).sum()
    }

    /// Recomputes the summary from the frames (after a cut).
    fn refresh(&mut self) {
        self.max_end = self.frames.iter().map(Frame::end).max().unwrap_or(i64::MIN);
        self.max_pts = self.frames.iter().map(|f| f.pts).max().unwrap_or(i64::MIN);
        self.min = self
            .frames
            .iter()
            .map(|f| f.range_start.min(f.pts))
            .min()
            .unwrap_or(i64::MAX);
    }
}

/// The most GOPs that [`TrackBuffer::gop_after`] visits.
const AFTER_WALK: usize = 64;

/// What follows a GOP for the packet feed ([`TrackBuffer::gop_after`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(feature = "ffmpeg"),
    allow(dead_code, reason = "the packet feed of the pipeline reads it")
)]
pub(crate) enum NextGop {
    /// The GOP that follows.
    Gop(GopKey),
    /// A GOP that starts after a gap.
    Gap,
    /// No GOP after it.
    None,
}

/// Frames of one GOP that the packet feed took ([`TrackBuffer::snapshot`]).
#[derive(Clone, Debug)]
#[cfg_attr(
    not(feature = "ffmpeg"),
    allow(dead_code, reason = "the packet feed of the pipeline reads it")
)]
pub(crate) struct GopSnapshot {
    pub(crate) key: GopKey,
    /// The frames, in decode order.
    pub(crate) frames: Vec<Frame>,
    /// The end of the GOP's frames when it was taken.
    pub(crate) max_end: i64,
    /// The decoder configurations of the frames, by id: the copy keeps
    /// them, as the frames may leave the track buffer (and their
    /// configuration with them) before the feed gives them out.
    pub(crate) configs: Vec<(u32, Arc<TrackConfig>)>,
}

/// A decoder configuration and the number of frames that use it.
#[derive(Debug)]
struct ConfigEntry {
    id: u32,
    config: Arc<TrackConfig>,
    frames: usize,
}

/// The track buffer of one track.
#[derive(Debug)]
pub struct TrackBuffer {
    kind: TrackKind,
    gops: BTreeMap<GopKey, Gop>,
    /// The GOPs by their highest presentation time.
    by_max: BTreeSet<(i64, GopKey)>,
    next_seq: u64,
    /// The number of the next frame that enters the buffer ([`Frame::seq`]).
    next_frame_seq: u64,
    /// The GOP spans and how many GOPs have each: the largest is the bound
    /// of the backward search by presentation time.
    spans: BTreeMap<i64, usize>,
    /// The largest frame duration so far: the gap that joins two ranges.
    max_duration: i64,
    ranges: Vec<(i64, i64)>,
    /// A lower bound of the gaps between two neighbouring ranges, if known:
    /// a longer frame duration below it joins nothing.
    min_gap: Option<i64>,
    frames: usize,
    /// The bytes of the frames with their overhead.
    bytes: usize,
    configs: Vec<ConfigEntry>,
    current: Option<u32>,
    next_config: u32,
    /// The steps since the last [`Self::take_work`] (see the module
    /// comment).
    work: usize,
}

impl TrackBuffer {
    /// An empty track buffer.
    pub fn new(kind: TrackKind) -> TrackBuffer {
        TrackBuffer {
            kind,
            gops: BTreeMap::new(),
            by_max: BTreeSet::new(),
            next_seq: 0,
            next_frame_seq: 1,
            spans: BTreeMap::new(),
            max_duration: 0,
            ranges: Vec::new(),
            min_gap: Some(i64::MAX),
            frames: 0,
            bytes: 0,
            configs: Vec::new(),
            current: None,
            next_config: 0,
            work: 0,
        }
    }

    /// The kind of the track.
    pub fn kind(&self) -> TrackKind {
        self.kind
    }

    /// The buffered ranges (microseconds).
    pub fn ranges(&self) -> &[(i64, i64)] {
        &self.ranges
    }

    /// The number of frames.
    pub fn frame_count(&self) -> usize {
        self.frames
    }

    /// The bytes of the frames, each with [`limits::FRAME_OVERHEAD`].
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The highest end of the buffered ranges.
    pub fn highest_end(&self) -> Option<i64> {
        self.ranges.last().map(|r| r.1)
    }

    /// The highest presentation time of a frame (MSE "highest presentation
    /// timestamp", for the `duration` setter).
    pub fn highest_pts(&self) -> Option<i64> {
        self.by_max.last().map(|(pts, _)| *pts)
    }

    /// The steps counted since the last call (see the module comment).
    pub(crate) fn take_work(&mut self) -> usize {
        std::mem::take(&mut self.work)
    }

    /// The decoder configuration with the id `id`, while frames use it or
    /// it is the current one.
    pub fn config(&self, id: u32) -> Option<&Arc<TrackConfig>> {
        self.configs.iter().find(|c| c.id == id).map(|c| &c.config)
    }

    /// The id of the current decoder configuration.
    pub fn current_config(&self) -> Option<u32> {
        self.current
    }

    /// An initialization segment gives the track `config`. A configuration
    /// that is alive with the same bytes, sample entry and time scale keeps
    /// its id (hls.js appends the init segment of a rendition again after
    /// another one: A, B, A gives A's frames one id, so the feed keeps
    /// their decoder); another becomes a new one (at most
    /// [`limits::MAX_CONFIGS`] alive). The search compares at most
    /// [`limits::MAX_CONFIGS`] entries of at most 64 KiB each.
    pub fn set_config(&mut self, config: &TrackConfig) -> Result<(), ParseError> {
        if let Some(entry) = self.configs.iter().find(|c| {
            c.config.config == config.config
                && c.config.detail == config.detail
                && c.config.timescale == config.timescale
        }) {
            self.current = Some(entry.id);
            return Ok(());
        }
        self.prune_configs();
        if self.configs.len() >= limits::MAX_CONFIGS {
            return Err(ParseError::Limit("decoder configurations of a track"));
        }
        let id = self.next_config;
        self.next_config = self.next_config.wrapping_add(1);
        self.configs.push(ConfigEntry {
            id,
            config: Arc::new(config.clone()),
            frames: 0,
        });
        self.current = Some(id);
        Ok(())
    }

    fn prune_configs(&mut self) {
        let current = self.current;
        self.configs
            .retain(|c| c.frames > 0 || Some(c.id) == current);
    }

    /// The bound of the backward walks: the largest GOP span.
    fn max_span(&self) -> i64 {
        self.spans.keys().next_back().copied().unwrap_or(0)
    }

    fn span_add(&mut self, span: i64) {
        *self.spans.entry(span).or_insert(0) += 1;
    }

    fn span_remove(&mut self, span: i64) {
        if let Some(n) = self.spans.get_mut(&span) {
            *n -= 1;
            if *n == 0 {
                self.spans.remove(&span);
            }
        }
    }

    /// Which index a lookup of the GOPs that may have a frame that starts
    /// in `[start, end)` (`min < end` and `max_pts >= start`) walks: the
    /// shorter of the two (see the module comment). Both walks go in step
    /// until one ends; each GOP visited is a step.
    fn near(&mut self, start: i64, end: i64) -> Near {
        let floor = start.saturating_sub(self.max_span());
        if floor >= end {
            return Near::Nothing;
        }
        let mut by_min = self.gops.range((floor, 0)..(end, 0));
        let mut by_pts = self.by_max.range((start, (i64::MIN, 0))..);
        let mut visited = 0;
        let near = loop {
            visited += 2;
            if by_min.next().is_none() {
                break Near::ByMin(floor);
            }
            if by_pts.next().is_none() {
                break Near::ByPts;
            }
        };
        self.work += visited;
        near
    }

    /// Calls `f` for each GOP of the lookup `near` of `[start, end)`, in
    /// the order of the index that it walks.
    fn visit_near(&self, near: Near, start: i64, end: i64, mut f: impl FnMut(GopKey, &Gop)) {
        match near {
            Near::Nothing => {}
            Near::ByMin(floor) => {
                for (key, gop) in self.gops.range((floor, 0)..(end, 0)) {
                    if gop.max_pts >= start {
                        f(*key, gop);
                    }
                }
            }
            Near::ByPts => {
                for (_, key) in self.by_max.range((start, (i64::MIN, 0))..) {
                    if key.0 < end
                        && let Some(gop) = self.gops.get(key)
                    {
                        f(*key, gop);
                    }
                }
            }
        }
    }

    /// Removes the frames whose presentation time lies in `[start, end)`
    /// and the frames after them in decode order up to the next random
    /// access point (MSE "coded frame processing", the removals of the
    /// overlaps, and "coded frame removal"). Returns true if a frame went.
    pub(crate) fn remove_pts(&mut self, start: i64, end: i64) -> bool {
        if start >= end {
            return false;
        }
        let near = self.near(start, end);
        let (mut cuts, mut scanned) = (Vec::new(), 0);
        self.visit_near(near, start, end, |key, gop| {
            let found = gop
                .frames
                .iter()
                .position(|f| f.pts >= start && f.pts < end);
            scanned += found.map_or(gop.frames.len(), |c| c + 1);
            if let Some(cut) = found {
                cuts.push((key, cut));
            }
        });
        self.work += scanned;
        let mut window: Option<(i64, i64)> = None;
        for (key, cut) in cuts {
            window = Some(widen(window, self.cut_gop(key, cut)));
        }
        let Some((a, b)) = window else {
            return false;
        };
        self.recompute_ranges(a, b);
        true
    }

    /// Cuts the GOP `key` at frame `cut` (decode order): the frames from
    /// `cut` on go, and the GOP with them if `cut` is 0. Returns the
    /// presentation span of the removed frames.
    fn cut_gop(&mut self, key: GopKey, cut: usize) -> (i64, i64) {
        let Some(mut gop) = self.take_gop(key) else {
            return (0, 0);
        };
        let removed: Vec<Frame> = gop.frames.split_off(cut.min(gop.frames.len()));
        let span = removed.iter().fold((i64::MAX, i64::MIN), |(a, b), f| {
            (a.min(f.range_start.min(f.pts)), b.max(f.end()))
        });
        self.work += removed.len();
        for f in &removed {
            self.forget_frame(f);
        }
        if !gop.frames.is_empty() {
            self.work += gop.frames.len();
            gop.refresh();
            self.put_gop(key.1, gop);
        }
        span
    }

    /// Takes the GOP `key` out of the map and the indexes.
    fn take_gop(&mut self, key: GopKey) -> Option<Gop> {
        let gop = self.gops.remove(&key)?;
        self.by_max.remove(&(gop.max_pts, key));
        self.span_remove(gop.span());
        Some(gop)
    }

    /// Puts a GOP (not empty) in the map and the indexes; returns its key.
    fn put_gop(&mut self, seq: u64, gop: Gop) -> GopKey {
        let key = (gop.min, seq);
        self.by_max.insert((gop.max_pts, key));
        self.span_add(gop.span());
        self.gops.insert(key, gop);
        key
    }

    fn forget_frame(&mut self, f: &Frame) {
        self.frames -= 1;
        self.bytes = self.bytes.saturating_sub(f.charge());
        if let Some(entry) = self.configs.iter_mut().find(|c| c.id == f.config) {
            entry.frames = entry.frames.saturating_sub(1);
        }
    }

    /// Adds `frame` (its `config` is set here). A random access point
    /// starts a GOP; another frame joins the GOP `open` (the GOP of the
    /// frame before it in the coded frame group). Returns the key of the
    /// frame's GOP, or `None` when the frame was dropped because its GOP
    /// is gone (a `remove()` between two appends took it).
    pub(crate) fn add(
        &mut self,
        mut frame: Frame,
        open: Option<GopKey>,
    ) -> Result<Option<GopKey>, ParseError> {
        if self.frames >= limits::MAX_FRAMES_PER_TRACK {
            return Err(ParseError::Limit("frames of a track buffer"));
        }
        let Some(config) = self.current else {
            return Err(ParseError::MediaBeforeInit);
        };
        frame.config = config;
        frame.seq = self.next_frame_seq;
        self.next_frame_seq += 1;
        let interval = (frame.range_start.min(frame.pts), frame.end());
        let (mut gop, seq) = if frame.key {
            let seq = self.next_seq;
            self.next_seq += 1;
            (Gop::new(&frame, interval.0), seq)
        } else {
            match open.and_then(|k| self.take_gop(k).map(|g| (g, k.1))) {
                Some(found) => found,
                None => return Ok(None),
            }
        };
        gop.max_end = gop.max_end.max(frame.end());
        gop.max_pts = gop.max_pts.max(frame.pts);
        gop.min = gop.min.min(interval.0);
        self.frames += 1;
        self.bytes += frame.charge();
        if let Some(entry) = self.configs.iter_mut().find(|c| c.id == config) {
            entry.frames += 1;
        }
        let duration = frame.duration;
        gop.frames.push(frame);
        let new_key = self.put_gop(seq, gop);
        if duration > self.max_duration {
            self.max_duration = duration;
            self.widen_gap();
        }
        self.insert_range(interval)?;
        Ok(Some(new_key))
    }

    /// A longer frame joins gaps that were too wide before: sweeps the
    /// ranges, unless the smallest gap between two of them is still wider.
    fn widen_gap(&mut self) {
        if self.min_gap.is_some_and(|g| self.max_duration < g) {
            return;
        }
        self.work += self.ranges.len();
        let mut old = std::mem::take(&mut self.ranges);
        self.ranges = sweep(&mut old, self.max_duration);
        self.min_gap = Some(smallest_gap(&self.ranges));
    }

    /// Merges `[start, end)` into the ranges.
    fn insert_range(&mut self, (start, end): (i64, i64)) -> Result<(), ParseError> {
        if end < start {
            return Ok(());
        }
        let gap = self.max_duration;
        // The ranges that the interval touches (within the gap).
        let first = self
            .ranges
            .partition_point(|r| r.1.saturating_add(gap) < start);
        let last = self
            .ranges
            .partition_point(|r| r.0 <= end.saturating_add(gap));
        // The ranges after the change move.
        self.work += self.ranges.len() - first.min(self.ranges.len());
        if first >= last {
            if self.ranges.len() >= limits::MAX_RANGES {
                return Err(ParseError::Limit("ranges of a track buffer"));
            }
            self.ranges.insert(first, (start, end));
            self.note_gaps(first);
            return Ok(());
        }
        let merged = (
            self.ranges[first].0.min(start),
            self.ranges[last - 1].1.max(end),
        );
        self.ranges.splice(first..last, [merged]);
        self.note_gaps(first);
        Ok(())
    }

    /// The range `i` is new: its gaps to its neighbours count in `min_gap`.
    fn note_gaps(&mut self, i: usize) {
        let Some(known) = self.min_gap else {
            return;
        };
        let mut gap = known;
        let before = i.checked_sub(1).and_then(|p| self.ranges.get(p));
        if let (Some(a), Some(b)) = (before, self.ranges.get(i)) {
            gap = gap.min(b.0.saturating_sub(a.1));
        }
        if let (Some(a), Some(b)) = (self.ranges.get(i), self.ranges.get(i + 1)) {
            gap = gap.min(b.0.saturating_sub(a.1));
        }
        self.min_gap = Some(gap);
    }

    /// Recomputes the ranges that reach into `[start, end)` from the frames.
    fn recompute_ranges(&mut self, start: i64, end: i64) {
        let gap = self.max_duration;
        let first = self
            .ranges
            .partition_point(|r| r.1.saturating_add(gap) < start);
        let last = self
            .ranges
            .partition_point(|r| r.0 <= end.saturating_add(gap));
        if first >= last {
            return;
        }
        let lo = self.ranges[first].0.min(start);
        let hi = self.ranges[last - 1].1.max(end);
        let near = self.near(lo, hi);
        let (mut intervals, mut visited) = (Vec::new(), 0);
        self.visit_near(near, lo, hi, |_, gop| {
            visited += gop.frames.len();
            for f in &gop.frames {
                let s = f.range_start.min(f.pts);
                if s >= lo && s < hi {
                    intervals.push((s, f.end()));
                }
            }
        });
        // The frames, the sweep over their intervals, the ranges that move.
        self.work += visited + intervals.len() + (self.ranges.len() - first);
        let fresh = sweep(&mut intervals, gap);
        self.ranges.splice(first..last, fresh);
        self.min_gap = None;
    }

    /// The presentation time of the first random access point at or after
    /// `t`, if any.
    pub(crate) fn rap_at_or_after(&self, t: i64) -> Option<i64> {
        let floor = t.saturating_sub(self.max_span());
        let mut best: Option<i64> = None;
        for (key, gop) in self.gops.range((floor, 0)..) {
            // A GOP's random access point is at or after its key time.
            if best.is_some_and(|b| key.0 >= b) {
                break;
            }
            if let Some(f) = gop.frames.first()
                && f.key
                && f.pts >= t
            {
                best = Some(best.map_or(f.pts, |b| b.min(f.pts)));
            }
        }
        best
    }

    /// The GOPs by their lowest presentation time (eviction chooses from
    /// the start).
    pub(crate) fn gops(&self) -> impl Iterator<Item = (&GopKey, &Gop)> {
        self.gops.iter()
    }

    /// Removes the first `count` GOPs whole (eviction): the cuts, then one
    /// recompute of the ranges.
    pub(crate) fn evict_first(&mut self, count: usize) {
        let keys: Vec<GopKey> = self.gops.keys().take(count).copied().collect();
        let mut window: Option<(i64, i64)> = None;
        for key in keys {
            window = Some(widen(window, self.cut_gop(key, 0)));
        }
        if let Some((a, b)) = window {
            self.recompute_ranges(a, b);
        }
    }

    /// Removes the frames that start before `t` (eviction of the frames
    /// of a time range in the other tracks of a muxed buffer), with one
    /// recompute of the ranges.
    pub(crate) fn remove_before(&mut self, t: i64) {
        let keys: Vec<GopKey> = self.gops.range(..(t, 0)).map(|(k, _)| *k).collect();
        self.work += keys.len();
        let mut window: Option<(i64, i64)> = None;
        for key in keys {
            let Some(gop) = self.gops.get(&key) else {
                continue;
            };
            let found = gop.frames.iter().position(|f| f.pts < t);
            self.work += found.map_or(gop.frames.len(), |c| c + 1);
            if let Some(cut) = found {
                window = Some(widen(window, self.cut_gop(key, cut)));
            }
        }
        if let Some((a, b)) = window {
            self.recompute_ranges(a, b);
        }
    }

    /// All frames in decode order within each GOP, GOPs by presentation
    /// time (tests, and the packet feed of step 3b).
    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.gops.values().flat_map(|g| g.frames.iter())
    }

    /// The largest frame duration so far: the gap that joins two buffered
    /// ranges, and the gap that the packet feed crosses.
    pub fn max_duration(&self) -> i64 {
        self.max_duration
    }

    // ----- The lookups of the packet feed (ADR 0048 section 6) -----
    //
    // Each is one or two lookups in the map of GOPs (O(log n)) and visits at
    // most `AFTER_WALK` GOPs, so they need no work counter; a snapshot clones
    // at most `limit` frames.

    #[cfg_attr(
        not(feature = "ffmpeg"),
        allow(dead_code, reason = "the packet feed of the pipeline calls it")
    )]
    /// The GOP that a feed starts at for the media time `t` (a start or a
    /// seek): the GOP with the greatest lowest time at or before `t` when
    /// its frames reach past `t`; else the first GOP after `t` when it
    /// starts within `ahead` of `t`. `None`: `t` is not buffered.
    pub(crate) fn gop_at(&self, t: i64, ahead: i64) -> Option<GopKey> {
        if let Some((key, gop)) = self.gops.range(..(t.saturating_add(1), 0)).next_back()
            && t < gop.max_end
        {
            return Some(*key);
        }
        self.gops
            .range((t, 0)..)
            .next()
            .filter(|(key, _)| key.0 <= t.saturating_add(ahead))
            .map(|(key, _)| *key)
    }

    /// The GOP that follows a GOP whose lowest time was `prev_min` and whose
    /// frames end at `end` (the GOP rule of the feed): of the GOPs after
    /// `prev_min` in the map, the first whose random access point is at or
    /// after `end` less half the largest frame duration (the last frame of a
    /// segment may end a little after the next segment's first frame: Mux's
    /// 540p by 14 µs). The GOPs that start inside the GOP before (an append
    /// over it) are passed over; the walk visits at most [`AFTER_WALK`] GOPs
    /// (a hostile page's dense key frames: the feed then waits as before a
    /// gap). The GOP follows when it starts within the largest frame
    /// duration of `end` (the gap that `buffered` joins; its lowest time
    /// counts, which is the start of its media segment in a muxed buffer);
    /// a later one is after a gap.
    #[cfg_attr(
        not(feature = "ffmpeg"),
        allow(dead_code, reason = "the packet feed of the pipeline calls it")
    )]
    pub(crate) fn gop_after(&self, prev_min: i64, end: i64) -> NextGop {
        let from = end.saturating_sub(self.max_duration / 2);
        let reach = end.saturating_add(self.max_duration);
        let after = self.gops.range((prev_min.saturating_add(1), 0)..);
        for (visited, (key, gop)) in after.enumerate() {
            if visited >= AFTER_WALK {
                return NextGop::Gap;
            }
            if gop.frames.first().is_none_or(|f| f.pts < from) {
                continue;
            }
            return if key.0 <= reach {
                NextGop::Gop(*key)
            } else {
                NextGop::Gap
            };
        }
        NextGop::None
    }

    /// A copy of at most `limit` frames of the GOP `key` with a `seq` above
    /// `after_seq` (0: from the start): clones of the frames (their bytes
    /// are shared). The frames of a GOP are in increasing `seq` order, so
    /// the first is found by a binary search: O(log n) and at most `limit`
    /// clones. The copy has no frames when the GOP has no newer frame;
    /// `None` when the GOP is gone. It holds the configurations of its
    /// frames: one search of the (at most [`limits::MAX_CONFIGS`])
    /// configurations at each frame whose configuration differs from the
    /// frame before it (a GOP has one: a new initialization segment needs a
    /// random access point).
    #[cfg_attr(
        not(feature = "ffmpeg"),
        allow(dead_code, reason = "the packet feed of the pipeline calls it")
    )]
    pub(crate) fn snapshot(
        &self,
        key: GopKey,
        after_seq: u64,
        limit: usize,
    ) -> Option<GopSnapshot> {
        let gop = self.gops.get(&key)?;
        let from = gop.frames.partition_point(|f| f.seq <= after_seq);
        let rest = gop.frames.get(from..).unwrap_or_default();
        let frames: Vec<Frame> = rest.iter().take(limit.max(1)).cloned().collect();
        let mut configs: Vec<(u32, Arc<TrackConfig>)> = Vec::new();
        let mut last = None;
        for f in &frames {
            if last == Some(f.config) {
                continue;
            }
            last = Some(f.config);
            if !configs.iter().any(|(id, _)| *id == f.config)
                && let Some(c) = self.config(f.config)
            {
                configs.push((f.config, Arc::clone(c)));
            }
        }
        Some(GopSnapshot {
            key,
            frames,
            max_end: gop.max_end,
            configs,
        })
    }

    /// Removes every frame (`remove(0, Infinity)` keeps the configuration).
    pub(crate) fn clear(&mut self) {
        let all: Vec<GopKey> = self.gops.keys().copied().collect();
        for key in all {
            self.cut_gop(key, 0);
        }
        self.ranges.clear();
        self.min_gap = Some(i64::MAX);
    }
}

/// `window` widened to cover `w`.
fn widen(window: Option<(i64, i64)>, w: (i64, i64)) -> (i64, i64) {
    match window {
        Some((a, b)) => (a.min(w.0), b.max(w.1)),
        None => w,
    }
}

/// The smallest gap between two neighbouring ranges (`i64::MAX` if fewer
/// than two).
fn smallest_gap(ranges: &[(i64, i64)]) -> i64 {
    ranges
        .windows(2)
        .map(|w| w[1].0.saturating_sub(w[0].1))
        .min()
        .unwrap_or(i64::MAX)
}
