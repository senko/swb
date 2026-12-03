//! Tests of the segment parser on the test streams (their frame tables are
//! in `tests/data/mse-frames.txt`) and on broken segments.

use super::*;

const FRAMES: &str = include_str!("../../../tests/data/mse-frames.txt");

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
    use crate::mse::parser::check_nal_units;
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
