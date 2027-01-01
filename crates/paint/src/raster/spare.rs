//! Buffers that a raster uses again (M30 step 8a): the pixels of a closed
//! layer serve the next one, and the mask of a clip the next clip. A new
//! buffer of the size of the target costs the kernel a fault for each page
//! that is touched and the allocator a pass over all of it, far more than the
//! few rows that most layers draw; an old one is cleared where it was drawn.
//! The buffers live as long as the raster (of a thread).

use swb_layout::Rect;
use tiny_skia::{FillRule, IntSize, Mask, PathBuilder, Pixmap, Transform};

use super::geometry::whole;

/// The most layers that are kept, and the most bytes of each.
const MAX_LAYERS: usize = 2;
const MAX_BYTES: usize = 32 << 20;

/// The buffers that are free.
#[derive(Default)]
pub(super) struct Spare {
    /// Pixels of layers, all 0.
    layers: Vec<Vec<u8>>,
    mask: Option<ClipMask>,
}

/// The mask of a clip on a surface: 255 inside, 0 outside.
pub(super) struct ClipMask {
    mask: Mask,
    /// The rows that can hold other values than 0.
    rows: std::ops::Range<usize>,
}

impl ClipMask {
    pub(super) fn mask(&self) -> &Mask {
        &self.mask
    }
}

impl Spare {
    /// A transparent pixmap.
    pub(super) fn layer(&mut self, width: u32, height: u32) -> Option<Pixmap> {
        let bytes = width as usize * height as usize * 4;
        // The smallest buffer that holds the pixels. A buffer that is longer
        // is cut; one that is shorter would have to grow.
        let fits = self.layers.iter().enumerate();
        let best = fits
            .filter(|(_, data)| data.len() >= bytes)
            .min_by_key(|(_, data)| data.len());
        let Some((index, _)) = best else {
            return Pixmap::new(width, height);
        };
        let mut data = self.layers.swap_remove(index);
        data.truncate(bytes);
        #[cfg(test)]
        assert!(data.iter().all(|b| *b == 0), "a spare layer is not clear");
        Pixmap::from_vec(data, IntSize::from_wh(width, height)?)
    }

    /// Keeps the pixels of a closed layer at `origin` (target device px),
    /// which is transparent outside `drawn`.
    pub(super) fn keep_layer(&mut self, pixmap: Pixmap, origin: (i32, i32), drawn: Rect) {
        let (width, height) = (pixmap.width() as usize, pixmap.height() as usize);
        if width * height * 4 > MAX_BYTES {
            return;
        }
        let inside = |v: f32, from: i32, end: usize| ((v - from as f32).max(0.0) as usize).min(end);
        let rows = inside(drawn.y, origin.1, height)..inside(drawn.bottom(), origin.1, height);
        let columns = inside(drawn.x, origin.0, width)..inside(drawn.right(), origin.0, width);
        let mut data = pixmap.take();
        for line in data
            .chunks_exact_mut(width * 4)
            .take(rows.end)
            .skip(rows.start)
        {
            if let Some(pixels) = line.get_mut(columns.start * 4..columns.end * 4) {
                pixels.fill(0);
            }
        }
        if self.layers.len() < MAX_LAYERS {
            self.layers.push(data);
            return;
        }
        let smallest = self.layers.iter_mut().min_by_key(|kept| kept.len());
        if let Some(smallest) = smallest.filter(|kept| kept.len() < data.len()) {
            *smallest = data;
        }
    }

    /// The mask of `clip` (target device px) on a surface at `surface`, for
    /// drawing in the rows `rows` of the target; the others can be 0.
    pub(super) fn clip_mask(
        &mut self,
        clip: Rect,
        surface: Rect,
        rows: Option<Rect>,
    ) -> Option<ClipMask> {
        let size = (surface.width as u32, surface.height as u32);
        let kept = self.mask.take();
        let kept = kept.filter(|m| (m.mask.width(), m.mask.height()) == size);
        let mut mask = match kept {
            Some(mut kept) => {
                let width = size.0 as usize;
                let rows = kept.rows.start * width..kept.rows.end * width;
                kept.mask.data_mut().get_mut(rows)?.fill(0);
                kept.mask
            }
            None => Mask::new(size.0, size.1)?,
        };
        let on_surface = Rect::new(
            clip.x - surface.x,
            clip.y - surface.y,
            clip.width,
            clip.height,
        );
        let height = surface.height;
        let Some(_) = whole(on_surface) else {
            if let Some(rect) = super::skia_rect(on_surface) {
                mask.fill_path(
                    &PathBuilder::from_rect(rect),
                    FillRule::Winding,
                    false,
                    Transform::identity(),
                );
            }
            let rows = 0..height as usize;
            return Some(ClipMask { mask, rows });
        };
        let shown = on_surface.intersection(&Rect::new(0.0, 0.0, surface.width, height));
        let shown = match rows {
            Some(rows) => {
                let rows = Rect::new(0.0, rows.y - surface.y, surface.width, rows.height);
                shown.and_then(|s| s.intersection(&rows))
            }
            None => shown,
        };
        let Some(shown) = shown else {
            return Some(ClipMask { mask, rows: 0..0 });
        };
        let rows = shown.y as usize..(shown.bottom().ceil() as usize).min(height as usize);
        let columns = shown.x as usize..shown.right() as usize;
        let lines = mask.data_mut().chunks_exact_mut(size.0 as usize);
        for line in lines.take(rows.end).skip(rows.start) {
            line.get_mut(columns.clone())?.fill(255);
        }
        Some(ClipMask { mask, rows })
    }

    /// Keeps the mask of a clip that ended.
    pub(super) fn keep_mask(&mut self, mask: ClipMask) {
        self.mask = Some(mask);
    }
}

#[cfg(test)]
mod tests {
    use super::super::geometry::clip_mask;
    use super::*;

    #[test]
    fn a_layer_is_clear_when_it_comes_back() {
        let mut spare = Spare::default();
        let mut layer = spare.layer(20, 10).unwrap();
        layer.data_mut().fill(9);
        // The layer lies at (5, 3) on the target.
        spare.keep_layer(layer, (5, 3), Rect::new(0.0, 0.0, 99.0, 99.0));
        assert_eq!(spare.layers.len(), 1);
        let mut small = spare.layer(7, 9).unwrap();
        assert_eq!(spare.layers.len(), 0);
        small.data_mut()[(2 * 7 + 1) * 4] = 1;
        spare.keep_layer(small, (100, 50), Rect::new(101.0, 52.0, 1.0, 1.0));
        // Too small for this one.
        let large = spare.layer(30, 30).unwrap();
        assert_eq!((large.width(), spare.layers.len()), (30, 1));
        assert!(spare.layers[0].iter().all(|b| *b == 0));
    }

    /// The masks equal tiny-skia's fill of the clip, in the rows that are
    /// asked for, also after masks of other clips.
    #[test]
    fn a_mask_is_that_of_a_fill() {
        let surface = Rect::new(-3.0, 4.0, 40.0, 30.0);
        let clips = [
            (Rect::new(0.0, 6.0, 10.0, 9.0), None),
            (Rect::new(-9.0, -9.0, 20.0, 99.0), Some((10.0, 5.0))),
            (Rect::new(2.5, 6.25, 10.0, 9.5), None),
            (Rect::new(30.0, 20.0, 50.0, 2.0), Some((0.0, 90.0))),
            (Rect::new(100.0, 20.0, 50.0, 2.0), None),
        ];
        let mut spare = Spare::default();
        for (clip, rows) in clips {
            let around = rows.map(|(y, height)| Rect::new(7.0, y, 1.0, height));
            let got = spare.clip_mask(clip, surface, around).unwrap();
            let want = clip_mask(clip, surface).unwrap();
            let lines = got.mask.data().chunks(40).zip(want.data().chunks(40));
            for (i, (got, want)) in lines.enumerate() {
                let y = i as f32 + surface.y;
                if rows.is_none_or(|(top, height)| y >= top && y < top + height) {
                    assert_eq!(got, want, "{clip:?} row {i}");
                }
            }
            spare.keep_mask(got);
        }
    }
}
