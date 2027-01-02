//! A raster on several threads (ADR 0082): the rows of the target are cut
//! into bands, and each band is drawn as a raster of parts (`region.rs`,
//! ADR 0044 section 18) draws its parts: with the coordinates and the clipping
//! of the whole target and the items culled to the band, so that its pixels
//! are those of a raster of the whole target on one thread, bit for bit. A
//! band of a full raster has only its own rows in memory (`target.rs`), and a
//! raster of parts draws them into a pixmap next to the target.
//!
//! - The threads take the bands from a queue, so a thread that starts late
//!   or that gets cheap rows does less or more of them. They start for the
//!   raster and end with it: an idle page has none. A panic of a thread is
//!   the panic of the raster.
//! - A band never cuts the box of a `backdrop-filter`, which reads all of it.
//! - The budgets of a raster bound its whole work, but each band sees only
//!   its own. A band notes what each item charged ([`Ledger`]), and the
//!   result counts only if no band left anything out and the charges of the
//!   whole raster (each item once) fit into the budgets: then one thread
//!   would have drawn everything too. Otherwise the raster is made again on
//!   one thread, and the next ones start there ([`SERIAL_RASTERS`]). The
//!   caches of renderings then are as they were before ([`Attempt`]).
//! - Small and cheap rasters, and those that threads do not make clearly
//!   faster, stay on one thread (`gain.rs`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use swb_layout::Rect;
use swb_style::Rgba;
use swb_text::FontContext;
use tiny_skia::Pixmap;

use super::gain::{self, Area, Repeated};
use super::layers::{Budget, Skipped};
use super::pixels::{copy_rows, fill_rows, pixel_of, pixel_part};
use super::region::Region;
use super::spare::Spare;
use super::strips::{Strip, rasterize_strip};
use super::target::{Canvas, Target};
use super::{ImageSource, RasterCache, RasterParams, parallel};
use crate::damage::{backdrop_boxes, media_keys};
use crate::display_list::{DisplayItem, DisplayList};
use crate::svg::{Attempt, FrameBudget};
use ledger::charges_fit;
#[cfg(test)]
use ledger::{sum, whole_charges};

/// The fewest items of a list that is drawn on several threads: a shorter one
/// (the scroll indicators) costs nothing, and its time says nothing about
/// the next raster of the page.
const MIN_ITEMS: usize = 16;

/// The rasters that start on one thread after one whose budgets ran out on
/// several.
const SERIAL_RASTERS: u32 = 30;

/// The stack of a raster thread: that of the page's thread, because the
/// rasterizer recurses through the groups and frames of a page.
const STACK: usize = 16 << 20;

mod ledger;

pub(super) use ledger::{Ledger, Shared, Totals};

thread_local! {
    /// The number of threads for every raster of this thread, whatever its
    /// size ([`force_raster_threads`]).
    static FORCED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// The rasters of this thread that started again on one thread.
    pub(super) static FALLBACKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// What the rasters of this thread charged.
    pub(super) static CHARGES: std::cell::Cell<Totals> = const { std::cell::Cell::new([0.0; 5]) };
}

/// True if a test forces the threads.
#[cfg(test)]
pub(super) fn is_forced() -> bool {
    forced().is_some()
}

/// Makes every raster of the calling thread use `count` threads (`None`: the
/// usual choice). For tests: the pixels do not depend on it.
#[doc(hidden)]
pub fn force_raster_threads(count: Option<usize>) {
    FORCED.with(|f| f.set(count));
}

/// The number of threads that a test asks for.
fn forced() -> Option<usize> {
    FORCED.with(std::cell::Cell::get)
}

/// True if `list` is too short for several threads.
pub(super) fn is_short(list: &DisplayList) -> bool {
    list.items.len() < MIN_ITEMS
}

/// A band: its region, and the rows that hold it.
struct Band<'a> {
    region: Region,
    top: u32,
    /// The bytes of the rows from `top` on.
    rows: &'a mut [u8],
}

/// What to put back into a band of the target when the raster starts again
/// on one thread.
enum Before {
    /// The caller clears the parts.
    Cleared,
    /// One pixel value for all.
    Uniform([u8; 4]),
    Rows(Vec<u8>),
}

/// The bands that are not drawn yet, for each thread. A thread first takes
/// its own, which are next to each other and in the same place in each frame
/// (only these rows of its scratch pixmap are ever touched), and then the
/// last ones of the thread that has the most.
struct Queue<'q, 'a>(Vec<VecDeque<&'q mut Band<'a>>>);

impl<'q, 'a> Queue<'q, 'a> {
    fn new(bands: impl ExactSizeIterator<Item = &'q mut Band<'a>>, workers: usize) -> Self {
        let count = bands.len();
        let mut all: Vec<_> = (0..workers).map(|_| VecDeque::new()).collect();
        for (i, band) in bands.enumerate() {
            if let Some(own) = all.get_mut(i * workers / count) {
                own.push_back(band);
            }
        }
        Queue(all)
    }

    fn next(&mut self, worker: usize) -> Option<&'q mut Band<'a>> {
        if let Some(band) = self.0.get_mut(worker)?.pop_front() {
            return Some(band);
        }
        self.0.iter_mut().max_by_key(|q| q.len())?.pop_back()
    }
}

/// The result of a band.
struct Drawn {
    skipped: Skipped,
    ledger: Ledger,
    vectors: FrameBudget,
    /// The time, and the work in it that other bands do too.
    time: (f64, Vec<Repeated>),
}

/// What every band draws.
struct Job<'a> {
    list: &'a DisplayList,
    ends: &'a [usize],
    params: RasterParams,
    /// The size of the strip.
    size: (u32, u32),
    /// The strip's first row on the target, and its rows for the budgets.
    top: u32,
    budget_rows: u32,
    background: Option<Rgba>,
    /// True for a raster of parts: the pixels outside them stay.
    in_parts: bool,
    images: &'a (dyn ImageSource + Sync),
    attempt: Arc<Attempt>,
    /// The canvas that the bands of a full raster have in common.
    canvas: Arc<Mutex<Option<Pixmap>>>,
}

/// Draws `strip` (with `region`, only its parts) on several threads. With
/// `background`, the parts are filled with it first, else the list is drawn
/// over the pixels of the strip. `None` if the raster belongs on one thread:
/// it is small, or a budget ran out; the strip is then as it was.
#[allow(clippy::too_many_arguments)] // The arguments of a raster.
pub(super) fn rasterize_on_threads(
    list: &DisplayList,
    ends: &[usize],
    strip: &mut Strip<'_>,
    params: RasterParams,
    region: Option<&Region>,
    background: Option<Rgba>,
    vectors: &mut FrameBudget,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
) -> Option<Skipped> {
    let cache = images.raster_cache();
    let size = (strip.width, strip.height);
    let whole = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    let parts = region.map_or_else(|| vec![whole], |r| r.pieces(whole));
    let area = area_of(&parts, params, strip.top);
    let boxes = || boxes(list, params, strip.top, images);
    let plan = if parallel::is_worker() {
        None
    } else if let Some(threads) = forced() {
        gain::forced_plan(area.bounds, &boxes(), threads)
    } else {
        let expected = cache.filter(|_| !is_short(list))?.costs().expect(&area);
        expected?.plan(&area, &boxes(), |from, to| pixels_between(&parts, from, to))
    };
    let plan = plan?;
    if let Some(cache) = cache {
        cache.costs().note_plan(&area, &plan);
    }
    let shared_images = images.shared()?;
    let job = Job {
        list,
        ends,
        params,
        size,
        top: strip.top,
        budget_rows: strip.budget_rows,
        background,
        in_parts: region.is_some(),
        images: &*shared_images,
        attempt: Arc::default(),
        canvas: Arc::default(),
    };
    if !job.in_parts {
        // The one that a raster of parts on one thread also uses.
        let mut common = job.canvas.lock().unwrap_or_else(PoisonError::into_inner);
        *common = cache.and_then(|c| c.kept_scratch(0, size));
    }
    let started = Instant::now();
    let mut bands = split(strip, &parts, &plan.bands);
    let workers = plan.threads.min(bands.len());
    let results = draw_bands(&job, &mut bands, workers, cache, vectors, fonts);
    let drawn = &results.drawn;
    let ledgers: Vec<&Ledger> = drawn.iter().map(|d| &d.ledger).collect();
    let max = Budget::for_strip(size.0, job.budget_rows).maxima();
    let complete = !results.cancelled
        && drawn.len() == bands.len()
        && !drawn.iter().any(|d| d.skipped.any())
        && charges_fit(&ledgers, max)
        // The last condition: it changes the caches.
        && vectors.absorb(&job.attempt, drawn.iter().map(|d| &d.vectors));
    if complete {
        #[cfg(test)]
        CHARGES.with(|c| c.set(sum(c.get(), whole_charges(&ledgers))));
        if let Some(cache) = cache {
            let wall = started.elapsed().as_nanos() as f64;
            let pixmaps = results.pixmaps;
            let times: Vec<_> = results.drawn.into_iter().map(|d| d.time).collect();
            cache.costs().note_threads(&area, wall, &times);
            cache.drop_unused_scratch(pixmaps);
        }
        return Some(Skipped::default());
    }
    for (top, rows) in results.before {
        if let Some(band) = bands.iter_mut().find(|b| b.top == top) {
            put_back(band.rows, rows);
        }
    }
    #[cfg(test)]
    FALLBACKS.with(|f| f.set(f.get() + 1));
    if let Some(cache) = cache {
        cache.costs().set_serial(SERIAL_RASTERS);
    }
    None
}

/// What a raster of `parts` (px of a strip that starts at the row `top` of
/// the target) draws.
pub(super) fn area_of(parts: &[Rect], params: RasterParams, top: u32) -> Area {
    let bounds = parts.iter().copied().reduce(|a, b| a.union(&b));
    Area {
        pixels: parts.iter().map(|p| (p.width * p.height) as u64).sum(),
        bounds: pixel_part(bounds.unwrap_or_default()),
        first: params.scroll.y * params.scale + top as f32,
    }
}

/// The pixels of `parts` in the rows `from..to`.
fn pixels_between(parts: &[Rect], from: u32, to: u32) -> f64 {
    let rows = |p: &Rect| (p.bottom().min(to as f32) - p.y.max(from as f32)).max(0.0);
    let pixels = |p: &Rect| f64::from(p.width) * f64::from(rows(p));
    parts.iter().map(pixels).sum()
}

/// What the threads of a raster give.
#[derive(Default)]
struct Results {
    /// True if a band stopped them.
    cancelled: bool,
    /// What was in the rows of each band that began, by its first row.
    before: Vec<(u32, Before)>,
    drawn: Vec<Drawn>,
    /// The pixmaps of the target's size that the threads used.
    pixmaps: usize,
}

/// Draws `bands` on `workers` threads, of which the calling one is the first.
fn draw_bands(
    job: &Job<'_>,
    bands: &mut [Band<'_>],
    workers: usize,
    cache: Option<&RasterCache>,
    vectors: &FrameBudget,
    fonts: &mut FontContext,
) -> Results {
    let shared = Arc::new(Shared::new(job.list));
    let queue = Mutex::new(Queue::new(bands.iter_mut(), workers));
    let results: Mutex<Results> = Mutex::default();
    let counts: Mutex<Vec<super::CullCounts>> = Mutex::default();
    let fonts = Mutex::new(fonts);
    let work = |worker: usize| {
        // The pixmap of the last raster, if it has this size: its pixels do
        // not matter.
        let kept = cache.and_then(|c| c.kept_scratch(worker, job.size));
        let mut canvas = Canvas::new(&job.canvas, kept, worker > 0);
        let mut spare = Spare::default();
        let next = || {
            let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.next(worker)
        };
        while let Some(band) = next() {
            if shared.cancelled() {
                break;
            }
            let mut budget = Budget::for_strip(job.size.0, job.budget_rows);
            budget.shared = Some(Arc::clone(&shared));
            budget.spare = std::mem::take(&mut spare);
            let vectors = vectors.of_band(&job.attempt);
            let Some((before, drawn, buffers)) =
                draw_band(job, band, &mut canvas, budget, vectors, &fonts)
            else {
                shared.cancel();
                break;
            };
            spare = buffers;
            let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
            results.before.push((band.top, before));
            results.drawn.push(drawn);
        }
        let used = job.in_parts || canvas.is_own();
        if let (Some(cache), Some(own)) = (cache, canvas.own) {
            cache.put_scratch(worker, own);
        }
        if used {
            let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
            results.pixmaps = results.pixmaps.max(worker + 1);
        }
    };
    let (work, all_counts) = (&work, &counts);
    std::thread::scope(|scope| {
        for worker in 1..workers {
            // Without another thread the calling one does its work too.
            let _ = std::thread::Builder::new()
                .name("raster".to_owned())
                .stack_size(STACK)
                .spawn_scoped(scope, move || {
                    parallel::as_worker(|| work(worker));
                    let mut all = all_counts.lock().unwrap_or_else(PoisonError::into_inner);
                    all.push(super::cull_counts());
                });
        }
        parallel::as_worker(|| work(0));
    });
    for counts in counts.into_inner().unwrap_or_else(PoisonError::into_inner) {
        super::cull::add_counts(counts);
    }
    let mut results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    results.cancelled = shared.cancelled();
    let mut common = job.canvas.lock().unwrap_or_else(PoisonError::into_inner);
    if let (Some(cache), Some(common)) = (cache, common.take()) {
        cache.put_scratch(0, common);
        results.pixmaps = results.pixmaps.max(1);
    }
    results
}

/// The boxes that no band may cut (rows of the strip).
fn boxes(
    list: &DisplayList,
    params: RasterParams,
    top: u32,
    images: &dyn ImageSource,
) -> Vec<(f32, f32)> {
    let reads = |item: &DisplayItem| {
        matches!(
            item,
            DisplayItem::BackdropFilter { .. } | DisplayItem::Frame { .. }
        )
    };
    if !list.items.iter().any(reads) {
        return Vec::new();
    }
    let top = top as f32;
    backdrop_boxes(list, &media_keys(list, images), params)
        .into_iter()
        .map(|b| (b.y - top - 1.0, b.bottom() - top + 1.0))
        .collect()
}

/// The bands of `rows` with the bytes of the strip's rows, and `parts` in
/// each. A band without a part is left out.
fn split<'s>(strip: &'s mut Strip<'_>, parts: &[Rect], rows: &[(u32, u32)]) -> Vec<Band<'s>> {
    let row_bytes = strip.width as usize * 4;
    let width = strip.width as f32;
    let mut rest: &mut [u8] = strip.data;
    let mut at = 0;
    let mut bands = Vec::with_capacity(rows.len());
    for &(from, to) in rows {
        let (_, tail) = std::mem::take(&mut rest).split_at_mut((from - at) as usize * row_bytes);
        let (data, tail) = tail.split_at_mut((to - from) as usize * row_bytes);
        rest = tail;
        at = to;
        let band = Rect::new(0.0, from as f32, width, (to - from) as f32);
        let inside = parts.iter().filter_map(|p| p.intersection(&band)).collect();
        if let Some(region) = Region::new(inside) {
            bands.push(Band {
                region,
                top: from,
                rows: data,
            });
        }
    }
    bands
}

/// Draws one band: a full raster draws into the rows of the target, with
/// `canvas` for what needs a whole pixmap. A raster of parts draws into the
/// thread's own pixmap of the target's size and copies the parts. `None`
/// without memory for it.
fn draw_band(
    job: &Job<'_>,
    band: &mut Band<'_>,
    canvas: &mut Canvas,
    budget: Budget,
    mut vectors: FrameBudget,
    fonts: &Mutex<&mut FontContext>,
) -> Option<(Before, Drawn, Spare)> {
    let started = Instant::now();
    let (width, height) = job.size;
    let before = match job.background {
        Some(_) => Before::Cleared,
        None => keep(band.rows),
    };
    let parts: Vec<_> = band
        .region
        .pieces(band.region.bounds())
        .into_iter()
        .map(pixel_part)
        .collect();
    let target = if job.in_parts {
        if canvas.own.is_none() {
            canvas.own = Pixmap::new(width, height);
        }
        let data = canvas.own.as_mut()?.data_mut();
        for part in &parts {
            match (job.background, &before) {
                (Some(color), _) => fill_rows(data, width, *part, pixel_of(color)),
                (None, Before::Uniform(pixel)) => fill_rows(data, width, *part, *pixel),
                (None, _) => copy_rows((&*band.rows, band.top), (data, 0), width, *part),
            }
        }
        Target::whole(data, job.size)
    } else {
        if let Some(color) = job.background {
            let pixel = pixel_of(color);
            band.rows.as_chunks_mut::<4>().0.fill(pixel);
        }
        Target::rows(&mut *band.rows, job.size, band.top, canvas)
    };
    let budget = rasterize_strip(
        job.list,
        job.ends,
        (target, job.top),
        job.params,
        Some(band.region.clone()),
        budget,
        &mut vectors,
        &mut SharedFonts(fonts),
        job.images,
    );
    if let Some(scratch) = canvas.own.as_ref().filter(|_| job.in_parts) {
        for part in &parts {
            copy_rows(
                (scratch.data(), 0),
                (&mut *band.rows, band.top),
                width,
                *part,
            );
        }
    }
    let drawn = Drawn {
        skipped: budget.skipped,
        ledger: budget.ledger,
        vectors,
        time: (started.elapsed().as_nanos() as f64, budget.repeated),
    };
    Some((before, drawn, budget.spare))
}

/// What [`put_back`] needs to restore `rows`: most targets have one color
/// before a raster.
fn keep(rows: &[u8]) -> Before {
    let pixels = rows.as_chunks::<4>().0;
    match pixels.first() {
        Some(first) if pixels.iter().all(|p| p == first) => Before::Uniform(*first),
        _ => Before::Rows(rows.to_vec()),
    }
}

fn put_back(rows: &mut [u8], before: Before) {
    match before {
        Before::Cleared => {}
        Before::Uniform(pixel) => rows.as_chunks_mut::<4>().0.fill(pixel),
        Before::Rows(old) => rows.copy_from_slice(&old),
    }
}

/// The fonts of the page for one raster thread: the masks of one run of
/// text are looked up (and made) under the lock.
struct SharedFonts<'a, 'f>(&'a Mutex<&'f mut FontContext>);

impl super::Glyphs for SharedFonts<'_, '_> {
    fn with(&mut self, look_up: &mut dyn FnMut(&mut FontContext)) {
        look_up(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pixmaps_of_unused_threads_go() {
        let cache = RasterCache::default();
        let size = (10, 10);
        for worker in 0..3 {
            let mut pixmap = Pixmap::new(10, 10).expect("a pixmap");
            pixmap.fill(tiny_skia::Color::WHITE);
            cache.put_scratch(worker, pixmap);
        }
        let kept = |worker| {
            let pixmap = cache.kept_scratch(worker, size);
            let kept = pixmap.is_some();
            if let Some(pixmap) = pixmap {
                cache.put_scratch(worker, pixmap);
            }
            kept
        };
        // Full rasters and those of a few rows in turn.
        for _ in 0..100 {
            cache.drop_unused_scratch(1);
            cache.drop_unused_scratch(3);
        }
        assert!(kept(0) && kept(2));
        for _ in 0..100 {
            cache.drop_unused_scratch(1);
        }
        assert!(kept(0) && !kept(2));
    }
}
