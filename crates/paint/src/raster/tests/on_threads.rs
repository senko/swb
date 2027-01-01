//! Rasters on several threads (ADR 0082) equal rasters on one. Every raster
//! of the tests of this crate is checked ([`check`]); the tests here are for
//! what the other lists do not hold.

use std::cell::Cell;

use swb_layout::svg::{PathSegment, SvgPath};

use super::super::bands::{self, Totals, force_raster_threads};
use super::super::cull;
use super::*;

thread_local! {
    /// The threads of the next check: 2, 3 and 6 in turn.
    static TURN: Cell<usize> = const { Cell::new(0) };
    /// False while a test counts what one raster does.
    pub(super) static CHECK: Cell<bool> = const { Cell::new(true) };
}

/// Draws with `raster` into `target` on one thread, and again on several
/// into a copy of it: the pixels, the report and the charges of the two are
/// equal. `whole`: the raster is of the whole target.
pub(in crate::raster) fn check(
    (list, whole): (&DisplayList, bool),
    target: &mut Pixmap,
    fonts: &mut FontContext,
    images: &dyn ImageSource,
    mut raster: impl FnMut(&mut Pixmap, &mut FontContext) -> RasterReport,
) -> RasterReport {
    // A test that forces the threads, and a cache that a second raster
    // changes.
    if bands::is_forced() || !CHECK.with(Cell::get) || images.raster_cache().is_some() {
        return raster(target, fonts);
    }
    let mut again = target.clone();
    force_raster_threads(Some(1));
    bands::CHARGES.with(|c| c.set(Totals::default()));
    let report = raster(target, fonts);
    let one = bands::CHARGES.with(Cell::get);
    let counts = cull_counts();
    let fallbacks = bands::FALLBACKS.with(Cell::get);
    let threads = [2, 3, 6][TURN.with(|t| t.replace(t.get() + 1)) % 3];
    force_raster_threads(Some(threads));
    bands::CHARGES.with(|c| c.set(Totals::default()));
    let other = raster(&mut again, fonts);
    let several = bands::CHARGES.with(Cell::get);
    force_raster_threads(None);
    cull::set_counts(counts);
    let first = target
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(again.data().as_chunks::<4>().0)
        .position(|(a, b)| a != b);
    let place = first.map(|i| (i % target.width() as usize, i / target.width() as usize));
    let what = || {
        let items = list.items.iter().take(40).map(|i| format!("\n  {i:?}"));
        format!(
            "{threads} threads, {:?}:{}",
            (target.width(), target.height()),
            items.collect::<String>()
        )
    };
    assert_eq!(place, None, "the first pixel that differs, {}", what());
    assert_eq!(report, other, "the report of {}", what());
    if whole && bands::FALLBACKS.with(Cell::get) == fallbacks {
        // One thread also charges what shows nowhere in a group that is
        // turned out of the target, as a raster of parts does not. (A raster of
        // parts joins parts that a filter grows, and charges for the rest.)
        let turned = |i: &DisplayItem| matches!(i, DisplayItem::PushTransform { .. });
        let less = |(one, several): (&f64, &f64)| *several < one * (1.0 - 1e-9);
        assert!(
            list.items.iter().any(turned) || !one.iter().zip(&several).any(less),
            "{threads} threads charge {several:?}, one charges {one:?}; {}",
            what()
        );
    }
    report
}

/// Draws `items` on a white target of `size` on one thread and on 2, 3 and
/// 6, with the same pixels and report; gives the pixels and how many of the
/// three started again on one thread.
fn on_all_threads(items: Vec<DisplayItem>, size: (u32, u32)) -> (Pixmap, RasterReport, u32) {
    let list = DisplayList { items };
    let mut fonts = FontContext::for_tests();
    let mut draw = |threads: usize| {
        let mut target = Pixmap::new(size.0, size.1).expect("a size");
        target.fill(tiny_skia::Color::WHITE);
        force_raster_threads(Some(threads));
        let params = RasterParams {
            scroll: Point::default(),
            viewport_scroll: Point::default(),
            scale: 1.0,
        };
        let report = rasterize(&list, &mut target, params, &mut fonts, &NoImages);
        force_raster_threads(None);
        (target, report)
    };
    let (one, report) = draw(1);
    let before = bands::FALLBACKS.with(Cell::get);
    for threads in [2, 3, 6] {
        let (several, other) = draw(threads);
        assert!(
            one.data() == several.data(),
            "{threads} threads at {size:?}"
        );
        assert_eq!(report, other);
    }
    (one, report, bands::FALLBACKS.with(Cell::get) - before)
}

fn rect(x: f32, y: f32, width: f32, height: f32, radius: f32, color: Rgba) -> DisplayItem {
    DisplayItem::Rect {
        rect: Rect::new(x, y, width, height),
        radii: [(radius, radius); 4],
        color,
    }
}

fn opacity_group(bounds: Rect, inside: Vec<DisplayItem>) -> Vec<DisplayItem> {
    let mut items = vec![DisplayItem::PushOpacity {
        opacity: 0.9,
        blend: MixBlendMode::Normal,
        bounds,
        fixed_bounds: None,
        escapes_clips: false,
    }];
    items.extend(inside);
    items.push(DisplayItem::PopOpacity);
    items
}

#[test]
fn a_target_of_one_row_and_one_of_16384_rows() {
    let items = |height: f32| {
        let bounds = Rect::new(0.0, 0.0, 90.0, height);
        opacity_group(
            bounds,
            vec![
                rect(3.3, 0.2, 60.0, height * 0.9, 20.0, BLUE),
                rect(40.0, height * 0.3, 50.5, height * 0.7, 7.0, RED),
            ],
        )
    };
    let (p, ..) = on_all_threads(items(1.0), (90, 1));
    assert_ne!(rgb(&p, 30, 0), (255, 255, 255));
    let (p, ..) = on_all_threads(items(16_384.0), (90, 16_384));
    assert_ne!(rgb(&p, 60, 16_000), (255, 255, 255));
}

#[test]
fn nested_layers_over_all_bands() {
    // 40 groups in each other, each as large as the target.
    let whole = Rect::new(0.0, 0.0, 200.0, 300.0);
    let mut items = vec![rect(10.5, 10.5, 150.0, 280.0, 30.0, BLUE)];
    for k in 0..40 {
        items.push(rect(k as f32, 7.0 * k as f32, 20.0, 9.5, 4.0, RED));
        items = opacity_group(whole, items);
    }
    let (_, report, again) = on_all_threads(items, (200, 300));
    assert!(!report.incomplete);
    assert_eq!(again, 0);
}

#[test]
fn the_layer_budget_is_one_for_all_bands() {
    // The layers of the whole target fill the budget of one thread, which
    // leaves the innermost group out. The layers of a band are as large, so
    // those of all bands are more than the budget: one thread decides.
    let (width, height) = (512, 1024);
    let whole = Rect::new(0.0, 0.0, width as f32, height as f32);
    let depth = MAX_GROUP_LAYER_PIXELS / u64::from(width * height) + 1;
    let mut items = vec![rect(10.0, 10.0, 400.0, 900.0, 0.0, BLUE)];
    for _ in 0..depth {
        items = opacity_group(whole, items);
    }
    let (_, report, again) = on_all_threads(items, (width, height));
    assert!(report.incomplete);
    assert_eq!(again, 3);
}

#[test]
fn a_budget_that_runs_out_in_one_band() {
    // A path in the last rows that costs more than the whole budget for
    // paths; the other bands have work that fits.
    let spikes = |y: f32, count: usize| {
        let mut segments = vec![PathSegment::MoveTo(Point::new(0.0, y))];
        for i in 0..count {
            let x = (i * 37 % 300) as f32;
            segments.push(PathSegment::LineTo(Point::new(x, y + (i % 2 * 50) as f32)));
        }
        segments.push(PathSegment::Close);
        DisplayItem::FillPath {
            path: Arc::new(SvgPath::from_segments(&segments).expect("a path")),
            transform: Matrix::IDENTITY,
            color: RED,
            rule: swb_style::FillRule::NonZero,
            anti_alias: true,
        }
    };
    let list = |count: usize| {
        vec![
            rect(0.0, 0.0, 300.0, 300.0, 0.0, BLUE),
            spikes(10.0, 20),
            spikes(240.0, count),
            rect(10.0, 250.0, 30.0, 30.0, 5.0, BLUE),
        ]
    };
    let (_, report, again) = on_all_threads(list(20), (300, 300));
    assert_eq!((report.incomplete, again), (false, 0));
    let (_, report, again) = on_all_threads(list(60_000), (300, 300));
    assert_eq!((report.incomplete, again), (true, 3));
}

/// Images by the number in their URL, with the caches of a document.
struct Images(Vec<DecodedImage>, VectorCache);

impl ImageSource for Images {
    fn image(&self, image: &ImageRef) -> Option<&DecodedImage> {
        let ImageRef::Url(url) = image else {
            return None;
        };
        self.0.get(url.parse::<usize>().ok()?)
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        Some(&self.1)
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        Some(Box::new(self))
    }
}

/// Draws a list with new caches on each number of threads, twice: the second
/// raster finds what the first one left in the caches.
fn with_new_caches(items: &[DisplayItem], images: impl Fn() -> Vec<DecodedImage>) {
    let list = DisplayList {
        items: items.to_vec(),
    };
    let params = RasterParams {
        scroll: Point::default(),
        viewport_scroll: Point::default(),
        scale: 1.0,
    };
    let mut fonts = FontContext::for_tests();
    let mut draw = |threads: usize| {
        let images = Images(images(), VectorCache::default());
        force_raster_threads(Some(threads));
        let drawn = [(); 2].map(|()| {
            let mut target = Pixmap::new(300, 600).expect("a size");
            let report = rasterize(&list, &mut target, params, &mut fonts, &images);
            (target, report)
        });
        force_raster_threads(None);
        drawn
    };
    let one = draw(1);
    assert!(one[0].1.incomplete || one[0].0.data() == one[1].0.data());
    for threads in [2, 3, 6] {
        let before = bands::FALLBACKS.with(Cell::get);
        let several = draw(threads);
        assert!(bands::FALLBACKS.with(Cell::get) > before);
        for (round, (one, several)) in one.iter().zip(&several).enumerate() {
            assert!(
                one.0.data() == several.0.data(),
                "{threads} threads, raster {round}"
            );
            assert_eq!(one.1, several.1);
        }
    }
}

fn numbered(number: usize, area: Rect) -> DisplayItem {
    DisplayItem::Image {
        image: ImageRef::Url(number.to_string().into()),
        rect: area,
        tile: area,
        clip: area,
        pixelated: false,
    }
}

#[test]
fn an_svg_image_at_more_sizes_than_one_raster_renders() {
    // 60 sizes of one image: a raster renders 16 and draws the others from
    // the closest one. The bands render more, which must not stay.
    let items: Vec<_> = (0..60)
        .map(|k| {
            let (x, y) = ((k % 5) as f32 * 60.0, (k / 5) as f32 * 50.0);
            let size = 48.0 - (k % 40) as f32;
            numbered(0, Rect::new(x, y, size, size))
        })
        .collect();
    let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><circle
        cx="4" cy="4.5" r="3.7" fill="red"/><path d="M0 0L9 7L2 9Z" fill="blue"/></svg>"#;
    with_new_caches(&items, || vec![svg(source)]);
}

#[test]
fn large_images_whose_reduction_is_more_than_the_budget() {
    // 20 images of 4 Mpx at a tenth of their size: the budget for averages
    // reduces 12 of them.
    let mut stripes = Pixmap::new(2000, 2000).expect("a size");
    for (i, pixel) in stripes
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let on = (i % 2000 + i / 2000) % 3 == 0;
        *pixel = if on { [255; 4] } else { [0, 40, 90, 255] };
    }
    let stripes = Arc::new(stripes);
    let items: Vec<_> = (0..20)
        .map(|k| {
            let (x, y) = ((k % 2) as f32 * 150.0, (k / 2) as f32 * 60.0);
            numbered(k, Rect::new(x, y, 140.0, 55.0))
        })
        .collect();
    with_new_caches(&items, || {
        let image = || DecodedImage::from_shared_pixmap(Arc::clone(&stripes));
        (0..20).map(|_| image()).collect()
    });
}

/// A source with a raster cache.
struct Kept(RasterCache);

impl ImageSource for Kept {
    fn image(&self, _image: &ImageRef) -> Option<&DecodedImage> {
        None
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        None
    }

    fn raster_cache(&self) -> Option<&RasterCache> {
        Some(&self.0)
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        Some(Box::new(self))
    }
}

#[test]
fn a_cancelled_band_keeps_no_part_of_a_composited_layer() {
    // A zigzag path of `count` corners, `width` x 20 px.
    let zigzag = |x: f32, y: f32, count: usize, width: f32| {
        let mut segments = vec![PathSegment::MoveTo(Point::new(x, y))];
        for i in 0..count {
            let dx = (i * 37 % 97) as f32 / 97.0 * width;
            let dy = (i % 2) as f32 * 20.0;
            segments.push(PathSegment::LineTo(Point::new(x + dx, y + dy)));
        }
        segments.push(PathSegment::Close);
        DisplayItem::FillPath {
            path: Arc::new(SvgPath::from_segments(&segments).expect("a path")),
            transform: Matrix::IDENTITY,
            color: RED,
            rule: swb_style::FillRule::NonZero,
            anti_alias: true,
        }
    };
    // A composited group of 1,500 small paths in the first rows. In the last
    // rows a path that costs more than the whole budget, and another item,
    // at which that band ends the work of all.
    let area = Rect::new(0.0, 0.0, 300.0, 100.0);
    let mut items = vec![DisplayItem::PushTransform {
        transform: GroupTransform::Matrix(Matrix::new(1.001, 0.01, -0.01, 1.001, 0.0, 0.0)),
        bounds: area,
        hit_bounds: area,
        fixed_bounds: None,
        composited: true,
    }];
    items.extend((0..1500).map(|i| {
        let (column, row) = (i % 28, i / 28 % 8);
        zigzag(column as f32 * 10.0, row as f32 * 10.0, 12, 9.0)
    }));
    items.push(DisplayItem::PopTransform);
    items.push(zigzag(0.0, 560.0, 60_000, 300.0));
    items.push(zigzag(0.0, 570.0, 5, 30.0));
    let list = DisplayList { items };
    let params = RasterParams {
        scroll: Point::default(),
        viewport_scroll: Point::default(),
        scale: 1.0,
    };
    let mut fonts = FontContext::for_tests();
    // A raster on `threads` threads, and the next one on one thread, which
    // finds what the first one left in the cache.
    let mut draw = |threads: usize| {
        let source = Kept(RasterCache::default());
        let drawn = [threads, 1].map(|threads| {
            force_raster_threads(Some(threads));
            let mut target = Pixmap::new(300, 600).expect("a size");
            rasterize(&list, &mut target, params, &mut fonts, &source);
            target
        });
        force_raster_threads(None);
        drawn
    };
    let [one, _] = draw(1);
    for threads in [2, 3, 6] {
        let before = bands::FALLBACKS.with(Cell::get);
        let [several, next] = draw(threads);
        assert!(bands::FALLBACKS.with(Cell::get) > before);
        assert!(one.data() == several.data(), "{threads} threads");
        assert!(one.data() == next.data(), "after {threads} threads");
    }
}

/// A source whose images make the raster panic.
struct Panics;

impl ImageSource for Panics {
    fn image(&self, _image: &ImageRef) -> Option<&DecodedImage> {
        panic!("no image (this panic is part of a test)");
    }

    fn vector_cache(&self) -> Option<&VectorCache> {
        None
    }

    fn shared(&self) -> Option<Box<dyn ImageSource + Sync + '_>> {
        Some(Box::new(self))
    }
}

#[test]
fn a_panic_of_a_thread_ends_the_raster() {
    let draw = |y: f32| {
        let area = Rect::new(0.0, y, 50.0, 10.0);
        let list = DisplayList {
            items: vec![
                rect(0.0, 0.0, 300.0, 300.0, 0.0, BLUE),
                image_item(area, area),
            ],
        };
        let mut target = Pixmap::new(300, 300).expect("a size");
        let params = RasterParams {
            scroll: Point::default(),
            viewport_scroll: Point::default(),
            scale: 1.0,
        };
        force_raster_threads(Some(3));
        rasterize(
            &list,
            &mut target,
            params,
            &mut FontContext::for_tests(),
            &Panics,
        );
    };
    // In the bands of the calling thread and in those of another one.
    for y in [10.0, 280.0] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| draw(y)));
        force_raster_threads(None);
        assert!(result.is_err());
        assert!(!parallel::is_worker());
    }
}

#[test]
fn the_rows_of_work_that_each_band_repeats() {
    // A path, a turned square (with a mask inside, which is part of it) and a
    // masked square, in a group that moves them down by 40 px.
    let corner = |x, y| PathSegment::LineTo(Point::new(x, y));
    let path = [
        PathSegment::MoveTo(Point::new(0.0, 10.0)),
        corner(80.0, 10.0),
        corner(40.0, 30.0),
        PathSegment::Close,
    ];
    let mut list = vec![
        DisplayItem::PushTransform {
            transform: GroupTransform::Matrix(Matrix::translate(0.0, 40.0)),
            bounds: Rect::new(0.0, 0.0, 300.0, 200.0),
            hit_bounds: Rect::default(),
            fixed_bounds: None,
            composited: false,
        },
        DisplayItem::FillPath {
            path: Arc::new(SvgPath::from_segments(&path).expect("a path")),
            transform: Matrix::IDENTITY,
            color: RED,
            rule: swb_style::FillRule::NonZero,
            anti_alias: true,
        },
    ];
    list.extend(rotated_square());
    list.extend(masked_square(vec![mask_layer(MaskLayerImage::Opaque(
        Rect::new(0.0, 0.0, 100.0, 100.0),
    ))]));
    list.push(DisplayItem::PopTransform);
    let mut target = Pixmap::new(300, 400).expect("a size");
    let mut vectors = FrameBudget::new();
    let mut r = rasterizer(&mut target, &mut vectors, u64::MAX, u64::MAX);
    let ends = transform_ends(&list);
    let mut fonts = FontContext::for_tests();
    r.run(&list, 0..list.len(), &ends, &mut fonts, &NoImages);
    let rows: Vec<_> = r.budget.repeated.iter().map(|r| r.rows).collect();
    // The square turns by 45 degrees about (50, 50).
    let half = 20.0 * 2.0_f32.sqrt();
    let want = [(50.0, 70.0), (90.0 - half, 90.0 + half), (60.0, 100.0)];
    assert_eq!(rows.len(), want.len());
    for (rows, want) in rows.iter().zip(want) {
        assert!(
            (rows.0 - want.0).abs() < 1.5 && (rows.1 - want.1).abs() < 1.5,
            "{rows:?}, not {want:?}"
        );
    }
}
