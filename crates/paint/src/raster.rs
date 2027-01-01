//! CPU rasterization of a display list with tiny-skia.
//!
//! Coordinates in the display list are CSS px relative to the document.
//! The rasterizer converts them to device px of the target (it subtracts
//! the scroll offset and multiplies by the device scale factor) and draws
//! in device px.
//!
//! - Rectangles without rounded corners, clips and the edges of borders
//!   without rounded corners are snapped to device pixels and filled
//!   without anti-aliasing, so that adjacent boxes have no seams.
//! - An opacity group draws into a layer that covers only the visible part
//!   of the group's bounds; the layer is then composited with the group
//!   opacity. A mask group does the same; before it is composited, the
//!   layer is multiplied by the mask, whose layers are rendered into
//!   layers of the same size (`crate::mask`). Group layers have a memory
//!   budget and masks a work budget.
//! - A filter group (`raster/filter_layer.rs`, `crate::filter`) draws into a
//!   layer without the enclosing clips and changes its pixels when it ends
//!   (color functions, blur, drop shadow); the clips apply when the result
//!   is composited. A filter work budget bounds the steps.
//! - Gradients (`raster/gradient.rs`) are interpolated in premultiplied
//!   space: tiny-skia interpolates colors without the alpha, so
//!   `premultiplied_stops` cuts the pairs of stops that need it into
//!   sections.
//! - A tall target (a full-page screenshot) can be rasterized in strips
//!   ([`rasterize_in_strips`]); the budgets apply to each strip.
//! - Parts of a target can be rasterized alone ([`rasterize_region`], ADR
//!   0044 section 18), with the pixels of a full raster: every pixmap keeps
//!   its full-raster size and place, and only the items are culled and the
//!   drawing that is the same for each pixel is limited (the `region` of
//!   the rasterizer, `raster/region.rs`).
//! - Glyphs come from the `text` crate as alpha masks and are blended by
//!   [`blit_mask`].
//! - Vector (SVG) images are rendered at the device pixel size of one tile
//!   and then drawn like raster images. Large raster images are drawn from
//!   reduced levels (`crate::reduce`) within a work budget per frame. A
//!   single image drawn 1:1 or with bilinear scaling, with opacity 1 (over
//!   the surface, or in place of its pixels for an opaque video frame), into
//!   whole pixels takes a fast path with the general path's bytes
//!   (`raster/image_fast.rs`, M23 step 8c). The fast paths and the composite
//!   of a layer divide a large draw by rows among up to 6 threads
//!   (`raster/parallel.rs`, M25 step 5): the same bytes.
//! - Inline SVG (ADR 0023) draws path items (fills and strokes, in
//!   `raster/path.rs`) with tiny-skia, directly in every frame. Each path
//!   is charged an estimate of its work (`crate::path_cost`) against the
//!   path work budget of the strip ([`path::MAX_PATH_WORK`]) and is not
//!   drawn if it does not fit; a stroke with too many dashes is drawn
//!   solid.
//! - An SVG clip group (`raster/svg_clip.rs`, ADR 0023 and ADR 0024) draws
//!   into a layer that is multiplied by the coverage of its clip path. A
//!   rounded overflow clip is such a group; when its layer or coverage
//!   does not fit into the budgets, it falls back to the rectangle clip
//!   instead of hiding its content.
//! - Transform groups that only translate (fixed and sticky boxes,
//!   `translate()`) move the coordinates of their items, so they are
//!   exact. A group with another transform (rotation, scale, skew) is
//!   drawn into a layer in its own coordinates, at the device resolution
//!   times the largest scale factor of the transform, and the layer is
//!   then drawn with the transform and bilinear filtering (ADR 0016). The
//!   layer covers only the part of the group that can be visible in the
//!   strip, has at most [`MAX_TRANSFORM_LAYER_PIXELS`] pixels and sides of
//!   at most [`MAX_TRANSFORM_LAYER_SIDE`] pixels (a larger layer gets a
//!   lower resolution). Such layers nest at most [`MAX_TRANSFORM_DEPTH`]
//!   deep. A transform layer is an open layer for the memory budget of
//!   group layers while it is drawn, and the layers of one strip have a
//!   work budget ([`MAX_TRANSFORM_PIXELS`]); groups beyond these limits
//!   are not drawn.
//! - A frame (`raster/frame.rs`, ADR 0031 section 4) draws the display list
//!   of its document in place, inside the groups that are open at its item:
//!   the budgets of the strip cover it. [`frame::MAX_FRAME_ITEMS`] bounds
//!   the items of the frames of a strip.

use std::sync::Arc;

use swb_dom::NodeId;
use swb_layout::{GroupTransform, Matrix, Point, Rect, StickyCache, has_rounded_corner};
use swb_style::{MixBlendMode, Rgba};
use swb_text::FontContext;
use tiny_skia::{
    FillRule, IntSize, Mask, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapMut, PixmapPaint,
    SpreadMode, Stroke, Transform,
};

use crate::display_list::{DisplayItem, ImageRef, Radii};
use crate::image::{DecodedImage, ImageKind};
use crate::mask::{self, MaskLayer, MaskLayerImage};
use crate::reduce::Reductions;
#[cfg(test)]
use crate::svg::MAX_RENDER_PIXELS;
use crate::svg::{FrameBudget, VectorCache};

mod backdrop;
mod bands;
mod blend;
mod border;
mod border_image;
mod cache;
mod composite;
mod composited;
mod conic;
mod coverage;
mod cull;
mod filter_cache;
mod filter_layer;
mod frame;
mod gain;
mod geometry;
mod gradient;
mod gradient_layer;
mod image_fast;
mod layers;
mod masks;
mod parallel;
mod path;
mod radial;
mod ramp;
mod region;
mod rounded;
mod rounded_clip;
mod shaded;
mod solid;
mod spare;
mod strips;
mod svg_clip;
mod target;
mod transform_layer;

pub use bands::force_raster_threads;
use blend::blend_mode;
pub(crate) use border::draws_rings;
pub use cache::{CacheStats, RasterCache};
use composited::Composited;
#[doc(hidden)]
pub use cull::{CullCounts, cull_counts};
pub use frame::FrameContent;
use gain::Repeated;
pub(crate) use geometry::render_size;
use geometry::{
    AlphaMask, blit_mask, push_rounded_rect, rounded_rect_path, scale_radii, shade, skia_rect,
    solid_paint, to_skia_color,
};
pub(crate) use geometry::{
    is_tiled, round_half_up, snap, snap_by_size, snap_out, subpixel_position, vector_render_size,
};
use gradient::GradientRef;
pub(crate) use gradient::gradient_line;
#[cfg(test)]
use gradient_layer::{MAX_GRADIENT_TILES, TilePlan};
use image_fast::FastImage;
pub(crate) use image_fast::is_placed_freely;
use layers::{Budget, Layer, LayerKind, LayerSurface, NewLayer, Skipped, SvgClipLayer};
use region::Region;
use spare::ClipMask;
pub use strips::{rasterize, rasterize_in_strips, rasterize_over, rasterize_region};
use svg_clip::ClipResult;
use target::Target;
use transform_layer::GroupItems;

/// How far (device px) a drawing can reach beyond the area that it gives
/// for culling: a raster of parts draws what reaches this close to a part.
/// A border of a box narrower than its border widths snaps its inner edge
/// to at least one pixel, which can lie one pixel outside the outer edge
/// (backlog); other areas are exact.
const REGION_SLACK: f32 = 2.0;

/// The rows (device px) of a band of the page in which a linear gradient
/// starts the coordinates of its pixels (ADR 0075): at two scroll offsets
/// of whole device px it gives the same pixels, except in the band that the
/// top of the viewport cuts.
pub(crate) const SHADER_BAND: f32 = 256.0;

/// The most pixels of a layer for a transform group (a larger layer gets
/// a lower resolution).
const MAX_TRANSFORM_LAYER_PIXELS: f32 = 4096.0 * 1024.0;

/// The longest side of a layer for a transform group, in pixels.
const MAX_TRANSFORM_LAYER_SIDE: f32 = 16_384.0;

/// The work of the layers of transform groups in one strip (see
/// [`rasterize_in_strips`]), in pixels: 64 Mpx, or eight times the strip's
/// pixels if that is more. A layer costs its pixels (drawing its content)
/// and the device pixels that it covers (drawing it with filtering). A
/// group whose layer does not fit into the rest of the budget is not
/// drawn.
const MAX_TRANSFORM_PIXELS: u64 = 64 * 1024 * 1024;

/// The deepest nesting of layers for transform groups.
const MAX_TRANSFORM_DEPTH: usize = 8;

/// Supplies the resources of a document to the rasterizer: its decoded
/// images and the content of its frames.
pub trait ImageSource {
    /// The decoded image, if it is loaded.
    fn image(&self, image: &ImageRef) -> Option<&DecodedImage>;

    /// The cache for vector images rendered at their drawn size. Without a
    /// cache, vector images are rendered for every draw.
    fn vector_cache(&self) -> Option<&VectorCache>;

    /// The content of the frame of the `iframe` element `node`, if it has
    /// one to draw. The default has no frames.
    fn frame(&self, _node: NodeId) -> Option<FrameContent<'_>> {
        None
    }

    /// The content generation of `image` (0 by default): a source whose
    /// image changes its pixels without a new display list (a video frame,
    /// M14) gives a new number, so that the damage of the next frame
    /// covers the image (`crate::damage`).
    fn generation(&self, _image: &ImageRef) -> u64 {
        0
    }

    /// Whether the rectangle of `image` snaps to whole pixels by rounding its
    /// origin and its size each (a video frame: Chromium draws the frame of
    /// a 320 x 240 video that `object-fit: contain` puts at 66.67 to 333.33
    /// into the pixels 67 to 333, 267 wide), not by rounding the edges (an
    /// image: 67 to 332, 266 wide). Default: no.
    fn rounds_size(&self, _image: &ImageRef) -> bool {
        false
    }

    /// The cache of the pixels of earlier rasters of the document
    /// (`raster/cache.rs`, ADR 0044 section 19). Without one, everything is
    /// drawn in every raster. The default has none.
    fn raster_cache(&self) -> Option<&RasterCache> {
        None
    }

    /// The same resources for the threads of one raster (ADR 0082). The
    /// default has none: the raster stays on one thread.
    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        None
    }
}

impl<T: ImageSource + ?Sized> ImageSource for &T {
    fn image(&self, image: &ImageRef) -> Option<&DecodedImage> {
        (**self).image(image)
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        (**self).vector_cache()
    }

    fn frame(&self, node: NodeId) -> Option<FrameContent<'_>> {
        (**self).frame(node)
    }

    fn generation(&self, image: &ImageRef) -> u64 {
        (**self).generation(image)
    }

    fn rounds_size(&self, image: &ImageRef) -> bool {
        (**self).rounds_size(image)
    }

    fn raster_cache(&self) -> Option<&RasterCache> {
        (**self).raster_cache()
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        (**self).shared()
    }
}

/// What a rasterization left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RasterReport {
    /// A budget left something out or drew it coarser (an SVG image from a
    /// rendering of another size, a large image from a coarser level, a
    /// group or a path not drawn): a later raster of the same list can draw
    /// more, so a later frame must not keep these pixels (ADR 0044 section
    /// 18).
    pub incomplete: bool,
}

/// A rectangle of whole device pixels: columns `x..x + width`, rows
/// `y..y + height`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PixelRect {
    /// The first column.
    pub x: u32,
    /// The first row.
    pub y: u32,
    /// The number of columns.
    pub width: u32,
    /// The number of rows.
    pub height: u32,
}

impl PixelRect {
    /// The rectangle of columns `x0..x1` and rows `y0..y1` (empty if
    /// `x1 <= x0` or `y1 <= y0`).
    pub fn from_edges(x0: u32, y0: u32, x1: u32, y1: u32) -> PixelRect {
        PixelRect {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    /// The column after the last one.
    pub fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// The row after the last one.
    pub fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// True if it has no pixel.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The number of pixels.
    pub fn area(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// The part inside a target of `width` x `height` pixels.
    #[must_use]
    pub fn clamp_to(&self, width: u32, height: u32) -> PixelRect {
        PixelRect::from_edges(
            self.x.min(width),
            self.y.min(height),
            self.right().min(width),
            self.bottom().min(height),
        )
    }

    /// The rectangle as a [`Rect`] of device px.
    pub(crate) fn to_rect(self) -> Rect {
        Rect::new(
            self.x as f32,
            self.y as f32,
            self.width as f32,
            self.height as f32,
        )
    }
}

/// Where and how to rasterize.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterParams {
    /// The scroll offset in CSS px: this document point maps to the target's
    /// top-left corner.
    pub scroll: Point,
    /// The scroll offset of the viewport that fixed and sticky boxes are
    /// placed for: `scroll` for a viewport; a full-page screenshot draws
    /// the page from its top (`scroll` 0) with them where they are at the
    /// page's scroll offset (as Chromium).
    pub viewport_scroll: Point,
    /// Device pixels per CSS px.
    pub scale: f32,
}

impl RasterParams {
    /// The scroll offset in whole device px, if it is whole on both axes:
    /// the engine snaps the offsets of the viewport to whole device px
    /// (ADR 0063), and their product with the scale is whole up to the
    /// error of `f32`. `None` for other offsets.
    ///
    /// With whole offsets the rasterizer multiplies list coordinates by the
    /// scale first and subtracts the offset last (ADR 0075): two rasters
    /// whose offsets differ by whole device px then place an item at device
    /// coordinates that differ by exactly that number of px.
    pub fn whole_device_scroll(&self) -> Option<Point> {
        let whole = |v: f32| {
            let device = f64::from(v) * f64::from(self.scale);
            let rounded = device.round();
            // Far above the error of an offset of whole device px in `f32`
            // (a relative 2^-23), far below a pixel.
            let tolerance = (rounded.abs() * 1e-6).max(1e-3);
            ((device - rounded).abs() <= tolerance && rounded.abs() < 1e7).then_some(rounded as f32)
        };
        Some(Point::new(whole(self.scroll.x)?, whole(self.scroll.y)?))
    }
}

/// The most pixels that the layers of open opacity, mask and transform
/// groups may hold together in one strip (see [`rasterize_in_strips`]): 64
/// Mpx (256 MiB), or four times the strip if that is more, so that a mask
/// group, the temporary layer of its mask and two enclosing groups always
/// fit. An opacity or mask layer is at most as large as the strip, a
/// transform layer at most [`MAX_TRANSFORM_LAYER_PIXELS`]. When a layer
/// does not fit, an opacity group draws its content directly (without the
/// opacity) and a mask or transform group draws nothing, so that deeply
/// nested groups cannot exhaust memory. While a mask is applied, its
/// coverage buffers take 2 more bytes per pixel of the group.
const MAX_GROUP_LAYER_PIXELS: u64 = 64 * 1024 * 1024;

/// The mask work of one strip, in pixels: 64 Mpx, about 0.4 s (measured:
/// about 6.4 ns per pixel), or four times the strip's pixels and two row
/// costs per row if that is more. A mask group starts only if all its
/// work fits into the rest of the budget: for each mask layer, the
/// group's layer pixels, its rows (see [`ROW_COST_PIXELS`]), and the
/// gradient tiles that it draws or renders (see [`Rasterizer::mask_work`]).
/// So a strip-sized group with up to four mask layers (images, or
/// gradients that are not repeated) renders when it is the strip's first
/// mask group. A group
/// that does not fit gets no layer and draws nothing, so that many large
/// masks with many layers cannot hang the engine. Nothing is charged
/// after a group starts, so a strip never does more mask work than the
/// budget. Wikipedia's icons need about 0.02 Mpx.
const MAX_MASK_PIXELS: u64 = 64 * 1024 * 1024;

/// The filter work of one strip, in pixels of one color pass (see
/// `crate::filter::work`): 128 Mpx, about 0.3 s (a blur counts six passes), or
/// eight times the strip's pixels if that is more. A filter group starts
/// only if its work fits into the rest of the budget; a group that does not
/// fit draws its content without the filter.
const MAX_FILTER_PIXELS: u64 = 128 * 1024 * 1024;

/// The work of one row in pixels, for the mask budget. Drawing a row has a
/// fixed cost: a 1 px wide tile takes about 82 ns per pixel instead of
/// 6.4 ns (measured).
const ROW_COST_PIXELS: u64 = 16;

/// A `-webkit-text-stroke-width` (CSS px) from which no stroke paints, only
/// the fill: Chromium 148 draws the stroke up to 8100 px (the ink of a
/// 30 px "Hi" grows with the width) and not at 8191 px (probe
/// `text-stroke-limit`).
const MAX_STROKE_WIDTH: f32 = 8191.0;

/// The used width of a stroke of `width` CSS px on text of `size` px, or
/// `None` if no stroke paints (from `MAX_STROKE_WIDTH` on).
///
/// The widest stroke that is drawn is twice the font size, at least 16 px.
/// A wider stroke costs a mask of (size + width)^2 pixels for each glyph;
/// the work of a page of 5,000 words with a stroke of 1,000 px was 10 s.
/// Strokes of up to twice the font size are unchanged; wider ones are
/// narrower than in Chromium (a blob that grows with the width).
pub(crate) fn used_stroke_width(size: f32, width: f32) -> Option<f32> {
    if width >= MAX_STROKE_WIDTH {
        return None;
    }
    Some(width.min((2.0 * size).max(16.0)))
}

/// The source of glyph masks: the fonts of the page, or those fonts behind
/// a lock that the threads of a raster share (`raster/bands.rs`).
trait Glyphs {
    /// Calls `look_up` with the fonts.
    fn with(&mut self, look_up: &mut dyn FnMut(&mut FontContext));
}

impl Glyphs for FontContext {
    fn with(&mut self, look_up: &mut dyn FnMut(&mut FontContext)) {
        look_up(self);
    }
}

struct Rasterizer<'a> {
    /// The pixels of the target (or of a strip of it).
    target: Target<'a>,
    /// The target's first device row in the whole target (of a strip):
    /// subtracted after scaling, so that rounding is as in one pass.
    offset_y: f32,
    params: RasterParams,
    /// `params.whole_device_scroll()`, computed once (see
    /// [`Rasterizer::device_offset`]).
    whole_scroll: Option<Point>,
    /// Open opacity and mask groups, innermost last.
    layers: Vec<Layer>,
    /// The budgets of the strip.
    budget: Budget,
    /// Clip rectangles in target device px, snapped to pixels; each entry
    /// is already intersected with the previous one.
    clips: Vec<Rect>,
    /// The mask of the innermost clip for the current surface, created on
    /// demand.
    mask: Option<ClipMask>,
    /// The rendering budget of this frame for SVG images.
    vectors: &'a mut FrameBudget,
    /// The translation of the enclosing transform groups, in CSS px.
    translation: Point,
    /// The area that can be visible, in CSS px, in the coordinates that
    /// `params` maps to device px (before `translation`).
    visible: Rect,
    /// The pixels that matter, in target device px, in a raster of parts
    /// ([`rasterize_region`]): drawing elsewhere is wasted, and the drawing
    /// whose pixels do not depend on its extent is limited to it. `None`:
    /// every pixel matters.
    region: Option<Region>,
    /// The scroll offset of the viewport (the offset of fixed and sticky
    /// boxes depends on it); inside a layer, `params.scroll` is the origin
    /// of the layer instead. Inside a frame: the frame's viewport.
    viewport_scroll: Point,
    /// Where the top-left corner of the viewport is, in the coordinates
    /// that `params` maps to device px: content fixed to the viewport is
    /// drawn from here, whatever the enclosing translations are.
    /// `viewport_scroll` for the page, the corner of the frame's content
    /// box inside a frame.
    fixed_origin: Point,
    /// The clip of the viewport of the enclosing frame (target device px,
    /// inside the clips around the frame): content fixed to the viewport
    /// does not leave it. `None` outside frames (the target is the viewport).
    viewport_clip: Option<Rect>,
    /// The number of enclosing layers of transform groups.
    depth: usize,
    /// The nesting of frames and of the groups in them.
    frames: FrameNesting,
    /// The offsets of sticky boxes at `viewport_scroll`, shared by the
    /// groups of the strip (the rasterizer of a transform layer takes it
    /// over while it draws).
    sticky: StickyCache,
    /// The operator and opacity that [`Rasterizer::image`] draws with while
    /// a blend group of one image draws directly (see
    /// [`Rasterizer::blend_image_group`]); `None` otherwise.
    image_blend: Option<(tiny_skia::BlendMode, f32)>,
    /// True while an image with `image-rendering: pixelated` (or
    /// `crisp-edges`) draws: [`Rasterizer::image`] samples the nearest
    /// pixel and uses no reduced level.
    nearest_images: bool,
    /// The glyphs of the run of text that [`Rasterizer::text`] draws, with
    /// the place of each (empty between runs: it keeps the memory).
    glyphs: Vec<(Arc<swb_text::GlyphMask>, (i64, i64))>,
}

/// The nesting of frames at a point of the drawing: all the rasterizers of
/// a strip share it.
#[derive(Clone, Copy, Default)]
struct FrameNesting {
    /// The number of enclosing frames.
    frames: u32,
    /// The number of enclosing transform groups inside frames (each adds
    /// to the stack of the rasterizer).
    groups: u32,
}

impl Rasterizer<'_> {
    /// Draws `items[range]`. `ends` comes from [`transform_ends`].
    fn run(
        &mut self,
        items: &[DisplayItem],
        range: std::ops::Range<usize>,
        ends: &[usize],
        fonts: &mut dyn Glyphs,
        images: &dyn ImageSource,
    ) {
        let mut i = range.start;
        while i < range.end {
            i = self.step(items, i, &range, ends, fonts, images);
        }
    }

    /// Runs `draw`, the drawing of `item`. A band of a raster on several
    /// threads notes what it charges, and draws nothing more when the result
    /// is lost.
    fn noted(&mut self, item: &DisplayItem, draw: impl FnOnce(&mut Self)) {
        // These are no work of a budget.
        let free = matches!(
            item,
            DisplayItem::Rect { .. }
                | DisplayItem::Border { .. }
                | DisplayItem::Text { .. }
                | DisplayItem::PushClip(_)
                | DisplayItem::PopClip
                | DisplayItem::HitRegion { .. }
                | DisplayItem::HitShape { .. }
        );
        if free || self.budget.shared.is_none() {
            draw(self);
        } else if !self.budget.lost(self.vectors.inexact() > 0) {
            let before = self.budget.start_note();
            draw(self);
            self.budget
                .end_note(std::ptr::from_ref(item) as usize, before);
        }
    }

    /// Runs `draw`, the drawing of `item`, and notes its time if it is work
    /// that each band with a part of it does whole, in the rows `rows` of
    /// the target (`None`: it is not).
    fn timed(
        &mut self,
        item: &DisplayItem,
        rows: Option<(f32, f32)>,
        draw: impl FnOnce(&mut Self),
    ) {
        let Some(rows) = rows.filter(|_| !self.budget.in_repeated) else {
            draw(self);
            return;
        };
        self.budget.in_repeated = true;
        let started = std::time::Instant::now();
        draw(self);
        let ns = started.elapsed().as_nanos() as f64;
        self.budget.in_repeated = false;
        if ns >= gain::LEAST_REPEATED_NS {
            let item = std::ptr::from_ref(item) as usize;
            self.budget.repeated.push(Repeated { item, rows, ns });
        }
    }

    /// The rows of the target that `item`, which draws in `bounds` (CSS px as
    /// for [`Rasterizer::can_show`]), takes up, if a band of a raster on
    /// several threads does its work whole: the mask and the clip path of a
    /// group are made for the whole layer, and a path is filled from its
    /// first row to its last. (`step` handles the layers of transforms.)
    fn repeated_rows(&self, item: &DisplayItem, bounds: Option<Rect>) -> Option<(f32, f32)> {
        match item {
            DisplayItem::PopMask | DisplayItem::PopSvgClip => {
                self.layers.last()?.rect().map(|r| (r.y, r.bottom()))
            }
            DisplayItem::FillPath { .. } | DisplayItem::StrokePath { .. } => {
                Some(self.device_rows(&bounds?))
            }
            _ => None,
        }
    }

    /// The rows of the target of `area` (CSS px as for
    /// [`Rasterizer::can_show`]).
    fn device_rows(&self, area: &Rect) -> (f32, f32) {
        let top = self.list_point_to_device(area.origin()).y;
        (top, top + area.height * self.params.scale)
    }

    /// Draws `items[i]` (with the group that it starts, if it is a
    /// transform group or a blend group of one image). Returns the index of
    /// the next item.
    fn step(
        &mut self,
        items: &[DisplayItem],
        i: usize,
        range: &std::ops::Range<usize>,
        ends: &[usize],
        fonts: &mut dyn Glyphs,
        images: &dyn ImageSource,
    ) -> usize {
        let Some(item) = items.get(i) else {
            return i + 1;
        };
        {
            if let DisplayItem::PushTransform {
                transform,
                bounds,
                fixed_bounds,
                composited,
                ..
            } = item
            {
                let end = ends.get(i).copied().unwrap_or(range.end).min(range.end);
                let group = || GroupItems {
                    items,
                    range: i + 1..end,
                    ends,
                };
                let outer = Matrix::translate(self.translation.x, self.translation.y);
                let m = match transform {
                    GroupTransform::Fixed => {
                        Matrix::translate(self.fixed_origin.x, self.fixed_origin.y)
                    }
                    other => other.resolve_with(&outer, self.viewport_scroll, &mut self.sticky),
                };
                // Content fixed to the viewport in the group moves with the
                // viewport scroll offset.
                let fixed_visible =
                    fixed_bounds.is_some_and(|f| self.can_show(&f.translate(self.fixed_origin)));
                let visible =
                    m.is_finite() && (self.can_show(&m.map_visible(bounds)) || fixed_visible);
                if visible && self.enter_group() {
                    let turned = !m.is_translation();
                    let rows = turned.then(|| self.device_rows(&m.map_visible(bounds)));
                    let draw = |r: &mut Self| {
                        if m.is_translation() {
                            let saved = r.translation;
                            r.translation = Point::new(m.e, m.f);
                            r.run(items, i + 1..end, ends, fonts, images);
                            r.translation = saved;
                        } else if !*composited
                            || fixed_bounds.is_some()
                            || matches!(
                                r.composited_layer(group(), &m, *bounds, fonts, images),
                                Composited::Fallback
                            )
                        {
                            r.transform_layer(group(), &m, *bounds, fonts, images);
                        }
                    };
                    self.timed(item, rows, |r| r.noted(item, draw));
                    self.leave_group();
                }
                return end + 1;
            }
            if let DisplayItem::PushOpacity { .. } = item {
                let mut next = None;
                self.noted(item, |r| {
                    next = r.blend_image_group(items, i..range.end, images);
                });
                if let Some(next) = next {
                    return next;
                }
            }
            let bounds = match &self.budget.shared {
                Some(shared) => shared.bounds(items, i),
                None => item.bounds(),
            };
            let bounds = bounds.map(|b| b.translate(self.translation));
            if bounds.is_none_or(|b| self.can_show(&b)) {
                let rows = self.repeated_rows(item, bounds);
                let draw = |r: &mut Self| r.item(item, fonts, images);
                self.timed(item, rows, |r| r.noted(item, draw));
            } else if self.region.is_some()
                && matches!(
                    item,
                    DisplayItem::FillPath { .. } | DisplayItem::StrokePath { .. }
                )
                && bounds.is_some_and(|b| b.intersection(&self.visible).is_some())
            {
                // In the box around the parts, but in no part.
                cull::count_culled();
            }
        }
        i + 1
    }

    /// True if a drawing in `area` (CSS px, the coordinates that `params`
    /// maps to device px) can change a pixel that matters: it is in the
    /// visible area, and in a raster of parts it touches one of them.
    fn can_show(&self, area: &Rect) -> bool {
        area.intersection(&self.visible).is_some()
            && self.region.as_ref().is_none_or(|region| {
                let s = self.params.scale;
                let origin = self.list_point_to_device(area.origin());
                let device = Rect::new(origin.x, origin.y, area.width * s, area.height * s);
                region.touches(&device.outset(REGION_SLACK + 1.0))
            })
    }

    #[allow(clippy::too_many_lines)] // One arm per item.
    fn item(&mut self, item: &DisplayItem, fonts: &mut dyn Glyphs, images: &dyn ImageSource) {
        match item {
            DisplayItem::Rect { rect, radii, color } => self.fill_rect(*rect, radii, *color),
            DisplayItem::Border {
                rect,
                widths,
                colors,
                styles,
                radii,
            } => self.border(*rect, *widths, *colors, *styles, radii),
            DisplayItem::Text {
                origin,
                font,
                size,
                glyphs,
                color,
            } => self.text(*origin, *font, *size, glyphs, (*color, None), fonts),
            DisplayItem::TextStroke {
                origin,
                font,
                size,
                glyphs,
                width,
                color,
            } => self.text(*origin, *font, *size, glyphs, (*color, Some(*width)), fonts),
            DisplayItem::Image {
                image,
                rect,
                tile,
                clip,
                pixelated,
            } => {
                if let Some(decoded) = images.image(image) {
                    self.nearest_images = *pixelated;
                    self.decoded_image(
                        decoded,
                        images.vector_cache(),
                        (*rect, *tile, *clip),
                        images.rounds_size(image),
                    );
                    self.nearest_images = false;
                }
            }
            DisplayItem::BorderImage {
                image,
                pixelated,
                current_color,
            } => self.border_image(image, *pixelated, *current_color, images),
            DisplayItem::LinearGradient {
                rect,
                tile,
                clip,
                gradient,
                current_color,
            } => self.gradient_layer(
                *rect,
                *tile,
                *clip,
                GradientRef::Linear(gradient),
                *current_color,
            ),
            DisplayItem::RadialGradient {
                rect,
                tile,
                clip,
                gradient,
                current_color,
            } => self.gradient_layer(
                *rect,
                *tile,
                *clip,
                GradientRef::Radial(gradient),
                *current_color,
            ),
            DisplayItem::ConicGradient {
                rect,
                tile,
                clip,
                gradient,
                current_color,
            } => self.gradient_layer(
                *rect,
                *tile,
                *clip,
                GradientRef::Conic(gradient),
                *current_color,
            ),
            DisplayItem::PushClip(rect) => self.push_rect_clip(*rect),
            // The target is the viewport (or a strip of it): the clip
            // hides nothing there. In a frame it is the frame's viewport.
            DisplayItem::PushViewportClip => {
                let clip = self.viewport_clip.unwrap_or_else(|| self.target.rect());
                self.clips.push(clip);
                self.drop_mask();
            }
            DisplayItem::PopClip => {
                self.clips.pop();
                self.drop_mask();
            }
            DisplayItem::PushOpacity {
                opacity,
                blend,
                bounds,
                fixed_bounds,
                escapes_clips,
            } => self.push_layer(NewLayer {
                opacity: *opacity,
                bounds: *bounds,
                fixed_bounds: *fixed_bounds,
                kind: match blend {
                    MixBlendMode::Normal => LayerKind::Opacity,
                    mode => LayerKind::Blend(*mode),
                },
                escapes_clips: *escapes_clips,
            }),
            DisplayItem::PushFilter {
                filter,
                current_color,
                bounds,
                fixed_bounds,
                escapes_clips,
            } => self.push_filter(
                filter,
                *current_color,
                *bounds,
                *fixed_bounds,
                *escapes_clips,
            ),
            // The mask is drawn inside the enclosing clips, so content
            // fixed to the viewport in the group cannot escape them.
            DisplayItem::PushMask { bounds, layers } => {
                let kind = LayerKind::Mask(Arc::clone(layers));
                self.push_layer(NewLayer::new(*bounds, kind));
            }
            DisplayItem::BackdropFilter { .. } => self.backdrop_item(item),
            DisplayItem::PopOpacity
            | DisplayItem::PopFilter
            | DisplayItem::PopMask
            | DisplayItem::PopSvgClip => {
                self.pop_layer(images, fonts);
            }
            DisplayItem::Polyline {
                points,
                width,
                color,
            } => self.polyline(points, *width, *color),
            DisplayItem::Polygon { points, color } => self.polygon(points, *color),
            DisplayItem::FillPath { .. }
            | DisplayItem::StrokePath { .. }
            | DisplayItem::PushSvgClip { .. } => self.svg_item(item),
            DisplayItem::Frame { node, rect, .. } => self.frame(*node, *rect, fonts, images),
            // `run` handles transform groups.
            DisplayItem::HitRegion { .. }
            | DisplayItem::HitShape { .. }
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PopTransform => {}
        }
    }

    /// Strokes a line through `points` with butt caps and miter joins.
    fn polyline(&mut self, points: &[Point], width: f32, color: Rgba) {
        if color.is_transparent() || width <= 0.0 || points.len() < 2 {
            return;
        }
        let Some(path) = self.device_path(points, false) else {
            return;
        };
        let stroke = Stroke {
            width: width * self.params.scale,
            ..Stroke::default()
        };
        let bounds = path.bounds();
        let grow = stroke.width * 2.0;
        let device = Rect::new(
            bounds.x() - grow,
            bounds.y() - grow,
            bounds.width() + 2.0 * grow,
            bounds.height() + 2.0 * grow,
        );
        let paint = solid_paint(color, true);
        self.draw(device, |p, t, m| {
            p.stroke_path(&path, &paint, &stroke, t, m);
        });
    }

    /// Fills the polygon through `points` (non-zero winding rule).
    fn polygon(&mut self, points: &[Point], color: Rgba) {
        if color.is_transparent() || points.len() < 3 {
            return;
        }
        let Some(path) = self.device_path(points, true) else {
            return;
        };
        let bounds = path.bounds();
        let device = Rect::new(
            bounds.x() - 1.0,
            bounds.y() - 1.0,
            bounds.width() + 2.0,
            bounds.height() + 2.0,
        );
        let paint = solid_paint(color, true);
        self.draw(device, |p, t, m| {
            p.fill_path(&path, &paint, FillRule::Winding, t, m);
        });
    }

    /// The path through `points` in device coordinates, closed if
    /// `close`. `None` if it is empty or not finite.
    fn device_path(&self, points: &[Point], close: bool) -> Option<Path> {
        let mut pb = PathBuilder::new();
        for (i, p) in points.iter().enumerate() {
            let d = self.to_device_point(*p);
            if i == 0 {
                pb.move_to(d.x, d.y);
            } else {
                pb.line_to(d.x, d.y);
            }
        }
        if close {
            pb.close();
        }
        pb.finish()
    }

    // ----- Coordinates and surfaces -----

    fn to_device(&self, r: Rect) -> Rect {
        let p = self.to_device_point(r.origin());
        let s = self.params.scale;
        Rect::new(p.x, p.y, r.width * s, r.height * s)
    }

    fn to_device_point(&self, p: Point) -> Point {
        self.list_point_to_device(Point::new(
            p.x + self.translation.x,
            p.y + self.translation.y,
        ))
    }

    /// A point in the coordinates that `params` maps to device px (after
    /// `translation`) in target device px. With a scroll offset of whole
    /// device px (the page's raster), the offset comes last (ADR 0075):
    /// then the device coordinates of a point at two such offsets differ by
    /// exactly the difference of the offsets, where it is visible.
    fn list_point_to_device(&self, p: Point) -> Point {
        let s = self.params.scale;
        match self.device_offset() {
            Some(d) => Point::new(p.x * s - d.x, p.y * s - d.y),
            None => Point::new(
                (p.x - self.params.scroll.x) * s,
                (p.y - self.params.scroll.y) * s - self.offset_y,
            ),
        }
    }

    /// The whole device px that [`Self::list_point_to_device`] subtracts
    /// after scaling: the scroll offset and the strip's first row. `None`
    /// inside a transform layer, whose origin is not whole, and for an
    /// offset that is not whole.
    fn device_offset(&self) -> Option<Point> {
        if self.depth > 0 {
            return None;
        }
        let d = self.whole_scroll?;
        Some(Point::new(d.x, d.y + self.offset_y))
    }

    /// The translation of the matrix from the coordinates that `params`
    /// maps to device px to target device px (its scale is the device
    /// scale): as [`Self::list_point_to_device`] places the origin.
    fn device_translation(&self) -> Point {
        if let Some(d) = self.device_offset() {
            Point::new(-d.x, -d.y)
        } else {
            let (s, scroll) = (self.params.scale, self.params.scroll);
            Point::new(-scroll.x * s, -scroll.y * s - self.offset_y)
        }
    }

    /// The current drawing surface in target device px, or `None` while
    /// drawing is skipped. Layers that draw directly are not surfaces.
    fn surface_rect(&self) -> Option<Rect> {
        match self.layers.iter().rev().find(|l| !l.direct) {
            None => Some(self.target.rect()),
            Some(layer) => layer.rect(),
        }
    }

    /// The pixels in memory of the current drawing surface, with their place
    /// on the target, for a drawing that changes no pixel outside `area`
    /// (target device px) and whose pixels do not depend on where the rows
    /// start. `None` while drawing is skipped.
    fn surface_mut(&mut self, area: Rect) -> Option<(PixmapMut<'_>, Rect)> {
        match self.layers.iter_mut().rev().find(|l| !l.direct) {
            None => self.target.pixels(),
            Some(layer) => {
                let place = layer.rect()?;
                let pixmap = layer.surface(area, &mut self.budget.spare)?;
                Some((pixmap, place))
            }
        }
    }

    /// Runs `paint` with the rows from `top` to `bottom` (target device px)
    /// of the current surface as a pixmap of their own, and the place of its
    /// first row on the target, for a drawing inside `area`. Nothing while
    /// drawing is skipped or if the surface has none of the rows.
    fn paint_rows(
        &mut self,
        (top, bottom): (f32, f32),
        area: Rect,
        paint: impl FnOnce(&mut PixmapMut<'_>, f32),
    ) {
        let Some(surface) = self.surface_rect() else {
            return;
        };
        let (top, bottom) = (top.max(surface.y), bottom.min(surface.bottom()));
        if bottom <= top {
            return;
        }
        let width = surface.width as usize;
        let (from, to) = ((top - surface.y) as usize, (bottom - surface.y) as usize);
        let draw = |rows: &mut [u8]| {
            let pixmap = PixmapMut::from_bytes(rows, width as u32, (to - from) as u32);
            if let Some(mut pixmap) = pixmap {
                paint(&mut pixmap, top);
            }
        };
        match self.layers.iter_mut().rev().find(|l| !l.direct) {
            None => {
                if !self.target.paint_rows(from as u32..to as u32, area, draw) {
                    self.budget.give_up();
                }
            }
            Some(layer) => {
                let data = layer.data(area, &mut self.budget.spare);
                if let Some(rows) = data.and_then(|d| d.get_mut(from * width * 4..to * width * 4)) {
                    draw(rows);
                }
            }
        }
    }

    /// The parts of `area` (target device px) in the bands of
    /// [`SHADER_BAND`] rows of the page (ADR 0075), with the first row of
    /// each band on the target. A shader that starts its coordinates at the
    /// first row of its band (or of the surface, if that is lower) gives the
    /// same pixels at every scroll offset of whole device px. `None`
    /// without such an offset (inside a transform layer).
    fn shader_bands(&self, area: Rect) -> Option<Vec<(f32, Rect)>> {
        let d = self.device_offset()?;
        let band = |row: f32| ((row + d.y) / SHADER_BAND).floor();
        let (first, last) = (band(area.y), band(area.bottom() - 1.0));
        if !(first.is_finite() && last.is_finite()) || last - first > 1e4 {
            return None;
        }
        let mut parts = Vec::new();
        let mut k = first;
        while k <= last {
            let top = k * SHADER_BAND - d.y;
            let rows = Rect::new(area.x, top, area.width, SHADER_BAND);
            if let Some(part) = rows.intersection(&area) {
                parts.push((top, part));
            }
            k += 1.0;
        }
        Some(parts)
    }

    /// The part of the current surface inside the clip, in target device
    /// px.
    fn visible_area(&self) -> Option<Rect> {
        self.visible_in(self.surface_rect()?)
    }

    /// The part of `surface` (target device px) inside the clip.
    fn visible_in(&self, surface: Rect) -> Option<Rect> {
        match self.clips.last() {
            Some(clip) => clip.intersection(&surface),
            None => Some(surface),
        }
    }

    /// The part of the current surface that content fixed to the viewport
    /// can reach, which the enclosing clips do not clip (target device px):
    /// the surface, in a frame inside the frame's viewport.
    fn fixed_area(&self) -> Option<Rect> {
        let surface = self.surface_rect()?;
        match &self.viewport_clip {
            Some(clip) => clip.intersection(&surface),
            None => Some(surface),
        }
    }

    /// Draws on the current surface if a part of `bounds` (target device
    /// px) is visible. `paint` gets the surface, the transform from target
    /// device px to surface px, and the clip mask (`None` if `bounds` is
    /// inside the clip).
    fn draw(
        &mut self,
        bounds: Rect,
        paint: impl FnOnce(&mut PixmapMut<'_>, Transform, Option<&Mask>),
    ) {
        self.draw_part(bounds, &bounds, paint);
    }

    /// [`Rasterizer::draw`] of the part `bounds` of a drawing in `whole`:
    /// `paint` gets the mask if the clip cuts the whole drawing (tiny-skia
    /// gives a fill with a mask other pixels at anti-aliased edges, by one
    /// level, also where the mask is 255).
    fn draw_part(
        &mut self,
        bounds: Rect,
        whole: &Rect,
        paint: impl FnOnce(&mut PixmapMut<'_>, Transform, Option<&Mask>),
    ) {
        let Some(surface) = self.surface_rect() else {
            return;
        };
        let clip = self.clips.last().copied();
        let shown = self
            .visible_in(surface)
            .and_then(|v| v.intersection(&bounds));
        let in_region = |v: &Rect| {
            self.region
                .as_ref()
                .is_none_or(|r| r.touches(&v.outset(REGION_SLACK)))
        };
        if !shown.as_ref().is_some_and(in_region) {
            return;
        }
        let needs_mask = clip.is_some_and(|c| !c.contains_rect(whole, 0.0));
        if needs_mask && self.mask.is_none() {
            // Only the rows of the parts matter in a raster of parts.
            let rows = self.region.as_ref();
            let rows = rows.map(|r| r.bounds().outset(REGION_SLACK));
            let spare = &mut self.budget.spare;
            self.mask = clip.and_then(|c| spare.clip_mask(c, surface, rows));
            if self.mask.is_none() {
                return;
            }
        }
        let transform = Transform::from_translate(-surface.x, -surface.y);
        // Anti-aliasing can reach over the edges of `bounds`.
        let area = shown.unwrap_or_default().outset(REGION_SLACK);
        let mask = self.mask.as_ref().filter(|_| needs_mask);
        let mask = mask.map(ClipMask::mask);
        match self.layers.iter_mut().rev().find(|l| !l.direct) {
            None => {
                let paint = |pixmap: &mut PixmapMut<'_>| paint(pixmap, transform, mask);
                if !self.target.paint(area, paint) {
                    self.budget.give_up();
                }
            }
            Some(layer) => {
                if let Some(mut pixmap) = layer.surface(area, &mut self.budget.spare) {
                    paint(&mut pixmap, transform, mask);
                }
            }
        }
    }

    /// `area` (whole target device px) limited to the region of a raster
    /// of parts, for drawing whose pixels do not depend on its extent (a
    /// rectangle of whole pixels without anti-aliasing): the pieces inside
    /// the parts, which do not overlap; `area` itself without a region.
    fn pieces(&self, area: Rect) -> Vec<Rect> {
        match &self.region {
            None => vec![area],
            Some(region) => region.pieces(area),
        }
    }

    /// `area` (target device px) inside the bounding box of the region of a
    /// raster of parts (glyphs: each pixel is blended once); `None` if
    /// nothing is left.
    fn limit(&self, area: Rect) -> Option<Rect> {
        match &self.region {
            None => Some(area),
            Some(region) => region.bounds().intersection(&area),
        }
    }

    /// Ends the use of the mask of the open clip.
    fn drop_mask(&mut self) {
        if let Some(mask) = self.mask.take() {
            self.budget.spare.keep_mask(mask);
        }
    }

    /// Starts a clip to `rect` (list coordinates), inside the open clip.
    fn push_rect_clip(&mut self, rect: Rect) {
        let device = snap(self.to_device(rect));
        let clip = match self.clips.last() {
            Some(c) => c.intersection(&device).unwrap_or_default(),
            None => device,
        };
        self.clips.push(clip);
        self.drop_mask();
    }

    // ----- Opacity and mask groups -----

    /// Starts an opacity, mask or clip group.
    fn push_layer(&mut self, new: NewLayer) {
        let NewLayer {
            opacity,
            bounds,
            fixed_bounds: fixed,
            kind,
            escapes_clips,
        } = new;
        self.drop_mask();
        let visible = if escapes_clips {
            self.fixed_area()
        } else {
            self.visible_area()
        };
        // The group's content, and its content fixed to the viewport where
        // it is at the viewport scroll offset (not moved by the enclosing
        // translations). Empty areas do not count.
        let non_empty = |r: &Rect| r.width > 0.0 && r.height > 0.0;
        let mut device = Some(bounds).filter(non_empty).map(|b| self.to_device(b));
        if let Some(fixed) = fixed.filter(non_empty) {
            let saved = std::mem::take(&mut self.translation);
            let at = self.to_device(fixed.translate(self.fixed_origin));
            self.translation = saved;
            device = Some(device.map_or(at, |d| d.union(&at)));
        }
        let area = visible
            .zip(device)
            .and_then(|(v, d)| snap_out(d).intersection(&v));
        // In a raster of parts, the layer matters only if it touches one.
        let area = area.filter(|a| {
            let region = self.region.as_ref();
            region.is_none_or(|r| r.touches(&a.outset(REGION_SLACK)))
        });
        // A mask group starts only if its work fits into the budget.
        let work = match (&kind, area) {
            (LayerKind::Mask(layers), Some(a)) => self.mask_work(a, layers),
            _ => 0,
        };
        let is_mask = matches!(kind, LayerKind::Mask(_));
        let area = area.filter(|_| !is_mask || self.mask_work_fits(work));
        let plain = matches!(kind, LayerKind::Opacity | LayerKind::Blend(_));
        let fallback = matches!(&kind, LayerKind::SvgClip(c) if c.rect_fallback);
        let layer = match area {
            Some(a) if opacity > 0.0 => {
                let pixels = self.layer_surface(a.width as u32, a.height as u32);
                if pixels.is_some() {
                    self.add_mask_work(work);
                }
                // A rounded overflow clip without a layer draws its content
                // directly, clipped to the rectangle.
                let rect_clip = pixels.is_none() && fallback;
                if rect_clip {
                    self.push_rect_clip(bounds);
                }
                Layer {
                    direct: pixels.is_none() && (plain || rect_clip),
                    pixels,
                    origin: (a.x as i32, a.y as i32),
                    opacity,
                    kind,
                    rect_clip,
                }
            }
            _ => Layer::new(None, false, (0, 0), opacity, kind),
        };
        self.layers.push(layer);
    }

    fn pop_layer(&mut self, images: &dyn ImageSource, fonts: &mut dyn Glyphs) {
        self.drop_mask();
        let Some(mut layer) = self.layers.pop() else {
            return;
        };
        if let LayerKind::Filter(_) = layer.kind {
            let LayerKind::Filter(filter) = std::mem::replace(&mut layer.kind, LayerKind::Opacity)
            else {
                return;
            };
            self.pop_filter(layer, *filter, images.raster_cache());
            return;
        }
        let Some(pixels) = layer.pixels else {
            if layer.rect_clip {
                self.clips.pop();
                self.drop_mask();
            }
            return;
        };
        // The budget gets the layer's pixels back after its pixels are
        // final (a clip can crop the layer to a region).
        let layer_pixels = pixels.count();
        let origin = layer.origin;
        // Nothing drew into the layer (it shows an empty part of its box, or
        // the culling of a raster of parts skipped all its items): it is
        // transparent, and compositing it changes no pixel.
        let Some((mut pixmap, drawn)) = pixels.into_drawn(origin) else {
            self.release_pixels(layer_pixels);
            if self.region.is_some() {
                cull::count_layer_skipped();
            }
            return;
        };
        let visible = match &layer.kind {
            LayerKind::Opacity | LayerKind::Blend(_) | LayerKind::Filter(_) => true,
            LayerKind::Mask(layers) => {
                self.apply_mask(&mut pixmap, layer.origin, layers, images, fonts)
            }
            LayerKind::SvgClip(c) => {
                match self.apply_svg_clip(
                    (&mut pixmap, drawn),
                    origin,
                    &c.clip,
                    &c.transform,
                    images,
                ) {
                    ClipResult::Applied => true,
                    ClipResult::Hidden => false,
                    // The content stays inside the layer, which is the
                    // rectangle of the clip: only the corners stay square.
                    ClipResult::OverBudget => c.rect_fallback,
                }
            }
        };
        self.release_pixels(layer_pixels);
        if !visible || self.surface_rect().is_none() {
            return;
        }
        let plain = !matches!(layer.kind, LayerKind::Blend(_));
        if plain && !(solid::general_only() && layer.opacity < 1.0) {
            self.blend_layer(&pixmap, origin, layer.opacity, &[drawn]);
            self.budget.spare.keep_layer(pixmap, origin, drawn);
            return;
        }
        let Some((pixmap, origin)) = self.crop(pixmap, origin) else {
            return;
        };
        let blend_mode = match layer.kind {
            LayerKind::Blend(mode) => blend_mode(mode),
            _ => tiny_skia::BlendMode::SourceOver,
        };
        if matches!(layer.kind, LayerKind::Blend(_))
            && self.blend_through_clip_layers(&pixmap, origin, (layer.opacity, blend_mode))
        {
            return;
        }
        let paint = PixmapPaint {
            opacity: layer.opacity,
            blend_mode,
            ..PixmapPaint::default()
        };
        let area = layer_rect(&pixmap, origin);
        if let Some((mut surface, place)) = self.surface_mut(area) {
            let (x, y) = (origin.0 - place.x as i32, origin.1 - place.y as i32);
            surface.draw_pixmap(x, y, pixmap.as_ref(), &paint, Transform::identity(), None);
        }
    }

    /// Draws a layer `pixmap` at `origin` (target device px) over the
    /// surface with source-over and the opacity `opacity`: the pixels inside
    /// `areas` (whole device px that do not overlap), in a raster of parts
    /// only those inside the parts.
    fn blend_layer(&mut self, pixmap: &Pixmap, origin: (i32, i32), opacity: f32, areas: &[Rect]) {
        let pieces: Vec<Rect> = areas.iter().flat_map(|a| self.pieces(*a)).collect();
        let Some(area) = pieces.iter().copied().reduce(|a, b| a.union(&b)) else {
            return;
        };
        let Some((mut surface, place)) = self.surface_mut(area) else {
            return;
        };
        let (left, top) = (place.x as i32, place.y as i32);
        let at = (origin.0 - left, origin.1 - top);
        for r in pieces {
            let limit = (
                r.x as i32 - left,
                r.y as i32 - top,
                r.right() as i32 - left,
                r.bottom() as i32 - top,
            );
            if opacity < 1.0 {
                composite::blend_over_faded(&mut surface, at, pixmap, Some(limit), opacity);
            } else {
                composite::blend_over(&mut surface, at, pixmap, Some(limit));
            }
        }
    }

    /// The part of a layer at `origin` (target device px) inside the region
    /// of a raster of parts, with its origin: compositing is the same for
    /// each pixel. `None` if no part is inside.
    fn crop(&self, pixmap: Pixmap, origin: (i32, i32)) -> Option<(Pixmap, (i32, i32))> {
        let Some(region) = &self.region else {
            return Some((pixmap, origin));
        };
        let rect = layer_rect(&pixmap, origin);
        if !region.touches(&rect) {
            return None;
        }
        let part = region.bounds().intersection(&rect)?;
        if part == rect {
            return Some((pixmap, origin));
        }
        let within = tiny_skia::IntRect::from_xywh(
            part.x as i32 - origin.0,
            part.y as i32 - origin.1,
            part.width as u32,
            part.height as u32,
        )?;
        Some((pixmap.clone_rect(within)?, (part.x as i32, part.y as i32)))
    }

    /// A new transparent pixmap for a layer, if it fits into the budget of
    /// layer pixels.
    fn layer_pixmap(&mut self, width: u32, height: u32) -> Option<Pixmap> {
        self.layer_surface(width, height)
            .and_then(LayerSurface::into_pixmap)
    }

    /// The pixels of a new layer, if they fit into the budget of layer
    /// pixels: the first drawing makes them.
    fn layer_surface(&mut self, width: u32, height: u32) -> Option<LayerSurface> {
        if !self.layer_fits(width, height) {
            return None;
        }
        let surface = LayerSurface::new(width, height)?;
        self.add_layer_pixels(u64::from(width) * u64::from(height));
        Some(surface)
    }

    /// True if a layer fits into the budget of layer pixels; notes one that
    /// does not.
    fn layer_fits(&mut self, width: u32, height: u32) -> bool {
        let pixels = u64::from(width) * u64::from(height);
        let fits = self.budget.layer_pixels + pixels <= self.budget.max_layer_pixels;
        self.budget.skipped.layers |= !fits;
        fits
    }

    /// Counts a layer that lives for a moment and is not made as such. False
    /// if it does not fit into the budget of layer pixels.
    fn charge_layer(&mut self, width: u32, height: u32) -> bool {
        let fits = self.layer_fits(width, height);
        if fits {
            let pixels = u64::from(width) * u64::from(height);
            self.add_layer_pixels(pixels);
            self.release_pixels(pixels);
        }
        fits
    }

    /// Adds `pixels` to the open layer pixels of the budget.
    fn add_layer_pixels(&mut self, pixels: u64) {
        self.budget.open_pixels(pixels);
    }

    /// Returns the pixels of a layer's pixmap to the budget.
    fn release(&mut self, pixmap: &Pixmap) {
        self.release_pixels(u64::from(pixmap.width()) * u64::from(pixmap.height()));
    }

    /// Returns `pixels` of a layer to the budget.
    fn release_pixels(&mut self, pixels: u64) {
        self.budget.close_pixels(pixels);
    }

    // ----- Rectangles and borders -----

    fn fill_rect(&mut self, rect: Rect, radii: &Radii, color: Rgba) {
        if color.is_transparent() {
            return;
        }
        let device = self.to_device(rect);
        if has_rounded_corner(radii) {
            // Like Chromium, the box is snapped to device pixels also with
            // rounded corners; only the corners are anti-aliased.
            let device = snap(device);
            let radii = scale_radii(radii, self.params.scale);
            self.fill_rounded(device, &radii, color);
        } else {
            self.fill_pixels(snap(device), color);
        }
    }

    // ----- Text -----

    fn text(
        &mut self,
        origin: Point,
        font: swb_text::FontId,
        size: f32,
        glyphs: &[swb_layout::PositionedGlyph],
        (color, stroke): (Rgba, Option<f32>),
        fonts: &mut dyn Glyphs,
    ) {
        if color.is_transparent() {
            return;
        }
        let Some(visible) = self.visible_area().and_then(|v| self.limit(v)) else {
            return;
        };
        let scale = self.params.scale;
        let device_size = size * scale;
        // The work bound of a stroke.
        let stroke = match stroke {
            Some(width) => match used_stroke_width(size, width) {
                Some(used) => Some(used),
                None => return,
            },
            None => None,
        };
        let start = self.to_device_point(origin);
        // Halves round up, also above the target: a baseline moved by whole
        // px rounds to the row moved by them (ADR 0075).
        let baseline_y = round_half_up(start.y);
        // The masks first: the glyphs say what part of a layer they cover,
        // and the threads of a raster share the fonts.
        let mut drawn = std::mem::take(&mut self.glyphs);
        let in_layer = !self.layers.is_empty();
        let mut covered: Option<Rect> = None;
        fonts.with(&mut |fonts| {
            for g in glyphs {
                let x = start.x + g.x * scale;
                let y = baseline_y + (g.y * scale).round();
                // Skip glyphs that cannot reach the visible area (the same
                // margins as `DisplayItem::bounds`) before rasterizing them.
                if x - device_size > visible.right()
                    || x + 4.0 * device_size < visible.x
                    || y - 3.0 * device_size > visible.bottom()
                    || y + 2.0 * device_size < visible.y
                {
                    continue;
                }
                let (pixel_x, subpixel) = subpixel_position(x);
                let mask = match stroke {
                    None => fonts.glyph_mask(font, g.id, device_size, subpixel),
                    Some(width) => {
                        fonts.glyph_stroke_mask(font, g.id, device_size, subpixel, width * scale)
                    }
                };
                let Some(mask) = mask else {
                    continue;
                };
                let left = (pixel_x as i64).saturating_add(i64::from(mask.left));
                let top = (y as i64).saturating_add(i64::from(mask.top));
                if in_layer {
                    let area = Rect::new(
                        left as f32,
                        top as f32,
                        mask.width as f32,
                        mask.height as f32,
                    );
                    covered = Some(covered.map_or(area, |c| c.union(&area)));
                }
                drawn.push((mask, (left, top)));
            }
        });
        let area = match covered {
            Some(c) => c.intersection(&visible),
            None => (!drawn.is_empty()).then_some(visible),
        };
        let pixmap = area.and_then(|area| self.surface_mut(area));
        let Some((mut pixmap, place)) = pixmap else {
            drawn.clear();
            self.glyphs = drawn;
            return;
        };
        let clip = visible.translate(Point::new(-place.x, -place.y));
        for (mask, (left, top)) in drawn.drain(..) {
            let at = (left - place.x as i64, top - place.y as i64);
            let alpha = AlphaMask {
                data: &mask.data,
                width: mask.width,
                height: mask.height,
            };
            blit_mask(&mut pixmap, &alpha, at, color, clip);
        }
        self.glyphs = drawn;
    }

    // ----- Images and gradients -----

    /// Draws a raster image, or a vector image rendered for the device
    /// pixel size of `tile`. `rounds_size`: the rectangle snaps by rounding
    /// its origin and size ([`ImageSource::rounds_size`]).
    fn decoded_image(
        &mut self,
        image: &DecodedImage,
        cache: Option<&VectorCache>,
        (area, tile, clip): (Rect, Rect, Rect),
        rounds_size: bool,
    ) {
        let svg = match image.kind() {
            ImageKind::Raster(pixmap) => {
                return self.image(
                    pixmap,
                    Some(image.reductions()),
                    (area, tile, clip),
                    rounds_size,
                );
            }
            ImageKind::Vector(svg) => svg,
        };
        let Some(size) = vector_render_size(self.to_device(tile)) else {
            return;
        };
        let concrete = (tile.width, tile.height);
        let pixmap = match cache {
            Some(cache) => cache.get(svg, size, concrete, self.vectors),
            None if self.vectors.take(svg.render_work(size, concrete)) => {
                svg.render(size, concrete).map(Arc::new)
            }
            None => None,
        };
        if let Some(pixmap) = pixmap {
            self.image(&pixmap, None, (area, tile, clip), false);
        }
    }

    /// Draws `pixmap` as `tile` inside `area` and `clip`. With `levels`, a
    /// large reduction is drawn from a reduced level (see [`crate::reduce`]).
    /// With `rounds_size` a single image snaps to the pixels by rounding the
    /// origin and the size of its rectangle (a video frame, see
    /// [`ImageSource::rounds_size`]), and its area is that rectangle inside
    /// the snapped clip.
    fn image(
        &mut self,
        pixmap: &Pixmap,
        levels: Option<&Reductions>,
        (area, tile, clip): (Rect, Rect, Rect),
        rounds_size: bool,
    ) {
        if tile.width <= 0.0 || tile.height <= 0.0 {
            return;
        }
        let Some(area) = area.intersection(&clip) else {
            return;
        };
        let tiled = is_tiled(area, tile);
        let device_tile = self.to_device(tile);
        // Chromium draws a single image into its pixel-snapped rectangle.
        let (tile, area) = if tiled {
            (device_tile, snap(self.to_device(area)))
        } else if rounds_size {
            let tile = snap_by_size(device_tile);
            let area = tile.intersection(&snap(self.to_device(clip)));
            let Some(area) = area else {
                return;
            };
            (tile, area)
        } else {
            (snap(device_tile), snap(self.to_device(area)))
        };
        // A large image is drawn in bands, without a mask where the clip is a
        // rectangle of whole pixels (a mask of 0 and 255).
        let in_bands = !tiled && parallel::in_bands(tile.width, tile.height);
        let area = match self.clips.last() {
            Some(clip) if in_bands && is_whole(*clip) => {
                let Some(area) = area.intersection(clip) else {
                    return;
                };
                area
            }
            _ => area,
        };
        let pieces = self.pieces(area);
        if pieces.is_empty() {
            return;
        }
        // A large reduction is drawn from an averaged level: bilinear
        // sampling of the original skips most source pixels and aliases
        // (thin lines drop out).
        // Nearest-pixel scaling (`image-rendering: pixelated`) samples the
        // original.
        let levels = levels.filter(|_| !self.nearest_images);
        let reduced = levels.and_then(|levels| {
            levels.level(
                pixmap,
                tile.width / pixmap.width() as f32,
                tile.height / pixmap.height() as f32,
                &mut self.vectors.reduce,
            )
        });
        let pixmap = reduced.as_deref().unwrap_or(pixmap);
        let sx = tile.width / pixmap.width() as f32;
        let sy = tile.height / pixmap.height() as f32;
        let quality = image_fast::quality(self.nearest_images, sx, sy);
        // A single image clamps at its edges; repeating one would blend
        // the opposite edge into the border pixels.
        let spread = if tiled {
            SpreadMode::Repeat
        } else {
            SpreadMode::Pad
        };
        // A video frame (`rounds_size`) is opaque (the pipeline converts it to RGBA with alpha
        // 255): Source gives the pixels of SourceOver (within 1 level per channel at an
        // anti-aliased edge of a fractional rectangle) and skips the read of the destination.
        // Under a clip mask (an open `PushClip` that cuts the piece) Source would write
        // transparent pixels where the coverage is below 1, so the draw uses SourceOver there.
        let (blend_mode, opacity) = self.image_blend.unwrap_or(if rounds_size {
            (tiny_skia::BlendMode::Source, 1.0)
        } else {
            (tiny_skia::BlendMode::SourceOver, 1.0)
        });
        // Nearest-pixel scaling samples the source under the center of each
        // device pixel; a center exactly on the edge between two source
        // pixels takes the upper-left one in Chromium (measured: scale 2.5,
        // device pixel 2 shows source pixel 0, case `canvas-css-fit-1280x800`),
        // so the samples move by 1/1024 of a source pixel to the upper left.
        let (nudge_x, nudge_y) = if self.nearest_images {
            (sx / 1024.0, sy / 1024.0)
        } else {
            (0.0, 0.0)
        };
        let paint = Paint {
            shader: Pattern::new(
                pixmap.as_ref(),
                spread,
                quality,
                opacity,
                Transform::from_row(sx, 0.0, 0.0, sy, tile.x + nudge_x, tile.y + nudge_y),
            ),
            blend_mode,
            anti_alias: false,
            ..Paint::default()
        };
        // A single image with opacity 1 that is drawn over the surface, or
        // instead of its pixels (`rounds_size`), can take a fast path with
        // the same bytes.
        let over_surface = match blend_mode {
            tiny_skia::BlendMode::SourceOver => Some(true),
            tiny_skia::BlendMode::Source => Some(false),
            _ => None,
        };
        let plain = over_surface.filter(|_| !tiled && opacity == 1.0);
        let fast = plain.and_then(|over| FastImage::choose(over, tile, quality, (sx, sy)));
        for piece in pieces {
            if let Some(fast) = fast
                && self.draw_fast(piece, pixmap, tile, fast)
            {
                continue;
            }
            self.image_piece(piece, &paint, in_bands);
        }
    }

    /// Draws `piece` of an image with `paint`: the general path.
    fn image_piece(&mut self, piece: Rect, paint: &Paint<'_>, in_bands: bool) {
        let Some(r) = skia_rect(piece) else {
            return;
        };
        self.draw(piece, |p, t, m| {
            if in_bands && m.is_none() {
                parallel::fill_in_bands(p, r, paint, t);
            } else if m.is_some() && paint.blend_mode == tiny_skia::BlendMode::Source {
                let mut over = paint.clone();
                over.blend_mode = tiny_skia::BlendMode::SourceOver;
                p.fill_rect(r, &over, t, m);
            } else {
                p.fill_rect(r, paint, t, m);
            }
        });
    }
}

/// True if the edges of `r` lie between pixels.
fn is_whole(r: Rect) -> bool {
    [r.x, r.y, r.right(), r.bottom()]
        .iter()
        .all(|v| v.fract() == 0.0)
}

/// The rectangle of a layer `pixmap` at `origin`.
fn layer_rect(pixmap: &Pixmap, origin: (i32, i32)) -> Rect {
    Rect::new(
        origin.0 as f32,
        origin.1 as f32,
        pixmap.width() as f32,
        pixmap.height() as f32,
    )
}

/// A rendered mask layer.
enum LayerPixels {
    /// Transparent black everywhere.
    Transparent,
    /// The rendered layer.
    Pixels(Pixmap),
    /// Not rendered: the temporary layer did not fit into the layer
    /// budget.
    OverBudget,
}

#[cfg(test)]
mod tests;
