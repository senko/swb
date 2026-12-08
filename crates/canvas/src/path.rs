//! The current path of a 2D context (HTML "path objects",
//! <https://html.spec.whatwg.org/multipage/canvas.html#path-objects>): the
//! subpaths that `moveTo`, `lineTo`, `rect`, `arc`, `ellipse`, `arcTo` and
//! the curve methods build, kept as polylines in device space (the standard:
//! each point is transformed by the matrix of its call).
//!
//! Curves are flattened when they are added, by the textbook bounds of the
//! distance between a curve and its polygon (ADR 0051 section 10; the
//! constants [`TOLERANCE`] and [`MIN_STEPS_PER_QUARTER`] are fitted to the
//! answers of Chromium 148):
//!
//! - An arc of radius `r` (device pixels) and sweep `t` is cut into `n`
//!   equal steps, the smallest `n` for which the sagitta of a step,
//!   `r (1 - cos(t / 2n))`, is at most [`TOLERANCE`], and which is at least
//!   [`MIN_STEPS_PER_QUARTER`] per quarter turn.
//! - A quadratic Bezier curve is cut into `n` equal steps in the parameter,
//!   the smallest `n` for which the distance bound `|p0 - 2 c + p| / (4 n^2)`
//!   (from the second derivative; interpolation error `h^2 / 8 * max|B''|`)
//!   is at most [`TOLERANCE`]. A cubic curve uses `3 M / (4 n^2)`, `M` the
//!   larger of the two second differences of its control points.
//!
//! The polygons are inscribed in the curves (the vertices lie on them).

#![allow(
    clippy::many_single_char_names,
    reason = "the names of the standard: x, y, r"
)]

use std::f64::consts::{FRAC_PI_2, PI};

use crate::Matrix;

/// A point in device space.
pub(crate) type Pt = (f64, f64);

/// The most points that a path holds; further points are dropped (a path of
/// 2 Mi points is 32 MiB, and its edges 96 MiB while it is filled).
pub(crate) const MAX_POINTS: usize = 1 << 21;

/// The largest distance of a curve from its polygon, in device pixels. The
/// value is the sagitta of a 16-gon at radius 10 (0.19 px), the largest
/// circle that the probe measured, where Chromium's polygon still has 16
/// sides (fitted, ADR 0051 section 10).
const TOLERANCE: f64 = 0.2;

/// The fewest steps of an arc per quarter turn: Chromium's circles of radius
/// 3.5 to 10 are polygons of 16 sides (fitted to the probe answers; the
/// sagitta rule alone gives fewer steps below a radius of 10, more above).
const MIN_STEPS_PER_QUARTER: f64 = 4.0;

/// The most line segments of one Bezier curve or of one arc.
const MAX_CHORDS: usize = 4096;

/// A subpath: its points and whether `closePath` closed it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Subpath {
    pub(crate) points: Vec<Pt>,
    pub(crate) closed: bool,
}

/// The current path.
#[derive(Clone, Debug, Default)]
pub(crate) struct Path {
    subpaths: Vec<Subpath>,
    count: usize,
    /// True once a point was dropped at [`MAX_POINTS`] (logged once).
    overflowed: bool,
}

impl Path {
    /// `beginPath()`.
    pub(crate) fn clear(&mut self) {
        self.subpaths.clear();
        self.count = 0;
        self.overflowed = false;
    }

    /// The subpaths.
    pub(crate) fn subpaths(&self) -> &[Subpath] {
        &self.subpaths
    }

    /// The number of points.
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// The last point of the last subpath.
    pub(crate) fn current(&self) -> Option<Pt> {
        self.subpaths.last().and_then(|s| s.points.last()).copied()
    }

    /// True if `n` more points fit; logs the first time that they do not.
    fn room(&mut self, n: usize) -> bool {
        if self.count.saturating_add(n) <= MAX_POINTS {
            return true;
        }
        if !self.overflowed {
            self.overflowed = true;
            log::warn!("a canvas path has more than {MAX_POINTS} points: the rest is dropped");
        }
        false
    }

    /// `moveTo`: a new subpath with the point. A subpath that holds only
    /// its start point is replaced (the same shape, less memory).
    pub(crate) fn move_to(&mut self, p: Pt) {
        if let Some(last) = self.subpaths.last_mut()
            && last.points.len() == 1
            && !last.closed
        {
            last.points[0] = p;
            return;
        }
        if !self.room(1) {
            return;
        }
        self.subpaths.push(Subpath {
            points: vec![p],
            closed: false,
        });
        self.count += 1;
    }

    /// "Ensure there is a subpath for the point".
    pub(crate) fn ensure(&mut self, p: Pt) {
        if self.subpaths.is_empty() {
            self.move_to(p);
        }
    }

    /// `lineTo`: a straight line from the current point; the point starts a
    /// subpath if there is none.
    pub(crate) fn line_to(&mut self, p: Pt) {
        if self.subpaths.is_empty() {
            self.move_to(p);
            return;
        }
        if !self.room(1) {
            return;
        }
        if let Some(last) = self.subpaths.last_mut() {
            last.points.push(p);
            self.count += 1;
        }
    }

    /// `closePath`: marks the last subpath closed and starts a new one at
    /// its first point. A subpath of one point stays as it is: that is
    /// right for fills (a point has no area), but strokes will need it
    /// (a closed one-point subpath strokes as a dot with round or square
    /// caps; the HTML `closePath()` marks it closed).
    pub(crate) fn close(&mut self) {
        let Some(last) = self.subpaths.last_mut() else {
            return;
        };
        if last.points.len() < 2 {
            return;
        }
        let start = last.points[0];
        last.closed = true;
        if self.room(1) {
            self.subpaths.push(Subpath {
                points: vec![start],
                closed: false,
            });
            self.count += 1;
        }
    }

    /// `rect`: a closed subpath of the four corners, then a new subpath at
    /// the first.
    pub(crate) fn rect(&mut self, corners: [Pt; 4]) {
        if !self.room(5) {
            return;
        }
        self.subpaths.push(Subpath {
            points: corners.to_vec(),
            closed: true,
        });
        self.subpaths.push(Subpath {
            points: vec![corners[0]],
            closed: false,
        });
        self.count += 5;
    }

    /// A quadratic Bezier curve from the current point.
    pub(crate) fn quad_to(&mut self, c: Pt, p: Pt) {
        let Some(p0) = self.current() else {
            return;
        };
        let n = quad_chords(p0, c, p);
        if !self.room(n) {
            return;
        }
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            let point = (
                u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p.0,
                u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p.1,
            );
            self.line_to(if i == n { p } else { point });
        }
    }

    /// A cubic Bezier curve from the current point.
    pub(crate) fn cubic_to(&mut self, c1: Pt, c2: Pt, p: Pt) {
        let Some(p0) = self.current() else {
            return;
        };
        let n = cubic_chords(p0, c1, c2, p);
        if !self.room(n) {
            return;
        }
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            let point = (
                a * p0.0 + b * c1.0 + c * c2.0 + d * p.0,
                a * p0.1 + b * c1.1 + c * c2.1 + d * p.1,
            );
            self.line_to(if i == n { p } else { point });
        }
    }

    /// The arc of the ellipse with center `(cx, cy)`, radii `rx` and `ry`,
    /// rotated by `rotation`, from the parametric angle `start` through
    /// `sweep` radians (|sweep| at most 2 pi), under `m`. A line joins the
    /// current point to the arc's start (a subpath starts there if there is
    /// none). Nothing changes if a device point is not finite.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn arc(
        &mut self,
        m: &Matrix,
        (cx, cy): Pt,
        (rx, ry): Pt,
        rotation: f64,
        start: f64,
        sweep: f64,
    ) {
        // A full path takes no more points: skip the work of cutting the arc.
        if !self.room(1) {
            return;
        }
        let map = m
            .then_before(&Matrix::new(1.0, 0.0, 0.0, 1.0, cx, cy))
            .then_before(&Matrix::rotation(rotation))
            .then_before(&Matrix::new(rx, 0.0, 0.0, ry, 0.0, 0.0));
        if !(start.is_finite() && sweep.is_finite() && map.is_finite()) {
            return;
        }
        let steps = arc_steps(&map, sweep);
        let point = |i: usize| {
            // `max(1)`: a guard against a division by zero; `arc_steps`
            // gives at least one step for any sweep that reaches this point.
            let angle = start + sweep * (i as f64 / steps.max(1) as f64);
            let (s, c) = angle.sin_cos();
            map.apply(snap(c), snap(s))
        };
        let begin = point(0);
        let end = point(steps);
        if !(begin.0.is_finite() && begin.1.is_finite() && end.0.is_finite() && end.1.is_finite()) {
            return;
        }
        if self.subpaths.is_empty() {
            self.move_to(begin);
        } else {
            self.line_to(begin);
        }
        if !self.room(steps) {
            return;
        }
        for i in 1..=steps {
            let p = point(i);
            if p.0.is_finite() && p.1.is_finite() {
                self.line_to(p);
            }
        }
    }
}

/// The number of steps of an arc of the unit circle through `sweep` radians
/// under `map` (which includes the radii): the smallest `n` for which the
/// sagitta `r (1 - cos(sweep / 2n))` of a step is at most [`TOLERANCE`], `r`
/// the larger semi-axis in device pixels (the sagitta of the polygon of an
/// ellipse is at most that of its widest circle), and at least
/// [`MIN_STEPS_PER_QUARTER`] per quarter turn. No sweep, no step.
fn arc_steps(map: &Matrix, sweep: f64) -> usize {
    let theta = sweep.abs();
    if theta == 0.0 {
        return 0;
    }
    let r = (map.a.hypot(map.b)).max(map.c.hypot(map.d));
    if !r.is_finite() {
        return 1;
    }
    // r (1 - cos(x)) <= tol  <=>  x <= acos(1 - tol / r); a step spans 2x.
    // A radius of at most tol / 2 needs no more than the minimum below.
    let by_sagitta = if r <= TOLERANCE / 2.0 {
        0.0
    } else {
        theta / (2.0 * (1.0 - TOLERANCE / r).acos())
    };
    let by_minimum = theta / FRAC_PI_2 * MIN_STEPS_PER_QUARTER;
    (by_sagitta.max(by_minimum) - 1e-9)
        .ceil()
        .clamp(1.0, MAX_CHORDS as f64) as usize
}

/// The steps of a Bezier curve for the bound `error_bound(n) = c / n^2`:
/// the smallest `n` with `c / n^2 <= TOLERANCE`.
fn bezier_steps(c: f64) -> usize {
    if !c.is_finite() {
        return MAX_CHORDS;
    }
    (c / TOLERANCE).sqrt().ceil().clamp(1.0, MAX_CHORDS as f64) as usize
}

/// The line segments of a quadratic Bezier curve: the distance bound of
/// `n` equal steps is `|p0 - 2 c + p| / (4 n^2)`.
fn quad_chords(p0: Pt, c: Pt, p: Pt) -> usize {
    let d = (p0.0 - 2.0 * c.0 + p.0).hypot(p0.1 - 2.0 * c.1 + p.1);
    bezier_steps(d / 4.0)
}

/// The line segments of a cubic Bezier curve: the distance bound of `n`
/// equal steps is `3 M / (4 n^2)`, `M` the larger second difference of the
/// control points.
fn cubic_chords(p0: Pt, c1: Pt, c2: Pt, p: Pt) -> usize {
    let d1 = (p0.0 - 2.0 * c1.0 + c2.0).hypot(p0.1 - 2.0 * c1.1 + c2.1);
    let d2 = (c1.0 - 2.0 * c2.0 + p.0).hypot(c1.1 - 2.0 * c2.1 + p.1);
    bezier_steps(0.75 * d1.max(d2))
}

/// `v`, or 0 if it is within rounding of 0 (the sine of pi is 1.2e-16).
fn snap(v: f64) -> f64 {
    if v.abs() < 1e-15 { 0.0 } else { v }
}

/// The sweep of an arc from `start` to `end` (HTML "ellipse()": a sweep of
/// 2 pi or more is the whole circle, otherwise the angle is taken modulo
/// 2 pi in the direction of the arc). An end that is a whole number of turns
/// away from a different start is the whole circle too (measured: a
/// counter-clockwise `arc(x, y, r, 0, 2 * Math.PI, true)` and a clockwise
/// `arc(x, y, r, 2 * Math.PI, 0)` draw a circle in Chromium); the same angle
/// twice is no sweep.
pub(crate) fn sweep(start: f64, end: f64, ccw: bool) -> f64 {
    let tau = 2.0 * PI;
    let d = end - start;
    if !ccw {
        if d >= tau {
            tau
        } else if d >= 0.0 {
            d
        } else {
            tau - (-d) % tau
        }
    } else if -d >= tau {
        -tau
    } else if d <= 0.0 {
        d
    } else {
        -(tau - d % tau)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_path_starts_a_new_subpath_at_its_start() {
        let mut path = Path::default();
        path.move_to((1.0, 1.0));
        path.line_to((5.0, 1.0));
        path.line_to((5.0, 5.0));
        path.close();
        path.line_to((9.0, 9.0));
        assert_eq!(path.subpaths().len(), 2);
        assert!(path.subpaths()[0].closed);
        assert_eq!(path.subpaths()[1].points, [(1.0, 1.0), (9.0, 9.0)]);
    }

    #[test]
    fn move_to_replaces_a_lone_point() {
        let mut path = Path::default();
        for i in 0..1000 {
            path.move_to((f64::from(i), 0.0));
        }
        assert_eq!(path.subpaths().len(), 1);
        assert_eq!(path.len(), 1);
        path.close();
        path.close();
        assert_eq!(path.subpaths().len(), 1);
    }

    #[test]
    fn the_sweep_follows_the_standard() {
        let tau = 2.0 * PI;
        assert!((sweep(0.0, 5.0 * PI, false) - tau).abs() < 1e-12);
        assert!((sweep(0.0, -5.0 * PI, true) + tau).abs() < 1e-12);
        assert!((sweep(PI, 0.0, false) - PI).abs() < 1e-12);
        assert!((sweep(0.0, PI, true) + PI).abs() < 1e-12);
        assert_eq!(sweep(1.0, 1.0, false), 0.0);
        assert_eq!(sweep(1.0, 1.0, true), 0.0);
        // A whole number of turns between different angles: the circle.
        assert!((sweep(0.0, tau, true) + tau).abs() < 1e-12);
        assert!((sweep(tau, 0.0, false) - tau).abs() < 1e-12);
    }

    #[test]
    fn circles_have_at_least_sixteen_sides_and_the_sagitta_bound() {
        // Radius 0.5 to 10: 16 sides (4 per quarter turn).
        for r in [0.5, 1.0, 3.5, 4.0, 5.0, 10.0] {
            let mut path = Path::default();
            path.arc(&Matrix::IDENTITY, (7.0, 7.0), (r, r), 0.0, 0.0, 2.0 * PI);
            // The start point and the steps.
            assert_eq!(path.len(), 1 + 16, "radius {r}");
        }
        // Larger circles: the sagitta of a side is at most the tolerance.
        for r in [30.0, 100.0, 1000.0] {
            let mut path = Path::default();
            path.arc(&Matrix::IDENTITY, (0.0, 0.0), (r, r), 0.0, 0.0, 2.0 * PI);
            let steps = path.len() - 1;
            assert!(steps > 16, "radius {r}");
            let sagitta = r * (1.0 - (PI / steps as f64).cos());
            assert!(sagitta <= TOLERANCE + 1e-9, "radius {r}: {sagitta}");
            // One side fewer would break the bound.
            let fewer = r * (1.0 - (PI / (steps - 1) as f64).cos());
            assert!(fewer > TOLERANCE, "radius {r}: {fewer}");
        }
    }

    #[test]
    fn a_zero_sweep_adds_only_the_start_point() {
        let mut path = Path::default();
        path.arc(&Matrix::IDENTITY, (7.0, 7.0), (5.0, 5.0), 0.0, 1.0, 0.0);
        assert_eq!(path.len(), 1);
    }

    #[test]
    fn bezier_curves_meet_the_distance_bound() {
        // A quadratic curve of second difference 8 px: n = ceil(sqrt(2 / 0.2)) = 4.
        assert_eq!(quad_chords((0.0, 0.0), (0.0, 4.0), (0.0, 0.0)), 4);
        // A straight curve needs one segment.
        assert_eq!(quad_chords((0.0, 0.0), (1.0, 1.0), (2.0, 2.0)), 1);
        // Cubic: M = 8, bound 6 / n^2 <= 0.2 gives n = 6.
        assert_eq!(
            cubic_chords((0.0, 0.0), (0.0, 4.0), (0.0, 0.0), (0.0, 0.0)),
            6
        );
        // Huge or non-finite curves are capped.
        assert_eq!(
            quad_chords((0.0, 0.0), (1e300, 0.0), (0.0, 0.0)),
            MAX_CHORDS
        );
        assert_eq!(
            quad_chords((0.0, 0.0), (f64::NAN, 0.0), (0.0, 0.0)),
            MAX_CHORDS
        );
    }

    #[test]
    fn an_arc_with_a_non_finite_point_adds_nothing() {
        let mut path = Path::default();
        path.arc(
            &Matrix::IDENTITY,
            (1e308, 1e308),
            (1e308, 1e308),
            0.0,
            0.0,
            PI,
        );
        assert_eq!(path.len(), 0);
    }
}
