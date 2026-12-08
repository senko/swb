//! Canvas 2D (M18, ADR 0051): the cases of the Chromium probe
//! `tools/probes/canvas-2d.json` (105 cases) with the answers of Chromium 148
//! (`tests/data/canvas-2d.json`; three runs agree byte for byte).
//!
//! Each case page runs in swb with scripts on in its viewport; the rows run
//! in order:
//!
//! - `js`: the case's result object `R`, compared key by key; numbers
//!   within [`NUMBER_TOLERANCE`]; the pixel lists of the probe's `D()`
//!   (`ff0000ff*3 00000000`) exactly, or per channel within the tolerance of
//!   [`LIST_TOLERANCES`] for the keys of fills under a rotation (tiny-skia's
//!   anti-aliasing);
//! - `boxes`: the border box of the canvas within [`BOX_TOLERANCE`];
//! - `pixels`: the screenshot under the canvas, each channel within
//!   [`PIXEL_TOLERANCE`].
//!
//! The members of later steps (step 2b `drawImage`, step 3 paths, `clip` and
//! gradients, step 4 text and fonts) are missing or draw nothing: the keys
//! and cases that use them are in [`DEPARTURES`] with their step, and a few
//! statements of in-scope cases that call them are taken out of the page
//! first ([`STRIPPED`]), so that the rest of the case runs. A departure that
//! is equal to Chromium now fails the test (the list is out of date).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use swb_engine::{ClockMode, Page, PageClock, Pixmap, Url};
use swb_net::{Fetcher, NetError, Request, Response};

use common::probe_rows::{self, load_cases, viewport_of};
use common::{CASE_PAGE, answer, html_response, new_page, on_page_threads, repo_root};

/// The largest difference of a number of a `js` row.
const NUMBER_TOLERANCE: f64 = 1e-6;

/// The largest difference of an edge of a `boxes` row.
const BOX_TOLERANCE: f64 = 0.5;

/// The largest difference of a channel of a `pixels` row: the CSS scaling of
/// a canvas with `image-rendering: auto` is bilinear in both browsers, with
/// their own rounding.
const PIXEL_TOLERANCE: i32 = 2;

/// Pixel lists of `js` rows compared per premultiplied channel: (case, key,
/// largest difference). Fills under a rotation or a shear: swb's coverage is
/// the exact area, Chromium's is supersampled (measured differences up to 38
/// at an edge pixel of a 45 degree edge, `swb_canvas` `coverage.rs`).
const LIST_TOLERANCES: &[(&str, &str, i32)] = &[
    ("transform-fill-rect", "rotate45", 40),
    ("transform-fill-rect", "rotate_neg30", 40),
    ("transform-fill-rect", "setTransform_shear", 40),
    ("transform-fill-rect", "setTransform_skew_y", 40),
    ("transform-fill-rect", "translucent_rotated", 40),
    ("transform-fill-rect", "order_translate_rotate", 40),
    ("transform-fill-rect", "clearRect_rotated", 255),
    ("clearrect-state", "rotated", 255),
];

/// The points of `pixels` rows where swb departs from Chromium: (case,
/// point, why). A device pixel whose center falls exactly on the edge
/// between two source pixels shows the upper or left one in Chromium at most
/// such points (scale 2.5: device pixel 2 shows source pixel 0), and swb
/// always takes that one; at these points Chromium's float rounding takes
/// the other (scale 3.5 at row 262, the 481 x 301 sizes).
const PIXEL_DEPARTURES: &[(&str, [i64; 2], &str)] = &[
    (
        "canvas-css-fit-1920x1080",
        [420, 262],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-fit-1920x1080",
        [840, 262],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-fit-1920x1080",
        [1678, 262],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-fit-481x301",
        [240, 75],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-fit-481x301",
        [240, 150],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-fit-481x301",
        [240, 298],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-scale-480x300-to-481x301",
        [0, 150],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-scale-480x300-to-481x301",
        [120, 150],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-scale-480x300-to-481x301",
        [240, 150],
        "a sample on a source pixel edge",
    ),
    (
        "canvas-css-scale-480x300-to-481x301",
        [479, 150],
        "a sample on a source pixel edge",
    ),
];

/// Statements of in-scope cases that use the members of later steps: they
/// are removed from the page before it runs (case, the exact text).
const STRIPPED: &[(&str, &str)] = &[
    (
        "clearrect-state",
        "ctx.beginPath();ctx.rect(3,3,3,3);ctx.clip();",
    ),
    // The clip does not apply to `putImageData`: the key is equal without it.
    (
        "imagedata-put-and-get-forms",
        "ctx.beginPath();ctx.rect(0,0,1,1);ctx.clip();",
    ),
    (
        "state-save-restore",
        "ctx.beginPath();ctx.rect(1,1,3,3);ctx.save();ctx.beginPath();ctx.rect(8,8,3,3);ctx.restore();ctx.fillStyle='#f00';ctx.fill();\nout.path_not_saved=D(ctx,0,0,12,12);",
    ),
    (
        "state-save-restore",
        "ctx.clearRect(0,0,16,16);ctx.save();ctx.beginPath();ctx.rect(0,0,2,2);ctx.clip();ctx.restore();ctx.fillRect(0,0,6,6);\nout.clip_restored=D(ctx,0,0,8,8);",
    ),
    (
        "canvas-element-width-height",
        "ctx.beginPath();ctx.rect(0,0,5,5);cv.width=16;ctx.fillStyle='#f00';ctx.fill();out.path_reset=P(ctx,2,2);",
    ),
    (
        "canvas-element-width-height",
        "ctx.beginPath();ctx.rect(0,0,2,2);ctx.clip();cv.width=16;ctx.fillRect(0,0,6,6);out.clip_reset=D(ctx,0,0,4,4);",
    ),
    (
        "fillstyle-non-strings",
        "const g=ctx.createLinearGradient(0,0,4,0);ctx.fillStyle=g;out.gradient_same=ctx.fillStyle===g;",
    ),
];

/// The cases (key `*`) and keys of `R` that differ from Chromium in swb, by
/// reason. "Step N" names the step of M18 that adds what is missing.
const DEPARTURES: &[(&str, &str, &str)] = &[
    // Step 2b: `drawImage` draws nothing yet.
    ("drawimage-canvas-3-5-9-args", "*", "drawImage (step 2b)"),
    ("drawimage-smoothing-scales", "*", "drawImage (step 2b)"),
    (
        "drawimage-smoothing-opaque-source",
        "*",
        "drawImage (step 2b)",
    ),
    (
        "drawimage-fractional-destination",
        "*",
        "drawImage (step 2b)",
    ),
    ("drawimage-smoothing-quality", "*", "drawImage (step 2b)"),
    ("drawimage-alpha-and-composite", "*", "drawImage (step 2b)"),
    (
        "drawimage-large-layers-like-the-game",
        "*",
        "drawImage (step 2b)",
    ),
    ("drawimage-image-element", "*", "drawImage (step 2b)"),
    ("drawimage-self-and-overlap", "*", "drawImage (step 2b)"),
    ("drawimage-errors", "*", "drawImage (step 2b)"),
    ("drawimage-transforms", "*", "drawImage (step 2b)"),
    (
        "drawimage-negative-and-edge-scales-nosmooth",
        "*",
        "drawImage (step 2b)",
    ),
    // Step 3: paths, `clip` and gradients.
    ("path-rect-fill", "*", "paths (step 3)"),
    ("path-lines-and-close", "*", "paths (step 3)"),
    ("path-arc", "*", "paths (step 3)"),
    ("path-ellipse", "*", "paths (step 3)"),
    ("path-clip", "*", "paths and clip (step 3)"),
    ("gradient-linear-rows", "*", "gradients (step 3)"),
    (
        "gradient-linear-directions-and-transform",
        "*",
        "gradients (step 3)",
    ),
    ("gradient-radial", "*", "gradients (step 3)"),
    ("gradient-errors-and-api", "*", "gradients (step 3)"),
    ("gradient-radial-errors", "*", "gradients (step 3)"),
    (
        "composite-fillrect-translucent-on-gradient-bg",
        "*",
        "gradients (step 3)",
    ),
    (
        "composite-clip-and-restrict-to-source-area",
        "*",
        "paths and clip (step 3)",
    ),
    ("transform-fill-rect", "path_rotated", "paths (step 3)"),
    (
        "clearrect-state",
        "clip",
        "clip (step 3, the statement is taken out)",
    ),
    (
        "fillstyle-non-strings",
        "gradient_same",
        "gradients (step 3, the statement is taken out)",
    ),
    // Step 4: text, `font` and `document.fonts`.
    ("font-loading-states", "*", "fonts (step 4)"),
    ("font-api-load-check-forms", "*", "fonts (step 4)"),
    ("font-property-values", "*", "fonts (step 4)"),
    ("text-pixel-font-sizes", "*", "text (step 4)"),
    ("text-pixel-font-exact-rows", "*", "text (step 4)"),
    ("text-align-baseline-positions", "*", "text (step 4)"),
    ("text-fill-state-and-edge-cases", "*", "text (step 4)"),
    ("text-fallback-fonts", "*", "text (step 4)"),
    // `font`, `textAlign` and `textBaseline` are in the state snapshots
    // (step 4); the path and clip parts are taken out (step 3).
    (
        "state-save-restore",
        "initial",
        "font, textAlign, textBaseline (step 4)",
    ),
    (
        "state-save-restore",
        "restored",
        "font, textAlign, textBaseline (step 4)",
    ),
    (
        "state-save-restore",
        "restore_empty",
        "font, textAlign, textBaseline (step 4)",
    ),
    (
        "state-save-restore",
        "path_not_saved",
        "paths (step 3, the statement is taken out)",
    ),
    (
        "state-save-restore",
        "clip_restored",
        "clip (step 3, the statement is taken out)",
    ),
    (
        "canvas-element-width-height",
        "after_width_assign_same",
        "font (step 4)",
    ),
    (
        "canvas-element-width-height",
        "path_reset",
        "paths (step 3, the statement is taken out)",
    ),
    (
        "canvas-element-width-height",
        "clip_reset",
        "clip (step 3, the statement is taken out)",
    ),
    // The defaults of the members of later steps and of strokes (not in M18).
    (
        "fillstyle-keeps-old-on-invalid-and-default",
        "default",
        "strokeStyle, font, text and line members (step 4; strokes are not in M18)",
    ),
    // `drawImage` (step 2b) in the composite tables.
    ("composite-source-over", "image", "drawImage (step 2b)"),
    (
        "composite-source-over",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-source-in", "image", "drawImage (step 2b)"),
    (
        "composite-source-in",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-source-out", "image", "drawImage (step 2b)"),
    (
        "composite-source-out",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-source-atop", "image", "drawImage (step 2b)"),
    (
        "composite-source-atop",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-destination-over", "image", "drawImage (step 2b)"),
    (
        "composite-destination-over",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-destination-in", "image", "drawImage (step 2b)"),
    (
        "composite-destination-in",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-destination-out", "image", "drawImage (step 2b)"),
    (
        "composite-destination-out",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-destination-atop", "image", "drawImage (step 2b)"),
    (
        "composite-destination-atop",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-lighter", "image", "drawImage (step 2b)"),
    ("composite-lighter", "image_alpha50", "drawImage (step 2b)"),
    ("composite-copy", "image", "drawImage (step 2b)"),
    ("composite-copy", "image_alpha50", "drawImage (step 2b)"),
    ("composite-xor", "image", "drawImage (step 2b)"),
    ("composite-xor", "image_alpha50", "drawImage (step 2b)"),
    ("composite-multiply", "image", "drawImage (step 2b)"),
    ("composite-multiply", "image_alpha50", "drawImage (step 2b)"),
    ("composite-screen", "image", "drawImage (step 2b)"),
    ("composite-screen", "image_alpha50", "drawImage (step 2b)"),
    ("composite-overlay", "image", "drawImage (step 2b)"),
    ("composite-overlay", "image_alpha50", "drawImage (step 2b)"),
    ("composite-darken", "image", "drawImage (step 2b)"),
    ("composite-darken", "image_alpha50", "drawImage (step 2b)"),
    ("composite-lighten", "image", "drawImage (step 2b)"),
    ("composite-lighten", "image_alpha50", "drawImage (step 2b)"),
    ("composite-color-dodge", "image", "drawImage (step 2b)"),
    (
        "composite-color-dodge",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-color-burn", "image", "drawImage (step 2b)"),
    (
        "composite-color-burn",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-hard-light", "image", "drawImage (step 2b)"),
    (
        "composite-hard-light",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-soft-light", "image", "drawImage (step 2b)"),
    (
        "composite-soft-light",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-difference", "image", "drawImage (step 2b)"),
    (
        "composite-difference",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-exclusion", "image", "drawImage (step 2b)"),
    (
        "composite-exclusion",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-hue", "image", "drawImage (step 2b)"),
    ("composite-hue", "image_alpha50", "drawImage (step 2b)"),
    ("composite-saturation", "image", "drawImage (step 2b)"),
    (
        "composite-saturation",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    ("composite-color", "image", "drawImage (step 2b)"),
    ("composite-color", "image_alpha50", "drawImage (step 2b)"),
    ("composite-luminosity", "image", "drawImage (step 2b)"),
    (
        "composite-luminosity",
        "image_alpha50",
        "drawImage (step 2b)",
    ),
    // One cell of 64: Chromium divides with an approximate reciprocal in
    // `color-dodge` (224.49 becomes 225 there); swb divides exactly
    // (`swb_canvas::composite`, unit test `fills_composite_as_in_chromium`).
    (
        "composite-color-dodge",
        "fill",
        "one cell: Chromium's approximate reciprocal",
    ),
    (
        "composite-color-dodge",
        "put_dst",
        "one cell: Chromium's approximate reciprocal",
    ),
    // The system color `Highlight`: swb's table (`swb_style`, the CSS
    // value) has #b5d5ff; Chromium's canvas parser gives rgba(0, 65, 198,
    // 0.8).
    (
        "fillstyle-parse-and-serialize",
        "Highlight",
        "the system color Highlight",
    ),
    // Chromium scales a canvas up with `image-rendering: auto` by a filter
    // other than bilinear (2 x 2 to 6 x 6: 175 where bilinear gives 170);
    // swb draws it bilinear, as images.
    (
        "canvas-css-render-2x2-to-6x6-auto",
        "pixels",
        "Chromium's filter for scaling up",
    ),
    // No WebGL and no `bitmaprenderer` (not in M18), so a canvas that asked
    // for WebGL gets a 2D context; and the members of later steps are not on
    // the prototype yet.
    (
        "canvas-getcontext",
        "unknown webgl",
        "no WebGL (not in M18)",
    ),
    (
        "canvas-getcontext",
        "unknown webgl2",
        "no WebGL (not in M18)",
    ),
    (
        "canvas-getcontext",
        "unknown bitmaprenderer",
        "no ImageBitmapRenderingContext (not in M18)",
    ),
    (
        "canvas-getcontext",
        "unknown experimental-webgl",
        "no WebGL (not in M18)",
    ),
    (
        "canvas-getcontext",
        "after_webgl_2d",
        "no WebGL (not in M18)",
    ),
    (
        "canvas-getcontext",
        "proto",
        "the members of steps 3 and 4, strokes, shadows and filters",
    ),
    (
        "canvas-getcontext",
        "toDataURL_exists",
        "toDataURL (not in M18)",
    ),
    ("canvas-getcontext", "toBlob_exists", "toBlob (not in M18)"),
    (
        "canvas-getcontext",
        "transferControl",
        "OffscreenCanvas (not in M18)",
    ),
    (
        "canvas-getcontext",
        "captureStream",
        "captureStream (not in M18)",
    ),
];

/// Serves the case page and the case's files.
struct CaseSite {
    html: String,
    files: HashMap<String, Vec<u8>>,
}

impl Fetcher for CaseSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let url = request.url.as_str();
        if url == CASE_PAGE {
            return Ok(html_response(request, 200, self.html.as_bytes().to_vec()));
        }
        let name = url.strip_prefix("file:///").unwrap_or(url);
        Ok(match self.files.get(name) {
            Some(body) => html_response(request, 200, body.clone()),
            None => html_response(request, 404, b"not found".to_vec()),
        })
    }
}

/// The page of `case`, loaded in virtual time.
fn open(case: &Value, results: &Value) -> Page {
    let name = case["name"].as_str().unwrap();
    let files = case["files"]
        .as_object()
        .map(|files| {
            files
                .iter()
                .map(|(file, path)| {
                    let path = repo_root().join(path.as_str().unwrap());
                    (file.clone(), std::fs::read(path).unwrap())
                })
                .collect()
        })
        .unwrap_or_default();
    let mut html = case["html"].as_str().unwrap().to_owned();
    for (_, text) in STRIPPED.iter().filter(|(c, _)| *c == name) {
        assert!(
            html.contains(text),
            "{name}: the stripped text is in the page: {text}"
        );
        html = html.replace(text, "");
    }
    let site = CaseSite { html, files };
    let mut page = new_page(Arc::new(site), 2, viewport_of(results));
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page
}

/// The pixels of a list of the probe's `D()`: `rrggbbaa` words, runs as
/// `word*count`.
fn expand(list: &str) -> Option<Vec<[i32; 4]>> {
    let mut out = Vec::new();
    for word in list.split(' ') {
        let (hex, count) = match word.split_once('*') {
            Some((hex, count)) => (hex, count.parse::<usize>().ok()?),
            None => (word, 1),
        };
        if hex.len() != 8 {
            return None;
        }
        let px = [0, 2, 4, 6].map(|i| i32::from_str_radix(&hex[i..i + 2], 16).unwrap_or(-999));
        out.extend(std::iter::repeat_n(px, count));
    }
    Some(out)
}

/// True if `got` equals `want`: numbers within [`NUMBER_TOLERANCE`], pixel
/// lists within `list_tolerance` per channel.
fn same(got: &Value, want: &Value, list_tolerance: i32) -> bool {
    match (got, want) {
        (Value::Number(a), Value::Number(b)) => {
            (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() <= NUMBER_TOLERANCE
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y, list_tolerance))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && b.iter()
                    .all(|(k, v)| a.get(k).is_some_and(|g| same(g, v, list_tolerance)))
        }
        (Value::String(swb), Value::String(chromium)) if swb != chromium && list_tolerance > 0 => {
            // Compared premultiplied: the straight color of a pixel of
            // alpha 1 is coarse.
            let premultiplied = |px: &[i32; 4]| {
                [
                    px[0] * px[3] / 255,
                    px[1] * px[3] / 255,
                    px[2] * px[3] / 255,
                    px[3],
                ]
            };
            match (expand(swb), expand(chromium)) {
                (Some(ours), Some(theirs)) => {
                    ours.len() == theirs.len()
                        && ours.iter().zip(&theirs).all(|(one, other)| {
                            let (one, other) = (premultiplied(one), premultiplied(other));
                            one.iter()
                                .zip(&other)
                                .all(|(u, v)| (u - v).abs() <= list_tolerance)
                        })
                }
                _ => false,
            }
        }
        _ => got == want,
    }
}

/// The departure of `key` of `case` (or of the whole case), if listed.
fn departure(case: &str, key: &str) -> Option<usize> {
    DEPARTURES
        .iter()
        .position(|(c, k, _)| *c == case && (*k == "*" || *k == key))
}

/// The outcome of one case: failures, and the departures that still differ.
struct Outcome {
    failures: Vec<String>,
    departing: Vec<usize>,
    /// The indices of the points of [`PIXEL_DEPARTURES`] that still differ.
    departing_points: Vec<usize>,
}

/// Notes a value that differs from Chromium's (`differs`): the departure
/// that it is, or a failure.
fn note(
    out: &mut Outcome,
    departure: Option<usize>,
    differs: bool,
    failure: impl FnOnce() -> String,
) {
    if !differs {
        return;
    }
    match departure {
        Some(d) => out.departing.push(d),
        None => out.failures.push(failure()),
    }
}

/// Compares the result object of a `js` row key by key.
fn js_row(name: &str, row: usize, got: &Value, want: &Value, out: &mut Outcome) {
    let Some(want_keys) = want.as_object() else {
        let differs = !same(got, want, 0);
        note(out, departure(name, "R"), differs, || {
            format!("{name} #{row} js R: swb {got}, Chromium {want}")
        });
        return;
    };
    for (key, value) in want_keys {
        let tolerance = LIST_TOLERANCES
            .iter()
            .find(|(c, k, _)| *c == name && *k == key.as_str())
            .map_or(0, |t| t.2);
        let g = got.get(key).unwrap_or(&Value::Null);
        let differs = !same(g, value, tolerance);
        note(out, departure(name, key), differs, || {
            format!("{name} #{row} js R.{key}: swb {g}, Chromium {value}")
        });
    }
}

/// The outcome of one case.
fn run_case(case: &Value, results: &Value) -> Outcome {
    let name = case["name"].as_str().unwrap();
    let mut page = open(case, results);
    let rows = results["results"].as_array().unwrap();
    let mut out = Outcome {
        failures: Vec::new(),
        departing: Vec::new(),
        departing_points: Vec::new(),
    };
    let mut shot: Option<Pixmap> = None;
    for (row, result) in rows.iter().enumerate() {
        match result["kind"].as_str().unwrap() {
            "js" => {
                shot = None;
                let expression = result["label"].as_str().unwrap();
                let got = answer(&mut page, expression);
                js_row(name, row, &got, &result["value"], &mut out);
            }
            "boxes" => {
                let failure = probe_rows::box_row(name, row, &mut page, result, BOX_TOLERANCE);
                record(name, "boxes", failure, &mut out);
            }
            "pixels" => {
                let pixmap = shot.get_or_insert_with(|| page.screenshot(true).unwrap());
                // The probe tool rounds the corner of the area half to even
                // (Python's `round`): a canvas at y = 0.5 has its area at 0.
                let mut result = result.clone();
                for i in 0..2 {
                    let v = result["area"][i].as_f64().unwrap().round_ties_even();
                    result["area"][i] = Value::from(v);
                }
                for (i, d) in PIXEL_DEPARTURES.iter().enumerate() {
                    let differs = d.0 == name
                        && probe_rows::pixels_row(name, row, pixmap, &result, |point, _| {
                            (point == d.1).then_some(PIXEL_TOLERANCE)
                        })
                        .is_some();
                    if differs {
                        out.departing_points.push(i);
                    }
                }
                let failure = probe_rows::pixels_row(name, row, pixmap, &result, |point, _| {
                    let departs = PIXEL_DEPARTURES.iter().any(|d| d.0 == name && d.1 == point);
                    (!departs).then_some(PIXEL_TOLERANCE)
                });
                record(name, "pixels", failure, &mut out);
            }
            other => out
                .failures
                .push(format!("{name} #{row}: unknown kind {other}")),
        }
    }
    out
}

/// Records the failure of a row of kind `kind`, or the departure that it is.
fn record(name: &str, kind: &str, failure: Option<String>, out: &mut Outcome) {
    match (departure(name, kind), failure) {
        (Some(d), Some(_)) => out.departing.push(d),
        (None, Some(f)) => out.failures.push(f),
        _ => {}
    }
}

#[test]
fn canvas_2d_probe_cases_match_chromium_but_the_departures() {
    let cases = load_cases(
        "tools/probes/canvas-2d.json",
        include_str!("data/canvas-2d.json"),
    );
    let mut failures = Vec::new();
    let mut departing = vec![false; DEPARTURES.len()];
    let mut departing_points = vec![false; PIXEL_DEPARTURES.len()];
    let mut equal = 0;
    for chunk in cases.chunks(24) {
        let runs = on_page_threads(chunk.iter().map(|&(case, results)| {
            move || {
                let name = case["name"].as_str().unwrap().to_owned();
                (name, run_case(case, results))
            }
        }));
        for (_, outcome) in runs {
            if outcome.failures.is_empty() && outcome.departing.is_empty() {
                equal += 1;
            }
            failures.extend(outcome.failures);
            for d in outcome.departing {
                departing[d] = true;
            }
            for d in outcome.departing_points {
                departing_points[d] = true;
            }
        }
    }
    eprintln!(
        "canvas-2d.json: {equal} of {} cases equal to Chromium",
        cases.len()
    );
    let fixed: Vec<String> = DEPARTURES
        .iter()
        .zip(&departing)
        .filter(|(_, d)| !**d)
        .map(|((c, k, _), _)| format!("{c} {k}"))
        .chain(
            PIXEL_DEPARTURES
                .iter()
                .zip(&departing_points)
                .filter(|(_, d)| !**d)
                .map(|((c, p, _), _)| format!("{c} {p:?}")),
        )
        .collect();
    assert!(
        failures.is_empty() && fixed.is_empty(),
        "rows that differ ({}):\n{}\ndepartures that are equal to Chromium now: {fixed:?}",
        failures.len(),
        failures.join("\n")
    );
}
