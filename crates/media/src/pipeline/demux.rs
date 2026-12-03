//! The demux thread of a pipeline (ADR 0047 section 6): opens the byte
//! source and the demuxer, reads packets, decodes and resamples the audio
//! into the sample ring, sends the video packets to the video thread, and
//! runs the seeks. It starts the video thread after the open and joins it
//! before it ends; its place among the open pipelines is given back when
//! both have ended.
//!
//! The demuxer gives the packets in file order. While the ring is full, the
//! audio packets wait in a bounded backlog and the thread reads on, so that
//! the video packets behind them reach the video thread (a file whose audio
//! lies far ahead of its video in the file); the backlog is decoded as the
//! output frees room in the ring. Without a video track the backlog holds 2 s
//! of packets at most and the thread then waits for room in the ring (M16
//! step 2a): a read that waits for a live stream's next block must not find
//! the ring empty with the audio in the backlog.
//!
//! The input of a media source is the packet feed (`feed.rs`, ADR 0048
//! section 6) instead of a demuxer: `DemuxWorker::step_feed` takes its
//! packets, the end of a track (the decoder drains), a track that has data
//! again after its end (the decoder is flushed), a new configuration (M15
//! step 3b2: a decoder for it replaces the track's decoder after a drain,
//! `DemuxWorker::switch_config`), or waits for the page
//! (`DemuxWait::Feed`).

use std::io;
use std::sync::{Arc, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::backlog::{AUDIO_ONLY_BACKLOG_US, AudioBacklog, AudioItem};
use super::opener::InputSpec;
use super::rate::RateWindow;
use super::shared::{
    Counters, DemuxWait, FrameShare, Progress, RING_FRAMES, SeekCmd, Shared, State, ThreadEvent,
    VideoItem,
};
use super::slots::{FrameWake, Reserve, RunPlace, Slot};
use super::video;
use crate::decode::{
    AudioChunk, AudioDecoder, Demux, Input, Packet, Receive, VideoDecoder, mse_info,
};
use crate::feed::{Feed, FeedRead, FeedSource};
use crate::mse::{TrackConfig, TrackKind};
use crate::origin::{Timeline, timeline};
use crate::ring::{RingBase, SampleRing, frames_to_us, us_to_frames};
use crate::seek::seek_demux;
use crate::source::PROBE_MIN_BYTES;
use crate::{ByteSource, MediaError, MediaInfo, Notify, OUTPUT_CHANNELS, OUTPUT_RATE, ReadyProbe};

/// The debug log of the levels (`log_levels`) comes at most this often.
const LEVELS_INTERVAL: Duration = Duration::from_secs(1);
/// A read of the demuxer that waits this long for data is logged (debug).
const READ_WAIT_LOG: Duration = Duration::from_millis(100);
/// How often the thread looks at the byte source while it waits for room in
/// the ring with the source not ready ([`DemuxWorker::decode_while_input_is_late`]):
/// the network does not wake it. The first wait; each later wait of the same
/// call doubles, up to [`INPUT_POLL_MAX`]. Room in the ring wakes the thread
/// at once (or by the external consumer's timed wait), so a playing element
/// does not wait for the look.
const INPUT_POLL: Duration = Duration::from_millis(25);

/// The longest wait of [`DemuxWorker::decode_while_input_is_late`].
const INPUT_POLL_MAX: Duration = Duration::from_millis(200);

/// A gap or overlap of the audio timestamps up to this size is filled with
/// silence or cut; a larger one starts a new timeline base (a broken file).
const AUDIO_MAX_GAP_US: i64 = 10_000_000;
/// Timestamp jitter that is not a gap (WebM times blocks in milliseconds).
const AUDIO_JITTER_US: i64 = 1_000;

/// How a step of the thread ended.
enum Flow {
    /// Go on.
    Continue,
    /// A command came (a seek) or the run ended: go back to the main loop.
    Interrupted,
}

/// How far [`DemuxWorker::pump_audio`] goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pump {
    /// Writes what fits in the ring now.
    Free,
    /// Also waits for room in the ring while the backlog is at its bound.
    Bounded,
    /// Waits for room until the decoder has drained (the end of the data).
    All,
}

/// The result of one write into the ring.
enum Write {
    /// Samples were written (or nothing was left).
    Progress,
    /// The ring is full.
    Full,
    Interrupted,
}

/// Samples of a decoded chunk that wait for room in the ring.
struct Rest {
    /// Silence before the samples (a gap in the times).
    silence: u64,
    samples: Vec<f32>,
    /// The next sample value to write.
    at: usize,
}

/// Spawns the demux thread of `run`, which holds `slot` (with its video
/// thread) until it ends. On failure the slot is given back and the run
/// fails.
pub(crate) fn spawn(shared: &Arc<Shared>, run: u64, slot: Slot) {
    let place = RunPlace::new(slot);
    {
        let mut st = shared.lock();
        if st.run == run {
            st.place = Some((run, Arc::clone(&place)));
        } else {
            // The run ended before its thread started.
            place.end(shared.stall_limit);
        }
    }
    let thread_shared = Arc::clone(shared);
    let guard = place.enter();
    let started = thread::Builder::new()
        .name("swb-media-demux".to_owned())
        .spawn(move || {
            let panic = PanicGuard {
                shared: Arc::clone(&thread_shared),
                run,
            };
            main(&thread_shared, run, &place);
            drop(panic);
            // The thread ends before its place goes to the next pipeline.
            drop(guard);
        });
    if let Err(e) = started {
        shared.fail(
            run,
            MediaError::Decode(format!("cannot start the demux thread: {e}")),
        );
    }
}

/// Reports a panic of a pipeline thread as an error of its run.
pub(crate) struct PanicGuard {
    pub(crate) shared: Arc<Shared>,
    pub(crate) run: u64,
}

impl Drop for PanicGuard {
    fn drop(&mut self) {
        if thread::panicking() {
            self.shared.fail(
                self.run,
                MediaError::Decode("internal error in the media pipeline".to_owned()),
            );
        }
    }
}

fn main(shared: &Arc<Shared>, run: u64, place: &Arc<RunPlace>) {
    if shared.lock().run != run {
        return;
    }
    let mut worker = match DemuxWorker::open(shared, run, place) {
        Ok(w) => w,
        Err(e) => {
            shared.fail(run, e);
            return;
        }
    };
    if let Err(e) = worker.run() {
        let at = worker.failure_position();
        shared.fail_at(run, e, at);
    }
    // Dropping the worker ends and joins the video thread.
}

/// Reserves the frames of the run in the frame budget of the slots (M14
/// feature 10a, `slots.rs`) and sets the frame cap and the pool's limit for
/// a video of `size` (coded) pixels: the queue that its bounds want (2 to 6
/// frames within 96 MiB) and [`EXTRA_PIXMAPS`], or a shorter queue when the
/// budget is short, never below [`MIN_FRAMES`]. When even that does not fit,
/// the thread waits (the pipeline waits as for a place, without pending
/// work) until the bytes come or the run ends.
fn reserve_frames(
    shared: &Arc<Shared>,
    run: u64,
    place: &Arc<RunPlace>,
    size: (u32, u32),
) -> Result<(), MediaError> {
    let share = FrameShare::of(size.0, size.1);
    let weak = Arc::downgrade(shared);
    let wake: FrameWake = Box::new(move || {
        if let Some(shared) = weak.upgrade() {
            let mut st = shared.lock();
            if st.run == run {
                st.frame_wait = false;
            }
            drop(st);
            shared.demux_cv.notify_all();
        }
    });
    let closed = || MediaError::Source("the pipeline closed".to_owned());
    let mut st = shared.lock();
    if st.run != run {
        return Err(closed());
    }
    // Under the pipeline's lock: an owner never sees the wait flag of a
    // reservation that is granted at once.
    let answer = place.reserve_frames(
        shared.id,
        share.min(),
        share.want(),
        Arc::clone(&shared.notify),
        wake,
    );
    let granted = if let Reserve::Granted(bytes) = answer {
        bytes
    } else if answer == Reserve::Refused {
        return Err(over_budget(size));
    } else {
        st.frame_wait = true;
        // The run waits as for a place: the no-progress limit does not
        // apply (the owner may have seen pending work and armed it before
        // the wait began), and the owner learns that it has no pending work
        // now (review of 10a).
        st.watch.needs_data = false;
        st.watch.lost = None;
        drop(st);
        (shared.notify)();
        st = shared.lock();
        loop {
            if st.run != run {
                return Err(closed());
            }
            if let Some(bytes) = place.take_frame_grant() {
                st.frame_wait = false;
                break bytes;
            }
            st = shared
                .demux_cv
                .wait(st)
                .unwrap_or_else(PoisonError::into_inner);
        }
    };
    apply_share(shared, &mut st, share, granted);
    Ok(())
}

/// Sets the frame cap, the reserved frame size and the pool's limit of a
/// run that holds `granted` bytes for frames of `share` (under the
/// pipeline's lock).
pub(crate) fn apply_share(shared: &Shared, st: &mut State, share: FrameShare, granted: u64) {
    st.frame_cap = share.cap(granted);
    st.frame_size = share.frame;
    shared.pool.set_limit(granted);
}

/// The error of a run whose frames of `size` do not fit in the frame
/// budget.
pub(crate) fn over_budget(size: (u32, u32)) -> MediaError {
    let (w, h) = size;
    log::warn!("media pipeline: frames of {w} x {h} pixels do not fit in the frame budget");
    MediaError::Decode(format!(
        "frames of {w} x {h} pixels do not fit in the frame budget"
    ))
}

/// The demux thread's state.
struct DemuxWorker {
    shared: Arc<Shared>,
    run: u64,
    input: Input,
    audio: Option<AudioDecoder>,
    video_stream: Option<usize>,
    audio_stream: Option<usize>,
    video_thread: Option<JoinHandle<()>>,
    /// The sample ring of this run (with an audio track).
    ring: Option<Arc<SampleRing>>,
    timeline: Timeline,
    /// `timeline.offset_us` as the stream's own start time gives it; the
    /// timeline's offset is this less `origin_us`.
    base_offset_us: i64,
    /// The media time of the first byte of the byte source of this run (M16
    /// step 3b1): 0, or, when the source began at the first byte that the
    /// stream's cache kept, the time of that byte. The demuxer's own times
    /// start at 0 there.
    origin_us: i64,
    seekable: bool,
    /// Packets were read since the demuxer opened (a stream that cannot
    /// seek then reopens for a seek).
    read_any: bool,
    /// The end of the container was read.
    eof: bool,
    /// The current buffered range: its start and end (media time).
    range: Option<(i64, i64)>,
    /// The packets of the last seconds (the rate of a stream,
    /// `Pipeline::input_rate`).
    rate: RateWindow,
    /// Audio packets read while the ring was full, and the new
    /// configurations of a media source between them; the bytes of the
    /// packets.
    backlog: AudioBacklog,
    /// The configuration whose decoder replaces the audio decoder when its
    /// drain ends.
    audio_next: Option<Arc<TrackConfig>>,
    /// Decoded samples that wait for room in the ring.
    rest: Option<Rest>,
    /// The audio track's data ended: its decoder drains once the backlog
    /// is decoded.
    audio_eof: bool,
    /// The audio decoder got the end of the stream.
    audio_finishing: bool,
    /// The audio decoder drained (until the next seek).
    audio_done: bool,
    /// When the levels were last logged (debug log).
    last_levels: Instant,
    /// Tells whether the byte source gives bytes without waiting
    /// ([`ByteSource::ready_probe`]); `None` for a source that never waits
    /// and for a packet feed.
    ready: Option<ReadyProbe>,
}

/// Is `run` still the current run (and no seek waiting)?
fn interrupted(st: &State, run: u64) -> bool {
    st.run != run || st.seek.is_some()
}

impl DemuxWorker {
    /// Opens the source, the demuxer and the decoders; reports the
    /// metadata at the first open; starts the video thread.
    fn open(
        shared: &Arc<Shared>,
        run: u64,
        place: &Arc<RunPlace>,
    ) -> Result<DemuxWorker, MediaError> {
        let Opened {
            input,
            info,
            tl,
            video_decoder,
            audio,
            ready,
            start,
        } = open_input(shared, run)?;
        let video_stream = video_decoder.as_ref().map(VideoDecoder::stream);
        let audio_stream = audio.as_ref().map(AudioDecoder::stream);
        let ring = audio_stream.map(|_| Arc::new(SampleRing::new(RING_FRAMES)));
        // Before the metadata goes to the owner: a pipeline that waits for
        // its frame bytes then looks like one that waits for a place (no
        // metadata at the first open, no pending work).
        if video_decoder.is_some()
            && let Some(v) = &info.video
        {
            reserve_frames(shared, run, place, v.coded_size)?;
        }
        let (epoch, max_packet_bytes, stale) = {
            let mut st = shared.lock();
            if st.run != run {
                return Err(MediaError::Source("the pipeline closed".to_owned()));
            }
            st.video_on = video_stream.is_some();
            st.audio_on = audio_stream.is_some();
            if let Some(r) = &ring {
                r.set_gain(st.gain);
            }
            st.ring.clone_from(&ring);
            // The data from here on belongs to the current epoch; a seek
            // that is waiting starts the next one.
            let epoch = st.epoch;
            st.demux_epoch = epoch;
            st.ring_base = None;
            st.audio_end_us = None;
            // Dropped after the lock (a queued decoder joins threads).
            let stale = st.packets.clear();
            st.video_switching = false;
            let max_packet_bytes = st.max_packet_bytes;
            if st.info.is_none() {
                st.info = Some((info.clone(), tl));
                st.events
                    .push_back(ThreadEvent::Opened(Box::new((info.clone(), tl))));
                drop(st);
                (shared.notify)();
            }
            (epoch, max_packet_bytes, stale)
        };
        drop(stale);
        shared.progressed();
        let video_thread = match video_decoder {
            Some(decoder) => Some(video::spawn(
                shared,
                run,
                place.enter(),
                decoder,
                epoch,
                tl.offset_us,
                info.video.as_ref().and_then(|v| v.frame_rate),
            )?),
            None => None,
        };
        let mut worker = DemuxWorker {
            shared: Arc::clone(shared),
            run,
            input,
            audio,
            video_stream,
            audio_stream,
            video_thread,
            ring,
            timeline: tl,
            base_offset_us: tl.offset_us,
            origin_us: 0,
            seekable: info.seekable,
            read_any: false,
            eof: false,
            range: None,
            rate: RateWindow::default(),
            // Without video the thread waits for room in the ring when the
            // backlog holds 2 s of packets (M16 step 2a); with video the
            // audio can lie far ahead of the video in the file.
            backlog: AudioBacklog::new(
                (max_packet_bytes / 4).max(1),
                video_stream.is_none().then_some(AUDIO_ONLY_BACKLOG_US),
            ),
            audio_next: None,
            rest: None,
            audio_eof: false,
            audio_finishing: false,
            audio_done: false,
            last_levels: Instant::now(),
            ready,
        };
        // A source that began after the start of the stream (a pipeline that
        // opens again after its cache evicted the first bytes of a live audio
        // stream): its times start at the time of its first byte.
        if start > 0 && worker.video_stream.is_none() {
            worker.set_origin(start);
        }
        Ok(worker)
    }

    /// The media time of the first byte of the source that the demuxer
    /// reads is the time of byte `start` of the stream (0: the stream's
    /// start). The time comes from the average rate of the packets read so
    /// far ([`State::time_of_byte`]); without enough of them the origin is 0.
    fn set_origin(&mut self, start: u64) {
        let origin = self.shared.lock().time_of_byte(start).unwrap_or(0);
        self.origin_us = origin;
        self.timeline.offset_us = self.base_offset_us.saturating_sub(origin);
    }

    /// Where a failure of this thread lies in media time: the end of the
    /// audio that it decoded (the demux thread decodes the audio in order,
    /// so the time depends on the data, not on the speed of the threads);
    /// `None` without audio.
    fn failure_position(&self) -> Option<i64> {
        let st = self.shared.lock();
        self.audio_stream?;
        if st.demux_epoch == st.epoch {
            st.audio_end_us
        } else {
            None
        }
    }

    /// The main loop: commands, then packets.
    fn run(&mut self) -> Result<(), MediaError> {
        loop {
            let cmd = {
                let mut st = self.shared.lock();
                if st.run != self.run {
                    return Ok(());
                }
                if st.seek.is_none() && self.eof {
                    // Everything is read: wait for a seek or the end of the
                    // run.
                    while st.run == self.run && st.seek.is_none() {
                        st = self.shared.wait_demux(st, self.run, DemuxWait::Idle);
                    }
                    continue;
                }
                st.seek.take()
            };
            if let Some(cmd) = cmd {
                self.seek(cmd)?;
                continue;
            }
            self.step()?;
        }
    }

    /// Writes the audio that fits in the ring, then reads and handles one
    /// packet.
    fn step(&mut self) -> Result<(), MediaError> {
        self.log_levels();
        if let Flow::Interrupted = self.pump_audio(Pump::Free)? {
            return Ok(());
        }
        if let Flow::Interrupted = self.decode_while_input_is_late()? {
            return Ok(());
        }
        let read_started = Instant::now();
        let read = match &mut self.input {
            Input::Demux(demux) => {
                Counters::add(&self.shared.counters.packet_reads);
                demux.read()
            }
            Input::Feed(_) => return self.step_feed(),
        };
        self.log_read_wait(read_started);
        let packet = match read {
            Ok(p) => p,
            Err(e) => {
                if self.shared.lock().run != self.run {
                    // Cancelled: the run ended.
                    return Ok(());
                }
                return Err(e);
            }
        };
        let Some(packet) = packet else {
            return self.end_of_stream();
        };
        self.shared.progressed();
        self.read_any = true;
        let stream = packet.stream();
        if Some(stream) == self.video_stream {
            self.add_buffered(&packet);
            self.push_video(VideoItem::Packet(packet))?;
        } else if Some(stream) == self.audio_stream {
            self.add_buffered(&packet);
            self.queue_audio(packet, None)?;
        }
        Ok(())
    }

    /// Before a read of the demuxer: while the byte source would make the
    /// read wait for the network, decodes the audio backlog into the ring as
    /// the ring has room, and waits for room (a short timed wait) instead of
    /// blocking in the read, until bytes arrive (M16 step 2e). A read that
    /// blocks with up to 2 s of packets in the backlog leaves the ring to run
    /// dry while the audio is there: at a pause of the network `waiting`
    /// came about 2 s before Chromium's. When nothing waits for the ring
    /// (the backlog is empty, or the ring has room and the decoder gives no
    /// more), the thread reads: it has nothing else to do.
    ///
    /// FFmpeg may still block inside one read of the demuxer, when the packet
    /// needs more bytes than are in its buffer and the source has (the probe
    /// asks for [`PROBE_MIN_BYTES`] bytes: a packet larger than that, or one that
    /// straddles the end of the bytes that have arrived while the ring is
    /// not full); `PipelineStats::mid_packet_blocks` counts it. FFmpeg's
    /// buffer (64 KiB) may hold packets that the thread has not read: it
    /// reads them when the ring has room, whether the source is ready or not.
    fn decode_while_input_is_late(&mut self) -> Result<Flow, MediaError> {
        let Some(ready) = self.ready.clone() else {
            return Ok(Flow::Continue);
        };
        let shared = Arc::clone(&self.shared);
        let mut poll = INPUT_POLL;
        loop {
            if ready() {
                shared.progress.packet_read_begins(true);
                return Ok(Flow::Continue);
            }
            shared.progress.packet_read_begins(false);
            if !self.audio_pending() {
                return Ok(Flow::Continue);
            }
            if let Flow::Interrupted = self.pump_audio(Pump::Free)? {
                return Ok(Flow::Interrupted);
            }
            let st = shared.lock();
            if interrupted(&st, self.run) {
                return Ok(Flow::Interrupted);
            }
            if !(self.audio_pending() && st.ring_full()) {
                // Everything that could be decoded is in the ring (or the
                // decoder has nothing to give): the read may wait now.
                return Ok(Flow::Continue);
            }
            // The ring is full and audio waits: room or bytes end the wait.
            // A paused element on a silent network keeps the thread here:
            // the looks come less often the longer it lasts.
            drop(shared.wait_demux_for(st, self.run, DemuxWait::Ring, Some(poll)));
            poll = (poll * 2).min(INPUT_POLL_MAX);
        }
    }

    /// The audio of the ring in milliseconds (for the debug log).
    fn ring_ms(&self) -> u64 {
        self.ring
            .as_ref()
            .map_or(0, |r| r.available() * 1000 / u64::from(OUTPUT_RATE))
    }

    /// Debug log of the levels at most once a second (M16 step 1a, so that a
    /// live stream's stutter is visible): the audio in the ring, the packets
    /// in the backlog, and where the decoded audio ends.
    fn log_levels(&mut self) {
        if self.last_levels.elapsed() < LEVELS_INTERVAL {
            return;
        }
        self.last_levels = Instant::now();
        if !log::log_enabled!(log::Level::Debug) || self.audio_stream.is_none() {
            return;
        }
        let audio_end = self.shared.lock().audio_end_us;
        log::debug!(
            "media levels: ring {} ms, backlog {} packets {} B {} ms, decoded to {:?} us, \
             packet reads {}, blocked inside a packet {}",
            self.ring_ms(),
            self.backlog.len(),
            self.backlog.bytes(),
            self.backlog.media_us() / 1000,
            audio_end,
            self.shared
                .counters
                .packet_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            self.shared.progress.mid_packet_blocks(),
        );
    }

    /// Debug log of a read of the demuxer that waited for data (M16 step 1a):
    /// while the thread waits, nothing refills the ring.
    fn log_read_wait(&self, started: Instant) {
        let waited = started.elapsed();
        if waited >= READ_WAIT_LOG && log::log_enabled!(log::Level::Debug) {
            log::debug!(
                "media pipeline: the demuxer waited {} ms for data (ring {} ms, backlog {} packets {} B)",
                waited.as_millis(),
                self.ring_ms(),
                self.backlog.len(),
                self.backlog.bytes(),
            );
        }
    }

    /// Queues an audio packet for its decoder and decodes what fits.
    fn queue_audio(&mut self, packet: Packet, trim_to: Option<i64>) -> Result<(), MediaError> {
        self.backlog.push_packet(packet, trim_to);
        self.pump_audio(Pump::Bounded)?;
        Ok(())
    }

    /// A new configuration of the feed's track `kind` (ADR 0048 section 6).
    /// Video: once the video thread has ended the last switch, a decoder of
    /// `config` (its threads for its size) goes into the packet queue; the
    /// video thread drains the old one and takes it. Audio: the
    /// configuration goes into the audio backlog, after the packets of the
    /// old one. A decoder that FFmpeg refuses fails the run (code 3, as at
    /// the open). Then the feed gives the frames of `config`.
    fn switch_config(
        &mut self,
        kind: TrackKind,
        config: Arc<TrackConfig>,
    ) -> Result<(), MediaError> {
        match kind {
            TrackKind::Video if self.video_stream.is_some() => {
                if let Flow::Interrupted = self.wait_video_switch()? {
                    // A seek or the end of the run: the feed gives the
                    // configuration again if it still needs it.
                    return Ok(());
                }
                let decoder = VideoDecoder::from_config(&config)?;
                let mut st = self.shared.lock();
                if st.run != self.run {
                    return Ok(());
                }
                st.video_switching = true;
                // Notifies the video thread (`PacketQueue`).
                st.packets.push(VideoItem::Decoder(Box::new(decoder)));
                drop(st);
                Counters::add(&self.shared.counters.decoder_switches);
            }
            TrackKind::Audio if self.audio_stream.is_some() => {
                self.backlog.push_config(config);
                self.pump_audio(Pump::Bounded)?;
            }
            _ => {}
        }
        if let Input::Feed(feed) = &mut self.input {
            feed.config_applied(kind);
        }
        Ok(())
    }

    /// Waits until the video thread has replaced its decoder by the one of
    /// the last switch (so at most two decoders of the track are alive: the
    /// one that drains and the next). While it waits, audio that waits for
    /// room in the ring is written when the ring has room.
    fn wait_video_switch(&mut self) -> Result<Flow, MediaError> {
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) {
                return Ok(Flow::Interrupted);
            }
            if !st.video_switching {
                return Ok(Flow::Continue);
            }
            let audio_pending = self.audio_pending();
            if audio_pending && !st.ring_full() {
                drop(st);
                if let Flow::Interrupted = self.pump_audio(Pump::Free)? {
                    return Ok(Flow::Interrupted);
                }
                st = shared.lock();
                continue;
            }
            st = shared.wait_demux(st, self.run, DemuxWait::Switch { audio_pending });
        }
    }

    /// The audio that waits for the decoder goes (a seek), or the decoder is
    /// flushed (a reopen): a new configuration among it, or one whose drain
    /// runs, replaces the decoder now, as the feed has applied it.
    /// `with_backlog`: the backlog goes too (a seek).
    fn settle_audio_config(&mut self, with_backlog: bool) -> Result<(), MediaError> {
        let queued = if with_backlog {
            self.backlog.newest_config()
        } else {
            None
        };
        let Some(config) = queued.or_else(|| self.audio_next.take()) else {
            return Ok(());
        };
        // `take()` did not run when `queued` had a configuration: the one
        // that waits for the drain is older, and the backlog's newest
        // replaces it.
        self.audio_next = None;
        self.replace_audio_decoder(&config)
    }

    /// A decoder of `config` replaces the audio decoder (which ends here).
    fn replace_audio_decoder(&mut self, config: &TrackConfig) -> Result<(), MediaError> {
        let Some(audio) = &mut self.audio else {
            return Ok(());
        };
        let mut next = AudioDecoder::from_config(config)?;
        audio.hand_over(&mut next);
        *audio = next;
        Counters::add(&self.shared.counters.decoder_switches);
        Ok(())
    }

    /// One step of the packet feed of a media source (ADR 0048 section 6):
    /// a packet, the end of a track (its decoder drains), a track that has
    /// data again after its end (its decoder is flushed), or a wait for the
    /// page.
    fn step_feed(&mut self) -> Result<(), MediaError> {
        let (seen, ended) = {
            let st = self.shared.lock();
            (st.feed_changes, st.feed_ended)
        };
        let Input::Feed(feed) = &mut self.input else {
            return Ok(());
        };
        let read = feed.read(ended)?;
        let video_waits = feed.video_waits();
        {
            let mut st = self.shared.lock();
            if st.run == self.run {
                st.feed_video_waits = video_waits;
            }
        }
        match read {
            FeedRead::Packet {
                kind,
                packet,
                trim_to,
            } => {
                self.shared.progressed();
                self.read_any = true;
                match kind {
                    TrackKind::Video if self.video_stream.is_some() => {
                        self.push_video(VideoItem::Packet(packet))?;
                    }
                    TrackKind::Audio if self.audio_stream.is_some() => {
                        self.queue_audio(packet, trim_to)?;
                    }
                    _ => {}
                }
            }
            FeedRead::End(TrackKind::Video) => {
                if self.video_stream.is_some() {
                    self.push_video(VideoItem::End)?;
                }
            }
            FeedRead::End(TrackKind::Audio) => {
                self.audio_eof = true;
                self.pump_audio(Pump::Free)?;
            }
            FeedRead::Reopened(kind) => self.reopen_track(kind)?,
            FeedRead::Replay { kind, before } => {
                if kind == TrackKind::Video && self.video_stream.is_some() {
                    self.push_video(VideoItem::Replay { before })?;
                }
            }
            FeedRead::Config { kind, config } => self.switch_config(kind, config)?,
            FeedRead::Wait => self.wait_feed(seen, ended),
        }
        Ok(())
    }

    /// The feed waits until the track buffers change (`seen`: the count of
    /// changes before it looked), `endOfStream()` changes (`ended`), a
    /// command comes, or the audio that waits for the ring has room.
    fn wait_feed(&mut self, seen: u64, ended: bool) {
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) || st.feed_changes != seen || st.feed_ended != ended {
                return;
            }
            let audio_pending = self.audio_pending();
            if audio_pending && !st.ring_full() {
                return;
            }
            st.feed_seen = seen;
            st = shared.wait_demux(st, self.run, DemuxWait::Feed { audio_pending });
        }
    }

    /// A track of the feed has data again after its decoder drained (the
    /// source opened again): the decoder is flushed and goes on with the new
    /// frames, like a seek to its position (ADR 0048 section 6,
    /// "Reopening").
    fn reopen_track(&mut self, kind: TrackKind) -> Result<(), MediaError> {
        let epoch = {
            let mut st = self.shared.lock();
            if st.run != self.run {
                return Ok(());
            }
            match kind {
                TrackKind::Video => st.video_drained = None,
                TrackKind::Audio => st.audio_drained = None,
            }
            st.demux_epoch
        };
        match kind {
            TrackKind::Video => {
                if self.video_stream.is_some() {
                    self.push_video(VideoItem::Flush {
                        epoch,
                        target_us: i64::MIN,
                    })?;
                }
            }
            TrackKind::Audio => {
                self.settle_audio_config(false)?;
                if let Some(audio) = &mut self.audio {
                    audio.flush();
                }
                self.audio_eof = false;
                self.audio_finishing = false;
                self.audio_done = false;
            }
        }
        Ok(())
    }

    fn add_buffered(&mut self, packet: &Packet) {
        let size = packet.size() as u64;
        let Some(pts) = packet.pts_us() else {
            // The bytes are in the stream all the same (the rate counts
            // them).
            self.rate.add_untimed(size);
            let mut st = self.shared.lock();
            if st.run == self.run {
                st.count_packet(size, None);
            }
            return;
        };
        // Media times start at 0 (an AAC priming packet has a negative
        // time).
        let start = pts.saturating_sub(self.timeline.offset_us).max(0);
        let end = start.saturating_add(packet.duration_us().unwrap_or(0).max(0));
        let (s, e) = match self.range {
            Some((s, e)) => (s.min(start), e.max(end)),
            None => (start, end),
        };
        self.range = Some((s, e));
        // The rate of the media in the packets: the bytes over the time that
        // the last seconds of packets cover, once that is long enough to mean
        // something (`rate.rs`).
        self.rate.add(start, end, size);
        let rate = self.rate.rate();
        let mut st = self.shared.lock();
        if st.run == self.run {
            st.add_buffered(s, e);
            st.count_packet(size, packet.duration_us());
            if rate.is_some() {
                st.input_rate = rate;
            }
        }
    }

    /// Whether audio waits for room in the ring (decoded or compressed).
    fn audio_pending(&self) -> bool {
        self.rest.is_some() || !self.backlog.is_empty()
    }

    /// Whether the backlog of audio packets is at its bound.
    fn backlog_full(&self) -> bool {
        self.backlog.is_full()
    }

    /// Waits until the video packet queue has room, then queues `item`
    /// (an `End` or `Flush` always goes in). While it waits, audio that
    /// waits for room in the ring is written when the ring has room.
    fn push_video(&mut self, item: VideoItem) -> Result<Flow, MediaError> {
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        if let VideoItem::Packet(_) = &item {
            loop {
                if interrupted(&st, self.run) {
                    return Ok(Flow::Interrupted);
                }
                if !st.packets_full() {
                    break;
                }
                let audio_pending = self.audio_pending();
                if audio_pending && !st.ring_full() {
                    drop(st);
                    if let Flow::Interrupted = self.pump_audio(Pump::Free)? {
                        return Ok(Flow::Interrupted);
                    }
                    st = shared.lock();
                    continue;
                }
                st = shared.wait_demux(st, self.run, DemuxWait::Packets { audio_pending });
            }
        } else if st.run != self.run {
            return Ok(Flow::Interrupted);
        }
        // Notifies the video thread (`PacketQueue`).
        st.packets.push(item);
        Ok(Flow::Continue)
    }

    /// Decodes the backlog and writes the samples into the ring, as far as
    /// `mode` says.
    fn pump_audio(&mut self, mode: Pump) -> Result<Flow, MediaError> {
        loop {
            if self.rest.is_some() {
                let block = match mode {
                    Pump::Free => false,
                    Pump::Bounded => self.backlog_full(),
                    Pump::All => true,
                };
                match self.write_rest(block) {
                    Write::Progress => continue,
                    Write::Full => return Ok(Flow::Continue),
                    Write::Interrupted => return Ok(Flow::Interrupted),
                }
            }
            if self.audio_done {
                return Ok(Flow::Continue);
            }
            let Some(audio) = &mut self.audio else {
                return Ok(Flow::Continue);
            };
            match audio.receive()? {
                Receive::Ready(chunk) => {
                    self.shared.progressed();
                    if let Flow::Interrupted = self.place_chunk(chunk) {
                        return Ok(Flow::Interrupted);
                    }
                }
                Receive::NeedsInput => match self.backlog.pop() {
                    Some(AudioItem::Packet(packet, trim_to)) => {
                        if let Some(at) = trim_to {
                            audio.trim_to(at);
                        }
                        if !audio.send(&packet)? {
                            return Err(MediaError::Decode(
                                "the audio decoder neither takes packets nor gives samples"
                                    .to_owned(),
                            ));
                        }
                    }
                    // A new configuration: the decoder drains first (its
                    // samples go into the ring), then `Ended` replaces it.
                    Some(AudioItem::Config(config)) => {
                        audio.finish()?;
                        self.audio_next = Some(config);
                    }
                    None if self.audio_eof && !self.audio_finishing => {
                        audio.finish()?;
                        self.audio_finishing = true;
                    }
                    None => return Ok(Flow::Continue),
                },
                Receive::Ended if self.audio_next.is_some() => {
                    if let Some(config) = self.audio_next.take() {
                        self.replace_audio_decoder(&config)?;
                    }
                }
                Receive::Ended => {
                    self.audio_done = true;
                    let mut st = self.shared.lock();
                    if st.run == self.run {
                        st.audio_drained = Some(st.demux_epoch);
                    }
                    let wants = st.take_wants_notify();
                    drop(st);
                    self.shared.wake_owner(wants);
                    return Ok(Flow::Continue);
                }
            }
        }
    }

    /// Places a decoded chunk at its time (a small gap becomes silence, an
    /// overlap is cut, a large jump starts a new base) as the samples that
    /// wait for the ring.
    fn place_chunk(&mut self, chunk: AudioChunk) -> Flow {
        let Some(ring) = self.ring.clone() else {
            return Flow::Continue;
        };
        let channels = OUTPUT_CHANNELS as usize;
        let pts = chunk.pts_us.saturating_sub(self.timeline.offset_us);
        let mut at = 0;
        let mut silence = 0u64;
        let mut st = self.shared.lock();
        if interrupted(&st, self.run) {
            return Flow::Interrupted;
        }
        let new_base = match st.ring_base {
            None => true,
            Some((pos, base)) => {
                let written = ring.write_position().saturating_sub(pos);
                let expected = base.saturating_add(frames_to_us(written));
                let diff = pts.saturating_sub(expected);
                if diff.abs() > AUDIO_MAX_GAP_US {
                    log::debug!("media pipeline: the audio times jump by {diff} us");
                    true
                } else {
                    if diff > AUDIO_JITTER_US {
                        silence = us_to_frames(diff);
                    } else if diff < -AUDIO_JITTER_US {
                        at = usize::try_from(us_to_frames(-diff))
                            .unwrap_or(usize::MAX)
                            .saturating_mul(channels)
                            .min(chunk.samples.len());
                    }
                    false
                }
            }
        };
        if new_base {
            let position = ring.write_position();
            st.ring_base = Some((position, pts));
            // Published before the first frame of the base is written.
            ring.set_base(RingBase {
                position,
                media_us: pts,
                epoch: st.demux_epoch,
            });
        }
        drop(st);
        self.rest = Some(Rest {
            silence,
            samples: chunk.samples,
            at,
        });
        Flow::Continue
    }

    /// Writes the waiting samples into the ring as far as they fit; with
    /// `block`, waits for room first.
    fn write_rest(&mut self, block: bool) -> Write {
        let Some(ring) = self.ring.clone() else {
            self.rest = None;
            return Write::Progress;
        };
        let channels = OUTPUT_CHANNELS as usize;
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) {
                return Write::Interrupted;
            }
            if ring.free() > 0 {
                break;
            }
            if !block {
                return Write::Full;
            }
            st = shared.wait_demux(st, self.run, DemuxWait::Ring);
        }
        let Some(rest) = &mut self.rest else {
            return Write::Progress;
        };
        if rest.silence > 0 {
            rest.silence -= ring.push_silence(rest.silence);
        } else {
            let n = ring.push(rest.samples.get(rest.at..).unwrap_or_default());
            rest.at = rest.at.saturating_add(n * channels);
        }
        if rest.silence == 0 && rest.at >= rest.samples.len() {
            self.rest = None;
        }
        if let Some((pos, base)) = st.ring_base {
            let written = ring.write_position().saturating_sub(pos);
            st.audio_end_us = Some(base.saturating_add(frames_to_us(written)));
        }
        let wants = st.take_wants_notify();
        drop(st);
        shared.progressed();
        shared.wake_owner(wants);
        Write::Progress
    }

    /// The end of the container: the video decoder drains; the audio waits
    /// for room until its decoder has drained.
    fn end_of_stream(&mut self) -> Result<(), MediaError> {
        self.eof = true;
        self.audio_eof = true;
        // A stream that told no duration has one now: the end of its
        // packets (Chromium: `durationchange` when the connection closes,
        // before the last seconds play).
        let stream_end = match (&self.input, self.timeline.duration_us, self.range) {
            (Input::Demux(_), None, Some((_, end))) if end > 0 => Some(end),
            _ => None,
        };
        let notify = {
            let mut st = self.shared.lock();
            if st.run == self.run {
                st.buffered_dirty = true;
                if stream_end.is_some() {
                    st.eof_duration = stream_end;
                }
            }
            stream_end.is_some()
        };
        if notify {
            (self.shared.notify)();
        }
        if self.video_stream.is_some()
            && let Flow::Interrupted = self.push_video(VideoItem::End)?
        {
            return Ok(());
        }
        self.pump_audio(Pump::All)?;
        Ok(())
    }

    /// Runs a seek: the demuxer goes to the key frame at or before the
    /// target, the queues and the ring are flushed, the decoders flush and
    /// drop what comes before the target. A source that cannot seek opens
    /// again and plays from the start; a live audio stream (no duration)
    /// plays from the target instead, from the bytes that its byte source
    /// kept (M16 step 3a).
    fn seek(&mut self, cmd: SeekCmd) -> Result<(), MediaError> {
        let mut target = cmd.target_us;
        let mut live_seek = false;
        if let Input::Feed(feed) = &mut self.input {
            // The track buffers are seekable: each track looks up the GOP at
            // the target.
            feed.seek(target);
        } else if self.seekable
            && let Input::Demux(demux) = &mut self.input
        {
            let stream_target = target.saturating_add(self.timeline.offset_us);
            match seek_demux(demux, self.video_stream, self.audio_stream, stream_target) {
                Ok(()) => {}
                Err(e @ MediaError::Source(_)) => {
                    if self.shared.lock().run != self.run {
                        return Ok(());
                    }
                    return Err(e);
                }
                // `seek_demux` already retried at the start. A demuxer that
                // cannot seek at all decodes on from where it is (at its end
                // after a play to the end: silence); that is a warning.
                Err(e) => log::warn!("media pipeline: the seek failed, decoding on: {e}"),
            }
        } else {
            // A stream: from the start (ADR 0047 section 7; Chromium). A live
            // stream that reads no video goes to its target (M16 step 3a): the
            // reopened demuxer reads the bytes that the cache keeps from the
            // start, and the audio before the target is dropped. The element
            // says that the stream is live (`cmd.live`: no duration yet, as
            // the element sees it) and only asks for a target inside what the
            // stream delivered. This is the one place that decides it; the
            // owner reads `State::live_seek`.
            //
            // When the cache evicted the first bytes of the stream (M16 step
            // 3b1), the reopened source begins at the first byte that it
            // kept, and the times of the demuxer start there: `origin_us` is
            // the time of that byte, a target before it goes to it (the start
            // of `buffered`), and the owner reads the origin
            // (`State::live_origin_us`) for the position of the seek.
            live_seek = cmd.live && self.video_stream.is_none();
            if self.read_any {
                self.reopen(live_seek)?;
            }
            target = if live_seek {
                target.max(self.timeline.start_us).max(self.origin_us)
            } else {
                self.timeline.start_us
            };
        }
        let stream_target = target.saturating_add(self.timeline.offset_us);
        let dropped = {
            let mut st = self.shared.lock();
            if st.run != self.run {
                return Ok(());
            }
            st.demux_epoch = cmd.epoch;
            st.live_seek = live_seek;
            st.live_origin_us = if live_seek { self.origin_us } else { 0 };
            st.ring_base = None;
            st.audio_end_us = None;
            if let Some(ring) = &self.ring {
                ring.discard_all();
            }
            // A new decoder in the queue stays: the feed has applied its
            // configuration.
            let dropped = st.packets.clear_for_seek();
            if self.video_stream.is_some() {
                // Notifies the video thread.
                st.packets.push(VideoItem::Flush {
                    epoch: cmd.epoch,
                    target_us: stream_target,
                });
            }
            dropped
        };
        // Outside the lock: a queued decoder joins FFmpeg threads.
        drop(dropped);
        self.settle_audio_config(true)?;
        self.backlog.clear();
        self.rest = None;
        self.audio_eof = false;
        self.audio_finishing = false;
        self.audio_done = false;
        if let Some(audio) = &mut self.audio {
            audio.flush();
            audio.start_at(stream_target);
        }
        self.eof = false;
        self.range = None;
        self.rate.clear();
        Ok(())
    }

    /// Opens the source and the demuxer again (a stream that cannot seek).
    /// The decoders stay: the streams are the same. `live` is true for the
    /// seek of a live audio stream, which plays on from the bytes that the
    /// cache kept: the new source may begin after byte 0 then, and its times
    /// start at the time of its first byte ([`DemuxWorker::set_origin`]). A
    /// stream that goes to its start has no such origin.
    fn reopen(&mut self, live: bool) -> Result<(), MediaError> {
        let (mut demux, _, _, ready, start) = open_demux(&self.shared, self.run)?;
        let video = self.video_stream.is_some();
        let audio = self.audio_stream.is_some();
        demux.select(video, audio)?;
        self.input = Input::Demux(demux);
        self.ready = ready;
        self.read_any = false;
        self.set_origin(if live { start } else { 0 });
        Ok(())
    }

    /// Ends the video thread and waits for it.
    fn stop_video(&mut self) {
        {
            let mut st = self.shared.lock();
            if st.run == self.run {
                st.run += 1;
            }
        }
        self.shared.video_cv.notify_all();
        if let Some(t) = self.video_thread.take()
            && t.join().is_err()
        {
            log::debug!("media pipeline: the video thread panicked");
        }
    }
}

impl Drop for DemuxWorker {
    /// The video thread ends with the demux thread, also when the demux
    /// thread unwinds from a panic.
    fn drop(&mut self) {
        self.stop_video();
    }
}

/// A byte source that records each read as progress of the pipeline (a
/// slow source that delivers is not a stalled one), and the time that a
/// read waits: the demux thread that waits in the source for data is not a
/// hung thread ([`Progress::waiting_since`], M16 step 2b).
struct Counted {
    inner: Box<dyn ByteSource>,
    progress: Arc<Progress>,
    /// The owner's wake-up, called when a read ends a starved wait.
    notify: Notify,
    /// Tells whether the source gives [`PROBE_MIN_BYTES`] bytes without waiting
    /// (a source that can say), for the count of reads that wait inside a
    /// packet read ([`Progress::note_source_read`]).
    probe: Option<ReadyProbe>,
}

impl ByteSource for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(probe) = &self.probe {
            self.progress.note_source_read(probe());
        }
        self.progress.begin_read();
        let result = self.inner.read(buf);
        let got = matches!(result, Ok(n) if n > 0);
        if self.progress.end_read(got) {
            (self.notify)();
        }
        result
    }

    // A seek and the size of a network source wait for a response too (the
    // open asks for the size before it reads).
    fn seek(&mut self, pos: u64) -> io::Result<u64> {
        self.progress.begin_read();
        let result = self.inner.seek(pos);
        if self.progress.end_read(false) {
            (self.notify)();
        }
        result
    }

    fn size(&mut self) -> Option<u64> {
        self.progress.begin_read();
        let size = self.inner.size();
        if self.progress.end_read(false) {
            (self.notify)();
        }
        size
    }

    fn ready_probe(&self, min_bytes: usize) -> Option<ReadyProbe> {
        self.inner.ready_probe(min_bytes)
    }
}

/// What the open of a run gives: the input, the metadata and the decoders
/// of the tracks that play.
struct Opened {
    input: Input,
    info: MediaInfo,
    tl: Timeline,
    video_decoder: Option<VideoDecoder>,
    audio: Option<AudioDecoder>,
    /// See [`DemuxWorker::ready`].
    ready: Option<ReadyProbe>,
    /// The byte of the stream where the byte source begins
    /// ([`ByteSource::start_offset`]); 0 for a feed.
    start: u64,
}

/// Opens the input of `run`: the demuxer of a byte source, or the packet
/// feed of a media source; with the decoders of the tracks that play.
fn open_input(shared: &Shared, run: u64) -> Result<Opened, MediaError> {
    let feed = match &*shared.input.lock().unwrap_or_else(PoisonError::into_inner) {
        InputSpec::Feed(source) => Some(source.clone()),
        InputSpec::Bytes(_) => None,
    };
    if let Some(source) = feed {
        return open_feed(shared, &source);
    }
    let (mut demux, video_on, audio_on, ready, start) = open_demux(shared, run)?;
    let info = demux.info().clone();
    let tl = timeline(&info);
    let video_decoder = if video_on {
        demux.video_decoder()?
    } else {
        None
    };
    let audio = if audio_on {
        demux.audio_decoder()?
    } else {
        None
    };
    Ok(Opened {
        input: Input::Demux(demux),
        info,
        tl,
        video_decoder,
        audio,
        ready,
        start,
    })
}

/// Opens the packet feed of a media source (ADR 0048 section 6): the
/// decoders come from the tracks' current configurations (the last
/// initialization segments), the metadata from their sample entries; the
/// timeline is the source's (from 0, the source's duration).
fn open_feed(shared: &Shared, source: &FeedSource) -> Result<Opened, MediaError> {
    let (video, audio) = source.configs();
    let (want_video, want_audio) = shared.tracks;
    let audio_on = audio.is_some() && (want_audio || video.is_none());
    let video = video.filter(|_| want_video || !audio_on);
    let audio = audio.filter(|_| audio_on);
    let duration = shared.lock().feed_duration;
    let info = mse_info(
        video.as_ref().map(|(_, c)| &**c),
        audio.as_ref().map(|(_, c)| &**c),
        duration,
    )?;
    let video_decoder = video
        .as_ref()
        .map(|(_, c)| VideoDecoder::from_config(c))
        .transpose()?;
    let audio_decoder = audio
        .as_ref()
        .map(|(_, c)| AudioDecoder::from_config(c))
        .transpose()?;
    let feed = Feed::new(source, video, audio, 0);
    Ok(Opened {
        input: Input::Feed(feed),
        info,
        tl: Timeline {
            offset_us: 0,
            start_us: 0,
            duration_us: duration,
        },
        video_decoder,
        audio: audio_decoder,
        ready: None,
        start: 0,
    })
}

/// Opens the source and the demuxer of `run`, and selects the tracks that
/// play.
fn open_demux(
    shared: &Shared,
    run: u64,
) -> Result<(Demux, bool, bool, Option<ReadyProbe>, u64), MediaError> {
    // A test makes this block, as a thread that makes no progress and is not
    // waiting for input would (M16 step 2b).
    if let Some(hook) = &shared.hang_hook {
        hook();
    }
    // The open of a network source waits for the response: a server that
    // sends nothing, not even the head, is a wait for input as well (M16
    // step 2b).
    shared.progress.begin_read();
    let opened = match &mut *shared.input.lock().unwrap_or_else(PoisonError::into_inner) {
        InputSpec::Bytes(opener) => opener.open(),
        InputSpec::Feed(_) => Err(io::Error::other("a media source has no byte source")),
    };
    if shared.progress.end_read(false) {
        (shared.notify)();
    }
    let source = opened.map_err(|e| MediaError::Source(format!("cannot open the source: {e}")))?;
    if shared.lock().run != run {
        // The run ended while the source opened: its cancel may have come
        // before the open, which undoes a cancel (a net source resumes).
        // Cancel again, so that nothing reads for a run that ended.
        if let Some(cancel) = &shared.cancel {
            cancel();
        }
        return Err(MediaError::Source("the pipeline closed".to_owned()));
    }
    let probe = source.ready_probe(PROBE_MIN_BYTES);
    let start = source.start_offset();
    let source = Box::new(Counted {
        inner: source,
        progress: Arc::clone(&shared.progress),
        notify: Arc::clone(&shared.notify),
        probe: probe.clone(),
    });
    let mut demux = Demux::open(source)?;
    let (want_video, want_audio) = shared.tracks;
    let has_video = demux.info().video.is_some();
    let has_audio = demux.info().audio.is_some();
    // A track that is not wanted plays anyway when it is the only one (an
    // `<audio>` element with a video file still has a timeline).
    let audio_on = has_audio && (want_audio || !has_video);
    let video_on = has_video && (want_video || !audio_on);
    demux.select(video_on, audio_on)?;
    Ok((demux, video_on, audio_on, probe, start))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::super::opener::SourceOpener;
    use super::super::shared::{MAX_PACKET_BYTES, STALL_LIMIT, Settings};
    use super::super::slots::PipelineSlots;
    use super::*;

    /// A run that ended before its thread started (the owner suspended
    /// between the place and the spawn) puts its place in transit, so that
    /// the next waiter's owner counts the handover as pending work.
    #[test]
    fn a_run_that_ended_before_its_thread_started_is_in_transit() {
        let slots = PipelineSlots::new(1);
        slots.set_handover_delay(Duration::from_millis(300));
        let shared = Arc::new(Shared::new(
            SourceOpener::memory(Vec::new(), true),
            slots.clone(),
            Arc::new(|| {}),
            &Settings {
                tracks: (true, true),
                max_packet_bytes: MAX_PACKET_BYTES,
                stall_limit: STALL_LIMIT,
                painted: true,
                hang_hook: None,
            },
        ));
        let held: Arc<Mutex<Option<Slot>>> = Arc::default();
        let h = Arc::clone(&held);
        slots.acquire(
            1,
            Arc::new(|| {}),
            Box::new(move |s| {
                *h.lock().expect("lock") = Some(s);
                None
            }),
        );
        let slot = held.lock().expect("lock").take().expect("a place");
        // Run 1 is over: the current run is 2.
        shared.lock().run = 2;
        spawn(&shared, 1, slot);
        // The thread ends at once and waits before it hands the place on.
        assert_eq!(slots.in_transit(), 1);
        let started = Instant::now();
        while slots.in_transit() > 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "stuck");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(slots.open_count(), 0);
    }
}
