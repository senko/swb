//! The end of a live stream by close (M16 step 2b, ADR 0047 "Implementation
//! notes (M16 step 2b)"): a stream that tells no duration (a server without a
//! length) has one when its byte source ends: the pipeline reports
//! `Duration` (the owner fires `durationchange`) before the playback reaches
//! the end, and `Ended` follows at that duration. The committed test streams
//! (`fixtures/media/live-mp3.mp3`, `live-aac.aac`) are the inputs.
#![cfg(feature = "ffmpeg")]

mod common;

use std::sync::Arc;

use common::driver::{TestWaker, options, play_virtual};
use common::fixture_bytes;
use swb_media::pipeline::{Pipeline, Report, SourceOpener};

/// Plays the stream `name` (a source that cannot seek and has no size) to
/// its end in virtual time.
fn play_stream(name: &str) -> (Pipeline, common::driver::Played) {
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open(
        SourceOpener::memory(fixture_bytes(name), false),
        options(&waker),
    );
    let played = play_virtual(&mut p, &waker, 0, i64::MAX);
    (p, played)
}

fn index_of(reports: &[Report], f: impl Fn(&Report) -> bool) -> Option<usize> {
    reports.iter().position(f)
}

#[test]
fn a_stream_that_closes_reports_its_duration_and_then_ends() {
    for (name, expect_s) in [("live-mp3.mp3", 60.0), ("live-aac.aac", 60.0)] {
        let (p, played) = play_stream(name);
        assert!(
            p.metadata().expect("metadata").info.duration_us.is_some(),
            "{name}: the duration is known at the end"
        );
        let duration = played
            .reports
            .iter()
            .find_map(|r| match r {
                Report::Duration { duration_us } => Some(*duration_us),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name}: no Duration report: {:?}", played.reports));
        let seconds = duration as f64 / 1e6;
        assert!(
            (seconds - expect_s).abs() < 0.2,
            "{name}: duration {seconds} s"
        );
        let end = played
            .ended
            .unwrap_or_else(|| panic!("{name}: no end: {:?}", played.reports));
        assert_eq!(end, duration, "{name}: the end is the duration");
        // The duration comes first, and only once.
        let at_duration = index_of(&played.reports, |r| matches!(r, Report::Duration { .. }))
            .expect("a duration");
        let at_end =
            index_of(&played.reports, |r| matches!(r, Report::Ended { .. })).expect("an end");
        assert!(at_duration < at_end, "{name}");
        assert_eq!(
            played
                .reports
                .iter()
                .filter(|r| matches!(r, Report::Duration { .. }))
                .count(),
            1
        );
        // The media time has not reached the end when it is reported: the
        // timeupdates before it are on the way (at least one of the
        // last seconds comes after).
        let last_before = played
            .reports
            .iter()
            .take(at_duration)
            .filter_map(|r| match r {
                Report::TimeUpdate { media_us } => Some(*media_us),
                _ => None,
            })
            .next_back()
            .unwrap_or(0);
        assert!(last_before < duration, "{name}: {last_before} {duration}");
        assert_eq!(p.metadata().and_then(|m| m.timeline.duration_us), Some(end));
    }
}

#[test]
fn a_file_with_a_duration_reports_none_at_its_end() {
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open(
        SourceOpener::memory(fixture_bytes("mp4-h264-high-aac.mp4"), false),
        options(&waker),
    );
    let played = play_virtual(&mut p, &waker, 0, i64::MAX);
    assert_eq!(played.ended, Some(2_000_000));
    assert!(
        !played
            .reports
            .iter()
            .any(|r| matches!(r, Report::Duration { .. })),
        "{:?}",
        played.reports
    );
}
