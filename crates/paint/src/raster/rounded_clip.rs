//! The coverage of a rounded rectangle as a clip, without a pass over every
//! pixel of its layer (M30 step 8a): the rounded `overflow` clip of a box is
//! the most common layer of a page, and only the rows of its corners differ
//! from each other. The rows between the corners are equal (their edges are
//! vertical lines), so one of them is made.
//!
//! The bytes are those of tiny-skia's fill of the whole outline in the whole
//! layer (the tests compare them): an outline that is cut at a whole row
//! through its vertical edges gives the same coverage on both sides of the
//! cut. The cut outlines are made from the points in layer px, and the rows
//! of the lower corners start at 0 by a subtraction of a whole number, which
//! is exact.

use swb_layout::svg::{ClipPath, PathSegment};
use swb_layout::{Matrix, Point};
use swb_style::Rgba;
use tiny_skia::{IntSize, PathBuilder, Pixmap, Transform};

use super::solid_paint;

/// The coverage of a layer whose rows between `top` and `bottom` are equal.
#[derive(Debug)]
pub(super) struct Banded {
    width: usize,
    height: usize,
    /// The first rows, row by row.
    top: Vec<u8>,
    /// Each of the rows between.
    middle: Vec<u8>,
    /// The last rows.
    bottom: Vec<u8>,
}

impl Banded {
    /// The coverage of the pixels of row `y`.
    pub(super) fn row(&self, y: usize) -> Option<&[u8]> {
        let line = |rows: &'_ [u8], y: usize| -> Option<std::ops::Range<usize>> {
            let span = y * self.width..(y + 1) * self.width;
            (span.end <= rows.len()).then_some(span)
        };
        let first = self.height - self.bottom.len() / self.width.max(1);
        if y >= self.height {
            None
        } else if let Some(span) = line(&self.top, y) {
            self.top.get(span)
        } else if y < first {
            Some(&self.middle)
        } else {
            self.bottom.get(line(&self.bottom, y - first)?)
        }
    }

    /// The bytes that it holds.
    pub(super) fn bytes(&self) -> usize {
        self.top.len() + self.middle.len() + self.bottom.len()
    }

    /// True if no pixel is covered.
    pub(super) fn is_empty(&self) -> bool {
        let zero = |rows: &[u8]| rows.iter().all(|v| *v == 0);
        zero(&self.top) && zero(&self.middle) && zero(&self.bottom)
    }
}

/// A rounded rectangle in layer px: the points of its outline, as
/// `swb_layout` makes it for a box (a start, and the ends and control points
/// of a line and a curve for each corner).
struct Outline {
    start: Point,
    /// For the corners top right, bottom right, bottom left and top left:
    /// the end of the line to the corner, the control points of its curve
    /// and the end of the curve.
    corners: [[Point; 4]; 4],
}

impl Outline {
    /// The outline of `clip` in a layer, if it is one rounded rectangle that
    /// `to_layer` scales and moves.
    fn of(clip: &ClipPath, to_layer: &Matrix) -> Option<Outline> {
        let [shape] = clip.shapes.as_slice() else {
            return None;
        };
        if shape.clip.is_some() || clip.outer.is_some() {
            return None;
        }
        let m = to_layer.multiply(&shape.transform);
        if !(m.is_affine() && m.b == 0.0 && m.c == 0.0 && m.a > 0.0 && m.d > 0.0) {
            return None;
        }
        // As tiny-skia maps the points of a path.
        let map = |p: &Point| Point::new(p.x * m.a + m.e, p.y * m.d + m.f);
        let [
            PathSegment::MoveTo(start),
            PathSegment::LineTo(a0),
            PathSegment::CubicTo(a1, a2, a3),
            PathSegment::LineTo(b0),
            PathSegment::CubicTo(b1, b2, b3),
            PathSegment::LineTo(c0),
            PathSegment::CubicTo(c1, c2, c3),
            PathSegment::LineTo(d0),
            PathSegment::CubicTo(d1, d2, d3),
            PathSegment::Close,
        ] = shape.path.segments()
        else {
            return None;
        };
        let outline = Outline {
            start: map(start),
            corners: [
                [a0, a1, a2, a3],
                [b0, b1, b2, b3],
                [c0, c1, c2, c3],
                [d0, d1, d2, d3],
            ]
            .map(|corner| corner.map(map)),
        };
        let [
            [a0, _, _, a3],
            [b0, _, _, b3],
            [c0, _, _, c3],
            [d0, _, _, d3],
        ] = &outline.corners;
        let upright = a3.x == b0.x
            && c3.x == d0.x
            && outline.start.y == a0.y
            && b3.y == c0.y
            && (outline.start.x, outline.start.y) == (d3.x, d3.y)
            && a3.x > c3.x
            && a3.y <= b0.y
            && d0.y <= c3.y;
        // Within these bounds the cuts and the rows are exact.
        let small = |p: &Point| p.x.abs() < 1.0e5 && p.y.abs() < 1.0e5;
        (upright && outline.corners.iter().flatten().all(small)).then_some(outline)
    }
}

/// A rounded rectangle whose coverage can be made from its rows at the top
/// and the bottom and one row between them.
pub(super) struct Cut {
    outline: Outline,
    size: IntSize,
    /// The rows of the curves: above `top` and from `bottom` on.
    top: f32,
    bottom: f32,
}

/// Plans the coverage of `clip` in a layer of `size`, with `to_layer` from
/// the clip's coordinates to layer px. `None` if the clip is no rounded
/// rectangle, or if cutting it saves nothing.
pub(super) fn cut(clip: &ClipPath, to_layer: &Matrix, size: IntSize) -> Option<Cut> {
    let outline = Outline::of(clip, to_layer)?;
    let [right_top, right_bottom, left_bottom, left_top] = &outline.corners;
    let height = size.height() as f32;
    let top = right_top[3].y.max(left_top[0].y).ceil().clamp(0.0, height);
    let bottom = right_bottom[0].y.min(left_bottom[3].y).floor();
    let bottom = bottom.clamp(0.0, height);
    // tiny-skia cuts a curve that leaves the layer at its edge, with an
    // error that depends on the distance from row 0.
    let uncut = |a: f32, b: f32, edge: f32| a.max(b) <= edge || a.min(b) >= edge;
    let inside = |corner: &[Point; 4]| {
        let (from, to) = (&corner[0], &corner[3]);
        [0.0, size.width() as f32]
            .iter()
            .all(|x| uncut(from.x, to.x, *x))
            && uncut(from.y, to.y, height)
    };
    let whole = bottom == 0.0 || (inside(right_bottom) && inside(left_bottom));
    (bottom >= top + 4.0 && whole).then_some(Cut {
        outline,
        size,
        top,
        bottom,
    })
}

/// The coverage of a [`Cut`] outline.
pub(super) fn coverage(cut: &Cut) -> Option<Banded> {
    let Outline { start, corners } = &cut.outline;
    let [right_top, right_bottom, left_bottom, left_top] = corners;
    let (top, bottom, size) = (cut.top, cut.bottom, cut.size);
    let height = size.height() as f32;
    let (right, left) = (right_top[3].x, left_bottom[3].x);
    let width = size.width();
    let upper = alpha(width, top as u32, |pb| {
        pb.move_to(start.x, start.y);
        push_corner(pb, right_top, 0.0);
        pb.line_to(right, top);
        pb.line_to(left, top);
        push_corner(pb, left_top, 0.0);
        pb.close();
    })?;
    let middle = alpha(width, 1, |pb| {
        pb.move_to(left, 0.0);
        pb.line_to(right, 0.0);
        pb.line_to(right, 1.0);
        pb.line_to(left, 1.0);
        pb.close();
    })?;
    let lower = alpha(width, (height - bottom) as u32, |pb| {
        pb.move_to(left, 0.0);
        pb.line_to(right, 0.0);
        push_corner(pb, right_bottom, bottom);
        push_corner(pb, left_bottom, bottom);
        pb.close();
    })?;
    Some(Banded {
        width: width as usize,
        height: size.height() as usize,
        top: upper,
        middle,
        bottom: lower,
    })
}

/// Adds the line to a corner and its curve, `up` px higher.
fn push_corner(pb: &mut PathBuilder, [line, c1, c2, end]: &[Point; 4], up: f32) {
    pb.line_to(line.x, line.y - up);
    pb.cubic_to(c1.x, c1.y - up, c2.x, c2.y - up, end.x, end.y - up);
}

/// The coverage of an outline in `width` x `height` px, one byte per pixel;
/// empty without rows.
fn alpha(width: u32, height: u32, outline: impl FnOnce(&mut PathBuilder)) -> Option<Vec<u8>> {
    if height == 0 {
        return Some(Vec::new());
    }
    let mut pixmap = Pixmap::new(width, height)?;
    let mut pb = PathBuilder::new();
    outline(&mut pb);
    pixmap.fill_path(
        &pb.finish()?,
        &solid_paint(Rgba::BLACK, true),
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
    Some(super::svg_clip::alpha_of(&pixmap))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use swb_layout::Rect;
    use swb_layout::rounded_path;
    use swb_layout::svg::ClipShape;
    use swb_style::FillRule;

    use super::super::path::{skia_path, skia_transform};
    use super::*;

    struct Dice(u64);

    impl Dice {
        fn next(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as u32 % n
        }

        fn between(&mut self, low: f32, high: f32) -> f32 {
            low + (high - low) * self.next(1 << 16) as f32 / 65536.0
        }
    }

    /// The banded coverage of random rounded boxes equals tiny-skia's fill of
    /// the whole outline: fractional places, scales, boxes that leave the
    /// layer on every side, large layers (`ROUNDED_CLIP_CASES`).
    #[test]
    fn the_bands_equal_a_fill_of_the_whole_outline() {
        let cases = std::env::var("ROUNDED_CLIP_CASES")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1500);
        let mut dice = Dice(0x1234_5678_9abc_def1);
        let mut banded = 0;
        for case in 0..cases {
            let large = dice.next(40) == 0;
            let side = if large { 3000.0 } else { 120.0 };
            let (w, h) = (dice.between(1.0, side), dice.between(1.0, side));
            let size = IntSize::from_wh(w as u32, h as u32).unwrap();
            let rect = Rect::new(
                dice.between(-30.0, 20.0),
                dice.between(-30.0, 20.0),
                dice.between(1.0, side * 1.3),
                dice.between(1.0, side * 1.3),
            );
            let most = rect.width.min(rect.height) / 2.0;
            let same = dice.next(2) == 0;
            let first = dice.between(0.0, most.min(24.0));
            let mut radius = || {
                if same {
                    first
                } else {
                    dice.between(0.0, most.min(24.0))
                }
            };
            let radii = [(); 4].map(|()| (radius(), radius()));
            let Some(path) = rounded_path(rect, &radii) else {
                continue;
            };
            let clip = ClipPath {
                shapes: vec![ClipShape {
                    path: Arc::new(path),
                    transform: Matrix::IDENTITY,
                    rule: FillRule::NonZero,
                    clip: None,
                }],
                outer: None,
            };
            let scale = [1.0, 1.25, 1.5, 2.0][dice.next(4) as usize];
            // A page far down: the place in the layer is the difference of
            // two large numbers.
            let far = [0.0, 977.3, 20_411.7][dice.next(3) as usize];
            let to_layer = Matrix::translate(0.0, -far)
                .multiply(&Matrix::new(scale, 0.0, 0.0, scale, 0.0, far));
            let Some(cut) = cut(&clip, &to_layer, size) else {
                continue;
            };
            let got = coverage(&cut).unwrap();
            banded += 1;
            let mut whole = Pixmap::new(size.width(), size.height()).unwrap();
            whole.fill_path(
                &skia_path(&clip.shapes[0].path).unwrap(),
                &solid_paint(Rgba::BLACK, true),
                tiny_skia::FillRule::Winding,
                skia_transform(&to_layer),
                None,
            );
            let want = super::super::svg_clip::alpha_of(&whole);
            for (y, line) in want.chunks_exact(size.width() as usize).enumerate() {
                assert_eq!(
                    got.row(y),
                    Some(line),
                    "case {case}: row {y} of {size:?}, {rect:?} {radii:?} {to_layer:?}"
                );
            }
            assert_eq!(got.row(size.height() as usize), None);
        }
        assert!(banded * 3 > cases, "{banded} of {cases} had bands");
    }
}
