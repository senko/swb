//! The work of the track buffers on hostile appends (ADR 0048 sections 4
//! and 8): the steps of each task stay within the budget plus one frame's
//! worst case, an append completes or fails by the cap, eviction is one
//! batch, and the structures keep the review's cases linear. The tests
//! assert on the step counter (one coarse time check); the hostile cases
//! set a smaller cap so that they reach it in a few seconds.

use super::*;

/// What an append cost.
#[derive(Debug)]
struct Cost {
    step: AppendStep,
    tasks: usize,
    /// The most steps of one task.
    max_task: usize,
    /// The steps of the whole append.
    total: usize,
    /// The longest task.
    longest: std::time::Duration,
}

/// Appends `bytes` with the playhead at 0, task by task, and counts.
fn append_counted(c: &mut SourceBufferCore, bytes: &[u8]) -> Cost {
    c.prepare_append(bytes.len(), 0).unwrap();
    c.begin_append(bytes.to_vec());
    let mut cost = Cost {
        step: AppendStep::More,
        tasks: 0,
        max_task: 0,
        total: 0,
        longest: std::time::Duration::ZERO,
    };
    loop {
        let before = c.append_work();
        let started = std::time::Instant::now();
        let step = c.run(limits::FRAMES_PER_TASK);
        cost.longest = cost.longest.max(started.elapsed());
        cost.tasks += 1;
        cost.max_task = cost.max_task.max(c.append_work() - before);
        if step != AppendStep::More {
            cost.step = step;
            cost.total = c.append_work();
            return cost;
        }
    }
}

/// The most steps of one frame in a track buffer of `frames` frames: its
/// own, and a few per frame of the buffer (the lookups visit at most every
/// GOP twice, the cut, the refresh, the recompute and the sweep every frame
/// once, the ranges move at most three times).
fn frame_bound(frames: usize) -> usize {
    limits::FRAME_STEPS + 12 * frames + 100
}

/// The steps of each task stay within the budget plus one frame's worst
/// case, and the append completes or fails by the cap `cap`.
fn check_bounded(cost: &Cost, frames: usize, cap: usize) {
    assert!(
        cost.max_task <= limits::TASK_WORK + frame_bound(frames),
        "{cost:?}"
    );
    match &cost.step {
        AppendStep::Done => assert!(cost.total <= cap, "{cost:?}"),
        AppendStep::Error(ParseError::Limit("the work of an append")) => {
            assert!(
                cost.total > cap && cost.total <= cap + frame_bound(frames),
                "{cost:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

/// A cap for the hostile cases: a few seconds of work in a test build.
const TEST_CAP: usize = 100_000_000;

fn frames_of(c: &SourceBufferCore) -> usize {
    c.store()
        .lock()
        .unwrap()
        .audio
        .as_ref()
        .map_or(0, TrackBuffer::frame_count)
}

fn sample(duration: u32, key: bool, cts: i32) -> Sample {
    Sample {
        duration,
        key,
        cts,
        size: 4,
    }
}

/// A segment of `n` audio frames of 1024 ticks from `tfdt`; the first is a
/// key frame when `key_first`, the others when `all_keys`.
fn frames(tfdt: u64, n: usize, key_first: bool, all_keys: bool) -> Vec<u8> {
    build::segment(&[Traf {
        track: 1,
        tfdt,
        samples: (0..n)
            .map(|i| sample(1024, all_keys || (i == 0 && key_first), 0))
            .collect(),
    }])
}

/// One key frame and a frame that depends on it with the composition
/// offset `cts` (a GOP whose span is `cts` ticks).
fn long_gop(cts: i32) -> Vec<u8> {
    build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples: vec![sample(1024, true, 0), sample(1024, false, cts)],
    }])
}

/// The first review's case a: one key frame and 160,000 frames that depend
/// on it, in four appends: one GOP, linear work.
#[test]
fn a_long_gop_costs_linear_work() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    for i in 0..4u64 {
        let cost = append_counted(&mut c, &frames(i * 40_000 * 1024, 40_000, i == 0, false));
        assert_eq!(cost.step, AppendStep::Done);
        assert!(cost.total <= 40_000 * (limits::FRAME_STEPS + 8), "{cost:?}");
    }
    assert_eq!(c.buffered(false).len(), 1);
}

/// The first review's case b: one frame that lasts a day, then 80,000 key
/// frames: the long duration does not make each later frame visit the
/// GOPs before it.
#[test]
fn a_frame_with_a_huge_duration_costs_linear_work() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    let mut samples = vec![sample(u32::MAX, true, 0)];
    samples.extend((0..80_000).map(|_| sample(1024, true, 0)));
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    let cost = append_counted(&mut c, &seg);
    assert_eq!(cost.step, AppendStep::Done);
    assert!(
        cost.total <= 80_001 * (limits::FRAME_STEPS + 10),
        "{cost:?}"
    );
}

/// The first review's case c: frames with strictly longer durations, each
/// after a gap, do not sweep the ranges each time.
#[test]
fn growing_durations_do_not_sweep_every_frame() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    // 4,000 frames, each own range: a gap of 10,000 ticks after each, and
    // the duration grows by 1 tick per frame (to 4,000, far below the gap).
    let mut start_tick = 0u64;
    let mut total = 0;
    for i in 0..4_000u32 {
        let seg = build::segment(&[Traf {
            track: 1,
            tfdt: start_tick,
            samples: vec![sample(1 + i, true, 0)],
        }]);
        let cost = append_counted(&mut c, &seg);
        assert_eq!(cost.step, AppendStep::Done);
        total += cost.total;
        start_tick += u64::from(1 + i) + 10_000;
    }
    assert_eq!(c.buffered(false).len(), 4_000);
    // A sweep per frame would be 4,000 x 2,000 steps.
    assert!(total <= 4_000 * (limits::FRAME_STEPS + 10), "{total}");
    // A longer frame that reaches the smallest gap joins the ranges.
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: start_tick,
        samples: vec![sample(10_100, true, 0)],
    }]);
    assert_eq!(append(&mut c, &seg), AppendStep::Done);
    assert_eq!(c.buffered(false).len(), 1);
}

/// The first review's case of round 2 (it failed the append by the GOP
/// span limit, which the budget replaced): a GOP that spans half a day,
/// then 60,000 key frames in one append.
#[test]
fn a_gop_with_a_huge_span_stays_within_the_budget() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    let mut samples = vec![sample(1024, true, 0), sample(1024, false, i32::MAX)];
    samples.extend((0..60_000).map(|_| sample(1024, true, 0)));
    let seg = build::segment(&[Traf {
        track: 1,
        tfdt: 0,
        samples,
    }]);
    c.set_work_cap(TEST_CAP);
    let cost = append_counted(&mut c, &seg);
    check_bounded(&cost, frames_of(&c), TEST_CAP);
    eprintln!("huge span: {cost:?}");
}

/// The delta review's case: a GOP of 59 minutes, then key frames at 100 s,
/// at 3,000 s and at 1,500 s (inside the hour), in one append: the lookups
/// of the last ones walk the GOPs on both sides.
#[test]
fn a_long_gop_next_to_dense_key_frames_stays_within_the_budget() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    let mut seg = long_gop(59 * 60 * 48_000);
    // 20,000 frames of 21.3 ms: the batch at 3,000 s ends before the
    // GOP's last frame (3,540 s), so the span stays.
    for seconds in [100u64, 3_000, 1_500] {
        seg.extend(frames(seconds * 48_000, 20_000, true, true));
    }
    c.set_work_cap(TEST_CAP);
    let cost = append_counted(&mut c, &seg);
    check_bounded(&cost, frames_of(&c), TEST_CAP);
    assert!(cost.tasks > 1, "{cost:?}");
    eprintln!("59-minute GOP: {cost:?}");
}

/// Overlaps: 200,000 one-frame GOPs in one range, then 50,000 frames that
/// each overlap one of them (each removal recomputes the range).
#[test]
fn overlaps_of_one_frame_each_stay_within_the_budget() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    c.set_quota(1 << 30);
    for i in 0..2u64 {
        let cost = append_counted(&mut c, &frames(i * 100_000 * 1024, 100_000, true, true));
        assert_eq!(cost.step, AppendStep::Done);
    }
    assert_eq!(c.buffered(false).len(), 1);
    c.set_work_cap(TEST_CAP);
    let cost = append_counted(&mut c, &frames(50_000 * 1024, 50_000, true, true));
    check_bounded(&cost, frames_of(&c), TEST_CAP);
    assert!(cost.tasks > 1, "{cost:?}");
    // The one time check: each task of the budget plus a recompute of
    // 200,000 frames, about 20 ms in a release build; 2 s is coarse.
    assert!(cost.longest.as_millis() < 2_000, "{cost:?}");
    eprintln!("overlaps: {cost:?}");
}

/// Cuts of one frame at a time from a GOP of 50,000 frames: one-frame
/// segments from its end backwards, in one append (each cut refreshes the
/// rest of the GOP).
#[test]
fn cuts_of_one_frame_at_a_time_stay_within_the_budget() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    c.set_quota(1 << 30);
    assert_eq!(
        append(&mut c, &frames(0, 50_000, true, false)),
        AppendStep::Done
    );
    let mut seg = Vec::new();
    for i in (25_000..50_000u64).rev() {
        seg.extend(frames(i * 1024, 1, true, true));
    }
    c.set_work_cap(TEST_CAP);
    let cost = append_counted(&mut c, &seg);
    check_bounded(&cost, frames_of(&c), TEST_CAP);
    assert!(cost.tasks > 1, "{cost:?}");
    eprintln!("cuts: {cost:?}");
}

/// Eviction of 200,000 one-frame GOPs in one `appendBuffer`: one batch,
/// linear work, and no more GOPs than the append needs.
#[test]
fn an_eviction_of_200000_gops_is_one_batch() {
    let (mut c, _) = audio_core_with_lease(usize::MAX);
    c.set_quota(1 << 30);
    for i in 0..2u64 {
        let cost = append_counted(&mut c, &frames(i * 100_000 * 1024, 100_000, true, true));
        assert_eq!(cost.step, AppendStep::Done);
    }
    let used = c.used_bytes();
    let per_frame = 4 + limits::FRAME_OVERHEAD;
    assert_eq!(used, 200_000 * per_frame);
    c.set_quota(used);
    // An append that needs the bytes of 199,990 frames.
    let len = 199_990 * per_frame;
    c.take_work();
    assert_eq!(c.prepare_append(len, i64::MAX), Ok(()));
    let steps = c.take_work();
    assert!(steps <= 200_000 * 8, "{steps}");
    assert_eq!(frames_of(&c), 10);
    assert_eq!(c.buffered(false).len(), 1);
    c.reset_parser();
}

/// The test streams take one task per append and at most a fifth of the
/// budget (Mux's are measured in the notes of step 3a).
#[test]
fn the_test_streams_stay_far_below_the_budget() {
    let mut most = 0;
    for names in [
        &["v-init.mp4", "v-0.m4s", "v-1.m4s", "v-2.m4s", "v-3.m4s"][..],
        &["a-init.mp4", "a-0.m4s", "a-1.m4s", "a-2.m4s", "a-3.m4s"],
        &[
            "av-init.mp4",
            "av-0.m4s",
            "av-1.m4s",
            "av-2.m4s",
            "av-3.m4s",
        ],
        &[
            "vb-init.mp4",
            "vb-0.m4s",
            "vb-1.m4s",
            "vb-2.m4s",
            "vb-3.m4s",
        ],
        &[
            "hls-video-init.mp4",
            "hls-video-0.m4s",
            "hls-video-1.m4s",
            "hls-video-2.m4s",
            "hls-video-3.m4s",
        ],
        &[
            "hls-audio-init.mp4",
            "hls-audio-0.m4s",
            "hls-audio-1.m4s",
            "hls-audio-2.m4s",
            "hls-audio-3.m4s",
        ],
        &["start10-init.mp4", "start10-0.m4s", "start10-1.m4s"],
    ] {
        let kinds = if names[0].starts_with("a-") || names[0].starts_with("hls-audio") {
            AUDIO
        } else if names[0].starts_with("av-") || names[0].starts_with("start10") {
            MUXED
        } else {
            VIDEO
        };
        let mut c = core(kinds);
        // In order, then again over the same range (a rendition switch).
        for name in names.iter().chain(&names[1..]) {
            let cost = append_counted(&mut c, &fixture(name));
            assert_eq!(cost.step, AppendStep::Done, "{name}");
            assert_eq!(cost.tasks, 1, "{name}");
            most = most.max(cost.total);
        }
    }
    eprintln!("test streams: at most {most} steps per append");
    assert!(most < limits::TASK_WORK / 5, "{most}");
}

/// 1,000 copies of an audio segment over the same times in one append
/// (each frame replaces one): several tasks, and the ranges of one copy.
/// The engine's test `an_append_of_many_tasks_completes_at_the_time_of_its_call`
/// appends the same bytes.
#[test]
fn copies_over_the_same_times_take_several_tasks() {
    let seg = fixture("a-0.m4s");
    let mut one = core(AUDIO);
    feed(&mut one, &["a-init.mp4", "a-0.m4s"]);
    let mut c = core(AUDIO);
    feed(&mut c, &["a-init.mp4"]);
    let cost = append_counted(&mut c, &seg.repeat(1_000));
    assert_eq!(cost.step, AppendStep::Done);
    assert!(cost.tasks > 10, "{cost:?}");
    check_bounded(&cost, frames_of(&c), limits::APPEND_WORK);
    assert_eq!(c.buffered(false), one.buffered(false));
    eprintln!("copies: {cost:?}");
}
