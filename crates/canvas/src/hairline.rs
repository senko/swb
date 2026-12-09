//! Hairlines: the strokes whose device width is at most one pixel (ADR 0052).
//!
//! Chromium 148 does not fill the outline of such a stroke: it draws each
//! segment as an anti-aliased line one pixel wide and scales the alpha of
//! the color by the width. The rules, fitted to the probe answers
//! (`stroke-hairlines`, `stroke-line-*`, `stroke-rect`; the keys are in ADR
//! 0052):
//!
//! - The line is sampled once per pixel column (a line closer to horizontal)
//!   or row (closer to vertical), at the pixel's center: the line's position
//!   there, `y`, is shared by the two pixels whose centers are nearest:
//!   `floor(f * 256)` (at most 255) for the lower and `255` minus that for
//!   the upper, `f` the distance of `y` below the upper center. So a line at
//!   a pixel center is one opaque pixel, a line on a pixel edge 127 and 128
//!   (`w1_y0`), at 16.1 103 and 152 (`w1_y0.1`). This is the sampling of
//!   anti-aliased lines by their distance to the pixel centers that X. Wu
//!   describes ("An efficient antialiasing technique", SIGGRAPH 1991).
//! - The coordinates are cut to 1/64 pixel (floor): 16.9 is 16.890625
//!   (`w1_y0.9`: 100 and 155), 27.7 is 27.6875 (`xthird_w1`).
//! - A pixel at the end of a segment is covered by the part of the segment
//!   inside its column: `floor(c * h)`, `h` that fraction (`xhalf_w1`,
//!   `xthird_w1`).
//! - The caps lengthen each open end: `square` by 0.5 px, `round` by pi / 8
//!   px (the half disc's area over the width), whatever the width
//!   (`thr_w1_diag_square`, `thr_w1_diag_round`, `w0.5_round_cap`). A dot of
//!   a zero-length subpath is a line of twice that length.
//! - Where segments of one stroke overlap, their coverages add as one
//!   source-over of the other: `a + b (255 - a) / 255` (a corner of a
//!   rectangle at a half pixel: two halves give 190, `rect_path_half`).
//! - The alpha of the color is scaled by `floor(w * 256) / 256`, `w` the
//!   device width (the mean of the transform's stretches times `lineWidth`).

use crate::coverage::Coverage;
use crate::path::{Path, Pt};
use crate::stroke::{Fine, LineCap, LineStyle, PenSpace, Piece, Tracing, clip_segment, unit, walk};

/// The length that a cap adds to an end of a hairline, in device pixels.
fn cap_length(cap: LineCap) -> f64 {
    match cap {
        LineCap::Butt => 0.0,
        LineCap::Square => 0.5,
        LineCap::Round => std::f64::consts::PI / 8.0,
    }
}

/// The pixels `(x0, y0, x1, y1)` (exclusive ends) that a hairline of `path`
/// (device space) can touch inside `bounds`: the path's bounds with a
/// margin for the caps and the neighbor pixels.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn extent(path: &Path, bounds: (u32, u32, u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for p in path.subpaths().iter().flat_map(|s| &s.points) {
        x0 = x0.min(p.0);
        y0 = y0.min(p.1);
        x1 = x1.max(p.0);
        y1 = y1.max(p.1);
    }
    let lo = |v: f64, limit: u32| (v - 2.0).floor().clamp(0.0, f64::from(limit)) as u32;
    let hi = |v: f64, limit: u32| (v + 3.0).ceil().clamp(0.0, f64::from(limit)) as u32;
    let e = (
        lo(x0, bounds.2).max(bounds.0),
        lo(y0, bounds.3).max(bounds.1),
        hi(x1, bounds.2).min(bounds.2),
        hi(y1, bounds.3).min(bounds.3),
    );
    (x0.is_finite() && e.2 > e.0 && e.3 > e.1).then_some(e)
}

/// The coverage over `extent` (from [`extent`]) of the hairline of `path`
/// (device space) with `style` in `pen` space; `None` if it draws nothing
/// ([`walk`]). `budget` is called with the work of each step and stops the
/// drawing when it returns false; the drawing stops too when its pixels pass
/// `limit` (the work left in the task).
pub(crate) fn coverage(
    path: &Path,
    style: &LineStyle,
    pen: &PenSpace,
    extent: (u32, u32, u32, u32),
    limit: u64,
    budget: &mut dyn FnMut(u64) -> bool,
) -> Option<Coverage> {
    let (x0, y0, x1, y1) = extent;
    let mut map = Map {
        left: i64::from(x0),
        top: i64::from(y0),
        width: i64::from(x1 - x0),
        height: i64::from(y1 - y0),
        data: vec![0; (x1 - x0) as usize * (y1 - y0) as usize],
        work: 0,
    };
    let (fx0, fy0, fx1, fy1) = (f64::from(x0), f64::from(y0), f64::from(x1), f64::from(y1));
    let view = (fx0 - 1.0, fy0 - 1.0, fx1 + 1.0, fy1 + 1.0);
    let extra = cap_length(style.cap);
    let mut sink = |piece: Piece| {
        for (a, b) in device_segments(&piece, extra, pen) {
            if let Some((a, b)) = clip_segment(a, b, view) {
                map.line(cut_to_64th(a), cut_to_64th(b));
            }
        }
        map.work <= limit
    };
    let tracing = Tracing {
        width: crate::stroke::hairline_width(pen),
        fine: Some(Fine::Hairline),
    };
    let drawn = walk(
        path,
        style,
        pen,
        tracing,
        (fx0, fy0, fx1, fy1),
        budget,
        &mut sink,
    );
    if !drawn || !budget(map.work) {
        return None;
    }
    Some(Coverage::new(x0, y0, x1 - x0, y1 - y0, map.data))
}

/// The device segments of a piece (pen space), its open ends lengthened by
/// `extra`.
fn device_segments(piece: &Piece, extra: f64, pen: &PenSpace) -> Vec<(Pt, Pt)> {
    match piece {
        Piece::Line { points, closed, .. } => {
            let device: Vec<Pt> = points.iter().map(|p| pen.device(*p)).collect();
            let n = device.len();
            let count = if *closed { n } else { n - 1 };
            (0..count)
                .map(|i| {
                    let (mut a, mut b) = (device[i], device[(i + 1) % n]);
                    if !closed && extra > 0.0 {
                        if i == 0 {
                            a = lengthen(b, a, extra);
                        }
                        if i + 1 == count {
                            b = lengthen(a, b, extra);
                        }
                    }
                    (a, b)
                })
                .collect()
        }
        Piece::Dot { at, dir } => {
            if extra == 0.0 {
                return Vec::new();
            }
            let center = pen.device(*at);
            let tip = pen.device((at.0 + dir.0, at.1 + dir.1));
            unit((tip.0 - center.0, tip.1 - center.1))
                .map(|d| {
                    let a = (center.0 - d.0 * extra, center.1 - d.1 * extra);
                    let b = (center.0 + d.0 * extra, center.1 + d.1 * extra);
                    vec![(a, b)]
                })
                .unwrap_or_default()
        }
    }
}

/// `b` moved by `extra` away from `a` along the line.
fn lengthen(a: Pt, b: Pt, extra: f64) -> Pt {
    unit((b.0 - a.0, b.1 - a.1)).map_or(b, |d| (b.0 + d.0 * extra, b.1 + d.1 * extra))
}

/// A point cut to 1/64 pixel (floor).
fn cut_to_64th(p: Pt) -> Pt {
    ((p.0 * 64.0).floor() / 64.0, (p.1 * 64.0).floor() / 64.0)
}

/// A function that reads one coordinate of a point.
type Coordinate = fn(Pt) -> f64;

/// The coverage being drawn.
struct Map {
    left: i64,
    top: i64,
    width: i64,
    height: i64,
    data: Vec<u8>,
    /// The pixels visited (the work of the drawing).
    work: u64,
}

impl Map {
    /// Adds `c` at the pixel `(x, y)` (bitmap coordinates) as a
    /// `source-over` of an opaque color at coverage `c` over what is there:
    /// `c + old * (256 - c) / 256`, truncated (fitted: two halves give 190 at
    /// the corner of `rect_path_half`, and many lines over a pixel reach 255,
    /// as each segment of Chromium's hairline is drawn on its own).
    fn add(&mut self, x: i64, y: i64, c: u32) {
        let (mx, my) = (x - self.left, y - self.top);
        if c == 0 || mx < 0 || my < 0 || mx >= self.width || my >= self.height {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        if let Some(v) = self.data.get_mut((my * self.width + mx) as usize) {
            let old = u32::from(*v);
            let c = c.min(255);
            let sum = if c == 255 {
                255
            } else {
                c + ((old * (256 - c)) >> 8)
            };
            *v = u8::try_from(sum.min(255)).unwrap_or(u8::MAX);
        }
    }

    /// The line from `a` to `b` (cut to 1/64 pixel, inside the map's
    /// margin).
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn line(&mut self, a: Pt, b: Pt) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.work = self
            .work
            .saturating_add(dx.abs().max(dy.abs()).ceil() as u64 + 2);
        // Along x or along y: `along` reads a point's major coordinate,
        // `across` its other one.
        // A line at 45 degrees is sampled by rows (measured:
        // `thr_w1_diag_half`, 127 and 128 in each row).
        let x_major = dx.abs() > dy.abs();
        let (along, across): (Coordinate, Coordinate) = if x_major {
            (|p| p.0, |p| p.1)
        } else {
            (|p| p.1, |p| p.0)
        };
        let (a, b) = if along(a) <= along(b) { (a, b) } else { (b, a) };
        let (s0, s1) = (along(a), along(b));
        let slope = (across(b) - across(a)) / (s1 - s0);
        let first = s0.floor() as i64;
        let last = s1.ceil() as i64;
        for i in first..last {
            let fi = i as f64;
            let h = s1.min(fi + 1.0) - s0.max(fi);
            if h <= 0.0 {
                continue;
            }
            let t = across(a) + (fi + 0.5 - s0) * slope - 0.5;
            let near = t.floor();
            #[allow(clippy::cast_sign_loss)]
            let lower = (((t - near) * 256.0).floor() as u32).min(255);
            let upper = 255 - lower;
            #[allow(clippy::cast_sign_loss)]
            let (upper, lower) = (
                (f64::from(upper) * h).floor() as u32,
                (f64::from(lower) * h).floor() as u32,
            );
            let r = near as i64;
            if x_major {
                self.add(i, r, upper);
                self.add(i, r + 1, lower);
            } else {
                self.add(r, i, upper);
                self.add(r + 1, i, lower);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::d;
    use crate::{Canvas, DocumentCanvasState, LineCap};

    /// A 32 x 32 canvas with a black line from `a` to `b` of `width`.
    fn line(width: f64, cap: LineCap, a: (f64, f64), b: (f64, f64)) -> Canvas {
        let budget = DocumentCanvasState::default();
        let mut c = Canvas::new(32, 32, false, &budget);
        c.state_mut().line.set_width(width);
        c.state_mut().line.cap = cap;
        c.move_to(a.0, a.1);
        c.line_to(b.0, b.1);
        c.stroke();
        c
    }

    #[test]
    fn hairlines_give_chromiums_bytes() {
        // `w1_y0`: a line on a pixel edge is 127 above, 128 below.
        let c = line(1.0, LineCap::Butt, (4.0, 16.0), (28.0, 16.0));
        assert_eq!(d(&c, 4, 15, 1, 2), "0000007f 00000080");
        // `w1_y0.1`: 16.1 is 16.09375 on the 1/64 grid: 103 and 152.
        let c = line(1.0, LineCap::Butt, (4.0, 16.1), (28.0, 16.1));
        assert_eq!(d(&c, 10, 15, 1, 2), "00000067 00000098");
        // `w0.6_y0.5`: the alpha is 255 * floor(0.6 * 256) / 256.
        let c = line(0.6, LineCap::Butt, (4.0, 16.5), (28.0, 16.5));
        assert_eq!(d(&c, 10, 16, 1, 1), "00000098");
        // `xthird_w1`: the end pixels by their covered part on 1/64.
        let c = line(1.0, LineCap::Butt, (4.3, 16.3), (27.7, 16.3));
        assert_eq!(d(&c, 4, 16, 1, 1), "0000008f");
        assert_eq!(d(&c, 27, 16, 1, 1), "0000008c");
        // A 45 degree line: one opaque pixel per row.
        let c = line(1.0, LineCap::Butt, (4.0, 4.0), (28.0, 28.0));
        assert_eq!(d(&c, 7, 10, 3, 1), "00000000*3");
        assert_eq!(d(&c, 10, 10, 1, 1), "000000ff");
        // Caps lengthen the ends by 0.5 (square) and pi / 8 (round).
        let c = line(1.0, LineCap::Square, (4.0, 4.0), (28.0, 28.0));
        assert_eq!(d(&c, 3, 3, 1, 1), "0000005b");
        let c = line(1.0, LineCap::Round, (4.0, 4.0), (28.0, 28.0));
        assert_eq!(d(&c, 3, 3, 1, 1), "00000047");
    }

    #[test]
    fn overlapping_segments_add_as_source_over() {
        // `rect_path_half`: two halves at a corner give 190.
        let budget = DocumentCanvasState::default();
        let mut c = Canvas::new(32, 32, false, &budget);
        c.rect(6.5, 6.5, 20.0, 20.0);
        c.stroke();
        assert_eq!(d(&c, 6, 6, 2, 1), "000000be 000000ff");
    }
}
