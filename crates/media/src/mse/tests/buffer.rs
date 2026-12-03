//! Tests of the coded frame processing (ADR 0048 section 3): ranges,
//! overlaps, offsets, windows, removal, initialization segments and
//! decoder configurations.

use super::*;

#[test]
fn in_order_out_of_order_and_gaps() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s", "v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 2.08)]);
    feed(&mut c, &["v-2.m4s", "v-3.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 4.08)]);

    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-2.m4s", "v-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 1.08), (2.08, 3.08)]);
    feed(&mut c, &["v-3.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 1.08), (2.08, 4.08)]);
    feed(&mut c, &["v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 4.08)]);

    let mut c = core(VIDEO);
    feed(
        &mut c,
        &[
            "v-init.mp4",
            "v-0.m4s",
            "v-1.m4s",
            "v-gap-2.m4s",
            "v-gap-3.m4s",
        ],
    );
    assert_eq!(buffered(&c), vec![(0.08, 2.08), (2.56, 4.56)]);
}

#[test]
fn overlaps_replace_from_the_key_frame() {
    // The same segment twice changes nothing.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s", "v-1.m4s", "v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 2.08)]);
    let frames = c
        .store()
        .lock()
        .unwrap()
        .video
        .as_ref()
        .unwrap()
        .frame_count();
    assert_eq!(frames, 50);
    // Segment 1 again 0.5 s later.
    assert!(c.set_timestamp_offset(500_000));
    feed(&mut c, &["v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 2.58)]);
    // Segment 0 again 0.02 s later.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
    assert!(c.set_timestamp_offset(20_000));
    feed(&mut c, &["v-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 1.1)]);
}

#[test]
fn timestamp_offsets() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    assert!(c.set_timestamp_offset(10_000_000));
    feed(&mut c, &["v-0.m4s"]);
    assert_eq!(buffered(&c), vec![(10.08, 11.08)]);
    assert!(c.set_timestamp_offset(-80_000));
    feed(&mut c, &["v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(1.0, 2.0), (10.08, 11.08)]);
    // Frames before 0 are dropped silently.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    assert!(c.set_timestamp_offset(-5_000_000));
    feed(&mut c, &["v-0.m4s"]);
    assert_eq!(buffered(&c), vec![]);
}

#[test]
fn sequence_mode_appends_segments_one_after_the_other() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    assert!(c.set_mode(AppendMode::Sequence));
    let mut offsets = Vec::new();
    for (name, end) in [
        ("v-2.m4s", 1.0),
        ("v-0.m4s", 2.0),
        ("v-3.m4s", 3.0),
        ("v-1.m4s", 4.0),
    ] {
        feed(&mut c, &[name]);
        offsets.push(c.timestamp_offset());
        assert_eq!(buffered(&c), vec![(0.0, end)], "{name}");
    }
    assert_eq!(offsets, vec![-2_080_000, 920_000, -1_080_000, 1_920_000]);
    // `abort()` keeps the offset; the next segment continues at the end.
    c.reset_parser();
    feed(&mut c, &["v-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.0, 5.0)]);
}

#[test]
fn append_windows_cut_whole_gops() {
    for (start, end, expected) in [
        (500_000, None, vec![(1.08, 2.08)]),
        (0, Some(500_000), vec![(0.08, 0.44)]),
        (500_000, Some(1_500_000), vec![(1.08, 1.48)]),
        (1_100_000, None, vec![]),
        (0, Some(1_080_000), vec![(0.08, 1.08)]),
        (90_000, Some(110_000), vec![]),
    ] {
        let mut c = core(VIDEO);
        feed(&mut c, &["v-init.mp4"]);
        c.set_append_window(start, end);
        feed(&mut c, &["v-0.m4s", "v-1.m4s"]);
        assert_eq!(buffered(&c), expected, "{start} {end:?}");
    }
}

#[test]
fn remove_takes_frames_up_to_the_next_key_frame() {
    for (start, end, expected) in [
        (1_500_000, 2_500_000, vec![(0.08, 1.48), (3.08, 4.08)]),
        (1_080_000, 2_080_000, vec![(0.08, 1.08), (2.08, 4.08)]),
        (0, 2_000_000, vec![(2.08, 4.08)]),
        (2_000_000, i64::MAX, vec![(0.08, 2.0)]),
        (0, i64::MAX, vec![]),
        (1_500_000, 1_520_000, vec![(0.08, 1.48), (2.08, 4.08)]),
        (5_000_000, 6_000_000, vec![(0.08, 4.08)]),
    ] {
        let mut c = core(VIDEO);
        feed(
            &mut c,
            &["v-init.mp4", "v-0.m4s", "v-1.m4s", "v-2.m4s", "v-3.m4s"],
        );
        c.remove(start, end, None);
        assert_eq!(buffered(&c), expected, "remove({start}, {end})");
    }
    // After `remove(0, Infinity)` a media segment needs no new init.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
    c.remove(0, i64::MAX, None);
    feed(&mut c, &["v-1.m4s"]);
    assert_eq!(buffered(&c), vec![(1.08, 2.08)]);
}

#[test]
fn muxed_buffers_and_ended_ranges() {
    let mut c = core(MUXED);
    feed(&mut c, &["av-init.mp4", "av-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.0, 1.019)]);
    feed(&mut c, &["av-1.m4s", "av-2.m4s", "av-3.m4s"]);
    assert_eq!(buffered(&c), vec![(0.0, 4.08)]);
    // The ended extension runs each track to the highest end (the last
    // audio frame's `trun` duration is 512, so both end at 4.08).
    assert_eq!(secs(&c.buffered(true)), vec![(0.0, 4.08)]);
    let mut c = core(MUXED);
    feed(&mut c, &["av-init.mp4", "av-0.m4s"]);
    assert_eq!(secs(&c.buffered(true)), vec![(0.0, 1.08)]);
    // Video and audio apart: the element's intersection.
    let mut v = core(VIDEO);
    let mut a = core(AUDIO);
    feed(
        &mut v,
        &["v-init.mp4", "v-0.m4s", "v-1.m4s", "v-2.m4s", "v-3.m4s"],
    );
    feed(&mut a, &["a-init.mp4", "a-0.m4s", "a-1.m4s", "a-2.m4s"]);
    let (vb, ab) = (v.buffered(false), a.buffered(false));
    assert_eq!(
        secs(&intersect_tracks(&[&vb, &ab], false)),
        vec![(0.08, 3.008)]
    );
    assert_eq!(
        secs(&intersect_tracks(&[&vb, &ab], true)),
        vec![(0.08, 4.08)]
    );
}

#[test]
fn a_start_at_ten_seconds() {
    let mut c = core(MUXED);
    feed(&mut c, &["start10-init.mp4", "start10-0.m4s"]);
    assert_eq!(buffered(&c), vec![(10.0, 11.019)]);
    feed(&mut c, &["start10-1.m4s"]);
    assert_eq!(buffered(&c), vec![(10.0, 12.08)]);
}

#[test]
fn init_segments_must_match_the_type() {
    for (kinds, init) in [
        (VIDEO, "a-init.mp4"),
        (VIDEO, "av-init.mp4"),
        (AUDIO, "av-init.mp4"),
        (MUXED, "v-init.mp4"),
    ] {
        let mut c = core(kinds);
        assert!(
            matches!(
                append(&mut c, &fixture(init)),
                AppendStep::Error(ParseError::TrackMismatch(_))
            ),
            "{init}"
        );
    }
    let mut c = core(VIDEO);
    let AppendStep::Error(ParseError::TrackMismatch(message)) =
        append(&mut c, &fixture("a-init.mp4"))
    else {
        panic!()
    };
    assert_eq!(
        message,
        "audio object type 0x40 does not match what is specified in the mimetype."
    );
    // Another rendition's init segment: a second configuration.
    let mut c = core(VIDEO);
    feed(
        &mut c,
        &["v-init.mp4", "v-0.m4s", "vb-init.mp4", "vb-1.m4s"],
    );
    assert_eq!(buffered(&c), vec![(0.08, 2.08)]);
    let store = c.store().lock().unwrap();
    let video = store.video.as_ref().unwrap();
    let configs: Vec<u32> = video.frames().map(|f| f.config).collect();
    assert_eq!(configs.iter().filter(|&&c| c == 0).count(), 25);
    assert_eq!(configs.iter().filter(|&&c| c == 1).count(), 25);
    assert_eq!(video.config(1).unwrap().natural_size(), Some((480, 360)));
}

#[test]
fn a_broken_segment_buffers_none_of_its_frames() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    assert_eq!(
        append(&mut c, &fixture("v-1-noise.m4s")),
        AppendStep::Error(ParseError::BadSample(TrackKind::Video))
    );
    assert_eq!(buffered(&c), vec![]);
    // The truncated segment buffers its complete frames, and the next
    // append fails.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-1-truncated.m4s"]);
    assert_eq!(buffered(&c), vec![(1.08, 1.48)]);
    assert!(matches!(
        append(&mut c, &fixture("v-2.m4s")),
        AppendStep::Error(_)
    ));
    // A segment before the init segment.
    let mut c = core(VIDEO);
    assert_eq!(
        append(&mut c, &fixture("v-0.m4s")),
        AppendStep::Error(ParseError::MediaBeforeInit)
    );
}

#[test]
fn change_type_needs_a_new_init_segment() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
    c.change_type(VIDEO);
    assert_eq!(
        append(&mut c, &fixture("v-1.m4s")),
        AppendStep::Error(ParseError::MediaBeforeInit)
    );
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
    c.change_type(VIDEO);
    feed(&mut c, &["vb-init.mp4", "vb-1.m4s"]);
    assert_eq!(buffered(&c), vec![(0.08, 2.08)]);
}

/// The decoder configuration of each frame (M15 step 3b2): an init
/// segment appended again after another one (A, B, A; hls.js appends the
/// 720p init segment again after a 540p one) gives A's frames one id, and
/// the frames after each init segment have its configuration.
#[test]
fn the_same_init_segment_again_keeps_its_configuration() {
    let mut c = core(VIDEO);
    feed(
        &mut c,
        &[
            "v-init.mp4",
            "v-0.m4s",
            "vb-init.mp4",
            "vb-1.m4s",
            "v-init.mp4",
            "v-2.m4s",
        ],
    );
    let store = c.store().lock().unwrap();
    let track = store.video.as_ref().unwrap();
    let ids: Vec<u32> = track.frames().map(|f| f.config).collect();
    assert_eq!(ids.len(), 75);
    let (a, b) = (ids[0], ids[25]);
    assert_ne!(a, b);
    assert!(ids[..25].iter().all(|&id| id == a));
    assert!(ids[25..50].iter().all(|&id| id == b));
    assert!(ids[50..].iter().all(|&id| id == a));
    assert_eq!(track.current_config(), Some(a));
    // An init segment without frames after it (B again) is the current
    // configuration until the next one.
    drop(store);
    feed(&mut c, &["vb-init.mp4"]);
    let store = c.store().lock().unwrap();
    assert_eq!(store.video.as_ref().unwrap().current_config(), Some(b));
}

/// Every initialization segment, not only the first, needs a random access
/// point next (MSE "initialization segment received", the step that sets the
/// need random access point flag of each track buffer,
/// <https://w3c.github.io/media-source/#sourcebuffer-init-segment-received>):
/// the frames of a media segment before its first key frame are dropped
/// after a second init segment too, so a GOP never mixes two configurations.
#[test]
fn a_later_init_segment_needs_a_random_access_point() {
    use build::{Sample, Traf};
    let gop = |first: u64, key: bool| {
        let samples = (0..3)
            .map(|i| Sample {
                duration: 3600,
                key: key && i == 0,
                cts: 0,
                size: 8,
            })
            .collect();
        build::segment(&[Traf {
            track: 1,
            tfdt: first * 3600,
            samples,
        }])
    };
    let mut c = core(VIDEO);
    append(&mut c, &build::init_video(90_000, 320, 240));
    append(&mut c, &gop(0, true));
    // The same frames continue the GOP without an init segment between.
    append(&mut c, &gop(3, false));
    assert_eq!(
        c.store()
            .lock()
            .unwrap()
            .video
            .as_ref()
            .unwrap()
            .frame_count(),
        6
    );
    // After an init segment (another size) the frames without a key frame
    // go; the next key frame starts a GOP.
    append(&mut c, &build::init_video(90_000, 480, 360));
    append(&mut c, &gop(6, false));
    append(&mut c, &gop(9, true));
    let store = c.store().lock().unwrap();
    let track = store.video.as_ref().unwrap();
    assert_eq!(track.frame_count(), 9);
    let ids: Vec<u32> = track.frames().map(|f| f.config).collect();
    assert!(ids[..6].iter().all(|&id| id == ids[0]));
    assert!(ids[6..].iter().all(|&id| id != ids[0]));
}

/// hls.js's offset with Mux's first segment (540p: `tfdt` 3840 of 90000,
/// composition offsets down to -850 ticks): in integer microseconds the
/// first frame lands on 0 and the first GOP stays (ADR 0048 section 3).
#[test]
fn hls_js_offset_with_muxs_numbers() {
    let mut c = core(VIDEO);
    append(&mut c, &build::init_video(90_000, 960, 540));
    // Key frame at dts 3840 (cts 0): pts 3840; then frames with the
    // durations 3754 and 850 and negative offsets.
    let samples: Vec<Sample> = (0..48)
        .map(|i| Sample {
            duration: if i % 2 == 0 { 3754 } else { 3753 },
            key: i == 0,
            cts: if i == 0 { 0 } else { -850 + (i % 3) * 400 },
            size: 40,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 3840,
        samples,
    }]);
    let offset = seconds_to_us(-0.042_666_7).unwrap();
    assert!(c.set_timestamp_offset(offset));
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    let b = c.buffered(false);
    assert_eq!(b.first().map(|r| r.0), Some(0));
    let frames = c
        .store()
        .lock()
        .unwrap()
        .video
        .as_ref()
        .unwrap()
        .frame_count();
    assert!(frames > 40, "{frames}");
    // Floating point seconds would have put it at -3.3e-9 s and dropped the
    // GOP.
    let float = std::hint::black_box(3840.0 / 90_000.0) - 0.042_666_7;
    assert!(float < 0.0);
}

/// An offset that puts the first frame 1 to 3 µs below 0 drops its GOP
/// (the window starts at 0).
#[test]
fn a_first_frame_just_below_zero_drops_its_gop() {
    // Measured (`offset-just-below-zero`): offsets of -0.080001 to
    // -0.080003 s drop the first GOP; -0.08 and -0.0800005 (half a
    // microsecond) keep it.
    for (offset, expected) in [
        (-0.08, (0.0, 2.0)),
        (-0.080_000_5, (0.0, 2.0)),
        (-0.080_001, (1.0, 2.0)),
        (-0.080_002, (1.0, 2.0)),
        (-0.080_003, (1.0, 2.0)),
    ] {
        let mut c = core(VIDEO);
        feed(&mut c, &["v-init.mp4"]);
        assert!(c.set_timestamp_offset(seconds_to_us(offset).unwrap()));
        feed(&mut c, &["v-0.m4s", "v-1.m4s"]);
        assert_eq!(buffered(&c), vec![expected], "{offset}");
    }
}

/// An audio frame across the window start is trimmed; an audio segment
/// over another keeps the older frames that the new ones start inside;
/// gaps up to one audio frame (21.3 ms) join (measured,
/// `audio-window-and-overlap`).
#[test]
fn audio_trims_overlaps_and_gaps() {
    for (start, expected) in [(10_000, 0.01), (30_000, 0.03)] {
        let mut c = core(AUDIO);
        feed(&mut c, &["a-init.mp4"]);
        c.set_append_window(start, None);
        feed(&mut c, &["a-0.m4s"]);
        assert_eq!(buffered(&c), vec![(expected, 1.003)]);
    }
    let mut c = core(AUDIO);
    feed(&mut c, &["a-init.mp4", "a-0.m4s"]);
    assert!(c.set_timestamp_offset(10_000));
    feed(&mut c, &["a-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.0, 1.013)]);
    for (gap, joined) in [
        (20_000, true),
        (21_000, true),
        (22_000, false),
        (30_000, false),
    ] {
        let mut c = core(AUDIO);
        feed(&mut c, &["a-init.mp4", "a-0.m4s"]);
        assert!(c.set_timestamp_offset(gap));
        feed(&mut c, &["a-1.m4s"]);
        assert_eq!(buffered(&c).len(), if joined { 1 } else { 2 }, "{gap}");
    }
    // Video frames of 40 ms: 0.04 joins, 0.041 does not.
    for (gap, joined) in [(40_000, true), (41_000, false)] {
        let mut c = core(VIDEO);
        feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
        assert!(c.set_timestamp_offset(gap));
        feed(&mut c, &["v-1.m4s"]);
        assert_eq!(buffered(&c).len(), if joined { 1 } else { 2 }, "{gap}");
    }
}

/// An edit list shifts the frames by its `media_time`; a `mehd` gives the
/// duration (measured, `init-edit-list-and-mehd`).
#[test]
fn edit_lists_and_fragment_durations() {
    let init = fixture("v-init.mp4");
    // The moov's trak: insert `edts` with one `elst` entry (media_time
    // 7200 of 90000) after its `tkhd`.
    let mut c = core(VIDEO);
    append(&mut c, &build::with_edit_list(&init, 7200));
    feed(&mut c, &["v-0.m4s"]);
    assert_eq!(buffered(&c), vec![(0.0, 1.0)]);
    let (out, _, _) = parse_all(&[&build::with_mehd(&init, 5000)]);
    let Parsed::Init(parsed) = &out[0] else {
        panic!()
    };
    assert_eq!(parsed.duration_us, Some(5_000_000));
}
