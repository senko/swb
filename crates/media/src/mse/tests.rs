//! Tests of the segment parser and the coded frame processing on the test
//! streams of `fixtures/media/mse/` (their frame tables against
//! `tests/data/mse-frames.txt`, recorded once from
//! `tools/media/mp4info.py --packets`) and on streams that the tests build
//! (Mux's time stamps, limits, layouts that the test streams lack). The
//! expected ranges are Chromium 148's (diagnosis 9.3 and the probe files
//! `mse-*.json`).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use super::lease::test_lease::Counting;
use super::*;

pub(crate) mod build;
mod work;

use build::{Sample, Traf};

const FRAMES: &str = include_str!("../../tests/data/mse-frames.txt");

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/media/mse")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn init_of(name: &str) -> &'static str {
    if name.starts_with("v-") {
        return "v-init.mp4";
    }
    for (prefix, init) in [
        ("vb-", "vb-init.mp4"),
        ("av-", "av-init.mp4"),
        ("a-", "a-init.mp4"),
        ("start10-", "start10-init.mp4"),
        ("hls-video-", "hls-video-init.mp4"),
        ("hls-audio-", "hls-audio-init.mp4"),
    ] {
        if name.starts_with(prefix) {
            return init;
        }
    }
    panic!("no init segment for {name}")
}

/// Parses `parts` one after the other (each a separate call).
fn parse_all(parts: &[&[u8]]) -> (Vec<Parsed>, Result<(), ParseError>, SegmentParser) {
    let mut parser = SegmentParser::new();
    let mut out = Vec::new();
    for part in parts {
        let mut rest: &[u8] = part;
        loop {
            match parser.parse(rest, usize::MAX, &mut out) {
                Ok(n) => {
                    rest = &rest[n..];
                    if rest.is_empty() && !parser.has_ready_frames() {
                        break;
                    }
                }
                Err(e) => return (out, Err(e), parser),
            }
        }
    }
    (out, Ok(()), parser)
}

fn frames_of(out: &[Parsed]) -> Vec<&ParsedFrame> {
    out.iter()
        .filter_map(|p| match p {
            Parsed::Frame(f) => Some(f),
            _ => None,
        })
        .collect()
}

#[test]
fn every_test_segment_gives_the_frame_table_of_ffprobe() {
    let mut files: Vec<&str> = FRAMES
        .lines()
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    files.dedup();
    assert_eq!(files.len(), 28);
    for file in files {
        let init = fixture(init_of(file));
        let segment = fixture(file);
        let (out, result, _) = parse_all(&[&init, &segment]);
        result.unwrap_or_else(|e| panic!("{file}: {e}"));
        let Parsed::Init(parsed_init) = &out[0] else {
            panic!("{file}: no init")
        };
        let frames = frames_of(&out);
        for (stream, track) in parsed_init.tracks.iter().enumerate() {
            let expected: Vec<(i64, i64, usize, bool)> = FRAMES
                .lines()
                .filter(|l| l.starts_with(&format!("{file} {stream} ")))
                .map(|l| {
                    let f: Vec<&str> = l.split(' ').collect();
                    (
                        f[2].parse().unwrap(),
                        f[3].parse().unwrap(),
                        f[4].parse().unwrap(),
                        f[5] == "1",
                    )
                })
                .collect();
            let got: Vec<(i64, i64, usize, bool)> = frames
                .iter()
                .filter(|f| f.kind == track.kind)
                .map(|f| (f.dts, f.pts, f.data.len(), f.key))
                .collect();
            assert_eq!(got, expected, "{file} stream {stream}");
        }
    }
}

#[test]
fn the_init_segments_give_their_tracks() {
    let (out, result, _) = parse_all(&[&fixture("av-init.mp4")]);
    result.unwrap();
    let Parsed::Init(init) = &out[0] else {
        panic!()
    };
    assert_eq!(init.tracks.len(), 2);
    let video = init.track(TrackKind::Video).unwrap();
    assert_eq!(video.timescale, 90_000);
    assert_eq!(video.natural_size(), Some((320, 240)));
    let EntryDetail::Video {
        nal_length_size, ..
    } = video.detail
    else {
        panic!()
    };
    assert_eq!(nal_length_size, 4);
    let audio = init.track(TrackKind::Audio).unwrap();
    assert_eq!(audio.timescale, 48_000);
    let EntryDetail::Audio {
        object_type,
        audio_object_type,
        channels,
        sample_rate,
    } = audio.detail
    else {
        panic!()
    };
    assert_eq!(
        (object_type, audio_object_type, channels, sample_rate),
        (0x40, 2, 2, 48_000)
    );
    assert_eq!(init.duration_us, None);
    let (out, _, _) = parse_all(&[&fixture("vb-init.mp4")]);
    let Parsed::Init(init) = &out[0] else {
        panic!()
    };
    assert_eq!(
        init.track(TrackKind::Video).unwrap().natural_size(),
        Some((480, 360))
    );
}

/// The frames of a segment split at every byte are the frames of the whole
/// segment (partial boxes held between appends).
#[test]
fn every_split_point_gives_the_same_frames() {
    let whole: Vec<u8> = [fixture("a-init.mp4"), fixture("a-0.m4s")].concat();
    let (expected, result, _) = parse_all(&[&whole]);
    result.unwrap();
    for split in 0..=whole.len() {
        let (a, b) = whole.split_at(split);
        let (out, result, parser) = parse_all(&[a, b]);
        result.unwrap();
        assert_eq!(out, expected, "split at {split}");
        assert_eq!(parser.held_bytes(), 0);
    }
    // Video in three parts, at a stride.
    let whole: Vec<u8> = [fixture("v-init.mp4"), fixture("v-0.m4s")].concat();
    let (expected, _, _) = parse_all(&[&whole]);
    for first in (0..whole.len()).step_by(97) {
        for second in (first..whole.len()).step_by(1031) {
            let (out, result, _) =
                parse_all(&[&whole[..first], &whole[first..second], &whole[second..]]);
            result.unwrap();
            assert_eq!(out, expected, "split at {first}, {second}");
        }
    }
}

#[test]
fn the_frame_limit_stops_the_parser_and_it_goes_on() {
    let whole: Vec<u8> = [fixture("v-init.mp4"), fixture("v-0.m4s")].concat();
    let (expected, _, _) = parse_all(&[&whole]);
    let mut parser = SegmentParser::new();
    let mut out = Vec::new();
    let mut rest: &[u8] = &whole;
    let mut calls = 0;
    while !rest.is_empty() || parser.has_ready_frames() {
        let n = parser.parse(rest, 3, &mut out).unwrap();
        rest = &rest[n..];
        calls += 1;
        assert!(calls < 100);
    }
    assert_eq!(out, expected);
    assert!(calls >= 9, "{calls}");
}

#[test]
fn broken_segments() {
    let init = fixture("v-init.mp4");
    // Noise in the mdat: the NAL unit lengths of samples 11 and 12 (from
    // 0) do not fill them.
    let (out, result, _) = parse_all(&[&init, &fixture("v-1-noise.m4s")]);
    assert_eq!(result, Err(ParseError::BadSample(TrackKind::Video)));
    assert_eq!(frames_of(&out).len(), 11);
    // The mdat cut in half: 10 complete frames (Chromium buffers [1.08,
    // 1.48]), the rest waits.
    let (out, result, parser) = parse_all(&[&init, &fixture("v-1-truncated.m4s")]);
    result.unwrap();
    assert_eq!(frames_of(&out).len(), 10);
    assert!(parser.in_media_segment());
    assert!(parser.held_bytes() < 2_000, "{}", parser.held_bytes());
    // A moof that claims 16 MiB: it waits and holds the bytes.
    let bad = fixture("v-1-badsize.m4s");
    let (out, result, parser) = parse_all(&[&init, &bad]);
    result.unwrap();
    assert_eq!(frames_of(&out).len(), 0);
    assert_eq!(parser.held_bytes(), bad.len());
    // A media segment before the init segment; garbage; zeros.
    assert_eq!(
        parse_all(&[&fixture("v-0.m4s")]).1,
        Err(ParseError::MediaBeforeInit)
    );
    assert!(matches!(
        parse_all(&[&[0x55; 4096]]).1,
        Err(ParseError::UnknownBox(_))
    ));
    assert!(matches!(
        parse_all(&[&[0; 4096]]).1,
        Err(ParseError::BoxSize(_, 0))
    ));
}

#[test]
fn abort_drops_the_partial_segment_and_the_rest_fails() {
    let init = fixture("v-init.mp4");
    let seg = fixture("v-0.m4s");
    let mut parser = SegmentParser::new();
    let mut out = Vec::new();
    parser.parse(&init, usize::MAX, &mut out).unwrap();
    parser.parse(&seg[..5000], usize::MAX, &mut out).unwrap();
    assert!(parser.in_media_segment());
    parser.reset();
    assert!(!parser.in_media_segment());
    assert!(parser.parse(&seg[5000..], usize::MAX, &mut out).is_err());
    // After a reset a whole media segment parses (the init stays).
    parser.reset();
    let n = frames_of(&out).len();
    parser.parse(&seg, usize::MAX, &mut out).unwrap();
    assert_eq!(frames_of(&out).len(), n + 25);
}

#[test]
fn the_nal_unit_check() {
    use super::parser::check_nal_units;
    assert!(check_nal_units(&[0, 0, 0, 1, 0x65], 4).is_ok());
    assert!(check_nal_units(&[0, 0, 0, 1, 0x65, 0, 0, 0, 2, 0x41, 0], 4).is_ok());
    assert!(check_nal_units(&[], 4).is_err());
    assert!(check_nal_units(&[0, 0, 0, 2, 0x65], 4).is_err());
    assert!(check_nal_units(&[0, 0, 0, 1, 0xe5], 4).is_err());
    assert!(check_nal_units(&[0, 0, 0], 4).is_err());
    assert!(check_nal_units(&[1, 0x65], 1).is_ok());
}

#[test]
fn ticks_convert_by_rounding() {
    assert_eq!(ticks_to_us(3840, 90_000), Some(42_667));
    assert_eq!(ticks_to_us(1024, 48_000), Some(21_333));
    assert_eq!(ticks_to_us(-850, 90_000), Some(-9_444));
    assert_eq!(ticks_to_us(-45, 90_000), Some(-500));
    assert_eq!(ticks_to_us(1, 0), None);
    assert_eq!(ticks_to_us(i128::MAX, 1), None);
    assert_eq!(seconds_to_us(-0.042_666_7), Some(-42_667));
    assert_eq!(seconds_to_us(f64::NAN), None);
    assert_eq!(seconds_to_us(1e300), None);
}

// ----- The coded frame processing -----

const VIDEO: TypeKinds = TypeKinds {
    video: true,
    audio: false,
};
const AUDIO: TypeKinds = TypeKinds {
    video: false,
    audio: true,
};
const MUXED: TypeKinds = TypeKinds {
    video: true,
    audio: true,
};

fn core(kinds: TypeKinds) -> SourceBufferCore {
    SourceBufferCore::new(kinds, Arc::new(NoLease))
}

/// Appends `bytes` with the playhead at 0: the step that the append ended
/// with.
fn append(core: &mut SourceBufferCore, bytes: &[u8]) -> AppendStep {
    append_at(core, bytes, 0).unwrap()
}

fn append_at(
    core: &mut SourceBufferCore,
    bytes: &[u8],
    current_time: i64,
) -> Result<AppendStep, QuotaExceeded> {
    core.prepare_append(bytes.len(), current_time)?;
    core.begin_append(bytes.to_vec());
    loop {
        let step = core.run(limits::FRAMES_PER_TASK);
        if step != AppendStep::More {
            return Ok(step);
        }
    }
}

fn feed(core: &mut SourceBufferCore, names: &[&str]) {
    for name in names {
        assert_eq!(append(core, &fixture(name)), AppendStep::Done, "{name}");
    }
}

/// Ranges in seconds rounded to ms, as the probes print them.
fn secs(ranges: &[(i64, i64)]) -> Vec<(f64, f64)> {
    let r = |us: i64| (us as f64 / 1000.0).round() / 1000.0;
    ranges.iter().map(|&(a, b)| (r(a), r(b))).collect()
}

fn buffered(core: &SourceBufferCore) -> Vec<(f64, f64)> {
    secs(&core.buffered(false))
}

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

#[test]
fn eviction_takes_gops_before_the_playhead() {
    // A small quota: four 1 s GOPs of v fit, a fifth does not.
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    assert!(c.set_mode(AppendMode::Sequence));
    let seg = fixture("v-0.m4s");
    c.set_quota(4 * (seg.len() + 25 * limits::FRAME_OVERHEAD));
    for _ in 0..4 {
        assert_eq!(append(&mut c, &seg), AppendStep::Done);
    }
    assert_eq!(buffered(&c), vec![(0.0, 4.0)]);
    // The playhead at 0 and 0.5: nothing goes.
    assert_eq!(append_at(&mut c, &seg, 0), Err(QuotaExceeded));
    assert_eq!(append_at(&mut c, &seg, 500_000), Err(QuotaExceeded));
    // At 1 s the first GOP goes.
    assert_eq!(append_at(&mut c, &seg, 1_000_000), Ok(AppendStep::Done));
    assert_eq!(buffered(&c), vec![(1.0, 5.0)]);
    assert_eq!(append_at(&mut c, &seg, 1_500_000), Err(QuotaExceeded));
    // At 10 s: one GOP per append, from the start.
    for end in 6..9 {
        assert_eq!(append_at(&mut c, &seg, 10_000_000), Ok(AppendStep::Done));
        assert_eq!(buffered(&c), vec![(f64::from(end - 4), f64::from(end))]);
    }
}

/// The quotas give Chromium's counts of the probe rows `quota-video-bytes`
/// (50 appends) and `quota-audio-bytes` (334) with the noise streams of
/// `tools/media/generate.py local/mse-noise-*` (not committed; their
/// lengths, frame bytes and frame counts are below, from `mp4info.py
/// --packets`), appended in turn in sequence mode until one is refused.
#[test]
fn the_quotas_give_chromiums_counts() {
    // (segment length, frame bytes, frames)
    let video = [
        (3_106_881, 3_106_569, 25),
        (3_021_992, 3_021_680, 25),
        (2_979_624, 2_979_312, 25),
        (3_427_143, 3_426_831, 25),
    ];
    let audio = [
        (32_605, 32_309, 47),
        (32_680, 32_384, 47),
        (32_625, 32_329, 47),
        (32_744, 32_448, 47),
    ];
    let count = |segments: &[(usize, usize, usize)], quota: usize| {
        let mut used = 0;
        let mut n = 0;
        loop {
            let (len, bytes, frames) = segments[n % 4];
            if used + len > quota {
                return n;
            }
            used += bytes + frames * limits::FRAME_OVERHEAD;
            n += 1;
        }
    };
    assert_eq!(count(&video, limits::VIDEO_QUOTA), 50);
    assert_eq!(count(&audio, limits::AUDIO_QUOTA), 334);
    assert_eq!(count(&audio, 11_812_663), 334);
    assert_eq!(count(&audio, 11_812_662), 333);
    assert_eq!(count(&audio, 11_848_000), 335);
}

#[test]
fn the_lease_counts_the_frames_until_their_last_clone_drops() {
    let lease = Arc::new(Counting::new(usize::MAX));
    let mut c = SourceBufferCore::new(VIDEO, Arc::clone(&lease) as Arc<dyn ByteLease>);
    feed(&mut c, &["v-init.mp4", "v-0.m4s"]);
    let held = lease.used();
    assert_eq!(held, c.used_bytes());
    assert!(held > 19_000 && held < 19_068 + 26 * 64, "{held}");
    // A clone of a frame (the feed of step 3b) keeps its charge.
    let clone = c
        .store()
        .lock()
        .unwrap()
        .video
        .as_ref()
        .unwrap()
        .frames()
        .next()
        .unwrap()
        .bytes
        .clone();
    c.remove(0, i64::MAX, None);
    assert_eq!(lease.used(), clone.charge());
    drop(clone);
    assert_eq!(lease.used(), 0);
    // A lease that is full refuses the append.
    let lease = Arc::new(Counting::new(10_000));
    let mut c = SourceBufferCore::new(VIDEO, Arc::clone(&lease) as Arc<dyn ByteLease>);
    feed(&mut c, &["v-init.mp4"]);
    assert_eq!(
        append_at(&mut c, &fixture("v-0.m4s"), 0),
        Err(QuotaExceeded)
    );
}

#[test]
fn a_moof_that_never_completes_counts_against_the_quota() {
    let mut c = core(VIDEO);
    feed(&mut c, &["v-init.mp4"]);
    let bad = fixture("v-1-badsize.m4s");
    c.set_quota(3 * bad.len());
    assert_eq!(append(&mut c, &bad), AppendStep::Done);
    assert_eq!(c.used_bytes(), bad.len());
    assert!(c.in_media_segment());
    assert_eq!(append(&mut c, &bad), AppendStep::Done);
    assert_eq!(append_at(&mut c, &bad, 0), Ok(AppendStep::Done));
    assert_eq!(append_at(&mut c, &bad, 0), Err(QuotaExceeded));
}

#[test]
fn a_large_append_runs_in_parts() {
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    let samples: Vec<Sample> = (0..250)
        .map(|_| Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    c.prepare_append(seg.len(), 0).unwrap();
    c.begin_append(seg);
    let mut tasks = 0;
    loop {
        tasks += 1;
        match c.run(100) {
            AppendStep::More => {}
            AppendStep::Done => break,
            AppendStep::Error(e) => panic!("{e}"),
        }
    }
    assert_eq!(tasks, 3);
    assert_eq!(
        c.store()
            .lock()
            .unwrap()
            .audio
            .as_ref()
            .unwrap()
            .frame_count(),
        250
    );
}

#[test]
#[allow(clippy::too_many_lines, reason = "one case per limit")]
fn limits_of_hostile_segments() {
    // A moof of more than 100,000 frames.
    let samples: Vec<Sample> = (0..100_001)
        .map(|_| Sample {
            duration: 1,
            key: true,
            cts: 0,
            size: 0,
        })
        .collect();
    let seg = build::segment_table_only(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert_eq!(
        append(&mut c, &seg),
        AppendStep::Error(ParseError::Limit("frames of a moof"))
    );
    // A moof over 16 MiB is an error at its header.
    let mut big = 0x0100_0001u32.to_be_bytes().to_vec();
    big.extend_from_slice(b"moof");
    assert_eq!(
        parse_all(&[&build::init_audio(), &big]).1,
        Err(ParseError::Limit("the bytes of a moov or moof box"))
    );
    // More than 64 truns in a traf.
    let seg = build::segment_with_truns(65);
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert_eq!(
        append(&mut c, &seg),
        AppendStep::Error(ParseError::Limit("track runs of a track fragment"))
    );
    // More trafs than tracks.
    let t = Traf {
        track: 1,
        tfdt: 0,
        samples: vec![Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        }],
    };
    let seg = build::segment(&[t.clone(), t]);
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert_eq!(
        append(&mut c, &seg),
        AppendStep::Error(ParseError::Limit("track fragments of a moof"))
    );
    // A frame over 16 MiB.
    let seg = build::segment_table_only(&[Traf {
        track: 1,
        tfdt: 0,
        samples: vec![Sample {
            duration: 1,
            key: true,
            cts: 0,
            size: (16 << 20) + 1,
        }],
    }]);
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert_eq!(
        append(&mut c, &seg),
        AppendStep::Error(ParseError::Limit("the bytes of a frame"))
    );
    // A video frame size over the pixel limit, and a time scale of 0.
    assert_eq!(
        parse_all(&[&build::init_video(90_000, 16_385, 16)]).1,
        Err(ParseError::Limit("the frame size of the video"))
    );
    assert!(matches!(
        parse_all(&[&build::init_video(0, 320, 240)]).1,
        Err(ParseError::Invalid(_))
    ));
    // A decoder configuration over 64 KiB.
    assert_eq!(
        parse_all(&[&build::init_video_with_config(&vec![1; 65 * 1024 + 1])]).1,
        Err(ParseError::Limit("the decoder configuration"))
    );
    // Time stamps: a decode time that overflows, and times beyond 2^53 µs
    // after the offset.
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: u64::MAX - 10,
        samples: vec![
            Sample {
                duration: 100,
                key: true,
                cts: 0,
                size: 4,
            };
            2
        ],
    }]);
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert!(matches!(append(&mut c, &seg), AppendStep::Error(_)));
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    assert!(c.set_timestamp_offset(limits::MAX_TIME_US));
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 48_000,
        samples: vec![Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        }],
    }]);
    assert_eq!(
        append(&mut c, &seg),
        AppendStep::Error(ParseError::TimeOverflow)
    );
}

/// Two tracks of one kind in an initialization segment: an append error
/// (ADR 0048 section 8: one video and one audio track per buffer).
#[test]
fn two_tracks_of_a_kind_fail() {
    let mut c = core(VIDEO);
    assert_eq!(
        append(&mut c, &build::init_two_videos()),
        AppendStep::Error(ParseError::Limit("tracks of one kind in a SourceBuffer"))
    );
}

#[test]
fn configurations_and_ranges_are_bounded() {
    // 65 init segments with other bytes while frames of each stay.
    let mut c = core(VIDEO);
    let mut failed = None;
    for i in 0..70u32 {
        let mut config = vec![1, 0x64, 0, 0x1e, 0xff, 0xe0, 0];
        config.extend_from_slice(&i.to_be_bytes());
        if let AppendStep::Error(e) = append(&mut c, &build::init_video_with_config(&config)) {
            failed = Some((i, e));
            break;
        }
        let seg = build::segment(&[Traf {
            track: 1,
            tfdt: u64::from(i) * 9000,
            samples: vec![Sample {
                duration: 3600,
                key: true,
                cts: 0,
                size: 8,
            }],
        }]);
        if let AppendStep::Error(e) = append(&mut c, &seg) {
            failed = Some((i, e));
            break;
        }
    }
    let (i, e) = failed.expect("an error");
    assert_eq!(i, 64);
    assert_eq!(e, ParseError::Limit("decoder configurations of a track"));
    // Ranges: one frame per range (gaps wider than a frame).
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    let samples: Vec<Sample> = (0..4_100)
        .map(|_| Sample {
            duration: 1,
            key: true,
            cts: 0,
            size: 4,
        })
        .collect();
    // Each frame its own moof, 3 ticks apart: 4,096 ranges, then an error.
    let mut result = AppendStep::Done;
    for (i, s) in samples.into_iter().enumerate() {
        let seg = build::segment(&[Traf {
            track: 1,
            tfdt: i as u64 * 3,
            samples: vec![s],
        }]);
        result = append(&mut c, &seg);
        if result != AppendStep::Done {
            assert_eq!(i, 4_096);
            break;
        }
    }
    assert_eq!(
        result,
        AppendStep::Error(ParseError::Limit("ranges of a track buffer"))
    );
}

/// A loop of one-frame appends over a large buffer stays linear: the
/// range list changes only at its end.
#[test]
fn one_frame_appends_over_a_large_buffer() {
    let mut c = core(AUDIO);
    append(&mut c, &build::init_audio());
    let start = std::time::Instant::now();
    for i in 0..20_000u64 {
        let seg = build::segment(&[Traf {
            track: 1,
            tfdt: i * 1024,
            samples: vec![Sample {
                duration: 1024,
                key: true,
                cts: 0,
                size: 4,
            }],
        }]);
        assert_eq!(append(&mut c, &seg), AppendStep::Done);
    }
    assert_eq!(c.buffered(false).len(), 1);
    // Generous: the debug build does this in well under a second.
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

fn audio_core_with_lease(limit: usize) -> (SourceBufferCore, Arc<Counting>) {
    let lease = Arc::new(Counting::new(limit));
    let mut c = SourceBufferCore::new(AUDIO, Arc::clone(&lease) as Arc<dyn ByteLease>);
    append(&mut c, &build::init_audio());
    (c, lease)
}

/// The sizes of the samples of a `moof` must fit its `mdat`: runs that
/// share their bytes cannot multiply the copies (ADR 0048 section 8).
#[test]
fn overlapping_samples_must_fit_the_payload() {
    // 64 runs x 100 frames x 64 KiB over one payload of 100 frames.
    let (mut c, lease) = audio_core_with_lease(usize::MAX);
    let seg = build::segment_shared(64, 100, 64 << 10, 100, None);
    assert!(seg.len() < 7 << 20);
    let step = append(&mut c, &seg);
    assert!(
        matches!(&step, AppendStep::Error(ParseError::Invalid(m)) if m.contains("larger than its mdat")),
        "{step:?}"
    );
    assert_eq!(lease.used(), 0);
    // Runs that overlap but whose sizes together fit are allowed.
    let seg = build::segment_shared(2, 50, 1000, 100, None);
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    assert_eq!(c.store().lock().unwrap().bytes(), 100 * (1000 + 64));
    assert_eq!(lease.used(), c.used_bytes());
}

/// An `mdat` that claims more bytes than it has lets the sizes pass the sum
/// check: the quota stops the frames (at most 64 bytes per frame past it).
#[test]
fn frames_of_one_append_stay_within_the_quota() {
    let (mut c, lease) = audio_core_with_lease(usize::MAX);
    let seg = build::segment_shared(64, 100, 64 << 10, 100, Some(64 * 100 * (64 << 10)));
    let step = append(&mut c, &seg);
    assert_eq!(
        step,
        AppendStep::Error(ParseError::Limit("the bytes of a buffer"))
    );
    let frames = c
        .store()
        .lock()
        .unwrap()
        .audio
        .as_ref()
        .unwrap()
        .frame_count();
    let bytes = lease.used();
    assert!(
        bytes <= c.quota() + limits::FRAME_OVERHEAD * frames,
        "{bytes}"
    );
    assert!(frames < 200, "{frames}");
}

/// The held bytes of the parser are on the lease: a `moof` that claims 16
/// MiB with 4 MiB delivered puts 4 MiB on it; `abort()` and the drop give
/// them back.
#[test]
fn held_bytes_are_on_the_lease() {
    let (mut c, lease) = audio_core_with_lease(usize::MAX);
    let held = 4 << 20;
    assert_eq!(
        append(&mut c, &build::partial_moof(16 << 20, held)),
        AppendStep::Done
    );
    assert_eq!(c.used_bytes(), held);
    assert_eq!(lease.used(), held);
    // The next bytes of the box: the lease grows with them.
    assert_eq!(append(&mut c, &vec![0; 1 << 20]), AppendStep::Done);
    assert_eq!(lease.used(), held + (1 << 20));
    c.reset_parser();
    assert_eq!(lease.used(), 0);
    assert_eq!(
        append(&mut c, &build::partial_moof(16 << 20, held)),
        AppendStep::Done
    );
    assert_eq!(lease.used(), held);
    drop(c);
    assert_eq!(lease.used(), 0);
}

/// The lease returns every byte on the paths that end an append early.
#[test]
fn the_lease_returns_the_bytes_of_early_ends() {
    // abort() in the middle of a continued append.
    let (mut c, lease) = audio_core_with_lease(usize::MAX);
    let samples: Vec<Sample> = (0..250)
        .map(|_| Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    c.prepare_append(seg.len(), 0).unwrap();
    c.begin_append(seg);
    assert_eq!(c.run(100), AppendStep::More);
    assert!(lease.used() > c.used_bytes());
    c.reset_parser();
    assert_eq!(lease.used(), c.used_bytes());
    c.remove(0, i64::MAX, None);
    assert_eq!(lease.used(), 0);
    // A failed append.
    let mut v = SourceBufferCore::new(VIDEO, Arc::clone(&lease) as Arc<dyn ByteLease>);
    feed(&mut v, &["v-init.mp4"]);
    let step = append(&mut v, &fixture("v-1-noise.m4s"));
    assert!(matches!(step, AppendStep::Error(_)), "{step:?}");
    assert_eq!(lease.used(), v.used_bytes());
    v.remove(0, i64::MAX, None);
    assert_eq!(lease.used(), 0);
    // A partial append that the drop ends.
    feed(&mut v, &["v-0.m4s"]);
    let bad = fixture("v-1-truncated.m4s");
    assert_eq!(append(&mut v, &bad), AppendStep::Done);
    assert!(lease.used() > 0);
    drop(v);
    assert_eq!(lease.used(), 0);
}

/// A muxed buffer that got only audio segments evicts audio before the
/// playhead instead of refusing the append.
#[test]
fn eviction_leads_with_the_track_that_has_frames() {
    let mut c = core(MUXED);
    feed(&mut c, &["av-init.mp4"]);
    let audio_id = c.init().unwrap().track(TrackKind::Audio).unwrap().id;
    let segment = |i: u64| {
        build::segment(&[Traf {
            track: audio_id,
            tfdt: i * 48_000,
            samples: (0..48)
                .map(|_| Sample {
                    duration: 1000,
                    key: true,
                    cts: 0,
                    size: 100,
                })
                .collect(),
        }])
    };
    let one = segment(0);
    c.set_quota(3 * (one.len() + 48 * limits::FRAME_OVERHEAD) + 10);
    for i in 0..3 {
        assert_eq!(append(&mut c, &segment(i)), AppendStep::Done);
    }
    // The playhead at 10 s: the first GOPs go instead of a quota error.
    assert_eq!(
        append_at(&mut c, &segment(3), 10_000_000),
        Ok(AppendStep::Done)
    );
    let kept = c
        .store()
        .lock()
        .unwrap()
        .audio
        .as_ref()
        .unwrap()
        .frame_count();
    assert!(kept > 48 && kept <= 3 * 48 + 48, "{kept}");
    // A playhead at 0 keeps them all.
    assert_eq!(append_at(&mut c, &segment(4), 0), Err(QuotaExceeded));
}

/// Removals may split ranges past the limit of 4,096; inserts then refuse a
/// new range (ADR 0048 section 8).
#[test]
fn removals_may_pass_the_range_limit() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    // 15,000 one-frame GOPs in one range; then two frames of every three
    // go: 5,000 ranges (a gap of two frames is wider than one frame).
    let samples: Vec<Sample> = (0..15_000)
        .map(|_| Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    assert_eq!(c.buffered(false).len(), 1);
    for i in 0..5_000i64 {
        let start = (3 * i + 1) * 1024 * 1_000_000 / 48_000;
        c.remove(start, start + 25_000, Some(i64::MAX));
    }
    let ranges = c.buffered(false).len();
    assert!(ranges > limits::MAX_RANGES, "{ranges}");
    // The range list is past the limit: a new range is refused.
    let far = build::segment(&[Traf {
        track: 1,
        tfdt: 100_000_000,
        samples: vec![Sample {
            duration: 1024,
            key: true,
            cts: 0,
            size: 4,
        }],
    }]);
    assert_eq!(
        append(&mut c, &far),
        AppendStep::Error(ParseError::Limit("ranges of a track buffer"))
    );
}

/// The lookups of the packet feed (ADR 0048 section 6, M15 step 3b1) are
/// bounded: a GOP of 5,000 frames is copied in two parts of at most 4,096;
/// the walk for the GOP after a GOP visits at most 64 GOPs (more that start
/// inside it make the feed wait, as before a gap); the GOP at a time is
/// found at or before it, or within `ahead` after it.
#[test]
fn the_feed_lookups_are_bounded() {
    use super::track::NextGop;
    let mut c = core(VIDEO);
    append(&mut c, &build::init_video(90_000, 320, 240));
    let samples: Vec<Sample> = (0..5_000)
        .map(|i| Sample {
            duration: 3600,
            key: i == 0,
            cts: 0,
            size: 8,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    {
        let store = c.store().lock().unwrap();
        let track = store.video.as_ref().unwrap();
        let key = track.gop_at(1_000_000, 0).expect("the GOP at 1 s");
        let first = track.snapshot(key, 0, 4096).unwrap();
        assert_eq!(first.frames.len(), 4096);
        let last = first.frames.last().map_or(0, |f| f.seq);
        let rest = track.snapshot(key, last, 4096).unwrap();
        assert_eq!(rest.frames.len(), 904);
        let last = rest.frames.last().map_or(0, |f| f.seq);
        assert!(track.snapshot(key, last, 4096).unwrap().frames.is_empty());
        assert_eq!(first.max_end, 200_000_000);
        assert_eq!(track.gop_after(key.0, first.max_end), NextGop::None);
        // Past the end of the data, and before it within `ahead`.
        assert_eq!(track.gop_at(200_000_000, 1_000_000), None);
    }
    // 100 GOPs of one frame from 0 to 4 s: none at or after 10 s.
    let mut c = core(VIDEO);
    append(&mut c, &build::init_video(90_000, 320, 240));
    let samples: Vec<Sample> = (0..100)
        .map(|_| Sample {
            duration: 3600,
            key: true,
            cts: 0,
            size: 8,
        })
        .collect();
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    let store = c.store().lock().unwrap();
    let track = store.video.as_ref().unwrap();
    // The walk stops at 64 GOPs: the feed waits.
    assert_eq!(track.gop_after(-1, 10_000_000), NextGop::Gap);
    // From the 50th GOP, fewer than 64 are left: no GOP after.
    assert_eq!(track.gop_after(2_000_000, 10_000_000), NextGop::None);
    // The GOP after the one at 1 s is at 1.04 s; one at 2 s with a gap.
    let at_one = track.gop_at(1_000_000, 0).unwrap();
    assert_eq!(at_one.0, 1_000_000);
    assert!(matches!(track.gop_after(at_one.0, 1_040_000), NextGop::Gop(k) if k.0 == 1_040_000));
    // A target in a gap of less than `ahead` before the next GOP.
    drop(store);
    c.remove(1_000_000, 1_040_000, None);
    let store = c.store().lock().unwrap();
    let track = store.video.as_ref().unwrap();
    assert_eq!(track.gop_at(1_010_000, 0), None);
    assert_eq!(
        track.gop_at(1_010_000, 40_000).map(|k| k.0),
        Some(1_040_000)
    );
}
