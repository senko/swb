//! The clipping region of a 2D context (HTML "clip",
//! <https://html.spec.whatwg.org/multipage/canvas.html#dom-context-2d-clip>):
//! the intersection of the shapes that `clip()` was called with, as a
//! rectangle of whole pixels or a coverage mask over a rectangle.
//!
//! Every draw multiplies its coverage by the clip's (anti-aliased edges,
//! measured: `path-clip`), and the unbounded composite operations act only
//! inside it (`composite-clip-and-restrict-to-source-area`). A clip that is
//! a whole-pixel rectangle costs a bounds check, not a multiply per pixel;
//! a mask is charged to the document's memory budget.

use std::rc::Rc;

use crate::coverage::Coverage;
use crate::document::DocumentCanvasState;

/// A clipping region.
#[derive(Debug)]
pub(crate) struct Clip {
    /// The pixels inside the region: `(x0, y0, x1, y1)`, exclusive ends
    /// (empty for a region that clips everything).
    bounds: (u32, u32, u32, u32),
    /// The coverage inside the bounds; `None`: every pixel of the bounds is
    /// covered fully.
    mask: Option<Coverage>,
    budget: DocumentCanvasState,
    /// The bytes taken from the budget for the mask.
    bytes: u64,
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.budget.release_bytes(self.bytes);
    }
}

/// A shared clip; two are equal if they are the same region.
#[derive(Clone, Debug)]
pub(crate) struct ClipRef(pub(crate) Rc<Clip>);

impl PartialEq for ClipRef {
    fn eq(&self, other: &ClipRef) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Clip {
    /// The region that clips everything.
    pub(crate) fn empty(budget: &DocumentCanvasState) -> Clip {
        Clip {
            bounds: (0, 0, 0, 0),
            mask: None,
            budget: budget.clone(),
            bytes: 0,
        }
    }

    /// The region of the pixels `bounds` (`x0, y0, x1, y1`, exclusive ends)
    /// all covered fully; empty if `bounds` is.
    pub(crate) fn rect(bounds: (u32, u32, u32, u32), budget: &DocumentCanvasState) -> Clip {
        let (x0, y0, x1, y1) = bounds;
        Clip {
            bounds: if x1 > x0 && y1 > y0 {
                bounds
            } else {
                (0, 0, 0, 0)
            },
            mask: None,
            budget: budget.clone(),
            bytes: 0,
        }
    }

    /// The pixels inside the region.
    pub(crate) fn bounds(&self) -> (u32, u32, u32, u32) {
        self.bounds
    }

    /// True if the coverage is 255 everywhere in [`Clip::bounds`].
    pub(crate) fn is_whole(&self) -> bool {
        self.mask.is_none()
    }

    /// The coverage of the pixel `(x, y)`.
    #[inline]
    pub(crate) fn at(&self, x: u32, y: u32) -> u8 {
        let (x0, y0, x1, y1) = self.bounds;
        if x < x0 || x >= x1 || y < y0 || y >= y1 {
            return 0;
        }
        match &self.mask {
            None => 255,
            Some(mask) => mask.at(x, y),
        }
    }

    /// The region of the pixels that `shape` covers, intersected with `self`
    /// (`None` for no clip yet). `None` if the mask does not fit the
    /// document's memory budget (the caller then clips everything).
    pub(crate) fn intersect(
        old: Option<&Clip>,
        shape: &Coverage,
        budget: &DocumentCanvasState,
    ) -> Option<Clip> {
        let (sx0, sy0, sx1, sy1) = shape.bounds();
        let (ox0, oy0, ox1, oy1) = old.map_or((0, 0, u32::MAX, u32::MAX), Clip::bounds);
        let (x0, y0, x1, y1) = (sx0.max(ox0), sy0.max(oy0), sx1.min(ox1), sy1.min(oy1));
        if x1 <= x0 || y1 <= y0 {
            return Some(Clip::empty(budget));
        }
        let width = (x1 - x0) as usize;
        let mut data = Vec::new();
        data.try_reserve_exact(width * (y1 - y0) as usize).ok()?;
        for y in y0..y1 {
            let row = shape.row(y);
            let skip = (x0 - shape.left()) as usize;
            let part = row.get(skip..skip + width).unwrap_or(&[]);
            match old.and_then(|c| c.mask.as_ref()) {
                None => data.extend_from_slice(part),
                Some(mask) => {
                    data.extend(part.iter().zip(x0..x1).map(|(&a, x)| {
                        let b = u32::from(mask.at(x, y));
                        u8::try_from((u32::from(a) * b + 127) / 255).unwrap_or(u8::MAX)
                    }));
                }
            }
        }
        Clip::from_mask(Coverage::new(x0, y0, x1 - x0, y1 - y0, data), budget)
    }

    /// The region of a coverage mask: its tight bounds, as a rectangle of
    /// whole pixels if every pixel inside is covered fully. `None` if the
    /// mask does not fit the memory budget.
    fn from_mask(mask: Coverage, budget: &DocumentCanvasState) -> Option<Clip> {
        let (x0, y0, _, y1) = mask.bounds();
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        for y in y0..y1 {
            let row = mask.row(y);
            let first = row.iter().position(|&c| c != 0);
            let last = row.iter().rposition(|&c| c != 0);
            let (Some(first), Some(last)) = (first, last) else {
                continue;
            };
            let (first, last) = (x0 + first as u32, x0 + last as u32 + 1);
            left = left.min(first);
            right = right.max(last);
            top = top.min(y);
            bottom = bottom.max(y + 1);
        }
        if right <= left || bottom <= top {
            return Some(Clip::empty(budget));
        }
        // A shape whose tight bounds are covered fully is a rectangle.
        if is_rectangle(&mask, (left, top, right, bottom)) {
            return Some(Clip {
                bounds: (left, top, right, bottom),
                mask: None,
                budget: budget.clone(),
                bytes: 0,
            });
        }
        let bytes = mask.bytes();
        if !budget.reserve_bytes(bytes) {
            return None;
        }
        Some(Clip {
            bounds: mask.bounds(),
            mask: Some(mask),
            budget: budget.clone(),
            bytes,
        })
    }
}

/// True if every pixel of `bounds` is covered fully in `mask`.
fn is_rectangle(mask: &Coverage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> bool {
    let (mx0, _, _, _) = mask.bounds();
    (y0..y1).all(|y| {
        mask.row(y)
            .get((x0 - mx0) as usize..(x1 - mx0) as usize)
            .is_some_and(|part| part.iter().all(|&c| c == 255))
    })
}
