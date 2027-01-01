//! The entry points of the rasterizer: a whole target, a tall target in
//! strips, and parts of a target (a region), and the rasterization of one
//! strip with its own budgets.

use swb_layout::{Point, Rect, StickyCache};
use swb_style::Rgba;
use swb_text::FontContext;
use tiny_skia::Pixmap;

use super::bands::{area_of, is_short, rasterize_on_threads};
use super::gain::{Area, MIN_PIXELS};
use super::region::Region;
use super::target::Target;
use super::{
    Budget, FrameNesting, Glyphs, ImageSource, PixelRect, REGION_SLACK, RasterParams, RasterReport,
    Rasterizer, Skipped, to_skia_color,
};
use crate::display_list::DisplayList;
use crate::group_bounds::transform_ends;
use crate::svg::FrameBudget;

/// Rasterizes a display list into `target`. The target is not cleared.
///
/// New renderings of SVG images share one work budget per call. When it is
/// used up, later SVG images are drawn from a cached rendering of another
/// size, or not at all; a later call (a repaint) renders them if its budget
/// allows. Normal pages stay far below the budget. The layers of nested
/// opacity, mask, transform and clip groups share a memory budget
/// ([`MAX_GROUP_LAYER_PIXELS`]); masks ([`MAX_MASK_PIXELS`]), transform
/// layers ([`MAX_TRANSFORM_PIXELS`]) and the paths and clip paths of inline
/// SVG ([`path::MAX_PATH_WORK`]) have work budgets.
pub fn rasterize(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    let rows = target.height();
    rasterize_in_strips(list, target, params, rows, fonts, images)
}

/// Fills `target` with `color` and draws `list` over it as [`rasterize`]
/// does. On several threads, this saves a pass over the pixels.
pub fn rasterize_over(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    color: Rgba,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    let (rows, color) = (target.height(), Some(color));
    #[cfg(test)]
    return super::tests::on_threads::check(
        (list, true),
        target,
        fonts,
        images,
        |target, fonts| all_strips(list, target, params, (rows, color), fonts, images),
    );
    #[cfg(not(test))]
    all_strips(list, target, params, (rows, color), fonts, images)
}

/// [`rasterize`] in strips of at most `strip_rows` device rows (at least
/// 1), as if each strip were a viewport of its own: the budgets of group
/// layers, masks, transform layers and paths apply to each strip, and
/// opacity and mask layers are at most a strip high. Fixed and sticky boxes
/// are placed for `params.scroll` in every strip. The strips have equal
/// heights (the last one can be lower, by fewer rows than there are
/// strips), and all get the budgets of that height. Each strip is drawn in
/// place in the target's rows. The SVG rendering budget is shared by all
/// strips. Device coordinates are computed as in one pass and then
/// shifted by the strip's row, so rounding is the same; results can still
/// differ by a few levels in single pixels: anti-aliased edges of paths
/// that cross a strip boundary (tiny-skia clips them to the strip), and
/// filtered images and gradients (positions in the image or along the
/// gradient are computed relative to the strip).
pub fn rasterize_in_strips(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    strip_rows: u32,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    #[cfg(test)]
    return super::tests::on_threads::check(
        (list, true),
        target,
        fonts,
        images,
        |target, fonts| all_strips(list, target, params, (strip_rows, None), fonts, images),
    );
    #[cfg(not(test))]
    all_strips(list, target, params, (strip_rows, None), fonts, images)
}

/// [`rasterize_in_strips`], over `background` or over the target's pixels.
fn all_strips(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    (strip_rows, background): (u32, Option<Rgba>),
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    let mut vectors = FrameBudget::new();
    let (width, height) = (target.width(), target.height());
    let rows = equal_strip_rows(height, strip_rows);
    let row_bytes = width as usize * 4;
    let mut skipped = Skipped::default();
    let ends = transform_ends(&list.items);
    for (k, data) in target
        .data_mut()
        .chunks_mut(rows as usize * row_bytes)
        .enumerate()
    {
        let mut strip = Strip {
            height: data_rows(data.len(), row_bytes),
            data,
            width,
            top: k as u32 * rows,
            budget_rows: rows,
        };
        let on_threads = rasterize_on_threads(
            list,
            &ends,
            &mut strip,
            params,
            None,
            background,
            &mut vectors,
            fonts,
            images,
        );
        let s = on_threads.unwrap_or_else(|| {
            if let Some(color) = background {
                let whole = PixelRect::from_edges(0, 0, width, strip.height);
                fill_rows(strip.data, width, whole, pixel_of(color));
            }
            let size = (width, strip.height);
            let whole = Rect::new(0.0, 0.0, width as f32, strip.height as f32);
            let area = area_of(&[whole], params, strip.top);
            let budget = Budget::for_strip(width, rows);
            timed((list, images), &area, || {
                rasterize_strip(
                    list,
                    &ends,
                    (Target::whole(strip.data, size), strip.top),
                    params,
                    None,
                    budget,
                    &mut vectors,
                    fonts,
                    images,
                )
            })
        });
        skipped.merge(s);
    }
    finish_report(&vectors, skipped)
}

/// Runs `raster`, a raster of `area` on one thread, and notes its time in the
/// document's cache: the next raster starts threads if its cost pays for
/// them.
fn timed(
    (list, images): (&DisplayList, &dyn ImageSource),
    area: &Area,
    raster: impl FnOnce() -> Budget,
) -> Skipped {
    let started = std::time::Instant::now();
    let budget = raster();
    // A short list or a small part says nothing about the page.
    let tells = area.pixels >= MIN_PIXELS && !is_short(list);
    if let Some(cache) = images.raster_cache().filter(|_| tells) {
        let ns = started.elapsed().as_nanos() as f64;
        cache.costs().note_one(area, ns, budget.repeated);
        cache.drop_unused_scratch(1);
    }
    budget.skipped
}

/// Logs what the budgets left out, and makes the report.
fn finish_report(vectors: &FrameBudget, skipped: Skipped) -> RasterReport {
    if vectors.skipped() {
        log::warn!(
            "SVG images: the rendering budget of this frame ran out; some images \
             use a rendering of another size or are not drawn"
        );
    }
    if vectors.reduce.skipped() {
        log::warn!(
            "images: the work budget for reduced copies ran out in this frame; some images \
             are drawn from a larger level (coarser), a later repaint continues"
        );
    }
    skipped.warn();
    RasterReport {
        incomplete: vectors.skipped() || vectors.reduce.skipped() || skipped.any(),
    }
}

/// Rasterizes the parts `rects` of `target` (device px; clamped to the
/// target) and leaves its other pixels as they are (ADR 0044 section 18).
/// Each part is filled with `background` first (`None`: the part keeps the
/// target's pixels below the list, for lists drawn over the page) and
/// drawn as a full [`rasterize`] of the target draws it: the pixels inside
/// the parts equal those of a full raster bit for bit, if the target's
/// pixels there were those of the full raster below the list.
///
/// How: overlapping parts become their bounding box, and all parts are
/// drawn in one pass into a scratch pixmap of the target's size, so that
/// every pixmap that the rasterizer uses (the target, the layers of groups)
/// has the size and position that it has in a full raster; only the items
/// are culled to the parts, and the drawing whose pixels do not depend on
/// its extent (rectangles, images, gradients, glyphs, the composite of
/// layers) is limited to them. Anti-aliased paths, clip paths, masks and
/// the layers of transforms are drawn as in a full raster, so their pixels
/// do not depend on the parts. A filter draws its content in the parts
/// grown by what the filter reads. The pass gets the budgets of the whole
/// target, so it draws everything a full raster draws (it draws fewer
/// items). A caller must make each part that touches the box of a
/// `backdrop-filter` hold all of it (`crate::damage`): the filter reads the
/// whole box.
pub fn rasterize_region(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    rects: &[PixelRect],
    background: Option<Rgba>,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    #[cfg(test)]
    return super::tests::on_threads::check(
        (list, false),
        target,
        fonts,
        images,
        |target, fonts| region(list, target, params, rects, background, fonts, images),
    );
    #[cfg(not(test))]
    region(list, target, params, rects, background, fonts, images)
}

/// [`rasterize_region`].
fn region(
    list: &DisplayList,
    target: &mut Pixmap,
    params: RasterParams,
    rects: &[PixelRect],
    background: Option<Rgba>,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> RasterReport {
    let (width, height) = (target.width(), target.height());
    let parts: Vec<PixelRect> = rects
        .iter()
        .map(|r| r.clamp_to(width, height))
        .filter(|r| !r.is_empty())
        .collect();
    if parts.is_empty() {
        return RasterReport::default();
    }
    // One pass for all parts, so that the work of a drawing that does not
    // depend on the parts (a layer's clip path, a filter) is done once. The
    // parts are made disjoint, so that each pixel is drawn once.
    let Some(region) = Region::new(parts.iter().map(|p| p.to_rect()).collect()) else {
        return RasterReport::default();
    };
    let mut vectors = FrameBudget::new();
    let ends = transform_ends(&list.items);
    let mut strip = Strip {
        data: target.data_mut(),
        width,
        height,
        top: 0,
        budget_rows: height,
    };
    let on_threads = rasterize_on_threads(
        list,
        &ends,
        &mut strip,
        params,
        Some(&region),
        background,
        &mut vectors,
        fonts,
        images,
    );
    if let Some(skipped) = on_threads {
        return finish_report(&vectors, skipped);
    }
    // The pixmap of the last raster of parts, if it has this size: its
    // pixels outside the parts do not matter.
    let cache = images.raster_cache();
    let kept = cache.and_then(|c| c.kept_scratch(0, (width, height)));
    let scratch = kept.or_else(|| Pixmap::new(width, height));
    let Some(mut scratch) = scratch else {
        return RasterReport { incomplete: true };
    };
    let parts: Vec<PixelRect> = region
        .pieces(region.bounds())
        .into_iter()
        .map(pixel_part)
        .collect();
    for &part in &parts {
        match background {
            Some(color) => fill_rows(scratch.data_mut(), width, part, pixel_of(color)),
            None => copy_rows((target.data(), 0), (scratch.data_mut(), 0), width, part),
        }
    }
    let area = area_of(&region.pieces(region.bounds()), params, 0);
    let skipped = timed((list, images), &area, || {
        rasterize_strip(
            list,
            &ends,
            (Target::whole(scratch.data_mut(), (width, height)), 0),
            params,
            Some(region),
            Budget::for_strip(width, height),
            &mut vectors,
            fonts,
            images,
        )
    });
    for &part in &parts {
        copy_rows((scratch.data(), 0), (target.data_mut(), 0), width, part);
    }
    if let Some(cache) = cache {
        cache.put_scratch(0, scratch);
    }
    finish_report(&vectors, skipped)
}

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

/// The height of equal strips for a target of `height` rows and strips of
/// at most `max_rows` rows: `height` split into the fewest strips, as
/// equal as possible (the last one can be lower).
pub(super) fn equal_strip_rows(height: u32, max_rows: u32) -> u32 {
    let height = height.max(1);
    let count = height.div_ceil(max_rows.clamp(1, height));
    height.div_ceil(count)
}

/// The number of rows in `bytes` bytes of rows of `row_bytes` bytes.
fn data_rows(bytes: usize, row_bytes: usize) -> u32 {
    u32::try_from(bytes / row_bytes.max(1)).unwrap_or(u32::MAX)
}

/// One strip of the target: its rows, in place.
pub(super) struct Strip<'a> {
    /// The strip's pixels (premultiplied RGBA, rows of `width` pixels).
    pub(super) data: &'a mut [u8],
    pub(super) width: u32,
    pub(super) height: u32,
    /// The strip's first row in the target.
    pub(super) top: u32,
    /// The rows of a strip for the budgets (all strips of a target get the
    /// same budgets).
    pub(super) budget_rows: u32,
}

/// Rasterizes one strip of the target, which starts at the row `top` of it,
/// inside `budget`, and returns what is left of it. `ends` comes from [`transform_ends`].
/// With `region` (device px of the strip), only the pixels there matter
/// (see [`rasterize_region`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_strip(
    list: &DisplayList,
    ends: &[usize],
    (target, top): (Target<'_>, u32),
    params: RasterParams,
    region: Option<Region>,
    budget: Budget,
    vectors: &mut FrameBudget,
    fonts: &mut dyn Glyphs,
    images: &dyn ImageSource,
) -> Budget {
    // The strip (or the region) in CSS px, 1 device px larger on every
    // side: snapping can move a thin rectangle into the next row.
    let s = params.scale;
    let size = target.rect();
    let viewport = match region.as_ref().map(Region::bounds) {
        None => Rect::new(
            params.scroll.x - 1.0 / s,
            params.scroll.y + (top as f32 - 1.0) / s,
            (size.width + 2.0) / s,
            (size.height + 2.0) / s,
        ),
        // A region culls with more slack (see `REGION_SLACK`).
        Some(area) => {
            let m = REGION_SLACK + 1.0;
            Rect::new(
                params.scroll.x + (area.x - m) / s,
                params.scroll.y + (top as f32 + area.y - m) / s,
                (area.width + 2.0 * m) / s,
                (area.height + 2.0 * m) / s,
            )
        }
    };
    let mut r = Rasterizer {
        target,
        offset_y: top as f32,
        params,
        whole_scroll: params.whole_device_scroll(),
        layers: Vec::new(),
        budget,
        clips: Vec::new(),
        mask: None,
        vectors,
        translation: Point::default(),
        visible: viewport,
        region,
        viewport_scroll: params.viewport_scroll,
        fixed_origin: params.viewport_scroll,
        viewport_clip: None,
        depth: 0,
        frames: FrameNesting::default(),
        sticky: StickyCache::default(),
        image_blend: None,
        nearest_images: false,
        glyphs: Vec::new(),
    };
    let before = r.budget.start_note();
    r.run(&list.items, 0..list.items.len(), ends, fonts, images);
    // Close unbalanced groups.
    while !r.layers.is_empty() {
        r.pop_layer(images, fonts);
    }
    r.budget.end_note(0, before);
    #[cfg(test)]
    if r.budget.shared.is_none() {
        super::bands::CHARGES.with(|c| {
            let (sum, more) = (c.get(), r.budget.charged());
            c.set(std::array::from_fn(|i| sum[i] + more[i]));
        });
    }
    r.budget
}
