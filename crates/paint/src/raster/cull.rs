//! Exact culling of path items in a raster of parts (ADR 0044 section 18,
//! M17 step 4c): a fill or a stroke whose outline does not touch a part of
//! the region draws no pixel of it, so it is skipped. A ring of the SVG
//! clock is the case: its bounding box holds the part, but its outline
//! passes far outside it.
//!
//! The test works on the path in device px, cut into lines. A piece of the
//! region (a part inside the path's bounds) is *touched* if the box of a
//! line, grown by [`REGION_SLACK`] (the reach of anti-aliasing and of the
//! offset curves of a stroke) and by the error of the cut, overlaps it. An
//! untouched piece lies wholly inside or wholly outside the fill, so one
//! point of it decides (the winding number or the crossings of the fill
//! rule). A stroke lies within its reach of the path, so an untouched piece
//! is outside it, whatever the width.
//!
//! The test is bounded: a path with more than [`MAX_SEGMENTS`] segments,
//! whose cut has more than [`MAX_LINES`] lines, or whose lines times the
//! pieces are more than [`MAX_TESTS`], is drawn as before.

use std::cell::Cell;

use swb_layout::Rect;
use swb_layout::bezier::at_f32;
use swb_style::FillRule;

use super::REGION_SLACK;
use crate::path_cost::edges::{Segment, Xy, flat_steps};

/// The most segments of a path that are tested.
pub(super) const MAX_SEGMENTS: usize = 1024;

/// The most lines of the cut of a path that are tested.
const MAX_LINES: usize = 8192;

/// The most tests of a line against a piece for one path (each line is
/// tested against each piece): a region of many pieces and a long cut
/// would cost more than the fill that the test can save.
const MAX_TESTS: usize = 100_000;

/// What a path draws.
#[derive(Clone, Copy, Debug)]
pub(super) enum Shape {
    /// The area inside the path, with a fill rule.
    Fill(FillRule),
    /// The area within `reach` device px of the path.
    Stroke { reach: f32 },
}

/// One line of the cut path, with the error of the cut.
#[derive(Clone, Copy)]
struct Line {
    a: Xy,
    b: Xy,
    /// How far the curve that the line stands for can be from it.
    error: f32,
}

/// True if the path, given as `segments` in device px, draws no pixel of
/// `pieces` (rectangles in device px, inside its bounds): it can be
/// skipped. False if it can draw there, or if the test is not worth its
/// work or the geometry is not finite.
pub(super) fn misses(
    segments: impl Iterator<Item = Segment>,
    pieces: &[Rect],
    shape: Shape,
) -> bool {
    if pieces.is_empty() {
        return true;
    }
    let reach = match shape {
        Shape::Fill(_) => REGION_SLACK,
        Shape::Stroke { reach } => REGION_SLACK + reach,
    };
    if !reach.is_finite() {
        return false;
    }
    let Some(lines) = cut(segments, pieces, reach) else {
        return false;
    };
    if lines.len().saturating_mul(pieces.len()) > MAX_TESTS {
        return false;
    }
    for piece in pieces {
        if lines.iter().any(|l| touches(l, piece, reach)) {
            return false;
        }
        if let Shape::Fill(rule) = shape {
            let point = (piece.x + piece.width / 2.0, piece.y + piece.height / 2.0);
            if inside(&lines, point, rule) {
                return false;
            }
        }
    }
    true
}

/// True if the box of `line` is within its error plus `reach` of `piece`
/// (the distance between two boxes is the length of the gaps in x and y).
fn touches(line: &Line, piece: &Rect, reach: f32) -> bool {
    let gap = |low: f32, high: f32, start: f32, end: f32| (start - high).max(low - end).max(0.0);
    let dx = gap(
        line.a.0.min(line.b.0),
        line.a.0.max(line.b.0),
        piece.x,
        piece.right(),
    );
    let dy = gap(
        line.a.1.min(line.b.1),
        line.a.1.max(line.b.1),
        piece.y,
        piece.bottom(),
    );
    dx.hypot(dy) <= reach + line.error
}

/// True if `point` is inside the fill of the closed `lines` by `rule`. The
/// point is not near any line, so the crossings of a ray to the right are
/// not ambiguous.
fn inside(lines: &[Line], point: Xy, rule: FillRule) -> bool {
    let (px, py) = point;
    let mut winding = 0i32;
    let mut crossings = 0u32;
    for l in lines {
        let ((ax, ay), (bx, by)) = (l.a, l.b);
        let up = ay <= py && by > py;
        let down = by <= py && ay > py;
        if !(up || down) {
            continue;
        }
        let x = ax + (py - ay) / (by - ay) * (bx - ax);
        if x > px {
            crossings += 1;
            winding += if up { 1 } else { -1 };
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => crossings % 2 == 1,
    }
}

/// The path cut into lines, with the closing line of each subpath; `None`
/// if it is too large to test or not finite.
///
/// A curve whose control points' box, grown by `reach`, touches no piece
/// stays a single line, its chord: the curve and the chord lie in the box,
/// so no piece is touched by either, and both give a point of a piece the
/// same winding number (the area between them lies in the box).
fn cut(segments: impl Iterator<Item = Segment>, pieces: &[Rect], reach: f32) -> Option<Vec<Line>> {
    let far = |points: &[Xy]| {
        let line = hull(points);
        !pieces.iter().any(|p| touches(&line, p, reach))
    };
    let mut lines: Vec<Line> = Vec::new();
    let mut start: Option<Xy> = None;
    let mut current: Xy = (0.0, 0.0);
    for (n, segment) in segments.enumerate() {
        if n >= MAX_SEGMENTS {
            return None;
        }
        match segment {
            Segment::Move(p) => {
                close(&mut lines, start, current);
                // A point alone is a line without length (a cap draws
                // around it).
                lines.push(chord(p, p));
                start = Some(p);
                current = p;
            }
            Segment::Line(p) => {
                lines.push(chord(current, p));
                current = p;
            }
            Segment::Quad(c, p) => {
                let points = [current, c, p];
                if far(&points) {
                    lines.push(chord(current, p));
                } else {
                    let second = norm(sub(add(current, p), scale(c, 2.0)));
                    let n = flat_steps(&points);
                    curve(&mut lines, &points, n, second / (4.0 * (n * n) as f32));
                }
                current = p;
            }
            Segment::Cubic(c1, c2, p) => {
                let points = [current, c1, c2, p];
                if far(&points) {
                    lines.push(chord(current, p));
                } else {
                    let d1 = norm(sub(add(current, c2), scale(c1, 2.0)));
                    let d2 = norm(sub(add(c1, p), scale(c2, 2.0)));
                    let n = flat_steps(&points);
                    let error = 0.75 * d1.max(d2) / (n * n) as f32;
                    curve(&mut lines, &points, n, error);
                }
                current = p;
            }
            Segment::Close => {
                close(&mut lines, start, current);
                current = start.unwrap_or(current);
            }
        }
        if lines.len() > MAX_LINES {
            return None;
        }
    }
    close(&mut lines, start, current);
    let finite = lines.iter().all(|l| {
        [l.a.0, l.a.1, l.b.0, l.b.1, l.error]
            .iter()
            .all(|v| v.is_finite())
    });
    finite.then_some(lines)
}

/// The line from `a` to `b`, without error.
fn chord(a: Xy, b: Xy) -> Line {
    Line { a, b, error: 0.0 }
}

/// A line whose box is the box of `points` (the hull of a curve), without
/// error: only for [`touches`].
fn hull(points: &[Xy]) -> Line {
    let (mut lo, mut hi) = (
        points.first().copied().unwrap_or_default(),
        points.first().copied().unwrap_or_default(),
    );
    for p in points {
        lo = (lo.0.min(p.0), lo.1.min(p.1));
        hi = (hi.0.max(p.0), hi.1.max(p.1));
    }
    chord(lo, hi)
}

/// Adds the line that closes the subpath from `current` back to `start`.
fn close(lines: &mut Vec<Line>, start: Option<Xy>, current: Xy) {
    if let Some(start) = start.filter(|s| *s != current) {
        lines.push(chord(current, start));
    }
}

/// Adds the `n` lines of a curve with control `points` (2 to 4, device px);
/// `error` is the largest distance of the curve from them.
fn curve(lines: &mut Vec<Line>, points: &[Xy], n: u32, error: f32) {
    let mut previous = points.first().copied().unwrap_or_default();
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let next = bezier(points, t);
        lines.push(Line {
            a: previous,
            b: next,
            error,
        });
        previous = next;
    }
}

/// The point of the quadratic or cubic Bézier curve with control `points`
/// (3 or 4) at `t`.
fn bezier(points: &[Xy], t: f32) -> Xy {
    let (mut x, mut y) = ([0.0f32; 4], [0.0f32; 4]);
    for ((x, y), p) in x.iter_mut().zip(y.iter_mut()).zip(points) {
        (*x, *y) = *p;
    }
    let count = points.len().min(4);
    (at_f32(&x[..count], t), at_f32(&y[..count], t))
}

fn add(a: Xy, b: Xy) -> Xy {
    (a.0 + b.0, a.1 + b.1)
}

fn sub(a: Xy, b: Xy) -> Xy {
    (a.0 - b.0, a.1 - b.1)
}

fn scale(a: Xy, k: f32) -> Xy {
    (a.0 * k, a.1 * k)
}

fn norm(a: Xy) -> f32 {
    a.0.hypot(a.1)
}

thread_local! {
    /// The counts of this thread (the rasterizers do not use threads).
    static COUNTS: Cell<CullCounts> = const { Cell::new(CullCounts::ZERO) };
}

/// Changes the counts of this thread.
fn count(change: impl FnOnce(&mut CullCounts)) {
    COUNTS.with(|c| {
        let mut counts = c.get();
        change(&mut counts);
        c.set(counts);
    });
}

/// Adds the counts of another thread to those of this one.
pub(super) fn add_counts(other: CullCounts) {
    count(|c| {
        c.drawn += other.drawn;
        c.culled += other.culled;
        c.layers_skipped += other.layers_skipped;
    });
}

/// Replaces the counts of this thread.
#[cfg(test)]
pub(super) fn set_counts(counts: CullCounts) {
    COUNTS.with(|c| c.set(counts));
}

/// Counts a path that a rasterizer filled.
pub(super) fn count_drawn() {
    count(|c| c.drawn += 1);
}

/// Counts a path that a raster of parts skipped.
pub(super) fn count_culled() {
    count(|c| c.culled += 1);
}

/// Counts a layer that a raster of parts skipped.
pub(super) fn count_layer_skipped() {
    count(|c| c.layers_skipped += 1);
}

/// What the rasterizers have done on this thread since it started: the
/// paths filled, the paths skipped by the culling of a raster of parts, and
/// the layers skipped because no item drew into them. For tests: compare
/// the counts before and after a raster.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CullCounts {
    /// Paths (fills and strokes) that were drawn.
    pub drawn: u64,
    /// Paths that a raster of parts did not draw (they touch no part).
    pub culled: u64,
    /// Layers of opacity groups that a raster of parts did not composite.
    pub layers_skipped: u64,
}

impl CullCounts {
    const ZERO: CullCounts = CullCounts {
        drawn: 0,
        culled: 0,
        layers_skipped: 0,
    };
}

/// The counts of this thread so far.
#[doc(hidden)]
pub fn cull_counts() -> CullCounts {
    COUNTS.with(Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Segment> {
        vec![
            Segment::Move((x0, y0)),
            Segment::Line((x1, y0)),
            Segment::Line((x1, y1)),
            Segment::Line((x0, y1)),
            Segment::Close,
        ]
    }

    /// A circle of four cubic Béziers around (cx, cy).
    fn circle(cx: f32, cy: f32, r: f32) -> Vec<Segment> {
        let k = 0.552_284_8 * r;
        vec![
            Segment::Move((cx + r, cy)),
            Segment::Cubic((cx + r, cy + k), (cx + k, cy + r), (cx, cy + r)),
            Segment::Cubic((cx - k, cy + r), (cx - r, cy + k), (cx - r, cy)),
            Segment::Cubic((cx - r, cy - k), (cx - k, cy - r), (cx, cy - r)),
            Segment::Cubic((cx + k, cy - r), (cx + r, cy - k), (cx + r, cy)),
            Segment::Close,
        ]
    }

    /// A circle drawn in the other direction.
    fn circle_reversed(cx: f32, cy: f32, r: f32) -> Vec<Segment> {
        let k = 0.552_284_8 * r;
        vec![
            Segment::Move((cx + r, cy)),
            Segment::Cubic((cx + r, cy - k), (cx + k, cy - r), (cx, cy - r)),
            Segment::Cubic((cx - k, cy - r), (cx - r, cy - k), (cx - r, cy)),
            Segment::Cubic((cx - r, cy + k), (cx - k, cy + r), (cx, cy + r)),
            Segment::Cubic((cx + k, cy + r), (cx + r, cy + k), (cx + r, cy)),
            Segment::Close,
        ]
    }

    fn misses_path(path: &[Segment], piece: Rect, shape: Shape) -> bool {
        misses(path.iter().copied(), &[piece], shape)
    }

    const NONZERO: Shape = Shape::Fill(FillRule::NonZero);

    #[test]
    fn a_ring_around_the_region_is_skipped() {
        // The outline of a ring of radius 100, width 4: two circles, the
        // inner one reversed. The piece is in its hole.
        let mut ring = circle(0.0, 0.0, 102.0);
        ring.extend(circle_reversed(0.0, 0.0, 98.0));
        let piece = Rect::new(-20.0, -20.0, 40.0, 40.0);
        assert!(misses_path(&ring, piece, NONZERO));
        // Without the hole it is inside the fill of the big circle.
        let disc = circle(0.0, 0.0, 102.0);
        assert!(!misses_path(&disc, piece, NONZERO));
    }

    #[test]
    fn a_wide_stroke_that_stops_short_of_the_region_is_skipped() {
        let ring = circle(50.0, 50.0, 40.0);
        let piece = Rect::new(48.0, 48.0, 4.0, 4.0);
        assert!(misses_path(&ring, piece, Shape::Stroke { reach: 28.3 }));
        assert!(!misses_path(&ring, piece, Shape::Stroke { reach: 36.0 }));
    }

    #[test]
    fn a_ring_that_crosses_the_region_draws() {
        let piece = Rect::new(90.0, -10.0, 20.0, 20.0);
        let ring = circle(0.0, 0.0, 100.0);
        assert!(!misses_path(&ring, piece, Shape::Stroke { reach: 2.0 }));
        assert!(!misses_path(&ring, piece, NONZERO));
    }

    #[test]
    fn a_stroke_near_the_region_draws_and_far_from_it_is_skipped() {
        let ring = circle(0.0, 0.0, 100.0);
        let hole = Rect::new(-20.0, -20.0, 40.0, 40.0);
        assert!(misses_path(&ring, hole, Shape::Stroke { reach: 2.0 }));
        // A wide stroke whose band reaches the piece.
        assert!(!misses_path(&ring, hole, Shape::Stroke { reach: 90.0 }));
        // The band of 300 px covers the piece wholly.
        assert!(!misses_path(&ring, hole, Shape::Stroke { reach: 150.0 }));
    }

    #[test]
    fn a_fill_that_covers_the_region_draws() {
        let rect = rect_path(0.0, 0.0, 100.0, 100.0);
        assert!(!misses_path(
            &rect,
            Rect::new(40.0, 40.0, 10.0, 10.0),
            NONZERO
        ));
        assert!(misses_path(
            &rect,
            Rect::new(200.0, 40.0, 10.0, 10.0),
            NONZERO
        ));
        // Within the reach of an edge: drawn.
        assert!(!misses_path(
            &rect,
            Rect::new(101.0, 40.0, 10.0, 10.0),
            NONZERO
        ));
    }

    #[test]
    fn the_fill_rule_decides_a_nested_square() {
        let mut path = rect_path(0.0, 0.0, 100.0, 100.0);
        path.extend(rect_path(20.0, 20.0, 80.0, 80.0));
        let hole = Rect::new(45.0, 45.0, 10.0, 10.0);
        // Both squares wind the same way: the hole is inside for non-zero,
        // outside for even-odd.
        assert!(!misses_path(&path, hole, NONZERO));
        assert!(misses_path(&path, hole, Shape::Fill(FillRule::EvenOdd)));
    }

    #[test]
    fn a_curve_error_grows_the_reach() {
        // A single cubic with far control points, cut into 4 to 64 lines:
        // its chord is up to `error` from the curve, so a piece near the
        // curve is never skipped.
        let path = vec![
            Segment::Move((0.0, 0.0)),
            Segment::Cubic((0.0, 400.0), (400.0, 400.0), (400.0, 0.0)),
            Segment::Close,
        ];
        // On the curve (t = 0.5 is at (200, 300)).
        assert!(!misses_path(
            &path,
            Rect::new(195.0, 295.0, 10.0, 10.0),
            NONZERO
        ));
    }

    #[test]
    fn a_path_past_the_segment_limit_draws() {
        let mut path = vec![Segment::Move((0.0, 0.0))];
        for i in 0..=MAX_SEGMENTS {
            path.push(Segment::Line((1.0 + i as f32, 1.0)));
        }
        let far = Rect::new(5000.0, 5000.0, 10.0, 10.0);
        assert!(!misses_path(&path, far, NONZERO));
        // The same piece with a path of few segments is skipped.
        assert!(misses_path(&path[..10], far, NONZERO));
    }

    #[test]
    fn a_lone_point_with_caps_is_near_the_region() {
        let path = vec![Segment::Move((50.0, 50.0)), Segment::Line((50.0, 50.0))];
        let piece = Rect::new(60.0, 50.0, 10.0, 10.0);
        assert!(!misses_path(&path, piece, Shape::Stroke { reach: 10.0 }));
        assert!(misses_path(&path, piece, Shape::Stroke { reach: 0.0 }));
    }

    #[test]
    fn a_path_that_is_not_finite_draws() {
        let path = vec![Segment::Move((f32::NAN, 0.0)), Segment::Line((1.0, 1.0))];
        assert!(!misses_path(
            &path,
            Rect::new(500.0, 500.0, 5.0, 5.0),
            NONZERO
        ));
    }
}
