//! Fills of rounded rectangles of whole pixels with one color (M30 step
//! 8a): tiny-skia fills the corners with anti-aliasing, and the area between
//! them, which is covered whole, is filled as a rectangle (`solid.rs`).
//!
//! The bytes are those of one fill of the whole outline, measured as a black
//! box: tiny-skia gives the curve of a corner the same coverage in a path
//! that ends at the corner's box (at a whole pixel past the curve) as in the
//! whole outline, also where the outline leaves the pixmap. The test
//! `raster/tests/fast_fills.rs` compares random boxes, radii, clips, groups and
//! colors. So a large box costs its corners and a fast fill instead of a
//! pass of tiny-skia over its area, and a raster of parts draws only the
//! corners and rows that it needs.

use swb_layout::Rect;
use swb_style::Rgba;
use tiny_skia::{FillRule, PathBuilder};

use super::Rasterizer;
use super::geometry::{push_rounded_rect, rounded_rect_path, solid_paint, whole};
use super::solid::general_only;
use crate::display_list::Radii;

/// The parts of a rounded rectangle.
#[derive(Debug, PartialEq)]
pub(super) struct Parts {
    /// The boxes that hold the curves, with the radii of the corners in
    /// each (0 for a corner of the box that is no corner of the outline).
    pub(super) curved: Vec<(Rect, Radii)>,
    /// The boxes between them, which the outline covers whole.
    pub(super) covered: Vec<Rect>,
}

/// Cuts the rounded rectangle `rect` (whole device px) with `radii` (device
/// px) into the boxes of its corners and the boxes between them. Corners
/// whose boxes would overlap along an axis share one. `None` if `rect` is not
/// on whole pixels, or if nothing lies between the corners.
pub(super) fn parts(rect: Rect, radii: &Radii) -> Option<Parts> {
    whole(rect)?;
    let [top_left, top_right, bottom_right, bottom_left] = *radii;
    let side = |a: f32, b: f32| a.max(b).max(0.0).ceil();
    let (left, right) = (
        side(top_left.0, bottom_left.0),
        side(top_right.0, bottom_right.0),
    );
    let (top, bottom) = (
        side(top_left.1, top_right.1),
        side(bottom_left.1, bottom_right.1),
    );
    let columns = left + right < rect.width;
    let rows = top + bottom < rect.height;
    if !(columns || rows) {
        return None;
    }
    let none = (0.0, 0.0);
    let (x0, x1) = (rect.x + left, rect.right() - right);
    let (y0, y1) = (rect.y + top, rect.bottom() - bottom);
    let mut curved = Vec::new();
    let mut covered = Vec::new();
    // The bands of rows that hold corners: the top and the bottom one, or
    // the whole height.
    let bands: &[(f32, f32, bool, bool)] = if rows {
        covered.push(Rect::new(rect.x, y0, rect.width, y1 - y0));
        &[(rect.y, top, true, false), (y1, bottom, false, true)]
    } else {
        &[(rect.y, rect.height, true, true)]
    };
    for &(y, height, at_top, at_bottom) in bands {
        let keep = |on: bool, radius: (f32, f32)| if on { radius } else { none };
        let (tl, tr) = (keep(at_top, top_left), keep(at_top, top_right));
        let (br, bl) = (keep(at_bottom, bottom_right), keep(at_bottom, bottom_left));
        if columns {
            curved.push((Rect::new(rect.x, y, left, height), [tl, none, none, bl]));
            curved.push((Rect::new(x1, y, right, height), [none, tr, br, none]));
            covered.push(Rect::new(x0, y, x1 - x0, height));
        } else {
            curved.push((Rect::new(rect.x, y, rect.width, height), [tl, tr, br, bl]));
        }
    }
    let visible = |r: &Rect| r.width > 0.0 && r.height > 0.0;
    curved.retain(|(r, _)| visible(r));
    covered.retain(visible);
    Some(Parts { curved, covered })
}

/// The parts of the area between two rounded rectangles.
#[derive(Debug, PartialEq)]
struct RingParts {
    /// The boxes of the corners: the box, its part inside the inner
    /// rectangle, and the radii of the outer and the inner curve in it.
    corners: Vec<([Rect; 2], [Radii; 2])>,
    /// The boxes of the sides between them, which the ring covers whole.
    sides: [Rect; 4],
}

/// Cuts the area between the rounded rectangles `outer` and `inner` (whole
/// device px, `inner` inside `outer`) into the boxes of its corners and its
/// sides. `None` if an edge is not on a whole pixel or if the boxes of two
/// corners would overlap.
fn ring_parts(
    (outer, outer_radii): &(Rect, Radii),
    (inner, inner_radii): &(Rect, Radii),
) -> Option<RingParts> {
    let (x0, y0, x3, y3) = whole(*outer)?;
    let (left, top, right, bottom) = whole(*inner)?;
    if left < x0 || top < y0 || right > x3 || bottom > y3 || left > right || top > bottom {
        return None;
    }
    // How far the curves of each corner reach into the box.
    let reach = |i: usize| {
        let (at_right, at_bottom) = (i == 1 || i == 2, i >= 2);
        let dx = if at_right { x3 - right } else { left - x0 };
        let dy = if at_bottom { y3 - bottom } else { top - y0 };
        let (o, n) = (outer_radii.get(i)?, inner_radii.get(i)?);
        Some((
            (dx as f32 + n.0.max(0.0)).max(o.0).ceil() as i32,
            (dy as f32 + n.1.max(0.0)).max(o.1).ceil() as i32,
        ))
    };
    let [tl, tr, br, bl] = [reach(0)?, reach(1)?, reach(2)?, reach(3)?];
    let (x1, x2) = (x0 + tl.0.max(bl.0), x3 - tr.0.max(br.0));
    let (y1, y2) = (y0 + tl.1.max(tr.1), y3 - bl.1.max(br.1));
    if x1 > x2 || y1 > y2 {
        return None;
    }
    let rect = |x0: i32, y0: i32, x1: i32, y1: i32| {
        Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32)
    };
    let boxes = [
        [rect(x0, y0, x1, y1), rect(left, top, x1, y1)],
        [rect(x2, y0, x3, y1), rect(x2, top, right, y1)],
        [rect(x2, y2, x3, y3), rect(x2, y2, right, bottom)],
        [rect(x0, y2, x1, y3), rect(left, y2, x1, bottom)],
    ];
    let only = |i: usize, radii: &Radii| {
        let mut one = [(0.0, 0.0); 4];
        if let (Some(to), Some(from)) = (one.get_mut(i), radii.get(i)) {
            *to = *from;
        }
        one
    };
    let corners = boxes.into_iter().enumerate();
    Some(RingParts {
        corners: corners
            .filter(|(_, [all, _])| all.width > 0.0 && all.height > 0.0)
            .map(|(i, rects)| (rects, [only(i, outer_radii), only(i, inner_radii)]))
            .collect(),
        sides: [
            rect(x1, y0, x2, top),
            rect(x1, bottom, x2, y3),
            rect(x0, y1, left, y2),
            rect(right, y1, x3, y2),
        ],
    })
}

impl Rasterizer<'_> {
    /// Fills the area between the rounded rectangles `outer` and `inner`
    /// (device px) from its corners and sides. False, and nothing is drawn,
    /// if they are not on whole pixels (see [`ring_parts`]).
    pub(super) fn fill_ring(
        &mut self,
        outer: &(Rect, Radii),
        inner: &(Rect, Radii),
        color: Rgba,
    ) -> bool {
        let Some(parts) = ring_parts(outer, inner).filter(|_| !general_only()) else {
            return false;
        };
        let paint = solid_paint(color, true);
        for ([all, hole], [outer_radii, inner_radii]) in &parts.corners {
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, *all, outer_radii);
            push_rounded_rect(&mut pb, *hole, inner_radii);
            let Some(path) = pb.finish() else {
                continue;
            };
            self.draw_part(*all, &outer.0, |p, t, m| {
                p.fill_path(&path, &paint, FillRule::EvenOdd, t, m);
            });
        }
        for side in parts.sides {
            if side.width > 0.0 && side.height > 0.0 {
                self.fill_pixels(side, color);
            }
        }
        true
    }

    /// Fills the rounded rectangle `device` (snapped to target device px)
    /// with the corner radii `radii` (device px).
    pub(super) fn fill_rounded(&mut self, device: Rect, radii: &Radii, color: Rgba) {
        let Some(parts) = parts(device, radii).filter(|_| !general_only()) else {
            self.fill_curved(device, &device, radii, color);
            return;
        };
        for (part, radii) in &parts.curved {
            self.fill_curved(*part, &device, radii, color);
        }
        for part in parts.covered {
            self.fill_pixels(part, color);
        }
    }

    /// Fills the rounded rectangle `device`, a part of the outline of
    /// `whole`, with one anti-aliased path.
    fn fill_curved(&mut self, device: Rect, whole: &Rect, radii: &Radii, color: Rgba) {
        let Some(path) = rounded_rect_path(device, radii) else {
            return;
        };
        let paint = solid_paint(color, true);
        self.draw_part(device, whole, |p, t, m| {
            p.fill_path(&path, &paint, FillRule::Winding, t, m);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_cover_the_box_once() {
        let z = (0.0, 0.0);
        let cases: [(Rect, Radii, usize, usize); 6] = [
            (Rect::new(3.0, 4.0, 100.0, 50.0), [(8.0, 8.0); 4], 4, 3),
            // A pill: the corners of a side share a box.
            (Rect::new(0.0, 0.0, 100.0, 20.0), [(10.0, 10.0); 4], 2, 1),
            (Rect::new(0.0, 0.0, 20.0, 100.0), [(10.0, 10.0); 4], 2, 1),
            (Rect::new(5.0, 5.0, 40.0, 30.0), [(4.5, 4.5), z, z, z], 1, 2),
            (
                Rect::new(-9.0, -9.0, 60.0, 60.0),
                [(3.0, 7.0), z, (9.0, 2.5), z],
                4,
                3,
            ),
            (
                Rect::new(0.0, 0.0, 9.0, 300.0),
                [(3.5, 3.5), (3.5, 3.5), z, z],
                2,
                2,
            ),
        ];
        for (rect, radii, curved, covered) in cases {
            let parts = parts(rect, &radii).expect("parts");
            assert_eq!(
                (parts.curved.len(), parts.covered.len()),
                (curved, covered),
                "{rect:?} {radii:?} {parts:?}"
            );
            let all: Vec<Rect> = parts
                .curved
                .iter()
                .map(|(r, _)| *r)
                .chain(parts.covered.iter().copied())
                .collect();
            let area: f32 = all.iter().map(|r| r.width * r.height).sum();
            assert_eq!(area, rect.width * rect.height);
            for (i, a) in all.iter().enumerate() {
                assert!(rect.contains_rect(a, 0.0));
                assert!(all[i + 1..].iter().all(|b| a.intersection(b).is_none()));
            }
        }
    }

    #[test]
    fn a_circle_and_a_fractional_box_have_no_parts() {
        let radii = [(10.0, 10.0); 4];
        assert_eq!(parts(Rect::new(0.0, 0.0, 20.0, 20.0), &radii), None);
        assert_eq!(parts(Rect::new(0.5, 0.0, 90.0, 90.0), &radii), None);
    }
}
