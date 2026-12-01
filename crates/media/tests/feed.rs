//! The packet feed of Media Source Extensions (M15 step 3b1, ADR 0048
//! section 6): a pipeline over the track buffers of `swb_media::mse` plays
//! the frames and samples that the demuxer path gives for the same stream,
//! keeps the GOP it started when the page appends over it, waits at the end
//! of the data and before a gap (no pending work, no watchdog), goes on
//! after an append, drains after `endOfStream()`, and ends its threads at a
//! close while it waits.
#![cfg(feature = "ffmpeg")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::driver::{TestWaker, options, settle, settle_update, wait_until};
use common::feed::{
    Shown, append, core, demuxed, fed_to_end, filled, mse_bytes, note_frame, play, source,
};
use swb_media::mse::{AppendStep, ByteLease, SourceBufferCore, TypeKinds};
use swb_media::pipeline::{Pipeline, PipelineSlots, Report};

/// The frames and the samples that the feed plays are those of the demuxer
/// path (FFmpeg's demuxer and its decoders) for the test streams: the same
/// frames at the same times, the same samples (the decoders come from the
/// configuration bytes of the init segment, ADR 0048 section 6; the unit
/// test `decoders_from_configuration_give_the_frames_of_the_demuxer` compares
/// the pixels with one color conversion). The pixels differ by the color
/// rule only: an untagged stream is BT.709 in a media source (Chromium).
#[test]
fn the_feed_plays_the_frames_and_samples_of_the_demuxer_path() {
    for (stream, video, audio, end) in [
        ("v", true, false, 4_080_000),
        ("a", false, true, 4_011_000),
        ("av", true, true, 4_091_000),
    ] {
        let segments = [0, 1, 2, 3];
        let reference = demuxed(stream, &segments);
        let c = filled(stream, &segments);
        let fed = fed_to_end(&c, video, audio, end);
        let times = |s: &Shown| s.frames.iter().map(|f| f.0).collect::<Vec<_>>();
        assert_eq!(times(&fed), times(&reference), "{stream}: frames");
        if video {
            assert_eq!(fed.frames.len(), 100, "{stream}: every frame shows once");
        }
        // The samples of the demuxer path, from the time of its first
        // sample (both start at 0).
        assert!(!fed.samples.is_empty() || !audio, "{stream}");
        let n = fed.samples.len().min(reference.samples.len());
        assert!(
            n + 2 * 1024 >= reference.samples.len(),
            "{stream}: {} of {} samples",
            fed.samples.len(),
            reference.samples.len()
        );
        assert!(
            fed.samples[..n] == reference.samples[..n],
            "{stream}: the samples differ"
        );
    }
}

/// The feed waits at the end of the buffered data: the clock stops where
/// the decoded frames end (the decoder holds the last frames back), the
/// pipeline has no pending work and the watchdog does not fail it; an
/// append lets it go on, without an error (ADR 0048 section 6).
#[test]
fn the_feed_waits_for_appends_and_goes_on() {
    let mut c = filled("v", &[0]);
    let waker = Arc::new(TestWaker::default());
    let mut o = options(&waker);
    o.stall_limit = Duration::from_millis(300);
    let mut p = Pipeline::open_feed(source(&c, true, false), None, o);
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, i64::MAX, &mut shown);
    let stop = shown.stop.expect("the clock stops");
    assert!(p.is_underrun(), "{:?}", shown.reports);
    // Two frames short of the end of the data (1.08 s): the decoder holds
    // them back without a drain.
    assert!((900_000..=1_000_000).contains(&stop), "stopped at {stop}");
    // Waits for the page: no pending work, and no failure after the
    // no-progress limit (several times over), also when 30 s of page time
    // pass in virtual time.
    assert!(!p.has_pending_work());
    std::thread::sleep(Duration::from_millis(1_000));
    let now = now + 30_000_000;
    let reports = p.update(now);
    assert!(
        !reports.iter().any(|r| matches!(r, Report::Error(_))),
        "{reports:?}"
    );
    assert!(!p.is_failed());
    assert_eq!(p.position(), stop);
    // The append: the feed decodes it at the same clock time (pending work
    // meanwhile), playback resumes and stops again near the new end.
    append(&mut c, "v-1.m4s");
    settle(&p, &waker);
    let mut more = Shown::default();
    play(&mut p, &waker, now, i64::MAX, &mut more);
    assert!(
        more.reports
            .iter()
            .any(|r| matches!(r, Report::Resumed { .. })),
        "{:?}",
        more.reports
    );
    let stop = more.stop.expect("stops again");
    assert!((1_900_000..=2_000_000).contains(&stop), "stopped at {stop}");
    assert!(!p.is_failed());
    // The frames came in order, each once (the second playback starts with
    // the frame that shows).
    let mut all: Vec<(i64, u64)> = shown.frames.iter().chain(&more.frames).copied().collect();
    all.dedup();
    assert!(all.windows(2).all(|w| w[0].0 < w[1].0), "{all:?}");
    assert_eq!(all.len(), 48);
}

/// The same in real time: an owner that updates on the wall clock and never
/// waits for the pipeline. The feed waits for the page for 3 times the
/// no-progress limit; the append lets playback go on, no error.
#[test]
fn a_stall_in_real_time_then_an_append() {
    let mut c = filled("v", &[0]);
    let waker = Arc::new(TestWaker::default());
    let mut o = options(&waker);
    o.stall_limit = Duration::from_millis(300);
    let mut p = Pipeline::open_feed(source(&c, true, false), None, o);
    let started = Instant::now();
    let now = || i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX);
    let mut reports = Vec::new();
    p.play(now());
    let poll = |p: &mut Pipeline, reports: &mut Vec<Report>, until: Duration| {
        let end = Instant::now() + until;
        while Instant::now() < end {
            reports.extend(p.update(now()));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // 1 s of data, then 0.9 s of waiting: 3 times the limit.
    poll(&mut p, &mut reports, Duration::from_millis(1_900));
    assert!(p.is_underrun(), "{reports:?}");
    let stop = p.position();
    assert!((900_000..=1_000_000).contains(&stop), "{stop}");
    append(&mut c, "v-1.m4s");
    poll(&mut p, &mut reports, Duration::from_millis(600));
    assert!(
        reports.iter().any(|r| matches!(r, Report::Resumed { .. })),
        "{reports:?}"
    );
    assert!(p.position() > stop + 300_000, "{}", p.position());
    assert!(
        !reports.iter().any(|r| matches!(r, Report::Error(_))),
        "{reports:?}"
    );
}

/// A gap of more than a frame duration stops playback before it, and the
/// feed never skips it, also after `endOfStream()`; an append that fills it
/// lets playback go on (ADR 0048 section 6).
#[test]
fn the_feed_never_skips_a_gap() {
    let mut c = core("v");
    for name in [
        "v-init.mp4",
        "v-0.m4s",
        "v-1.m4s",
        "v-gap-2.m4s",
        "v-gap-3.m4s",
    ] {
        append(&mut c, name);
    }
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), Some(4_560_000), options(&waker));
    p.set_feed_ended(true);
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, i64::MAX, &mut shown);
    let stop = shown.stop.expect("stops before the gap");
    assert!(!p.is_ended());
    assert!((1_900_000..=2_000_000).contains(&stop), "stopped at {stop}");
    // Long after: still there, no error.
    let reports = p.update(now + 6_000_000);
    assert!(
        !reports
            .iter()
            .any(|r| matches!(r, Report::Error(_) | Report::Ended { .. }))
    );
    // The page fills the gap with segment 2 of `v` (2.08 to 3.08; it
    // replaces the GOP of `v-gap-2` that it overlaps): playback goes on.
    append(&mut c, "v-2.m4s");
    let mut more = Shown::default();
    play(&mut p, &waker, now + 6_000_000, i64::MAX, &mut more);
    assert!(
        more.frames.iter().any(|f| f.0 >= 2_080_000),
        "{:?}",
        more.frames
    );
}

/// The GOP rule (ADR 0048 section 6): an append over the GOP that the feed
/// has started does not change what plays until that GOP ends; the GOP after
/// it comes from the current track buffer.
#[test]
fn the_feed_finishes_the_gop_it_started() {
    let reference = {
        let c = filled("v", &[0, 1, 2]);
        let waker = Arc::new(TestWaker::default());
        let mut p = Pipeline::open_feed(source(&c, true, false), None, options(&waker));
        let mut shown = Shown::default();
        play(&mut p, &waker, 0, i64::MAX, &mut shown);
        shown.frames
    };
    let mut c = filled("v", &[0, 1, 2]);
    let waker = Arc::new(TestWaker::default());
    let mut o = options(&waker);
    // A small packet queue: the feed is in the middle of the GOP of 1.08 to
    // 2.08 at 1.2 s (it has not read that GOP's last frames).
    o.packet_bytes = 6 * 1024;
    let mut p = Pipeline::open_feed(source(&c, true, false), None, o);
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, 1_200_000, &mut shown);
    // Segment 0 (other pictures) over that GOP.
    assert!(c.set_timestamp_offset(1_000_000));
    append(&mut c, "v-0.m4s");
    play(&mut p, &waker, now, i64::MAX, &mut shown);
    assert_eq!(shown.frames, reference);
    // Without the GOP rule the pictures of segment 0 would show from the
    // frame after the queue's: the same append before the GOP starts shows
    // them.
    let mut c = filled("v", &[0, 1, 2]);
    assert!(c.set_timestamp_offset(1_000_000));
    append(&mut c, "v-0.m4s");
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), None, options(&waker));
    let mut other = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut other);
    assert_eq!(other.frames.len(), reference.len());
    assert_ne!(other.frames, reference);
}

/// A GOP that grows after the feed copied it (an append whose task ended in
/// the middle of the GOP) is played whole: the frames are those of the
/// demuxer path (review of step 3b1, finding 1).
#[test]
fn the_feed_plays_a_gop_that_grows() {
    let reference = demuxed("v", &[0]);
    assert_eq!(reference.frames.len(), 25);
    let mut c = core("v");
    append(&mut c, "v-init.mp4");
    let bytes = mse_bytes("v-0.m4s");
    c.prepare_append(bytes.len(), 0).expect("fits");
    c.begin_append(bytes);
    assert_eq!(c.run(10), AppendStep::More);
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), Some(1_080_000), options(&waker));
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, i64::MAX, &mut shown);
    while c.run(10) == AppendStep::More {}
    p.set_feed_ended(true);
    play(&mut p, &waker, now, i64::MAX, &mut shown);
    let times = |s: &Shown| s.frames.iter().map(|f| f.0).collect::<Vec<_>>();
    assert_eq!(times(&shown), times(&reference), "{:?}", shown.stop);
    assert!(p.is_ended(), "{:?}", shown.reports);
}

/// Reopening (ADR 0048 section 6): after `endOfStream()` the feed drains
/// its decoder at the end of the data; when the source opens again and an
/// append brings more data, the feed flushes the decoder and goes on from
/// the end of the GOP it fed last, like a seek to its position: every frame
/// once, in order, and playback goes on to the new end.
#[test]
fn a_drained_feed_goes_on_after_a_reopen() {
    let mut c = filled("v", &[0]);
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), Some(1_080_000), options(&waker));
    p.set_feed_ended(true);
    let mut reports = Vec::new();
    settle_update(&mut p, &waker, 0, &mut reports);
    // The source opens again (an append on an `ended` source), with more
    // data and a longer duration.
    p.set_feed_ended(false);
    p.set_duration(None);
    append(&mut c, "v-1.m4s");
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    let times: Vec<i64> = shown.frames.iter().map(|f| f.0).collect();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    // Every frame up to the two that the decoder holds back.
    assert_eq!(times.len(), 48, "{times:?}");
    assert_eq!(shown.stop, Some(1_960_000));
    assert!(!p.is_failed());
}

/// An audio frame that the append window cut (`Frame::trim_us`, ADR 0048
/// section 3): its packet keeps the whole frame, and the decoder drops the
/// samples before the window start. The samples equal those of the whole
/// stream from 0.01 s on.
#[test]
fn the_decoder_drops_the_trimmed_audio() {
    let whole = filled("a", &[0]);
    let mut cut = core("a");
    append(&mut cut, "a-init.mp4");
    cut.set_append_window(10_000, None);
    append(&mut cut, "a-0.m4s");
    assert_eq!(cut.buffered(false), [(10_000, 1_002_667)]);
    let samples = |c: &SourceBufferCore| {
        let waker = Arc::new(TestWaker::default());
        let mut p = Pipeline::open_feed(source(c, false, true), Some(1_002_667), options(&waker));
        p.set_feed_ended(true);
        let mut shown = Shown::default();
        play(&mut p, &waker, 0, i64::MAX, &mut shown);
        assert!(p.is_ended(), "{:?}", shown.reports);
        shown.samples
    };
    let (whole, cut) = (samples(&whole), samples(&cut));
    // 0.01 s at 48 kHz, stereo.
    let skip = 480 * 2;
    assert!(cut.len() > 40_000);
    assert!(
        whole.get(skip..skip + cut.len()) == Some(cut.as_slice()),
        "{} and {} samples",
        whole.len(),
        cut.len()
    );
}

/// A close while the feed waits for an append ends its threads (the wait's
/// predicate has the pipeline's commands).
#[test]
fn a_close_ends_a_waiting_feed() {
    let c = filled("av", &[0]);
    let waker = Arc::new(TestWaker::default());
    let mut o = options(&waker);
    let slots = PipelineSlots::new(1);
    o.slots = slots.clone();
    let mut p = Pipeline::open_feed(source(&c, true, true), None, o);
    let mut shown = Shown::default();
    play(&mut p, &waker, 0, i64::MAX, &mut shown);
    assert!(!p.has_pending_work());
    assert!(slots.live_threads() > 0);
    p.close();
    wait_until("the feed's threads end", || slots.live_threads() == 0);
    assert_eq!(slots.open_count(), 0);
}

/// A removal of the data that the feed is at: the feed finishes what it
/// copied and then waits (the data after it went); no panic, no error.
#[test]
fn a_removal_under_the_feed() {
    let mut c = filled("v", &[0, 1, 2, 3]);
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), None, options(&waker));
    let mut shown = Shown::default();
    let now = play(&mut p, &waker, 0, 1_200_000, &mut shown);
    c.remove(0, 4_080_000, None);
    play(&mut p, &waker, now, i64::MAX, &mut shown);
    assert!(!p.is_failed());
    // The GOPs that the feed had started (it reads up to 2 s of packets
    // ahead) play to their end; nothing after them.
    let stop = shown.stop.expect("stops");
    assert!(
        (1_900_000..=4_000_000).contains(&stop) && !p.is_ended(),
        "stopped at {stop}"
    );
    // A seek into the empty buffer waits; the data comes back and the seek
    // ends.
    p.seek(500_000);
    let mut reports = Vec::new();
    settle_update(&mut p, &waker, now, &mut reports);
    assert!(!reports.iter().any(|r| matches!(r, Report::SeekDone { .. })));
    append(&mut c, "v-0.m4s");
    settle_update(&mut p, &waker, now, &mut reports);
    assert!(
        reports
            .iter()
            .any(|r| matches!(r, Report::SeekDone { media_us: 500_000 })),
        "{reports:?}"
    );
}

/// A lease that counts the bytes charged to it.
#[derive(Debug, Default)]
struct CountingLease(AtomicUsize);

impl ByteLease for CountingLease {
    fn try_grow(&self, bytes: usize) -> bool {
        self.0.fetch_add(bytes, Ordering::Relaxed);
        true
    }

    fn grow(&self, bytes: usize) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }

    fn shrink(&self, bytes: usize) {
        self.0.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// ADR 0048 sections 6 and 8: the feed's copy of the GOP it started keeps
/// those frames alive after they leave the track buffer (a removal), and
/// their bytes stay charged to the page's budget until the copy goes (here:
/// the pipeline closes). At most one GOP per track.
#[test]
fn the_feeds_copy_stays_charged_until_it_goes() {
    let lease = Arc::new(CountingLease::default());
    let mut c = SourceBufferCore::new(
        TypeKinds {
            video: true,
            audio: false,
        },
        Arc::clone(&lease) as Arc<dyn ByteLease>,
    );
    for name in ["v-init.mp4", "v-0.m4s", "v-1.m4s"] {
        append(&mut c, name);
    }
    let all = lease.0.load(Ordering::Relaxed);
    let waker = Arc::new(TestWaker::default());
    let mut o = options(&waker);
    // A small packet queue: the feed stops in the middle of the first GOP.
    o.packet_bytes = 4 * 1024;
    let mut p = Pipeline::open_feed(source(&c, true, false), None, o);
    let mut reports = Vec::new();
    settle_update(&mut p, &waker, 0, &mut reports);
    c.remove(0, i64::MAX, None);
    assert_eq!(c.used_bytes(), 0);
    let held = lease.0.load(Ordering::Relaxed);
    // The rest of the first GOP (25 frames of about 1 KB): not all of the
    // data, not nothing.
    assert!(held > 0 && held < all / 2, "{held} of {all}");
    p.close();
    wait_until("the copy goes", || lease.0.load(Ordering::Relaxed) == 0);
}

/// A seek to a time within the frames that the decoder holds back at the
/// end of the data (the test stream's last two frames, 2.0 and 2.04 s, with
/// data to 2.08 s) waits for more data (ADR 0048 section 6); a frame at the
/// target ends the seek without a later frame; after `endOfStream()` the
/// decoder drains and every seek ends.
#[test]
fn a_seek_near_the_end_of_the_data_waits() {
    let c = filled("v", &[0, 1]);
    for (target, done, ended) in [
        (1_900_000, Some(1_880_000), false),
        (1_960_000, Some(1_960_000), false),
        (2_000_000, None, false),
        (2_010_000, None, false),
        (2_010_000, Some(2_000_000), true),
    ] {
        let waker = Arc::new(TestWaker::default());
        let mut p = Pipeline::open_feed(source(&c, true, false), Some(2_080_000), options(&waker));
        p.set_feed_ended(ended);
        let mut reports = Vec::new();
        settle_update(&mut p, &waker, 0, &mut reports);
        p.seek(target);
        settle_update(&mut p, &waker, 0, &mut reports);
        let seeked = reports
            .iter()
            .any(|r| matches!(r, Report::SeekDone { media_us } if *media_us == target));
        assert_eq!(seeked, done.is_some(), "{target}: {reports:?}");
        if let Some(pts) = done {
            assert_eq!(p.current_frame().map(|f| f.pts_us), Some(pts), "{target}");
        }
    }
}

/// A restart of the feed at the random access point of a GOP that starts
/// before the end of the frames given out (a rendition switch after a
/// removal, ADR 0048 section 6, review of step 3c, finding 1) decodes the
/// frames before that end and does not show them again: a paused video's
/// current frame never goes back in time, and its time and pixels stay.
#[test]
fn a_restart_does_not_show_the_frames_again() {
    let mut c = filled("v", &[0, 1]);
    // The GOP of 1.08 s loses its end before the feed copies it.
    c.remove(1_760_000, 2_080_000, None);
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open_feed(source(&c, true, false), None, options(&waker));
    let mut reports = Vec::new();
    settle_update(&mut p, &waker, 0, &mut reports);
    p.seek(1_280_000);
    settle_update(&mut p, &waker, 0, &mut reports);
    let mut shown = Shown::default();
    note_frame(&p, &mut shown);
    let before = shown.frames.clone();
    assert_eq!(before.len(), 1, "{reports:?}");
    assert_eq!(before[0].0, 1_280_000, "{reports:?}");
    // The same GOP again, 20 ms earlier (its first frame overlaps the old
    // GOP's key frame, so the old GOP goes whole): the feed restarts in it
    // (nothing follows the frames that it gave out), and the frames of 1.06
    // to 1.76 s are not shown again. Before the fix the last of them at or
    // before 1.28 s, the one at 1.26 s, became the current frame.
    assert!(c.set_timestamp_offset(-20_000));
    append(&mut c, "v-1.m4s");
    settle_update(&mut p, &waker, 0, &mut reports);
    note_frame(&p, &mut shown);
    assert_eq!(shown.frames, before, "{reports:?}");
    assert!(!p.is_failed());
    // Playing on shows the new GOP's frames after the end (1.76 s), in order.
    play(&mut p, &waker, 0, 2_000_000, &mut shown);
    let times = shown.times();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    assert!(times.contains(&1_780_000), "{times:?}");
}
