//! The timing model of one animation element: its intervals and the
//! simple-time progress at a time of its timeline (SMIL 3.0 Timing,
//! "Computing the active duration",
//! <https://www.w3.org/TR/SMIL3/smil-timing.html#q78>, and "Interval
//! timing", <https://www.w3.org/TR/SMIL3/smil-timing.html#q90>; SVG
//! Animations 2 §2.3, <https://svgwg.org/specs/animations/#TimingAttributes>).
//!
//! swb resolves only offset times (no events, no syncbase), so every
//! interval is known when the attributes are read: [`Timing::new`] builds
//! the list once and [`Timing::sample`] finds the interval of a time by
//! binary search and the place in the repeat with one remainder, so a
//! sample costs O(log n) in the number of `begin` values and nothing in
//! the number of repeats (a `dur` of 1 ns that repeats for ever costs the
//! same as one of 1 hour). The rules that the specifications leave open
//! follow Chromium 148 (ADR 0049 section 3; cases `begin-*`, `end-*`,
//! `repeat-*`, `fill-*` and `dur-*` of `tools/probes/smil.json`).

use super::clock;

/// The most intervals of one animation element (one per `begin` value). A
/// longer `begin` list keeps its first values.
pub(crate) const MAX_INTERVALS: usize = 10_000;

/// The `restart` attribute (SMIL 3.0 §5.4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Restart {
    /// A begin during an interval ends it and starts a new one (default).
    Always,
    /// A begin during an interval is ignored.
    WhenNotActive,
    /// Only the first interval.
    Never,
}

/// The timing attributes of one animation element, as read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TimingAttributes<'a> {
    pub(crate) begin: Option<&'a str>,
    pub(crate) end: Option<&'a str>,
    pub(crate) dur: Option<&'a str>,
    pub(crate) repeat_count: Option<&'a str>,
    pub(crate) repeat_dur: Option<&'a str>,
    pub(crate) fill: Option<&'a str>,
    pub(crate) restart: Option<&'a str>,
}

/// The resolved timing of one animation element.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Timing {
    /// The intervals `[begin, end)` in µs in increasing order; `end` can be
    /// infinite. Intervals that end at or before time 0 are not in it.
    intervals: Vec<(f64, f64)>,
    /// The simple duration in µs; `None` for indefinite.
    dur: Option<f64>,
    /// `fill="freeze"`.
    freeze: bool,
}

/// The state of an animation at one time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sample {
    /// No effect: before the first interval, after an interval without
    /// `freeze`, or no interval at all.
    None,
    /// In an interval, or frozen after it: the progress in the simple
    /// duration (0 to 1) and the begin of the interval in µs (the priority
    /// of the animation among the animations of one attribute).
    Effect {
        progress: f64,
        /// The number of the repeat (0 for the first), for `accumulate`.
        iteration: f64,
        begin: f64,
        /// True while the interval is active (not frozen).
        active: bool,
    },
}

/// When the output of an animation changes next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Next {
    /// Never again (with the time running forward).
    Never,
    /// At this time of the timeline.
    At(f64),
    /// All the time: the progress moves.
    Continuous,
}

/// Seconds as whole microseconds (rounded).
fn micros(seconds: f64) -> f64 {
    (seconds * 1e6).round()
}

impl Timing {
    /// The timing of the attributes `a` (SMIL 3.0 §5.4.5 for the
    /// intervals, §5.4.4 for the active duration).
    pub(crate) fn new(a: &TimingAttributes<'_>) -> Timing {
        let dur = clock::simple_duration(a.dur)
            .map(micros)
            .filter(|d| *d > 0.0);
        let active = active_duration(dur, a);
        let begins: Vec<f64> = match a.begin {
            None => vec![0.0],
            Some(text) => clock::offset_list(text).into_iter().map(micros).collect(),
        };
        let ends = a.end.map(|text| {
            clock::offset_list(text)
                .into_iter()
                .map(micros)
                .collect::<Vec<_>>()
        });
        let restart = match a
            .restart
            .map(|r| r.trim_matches(swb_dom::is_html_whitespace))
        {
            Some("never") => Restart::Never,
            Some("whenNotActive") => Restart::WhenNotActive,
            _ => Restart::Always,
        };
        let freeze = a
            .fill
            .is_some_and(|f| f.trim_matches(swb_dom::is_html_whitespace) == "freeze");
        Timing {
            intervals: intervals(&begins, ends.as_deref(), active, restart),
            dur,
            freeze,
        }
    }

    /// The state at the timeline time `t` (seconds, at least 0).
    pub(crate) fn sample(&self, t: f64) -> Sample {
        if t.is_nan() {
            return Sample::None;
        }
        let t = (t * 1e6).floor();
        let index = self.intervals.partition_point(|&(begin, _)| begin <= t);
        let Some(&(begin, end)) = index.checked_sub(1).and_then(|i| self.intervals.get(i)) else {
            return Sample::None;
        };
        if t < end {
            let progress = self.dur.map_or(0.0, |d| fraction((t - begin) % d, d));
            let iteration = self.dur.map_or(0.0, |d| count(((t - begin) / d).floor()));
            return Sample::Effect {
                progress,
                iteration,
                begin,
                active: true,
            };
        }
        if !self.freeze {
            return Sample::None;
        }
        // The value at the end of the active duration: the end of the
        // last repeat when it ends a repeat, else the place in it (SMIL 3.0
        // §5.4.4, "the frozen value").
        let progress = self.dur.map_or(0.0, |d| {
            let length = end - begin;
            let rest = length % d;
            if rest == 0.0 && length > 0.0 {
                1.0
            } else {
                fraction(rest, d)
            }
        });
        // The repeat that the frozen value ends.
        let iteration = self.dur.map_or(0.0, |d| {
            let length = end - begin;
            let whole = (length / d).floor();
            count(if length % d == 0.0 && length > 0.0 {
                whole - 1.0
            } else {
                whole
            })
        });
        Sample::Effect {
            progress,
            iteration,
            begin,
            active: false,
        }
    }

    /// [`Timing::next_micros`] in seconds.
    pub(crate) fn next(&self, t: f64) -> Next {
        match self.next_micros((t * 1e6).floor()) {
            Next::At(time) => Next::At(time / 1e6),
            other => other,
        }
    }

    /// When the output can change next after the time `t` (µs).
    fn next_micros(&self, t: f64) -> Next {
        if t.is_nan() {
            return Next::Never;
        }
        let index = self.intervals.partition_point(|&(begin, _)| begin <= t);
        let current = index.checked_sub(1).and_then(|i| self.intervals.get(i));
        if let Some(&(_, end)) = current
            && t < end
        {
            if self.dur.is_some() {
                return Next::Continuous;
            }
            if end.is_finite() {
                return Next::At(end);
            }
            return Next::Never;
        }
        match self.intervals.get(index) {
            Some(&(begin, _)) => Next::At(begin),
            None => Next::Never,
        }
    }

    /// The timing with no interval (a placeholder).
    pub(crate) fn never() -> Timing {
        Timing {
            intervals: Vec::new(),
            dur: None,
            freeze: false,
        }
    }

    /// True if the animation has no interval.
    pub(crate) fn is_never(&self) -> bool {
        self.intervals.is_empty()
    }
}

/// A repeat number: at least 0, 0 for one that is not finite.
fn count(n: f64) -> f64 {
    if n.is_finite() { n.max(0.0) } else { 0.0 }
}

/// `rest / d` in 0 to 1; 0 for a value that is not finite (a huge time
/// minus a huge begin).
fn fraction(rest: f64, d: f64) -> f64 {
    let p = rest / d;
    if p.is_finite() {
        p.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// The active duration (µs) without `end` (SMIL 3.0 §5.4.4,
/// "intermediate active duration"): the smaller of `dur` times
/// `repeatCount` and `repeatDur` where given, else `dur`; infinite for
/// indefinite.
fn active_duration(dur: Option<f64>, a: &TimingAttributes<'_>) -> f64 {
    let simple = dur.unwrap_or(f64::INFINITY);
    let count = clock::repeat_count(a.repeat_count);
    let repeat_dur = clock::repeat_duration(a.repeat_dur).map(micros);
    let by_count = count.map(|c| simple * c);
    match (by_count, repeat_dur) {
        (None, None) => simple,
        (Some(c), None) => c,
        (None, Some(r)) => r,
        (Some(c), Some(r)) => c.min(r),
    }
    .max(0.0)
}

/// The intervals of the sorted `begins`: each ends at its active duration,
/// at the first `end` value at or after its begin (when `end` has offsets;
/// none such: no interval), and with `restart="always"` at the next begin.
/// Intervals that end at or before time 0 are dropped (measured: a negative
/// `begin` whose interval ends before 0 shows nothing, also with
/// `freeze`); so are empty ones.
fn intervals(
    begins: &[f64],
    ends: Option<&[f64]>,
    active: f64,
    restart: Restart,
) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    let mut busy_until = f64::NEG_INFINITY;
    for (i, &begin) in begins.iter().enumerate().take(MAX_INTERVALS) {
        if restart == Restart::Never && !out.is_empty() {
            break;
        }
        if restart == Restart::WhenNotActive && begin < busy_until {
            continue;
        }
        let mut end = begin + active;
        if let Some(ends) = ends.filter(|e| !e.is_empty()) {
            let first = ends.partition_point(|&e| e < begin);
            match ends.get(first) {
                Some(&e) => end = end.min(e),
                None => continue,
            }
        }
        if restart == Restart::Always
            && let Some(&next) = begins.get(i + 1)
        {
            end = end.min(next);
        }
        if end.is_nan() || end <= begin {
            continue;
        }
        busy_until = end;
        if end > 0.0 {
            out.push((begin, end));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(attrs: &[(&str, &str)]) -> Timing {
        let get = |name: &str| attrs.iter().find(|a| a.0 == name).map(|a| a.1);
        Timing::new(&TimingAttributes {
            begin: get("begin"),
            end: get("end"),
            dur: get("dur"),
            repeat_count: get("repeatCount"),
            repeat_dur: get("repeatDur"),
            fill: get("fill"),
            restart: get("restart"),
        })
    }

    /// The progress at `t`, or `None` without an effect.
    fn at(t: &Timing, time: f64) -> Option<f64> {
        match t.sample(time) {
            Sample::None => None,
            Sample::Effect { progress, .. } => Some(progress),
        }
    }

    fn close(a: Option<f64>, b: Option<f64>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-9,
            (None, None) => true,
            _ => false,
        }
    }

    #[track_caller]
    fn check(t: &Timing, cases: &[(f64, Option<f64>)]) {
        for &(time, want) in cases {
            let got = at(t, time);
            assert!(close(got, want), "at {time}: {got:?}, want {want:?}");
        }
    }

    #[test]
    fn simple_interval() {
        let t = timing(&[("dur", "5s")]);
        check(
            &t,
            &[(0.0, Some(0.0)), (2.5, Some(0.5)), (5.0, None), (7.0, None)],
        );
        let t = timing(&[("dur", "5s"), ("fill", "freeze")]);
        check(&t, &[(5.0, Some(1.0)), (100.0, Some(1.0))]);
    }

    #[test]
    fn indefinite_dur_applies_the_start_for_ever() {
        for dur in ["0s", "-5s", "media", "fast", "indefinite"] {
            let t = timing(&[("dur", dur)]);
            check(&t, &[(0.0, Some(0.0)), (1e6, Some(0.0))]);
        }
        let t = timing(&[]);
        check(&t, &[(12.0, Some(0.0))]);
    }

    #[test]
    fn negative_begins() {
        let t = timing(&[("dur", "5s"), ("begin", "-2s")]);
        check(&t, &[(0.0, Some(0.4)), (2.5, Some(0.9)), (3.0, None)]);
        // Ends before 0 (or at 0): nothing, also with freeze.
        for begin in ["-6s", "-5s"] {
            let t = timing(&[("dur", "5s"), ("begin", begin), ("fill", "freeze")]);
            check(&t, &[(0.0, None), (10.0, None)]);
        }
        let t = timing(&[
            ("dur", "5s"),
            ("begin", "-12s"),
            ("repeatCount", "indefinite"),
        ]);
        check(&t, &[(0.0, Some(0.4)), (3.0, Some(0.0)), (8.0, Some(0.0))]);
    }

    #[test]
    fn begin_lists_restart() {
        let t = timing(&[("dur", "4s"), ("begin", "1s;2s")]);
        check(&t, &[(1.5, Some(0.125)), (3.0, Some(0.25)), (6.0, None)]);
        let t = timing(&[("dur", "4s"), ("begin", "1s;2s"), ("restart", "never")]);
        check(&t, &[(2.0, Some(0.25)), (5.0, None)]);
        let t = timing(&[
            ("dur", "4s"),
            ("begin", "1s;2s"),
            ("restart", "whenNotActive"),
        ]);
        check(&t, &[(2.0, Some(0.25)), (5.0, None)]);
        let t = timing(&[("dur", "2s"), ("begin", "-1s;4s")]);
        check(&t, &[(0.0, Some(0.5)), (1.0, None), (5.0, Some(0.5))]);
    }

    #[test]
    fn ends() {
        let t = timing(&[("dur", "5s"), ("end", "3s"), ("fill", "freeze")]);
        check(&t, &[(2.9, Some(0.58)), (3.0, Some(0.6)), (6.0, Some(0.6))]);
        let t = timing(&[("dur", "5s"), ("begin", "3s"), ("end", "1s")]);
        check(&t, &[(0.0, None), (3.0, None), (4.0, None)]);
        let t = timing(&[("dur", "5s"), ("begin", "3s"), ("end", "3s")]);
        check(&t, &[(3.0, None)]);
        let t = timing(&[("dur", "5s"), ("begin", "0s;6s"), ("end", "2s;8s")]);
        check(
            &t,
            &[(1.0, Some(0.2)), (2.0, None), (7.0, Some(0.2)), (8.0, None)],
        );
        let t = timing(&[("dur", "5s"), ("end", "indefinite")]);
        check(&t, &[(2.5, Some(0.5)), (5.0, None)]);
        let t = timing(&[("end", "4s"), ("fill", "freeze")]);
        check(&t, &[(3.9, Some(0.0)), (4.0, Some(0.0))]);
        let t = timing(&[
            ("dur", "5s"),
            ("end", "8s"),
            ("repeatCount", "indefinite"),
            ("fill", "freeze"),
        ]);
        check(&t, &[(7.9, Some(0.58)), (8.0, Some(0.6))]);
    }

    #[test]
    fn repeats() {
        let t = timing(&[("dur", "4s"), ("repeatCount", "2"), ("fill", "freeze")]);
        check(
            &t,
            &[(3.9, Some(0.975)), (4.0, Some(0.0)), (8.0, Some(1.0))],
        );
        let t = timing(&[("dur", "4s"), ("repeatCount", "2.5"), ("fill", "freeze")]);
        check(
            &t,
            &[(9.0, Some(0.25)), (10.0, Some(0.5)), (11.0, Some(0.5))],
        );
        let t = timing(&[("dur", "4s"), ("repeatDur", "10s"), ("fill", "freeze")]);
        check(&t, &[(9.9, Some(0.475)), (10.0, Some(0.5))]);
        let t = timing(&[
            ("dur", "4s"),
            ("repeatDur", "10s"),
            ("repeatCount", "2"),
            ("fill", "freeze"),
        ]);
        check(&t, &[(8.0, Some(1.0))]);
        let t = timing(&[("dur", "4s"), ("repeatCount", "1e9")]);
        check(&t, &[(5.0, Some(0.25)), (4_000_000_000.5, None)]);
        for bad in ["0", "-2", "many"] {
            let t = timing(&[("dur", "4s"), ("repeatCount", bad)]);
            check(&t, &[(3.0, Some(0.75)), (5.0, None)]);
        }
    }

    #[test]
    fn the_clock_rings() {
        // `begin="-X s"`, `dur` 60 s, repeating: progress (X + t) mod 60 / 60.
        let t = timing(&[
            ("dur", "60s"),
            ("begin", "-30.250s"),
            ("repeatCount", "indefinite"),
        ]);
        check(&t, &[(61.0, Some(31.25 / 60.0)), (29.75, Some(0.0))]);
        let t = timing(&[
            ("dur", "86400s"),
            ("begin", "-43200.250s"),
            ("repeatCount", "indefinite"),
        ]);
        check(
            &t,
            &[(43199.75, Some(0.0)), (0.0, Some(43200.25 / 86400.0))],
        );
    }

    #[test]
    fn hostile_numbers_cost_one_step() {
        let t = timing(&[("dur", "0.000000001s"), ("repeatCount", "indefinite")]);
        let p = at(&t, 1e9 + 0.5);
        assert!(p.is_some_and(|p| (0.0..=1.0).contains(&p)));
        let huge = format!("-{}s", "9".repeat(300));
        let t = timing(&[
            ("dur", "5s"),
            ("begin", &huge),
            ("repeatCount", "indefinite"),
        ]);
        assert!(at(&t, 1.0).is_some_and(|p| (0.0..=1.0).contains(&p)));
        let t = timing(&[("dur", "5s"), ("repeatCount", "1e308")]);
        assert!(at(&t, 1e300).is_some());
        assert_eq!(t.sample(f64::NAN), Sample::None);
        assert_eq!(t.next(f64::NAN), Next::Never);
        let t = timing(&[("dur", "5s"), ("begin", "NaN")]);
        assert!(t.is_never());
        let list: Vec<String> = (0..100_000).map(|i| format!("{i}s")).collect();
        let t = timing(&[("dur", "0.5s"), ("begin", &list.join(";"))]);
        assert_eq!(t.intervals.len(), MAX_INTERVALS);
    }

    #[test]
    fn next_changes() {
        let t = timing(&[("dur", "5s"), ("begin", "2s")]);
        assert_eq!(t.next(0.0), Next::At(2.0));
        assert_eq!(t.next(3.0), Next::Continuous);
        assert_eq!(t.next(8.0), Next::Never);
        let t = timing(&[("end", "4s")]);
        assert_eq!(t.next(1.0), Next::At(4.0));
        let t = timing(&[]);
        assert_eq!(t.next(1.0), Next::Never);
    }
}
