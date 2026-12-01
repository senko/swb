//! The packet feed (ADR 0048 section 6): the input of a pipeline whose
//! element has a `MediaSource`. On the demux thread it reads the coded
//! frames of the active buffers' track buffers in decode order, one track
//! for video and one for audio, and gives them out as packets, interleaved
//! by decode time.
//!
//! **The position and the GOP rule.** Each track is read from a position. A
//! start or a seek looks up the GOP at the target (the random access point
//! at or before it; the frames before the target are decoded and dropped
//! downstream). The feed copies the frames of the GOP it starts (clones of
//! the frames: their bytes are shared and stay charged to the page's budget)
//! under the track store's lock and finishes that GOP from its copy,
//! whatever an append or a removal does to the track buffer meanwhile; then
//! it looks up the GOP that follows the end of that GOP in the current track
//! buffer ([`TrackBuffer::gop_after`]). So an append over the data ahead
//! (hls.js's rendition switch, diagnosis 3.9) changes the picture only at a
//! GOP boundary.
//!
//! **The end of the data and gaps.** At the end of what is buffered, and
//! before a gap of more than the track's largest frame duration, the feed
//! waits ([`TrackRead::Wait`]); it never skips a gap. After
//! `endOfStream()`, the end of a track's data is the end of the track
//! ([`TrackRead::End`]): the decoder drains. New data after that (the
//! source opened again) goes on from the end of the last GOP
//! ([`TrackRead::Reopened`]: the decoder is flushed first).
//!
//! **A restart** (M15 step 3c): when an append replaced the rest of the GOP
//! that the feed was in and no GOP follows, the feed goes on at the random
//! access point of the GOP that reaches past the end of the frames given out
//! ([`pos_after`]). No frame time before that end comes out again: video
//! frames before it still go to the decoder, which needs them, and
//! [`TrackRead::Replay`] tells the pipeline to drop them after decoding;
//! audio frames that end before it are dropped here, and the frame that
//! straddles it is trimmed to start there ([`audio_after_restart`]).
//!
//! **A new configuration** (M15 step 3b2, ADR 0048 section 6): each track
//! knows the configuration of its decoder. Before a frame whose
//! configuration has other bytes (a new initialization segment: a rendition
//! switch, `changeType`), the track gives [`TrackRead::Config`]; the
//! pipeline drains the decoder, opens one for the new configuration and
//! calls [`Feed::config_applied`], and the frame follows. A configuration
//! with the same bytes and sample entry keeps the decoder (hls.js appends
//! the same init segment again; Mux's audio groups share one). The copy of
//! a GOP holds the configurations of its frames, so a frame whose GOP left
//! the track buffer still has its configuration.
//!
//! **Cost under the lock.** A lookup is one or two searches in the map of
//! GOPs (O(log n)); a copy takes at most [`SNAPSHOT_FRAMES`] frames (a
//! larger GOP is copied in parts, each part from the live GOP, found by a
//! binary search on the sequence number) and searches the (at most 64)
//! configurations of the track once per change of configuration among
//! those frames.

use std::collections::VecDeque;
use std::sync::{Arc, MutexGuard, PoisonError};

use crate::MediaError;
use crate::decode::Packet;
use crate::mse::{
    FeedHandle, Frame, GopKey, GopSnapshot, NextGop, TrackBuffer, TrackConfig, TrackKind,
    TrackStore,
};

/// The most frames of a GOP that one copy takes: a GOP of a hostile page
/// (one key frame and a million others) is copied in parts. Real GOPs have
/// at most a few hundred frames (Mux: 96).
pub(crate) const SNAPSHOT_FRAMES: usize = 4096;

/// At the start (`currentTime` 0) a first range that starts within this of
/// 0 counts as covering it (ADR 0048 section 7; row `start-gap-threshold`:
/// data from 0.98 s plays from 0, from 1.03 s it does not).
pub const START_GAP_US: i64 = 1_000_000;

/// The track buffers that a feed reads: the first buffer in `sourceBuffers`
/// order with a video track and the first with an audio track (the
/// `activeSourceBuffers`).
#[derive(Clone, Debug, Default)]
pub struct FeedSource {
    /// The buffer of the video track.
    pub video: Option<FeedHandle>,
    /// The buffer of the audio track.
    pub audio: Option<FeedHandle>,
}

/// A decoder configuration of a track buffer and its id there.
pub(crate) type CurrentConfig = (u32, Arc<TrackConfig>);

/// Whether a decoder of configuration `a` decodes the frames of `b`: the
/// same configuration bytes and the same sample entry (codec, size, pixel
/// aspect, colors; channels and rate). The time scale does not matter: the
/// packets are in microseconds.
pub(crate) fn same_decoder(a: &TrackConfig, b: &TrackConfig) -> bool {
    a.kind == b.kind && a.config == b.config && a.detail == b.detail
}

impl FeedSource {
    /// The current decoder configuration of each track (video, audio), as
    /// the last initialization segments gave them.
    pub(crate) fn configs(&self) -> (Option<CurrentConfig>, Option<CurrentConfig>) {
        let current = |handle: &Option<FeedHandle>, kind| {
            let handle = handle.as_ref()?;
            let store = lock(handle);
            let track = track_of(&store, kind)?;
            let id = track.current_config()?;
            Some((id, Arc::clone(track.config(id)?)))
        };
        (
            current(&self.video, TrackKind::Video),
            current(&self.audio, TrackKind::Audio),
        )
    }

    /// Wakes `waker` at each change of the frames of the tracks. Fails when
    /// a track's signal has too many live feeds (the pipeline then fails
    /// to open: `MEDIA_ERR_DECODE`).
    pub(crate) fn subscribe(&self, waker: &crate::mse::FeedWaker) -> Result<(), MediaError> {
        for handle in [&self.video, &self.audio].into_iter().flatten() {
            handle
                .signal
                .subscribe(waker)
                .map_err(|e| MediaError::Decode(e.to_string()))?;
        }
        Ok(())
    }
}

fn lock(handle: &FeedHandle) -> MutexGuard<'_, TrackStore> {
    handle.store.lock().unwrap_or_else(PoisonError::into_inner)
}

fn track_of(store: &TrackStore, kind: TrackKind) -> Option<&TrackBuffer> {
    match kind {
        TrackKind::Video => store.video.as_ref(),
        TrackKind::Audio => store.audio.as_ref(),
    }
}

/// Where a track's feed is.
#[derive(Debug)]
enum Pos {
    /// Looks for the GOP at `target` (a start or a seek).
    Find { target: i64 },
    /// Gives out the copied frames of the GOP `key`; `last_seq` is the
    /// `seq` of the last frame copied (the live GOP goes on after it).
    Gop {
        key: GopKey,
        frames: VecDeque<Frame>,
        last_seq: u64,
        max_end: i64,
        /// The configurations of the copied frames.
        configs: Vec<CurrentConfig>,
        /// Set when the feed restarted in this GOP at its random access
        /// point, though the GOP starts before `end` (the end of the frames
        /// given out before): the frames before `end` were given out
        /// already ([`pos_after`]).
        replay_to: Option<i64>,
    },
    /// Looks for the GOP after the GOP whose lowest time was `prev_min` and
    /// whose frames ended at `end`.
    After { prev_min: i64, end: i64 },
    /// The decoder got the end of the data there (after `endOfStream()`).
    Drained { prev_min: i64, end: i64 },
}

/// What a track gives next.
#[derive(Debug)]
pub(crate) enum TrackRead {
    /// A frame with this decode time.
    Frame(i64),
    /// The next frame needs a decoder of another configuration.
    Config(Arc<TrackConfig>),
    /// Nothing now: the data ends, or a gap follows; an append (or a seek)
    /// changes that.
    Wait,
    /// The end of the track: its decoder drains (once).
    End,
    /// The drained track has data again: its decoder is flushed, then the
    /// frames follow.
    Reopened,
    /// The video feed restarted at a random access point before this time:
    /// the decoder drains and flushes, and drops the decoded frames that
    /// start before this time (they were given out before).
    Replay(i64),
}

/// What [`TrackFeed::fill`] found.
enum Step {
    Frame(Frame),
    Wait,
    End,
}

/// The position after a copy of a GOP; `None` (the GOP went) looks for the
/// GOP after `after` (the lowest time of the GOP before, and its end).
fn snapshot_pos(snap: Option<GopSnapshot>, last_seq: u64, after: (i64, i64)) -> Pos {
    match snap {
        Some(s) => Pos::Gop {
            key: s.key,
            last_seq: s.frames.last().map_or(last_seq, |f| f.seq),
            frames: s.frames.into(),
            max_end: s.max_end,
            configs: s.configs,
            replay_to: None,
        },
        None => Pos::After {
            prev_min: after.0,
            end: after.1,
        },
    }
}

/// Where the feed goes after a GOP whose lowest time was `prev_min` and whose
/// frames ended at `end`: the next GOP; else (no GOP follows `end`) a GOP that
/// starts before `end` and reaches past it, from its random access point; else
/// the end of the data after `endOfStream()`; `None`: wait for an append.
///
/// The second case: an append replaced the rest of the GOP that the feed was
/// in (a switch to another rendition after a removal had cut the GOP, M15 step
/// 3c). Its frames after `end` cannot decode without its random access point,
/// so the feed goes on at the start of the GOP (`replay_to` is `end`). The
/// frames before `end` were given out already: the track feed does not give
/// them out again as audio (it drops them, and trims the frame that straddles
/// `end`), and tells the video decoder to decode and drop them
/// ([`TrackRead::Replay`]). Each such restart reaches past the last `end`, so
/// a track of N GOPs restarts at most N times.
fn pos_after(track: &TrackBuffer, prev_min: i64, end: i64, ended: bool) -> Option<Pos> {
    let next = track.gop_after(prev_min, end);
    if let NextGop::Gop(key) = next {
        let snap = track.snapshot(key, 0, SNAPSHOT_FRAMES)?;
        return Some(snapshot_pos(Some(snap), 0, (prev_min, end)));
    }
    let inside = track
        .gop_at(end, 0)
        .filter(|key| key.0 < end)
        .and_then(|key| track.snapshot(key, 0, SNAPSHOT_FRAMES))
        .filter(|snap| !snap.frames.is_empty());
    if let Some(snap) = inside {
        let mut pos = snapshot_pos(Some(snap), 0, (prev_min, end));
        if let Pos::Gop { replay_to, .. } = &mut pos {
            *replay_to = Some(end);
        }
        return Some(pos);
    }
    (ended && matches!(next, NextGop::None)).then_some(Pos::Drained { prev_min, end })
}

/// The decoder configuration of a track's feed, borrowed apart from its position
/// (the position and the track store's lock are borrowed meanwhile).
struct ConfigNote<'a> {
    kind: TrackKind,
    /// The configuration of the decoder.
    config: &'a mut CurrentConfig,
    /// The configuration that the next frame needs.
    pending: &'a mut Option<CurrentConfig>,
}

impl ConfigNote<'_> {
    /// Notes the configuration of `frame`, taken from the copy whose
    /// configurations are `configs`: the same id or the same bytes keep the
    /// decoder (another id with the same bytes becomes the decoder's id);
    /// other bytes wait in `pending`. `false`: the configuration is not
    /// known (in neither the copy nor the track buffer); the frame cannot be
    /// decoded and is dropped. A search of at most 64 configurations, only
    /// for a frame of another id.
    fn note(self, frame: &Frame, configs: &[CurrentConfig], track: &TrackBuffer) -> bool {
        if frame.config == self.config.0 {
            return true;
        }
        let found = configs
            .iter()
            .find(|(id, _)| *id == frame.config)
            .map(|(_, c)| Arc::clone(c))
            .or_else(|| track.config(frame.config).map(Arc::clone));
        let Some(config) = found else {
            log::warn!(
                "media source: a {:?} frame at {} us has no decoder configuration; it is dropped",
                self.kind,
                frame.pts
            );
            return false;
        };
        if same_decoder(&self.config.1, &config) {
            *self.config = (frame.config, config);
        } else {
            *self.pending = Some((frame.config, config));
        }
        true
    }
}

/// The feed of one track.
struct TrackFeed {
    kind: TrackKind,
    handle: FeedHandle,
    pos: Pos,
    /// The configuration of the track's decoder (its id in the track
    /// buffer, and the configuration).
    config: CurrentConfig,
    /// The configuration that the frame `next` needs, when the decoder has
    /// another one: given out as [`TrackRead::Config`] until the pipeline
    /// applies it.
    pending: Option<CurrentConfig>,
    /// A frame that was taken and not given out yet.
    next: Option<Frame>,
    /// The end was given out ([`TrackRead::End`]).
    end_sent: bool,
    /// Video: the restart that [`TrackRead::Replay`] still has to give out.
    replay: Option<i64>,
    /// Audio: after a restart, the frames that end at or before this time
    /// are dropped and the frame that straddles it is trimmed to start at it.
    audio_from: Option<i64>,
}

impl TrackFeed {
    /// The next thing the track gives, without taking a frame. A track
    /// whose decoder got the end gives [`TrackRead::Reopened`] before its
    /// next frame; a frame of another configuration comes after
    /// [`TrackRead::Config`].
    fn peek(&mut self, ended: bool) -> TrackRead {
        if self.next.is_none() {
            match self.fill(ended) {
                Step::Frame(frame) => self.next = Some(frame),
                Step::Wait => return TrackRead::Wait,
                Step::End => {
                    if self.end_sent {
                        return TrackRead::Wait;
                    }
                    self.end_sent = true;
                    return TrackRead::End;
                }
            }
        }
        if std::mem::take(&mut self.end_sent) {
            return TrackRead::Reopened;
        }
        if let Some(before) = self.replay.take() {
            return TrackRead::Replay(before);
        }
        if let Some((_, config)) = &self.pending {
            return TrackRead::Config(Arc::clone(config));
        }
        self.next
            .as_ref()
            .map_or(TrackRead::Wait, |f| TrackRead::Frame(f.dts))
    }

    /// The pipeline has a decoder of the configuration that
    /// [`TrackRead::Config`] gave.
    fn config_applied(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.config = pending;
        }
    }

    /// Finds the next frame to give out. Each turn of the loop takes the
    /// track store's lock once, for one lookup and at most one copy.
    fn fill(&mut self, ended: bool) -> Step {
        loop {
            let store = lock(&self.handle);
            let Some(track) = track_of(&store, self.kind) else {
                return if ended { Step::End } else { Step::Wait };
            };
            let next = match &mut self.pos {
                Pos::Find { target } => {
                    let target = *target;
                    let ahead = if target <= 0 {
                        START_GAP_US
                    } else {
                        track.max_duration()
                    };
                    match track.gop_at(target, ahead) {
                        // (A GOP in the map has frames; without a copy the
                        // feed waits rather than look the GOP up again.)
                        Some(key) => match track.snapshot(key, 0, SNAPSHOT_FRAMES) {
                            Some(snap) => Some(snapshot_pos(Some(snap), 0, (i64::MIN, target))),
                            None => return Step::Wait,
                        },
                        // Data after the target (a gap first): wait for the
                        // gap to fill, even after `endOfStream()`.
                        None if ended && track.highest_end().is_none_or(|e| e <= target) => {
                            return Step::End;
                        }
                        None => return Step::Wait,
                    }
                }
                Pos::Gop {
                    key,
                    frames,
                    last_seq,
                    max_end,
                    configs,
                    replay_to,
                } => match frames.pop_front() {
                    // An empty frame has nothing to decode (and an empty
                    // packet would drain the decoder). The loop is bounded
                    // by the frames of the track (at most the track's frame
                    // limit): each turn takes one frame from the copy.
                    Some(frame) if frame.bytes.is_empty() => None,
                    Some(frame) => {
                        let marks = RestartMarks {
                            video: &mut self.replay,
                            audio_from: &mut self.audio_from,
                        };
                        let frame = marks.apply(self.kind, replay_to, frame);
                        let note = ConfigNote {
                            kind: self.kind,
                            config: &mut self.config,
                            pending: &mut self.pending,
                        };
                        match frame {
                            Some(frame) if note.note(&frame, configs, track) => {
                                return Step::Frame(frame);
                            }
                            _ => None,
                        }
                    }
                    // The copy is used up: look at the live GOP again for
                    // frames after the last one (one binary search and at
                    // most SNAPSHOT_FRAMES clones).
                    None => match track.snapshot(*key, *last_seq, SNAPSHOT_FRAMES) {
                        // The GOP went (a removal).
                        None => Some(Pos::After {
                            prev_min: key.0,
                            end: *max_end,
                        }),
                        Some(snap) if !snap.frames.is_empty() => {
                            *max_end = snap.max_end;
                            *last_seq = snap.frames.last().map_or(*last_seq, |f| f.seq);
                            *frames = snap.frames.into();
                            *configs = snap.configs;
                            None
                        }
                        // No new frame: leave the GOP only when a later GOP
                        // exists or the source ended; else wait (the waker
                        // fires at the next append).
                        Some(snap) => {
                            *max_end = snap.max_end;
                            match track.gop_after(key.0, snap.max_end) {
                                NextGop::Gop(_) | NextGop::Gap => Some(Pos::After {
                                    prev_min: key.0,
                                    end: snap.max_end,
                                }),
                                NextGop::None if ended => Some(Pos::After {
                                    prev_min: key.0,
                                    end: snap.max_end,
                                }),
                                NextGop::None => return Step::Wait,
                            }
                        }
                    },
                },
                Pos::After { prev_min, end } => match pos_after(track, *prev_min, *end, ended) {
                    Some(pos) => Some(pos),
                    None => return Step::Wait,
                },
                Pos::Drained { prev_min, end } => {
                    if ended || !matches!(track.gop_after(*prev_min, *end), NextGop::Gop(_)) {
                        return Step::End;
                    }
                    // The source opened again and data follows.
                    Some(Pos::After {
                        prev_min: *prev_min,
                        end: *end,
                    })
                }
            };
            drop(store);
            if let Some(pos) = next {
                self.pos = pos;
            }
        }
    }

    /// Takes the frame that [`Self::peek`] showed.
    fn advance(&mut self) -> Option<Frame> {
        self.next.take()
    }

    /// Goes to `target` (a seek): the GOP there is looked up again.
    fn seek(&mut self, target: i64) {
        self.pos = Pos::Find { target };
        self.next = None;
        self.pending = None;
        self.end_sent = false;
        self.replay = None;
        self.audio_from = None;
    }
}

/// The state of a track feed that a restart (`replay_to` of [`Pos::Gop`])
/// sets, borrowed apart from its position.
struct RestartMarks<'a> {
    /// Video: the restart that [`TrackRead::Replay`] still has to give out.
    video: &'a mut Option<i64>,
    /// Audio: the end of the frames given out before the restart.
    audio_from: &'a mut Option<i64>,
}

impl RestartMarks<'_> {
    /// The first frame of a copy that restarted notes the restart; then an
    /// audio frame is dropped or trimmed ([`audio_after_restart`]) until
    /// one is given out. `None`: the frame is not given out.
    fn apply(self, kind: TrackKind, replay_to: &mut Option<i64>, frame: Frame) -> Option<Frame> {
        if let Some(end) = replay_to.take() {
            match kind {
                TrackKind::Video => *self.video = Some(end),
                TrackKind::Audio => *self.audio_from = Some(end),
            }
        }
        match *self.audio_from {
            Some(from) if kind == TrackKind::Audio => {
                let after = audio_after_restart(frame, from);
                // The first frame that is given out ends the restart.
                if after.is_some() {
                    *self.audio_from = None;
                }
                after
            }
            _ => Some(frame),
        }
    }
}

/// An audio frame after a restart at `from` (the end of the frames given out
/// before): `None` when it ends at or before `from` (given out already). A
/// frame that straddles `from` is trimmed to start there, by the append
/// window's way (`trim_us`, [`Packet::from_frame`]): the part before `from`
/// was given out and does not play again, and the rest plays, so no gap of up
/// to one frame opens (a drop of the frame would leave one).
fn audio_after_restart(mut frame: Frame, from: i64) -> Option<Frame> {
    if frame.end() <= from {
        return None;
    }
    let cut = from.saturating_sub(frame.pts);
    if cut > 0 {
        frame.pts = from;
        frame.dts = frame.dts.saturating_add(cut);
        frame.duration -= cut;
        frame.trim_us = frame.trim_us.saturating_add(cut);
    }
    Some(frame)
}

/// What [`Feed::read`] gives.
pub(crate) enum FeedRead {
    /// A packet of the track `kind`; `trim_to`: the decoder drops the
    /// samples before this time (a frame that the append window cut).
    Packet {
        kind: TrackKind,
        packet: Packet,
        trim_to: Option<i64>,
    },
    /// The next frame of the track `kind` needs a decoder of `config`: the
    /// decoder drains, a decoder of `config` replaces it, and then
    /// [`Feed::config_applied`] (until then the feed gives this again).
    Config {
        kind: TrackKind,
        config: Arc<TrackConfig>,
    },
    /// The end of the track `kind`: its decoder drains.
    End(TrackKind),
    /// The drained track `kind` has data again: its decoder is flushed.
    Reopened(TrackKind),
    /// The track `kind` (video) restarted at a random access point before
    /// `before`: the decoder drains, is flushed, and drops the frames that
    /// start before `before` (they were given out already).
    Replay { kind: TrackKind, before: i64 },
    /// Nothing now.
    Wait,
}

/// What a track's `read` (not a frame) gives out at once: an end, a reopen,
/// a new configuration; `None` for a wait.
fn at_once(kind: TrackKind, read: TrackRead) -> Option<FeedRead> {
    match read {
        TrackRead::End => Some(FeedRead::End(kind)),
        TrackRead::Reopened => Some(FeedRead::Reopened(kind)),
        TrackRead::Config(config) => Some(FeedRead::Config { kind, config }),
        TrackRead::Replay(before) => Some(FeedRead::Replay { kind, before }),
        TrackRead::Frame(_) | TrackRead::Wait => None,
    }
}

/// The packet feed of a pipeline over a media source's track buffers.
pub(crate) struct Feed {
    video: Option<TrackFeed>,
    audio: Option<TrackFeed>,
    /// Whether the video track waits (for the pipeline's underrun rule).
    video_waits: bool,
}

impl Feed {
    /// A feed of the tracks of `source` whose decoders have the
    /// configurations `video` and `audio` (with their ids in the track
    /// buffers), from the media time `start`.
    pub(crate) fn new(
        source: &FeedSource,
        video: Option<CurrentConfig>,
        audio: Option<CurrentConfig>,
        start: i64,
    ) -> Feed {
        let track = |handle: &Option<FeedHandle>, config: Option<CurrentConfig>, kind| {
            Some(TrackFeed {
                kind,
                handle: handle.clone()?,
                pos: Pos::Find { target: start },
                config: config?,
                pending: None,
                next: None,
                end_sent: false,
                replay: None,
                audio_from: None,
            })
        };
        Feed {
            video: track(&source.video, video, TrackKind::Video),
            audio: track(&source.audio, audio, TrackKind::Audio),
            video_waits: false,
        }
    }

    /// The pipeline has a decoder of the configuration that the last
    /// [`FeedRead::Config`] of the track `kind` gave: its frames follow.
    pub(crate) fn config_applied(&mut self, kind: TrackKind) {
        let track = match kind {
            TrackKind::Video => self.video.as_mut(),
            TrackKind::Audio => self.audio.as_mut(),
        };
        if let Some(t) = track {
            t.config_applied();
        }
    }

    /// Whether the video track waited at the last read (its data ends or a
    /// gap follows).
    pub(crate) fn video_waits(&self) -> bool {
        self.video_waits
    }

    /// The next packet in decode order of the tracks that have one (`ended`:
    /// `endOfStream()` was called, so the end of a track's data is its end).
    /// A track that waits does not hold the other back.
    pub(crate) fn read(&mut self, ended: bool) -> Result<FeedRead, MediaError> {
        // An end, a reopen or a new configuration is given out at once (a
        // peek gives an end or a reopen once, a configuration until it is
        // applied).
        let video = self.video.as_mut().map(|t| t.peek(ended));
        self.video_waits = matches!(video, Some(TrackRead::Wait));
        let video_dts = match video {
            Some(TrackRead::Frame(dts)) => Some(dts),
            Some(read) => {
                if let Some(at_once) = at_once(TrackKind::Video, read) {
                    return Ok(at_once);
                }
                None
            }
            None => None,
        };
        let audio_dts = match self.audio.as_mut().map(|t| t.peek(ended)) {
            Some(TrackRead::Frame(dts)) => Some(dts),
            Some(read) => {
                if let Some(at_once) = at_once(TrackKind::Audio, read) {
                    return Ok(at_once);
                }
                None
            }
            None => None,
        };
        self.take_first(video_dts, audio_dts)
    }

    /// The packet of the track whose next frame (with the decode times
    /// `video` and `audio`) comes first in decode order; [`FeedRead::Wait`]
    /// when neither has one.
    fn take_first(
        &mut self,
        video: Option<i64>,
        audio: Option<i64>,
    ) -> Result<FeedRead, MediaError> {
        let kind = match (video, audio) {
            (Some(v), Some(a)) if a < v => TrackKind::Audio,
            (Some(_), _) => TrackKind::Video,
            (None, Some(_)) => TrackKind::Audio,
            (None, None) => return Ok(FeedRead::Wait),
        };
        let track = match kind {
            TrackKind::Video => self.video.as_mut(),
            TrackKind::Audio => self.audio.as_mut(),
        };
        let Some(frame) = track.and_then(TrackFeed::advance) else {
            return Ok(FeedRead::Wait);
        };
        let trim_to = (frame.trim_us > 0).then_some(frame.pts);
        Ok(FeedRead::Packet {
            kind,
            packet: Packet::from_frame(&frame)?,
            trim_to,
        })
    }

    /// Goes to `target` in each track (a seek).
    pub(crate) fn seek(&mut self, target: i64) {
        for track in [self.video.as_mut(), self.audio.as_mut()]
            .into_iter()
            .flatten()
        {
            track.seek(target);
        }
        self.video_waits = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mse::{AppendStep, ByteLease, NoLease, SourceBufferCore, TypeKinds};

    fn muxed() -> SourceBufferCore {
        let kinds = TypeKinds {
            video: true,
            audio: true,
        };
        let mut core = SourceBufferCore::new(kinds, Arc::new(NoLease) as Arc<dyn ByteLease>);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/media/mse");
        let mut names = vec!["av-init.mp4".to_owned()];
        names.extend((0..4).map(|i| format!("av-{i}.m4s")));
        for name in names {
            let bytes = std::fs::read(dir.join(name)).expect("the test streams");
            core.prepare_append(bytes.len(), 0).expect("fits");
            core.begin_append(bytes);
            while core.run(100_000) == AppendStep::More {}
        }
        core
    }

    /// The feed gives the frames of both tracks of a muxed buffer in
    /// decode-time order, each once, and then waits (the source did not
    /// end); after `endOfStream()` the end of each track. Prints the cost of
    /// a frame (the lookups, the copies, the packet with its bytes).
    #[test]
    fn the_feed_interleaves_by_decode_time() {
        let core = muxed();
        let source = FeedSource {
            video: Some(core.feed_handle()),
            audio: Some(core.feed_handle()),
        };
        let (video @ Some(_), audio @ Some(_)) = source.configs() else {
            panic!("the configurations");
        };
        let mut feed = Feed::new(&source, video, audio, 0);
        let started = std::time::Instant::now();
        let mut got = Vec::new();
        while let FeedRead::Packet { kind, packet, .. } = feed.read(false).expect("reads") {
            got.push((kind, packet.pts_us(), packet.size()));
        }
        let per_frame = started.elapsed() / u32::try_from(got.len()).unwrap_or(1);
        eprintln!("the feed: {per_frame:?} per frame ({} frames)", got.len());
        let videos = got.iter().filter(|g| g.0 == TrackKind::Video).count();
        assert_eq!((videos, got.len() - videos), (100, 189));
        assert!(feed.video_waits());
        assert!(matches!(
            feed.read(true),
            Ok(FeedRead::End(TrackKind::Video))
        ));
        assert!(matches!(
            feed.read(true),
            Ok(FeedRead::End(TrackKind::Audio))
        ));
        assert!(matches!(feed.read(true), Ok(FeedRead::Wait)));
        // A seek starts again at the GOP of the target: the video's key
        // frame at 2.08 s (its range starts with its segment, at 2.0 s)
        // comes first in decode order.
        feed.seek(2_500_000);
        let Ok(FeedRead::Packet { kind, packet, .. }) = feed.read(false) else {
            panic!("a packet");
        };
        assert_eq!((kind, packet.pts_us()), (TrackKind::Video, Some(2_080_000)));
    }

    use crate::mse::tests::build::{self, Sample, Traf};

    /// A video buffer with the init segment of the built streams.
    fn built() -> SourceBufferCore {
        let mut c = SourceBufferCore::new(
            TypeKinds {
                video: true,
                audio: false,
            },
            Arc::new(NoLease) as Arc<dyn ByteLease>,
        );
        append_bytes(&mut c, &build::init_video(90_000, 320, 240));
        c
    }

    fn append_bytes(core: &mut SourceBufferCore, bytes: &[u8]) {
        core.prepare_append(bytes.len(), 0).expect("fits");
        core.begin_append(bytes.to_vec());
        while core.run(100_000) == AppendStep::More {}
    }

    /// `n` frames of 40 ms from the frame `first`; the first of the whole
    /// stream is the key frame.
    fn frames(first: u64, n: u64) -> Vec<u8> {
        let samples = (first..first + n)
            .map(|i| Sample {
                duration: 3600,
                key: i == 0,
                cts: 0,
                size: 8,
            })
            .collect();
        build::segment(&[Traf {
            track: 1,
            tfdt: first * 3600,
            samples,
        }])
    }

    /// Reads packets until the feed waits; the presentation times. The
    /// `before` of each [`FeedRead::Replay`] goes to `replays`.
    fn read_with_replays(feed: &mut Feed, replays: &mut Vec<i64>) -> Vec<i64> {
        let mut got = Vec::new();
        loop {
            match feed.read(false) {
                Ok(FeedRead::Packet { packet, .. }) => {
                    got.push(packet.pts_us().expect("a time"));
                }
                Ok(FeedRead::Replay { before, .. }) => replays.push(before),
                _ => return got,
            }
        }
    }

    /// Reads packets until the feed waits; the presentation times.
    fn read_all(feed: &mut Feed) -> Vec<i64> {
        read_with_replays(feed, &mut Vec::new())
    }

    fn video_feed(core: &SourceBufferCore) -> Feed {
        let source = FeedSource {
            video: Some(core.feed_handle()),
            audio: None,
        };
        let (video @ Some(_), _) = source.configs() else {
            panic!("the configuration");
        };
        Feed::new(&source, video, None, 0)
    }

    /// A GOP that grows after the feed copied it (a task that ended in the
    /// middle of the GOP, or a second `moof` of the same GOP) is fed
    /// whole: the feed looks at the live GOP again after the frame it gave
    /// out last (review of step 3b1, finding 1).
    #[test]
    fn the_feed_follows_a_gop_that_grows() {
        // A task of ten frames, the feed reads, the rest of the append runs.
        let mut c = built();
        let bytes = frames(0, 25);
        c.prepare_append(bytes.len(), 0).expect("fits");
        c.begin_append(bytes);
        assert_eq!(c.run(10), AppendStep::More);
        let mut feed = video_feed(&c);
        let mut got = read_all(&mut feed);
        assert_eq!(got.len(), 10);
        while c.run(10) == AppendStep::More {}
        got.extend(read_all(&mut feed));
        let expected: Vec<i64> = (0..25).map(|i| i * 40_000).collect();
        assert_eq!(got, expected);
        // Two appends (two `moof`s) of one GOP.
        let mut c = built();
        append_bytes(&mut c, &frames(0, 5));
        let mut feed = video_feed(&c);
        let mut got = read_all(&mut feed);
        assert_eq!(got.len(), 5);
        append_bytes(&mut c, &frames(5, 4));
        got.extend(read_all(&mut feed));
        let expected: Vec<i64> = (0..9).map(|i| i * 40_000).collect();
        assert_eq!(got, expected);
    }

    /// `n` frames of 40 ms from the frame `first`, which is a key frame (a
    /// GOP of its own).
    fn gop(first: u64, n: u64) -> Vec<u8> {
        let samples = (first..first + n)
            .map(|i| Sample {
                duration: 3600,
                key: i == first,
                cts: 0,
                size: 8,
            })
            .collect();
        build::segment(&[Traf {
            track: 1,
            tfdt: first * 3600,
            samples,
        }])
    }

    /// A removal cuts the next GOP before the feed copies it, the feed plays
    /// the cut GOP to its end, and an append then replaces that GOP with a
    /// GOP that starts at the same time (hls.js's switch to another
    /// rendition: the quality menu of videojs.org, measured in real time at
    /// the 2160p choice): the feed goes on in the new GOP from its random
    /// access point and does not wait for data that is already there.
    #[test]
    fn a_gop_that_replaces_the_cut_gop_the_feed_was_in_plays() {
        let mut c = built();
        append_bytes(&mut c, &gop(0, 25));
        append_bytes(&mut c, &gop(25, 25));
        // The second GOP loses its end before the feed copies it.
        c.remove(1_500_000, 2_000_000, None);
        let mut feed = video_feed(&c);
        let mut replays = Vec::new();
        let got = read_with_replays(&mut feed, &mut replays);
        assert_eq!(got.len(), 25 + 13);
        assert_eq!(replays, Vec::<i64>::new());
        // The replacement: the same start, the whole GOP. The decoder needs
        // all its frames; the one restart tells the pipeline that the 13
        // frames before the end of the old GOP (1.52 s) are not to be shown
        // again.
        append_bytes(&mut c, &gop(25, 25));
        let got = read_with_replays(&mut feed, &mut replays);
        let expected: Vec<i64> = (25..50).map(|i| i * 40_000).collect();
        assert_eq!(got, expected);
        assert_eq!(replays, [1_520_000]);
        // Nothing follows: the feed waits and does not repeat the GOP.
        assert_eq!(read_with_replays(&mut feed, &mut replays).len(), 0);
        assert_eq!(replays.len(), 1);
    }

    /// A buffer with the init segment of the built audio stream.
    fn built_audio() -> SourceBufferCore {
        let mut c = SourceBufferCore::new(
            TypeKinds {
                video: false,
                audio: true,
            },
            Arc::new(NoLease) as Arc<dyn ByteLease>,
        );
        append_bytes(&mut c, &build::init_audio());
        c
    }

    /// `n` audio frames of 1024 samples (21 333 us at 48 kHz), each a GOP of
    /// its own, from the sample `first`.
    fn audio_frames(first: u64, n: u64) -> Vec<u8> {
        let samples = (0..n)
            .map(|_| Sample {
                duration: 1024,
                key: true,
                cts: 0,
                size: 8,
            })
            .collect();
        build::segment(&[Traf {
            track: 1,
            tfdt: first,
            samples,
        }])
    }

    fn audio_feed(core: &SourceBufferCore) -> Feed {
        let source = FeedSource {
            video: None,
            audio: Some(core.feed_handle()),
        };
        let (_, audio @ Some(_)) = source.configs() else {
            panic!("the configuration");
        };
        Feed::new(&source, None, audio, 0)
    }

    /// Reads packets until the feed waits; the part of the timeline each one
    /// plays: its start (after the trim) and its end, and its original time.
    fn read_audio(feed: &mut Feed) -> Vec<(i64, i64, i64)> {
        let mut got = Vec::new();
        while let Ok(FeedRead::Packet {
            packet, trim_to, ..
        }) = feed.read(false)
        {
            let pts = packet.pts_us().expect("a time");
            let end = pts + packet.duration_us().expect("a duration");
            got.push((trim_to.unwrap_or(pts), end, pts));
        }
        got
    }

    /// The samples of frame `i` start at this sample number in a stream
    /// without a shift; `us` converts it.
    fn samples_to_us(samples: u64) -> i64 {
        i64::try_from(samples * 1_000_000 / 48_000).expect("fits")
    }

    /// Each packet starts where the one before ends (the times are rounded
    /// to microseconds): nothing plays twice, and no gap opens.
    fn assert_continuous(got: &[(i64, i64, i64)]) {
        for w in got.windows(2) {
            let gap = w[1].0 - w[0].1;
            assert!((-2..=2).contains(&gap), "gap {gap} us: {w:?}");
        }
    }

    /// After a removal of the last audio frame and an append whose frames
    /// have another alignment (a shift of the samples, or a
    /// `timestampOffset`), the frame that starts before the end of what the
    /// feed gave out and ends after it is trimmed to start at that end: its
    /// time plays once (review of step 3c, finding 1).
    #[test]
    fn audio_after_a_restart_plays_each_time_once() {
        for by_offset in [false, true] {
            let mut c = built_audio();
            append_bytes(&mut c, &audio_frames(0, 10));
            let mut feed = audio_feed(&c);
            let mut got = read_audio(&mut feed);
            assert_eq!(got.len(), 10);
            assert_continuous(&got);
            // The last frame goes; its replacement starts 300 samples (6.25
            // ms, 0.29 of a frame) after the old one: it straddles the end
            // of the frame that was given out by 0.71 of a frame.
            let last = got[9].2;
            let end = got[9].1;
            c.remove(last, i64::MAX / 2, None);
            // Only the replacement of that frame is there: the feed restarts
            // in it (a later frame would be the next GOP, and the feed
            // would go on there, over a gap of less than a frame).
            let shift = if by_offset {
                assert!(c.set_timestamp_offset(samples_to_us(300)));
                0
            } else {
                300
            };
            append_bytes(&mut c, &audio_frames(9 * 1024 + shift, 1));
            let mut more = read_audio(&mut feed);
            assert_eq!(more.len(), 1, "{more:?}");
            append_bytes(&mut c, &audio_frames(10 * 1024 + shift, 5));
            more.extend(read_audio(&mut feed));
            assert_eq!(more.len(), 6, "{more:?}");
            // The first one is trimmed to start at the end; no time before
            // it comes out again.
            assert_eq!(more[0].0, end, "by_offset {by_offset}");
            assert!(more[0].2 < end);
            got.extend(more);
            assert_continuous(&got);
            // Nothing more, also after another look.
            assert_eq!(read_audio(&mut feed).len(), 0);
        }
    }

    /// A loop of removals and appends at the feed's position (a rendition
    /// switch again and again): the frames given out are bounded (each
    /// append's frames once), and no time comes out twice.
    #[test]
    fn a_loop_of_restarts_gives_out_each_time_once() {
        let mut c = built_audio();
        append_bytes(&mut c, &audio_frames(0, 10));
        let mut feed = audio_feed(&c);
        let mut got = read_audio(&mut feed);
        assert_eq!(got.len(), 10);
        let rounds: u64 = 40;
        for round in 0..rounds {
            let last = got.last().expect("a frame").2;
            c.remove(last, i64::MAX / 2, None);
            // 100 to 450 samples after the old frame's start: a straddle of
            // more than half a frame, so the feed restarts there.
            let shift = 100 + (round * 53) % 350;
            let first = u64::try_from(last).expect("positive") * 48_000 / 1_000_000 + shift;
            append_bytes(&mut c, &audio_frames(first, 1));
            let mut more = read_audio(&mut feed);
            append_bytes(&mut c, &audio_frames(first + 1024, 2));
            more.extend(read_audio(&mut feed));
            assert_eq!(more.len(), 3, "round {round}: {more:?}");
            got.extend(more);
        }
        assert_eq!(got.len(), 10 + 3 * usize::try_from(rounds).expect("small"));
        assert!(got.iter().all(|g| g.0 < g.1));
        assert_continuous(&got);
    }

    /// A video track that restarts tells the pipeline once, before the first
    /// packet of the restart; the frames before the end still come out (the
    /// decoder needs them). A loop of removals and appends of a GOP that
    /// grows by a frame each time: one marker per restart, at the end of the
    /// frames given out before, and the packets bounded.
    #[test]
    fn a_video_restart_is_announced_once() {
        let mut c = built();
        append_bytes(&mut c, &gop(0, 25));
        let mut feed = video_feed(&c);
        let mut replays = Vec::new();
        let first = read_with_replays(&mut feed, &mut replays);
        assert_eq!((first.len(), replays.len()), (25, 0));
        let rounds: i64 = 20;
        let mut packets = 25;
        for round in 0..rounds {
            let frames = 25 + round;
            // The last frame goes; the GOP comes again with one more.
            c.remove((frames - 1) * 40_000, i64::MAX / 2, None);
            append_bytes(
                &mut c,
                &gop(0, u64::try_from(frames + 1).expect("positive")),
            );
            let got = read_with_replays(&mut feed, &mut replays);
            assert_eq!(got.len(), usize::try_from(frames + 1).expect("positive"));
            assert_eq!(replays.len(), usize::try_from(round + 1).expect("positive"));
            assert_eq!(replays.last(), Some(&(frames * 40_000)));
            packets += got.len();
        }
        // Bounded: each restart gives out the GOP once.
        assert_eq!(
            packets,
            25 + (0..rounds).map(|r| 26 + r).sum::<i64>() as usize
        );
    }

    /// A GOP of more than `SNAPSHOT_FRAMES` frames is copied in parts; a
    /// removal that cuts the GOP between two parts neither repeats nor
    /// skips a frame (the parts are found by `seq`, not by index).
    #[test]
    fn a_cut_between_the_parts_of_a_large_gop() {
        let mut c = built();
        append_bytes(&mut c, &frames(0, 5_000));
        let mut feed = video_feed(&c);
        // The first read copies the first part.
        let Ok(FeedRead::Packet { packet, .. }) = feed.read(false) else {
            panic!("a packet");
        };
        let mut got = vec![packet.pts_us().expect("a time")];
        // The frames from 4500 on go (a cut of the GOP's end).
        c.remove(4_500 * 40_000, 5_000 * 40_000, None);
        got.extend(read_all(&mut feed));
        let expected: Vec<i64> = (0..4_500).map(|i| i * 40_000).collect();
        assert_eq!(got.len(), expected.len());
        assert_eq!(got, expected);
    }
}
