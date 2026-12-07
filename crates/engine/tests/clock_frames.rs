//! The frames of the SVG clock (target 11, M17 step 4c): the region raster
//! of a frame skips the paths whose outline touches no damaged pixel
//! (`swb_paint` `raster/cull.rs`, ADR 0044 section 18), and its pixels equal
//! those of a full render. The fixture `fixtures/js/senko-clock` is
//! committed; the clock's rings, ticks and markers move with SMIL.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use swb_engine::{ClockMode, ConsoleLevel, Page, PageClock, Pixmap, Size};
use swb_paint::{PixelRect, cull_counts};

mod common;
use common::damage::DamageOracle;
use common::{load_fixture, on_page_thread, value};

const VIEW: Size = Size::new(1280.0, 800.0);

/// The time of the replay (`--now` of the frame-loop measurements).
const NOW_MS: f64 = 1_796_390_688_000.0;

fn clock_page() -> Page {
    load_fixture("senko-clock", true, VIEW, |page| {
        page.set_animations(true);
        page.set_clock(PageClock::new(ClockMode::Virtual, Some(NOW_MS)));
        page.set_paints_frames(true);
        page.set_scroll_indicators(true);
    })
    .expect("the committed fixture is here")
}

/// 60 frames of 17 ms: each region frame equals a full render, and most
/// paths of a frame are skipped (they lie in the damage box but touch none
/// of its parts).
#[test]
fn clock_frames_equal_full_renders() {
    let summary = on_page_thread(|| {
        let mut page = clock_page();
        let mut oracle = DamageOracle::default();
        oracle.step(&mut page, "clock: first");
        for tick in 0..60 {
            page.run_event_loop(Duration::from_millis(17), Duration::from_secs(30));
            oracle.step(&mut page, &format!("clock: tick {tick}"));
        }
        assert!(
            oracle.region_frames >= 50,
            "the clock moves in region frames: {}",
            oracle.summary()
        );
        oracle.summary()
    });
    eprintln!("clock: {summary}");
}

/// The box of `earth-clock` in CSS px (x, y, width, height): the dump of
/// `compare --js senko-clock` (M17 step 4a: 390, 176.3, 500 x 500 at a
/// viewport of 1280 x 800). The test below checks it against the layout.
const CLOCK_BOX: [f32; 4] = [390.0, 176.3, 500.0, 500.0];

/// Slack around the box for the antialiasing of the edge pixels and the
/// outset of a stroke, in device px (the scale is 1).
const BOX_SLACK: f32 = 2.0;

/// M17 works item 5, the parts that no GUI run checks without a wall clock:
/// while the rings move, (1) each frame asks for the next one, (2) a frame
/// lays nothing out (the paint-only path of ADR 0049 section 6: a restyle
/// that changes paint properties and a refresh of the fragments), and (3)
/// the damage of each frame is inside the box of the clock. 60 frames of 17
/// ms in virtual time, with painted frames as the GUI runs them.
#[test]
fn clock_frames_are_requested_lay_out_nothing_and_damage_the_clock_only() {
    let r = on_page_thread(|| {
        let mut page = clock_page();
        let (width, height) =
            swb_engine::device_size(page.viewport(), page.scale()).expect("a viewport size");
        let mut kept = Pixmap::new(width, height).expect("a viewport pixmap");
        page.render(&mut kept);
        assert!(
            !page.frame_outdated(),
            "a render leaves no frame outdated (the clock has not moved yet)"
        );
        let scale = page.scale();
        let before = page.flush_counters();
        let mut r = Frames::default();
        for _ in 0..60 {
            page.run_event_loop(Duration::from_millis(17), Duration::from_secs(30));
            if !page.frame_outdated() {
                r.not_asked += 1;
                continue;
            }
            let damage = page.render_update(&mut kept);
            r.asked += 1;
            r.full += u64::from(damage.full);
            for rect in &damage.rects {
                r.rects += 1;
                r.outside += u64::from(!inside_clock_box(rect, scale));
            }
            // A frame is done: it does not ask for itself again before time passes.
            r.asked_again += u64::from(page.frame_outdated());
        }
        let after = page.flush_counters();
        r.layouts = after.layout_runs - before.layout_runs;
        r.display_lists = after.display_list_runs - before.display_list_runs;
        r.refreshes = after.paint_refreshes - before.paint_refreshes;
        r.fallbacks = after.paint_fallbacks - before.paint_fallbacks;
        r
    });
    eprintln!("clock: {r:?}");
    assert_eq!(
        r.not_asked, 0,
        "each of the 60 ticks asks for a frame: {r:?}"
    );
    assert_eq!(r.asked, 60, "{r:?}");
    assert_eq!(r.asked_again, 0, "a rendered frame is not outdated: {r:?}");
    assert_eq!(r.layouts, 0, "a clock frame lays nothing out: {r:?}");
    assert_eq!(r.fallbacks, 0, "no refresh falls back to a layout: {r:?}");
    assert!(
        r.refreshes >= 50 && r.display_lists >= 50,
        "each frame is a paint-only refresh and a display list: {r:?}"
    );
    assert_eq!(r.full, 0, "no frame is a full raster: {r:?}");
    assert!(r.rects >= 60, "each frame has damage rectangles: {r:?}");
    assert_eq!(r.outside, 0, "damage lies outside the clock's box: {r:?}");
}

/// What the 60 frames did.
#[derive(Debug, Default)]
struct Frames {
    asked: u64,
    not_asked: u64,
    asked_again: u64,
    full: u64,
    rects: u64,
    outside: u64,
    layouts: u32,
    display_lists: u32,
    refreshes: u32,
    fallbacks: u32,
}

/// Whether a damage rectangle (device px) lies in the clock's box (CSS px).
fn inside_clock_box(rect: &PixelRect, scale: f32) -> bool {
    let [x, y, w, h] = CLOCK_BOX;
    let (x0, y0) = (x * scale - BOX_SLACK, y * scale - BOX_SLACK);
    let (x1, y1) = ((x + w) * scale + BOX_SLACK, (y + h) * scale + BOX_SLACK);
    rect.x as f32 >= x0
        && rect.y as f32 >= y0
        && (rect.x + rect.width) as f32 <= x1
        && (rect.y + rect.height) as f32 <= y1
}

/// M17 works item 8, "no script error": the clock's load, 60 frames and a
/// click on the theme button (the clock's `update()` makes a new SVG with its
/// animations) write nothing at the levels `error` and `warn` to the console.
/// Chromium's console on this page was not recorded in M17: the check is that
/// swb logs no error of its own on a page that has none in the owner's use.
#[test]
fn the_clock_writes_no_error_to_the_console() {
    let bad = on_page_thread(|| {
        let mut page = clock_page();
        let mut pixmap = Pixmap::new(1280, 800).expect("a viewport pixmap");
        page.render(&mut pixmap);
        for _ in 0..60 {
            page.run_event_loop(Duration::from_millis(17), Duration::from_secs(30));
            page.render_update(&mut pixmap);
        }
        value(
            &mut page,
            "document.querySelector('.mode-toggle').click(), 1",
        );
        for _ in 0..30 {
            page.run_event_loop(Duration::from_millis(17), Duration::from_secs(30));
            page.render_update(&mut pixmap);
        }
        page.console_messages()
            .into_iter()
            .filter(|m| matches!(m.level, ConsoleLevel::Error | ConsoleLevel::Warn))
            .map(|m| m.text)
            .collect::<Vec<_>>()
    });
    assert_eq!(bad, Vec::<String>::new());
}

/// The layout's box of `earth-clock` is the one that the test above uses.
#[test]
fn the_clock_box_is_where_the_test_expects_it() {
    let rect = on_page_thread(|| {
        let mut page = clock_page();
        let (width, height) =
            swb_engine::device_size(page.viewport(), page.scale()).expect("a viewport size");
        let mut pixmap = Pixmap::new(width, height).expect("a viewport pixmap");
        page.render(&mut pixmap);
        value(
            &mut page,
            "(() => { const r = document.querySelector('earth-clock')\
             .getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; })()",
        )
    });
    eprintln!("clock box: {rect:?}");
    let got: Vec<f64> = serde_json::from_str(&rect).expect("four numbers");
    for (g, want) in got.iter().zip(CLOCK_BOX) {
        assert!(
            (g - f64::from(want)).abs() < 0.1,
            "{got:?} against {CLOCK_BOX:?}"
        );
    }
}

/// The region raster of a clock frame draws fewer paths than it plans: the
/// culling skips paths (and the layers of opacity groups whose paths are
/// all skipped) whose outline touches no part of the damage.
#[test]
fn clock_frames_skip_paths_that_touch_no_damage() {
    let (drawn, culled, frames) = on_page_thread(|| {
        let mut page = clock_page();
        let (width, height) =
            swb_engine::device_size(page.viewport(), page.scale()).expect("a viewport size");
        let mut kept = Pixmap::new(width, height).expect("a viewport pixmap");
        page.render(&mut kept);
        let mut frames = 0u64;
        let before = cull_counts();
        for _ in 0..60 {
            page.run_event_loop(Duration::from_millis(17), Duration::from_secs(30));
            let damage = page.render_update(&mut kept);
            frames += u64::from(!damage.full && !damage.rects.is_empty());
        }
        let after = cull_counts();
        (
            after.drawn - before.drawn,
            after.culled - before.culled,
            frames,
        )
    });
    eprintln!("clock: {frames} region frames, {drawn} paths drawn, {culled} skipped");
    assert!(frames >= 50, "the clock moves in region frames");
    // 16 of 57 paths per frame at the time of writing: the rings of the
    // month and the year, their arcs and the ticks that lie in the damage
    // box but not in its parts.
    assert!(
        culled >= 8 * frames,
        "each frame skips paths that lie in the damage box ({culled} for {frames})"
    );
}
