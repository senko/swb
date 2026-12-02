//! Tests of the cue timeline: the active set, the next boundary, the
//! updates of playback and seeks, the cue order and the hostile shapes
//! (ADR 0048 notes of step 4b).

// An empty list is the answer that most tests check; `assert!(list.is_empty())`
// says it best here.
#![allow(clippy::assert_is_empty)]

use super::*;

/// Microseconds of `seconds`.
fn us(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

/// A track of cues `(start, end)` in seconds; the payload and the id of a
/// cue is its number.
fn track(cues: &[(f64, f64)]) -> TrackCues<u64> {
    let mut t = TrackCues::new();
    for (i, &(s, e)) in cues.iter().enumerate() {
        t.insert(i as u64, Span::from_seconds(s, e), i as u64);
    }
    t
}

/// The cues of the probe `active-cues-paused` (diagnosis 9.7): A, B, C, D.
fn probe() -> TrackCues<u64> {
    track(&[(0.5, 1.0), (1.0, 1.5), (1.2, 2.0), (3.0, 3.5)])
}

fn active(t: &TrackCues<u64>) -> Vec<u64> {
    t.active_payloads().copied().collect()
}

/// The events of a change list as `(enter, cue)` after the sort of HTML
/// "time marches on": by time, then by cue order.
fn events(mut changes: Vec<Change<u64>>) -> Vec<(bool, u64)> {
    changes.sort_by_key(|c| (c.time, c.order, !c.enter));
    changes.into_iter().map(|c| (c.enter, c.payload)).collect()
}

#[test]
fn a_cue_is_active_from_its_start_to_its_end_inclusive() {
    // The rows of `active-cues-paused` in Chromium: position, active cues.
    let rows: [(f64, &[u64]); 14] = [
        (0.0, &[]),
        (0.4, &[]),
        (0.5, &[0]),
        (0.75, &[0]),
        (1.0, &[0, 1]),
        (1.25, &[1, 2]),
        (1.5, &[1, 2]),
        (1.99, &[2]),
        (2.0, &[2]),
        (2.5, &[]),
        (3.0, &[3]),
        (3.49, &[3]),
        (3.5, &[3]),
        (10.0, &[]),
    ];
    for (position, want) in rows {
        let mut t = probe();
        t.enable(us(position));
        assert_eq!(active(&t), want, "at {position}");
    }
}

#[test]
fn a_span_rounds_to_the_microseconds_that_the_seconds_give() {
    // 0.1 + 0.2 is 0.30000000000000004 s: the cue ends at 300,000 µs.
    let span = Span::from_seconds(0.1 + 0.2, 0.1 + 0.2);
    assert_eq!((span.start, span.end), (300_001, 300_000));
    // A start that is not a whole microsecond waits for the next one; an
    // end does not reach it.
    let span = Span::from_seconds(1.000_000_4, 2.000_000_6);
    assert_eq!((span.start, span.end), (1_000_001, 2_000_000));
    // Huge values are cut and do not overflow.
    let span = Span::from_seconds(-1e300, 1e300);
    assert_eq!((span.start, span.end), (-LIMIT, LIMIT));
    assert!(span.contains(0));
    let span = Span::from_seconds(f64::NAN, f64::INFINITY);
    assert_eq!((span.start, span.end), (0, LIMIT));
}

#[test]
fn cues_are_in_cue_order() {
    // Equal starts: the later end first, then creation order (measured:
    // file order Q, Y, X, Z for 0.9, 1.0 to 3.0, 1.0 to 2.0, 1.0 to 2.0).
    let t = track(&[(1.0, 2.0), (1.0, 3.0), (1.0, 2.0), (0.9, 1.1)]);
    let order: Vec<u64> = t.payloads().copied().collect();
    assert_eq!(order, vec![3, 1, 0, 2]);
    assert_eq!(t.nth(0), Some(3));
    assert_eq!(t.nth(3), Some(2));
    assert_eq!(t.nth(4), None);
    assert_eq!(t.len(), 4);
}

#[test]
fn enabling_flags_the_cues_at_the_position() {
    let mut t = probe();
    assert!(active(&t).is_empty());
    assert_eq!(t.enable(us(1.25)), vec![1, 2]);
    assert_eq!(active(&t), vec![1, 2]);
    assert_eq!(t.active_len(), 2);
    assert_eq!(t.active_nth(1), Some(2));
    // Enabled again: nothing new.
    assert!(t.enable(us(0.0)).is_empty());
    // Disabled: the flags go, silently.
    t.disable();
    assert!(active(&t).is_empty());
    assert!(!t.is_active(1));
    assert_eq!(t.next_boundary(), None);
    assert_eq!(t.enable(us(1.1)), vec![1]);
}

#[test]
fn an_unprimed_track_has_no_active_cues_until_the_first_update() {
    // Measured (`cue-at-position-zero`): a track that is enabled, loaded or
    // given a cue while the media sits at 0 has no active cue; the first
    // seek or start of playback makes the cue at 0 active.
    let mut t = TrackCues::new();
    t.enable_unprimed();
    assert!(t.enabled());
    assert!(!t.insert(0, Span::from_seconds(0.0, 1.0), 0u64));
    assert!(
        t.load(vec![(1, Span::from_seconds(0.0, 1.0), 1u64)])
            .is_empty()
    );
    assert!(active(&t).is_empty());
    assert_eq!(t.next_boundary(), None);
    // The first update: the cues at the position enter, none is missed.
    assert_eq!(events(t.catch_up(0, true)), vec![(true, 1)]);
    assert_eq!(active(&t), vec![1]);
    assert_eq!(t.next_boundary(), Some(us(1.0)));
    // A load of the media forgets the flags, silently.
    t.unprime();
    assert!(active(&t).is_empty());
    assert!(t.enabled());
    assert_eq!(t.next_boundary(), None);
    assert_eq!(events(t.catch_up(us(0.5), true)), vec![(true, 1)]);
    // A track that is disabled is no longer enabled or primed.
    t.disable();
    assert!(t.catch_up(0, true).is_empty());
    t.enable_unprimed();
    assert!(active(&t).is_empty());
}

#[test]
fn playback_enters_and_exits_cues_at_their_boundaries() {
    let mut t = probe();
    t.enable(0);
    // The events of the probe `cuechange-during-playback`: each step is
    // the update at the boundary that `next_boundary` gave, one microsecond
    // later (the engine wakes when the position passes it).
    let mut log = Vec::new();
    while let Some(b) = t.next_boundary() {
        let changes = t.catch_up(b + 1, false);
        log.push((b, events(changes), active(&t)));
    }
    assert_eq!(
        log,
        vec![
            (us(0.5), vec![(true, 0)], vec![0]),
            (us(1.0), vec![(false, 0), (true, 1)], vec![1]),
            (us(1.2), vec![(true, 2)], vec![1, 2]),
            (us(1.5), vec![(false, 1)], vec![2]),
            (us(2.0), vec![(false, 2)], vec![]),
            (us(3.0), vec![(true, 3)], vec![3]),
            (us(3.5), vec![(false, 3)], vec![]),
        ]
    );
    assert_eq!(t.next_boundary(), None);
}

#[test]
fn a_seek_fires_one_change_for_the_whole_set_and_none_for_the_same_set() {
    let mut t = probe();
    t.enable(0);
    // The rows of `cuechange-after-seek` (the position after the seek).
    let seek = |t: &mut TrackCues<u64>, to: f64| events(t.catch_up(us(to), true));
    assert_eq!(seek(&mut t, 0.75), vec![(true, 0)]);
    assert_eq!(seek(&mut t, 1.3), vec![(false, 0), (true, 1), (true, 2)]);
    assert_eq!(seek(&mut t, 1.3), vec![]);
    assert_eq!(seek(&mut t, 1.1), vec![(false, 2)]);
    assert_eq!(seek(&mut t, 2.5), vec![(false, 1)]);
    assert_eq!(seek(&mut t, 3.2), vec![(true, 3)]);
    assert_eq!(seek(&mut t, 0.1), vec![(false, 3)]);
    // A seek to the same set from another position: nothing.
    assert_eq!(seek(&mut t, 0.2), vec![]);
}

#[test]
fn a_backward_seek_sorts_enters_and_exits_by_time() {
    // Measured (`cue-seek-order`): from D (3.0 to 3.5) to B and C, the
    // enters at 1.0 and 1.2 come before the exit at 3.5.
    let mut t = probe();
    t.enable(us(3.2));
    assert_eq!(
        events(t.catch_up(us(1.3), true)),
        vec![(true, 1), (true, 2), (false, 3)]
    );
    // From B and C back to A: the enter at 0.5, then the exits at 1.5, 2.0.
    assert_eq!(
        events(t.catch_up(us(0.75), true)),
        vec![(true, 0), (false, 1), (false, 2)]
    );
}

#[test]
fn a_position_that_goes_back_is_a_jump() {
    // A step "back" without a seek (a load) does not miss cues.
    let mut t = track(&[(1.0, 1.1)]);
    t.enable(us(5.0));
    assert!(t.catch_up(us(0.0), false).is_empty());
    assert!(active(&t).is_empty());
}

#[test]
fn cues_that_began_and_ended_between_two_updates_are_missed() {
    // HTML step 6: during playback the cues with a start after the last
    // position and an end before the new one enter and exit.
    let mut t = track(&[(1.0, 1.01), (1.02, 1.03), (1.5, 2.0)]);
    t.enable(us(0.5));
    assert_eq!(
        events(t.catch_up(us(1.1), false)),
        vec![(true, 0), (false, 0), (true, 1), (false, 1)]
    );
    assert!(active(&t).is_empty());
    // The same range as a seek fires nothing.
    let mut t = track(&[(1.0, 1.01), (1.02, 1.03), (1.5, 2.0)]);
    t.enable(us(0.5));
    assert!(t.catch_up(us(1.1), true).is_empty());
    // A cue that is active at the new position enters, one that left exits.
    let mut t = track(&[(1.0, 1.2), (1.05, 3.0)]);
    t.enable(us(0.5));
    assert_eq!(
        events(t.catch_up(us(1.1), false)),
        vec![(true, 0), (true, 1)]
    );
    assert_eq!(events(t.catch_up(us(1.3), false)), vec![(false, 0)]);
}

#[test]
fn a_cue_of_zero_length_is_missed_unless_the_update_is_at_its_time() {
    // Measured: in Chromium `enter Z, exit Z, cuechange []` in one update.
    let mut t = track(&[(1.3, 1.3)]);
    t.enable(us(1.2));
    assert_eq!(t.next_boundary(), Some(us(1.3)));
    assert_eq!(
        events(t.catch_up(us(1.3) + 1, false)),
        vec![(true, 0), (false, 0)]
    );
    assert_eq!(t.next_boundary(), None);
    // An update at exactly its time sees it active, and exits it at the next.
    let mut t = track(&[(1.3, 1.3)]);
    t.enable(us(1.2));
    assert_eq!(events(t.catch_up(us(1.3), false)), vec![(true, 0)]);
    assert_eq!(t.next_boundary(), Some(us(1.3)));
    assert_eq!(events(t.catch_up(us(1.3) + 1, false)), vec![(false, 0)]);
}

#[test]
fn a_cue_that_ends_before_it_starts_is_missed_at_its_start() {
    // Measured: N from 1.4 to 1.35 fires `enter N, exit N` at 1.4.
    let mut t = track(&[(1.4, 1.35)]);
    t.enable(us(1.2));
    // Its start is the boundary; the end, behind it, is not.
    assert_eq!(t.next_boundary(), Some(us(1.4)));
    assert!(t.catch_up(us(1.36), false).is_empty());
    assert_eq!(
        events(t.catch_up(us(1.4) + 1, false)),
        vec![(true, 0), (false, 0)]
    );
    assert!(active(&t).is_empty());
    // A seek past it: nothing.
    let mut t = track(&[(1.4, 1.35)]);
    t.enable(us(1.2));
    assert!(t.catch_up(us(2.0), true).is_empty());
}

#[test]
fn a_missed_cue_fires_once() {
    // The M15 step 4b review: each edit and mode change calls `catch_up` at
    // the same position, and a cue that ends before it starts, at the
    // position, fired again at each call (unbounded events and memory).
    let mut t = track(&[(1.4, 1.35), (1.4, 1.4), (5.0, 6.0)]);
    t.enable(us(1.4));
    for _ in 0..3 {
        assert!(t.catch_up(us(1.4), false).is_empty());
    }
    // After the track was enabled at its start, the next step of playback
    // counts it (HTML step 6: a start at the last position), and only that
    // step. The cue of zero length (active at 1.4) exits; it comes first in
    // cue order (the later end).
    assert_eq!(
        events(t.catch_up(us(1.5), false)),
        vec![(false, 1), (true, 0), (false, 0)]
    );
    assert!(t.catch_up(us(1.5), false).is_empty());
    assert!(t.catch_up(us(1.6), false).is_empty());
    // A step of playback that ends at its start counts it; the next step
    // does not count it again.
    let mut t = track(&[(1.4, 1.35)]);
    t.enable(us(1.2));
    assert_eq!(
        events(t.catch_up(us(1.4), false)),
        vec![(true, 0), (false, 0)]
    );
    assert!(t.catch_up(us(1.4), false).is_empty());
    assert!(t.catch_up(us(1.5), false).is_empty());
    // A seek back to its start and a step from there count it once more.
    assert!(t.catch_up(us(1.4), true).is_empty());
    assert_eq!(
        events(t.catch_up(us(1.45), false)),
        vec![(true, 0), (false, 0)]
    );
}

#[test]
fn the_next_boundary_is_a_start_ahead_or_the_end_of_an_active_cue() {
    let mut t = probe();
    assert_eq!(t.next_boundary(), None, "not enabled");
    t.enable(us(1.25));
    // B (to 1.5) and C (to 2.0) are active: 1.5 comes before D's start.
    assert_eq!(t.next_boundary(), Some(us(1.5)));
    t.catch_up(us(1.6), false);
    assert_eq!(t.next_boundary(), Some(us(2.0)));
    t.catch_up(us(2.5), false);
    assert_eq!(t.next_boundary(), Some(us(3.0)));
    // A start at the position is not ahead: the cue is active.
    t.catch_up(us(3.0), false);
    assert_eq!(t.next_boundary(), Some(us(3.5)));
    t.catch_up(us(4.0), false);
    assert_eq!(t.next_boundary(), None);
}

#[test]
fn the_boundary_is_always_ahead_of_the_position() {
    // The engine wakes when the position passes the boundary, so an update
    // that finds the boundary at or before its position would loop.
    let mut t = track(&[(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 2.0), (2.0, 2.0)]);
    t.enable(0);
    let mut position = 0;
    for _ in 0..20 {
        let Some(b) = t.next_boundary() else { break };
        assert!(b >= position, "{b} < {position}");
        position = b + 1;
        t.catch_up(position, false);
    }
    assert_eq!(t.next_boundary(), None);
}

#[test]
fn a_cue_that_joins_or_changes_gets_its_flag_at_once() {
    let mut t = probe();
    t.enable(us(1.1));
    assert_eq!(active(&t), vec![1]);
    // Measured (`cue-edits-while-current`): a cue added while its time is
    // current is active at once ...
    assert!(t.insert(9, Span::from_seconds(1.0, 1.4), 9));
    assert_eq!(active(&t), vec![1, 9]);
    // ... and leaves silently when it is removed.
    assert_eq!(t.remove(9), Some(9));
    assert_eq!(active(&t), vec![1]);
    assert_eq!(t.remove(9), None);
    // A cue whose times change leaves and joins again: it enters again.
    assert!(t.retime(3, Span::from_seconds(1.0, 3.5)));
    assert_eq!(active(&t), vec![3, 1]);
    assert!(t.retime(3, Span::from_seconds(0.2, 3.5)));
    assert_eq!(active(&t), vec![3, 1]);
    // It leaves for a time that does not contain the position.
    assert!(!t.retime(3, Span::from_seconds(3.0, 3.5)));
    assert_eq!(active(&t), vec![1]);
    assert!(!t.retime(1, Span::from_seconds(1.0, 1.05)));
    assert!(active(&t).is_empty());
    assert!(t.retime(1, Span::from_seconds(1.0, 1.5)));
    assert_eq!(active(&t), vec![1]);
    // The order follows the times (measured: D moved before B).
    t.retime(3, Span::from_seconds(0.2, 3.5));
    let order: Vec<u64> = t.payloads().copied().collect();
    assert_eq!(order, vec![3, 0, 1, 2]);
    // A cue that is not in the track does not join by a change of times.
    assert!(!t.retime(77, Span::from_seconds(1.0, 2.0)));
    // The boundary follows the flags: C starts at 1.2, before B ends.
    assert_eq!(t.next_boundary(), Some(us(1.2)));
    t.retime(2, Span::from_seconds(9.0, 9.5));
    assert_eq!(t.next_boundary(), Some(us(1.5)));
}

#[test]
fn a_load_replaces_the_cues_and_flags_those_at_the_position() {
    let mut t = probe();
    t.enable(us(1.1));
    let items = vec![
        (10, Span::from_seconds(0.0, 5.0), 10),
        (11, Span::from_seconds(2.0, 3.0), 11),
    ];
    assert_eq!(t.load(items), vec![10]);
    assert_eq!(active(&t), vec![10]);
    assert_eq!(t.len(), 2);
    assert!(t.enabled());
    assert_eq!(t.next_boundary(), Some(us(2.0)));
    // A load of a track that is not enabled flags nothing.
    let mut t = probe();
    assert!(
        t.load(vec![(1, Span::from_seconds(0.0, 5.0), 1)])
            .is_empty()
    );
    assert!(active(&t).is_empty());
    assert_eq!(t.enable(0), vec![1]);
}

/// The cues that contain `position`, by brute force, in cue order.
fn brute(cues: &[(Span, u64)], position: i64) -> Vec<u64> {
    let mut v: Vec<(Order, u64)> = cues
        .iter()
        .filter(|(s, _)| s.contains(position))
        .map(|(s, id)| (s.order(*id), *id))
        .collect();
    v.sort_unstable();
    v.into_iter().map(|(_, id)| id).collect()
}

/// A small generator of numbers (no dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

#[test]
fn updates_agree_with_a_scan_of_all_cues() {
    // Random cues (equal starts, zero lengths, ends before starts) and a
    // random walk of steps and seeks: the flags equal the scan, the events
    // are exactly the difference of the sets (plus the missed cues of a
    // step), and the boundary is ahead of the position.
    let mut rng = Lcg(7);
    for round in 0..40 {
        let n = 1 + rng.next(60);
        let cues: Vec<(Span, u64)> = (0..n)
            .map(|id| {
                let start = rng.next(40) as i64 * 100;
                let end = start + rng.next(30) as i64 * 100 - 300;
                (Span { start, end }, id)
            })
            .collect();
        let mut t = TrackCues::new();
        for &(s, id) in &cues {
            t.insert(id, s, id);
        }
        let mut position = rng.next(4000) as i64;
        t.enable(position);
        assert_eq!(active(&t), brute(&cues, position), "round {round}");
        for _ in 0..60 {
            let before: Vec<u64> = active(&t);
            let jump = rng.next(4) == 0;
            let last = position;
            position = if jump {
                rng.next(4000) as i64
            } else {
                position + 1 + rng.next(500) as i64
            };
            let changes = t.catch_up(position, jump);
            let after = brute(&cues, position);
            assert_eq!(active(&t), after, "round {round}");
            let entered: HashSet<u64> = changes
                .iter()
                .filter(|c| c.enter)
                .map(|c| c.payload)
                .collect();
            let exited: HashSet<u64> = changes
                .iter()
                .filter(|c| !c.enter)
                .map(|c| c.payload)
                .collect();
            for id in &after {
                assert!(entered.contains(id) || before.contains(id), "round {round}");
            }
            for id in &before {
                assert!(exited.contains(id) || after.contains(id), "round {round}");
            }
            for &id in &entered {
                // A cue that entered and was not active before and is not
                // after is a missed cue of a step: it also exited.
                if !before.contains(&id) && !after.contains(&id) {
                    assert!(!jump && exited.contains(&id), "round {round}");
                    let span = cues[id as usize].0;
                    assert!(span.start >= last && span.end <= position);
                }
            }
            if jump {
                let a: HashSet<u64> = after.iter().copied().collect();
                let b: HashSet<u64> = before.iter().copied().collect();
                assert_eq!(
                    entered,
                    a.difference(&b).copied().collect(),
                    "round {round}"
                );
                assert_eq!(exited, b.difference(&a).copied().collect(), "round {round}");
            }
            if let Some(b) = t.next_boundary() {
                assert!(b >= position, "round {round}: {b} < {position}");
            }
        }
    }
}

#[test]
fn the_sequence_keeps_its_order_through_inserts_and_removals() {
    let mut rng = Lcg(3);
    let mut seq: Seq<u64, u64> = Seq::new();
    let mut model: Vec<u64> = Vec::new();
    for _ in 0..6000 {
        let key = rng.next(2000);
        if rng.next(3) == 0 {
            let had = model.binary_search(&key).is_ok();
            assert_eq!(seq.remove(&key), had);
            if let Ok(at) = model.binary_search(&key) {
                model.remove(at);
            }
        } else if let Err(at) = model.binary_search(&key) {
            model.insert(at, key);
            seq.insert(key, key + 1);
        }
        assert_eq!(seq.len(), model.len());
    }
    let all: Vec<u64> = seq.iter().map(|e| e.0).collect();
    assert_eq!(all, model);
    for (i, &k) in model.iter().enumerate() {
        assert_eq!(seq.nth(i), Some(&(k, k + 1)));
    }
    assert_eq!(seq.nth(model.len()), None);
    let pairs: Vec<(u64, u64)> = model.iter().map(|&k| (k, k)).collect();
    let rebuilt = Seq::from_sorted(&pairs);
    assert_eq!(rebuilt.len(), model.len());
    assert_eq!(
        rebuilt.nth(model.len() - 1).map(|e| e.0),
        model.last().copied()
    );
}

// ----- The hostile shapes of the brief (ADR 0048 notes of step 4b) -----

#[test]
fn a_hundred_thousand_cues_with_the_same_start_enter_in_one_update() {
    let mut t = TrackCues::new();
    let items: Vec<(CueId, Span, u64)> = (0..100_000)
        .map(|id| (id, Span::from_seconds(1.0, 2.0 + id as f64 * 1e-6), id))
        .collect();
    t.enable(0);
    assert!(t.load(items).is_empty());
    assert_eq!(t.len(), 100_000);
    assert_eq!(t.next_boundary(), Some(us(1.0)));
    let changes = t.catch_up(us(1.0) + 1, false);
    assert_eq!(changes.len(), 100_000);
    assert!(changes.iter().all(|c| c.enter));
    assert_eq!(t.active_len(), 100_000);
    // Reads by index are cheap, and in cue order (the later end first).
    assert_eq!(t.active_nth(0), Some(99_999));
    assert_eq!(t.active_nth(99_999), Some(0));
    // The exits are one update too (in cue order of their ends).
    let changes = t.catch_up(us(3.0), false);
    assert_eq!(changes.len(), 100_000);
    assert!(changes.iter().all(|c| !c.enter));
    assert_eq!(t.active_len(), 0);
    assert_eq!(t.next_boundary(), None);
}

#[test]
fn a_hundred_thousand_cues_of_one_millisecond_make_a_boundary_each() {
    // 100,000 cues of 1 ms in 100 s of media: each update is a few
    // operations on the sets, however many cues there are.
    let items: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| {
            let start = id as f64 * 1e-3;
            (id, Span::from_seconds(start, start + 1e-3 - 1e-6), id)
        })
        .collect();
    let mut t = TrackCues::new();
    t.load(items);
    t.enable(0);
    assert_eq!(active(&t), vec![0]);
    let mut updates = 0;
    let mut enters = 0;
    while let Some(b) = t.next_boundary() {
        for c in t.catch_up(b + 1, false) {
            enters += usize::from(c.enter);
        }
        updates += 1;
    }
    // One update for each start and each end, and a step that sees both
    // the end of a cue and the start of the next at once.
    assert!((100_000..=200_000).contains(&updates), "{updates}");
    assert_eq!(enters, 99_999);
    // The same media in steps of 16 ms: the cues in between are missed
    // and the work is the same cues once.
    let items: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| {
            let start = id as f64 * 1e-3;
            (id, Span::from_seconds(start, start + 0.5e-3), id)
        })
        .collect();
    let mut t = TrackCues::new();
    t.load(items);
    t.enable(0);
    let mut position = 0;
    let mut seen = 0;
    while position < us(100.0) {
        position += 16_000;
        seen += t.catch_up(position, false).len();
    }
    // Each cue enters and exits once (the first one was active at 0).
    assert_eq!(seen, 2 * 100_000 - 1);
}

#[test]
fn a_seek_over_a_hundred_thousand_cues_changes_only_the_cues_at_the_ends() {
    let items: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| {
            let start = id as f64 * 1e-3;
            (id, Span::from_seconds(start, start + 0.5e-3), id)
        })
        .collect();
    let mut t = TrackCues::new();
    t.load(items);
    t.enable(us(50.0) + 100);
    assert_eq!(active(&t), vec![50_000]);
    let changes = t.catch_up(us(10.0) + 100, true);
    assert_eq!(events(changes), vec![(true, 10_000), (false, 50_000)]);
    // Cues in between did not change (not even a visit of the active
    // sequence: it holds one cue).
    assert_eq!(active(&t), vec![10_000]);
}

#[test]
fn changes_of_one_cue_in_a_loop_stay_cheap() {
    // `addCue`, `removeCue` and `startTime` in a loop on a track of 100,000
    // cues: each call is a few operations on the sets and the sequence.
    let items: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| (id, Span::from_seconds(id as f64, id as f64 + 0.5), id))
        .collect();
    let mut t = TrackCues::new();
    t.load(items);
    t.enable(us(500.0));
    for i in 0..50_000u64 {
        let id = 200_000 + i;
        let entered = t.insert(id, Span::from_seconds(500.0, 501.0), id);
        assert!(entered);
        assert!(t.retime(id, Span::from_seconds(500.0, 502.0)));
        assert_eq!(t.remove(id), Some(id));
        if i < 20 {
            // Another cue's start moves across the track.
            assert!(!t.retime(7, Span::from_seconds(i as f64, i as f64 + 0.1)) || i == 500);
        }
    }
    assert_eq!(t.len(), 100_000);
}

/// The costs of the operations on a track of 100,000 cues, printed:
/// `cargo test --release -p swb-web --lib cue_timeline::tests::costs -- --ignored --nocapture`.
#[test]
#[ignore = "prints timings"]
fn costs() {
    use std::time::Instant;
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let spread: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| {
            let s = id as f64 * 1e-3;
            (id, Span::from_seconds(s, s + 0.9e-3), id)
        })
        .collect();
    let same: Vec<(CueId, Span, u64)> = (0..100_000u64)
        .map(|id| (id, Span::from_seconds(1.0, 2.0 + id as f64 * 1e-6), id))
        .collect();
    let mut t = TrackCues::new();
    let start = Instant::now();
    t.load(spread.clone());
    println!("load 100,000 cues: {:.1} ms", ms(start));
    let start = Instant::now();
    t.enable(0);
    println!("enable (scan): {:.1} ms", ms(start));
    let start = Instant::now();
    for _ in 0..1000 {
        let b = t.next_boundary().unwrap();
        t.catch_up(b + 1, false);
    }
    println!(
        "one update of playback (1,000 averaged): {:.2} µs",
        ms(start) * 1e3 / 1000.0
    );
    let start = Instant::now();
    t.catch_up(us(90.0), true);
    println!("seek over 80,000 cues: {:.1} ms", ms(start));
    let start = Instant::now();
    t.catch_up(us(5.0), true);
    println!("seek back over 85,000 cues: {:.1} ms", ms(start));
    let start = Instant::now();
    for i in 0..10_000u64 {
        let id = 500_000 + i;
        t.insert(id, Span::from_seconds(50.0, 51.0), id);
        t.retime(id, Span::from_seconds(60.0, 61.0));
        t.remove(id);
    }
    println!(
        "insert, retime, remove (10,000 averaged): {:.2} µs",
        ms(start) * 1e3 / 10_000.0
    );
    let start = Instant::now();
    for i in 0..10_000 {
        std::hint::black_box(t.nth(i * 9));
    }
    println!(
        "cues[i] (10,000 averaged): {:.2} µs",
        ms(start) * 1e3 / 10_000.0
    );
    t.disable();
    let start = Instant::now();
    t.load(same);
    println!("load 100,000 cues with one start: {:.1} ms", ms(start));
    t.enable(0);
    let start = Instant::now();
    let changes = t.catch_up(us(1.0) + 1, false);
    println!(
        "update that enters {} cues: {:.1} ms",
        changes.len(),
        ms(start)
    );
    let start = Instant::now();
    let mut sorted = changes;
    sorted.sort_by_cached_key(|c| (c.time, c.order, !c.enter));
    println!("sort of those events: {:.1} ms", ms(start));
    let start = Instant::now();
    let changes = t.catch_up(us(3.0), false);
    println!(
        "update that exits {} cues: {:.1} ms",
        changes.len(),
        ms(start)
    );
}
