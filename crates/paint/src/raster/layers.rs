//! The budgets of a strip and what they left out, and the types of the open
//! groups of the rasterizer: the layer of an opacity, mask, clip path,
//! blend or filter group, and the group that starts one.

use std::sync::Arc;

use swb_layout::{Matrix, Rect};
use swb_style::MixBlendMode;
use tiny_skia::{Pixmap, PixmapMut};

use super::bands::{Ledger, Shared, Totals};
use super::filter_layer::FilterLayer;
use super::frame::MAX_FRAME_ITEMS;
use super::gain::Repeated;
use super::geometry::snap_out;
use super::spare::Spare;
use super::{
    MAX_FILTER_PIXELS, MAX_GROUP_LAYER_PIXELS, MAX_MASK_PIXELS, MAX_TRANSFORM_PIXELS,
    ROW_COST_PIXELS,
};
use crate::mask::MaskLayer;

/// What the budgets of a strip left out.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Skipped {
    /// A group layer did not fit into [`super::MAX_GROUP_LAYER_PIXELS`].
    pub(super) layers: bool,
    /// A mask group did not fit into [`super::MAX_MASK_PIXELS`].
    pub(super) masks: bool,
    /// A filter group did not fit into [`super::MAX_FILTER_PIXELS`].
    pub(super) filters: bool,
    /// A transform group was nested deeper than [`super::MAX_TRANSFORM_DEPTH`] or
    /// did not fit into [`super::MAX_TRANSFORM_PIXELS`].
    pub(super) transforms: bool,
    /// An SVG path did not fit into [`super::path::MAX_PATH_WORK`].
    pub(super) paths: bool,
    /// An SVG stroke had more than [`crate::path_cost::MAX_DASHES`] dashes.
    pub(super) dashes: bool,
    /// A frame did not fit into [`super::frame::MAX_FRAME_ITEMS`], or its groups
    /// nested too deep.
    pub(super) frames: bool,
}

impl Skipped {
    /// True if a budget left something out.
    pub(super) fn any(self) -> bool {
        self.layers
            || self.masks
            || self.filters
            || self.transforms
            || self.paths
            || self.dashes
            || self.frames
    }

    /// Adds what `other` left out.
    pub(super) fn merge(&mut self, other: Skipped) {
        self.layers |= other.layers;
        self.masks |= other.masks;
        self.filters |= other.filters;
        self.transforms |= other.transforms;
        self.paths |= other.paths;
        self.dashes |= other.dashes;
        self.frames |= other.frames;
    }

    /// Logs a warning for each budget that left something out.
    pub(super) fn warn(self) {
        let table = [
            (
                self.layers,
                "opacity, mask and transform groups: the layer memory budget ran out; some \
                 opacity groups are drawn without their opacity, some groups are not drawn",
            ),
            (
                self.masks,
                "masks: the work budget of this frame ran out; some masked boxes are not drawn",
            ),
            (
                self.filters,
                "filters: the work budget of this frame ran out; some filtered boxes are drawn \
                 without their filter",
            ),
            (
                self.transforms,
                "transforms: the nesting depth or the work budget of layers ran out; some \
                 transformed boxes are not drawn",
            ),
            (
                self.paths,
                "inline SVG: the path work budget ran out; some shapes are not drawn",
            ),
            (
                self.dashes,
                "inline SVG: a stroke has too many dashes; it is drawn solid",
            ),
            (
                self.frames,
                "frames: the display lists of the visible frames are too long for one frame of \
                 the page, or nest too deep; some frames or groups in them are not drawn",
            ),
        ];
        for (skipped, message) in table {
            if skipped {
                log::warn!("{message}");
            }
        }
    }
}

/// The budgets of one strip. The rasterizer of a transform layer takes
/// them over while it draws, so that the groups inside the layer count
/// too.
#[derive(Default)]
pub(super) struct Budget {
    /// The pixels of the open layers' pixmaps, together: group layers,
    /// transform layers and temporary mask layers.
    pub(super) layer_pixels: u64,
    /// The budget of `layer_pixels` (see [`super::MAX_GROUP_LAYER_PIXELS`]).
    pub(super) max_layer_pixels: u64,
    /// The mask work so far (see [`super::MAX_MASK_PIXELS`]).
    pub(super) mask_pixels: u64,
    /// The budget of `mask_pixels`.
    pub(super) max_mask_pixels: u64,
    /// The filter work so far (see [`super::MAX_FILTER_PIXELS`]).
    pub(super) filter_pixels: u64,
    /// The budget of `filter_pixels`.
    pub(super) max_filter_pixels: u64,
    /// The pixels of the transform layers so far (see
    /// [`super::MAX_TRANSFORM_PIXELS`]).
    pub(super) transform_pixels: u64,
    /// The budget of `transform_pixels`.
    pub(super) max_transform_pixels: u64,
    /// The work of SVG paths so far (see [`super::path::MAX_PATH_WORK`]).
    pub(super) path_work: f64,
    /// The budget of `path_work`.
    pub(super) max_path_work: f64,
    /// The items of the frames drawn so far (see
    /// [`super::frame::MAX_FRAME_ITEMS`]).
    pub(super) frame_items: u64,
    /// What the budgets left out.
    pub(super) skipped: Skipped,
    /// What the bands of a raster on several threads share; `None` on one
    /// thread.
    pub(super) shared: Option<Arc<Shared>>,
    /// What each item charged, in a band.
    pub(super) ledger: Ledger,
    /// What took long and is drawn whole in each band that it is in.
    pub(super) repeated: Vec<Repeated>,
    /// True while one of them is drawn: what is inside it is part of it.
    pub(super) in_repeated: bool,
    /// The buffers of closed layers and clips. They are no charge: the
    /// bands and the nested rasterizers of a thread use them in turn.
    pub(super) spare: Spare,
    /// The most `layer_pixels` since the last mark of a raster cache entry
    /// (`raster/cache.rs`).
    pub(super) layer_high: u64,
    /// The path work charges since the last mark of a raster cache entry,
    /// in order; `None` when no entry is being made.
    pub(super) path_log: Option<Vec<f64>>,
}

impl Budget {
    /// The budgets of a strip of `width` pixels whose budgets are those of
    /// `rows` rows.
    pub(super) fn for_strip(width: u32, rows: u32) -> Budget {
        let (width, rows) = (u64::from(width), u64::from(rows));
        let pixels = rows.saturating_mul(width);
        let masks = rows
            .saturating_mul(width + 2 * ROW_COST_PIXELS)
            .saturating_mul(4);
        Budget {
            max_layer_pixels: MAX_GROUP_LAYER_PIXELS.max(pixels.saturating_mul(4)),
            max_mask_pixels: MAX_MASK_PIXELS.max(masks),
            max_filter_pixels: MAX_FILTER_PIXELS.max(pixels.saturating_mul(8)),
            max_transform_pixels: MAX_TRANSFORM_PIXELS.max(pixels.saturating_mul(8)),
            max_path_work: super::path::MAX_PATH_WORK,
            ..Budget::default()
        }
    }

    /// The limits of the work, in the order of [`Budget::charged`].
    pub(super) fn maxima(&self) -> Totals {
        [
            self.max_mask_pixels as f64,
            self.max_filter_pixels as f64,
            self.max_transform_pixels as f64,
            self.max_path_work,
            MAX_FRAME_ITEMS as f64,
        ]
    }

    /// The work charged so far.
    pub(super) fn charged(&self) -> Totals {
        [
            self.mask_pixels as f64,
            self.filter_pixels as f64,
            self.transform_pixels as f64,
            self.path_work,
            self.frame_items as f64,
        ]
    }

    /// Counts `pixels` of a new layer.
    pub(super) fn open_pixels(&mut self, pixels: u64) {
        self.layer_pixels += pixels;
        self.layer_high = self.layer_high.max(self.layer_pixels);
        if let Some(shared) = &self.shared {
            shared.open_pixels(pixels, self.max_layer_pixels);
        }
    }

    /// Gives `pixels` of a layer back.
    pub(super) fn close_pixels(&mut self, pixels: u64) {
        self.layer_pixels = self.layer_pixels.saturating_sub(pixels);
        if let Some(shared) = &self.shared {
            shared.close_pixels(pixels);
        }
    }

    /// The number of the raster, if it is on several threads; else 0.
    pub(super) fn raster(&self) -> u64 {
        self.shared.as_ref().map_or(0, |s| s.id())
    }

    /// The result of this band does not count: one thread has to draw.
    pub(super) fn give_up(&self) {
        if let Some(shared) = &self.shared {
            shared.cancel();
        }
    }

    /// True if the result of this band does not count: a budget left
    /// something out (`inexact`: one of SVG renderings or image levels) here
    /// or in another band.
    pub(super) fn lost(&self, inexact: bool) -> bool {
        self.shared.as_ref().is_some_and(|shared| {
            if inexact || self.skipped.any() {
                shared.cancel();
            }
            shared.cancelled()
        })
    }

    /// The charges before an item is drawn, for [`Budget::end_note`].
    pub(super) fn start_note(&self) -> (Totals, Totals) {
        (self.charged(), self.ledger.noted())
    }

    /// Notes what the item at `key` charged since `before`.
    pub(super) fn end_note(&mut self, key: usize, (before, noted): (Totals, Totals)) {
        let all = self.charged();
        self.ledger.note(key, before, noted, all);
    }
}

/// The pixels of an open layer. They are made, transparent, when something
/// draws first, and the area that was drawn to is known: most layers of a
/// page (the rounded `overflow` clips of its boxes) hold little or nothing
/// (M30 step 8a).
pub(super) struct LayerSurface {
    width: u32,
    height: u32,
    /// `None` while nothing has drawn.
    pixmap: Option<Pixmap>,
    /// The area that drawing may have changed: whole target device px inside
    /// the layer. The pixels outside it are transparent.
    drawn: Rect,
}

impl LayerSurface {
    /// The transparent pixels of a layer of `width` x `height` px. `None` for
    /// a size that a pixmap cannot have.
    pub(super) fn new(width: u32, height: u32) -> Option<LayerSurface> {
        let bytes = u64::from(width) * u64::from(height) * 4;
        (bytes > 0 && i32::try_from(bytes).is_ok()).then_some(LayerSurface {
            width,
            height,
            pixmap: None,
            drawn: Rect::default(),
        })
    }

    pub(super) fn width(&self) -> u32 {
        self.width
    }

    /// The number of pixels.
    pub(super) fn count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// The pixels, if something drew.
    pub(super) fn get(&self) -> Option<&Pixmap> {
        self.pixmap.as_ref()
    }

    /// The pixels and the area that was drawn to; `None` if nothing drew.
    /// `origin` is the place of the layer on the target.
    pub(super) fn into_drawn(self, origin: (i32, i32)) -> Option<(Pixmap, Rect)> {
        let drawn = self.drawn;
        let pixmap = self.pixmap?;
        check_outside(&pixmap, drawn, origin);
        Some((pixmap, drawn))
    }

    /// The pixels, also if nothing drew.
    pub(super) fn into_pixmap(self) -> Option<Pixmap> {
        match self.pixmap {
            Some(pixmap) => Some(pixmap),
            None => Pixmap::new(self.width, self.height),
        }
    }
}

/// Tests: every pixel of a layer outside the area that its drawings named
/// is transparent.
#[cfg(test)]
fn check_outside(pixmap: &Pixmap, drawn: Rect, origin: (i32, i32)) {
    for (i, px) in pixmap.data().as_chunks::<4>().0.iter().enumerate() {
        let width = pixmap.width() as usize;
        let (x, y) = ((i % width) as f32, (i / width) as f32);
        let at = (x + origin.0 as f32, y + origin.1 as f32);
        let inside =
            at.0 >= drawn.x && at.0 < drawn.right() && at.1 >= drawn.y && at.1 < drawn.bottom();
        assert!(
            inside || *px == [0; 4],
            "pixel {at:?} outside {drawn:?} was drawn"
        );
    }
}

#[cfg(not(test))]
fn check_outside(_: &Pixmap, _: Rect, _: (i32, i32)) {}

/// The layer of an open opacity or mask group.
pub(super) struct Layer {
    /// The pixels; `None` if the group draws nothing visible (opacity 0,
    /// or bounds outside the clip) or draws directly. Drawing is then
    /// skipped, unless `direct`.
    pub(super) pixels: Option<LayerSurface>,
    /// True if the group draws onto the surface below it (an opacity group
    /// whose layer did not fit into the layer budget).
    pub(super) direct: bool,
    /// The position of the layer's top-left pixel on the target.
    pub(super) origin: (i32, i32),
    pub(super) opacity: f32,
    /// What the group does to its pixels when it ends.
    pub(super) kind: LayerKind,
    /// True if the layer did not fit into the budget and the group draws
    /// directly with a rectangle clip on `clips` (the fallback of a
    /// rounded overflow clip, see [`SvgClipLayer`]).
    pub(super) rect_clip: bool,
}

impl Layer {
    /// A layer without a rectangle clip: a temporary layer, a layer that
    /// draws directly, or one that draws nothing.
    pub(super) fn new(
        pixels: Option<LayerSurface>,
        direct: bool,
        origin: (i32, i32),
        opacity: f32,
        kind: LayerKind,
    ) -> Layer {
        Layer {
            pixels,
            direct,
            origin,
            opacity,
            kind,
            rect_clip: false,
        }
    }

    /// The place of the pixels on the target, if the layer has pixels.
    pub(super) fn rect(&self) -> Option<Rect> {
        self.pixels.as_ref().map(|p| {
            Rect::new(
                self.origin.0 as f32,
                self.origin.1 as f32,
                p.width as f32,
                p.height as f32,
            )
        })
    }

    /// The pixels for a drawing that changes no pixel outside `area` (target
    /// device px). `None` if the layer has no pixels.
    pub(super) fn surface(&mut self, area: Rect, spare: &mut Spare) -> Option<PixmapMut<'_>> {
        self.pixels_for(area, spare).map(Pixmap::as_mut)
    }

    /// The bytes of [`Layer::surface`].
    pub(super) fn data(&mut self, area: Rect, spare: &mut Spare) -> Option<&mut [u8]> {
        self.pixels_for(area, spare).map(Pixmap::data_mut)
    }

    fn pixels_for(&mut self, area: Rect, spare: &mut Spare) -> Option<&mut Pixmap> {
        let rect = self.rect()?;
        let pixels = self.pixels.as_mut()?;
        if let Some(area) = snap_out(area).intersection(&rect) {
            pixels.drawn = if pixels.pixmap.is_none() {
                area
            } else {
                pixels.drawn.union(&area)
            };
        }
        if pixels.pixmap.is_none() {
            pixels.pixmap = Some(spare.layer(pixels.width, pixels.height)?);
        }
        pixels.pixmap.as_mut()
    }
}

/// The kind of a group.
pub(super) enum LayerKind {
    /// An opacity group (also the temporary layer of a mask layer).
    Opacity,
    /// An opacity group that blends with the surface below it when it
    /// ends (`mix-blend-mode`, CSS Compositing and Blending 1 §3.2).
    Blend(MixBlendMode),
    /// The group is multiplied by the mask layers.
    Mask(Arc<[MaskLayer]>),
    /// The group is multiplied by the coverage of a clip path.
    SvgClip(SvgClipLayer),
    /// The `filter` functions change the group's pixels.
    Filter(Box<FilterLayer>),
}

/// An SVG clip path with the matrix from its coordinates to the list's,
/// and whether the group falls back to a rectangle clip when its layer or
/// coverage does not fit into the budgets (a rounded overflow clip),
/// instead of hiding its content.
pub(super) struct SvgClipLayer {
    pub(super) clip: Arc<swb_layout::svg::ClipPath>,
    /// The matrix from the clip path's coordinates to the display list's.
    pub(super) transform: Matrix,
    pub(super) rect_fallback: bool,
    /// True if the group is a backdrop root (see
    /// [`crate::display_list::DisplayItem::PushSvgClip`]).
    pub(super) backdrop_root: bool,
}

/// A group that `Rasterizer::push_layer` starts.
pub(super) struct NewLayer {
    pub(super) opacity: f32,
    /// The area that the group draws in (list coordinates).
    pub(super) bounds: Rect,
    /// The area of the group's content fixed to the viewport, at the
    /// viewport scroll offset.
    pub(super) fixed_bounds: Option<Rect>,
    pub(super) kind: LayerKind,
    /// True if the group contains content fixed to the viewport, which the
    /// enclosing clips do not clip.
    pub(super) escapes_clips: bool,
}

impl NewLayer {
    /// An opaque group of `kind` in `bounds`.
    pub(super) fn new(bounds: Rect, kind: LayerKind) -> NewLayer {
        NewLayer {
            opacity: 1.0,
            bounds,
            fixed_bounds: None,
            kind,
            escapes_clips: false,
        }
    }
}
