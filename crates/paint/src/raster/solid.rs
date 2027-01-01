//! Fills of rectangles of whole pixels with one color, without tiny-skia's
//! pipeline (M30 step 8a): the boxes and the translucent covers of a page.
//! The bytes are those of `PixmapMut::fill_rect` with a solid color,
//! source-over and no anti-aliasing, with or without the mask of a clip
//! rectangle of whole pixels (measured as a black box; the tests compare
//! every color channel, alpha and backdrop channel): the pixel `s` is the
//! premultiplied color, and each channel becomes `s + ((d * (255 - sa) +
//! 255) >> 8)`. An opaque color replaces the pixels.

use swb_layout::Rect;
use swb_style::Rgba;
use tiny_skia::PixmapMut;

use super::geometry::{skia_rect, solid_paint, to_skia_color, whole};
use super::{REGION_SLACK, Rasterizer};

#[cfg(test)]
thread_local! {
    /// Tests: fill every rectangle and composite every layer with tiny-skia.
    pub(super) static GENERAL_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True if a test turned the fast paths of this file, of
/// `rounded.rs` and of translucent layers off.
#[inline]
pub(super) fn general_only() -> bool {
    #[cfg(test)]
    return GENERAL_ONLY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

impl Rasterizer<'_> {
    /// Fills the rectangle `area` of whole target device px with `color`,
    /// inside the clip, in a raster of parts only in the parts.
    pub(super) fn fill_pixels(&mut self, area: Rect, color: Rgba) {
        if color.is_transparent() {
            return;
        }
        for piece in self.pieces(area) {
            if !self.fill_piece(piece, color)
                && let Some(r) = skia_rect(piece)
            {
                let paint = solid_paint(color, false);
                self.draw(piece, |p, t, m| p.fill_rect(r, &paint, t, m));
            }
        }
    }

    /// Fills `piece` where [`Rasterizer::draw`] would draw it. False if a
    /// rectangle is not on whole pixels: tiny-skia fills it then.
    fn fill_piece(&mut self, piece: Rect, color: Rgba) -> bool {
        // tiny-skia draws no rectangle that it cannot hold.
        if general_only() || skia_rect(piece).is_none() {
            return false;
        }
        let Some(surface) = self.surface_rect() else {
            return true;
        };
        let shown = self
            .visible_in(surface)
            .and_then(|v| v.intersection(&piece));
        let in_region = |v: &Rect| {
            self.region
                .as_ref()
                .is_none_or(|r| r.touches(&v.outset(REGION_SLACK)))
        };
        let Some(shown) = shown.filter(in_region) else {
            return true;
        };
        let (Some(_), Some((x0, y0, x1, y1))) = (whole(surface), whole(shown)) else {
            return false;
        };
        if let Some((mut pixmap, place)) = self.surface_mut(shown) {
            let (left, top) = (place.x as i32, place.y as i32);
            fill(
                &mut pixmap,
                (x0 - left, y0 - top, x1 - left, y1 - top),
                color,
            );
        }
        true
    }
}

/// Draws the rectangle `(x0, y0, x1, y1)` (px of `dst`, cut to it) in
/// `color` over the pixels of `dst`.
pub(super) fn fill(dst: &mut PixmapMut<'_>, (x0, y0, x1, y1): (i32, i32, i32, i32), color: Rgba) {
    let (width, height) = (dst.width() as usize, dst.height() as usize);
    let (x0, y0) = (x0.max(0) as usize, y0.max(0) as usize);
    let (x1, y1) = (
        (x1.max(0) as usize).min(width),
        (y1.max(0) as usize).min(height),
    );
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let pixel = to_skia_color(color).premultiply().to_color_u8();
    let source = [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()];
    let pixels = dst.data_mut().as_chunks_mut::<4>().0;
    let Some(lines) = pixels.get_mut(y0 * width..y1 * width) else {
        return;
    };
    for line in lines.chunks_exact_mut(width) {
        let Some(line) = line.get_mut(x0..x1) else {
            return;
        };
        if source[3] == 255 {
            line.fill(source);
        } else {
            blend_line(line, source);
        }
    }
}

/// Source-over of the premultiplied pixel `source` over each pixel of
/// `line`, four pixels at a time.
fn blend_line(line: &mut [[u8; 4]], source: [u8; 4]) {
    let rest = u16::from(255 - source[3]);
    // `d * rest + 255` is at most 255 * 254 + 255, and the sum at most 255
    // (a channel is at most the alpha).
    let over = |d: u8, s: u8| (((u16::from(d) * rest + 255) >> 8) as u8).wrapping_add(s);
    let quad: [u8; 16] = std::array::from_fn(|i| source[i % 4]);
    let (quads, tail) = line.as_flattened_mut().as_chunks_mut::<16>();
    for d in quads {
        for (d, s) in d.iter_mut().zip(quad) {
            *d = over(*d, s);
        }
    }
    for (d, s) in tail.iter_mut().zip(quad) {
        *d = over(*d, s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::geometry::clip_mask;
    use tiny_skia::{Pixmap, Transform};

    /// A pixmap of one row whose pixels have the channel values of their
    /// column (the alpha too, so that each is at most the alpha).
    fn backdrop(opaque: bool) -> Pixmap {
        let mut p = Pixmap::new(256, 1).expect("a pixmap");
        for (i, d) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let c = i as u8;
            *d = [c, c, c, if opaque { 255 } else { c }];
        }
        p
    }

    /// Every channel value of the color, alpha and backdrop channel, with
    /// and without the mask of a clip: the formula is tiny-skia's. This test
    /// pins it to the pinned version of tiny-skia.
    #[test]
    fn a_fill_equals_tiny_skias() {
        let all = Rect::new(0.0, 0.0, 256.0, 1.0);
        let r = skia_rect(all).expect("a rectangle");
        let clip = Rect::new(3.0, 0.0, 250.0, 1.0);
        let mask = clip_mask(clip, all).expect("a mask");
        for opaque in [true, false] {
            let below = backdrop(opaque);
            for a in 0..=255u8 {
                for c in 0..=255u8 {
                    // The channels differ, to see mixed lanes.
                    let color = Rgba::new(c, c.wrapping_mul(7), 255 - c, a);
                    let paint = solid_paint(color, false);
                    let mut want = below.clone();
                    want.fill_rect(r, &paint, Transform::identity(), None);
                    let mut got = below.clone();
                    fill(&mut got.as_mut(), (0, 0, 256, 1), color);
                    assert!(got.data() == want.data(), "{color:?}, opaque {opaque}");
                    let mut want = below.clone();
                    want.fill_rect(r, &paint, Transform::identity(), Some(&mask));
                    let mut got = below.clone();
                    fill(&mut got.as_mut(), (3, 0, 253, 1), color);
                    assert!(got.data() == want.data(), "{color:?} in a clip");
                }
            }
        }
    }

    #[test]
    fn a_fill_stays_inside_the_pixmap() {
        let mut p = Pixmap::new(5, 4).expect("a pixmap");
        fill(&mut p.as_mut(), (-3, 2, 2, 90), Rgba::new(9, 8, 7, 255));
        fill(&mut p.as_mut(), (5, 0, 9, 4), Rgba::BLACK);
        fill(&mut p.as_mut(), (2, 2, 1, 3), Rgba::BLACK);
        fill(&mut p.as_mut(), (-9, -9, -1, -1), Rgba::BLACK);
        let filled = p.pixels().iter().filter(|c| c.alpha() == 255).count();
        assert_eq!(filled, 4);
    }
}
