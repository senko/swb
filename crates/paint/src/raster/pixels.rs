//! Pixels of a target as bytes: the pixel of a color, and rectangles of rows
//! that are filled or copied.

use swb_layout::Rect;
use swb_style::Rgba;

use super::{PixelRect, to_skia_color};

/// A rectangle of whole device px as a [`PixelRect`].
pub(super) fn pixel_part(r: Rect) -> PixelRect {
    let edge = |v: f32| v.max(0.0) as u32;
    PixelRect::from_edges(edge(r.x), edge(r.y), edge(r.right()), edge(r.bottom()))
}

/// The bytes of a pixel of `color`.
pub(super) fn pixel_of(color: Rgba) -> [u8; 4] {
    let pixel = to_skia_color(color).premultiply().to_color_u8();
    [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()]
}

/// Fills the pixels of `part` of `data` (rows of `width` pixels) with
/// `pixel`.
pub(super) fn fill_rows(data: &mut [u8], width: u32, part: PixelRect, pixel: [u8; 4]) {
    for row in part.y..part.bottom() {
        let from = (row as usize * width as usize + part.x as usize) * 4;
        if let Some(line) = data.get_mut(from..from + part.width as usize * 4) {
            line.as_chunks_mut::<4>().0.fill(pixel);
        }
    }
}

/// Copies the pixels of `part` of a target of `width` pixels per row: each
/// side is its bytes from the row given on.
pub(super) fn copy_rows(
    (from, from_top): (&[u8], u32),
    (to, to_top): (&mut [u8], u32),
    width: u32,
    part: PixelRect,
) {
    let span = |row: u32, top: u32| {
        let start = ((row - top) as usize * width as usize + part.x as usize) * 4;
        start..start + part.width as usize * 4
    };
    for row in part.y.max(from_top).max(to_top)..part.bottom() {
        if let (Some(a), Some(b)) = (from.get(span(row, from_top)), to.get_mut(span(row, to_top))) {
            b.copy_from_slice(a);
        }
    }
}
