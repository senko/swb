//! The outline of a stroke: the convex polygons of its segments, joins, caps
//! and dots (HTML "trace a path", step 7, "line styles":
//! <https://html.spec.whatwg.org/multipage/canvas.html#trace-a-path>), in
//! device space, clipped to the visible region, each with a positive area so
//! that one non-zero fill is their union.
//!
//! - A segment is the rectangle that a line of the width sweeps along it.
//! - A join (between two segments that turn) is the triangle of its point
//!   and the two outer corners (`bevel`), with the miter point if
//!   `1 / sin(theta / 2) <= miterLimit` (`miter`, `theta` the angle between
//!   the segments), or the fan of the arc between the corners (`round`).
//! - A cap (at the ends of an open piece): nothing (`butt`), the half disc
//!   (`round`), or the half square (`square`). A dot: the disc or the square.
//!
//! Arcs are cut by the rule of the path's arcs at their radius in device
//! pixels ([`crate::path::arc_steps_for`]).

use super::{
    Fine, HALF_TURN, LineCap, LineJoin, LineStyle, MAX_COORDINATE, PenSpace, Piece, Tracing, add,
    angle, dot_product, perp, scaled, sub, unit, walk,
};
use crate::path::{Path, Pt};

/// The largest distance of the outline's polygon of a curve from the
/// curve's offset, in device pixels (a curve of the path is cut again for
/// the outline, [`Fine::Outline`]). Measured on the probe's curves, at the
/// final stage (dashes on the measuring polygon, hairlines at 0.35 px): the
/// tolerances 0.1, 0.05, 0.02 and 0.01 give sums of the keys' largest
/// differences of 20,393, 20,426, 20,550 and 20,606 levels. (The sums in
/// ADR 0052 "Alternatives", 22,266 to 22,513, are of an earlier stage, with
/// the dashes on the outline's own chords, so they are higher.) The path's
/// own polygon (0.2 with at least 16 sides a circle) gives 23,131; 0.05 is
/// the best on the game's shapes (the arcs and ellipses of widths 1.6 to 3).
const CURVE_TOLERANCE: f64 = 0.05;

/// The device outline of the stroke of `path` (device space) with `style`
/// in `pen` space, clipped to the device rectangle `region` (with a
/// margin); `None` if the stroke draws nothing ([`walk`]), a coordinate is
/// past [`MAX_COORDINATE`] or the work budget ran out. An outline that
/// reaches [`crate::path::MAX_POINTS`] keeps what it has (one warning). The
/// making stops (nothing is drawn) when its work passes `limit` (the work
/// left in the task).
pub(crate) fn outline(
    path: &Path,
    style: &LineStyle,
    pen: &PenSpace,
    region: (f64, f64, f64, f64),
    limit: u64,
    budget: &mut dyn FnMut(u64) -> bool,
) -> Option<Path> {
    let mut out = Out {
        path: Path::default(),
        pen,
        clip: (
            region.0 - 1.0,
            region.1 - 1.0,
            region.2 + 1.0,
            region.3 + 1.0,
        ),
        scratch: Vec::new(),
        other: Vec::new(),
        failed: false,
        full: false,
        work: 0,
    };
    let half = pen.length(style.width()) / 2.0;
    let mut sink = |piece: Piece| {
        match &piece {
            Piece::Line {
                points,
                smooth,
                closed,
            } => line(&mut out, (points, smooth), *closed, half, style),
            Piece::Dot { at, dir } => dot(&mut out, *at, *dir, half, style.cap),
        }
        if out.work > limit {
            out.failed = true;
        }
        !out.failed && !out.full
    };
    let mut spend = |work: u64| budget(work);
    let tracing = Tracing {
        width: style.width(),
        fine: Some(Fine::Outline {
            tolerance: CURVE_TOLERANCE,
            offset: style.width() * pen.stretch.0 / 2.0,
        }),
    };
    let complete = walk(path, style, pen, tracing, region, &mut spend, &mut sink);
    if out.failed || !budget(out.work) || (!complete && !out.full) {
        return None;
    }
    Some(out.path)
}

/// The outline being built.
struct Out<'a> {
    path: Path,
    pen: &'a PenSpace,
    /// The device rectangle that the polygons are clipped to.
    clip: (f64, f64, f64, f64),
    scratch: Vec<Pt>,
    other: Vec<Pt>,
    /// A coordinate was past [`MAX_COORDINATE`]: the stroke draws nothing.
    failed: bool,
    /// The path has no room for more points.
    full: bool,
    /// The work of the polygons made (8 units a point, as the points of a
    /// curve).
    work: u64,
}

impl Out<'_> {
    /// Adds the convex polygon `points` (pen space).
    fn polygon(&mut self, points: &[Pt]) {
        if self.full {
            return;
        }
        self.work = self
            .work
            .saturating_add(u64::try_from(points.len()).unwrap_or(u64::MAX) * 8);
        self.scratch.clear();
        for &p in points {
            let d = self.pen.device(p);
            if !(d.0.abs() <= MAX_COORDINATE && d.1.abs() <= MAX_COORDINATE) {
                self.failed = true;
                return;
            }
            self.scratch.push(d);
        }
        clip_polygon(&mut self.scratch, &mut self.other, self.clip);
        if self.scratch.len() < 3 {
            return;
        }
        if signed_area(&self.scratch) < 0.0 {
            self.scratch.reverse();
        }
        if !self.path.polygon(&self.scratch) {
            self.full = true;
        }
    }
}

/// The smallest cosine of the turn at a smooth point that is offset along
/// the curve's normal (a sharper turn, a cusp of a curve, joins as a corner).
const SMOOTH_TURN_COS: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// The polygons of one polyline. At a smooth point (an inner point of a
/// curve, [`crate::path::Subpath::smooth`]) the two segments meet at the
/// point offset by the half width along the bisector of their normals, so
/// that the outline of a circle's polygon is the two polygons inscribed in
/// the circles of radius `r - w / 2` and `r + w / 2` (Chromium's stroke of a
/// circle is the even-odd fill of those two circles: `circle_ring_r10_w3`),
/// unless the turn is sharp or the half width exceeds the curve's radius.
fn line(
    out: &mut Out<'_>,
    (points, smooth): (&[Pt], &[bool]),
    closed: bool,
    half: f64,
    style: &LineStyle,
) {
    let line = Polyline {
        points,
        smooth,
        closed,
        half,
    };
    let n = points.len();
    for i in 0..line.segments() {
        let (a, b) = (points[i], points[(i + 1) % n]);
        let Some(d) = line.dir(i) else {
            continue;
        };
        let o = scaled(perp(d), half);
        let oa = line.offset_at(i).unwrap_or(o);
        let ob = line.offset_at((i + 1) % n).unwrap_or(o);
        out.polygon(&[add(a, oa), add(b, ob), sub(b, ob), sub(a, oa)]);
    }
    let joins = if closed { 0..n } else { 1..n - 1 };
    for i in joins {
        if line.offset_at(i).is_none() {
            line.join(out, i, style);
        }
    }
    if !closed {
        if let Some(d) = line.dir(0) {
            cap(out, points[0], (-d.0, -d.1), half, style.cap);
        }
        if let Some(d) = line.dir(n - 2) {
            cap(out, points[n - 1], d, half, style.cap);
        }
    }
}

/// A polyline piece of a stroke (two or more points) and its half width.
struct Polyline<'a> {
    points: &'a [Pt],
    smooth: &'a [bool],
    closed: bool,
    half: f64,
}

impl Polyline<'_> {
    /// The number of segments.
    fn segments(&self) -> usize {
        let n = self.points.len();
        if self.closed { n } else { n - 1 }
    }

    /// The unit direction of segment `i` (from point `i` to the next,
    /// cyclically); `None` for a segment without length.
    fn dir(&self, i: usize) -> Option<Pt> {
        let n = self.points.len();
        let a = self.points[i % n];
        let b = self.points[(i + 1) % n];
        unit(sub(b, a))
    }

    /// The offset of the smooth point `i` from the path to the left side of
    /// the stroke; `None` for a corner (an end, a point that is not smooth,
    /// a turn sharper than [`SMOOTH_TURN_COS`], or a curve whose radius there
    /// is at most the half width).
    fn offset_at(&self, i: usize) -> Option<Pt> {
        let n = self.points.len();
        let inner = self.closed || (i > 0 && i + 1 < n);
        if !inner || !self.smooth.get(i).copied().unwrap_or(false) {
            return None;
        }
        let prev = (i + n - 1) % n;
        let (d0, d1) = (self.dir(prev)?, self.dir(i)?);
        let cos = dot_product(d0, d1);
        let length = |a: Pt, b: Pt| (b.0 - a.0).hypot(b.1 - a.1);
        let p = self.points;
        let shortest = length(p[prev], p[i]).min(length(p[i], p[(i + 1) % n]));
        // The radius of the curve there: a side over the turn's angle.
        let radius = shortest / cos.clamp(-1.0, 1.0).acos().max(1e-12);
        if cos < SMOOTH_TURN_COS || self.half >= radius {
            return None;
        }
        unit(add(perp(d0), perp(d1))).map(|u| scaled(u, self.half))
    }

    /// The join at the corner `i` (between the segments before and after
    /// it).
    fn join(&self, out: &mut Out<'_>, i: usize, style: &LineStyle) {
        let n = self.points.len();
        let segments = self.segments();
        let before = (i + segments - 1) % segments.max(1);
        let (Some(d0), Some(d1)) = (self.dir(before), self.dir(i % segments.max(1))) else {
            return;
        };
        let p = self.points;
        // A sharp turn inside a curve (a cusp) is round whatever the join
        // (measured: `quad_sharp_cusp` ends in a half disc with miter joins
        // and butt caps).
        let kind = if self.smooth.get(i).copied().unwrap_or(false) {
            LineJoin::Round
        } else {
            style.join
        };
        let miter = kind == LineJoin::Miter
            && miter_fits(
                p[(i + n - 1) % n],
                p[i],
                p[(i + 1) % n],
                style.miter_limit(),
            );
        join(out, p[i], (d0, d1), self.half, kind, miter);
    }
}

/// True if the join at `v` between the segments from `p` and to `q` is a
/// miter under `limit`: `1 / sin(theta / 2) <= limit`, `theta` the angle
/// between the segments, as `limit * cos(turn / 2) >= 1` with `cos(turn /
/// 2) = sqrt((1 + d0 . d1) / 2)` (`d0`, `d1` the unit directions). In
/// float32 from the float32 points: at the exact cutoff Chromium draws the
/// miter for the limits 2 and 5 and the bevel for 1.5, 3 and 10
/// (`stroke-miter-cutoff`), which this arithmetic gives and `f64` does not.
#[allow(clippy::cast_possible_truncation)]
fn miter_fits(p: Pt, v: Pt, q: Pt, limit: f64) -> bool {
    let f = |a: Pt| (a.0 as f32, a.1 as f32);
    let (p, v, q) = (f(p), f(v), f(q));
    let unit32 = |x: f32, y: f32| {
        let len = (x * x + y * y).sqrt();
        (x / len, y / len)
    };
    let d0 = unit32(v.0 - p.0, v.1 - p.1);
    let d1 = unit32(q.0 - v.0, q.1 - v.1);
    let dot = d0.0 * d1.0 + d0.1 * d1.1;
    let s = f32::midpoint(1.0, dot).max(0.0).sqrt();
    s * (limit as f32) >= 1.0
}

/// The join at `v` from the direction `d0` to `d1` (unit vectors); a miter
/// join that is not `miter` ([`miter_fits`]) is a bevel.
fn join(out: &mut Out<'_>, v: Pt, (d0, d1): (Pt, Pt), half: f64, kind: LineJoin, miter: bool) {
    let cross = d0.0 * d1.1 - d0.1 * d1.0;
    let dot = d0.0 * d1.0 + d0.1 * d1.1;
    if cross == 0.0 && dot > 0.0 {
        // A straight continuation.
        return;
    }
    // The outer side is opposite the turn.
    let side = if cross > 0.0 { -1.0 } else { 1.0 };
    let o0 = scaled(perp(d0), half * side);
    let o1 = scaled(perp(d1), half * side);
    let (a, b) = (add(v, o0), add(v, o1));
    match kind {
        LineJoin::Bevel => out.polygon(&[v, a, b]),
        LineJoin::Miter => {
            // The miter point is `half / cos(turn / 2)` from `v` along the
            // bisector of the offsets.
            let s = f64::midpoint(1.0, dot).max(0.0).sqrt();
            let m = (miter && s > 0.0)
                .then(|| unit(add(o0, o1)).map(|u| add(v, scaled(u, half / s))))
                .flatten();
            match m {
                Some(m) => out.polygon(&[v, a, m, b]),
                None => out.polygon(&[v, a, b]),
            }
        }
        LineJoin::Round => {
            // A reversal turns through the direction of `d0` (the outer
            // side is ahead).
            let turn = if cross == 0.0 {
                -HALF_TURN
            } else {
                cross.atan2(dot)
            };
            fan(out, v, half, angle(o0), turn);
        }
    }
}

/// The cap at the end `e` of a piece whose direction out of the piece is
/// the unit vector `d`.
fn cap(out: &mut Out<'_>, e: Pt, d: Pt, half: f64, cap: LineCap) {
    let o = scaled(perp(d), half);
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            let f = scaled(d, half);
            out.polygon(&[add(e, o), add(add(e, o), f), add(sub(e, o), f), sub(e, o)]);
        }
        // From the side `o` through `d` to the other side.
        LineCap::Round => fan(out, e, half, angle(o), -HALF_TURN),
    }
}

/// The dot of a zero-length piece at `p` along `d`.
fn dot(out: &mut Out<'_>, p: Pt, d: Pt, half: f64, cap: LineCap) {
    let o = scaled(perp(d), half);
    let f = scaled(d, half);
    match cap {
        LineCap::Butt => {}
        LineCap::Square => out.polygon(&[
            add(add(p, o), f),
            add(sub(p, o), f),
            sub(sub(p, o), f),
            sub(add(p, o), f),
        ]),
        LineCap::Round => {
            let steps = out.pen.arc_steps(half, 2.0 * HALF_TURN).max(4);
            let points: Vec<Pt> = (0..steps)
                .map(|i| {
                    let a = 2.0 * HALF_TURN * i as f64 / steps as f64;
                    (p.0 + half * a.cos(), p.1 + half * a.sin())
                })
                .collect();
            out.polygon(&points);
        }
    }
}

/// The fan of the arc of radius `r` around `c` from the angle `start`
/// through `sweep` radians, with `c` as its first point.
fn fan(out: &mut Out<'_>, c: Pt, r: f64, start: f64, sweep: f64) {
    let steps = out.pen.arc_steps(r, sweep.abs()).max(1);
    let mut points = Vec::with_capacity(steps + 2);
    points.push(c);
    for i in 0..=steps {
        let a = start + sweep * i as f64 / steps as f64;
        points.push((c.0 + r * a.cos(), c.1 + r * a.sin()));
    }
    out.polygon(&points);
}

/// Twice the signed area of a polygon (positive: clockwise on the screen).
fn signed_area(points: &[Pt]) -> f64 {
    let Some(&last) = points.last() else {
        return 0.0;
    };
    let mut prev = last;
    let mut sum = 0.0;
    for &p in points {
        sum += prev.0 * p.1 - p.0 * prev.1;
        prev = p;
    }
    sum
}

/// Clips the convex polygon `points` to the rectangle `(x0, y0, x1, y1)`
/// (Sutherland and Hodgman, one edge of the rectangle at a time); `other`
/// is scratch space.
fn clip_polygon(points: &mut Vec<Pt>, other: &mut Vec<Pt>, (x0, y0, x1, y1): (f64, f64, f64, f64)) {
    let inside = points
        .iter()
        .all(|p| p.0 >= x0 && p.0 <= x1 && p.1 >= y0 && p.1 <= y1);
    if inside {
        return;
    }
    clip_edge(points, other, Edge::Left(x0));
    clip_edge(points, other, Edge::Right(x1));
    clip_edge(points, other, Edge::Top(y0));
    clip_edge(points, other, Edge::Bottom(y1));
}

/// An edge of the clipping rectangle.
#[derive(Clone, Copy)]
enum Edge {
    Left(f64),
    Right(f64),
    Top(f64),
    Bottom(f64),
}

impl Edge {
    /// The coordinate of `p` across the edge, and the edge's.
    fn coordinates(self, p: Pt) -> (f64, f64) {
        match self {
            Edge::Left(v) | Edge::Right(v) => (p.0, v),
            Edge::Top(v) | Edge::Bottom(v) => (p.1, v),
        }
    }

    fn inside(self, p: Pt) -> bool {
        let (c, v) = self.coordinates(p);
        match self {
            Edge::Left(_) | Edge::Top(_) => c >= v,
            Edge::Right(_) | Edge::Bottom(_) => c <= v,
        }
    }

    /// The point where the line from `a` to `b` crosses the edge (its
    /// coordinate across the edge is the edge's, exactly).
    fn cut(self, a: Pt, b: Pt) -> Pt {
        let ((ca, v), (cb, _)) = (self.coordinates(a), self.coordinates(b));
        let t = (v - ca) / (cb - ca);
        match self {
            Edge::Left(_) | Edge::Right(_) => (v, a.1 + (b.1 - a.1) * t),
            Edge::Top(_) | Edge::Bottom(_) => (a.0 + (b.0 - a.0) * t, v),
        }
    }
}

/// Keeps the part of the polygon inside `edge`.
fn clip_edge(points: &mut Vec<Pt>, other: &mut Vec<Pt>, edge: Edge) {
    other.clear();
    let Some(&last) = points.last() else {
        return;
    };
    let mut prev = last;
    for &p in points.iter() {
        let (was, is) = (edge.inside(prev), edge.inside(p));
        if was != is {
            other.push(edge.cut(prev, p));
        }
        if is {
            other.push(p);
        }
        prev = p;
    }
    std::mem::swap(points, other);
}
