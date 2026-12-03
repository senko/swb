//! Tests of the limits of ADR 0048 section 8: quotas and eviction, the
//! lease of the bytes, hostile segments, and the bounds of the ranges and of
//! the feed's lookups.

use super::*;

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
    use crate::mse::track::NextGop;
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
