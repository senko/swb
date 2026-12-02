//! Configuration changes in the packet feed (M15 step 3b2, ADR 0048 section
//! 6): a new initialization segment of another size (a rendition switch)
//! gives a new decoder at the first frame of its configuration, with no
//! frame lost or repeated and the frames of the demuxer path on both sides;
//! the natural size changes when the first frame of the new size becomes
//! current; an init segment appended again with the same bytes keeps the
//! decoder; a page that alternates configurations at every frame costs a
//! decoder per frame and nothing more; a configuration that FFmpeg cannot
//! decode fails the pipeline; the rendition switch of hls.js on videojs.org
//! (diagnosis 3.9) with Mux's segments.
#![cfg(feature = "ffmpeg")]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::driver::{TestWaker, options, settle_update, wait_until};
use common::feed::{
    Shown, append, append_bytes, core, fed_to_end, filled, mse_bytes, play, source,
};
use common::repo_path;
use swb_media::MediaError;
use swb_media::mse::SourceBufferCore;
use swb_media::pipeline::{Pipeline, PipelineSlots, Report};

/// The sizes that `Report::Resize` gave, in order.
fn resizes(shown: &Shown) -> Vec<(u32, u32)> {
    shown
        .reports
        .iter()
        .filter_map(|r| match r {
            Report::Resize { size } => Some(*size),
            _ => None,
        })
        .collect()
}

/// A feed pipeline of `core` after `endOfStream()`, played to its end; with
/// the pipeline's count of decoder switches.
fn played(core: &SourceBufferCore, video: bool, audio: bool, end: i64) -> (Shown, u64) {
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(core, video, audio), Some(end), options(&waker));
    p.set_feed_ended(true);
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    assert!(p.is_ended(), "{:?}", shown.reports);
    (shown, p.stats().decoder_switches)
}

/// Frames (time, hash of the pixels) and their sizes.
type Frames = (Vec<(i64, u64)>, Vec<(u32, u32)>);

/// The frames of `shown` with a time in `from..to`, and their sizes.
fn part(shown: &Shown, from: i64, to: i64) -> Frames {
    shown
        .frames
        .iter()
        .zip(&shown.sizes)
        .filter(|(f, _)| (from..to).contains(&f.0))
        .map(|(f, s)| (*f, *s))
        .unzip()
}

/// A, B, A: segment 0 of `v` (320 x 240), segment 1 of `vb` (480 x 360,
/// after its init segment), segment 2 of `v` (after `v`'s init segment
/// again). The feed switches decoders twice; every frame shows once, in
/// order, with the pixels of a feed of each stream alone (whose frames are
/// the demuxer path's, `the_feed_plays_the_frames_and_samples_of_the_demuxer_path`);
/// the size changes at the first frame of each part, and `Resize` reports
/// it.
#[test]
fn a_new_init_segment_switches_the_decoder() {
    let mut c = core("v");
    for name in [
        "v-init.mp4",
        "v-0.m4s",
        "vb-init.mp4",
        "vb-1.m4s",
        "v-init.mp4",
        "v-2.m4s",
    ] {
        append(&mut c, name);
    }
    let (shown, switches) = played(&c, true, false, 3_080_000);
    assert_eq!(switches, 2);
    let v = fed_to_end(&filled("v", &[0, 1, 2, 3]), true, false, 4_080_000);
    let vb = fed_to_end(&filled("vb", &[0, 1, 2, 3]), true, false, 4_080_000);
    let mut want = part(&v, 0, 1_080_000);
    let (frames, sizes) = part(&vb, 1_080_000, 2_080_000);
    want.0.extend(frames);
    want.1.extend(sizes);
    let (frames, sizes) = part(&v, 2_080_000, 3_080_000);
    want.0.extend(frames);
    want.1.extend(sizes);
    assert_eq!(want.0.len(), 75);
    assert_eq!(shown.frames, want.0);
    assert_eq!(shown.sizes, want.1);
    assert_eq!(resizes(&shown), [(320, 240), (480, 360), (320, 240)]);
}

/// An init segment appended again after another one, without frames of the
/// other between them (A, B, A: hls.js appends the 720p init segment again
/// after a 540p one): the frames of both A parts have one configuration, so
/// the decoder stays (no switch) and the frames are those of the stream.
#[test]
fn the_same_init_segment_again_keeps_the_decoder() {
    let mut c = core("v");
    for name in [
        "v-init.mp4",
        "v-0.m4s",
        "vb-init.mp4",
        "v-init.mp4",
        "v-1.m4s",
    ] {
        append(&mut c, name);
    }
    let (shown, switches) = played(&c, true, false, 2_080_000);
    assert_eq!(switches, 0);
    let reference = fed_to_end(&filled("v", &[0, 1]), true, false, 2_080_000);
    assert_eq!(shown.frames, reference.frames);
    assert_eq!(resizes(&shown), [(320, 240)]);
}

/// Audio: the init segment appended again between the segments (Mux's audio
/// groups share one) keeps the decoder: the samples are those of the stream
/// appended in one go, with no gap or repeat.
#[test]
fn an_audio_init_segment_with_the_same_bytes_keeps_the_decoder() {
    let mut c = core("a");
    for name in [
        "a-init.mp4",
        "a-0.m4s",
        "a-1.m4s",
        "a-init.mp4",
        "a-2.m4s",
        "a-init.mp4",
        "a-3.m4s",
    ] {
        append(&mut c, name);
    }
    let (shown, switches) = played(&c, false, true, 4_011_000);
    assert_eq!(switches, 0);
    let reference = fed_to_end(&filled("a", &[0, 1, 2, 3]), false, true, 4_011_000);
    assert_ne!(shown.samples.len(), 0);
    assert!(shown.samples == reference.samples, "the samples differ");
}

/// Builds a buffer of `n` one-frame GOPs of 40 ms: the key frames of the
/// test streams' segments, each placed by `timestampOffset` and kept alone
/// by the append window; frame `i` comes from `vb` when `pick(i)`, else
/// from `v`, each after its stream's init segment.
fn one_frame_gops(n: i64, pick: impl Fn(i64) -> bool) -> SourceBufferCore {
    let mut c = core("v");
    let inits = [mse_bytes("v-init.mp4"), mse_bytes("vb-init.mp4")];
    let segments: Vec<[Vec<u8>; 2]> = (0..4)
        .map(|s| {
            [
                mse_bytes(&format!("v-{s}.m4s")),
                mse_bytes(&format!("vb-{s}.m4s")),
            ]
        })
        .collect();
    for i in 0..n {
        let which = usize::from(pick(i));
        let s = usize::try_from(i % 4).expect("small");
        // The key frame of segment `s` is at 0.08 + s seconds.
        let key = 80_000 + 1_000_000 * i64::try_from(s).expect("small");
        let at = i * 40_000;
        append_bytes(&mut c, inits[which].clone(), "init");
        assert!(c.set_timestamp_offset(at - key));
        c.set_append_window(at, Some(at + 40_000));
        append_bytes(&mut c, segments[s][which].clone(), "segment");
    }
    c
}

/// A hostile page (ADR 0048 section 8): one-frame GOPs whose configuration
/// alternates at every frame (320 x 240 and 480 x 360). Each frame costs a
/// drain and a decoder open, and nothing more: every frame shows once with
/// its size, the switches are one per frame, the time stays within a bound,
/// and the threads end at the close (no decoder or thread left; the C side's
/// leaks are `media-asan`'s). Prints the time per frame against the same
/// frames of one configuration.
#[test]
fn alternating_configurations_cost_a_decoder_per_frame() {
    let n = 200;
    let timed = |c: &SourceBufferCore| {
        let waker = Arc::new(TestWaker::default());
        let mut o = options(&waker);
        let slots = PipelineSlots::new(1);
        o.slots = slots.clone();
        let mut p = Pipeline::open_feed(source(c, true, false), Some(n * 40_000), o);
        p.set_feed_ended(true);
        let started = Instant::now();
        let mut shown = Shown::default();
        play(&mut p, &waker, 0, i64::MAX, &mut shown);
        let elapsed = started.elapsed();
        assert!(p.is_ended(), "{:?}", shown.reports);
        let switches = p.stats().decoder_switches;
        p.close();
        wait_until("the threads end", || slots.live_threads() == 0);
        (shown, switches, elapsed)
    };
    let (shown, switches, elapsed) = timed(&one_frame_gops(n, |i| i % 2 == 1));
    let (plain, plain_switches, plain_elapsed) = timed(&one_frame_gops(n, |_| false));
    let per_frame = |d: Duration| d / u32::try_from(n).expect("small");
    eprintln!(
        "alternating configurations: {:?} per frame; one configuration: {:?} per frame",
        per_frame(elapsed),
        per_frame(plain_elapsed)
    );
    assert_eq!(plain_switches, 0);
    // A switch at each frame after the first; the pipeline opens with the
    // last init segment's configuration (`vb`), so the first frame (`v`)
    // switches too.
    assert_eq!(switches, u64::try_from(n).expect("small"));
    let times: Vec<i64> = (0..n).map(|i| i * 40_000).collect();
    assert_eq!(shown.times(), times);
    assert_eq!(plain.times(), times);
    let sizes: Vec<(u32, u32)> = (0..n)
        .map(|i| if i % 2 == 1 { (480, 360) } else { (320, 240) })
        .collect();
    assert_eq!(shown.sizes, sizes);
    assert!(elapsed < Duration::from_secs(60), "{elapsed:?}");
}

/// A configuration that FFmpeg refuses (an `avcC` whose parameter sets are
/// noise) at a later init segment fails the pipeline with a decode error
/// (the element's code 3), as at the open; no panic, no hang.
#[test]
fn a_refused_configuration_fails_the_pipeline() {
    let mut c = core("v");
    append(&mut c, "v-init.mp4");
    append(&mut c, "v-0.m4s");
    let mut init = mse_bytes("vb-init.mp4");
    let at = init
        .windows(4)
        .position(|w| w == b"avcC")
        .expect("an avcC box");
    // After the box type: version, profile, compatibility, level, the NAL
    // length size, the SPS count and the first SPS's length (2 bytes). The
    // SPS itself becomes noise of the same length.
    let sps = at + 4 + 8;
    let len = usize::from(u16::from_be_bytes([init[sps - 2], init[sps - 1]]));
    for (k, b) in init[sps..sps + len].iter_mut().enumerate() {
        *b = 0xff ^ u8::try_from(k % 251).expect("small");
    }
    append_bytes(&mut c, init, "the broken init segment");
    append(&mut c, "vb-1.m4s");
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), Some(2_080_000), options(&waker));
    p.set_feed_ended(true);
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    let failed = shown.reports.iter().find_map(|r| match r {
        Report::Error(e) => Some(e.clone()),
        _ => None,
    });
    eprintln!(
        "a refused configuration: {failed:?}, {} frames",
        shown.frames.len()
    );
    // FFmpeg opens a decoder of these parameter sets and fails at the first
    // packet (a decode error); a decoder that it refuses at the open is
    // `Unsupported`. The engine reports both as code 3 for a media source
    // (`mse_pipeline_failed`).
    assert!(
        matches!(
            failed,
            Some(MediaError::Decode(_) | MediaError::Unsupported(_))
        ),
        "{:?}",
        shown.reports
    );
    assert!(p.is_failed());
    // Frames of the first configuration played.
    assert_ne!(shown.frames.len(), 0);
}

/// The local fixture of videojs.org with Mux's renditions (not committed).
fn mux(file: &str) -> Option<Vec<u8>> {
    std::fs::read(repo_path("fixtures/js/videojs-player/files").join(file)).ok()
}

/// Mux's init segments and segments of the renditions that diagnosis 3.9
/// names: 540p, 720p, 360p (video), and the audio group's init segment and
/// segments (all groups share the init segment).
struct MuxFiles {
    init_540: Vec<u8>,
    seg_540_0: Vec<u8>,
    init_720: Vec<u8>,
    seg_720_1: Vec<u8>,
    init_360: Vec<u8>,
    seg_360_1: Vec<u8>,
    seg_360_2: Vec<u8>,
    init_audio: Vec<u8>,
    audio_hi_0: Vec<u8>,
    audio_lo_1: Vec<u8>,
    audio_lo_2: Vec<u8>,
}

fn mux_files() -> Option<MuxFiles> {
    Some(MuxFiles {
        init_540: mux("164016c218d57ce6.bin")?,
        seg_540_0: mux("4f031a413c22ddd7.bin")?,
        init_720: mux("62ba3335e2be955d.bin")?,
        seg_720_1: mux("b46a30cb61189065.bin")?,
        init_360: mux("65034f0a887e9940.bin")?,
        seg_360_1: mux("4b1949c8edf5df76.bin")?,
        seg_360_2: mux("9d644a25e2d891a6.bin")?,
        init_audio: mux("d35218e199777c16.bin")?,
        audio_hi_0: mux("4582e050ab42ac4f.bin")?,
        audio_lo_1: mux("7daabc78d9868f27.bin")?,
        audio_lo_2: mux("120b460453ff1325.bin")?,
    })
}

/// The rendition switch of diagnosis 3.9 with Mux's segments: 540p segment
/// 0, then the 720p init segment and segment 1; while segment 0 plays, the
/// 360p init segment and segments 1 and 2 over the same range (Chromium
/// showed 720p from 3.99 s and 360p from 7.96 s). The audio changes its group
/// at segment 1 (the same init segment). With the GOP rule (ADR 0048 section
/// 6, "The snapshot point") either GOP may play at 4 s: no frame is lost,
/// the size changes only at the GOP boundaries, `Resize` reports each change,
/// and the audio has no gap.
#[test]
fn the_rendition_switch_of_hls_js() {
    let Some(m) = mux_files() else {
        eprintln!("skipped: the local fixture fixtures/js/videojs-player is not there");
        return;
    };
    let mut video = core("v");
    append_bytes(&mut video, m.init_540, "540p init");
    append_bytes(&mut video, m.seg_540_0, "540p 0");
    append_bytes(&mut video, m.init_720, "720p init");
    append_bytes(&mut video, m.seg_720_1, "720p 1");
    let mut audio = core("a");
    append_bytes(&mut audio, m.init_audio.clone(), "audio init");
    append_bytes(&mut audio, m.audio_hi_0, "audio hi 0");
    append_bytes(&mut audio, m.init_audio.clone(), "audio init");
    append_bytes(&mut audio, m.audio_lo_1, "audio lo 1");
    let waker = Arc::new(TestWaker::default());
    let src = swb_media::FeedSource {
        video: Some(video.feed_handle()),
        audio: Some(audio.feed_handle()),
    };
    let mut p = Pipeline::open_feed(src, None, options(&waker));
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, 3_000_000, &mut shown);
    append_bytes(&mut video, m.init_360, "360p init");
    append_bytes(&mut video, m.seg_360_1, "360p 1");
    append_bytes(&mut video, m.seg_360_2, "360p 2");
    append_bytes(&mut audio, m.init_audio, "audio init");
    append_bytes(&mut audio, m.audio_lo_2, "audio lo 2");
    let end = video
        .highest_end()
        .expect("video")
        .min(audio.highest_end().expect("audio"));
    p.set_duration(Some(end));
    p.set_feed_ended(true);
    play(&mut p, &waker, now, i64::MAX, &mut shown);
    assert!(p.is_ended(), "{:?}", shown.reports);
    let times = shown.times();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    // No frame lost: Mux's frames are 1/24 s apart (41.7 ms; at most 74 ms
    // at the end of a segment).
    let largest = times.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
    assert!(largest <= 75_000, "a gap of {largest} us");
    assert!(times.first().is_some_and(|t| *t < 50_000), "{times:?}");
    assert!(
        times.last().is_some_and(|t| *t > end - 100_000),
        "{times:?}"
    );
    // The sizes by GOP (Mux: one key frame per segment of 4 s).
    let size_of = |from: i64, to: i64| {
        let (_, sizes) = part(&shown, from, to);
        assert!(!sizes.is_empty(), "{from}");
        assert!(sizes.iter().all(|s| *s == sizes[0]), "{from}: {sizes:?}");
        sizes[0]
    };
    let first = size_of(0, 3_900_000);
    let second = size_of(4_100_000, 7_900_000);
    let third = size_of(8_100_000, end);
    assert_eq!(first, (960, 540));
    assert!(second == (1280, 720) || second == (640, 360), "{second:?}");
    assert_eq!(third, (640, 360));
    let mut want = vec![first, second, third];
    want.dedup();
    assert_eq!(resizes(&shown), want);
    eprintln!(
        "the rendition switch: {} frames, {second:?} at 4 s, {} decoder switches",
        times.len(),
        p.stats().decoder_switches
    );
    // The audio: no gap (its samples cover the media time to the end).
    let seconds = shown.samples.len() as f64 / 2.0 / 48_000.0;
    let end_s = end as f64 / 1e6;
    assert!((seconds - end_s).abs() < 0.05, "{seconds} s of {end_s} s");
}

/// A virtual-time owner of a feed pipeline that plays and is interrupted:
/// the pipeline, its waker and the clock time.
struct Player {
    p: Pipeline,
    waker: Arc<TestWaker>,
    slots: PipelineSlots,
    now: i64,
}

impl Player {
    /// A pipeline of `c` (all its tracks) after `endOfStream()`, playing.
    fn open(c: &SourceBufferCore, video: bool, audio: bool, end: i64) -> Player {
        let waker = Arc::new(TestWaker::default());
        let mut o = options(&waker);
        // Two places: a resume opens while the suspended run's threads end.
        let slots = PipelineSlots::new(2);
        o.slots = slots.clone();
        let mut p = Pipeline::open_feed(source(c, video, audio), Some(end), o);
        p.set_feed_ended(true);
        let mut reports = Vec::new();
        settle_update(&mut p, &waker, 0, &mut reports);
        p.play(0);
        Player {
            p,
            waker,
            slots,
            now: 0,
        }
    }

    /// `steps` updates at the next due times. Each one starts when the
    /// threads are idle (a media clock that outruns the decoders underruns)
    /// and is not settled after: the threads work on the room that it made
    /// (a switch may be in progress) while the test goes on.
    fn advance(&mut self, steps: i64) {
        let mut reports = Vec::new();
        for _ in 0..steps {
            settle_update(&mut self.p, &self.waker, self.now, &mut reports);
            if let Some(due) = self.p.next_due() {
                self.now = self.now.max(due);
            }
            self.p.update(self.now);
        }
    }

    /// Plays on to the end; what it shows.
    fn finish(&mut self) -> Shown {
        let mut shown = Shown::default();
        self.now = play(&mut self.p, &self.waker, self.now, i64::MAX, &mut shown);
        assert!(
            self.p.is_ended(),
            "{:?}, stopped at {:?}, position {}, failed {}, underrun {}, suspended {}, waiting {}, playing {}, clock {}, pending {}",
            shown.reports,
            shown.stop,
            self.p.position(),
            self.p.is_failed(),
            self.p.is_underrun(),
            self.p.is_suspended(),
            self.p.is_waiting(),
            self.p.is_playing(),
            self.p.is_clock_running(),
            self.p.has_pending_work()
        );
        shown
    }

    /// Closes the pipeline; every thread ends.
    fn close(mut self) {
        self.p.close();
        wait_until("the threads end", || self.slots.live_threads() == 0);
    }
}

/// A short pause that varies with `k`, so that the interruptions fall at
/// different points of a switch.
fn pause(k: i64) {
    std::thread::sleep(Duration::from_micros(
        u64::try_from(k * 173 % 1500).unwrap_or(0),
    ));
}

/// The frames of `shown` from the one that shows at `at` on, with sizes.
fn from_frame_at(shown: &Shown, at: i64) -> Frames {
    let first = shown
        .frames
        .iter()
        .map(|f| f.0)
        .filter(|t| *t <= at)
        .max()
        .unwrap_or(0);
    part(shown, first, i64::MAX)
}

/// A seek during a switch (ADR 0048 section 6, "Seeks and reopening during
/// a switch"): 60 one-frame GOPs of alternating sizes make a switch at each
/// frame; 40 seeks at varying points of the playback and of the threads'
/// work (`clear_for_seek` keeps the queued decoder). After the last seek the
/// frames are those of an uninterrupted feed from the target on, with their
/// sizes, and the pipeline ends.
#[test]
fn a_seek_during_a_video_switch_plays_the_frames_of_the_target() {
    let n = 60;
    let c = one_frame_gops(n, |i| i % 2 == 1);
    let reference = fed_to_end(&c, true, false, n * 40_000);
    let mut player = Player::open(&c, true, false, n * 40_000);
    for k in 0..40i64 {
        player.advance(k % 4);
        pause(k);
        player.p.seek(((k * 7) % n) * 40_000);
    }
    let target = 23 * 40_000;
    player.p.seek(target);
    let shown = player.finish();
    let want = part(&reference, target, i64::MAX);
    assert_eq!(want.0.len(), 37);
    assert_eq!((shown.frames.clone(), shown.sizes.clone()), want);
    assert!(!player.p.is_failed());
    player.close();
}

/// A seek to a frame of another size (M15 step 6a): `Resize` comes before the `SeekDone` of the
/// seek, as Chromium 148 fires `resize` before `seeked` (the hero: a seek to 0 from 720p shows
/// 540p; keys scenario, `seeking`, `waiting`, `resize`, `seeked`). The frames alternate in size,
/// so each of the seeks (to an odd frame, an even one, an odd one, an even one) shows a frame of
/// the other size than the one before.
#[test]
fn a_seek_to_a_frame_of_another_size_reports_the_resize_before_the_end_of_the_seek() {
    let n = 60;
    let c = one_frame_gops(n, |i| i % 2 == 1);
    let mut player = Player::open(&c, true, false, n * 40_000);
    for frame in [21, 22, 23, 4] {
        let mut reports = Vec::new();
        player.p.seek(frame * 40_000);
        settle_update(&mut player.p, &player.waker, player.now, &mut reports);
        let resize = reports
            .iter()
            .position(|r| matches!(r, Report::Resize { .. }));
        let done = reports
            .iter()
            .position(|r| matches!(r, Report::SeekDone { .. }));
        assert!(done.is_some(), "frame {frame}: the seek ended: {reports:?}");
        assert!(
            resize.is_some() && resize < done,
            "frame {frame}: Resize before SeekDone: {reports:?}"
        );
    }
    player.close();
}

/// A close during a switch: every thread ends, whatever the point.
#[test]
fn a_close_during_a_video_switch_ends_every_thread() {
    let n = 60;
    let c = one_frame_gops(n, |i| i % 2 == 1);
    for k in 0..16i64 {
        let mut player = Player::open(&c, true, false, n * 40_000);
        pause(k * 3);
        player.advance(k % 5);
        player.close();
    }
}

/// A suspend and a resume during a switch: the resumed pipeline plays the
/// frames from its position to the end, as an uninterrupted feed.
#[test]
fn a_suspend_and_resume_during_a_video_switch_play_on() {
    let n = 60;
    let c = one_frame_gops(n, |i| i % 2 == 1);
    let reference = fed_to_end(&c, true, false, n * 40_000);
    for k in 0..8i64 {
        let mut player = Player::open(&c, true, false, n * 40_000);
        pause(k * 5);
        player.advance(1 + k % 4);
        player.p.suspend(player.now);
        player.p.resume();
        let at = player.p.position();
        let mut reports = Vec::new();
        settle_update(&mut player.p, &player.waker, player.now, &mut reports);
        let shown = player.finish();
        let want = from_frame_at(&reference, at);
        // The suspended pipeline kept its current frame, which shows first.
        let first = want.0.first().map_or(0, |f| f.0);
        assert_eq!(part(&shown, first, i64::MAX), want, "round {k}, at {at}");
        player.close();
    }
}

/// The audio init segment with another sample rate in its entry: a
/// configuration of other bytes that decodes the same packets.
fn audio_b_init() -> Vec<u8> {
    let mut init = mse_bytes("a-init.mp4");
    let at = init
        .windows(4)
        .position(|w| w == b"mp4a")
        .expect("an mp4a entry");
    // After the type: 6 reserved, 2 data reference index, 8 (version,
    // revision, vendor), 2 channels, 2 sample size, 4 (compression id,
    // packet size), then the rate as 16.16.
    let rate = at + 4 + 6 + 2 + 8 + 2 + 2 + 4;
    assert_eq!(init[rate..rate + 2], [0xbb, 0x80], "48000 Hz");
    init[rate] = 0xac;
    init[rate + 1] = 0x44;
    init
}

/// Audio A, B, A: the segments 0, 1 and 2 of `a`, with the init segment of
/// another configuration before segment 1 and the first one again before
/// segment 2 (the decoder drains and is replaced twice).
fn audio_aba() -> SourceBufferCore {
    let mut c = core("a");
    append(&mut c, "a-init.mp4");
    append(&mut c, "a-0.m4s");
    append_bytes(&mut c, audio_b_init(), "the other audio init segment");
    append(&mut c, "a-1.m4s");
    append(&mut c, "a-init.mp4");
    append(&mut c, "a-2.m4s");
    c
}

/// The end of the samples, as a window of `seconds` that ends at the last
/// sample.
fn tail(samples: &[f32], seconds: f64) -> &[f32] {
    let n = (seconds * 2.0 * 48_000.0) as usize;
    &samples[samples.len().saturating_sub(n)..]
}

/// An audio switch interrupted by seeks (`settle_audio_config`): the
/// samples after the last seek end as those of an uninterrupted feed (the
/// decoder of the last configuration replaced the old one at the seek), the
/// pipeline ends, and the threads end at the close.
#[test]
fn an_audio_switch_interrupted_by_seeks_plays_on() {
    let c = audio_aba();
    let (reference, switches) = played(&c, false, true, 3_011_000);
    assert_eq!(switches, 2);
    let mut player = Player::open(&c, false, true, 3_011_000);
    for k in 0..30i64 {
        player.advance(k % 3);
        pause(k);
        player.p.seek((k * 311_000) % 3_000_000);
    }
    player.p.seek(1_500_000);
    let shown = player.finish();
    // Segment 2 (an uninterrupted feed decodes it after the drain of the
    // second configuration too).
    assert!(
        tail(&shown.samples, 0.8) == tail(&reference.samples, 0.8),
        "the last samples differ"
    );
    player.close();
}

/// A, B, A of audio and video together (two buffers): every frame of the
/// video as a feed of each part alone (the video test above), the samples
/// as the audio alone, no gap or repeat; four decoder switches.
#[test]
fn audio_and_video_switch_together() {
    let mut video = core("v");
    for name in [
        "v-init.mp4",
        "v-0.m4s",
        "vb-init.mp4",
        "vb-1.m4s",
        "v-init.mp4",
        "v-2.m4s",
    ] {
        append(&mut video, name);
    }
    let audio = audio_aba();
    let waker = Arc::new(TestWaker::default());
    let src = swb_media::FeedSource {
        video: Some(video.feed_handle()),
        audio: Some(audio.feed_handle()),
    };
    let mut p = Pipeline::open_feed(src, Some(3_080_000), options(&waker));
    p.set_feed_ended(true);
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    assert!(p.is_ended(), "{:?}", shown.reports);
    assert_eq!(p.stats().decoder_switches, 4);
    let v = fed_to_end(&filled("v", &[0, 1, 2, 3]), true, false, 4_080_000);
    let vb = fed_to_end(&filled("vb", &[0, 1, 2, 3]), true, false, 4_080_000);
    let mut want = part(&v, 0, 1_080_000);
    for (from, to, of) in [(1_080_000, 2_080_000, &vb), (2_080_000, 3_080_000, &v)] {
        let (frames, sizes) = part(of, from, to);
        want.0.extend(frames);
        want.1.extend(sizes);
    }
    assert_eq!((shown.frames.clone(), shown.sizes.clone()), want);
    assert_eq!(resizes(&shown), [(320, 240), (480, 360), (320, 240)]);
    let (alone, _) = played(&audio_aba(), false, true, 3_080_000);
    assert!(shown.samples == alone.samples, "the samples differ");
    let seconds = shown.samples.len() as f64 / 2.0 / 48_000.0;
    assert!((seconds - 3.011).abs() < 0.05, "{seconds} s of audio");
}
