//! The open of a run on the demux thread: the frame budget of the run, the
//! byte source (wrapped so that its waits are tracked), the demuxer or the
//! packet feed of a media source, and the decoders of the tracks that play.

use std::io;
use std::sync::{Arc, PoisonError};

use super::{apply_share, over_budget};
use crate::decode::{AudioDecoder, Demux, Input, VideoDecoder, mse_info};
use crate::feed::{Feed, FeedSource};
use crate::origin::{Timeline, timeline};
use crate::pipeline::opener::InputSpec;
use crate::pipeline::progress::Progress;
use crate::pipeline::shared::{FrameShare, Shared};
use crate::pipeline::slots::{FrameWake, Reserve, RunPlace};
use crate::source::PROBE_MIN_BYTES;
use crate::{ByteSource, MediaError, MediaInfo, Notify, ReadyProbe};

/// Reserves the frames of the run in the frame budget of the slots (M14
/// feature 10a, `slots.rs`) and sets the frame cap and the pool's limit for
/// a video of `size` (coded) pixels: the queue that its bounds want (2 to 6
/// frames within 96 MiB) and [`EXTRA_PIXMAPS`], or a shorter queue when the
/// budget is short, never below [`MIN_FRAMES`]. When even that does not fit,
/// the thread waits (the pipeline waits as for a place, without pending
/// work) until the bytes come or the run ends.
pub(super) fn reserve_frames(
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

/// A byte source that records each read as progress of the pipeline (a
/// slow source that delivers is not a stalled one), and the time that a
/// read waits: the demux thread that waits in the source for data is not a
/// hung thread ([`Progress::waiting_since`], M16 step 2b).
struct WaitTracked {
    inner: Box<dyn ByteSource>,
    progress: Arc<Progress>,
    /// The owner's wake-up, called when a read ends a starved wait.
    notify: Notify,
    /// Tells whether the source gives [`PROBE_MIN_BYTES`] bytes without waiting
    /// (a source that can say), for the count of reads that wait inside a
    /// packet read ([`Progress::note_source_read`]).
    probe: Option<ReadyProbe>,
}

/// Runs `f`, a call into a byte source that may wait, as a read that
/// [`Progress`] tracks: `got` says whether the result is data (a read that
/// delivers is progress). A read that ends a starved wait wakes the owner.
fn wait_in_source<T>(
    progress: &Progress,
    notify: &Notify,
    got: impl FnOnce(&T) -> bool,
    f: impl FnOnce() -> T,
) -> T {
    progress.begin_read();
    let result = f();
    if progress.end_read(got(&result)) {
        notify();
    }
    result
}

impl ByteSource for WaitTracked {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(probe) = &self.probe {
            self.progress.note_source_read(probe());
        }
        wait_in_source(
            &self.progress,
            &self.notify,
            |r: &io::Result<usize>| matches!(r, Ok(n) if *n > 0),
            || self.inner.read(buf),
        )
    }

    // A seek and the size of a network source wait for a response too (the
    // open asks for the size before it reads).
    fn seek(&mut self, pos: u64) -> io::Result<u64> {
        wait_in_source(
            &self.progress,
            &self.notify,
            |_| false,
            || self.inner.seek(pos),
        )
    }

    fn size(&mut self) -> Option<u64> {
        wait_in_source(
            &self.progress,
            &self.notify,
            |_| false,
            || self.inner.size(),
        )
    }

    fn ready_probe(&self, min_bytes: usize) -> Option<ReadyProbe> {
        self.inner.ready_probe(min_bytes)
    }
}

/// What the open of a run gives: the input, the metadata and the decoders
/// of the tracks that play.
pub(super) struct Opened {
    pub(super) input: Input,
    pub(super) info: MediaInfo,
    pub(super) tl: Timeline,
    pub(super) video_decoder: Option<VideoDecoder>,
    pub(super) audio: Option<AudioDecoder>,
    /// See [`DemuxWorker::ready`].
    pub(super) ready: Option<ReadyProbe>,
    /// The byte of the stream where the byte source begins
    /// ([`ByteSource::start_offset`]); 0 for a feed.
    pub(super) start: u64,
}

/// Opens the input of `run`: the demuxer of a byte source, or the packet
/// feed of a media source; with the decoders of the tracks that play.
pub(super) fn open_input(shared: &Shared, run: u64) -> Result<Opened, MediaError> {
    let feed = match &*shared.input.lock().unwrap_or_else(PoisonError::into_inner) {
        InputSpec::Feed(source) => Some(source.clone()),
        InputSpec::Bytes(_) => None,
    };
    if let Some(source) = feed {
        return open_feed(shared, &source);
    }
    let OpenedDemux {
        mut demux,
        video_on,
        audio_on,
        ready,
        start,
    } = open_demux(shared, run)?;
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

/// What the open of the demuxer of a byte source gives.
pub(super) struct OpenedDemux {
    pub(super) demux: Demux,
    /// Whether the video track plays.
    pub(super) video_on: bool,
    /// Whether the audio track plays.
    pub(super) audio_on: bool,
    /// See [`DemuxWorker::ready`].
    pub(super) ready: Option<ReadyProbe>,
    /// See [`Opened::start`].
    pub(super) start: u64,
}

/// Opens the source and the demuxer of `run`, and selects the tracks that
/// play.
pub(super) fn open_demux(shared: &Shared, run: u64) -> Result<OpenedDemux, MediaError> {
    // A test makes this block, as a thread that makes no progress and is not
    // waiting for input would (M16 step 2b).
    if let Some(hook) = &shared.hang_hook {
        hook();
    }
    // The open of a network source waits for the response: a server that
    // sends nothing, not even the head, is a wait for input as well (M16
    // step 2b).
    let opened = wait_in_source(
        &shared.progress,
        &shared.notify,
        |_| false,
        || match &mut *shared.input.lock().unwrap_or_else(PoisonError::into_inner) {
            InputSpec::Bytes(opener) => opener.open(),
            InputSpec::Feed(_) => Err(io::Error::other("a media source has no byte source")),
        },
    );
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
    let source = Box::new(WaitTracked {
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
    Ok(OpenedDemux {
        demux,
        video_on,
        audio_on,
        ready: probe,
        start,
    })
}
