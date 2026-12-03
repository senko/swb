//! Helpers of the tests of the packet feed (ADR 0048 section 6): buffers of
//! the test streams of `fixtures/media/mse/`, and a playback in virtual time
//! that records the frames, samples and reports. `mse_bytes`, `core` and
//! `append_bytes` are the same helpers as `stream_bytes`, `core_for` and
//! `append_bytes` of `src/mse/tests/build.rs`: an integration test cannot
//! use `cfg(test)` items of the crate.

use std::sync::Arc;

use swb_media::FeedSource;
use swb_media::mse::{AppendStep, ByteLease, NoLease, SourceBufferCore, TypeKinds};
use swb_media::pipeline::{Pipeline, Report, SourceOpener};

use super::driver::{TestWaker, options, settle_update};
use super::repo_path;

pub(crate) fn mse_bytes(name: &str) -> Vec<u8> {
    std::fs::read(repo_path("fixtures/media/mse").join(name))
        .expect("the test streams are in fixtures/media/mse")
}

/// A buffer for the stream `stream` (`v`, `a`, `av`).
pub(crate) fn core(stream: &str) -> SourceBufferCore {
    let kinds = TypeKinds {
        video: stream.contains('v'),
        audio: stream.contains('a'),
    };
    SourceBufferCore::new(kinds, Arc::new(NoLease) as Arc<dyn ByteLease>)
}

/// Appends `bytes` to `core` (all its tasks); `what` names them in a
/// failure.
pub(crate) fn append_bytes(core: &mut SourceBufferCore, bytes: Vec<u8>, what: &str) {
    core.prepare_append(bytes.len(), 0).expect("fits");
    core.begin_append(bytes);
    loop {
        match core.run(100_000) {
            AppendStep::More => {}
            AppendStep::Done => return,
            AppendStep::Error(e) => panic!("{what}: {e}"),
        }
    }
}

/// Appends the file `name` of the test streams to `core` (all its tasks).
pub(crate) fn append(core: &mut SourceBufferCore, name: &str) {
    append_bytes(core, mse_bytes(name), name);
}

/// A buffer of `stream` with its init segment and the segments `segments`.
pub(crate) fn filled(stream: &str, segments: &[usize]) -> SourceBufferCore {
    let mut c = core(stream);
    append(&mut c, &format!("{stream}-init.mp4"));
    for s in segments {
        append(&mut c, &format!("{stream}-{s}.m4s"));
    }
    c
}

pub(crate) fn source(core: &SourceBufferCore, video: bool, audio: bool) -> FeedSource {
    FeedSource {
        video: video.then(|| core.feed_handle()),
        audio: audio.then(|| core.feed_handle()),
    }
}

/// What a playback shows: each new frame (its time and a hash of its
/// pixels) with the size of its image, the samples, the reports.
#[derive(Debug, Default)]
pub(crate) struct Shown {
    pub(crate) frames: Vec<(i64, u64)>,
    /// The width and height of each frame's image (as `frames`).
    pub(crate) sizes: Vec<(u32, u32)>,
    pub(crate) samples: Vec<f32>,
    pub(crate) reports: Vec<Report>,
    /// The media time where the clock stopped (an underrun, or the end).
    pub(crate) stop: Option<i64>,
}

impl Shown {
    /// The times of the frames.
    pub(crate) fn times(&self) -> Vec<i64> {
        self.frames.iter().map(|f| f.0).collect()
    }
}

pub(crate) fn hash(bytes: &[u8]) -> u64 {
    // FNV-1a.
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Plays `p` in virtual time from clock time `now` until it ends, its
/// clock stops (an underrun) or the media time reaches `until`; returns the
/// clock time at the end.
pub(crate) fn play(
    p: &mut Pipeline,
    waker: &TestWaker,
    now: i64,
    until: i64,
    shown: &mut Shown,
) -> i64 {
    let mut now = now;
    settle_update(p, waker, now, &mut shown.reports);
    note_frame(p, shown);
    p.play(now);
    loop {
        settle_update(p, waker, now, &mut shown.reports);
        note_frame(p, shown);
        shown.samples.extend(p.take_captured_audio());
        if p.is_ended() || p.is_failed() || p.position() >= until {
            break;
        }
        let Some(due) = p.next_due() else {
            shown.stop = Some(p.position());
            break;
        };
        now = now.max(due);
        shown.reports.extend(p.update(now));
        note_frame(p, shown);
        shown.samples.extend(p.take_captured_audio());
    }
    if p.is_ended() {
        shown.stop = Some(p.position());
    }
    now
}

pub(crate) fn note_frame(p: &Pipeline, shown: &mut Shown) {
    let Some(frame) = p.current_frame() else {
        return;
    };
    let Some(image) = frame.image.as_ref().or(p.current_image()) else {
        return;
    };
    let entry = (frame.pts_us, hash(image.data()));
    if shown.frames.last() != Some(&entry) {
        shown.frames.push(entry);
        shown.sizes.push((image.width(), image.height()));
    }
}

/// The demuxer path: the init segment and the segments as one fragmented
/// file.
pub(crate) fn demuxed(stream: &str, segments: &[usize]) -> Shown {
    let mut bytes = mse_bytes(&format!("{stream}-init.mp4"));
    for s in segments {
        bytes.extend(mse_bytes(&format!("{stream}-{s}.m4s")));
    }
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open(SourceOpener::memory(bytes, true), options(&waker));
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    shown
}

/// A feed pipeline of `core` after `endOfStream()` with the duration
/// `duration_us`, played to its end; with the pipeline's count of decoder
/// switches.
pub(crate) fn played(
    core: &SourceBufferCore,
    video: bool,
    audio: bool,
    duration_us: i64,
) -> (Shown, u64) {
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(
        source(core, video, audio),
        Some(duration_us),
        options(&waker),
    );
    p.set_feed_ended(true);
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    assert!(p.is_ended(), "{:?}", shown.reports);
    (shown, p.stats().decoder_switches)
}

/// [`played`] without the count of decoder switches.
pub(crate) fn fed_to_end(
    core: &SourceBufferCore,
    video: bool,
    audio: bool,
    duration_us: i64,
) -> Shown {
    played(core, video, audio, duration_us).0
}
