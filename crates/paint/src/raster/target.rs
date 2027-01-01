//! The pixels of a target that a rasterizer draws to: all of them, or the
//! rows of one band of a raster on several threads (ADR 0082), which are all
//! that the band has in memory.
//!
//! Most drawings compute each pixel from whole numbers and give the same
//! pixels wherever their rows start: they draw straight into the rows
//! ([`Target::pixels`]). tiny-skia cuts a path at the edges of its pixmap and
//! rounds positions by their distance from its first row, so an anti-aliased
//! path, a scaled image and a shader need a pixmap of the whole target. A band
//! gives them a canvas ([`Target::paint`]): a pixmap of that size into which
//! the rows of the drawing are copied, and out of which they are copied back.

use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use swb_layout::Rect;
use tiny_skia::{Pixmap, PixmapMut};

use super::PixelRect;
use super::geometry::snap_out;
use super::strips::{copy_rows, pixel_part};

/// How often a thread of a raster waits for the common canvas before it takes
/// one of its own.
const MOST_WAITS: u32 = 8;

/// The canvas of one thread of a raster. Most pages draw little that needs
/// one (the corners of rounded boxes), so the threads have one in common and
/// wait for it: a canvas is as large as the target, and with huge pages a few
/// drawings already have most of it in memory. A thread that waits often gets
/// its own.
pub(super) struct Canvas {
    /// `None` before the first drawing; then a pixmap of the target's size,
    /// with any pixels.
    pub(super) common: Arc<Mutex<Option<Pixmap>>>,
    /// The thread's own one.
    pub(super) own: Option<Pixmap>,
    waits: u32,
    /// True if the thread can have its own.
    alone: bool,
}

impl Canvas {
    /// A canvas that is `common` to some threads. `own` is a pixmap of the
    /// target's size for the thread that is kept from the last raster;
    /// without `alone`, the thread always waits for the common one.
    pub(super) fn new(
        common: &Arc<Mutex<Option<Pixmap>>>,
        own: Option<Pixmap>,
        alone: bool,
    ) -> Canvas {
        Canvas {
            common: Arc::clone(common),
            own,
            waits: 0,
            alone,
        }
    }

    /// True if the thread took its own canvas.
    pub(super) fn is_own(&self) -> bool {
        self.alone && self.waits > MOST_WAITS
    }

    /// Runs `draw` with the bytes of a canvas of `size`. False without memory
    /// for it.
    fn with(&mut self, size: (u32, u32), draw: impl FnOnce(&mut [u8])) -> bool {
        let common = match self.common.try_lock() {
            _ if self.is_own() => None,
            Ok(common) => Some(common),
            Err(TryLockError::Poisoned(common)) => Some(common.into_inner()),
            Err(TryLockError::WouldBlock) => {
                self.waits = self.waits.saturating_add(1);
                let wait = || self.common.lock().unwrap_or_else(PoisonError::into_inner);
                (!self.is_own()).then(wait)
            }
        };
        let run = |canvas: &mut Option<Pixmap>| {
            if canvas.is_none() {
                *canvas = Pixmap::new(size.0, size.1);
            }
            canvas.as_mut().map(Pixmap::data_mut).map(draw).is_some()
        };
        match common {
            Some(mut common) => run(&mut common),
            None => run(&mut self.own),
        }
    }
}

/// The pixels of a target.
pub(super) struct Target<'a> {
    /// Premultiplied RGBA: the rows `held`.
    data: &'a mut [u8],
    /// The width and height of the whole target.
    size: (u32, u32),
    held: Range<u32>,
    /// The canvas of a band. `None` for a target that holds all rows.
    canvas: Option<&'a mut Canvas>,
}

impl<'a> Target<'a> {
    /// A target of `size` with all its pixels.
    pub(super) fn whole(data: &'a mut [u8], size: (u32, u32)) -> Target<'a> {
        Target {
            data,
            size,
            held: 0..size.1,
            canvas: None,
        }
    }

    /// The rows from `top` on of a target of `size`.
    pub(super) fn rows(
        data: &'a mut [u8],
        size: (u32, u32),
        top: u32,
        canvas: &'a mut Canvas,
    ) -> Target<'a> {
        let rows = data.len() / (size.0 as usize * 4).max(1);
        Target {
            data,
            size,
            held: top..top.saturating_add(rows as u32).min(size.1),
            canvas: Some(canvas),
        }
    }

    /// The whole target.
    pub(super) fn rect(&self) -> Rect {
        Rect::new(0.0, 0.0, self.size.0 as f32, self.size.1 as f32)
    }

    /// The pixels that are in memory.
    pub(super) fn held(&self) -> Rect {
        let rows = (self.held.end - self.held.start) as f32;
        Rect::new(0.0, self.held.start as f32, self.size.0 as f32, rows)
    }

    /// The bytes of the rows of [`Target::held`].
    pub(super) fn data(&self) -> &[u8] {
        self.data
    }

    /// The rows in memory as a pixmap, with their place on the target.
    pub(super) fn pixels(&mut self) -> Option<(PixmapMut<'_>, Rect)> {
        let place = self.held();
        let rows = self.held.end - self.held.start;
        let pixmap = PixmapMut::from_bytes(self.data, self.size.0, rows)?;
        Some((pixmap, place))
    }

    /// Runs `paint` on a pixmap of the whole target. It changes no pixel
    /// outside `area`; the pixels outside [`Target::held`] can have any value
    /// and do not stay. False without memory for the canvas.
    pub(super) fn paint(&mut self, area: Rect, paint: impl FnOnce(&mut PixmapMut<'_>)) -> bool {
        let (width, height) = self.size;
        self.paint_rows(0..height, area, |data| {
            if let Some(mut pixmap) = PixmapMut::from_bytes(data, width, height) {
                paint(&mut pixmap);
            }
        })
    }

    /// As [`Target::paint`] with the bytes of the rows `rows` of the target.
    pub(super) fn paint_rows(
        &mut self,
        rows: Range<u32>,
        area: Rect,
        paint: impl FnOnce(&mut [u8]),
    ) -> bool {
        let width = self.size.0;
        let row_bytes = width as usize * 4;
        let count = rows.end.saturating_sub(rows.start) as usize;
        let Some(canvas) = self.canvas.as_mut() else {
            let from = rows.start as usize * row_bytes;
            if let Some(data) = self.data.get_mut(from..from + count * row_bytes) {
                paint(data);
            }
            return true;
        };
        let area = pixel_part(snap_out(area)).clamp_to(width, self.held.end.min(rows.end));
        let top = area.y.max(self.held.start).max(rows.start);
        let part = PixelRect::from_edges(area.x, top, area.right(), area.bottom());
        if part.is_empty() {
            return true;
        }
        let (own, first) = (&mut *self.data, self.held.start);
        canvas.with(self.size, |data| {
            let Some(data) = data.get_mut(..count * row_bytes) else {
                return;
            };
            copy_rows((&*own, first), (data, rows.start), width, part);
            paint(data);
            copy_rows((data, rows.start), (own, first), width, part);
        })
    }
}

#[cfg(test)]
mod tests {
    use tiny_skia::{Color, Paint, Transform};

    use super::*;

    #[test]
    fn a_band_keeps_what_is_drawn_in_its_rows() {
        let size = (10, 40);
        let mut data = vec![7_u8; 10 * 4 * 5];
        let common = Arc::default();
        let mut canvas = Canvas::new(&common, None, true);
        let mut target = Target::rows(&mut data, size, 20, &mut canvas);
        assert_eq!(target.held(), Rect::new(0.0, 20.0, 10.0, 5.0));
        let fill = |p: &mut PixmapMut<'_>, y: f32, height: f32| {
            assert_eq!((p.width(), p.height()), size);
            let mut paint = Paint::default();
            paint.set_color(Color::WHITE);
            let r = tiny_skia::Rect::from_xywh(2.0, y, 3.0, height).expect("a rectangle");
            p.fill_rect(r, &paint, Transform::identity(), None);
        };
        // A drawing outside the rows needs no canvas.
        assert!(target.paint(Rect::new(0.0, 0.0, 10.0, 20.0), |_| panic!("outside")));
        assert!(common.lock().expect("no panic").is_none());
        let area = Rect::new(2.0, 10.0, 3.0, 12.0);
        assert!(target.paint(area, |p| fill(p, 10.0, 12.0)));
        // Rows that start at 16: their pixmap starts there.
        let area = Rect::new(8.0, 24.0, 1.0, 1.0);
        assert!(target.paint_rows(16..32, area, |rows| {
            assert_eq!(rows.len(), 16 * 10 * 4);
            rows[(8 * 10 + 8) * 4] = 99;
        }));
        for (i, pixel) in data.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 10, 20 + i / 10);
            let white = (2..5).contains(&x) && y < 22;
            let want = match (white, (x, y)) {
                (true, _) => [255; 4],
                (_, (8, 24)) => [99, 7, 7, 7],
                _ => [7; 4],
            };
            assert_eq!(*pixel, want, "({x}, {y})");
        }
    }

    #[test]
    fn a_thread_that_waits_often_gets_its_own_canvas() {
        let common = Arc::default();
        let size = (3, 2);
        let mut canvas = Canvas::new(&common, None, true);
        assert!(canvas.with(size, |data| data.fill(1)));
        canvas.waits = MOST_WAITS;
        let held = common.lock().expect("no panic");
        assert!(canvas.with(size, |data| data.fill(2)));
        assert!(canvas.is_own());
        drop(held);
        assert!(canvas.with(size, |data| assert_eq!(data[0], 2)));
        assert!(
            common
                .lock()
                .expect("no panic")
                .as_ref()
                .is_some_and(|c| c.data()[0] == 1)
        );
        // A thread that cannot have its own.
        let mut canvas = Canvas::new(&common, None, false);
        canvas.waits = MOST_WAITS + 1;
        assert!(canvas.with(size, |data| assert_eq!(data[0], 1)));
    }
}
