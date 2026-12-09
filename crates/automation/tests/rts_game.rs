//! The strategy game (target 13, `fixtures/js/senko-rts`) against Chromium (M19 step 4a): the cases
//! of `tools/probes/rts-game.json` with the answers of Chromium 148
//! (`crates/engine/tests/data/rts-game.json`; four equal runs).
//!
//! Each case page is the game's HTML with the edits of the probe file (the fonts become local
//! files, the init script `tools/probes/rts-init.js` comes first: it makes the frames,
//! `performance.now`, the page timers and `Math.random` depend only on the number of frames) over
//! `file:`, runs in virtual time and takes the case's steps through `swb_automation::run_steps`: the
//! `wait`, `eval`, `click`, `hover`, `type`, `key`, ... steps of the probe tool, the keys and the
//! mouse through swb's own input path. The test lives in `swb-automation` for that reason: the step
//! runner is there.
//!
//! The rows run in order. The `__snaps` row, which every case ends with, is compared snapshot by
//! snapshot: the game's `state` (screen, selection, resources, every unit's position, the panels of
//! the interface, the focus, ...) exactly; the FNV-1a `hash` of the two canvases exactly; for the
//! snapshots of level 2 also the `grid` (the points at the middle of each square of 32 px, of 8 px
//! for the minimap) and the `blocks` (the mean colour of each 64 or 16 px block) per channel. The
//! other `js` rows are compared exactly; `pixels` rows are the screenshot's points under an element.
//!
//! What differs from Chromium is in [`DEPARTURES`]: a rule for the rows of a case that says what
//! may differ (the hash, the grid and the block means up to a largest difference per channel) and
//! why. The largest differences are the measured maxima: the test fails if a row differs more, and
//! also if no row of the rule reaches the maximum or still differs in the way that the rule lists
//! (the rule is out of date: tighten it or remove it). `SWB_RTS_REPORT=1` prints the measure of
//! every row and does not fail; `SWB_RTS_CASES=a,b` runs only those cases; `SWB_RTS_WORKERS=n`
//! sets the number of cases that run at once.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use swb_engine::{ClockMode, Page, PageClock, Size, Url};
use swb_net::{Fetcher, Headers, NetError, Request, Response};

use common::{answer, console_errors, html_response, repo_root};

/// The address of a case's page.
const CASE_PAGE: &str = "file:///case.html";

/// The largest difference of a number in the `state` of a snapshot (the game's values are rounded
/// to 3 decimals).
const NUMBER_TOLERANCE: f64 = 1e-9;

/// How a row of a case differs from Chromium's answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Measure {
    /// The game's state differs (or the row did not answer).
    state: bool,
    /// The hash of a canvas differs.
    hash: bool,
    /// The largest difference of a channel at the grid points of the canvases.
    grid: i32,
    /// The largest difference of a channel of the block means of the canvases.
    blocks: i32,
    /// The largest difference of a channel at the points of a `pixels` row (the screenshot).
    page: i32,
}

/// A rule for the rows of a case that differ from Chromium: the pixels, never the game's state.
struct Departure {
    /// The case (the rule covers all its rows).
    case: &'static str,
    /// The hash of a canvas may differ.
    hash: bool,
    /// The largest difference of a channel at the grid points of the canvases.
    grid: i32,
    /// The largest difference of a channel of the block means of the canvases.
    blocks: i32,
    /// The largest difference of a channel at the points of the `pixels` rows.
    page: i32,
}

/// A rule for a case whose state is exact and whose pixels differ a little.
const fn rule(case: &'static str, hash: bool, grid: i32, blocks: i32, page: i32) -> Departure {
    Departure {
        case,
        hash,
        grid,
        blocks,
        page,
    }
}

/// The rules for the rows that differ from Chromium; the state of every case is exact.
///
/// Why the canvases differ (`hash`, `grid` and `blocks`): the hash differs in every case, since a
/// canvas of 800 x 368 px has the strokes, arcs and ellipses of the game (grass blades, outlines,
/// the selection ellipses, health bars) and their anti-aliased coverage is swb's, not Chromium's
/// (ADR 0052 "Departures"; ADR 0051 section 10 for the edges of fills). A grid point on such an
/// edge shows the difference at its full size (up to 11 levels in these frames; in
/// `camera-arrow-keys` and `camera-minimap` no grid point is on an edge, but the hash differs); the
/// mean of a block (64 px; 16 px for the minimap) differs by 1 level. The largest grid
/// differences are in `keys-control-groups` (11: the selection ellipses and health bars of
/// the groups) and `build-farm` (7: the ghost and the site of the farm).
///
/// Why the `pixels` rows differ (`page`): their points are on the edges of glyphs (the text of the
/// interface has swb's coverage of the same web fonts), on the dither of gradients (Chromium
/// dithers the gradients of the console and the bars, swb does not, the M18 backlog "Canvas 2D
/// gradient dither" and ADR 0053) and on the edges of the icons (images of the game's canvases,
/// scaled by CSS). The largest are glyph edges of the messages (49) and of the panels (17 to 38).
/// The title card, the top bar and the command card, which have no glyph under a point at rest,
/// differ by 8 or less.
const DEPARTURES: &[Departure] = &[
    rule("title-default-96", true, 5, 1, 8),
    rule("title-seed-field", true, 4, 1, 0),
    rule("title-size-wildlife", true, 3, 1, 0),
    rule("title-help-back", true, 5, 1, 17),
    rule("start-first-frames", true, 4, 1, 38),
    rule("select-click-unit-building", true, 4, 1, 17),
    rule("select-shift-add-remove", true, 4, 1, 17),
    rule("select-box-drag", true, 4, 1, 3),
    rule("select-double-click", true, 4, 1, 17),
    rule("select-escape-clears", true, 4, 1, 0),
    rule("gather-gold", true, 4, 1, 19),
    rule("gather-wood", true, 4, 1, 15),
    rule("gather-target-command", true, 4, 1, 49),
    rule("build-place-cancel", true, 4, 1, 49),
    rule("build-requirements", true, 4, 1, 49),
    rule("build-farm", true, 7, 1, 17),
    rule("build-barracks", true, 4, 1, 15),
    rule("train-worker-queue-rally", true, 4, 1, 19),
    rule("train-footman-barracks", true, 4, 1, 17),
    rule("camera-arrow-keys", true, 0, 1, 0),
    rule("camera-middle-drag", true, 6, 1, 0),
    rule("camera-minimap", true, 0, 1, 0),
    rule("camera-minimap-rightclick", true, 4, 1, 0),
    rule("camera-edge-scroll", true, 1, 1, 0),
    rule("keys-control-groups", true, 11, 1, 49),
    rule("keys-idle-and-center", true, 3, 1, 0),
    rule("keys-pause", true, 4, 1, 0),
    rule("keys-menu", true, 4, 1, 0),
    rule("keys-help", true, 4, 1, 17),
    rule("keys-command-hotkeys", true, 4, 1, 17),
    rule("hover-cursor", true, 4, 1, 0),
    rule("hover-tooltip", true, 4, 1, 17),
    rule("ff-frames", true, 4, 1, 0),
    rule("ff-fast", true, 4, 1, 0),
];

/// Serves the case page and the case's files, with the type that their extension says.
struct CaseSite {
    html: String,
    files: HashMap<String, Vec<u8>>,
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("js") => "text/javascript",
        Some("woff2") => "font/woff2",
        _ => "text/html",
    }
}

impl Fetcher for CaseSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let url = request.url.as_str();
        // The icons of the game are `data:` URLs of PNG images (`toDataURL`) in a style sheet.
        if let Some((mime, payload)) = url
            .strip_prefix("data:")
            .and_then(|rest| rest.split_once(";base64,"))
        {
            let body = data_encoding::BASE64
                .decode(payload.as_bytes())
                .unwrap_or_default();
            let headers: Headers = [("content-type", mime)].into_iter().collect();
            return Ok(Response {
                url: request.url.clone(),
                status: 200,
                headers,
                body,
                redirected: false,
            });
        }
        let without_query = url.split('?').next().unwrap_or(url);
        if without_query == CASE_PAGE {
            return Ok(html_response(request, 200, self.html.as_bytes().to_vec()));
        }
        let name = without_query.strip_prefix("file:///").unwrap_or(url);
        Ok(match self.files.get(name) {
            Some(body) => {
                let headers: Headers = [("content-type", content_type(name))].into_iter().collect();
                Response {
                    url: request.url.clone(),
                    status: 200,
                    headers,
                    body: body.clone(),
                    redirected: false,
                }
            }
            None => html_response(request, 404, b"not found".to_vec()),
        })
    }
}

/// The page of a case: its own `html`, or the file of the probe file with the edits.
fn case_html(probe: &Value, case: &Value) -> String {
    if let Some(html) = case["html"].as_str() {
        return html.to_owned();
    }
    let path = repo_root().join(probe["html_file"].as_str().unwrap());
    let mut html = std::fs::read_to_string(path).unwrap();
    for edit in probe["html_replace"].as_array().unwrap() {
        let (old, new) = (edit[0].as_str().unwrap(), edit[1].as_str().unwrap());
        assert_eq!(
            html.matches(old).count(),
            1,
            "the edit {old:?} must match once"
        );
        html = html.replace(old, new);
    }
    html
}

/// The page of `case`, loaded in virtual time.
fn open(probe: &Value, case: &Value, results: &Value) -> Page {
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
    let site = CaseSite {
        html: case_html(probe, case),
        files,
    };
    let viewport = results["viewport"].as_array().unwrap();
    let size = Size::new(
        viewport[0].as_f64().unwrap() as f32,
        viewport[1].as_f64().unwrap() as f32,
    );
    let config = swb_engine::PageConfig {
        fetcher: Arc::new(site),
        notify: Arc::new(|| {}),
        network_threads: 2,
        scripts_allowed: true,
    };
    let mut page = Page::new(config, swb_engine::FontContext::for_tests(), size, 1.0);
    page.isolate_media(Duration::ZERO);
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page
}

/// The differences of the game's `state` objects, by path.
fn state_differences(path: &str, got: &Value, want: &Value, out: &mut Vec<String>) {
    match (got, want) {
        (Value::Number(a), Value::Number(b)) => {
            if (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() > NUMBER_TOLERANCE {
                out.push(format!("{path}: swb {a}, Chromium {b}"));
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                state_differences(&format!("{path}[{i}]"), x, y, out);
            }
        }
        (Value::Object(a), Value::Object(b)) if a.len() == b.len() => {
            for (key, y) in b {
                let x = a.get(key).unwrap_or(&Value::Null);
                state_differences(&format!("{path}.{key}"), x, y, out);
            }
        }
        _ if got == want => {}
        _ => out.push(format!("{path}: swb {got}, Chromium {want}")),
    }
}

/// The largest difference of a channel between two lists of colours (`rrggbb` per point), or
/// `None` if they are not both of one length.
fn color_difference(got: &Value, want: &Value) -> Option<i32> {
    let (got, want) = (got.as_str()?.as_bytes(), want.as_str()?.as_bytes());
    if got.len() != want.len() {
        return None;
    }
    let byte = |text: &[u8], i: usize| -> Option<i32> {
        let pair = std::str::from_utf8(text.get(i..i + 2)?).ok()?;
        Some(i32::from(u8::from_str_radix(pair, 16).ok()?))
    };
    let mut largest = 0;
    for i in (0..got.len()).step_by(2) {
        largest = largest.max((byte(got, i)? - byte(want, i)?).abs());
    }
    Some(largest)
}

/// The largest difference of the colour lists of `key` (`grid` or `blocks`: one list for each
/// canvas) of a snapshot; 0 if Chromium's has none, -1 (and a note) if swb's is missing.
fn colors(key: &str, label: &str, got: &Value, want: &Value, notes: &mut Vec<String>) -> i32 {
    let Some(want) = want.get(key).and_then(Value::as_array) else {
        return 0;
    };
    let mut largest = 0;
    for (canvas, want) in want.iter().enumerate() {
        let Some(difference) = color_difference(&got[key][canvas], want) else {
            notes.push(format!(
                "{label}: {key}[{canvas}] is missing or of another size"
            ));
            return -1;
        };
        if difference > 0 {
            notes.push(format!("{label}: {key}[{canvas}] differs by {difference}"));
        }
        largest = largest.max(difference);
    }
    largest
}

/// The measure of the `__snaps` row: the snapshots in order.
fn measure_snaps(got: &Value, want: &Value, notes: &mut Vec<String>) -> Measure {
    let (Some(got_list), Some(want_list)) = (got.as_array(), want.as_array()) else {
        notes.push(format!("swb answered {got}"));
        return Measure {
            state: true,
            hash: true,
            grid: -1,
            blocks: -1,
            page: 0,
        };
    };
    let mut measure = Measure::default();
    if got_list.len() != want_list.len() {
        notes.push(format!(
            "swb has {} snapshots, Chromium {}",
            got_list.len(),
            want_list.len()
        ));
        measure.state = true;
    }
    for (got, want) in got_list.iter().zip(want_list) {
        let label = want["label"].as_str().unwrap_or("?");
        let mut differences = Vec::new();
        state_differences("state", &got["state"], &want["state"], &mut differences);
        if !differences.is_empty() {
            measure.state = true;
            notes.push(format!(
                "{label}: {}",
                differences
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if want.get("hash").is_some() && got["hash"] != want["hash"] {
            measure.hash = true;
            notes.push(format!(
                "{label}: hash swb {}, Chromium {}",
                got["hash"], want["hash"]
            ));
        }
        let grid = colors("grid", label, got, want, notes);
        let blocks = colors("blocks", label, got, want, notes);
        measure.grid = if grid < 0 || measure.grid < 0 {
            -1
        } else {
            measure.grid.max(grid)
        };
        measure.blocks = if blocks < 0 || measure.blocks < 0 {
            -1
        } else {
            measure.blocks.max(blocks)
        };
    }
    measure
}

/// What a `js` row's value is, as measured against Chromium's.
fn measure_js(label: &str, got: &Value, want: &Value, notes: &mut Vec<String>) -> Measure {
    if label == "__snaps" {
        return measure_snaps(got, want, notes);
    }
    let equal = got == want;
    if !equal {
        notes.push(format!("swb {got}, Chromium {want}"));
    }
    Measure {
        state: !equal,
        ..Measure::default()
    }
}

/// The largest difference of a channel of a `pixels` row (the screenshot's pixels under the area).
fn measure_pixels(page: &mut Page, result: &Value, notes: &mut Vec<String>) -> Measure {
    // The icons are CSS backgrounds of data: URLs, which the loader hands over in a pump of
    // its own: let the page settle before the screenshot.
    page.wait_until_idle(Duration::from_millis(1), Duration::from_secs(5));
    let pixmap = page.screenshot(true).unwrap();
    // The probe tool rounds the corner of the area half to even (Python's `round`).
    let area: Vec<f64> = result["area"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap().round_ties_even())
        .collect();
    let mut largest = 0;
    let mut differing = Vec::new();
    let mut total = 0;
    for (point, want) in result["points"]
        .as_array()
        .unwrap()
        .iter()
        .zip(result["pixels"].as_array().unwrap())
    {
        let x = area[0] as i64 + point[0].as_i64().unwrap();
        let y = area[1] as i64 + point[1].as_i64().unwrap();
        let got = match (u32::try_from(x), u32::try_from(y)) {
            (Ok(x), Ok(y)) => {
                let p = pixmap.pixel(x, y).unwrap().demultiply();
                [
                    i32::from(p.red()),
                    i32::from(p.green()),
                    i32::from(p.blue()),
                ]
            }
            _ => [255, 255, 255],
        };
        let want: Vec<i32> = want
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap() as i32)
            .collect();
        let difference = got
            .iter()
            .zip(&want)
            .map(|(a, b)| (a - b).abs())
            .max()
            .unwrap_or(0);
        total += 1;
        if difference > 0 {
            differing.push((
                difference,
                format!("pixel {point} swb {got:?}, Chromium {want:?}"),
            ));
        }
        largest = largest.max(difference);
    }
    // The report: how many points differ by how much, and the largest ones.
    let over = |n: i32| differing.iter().filter(|d| d.0 > n).count();
    notes.push(format!(
        "{total} points: {} differ, {} by more than 2, {} by more than 16",
        differing.len(),
        over(2),
        over(16)
    ));
    differing.sort_by_key(|d| std::cmp::Reverse(d.0));
    notes.extend(differing.into_iter().take(5).map(|d| d.1));
    Measure {
        page: largest,
        ..Measure::default()
    }
}

/// One row of a case: its measure and what differs (for the report).
struct Row {
    index: usize,
    label: String,
    measure: Measure,
    notes: Vec<String>,
}

/// The steps of the case with a frame's time after each input: Playwright's input call returns
/// after a round trip to the browser, in which Chromium runs a frame (the rendering update: the
/// hover state after a change under the pointer, the focus fixup rule); in virtual time nothing
/// passes between two steps, so the test lets a frame (17 ms of page time) pass after the
/// input steps. The game's own frames are the init script's, not those of the browser, so its
/// state does not depend on it.
fn with_frames(steps: &[Value]) -> Vec<Value> {
    const INPUTS: [&str; 10] = [
        "click",
        "dblclick",
        "rightclick",
        "middleclick",
        "hover",
        "key",
        "keydown",
        "keyup",
        "type",
        "wheel",
    ];
    let mut out = Vec::new();
    for step in steps {
        out.push(step.clone());
        if INPUTS.iter().any(|input| step.get(*input).is_some()) {
            out.push(serde_json::json!({ "wait": 17 }));
        }
    }
    out
}

/// The rows of one case: the steps, then each row of Chromium's answer in order.
fn run_case(probe: &Value, case: &Value, results: &Value) -> Result<Vec<Row>, String> {
    let mut page = open(probe, case, results);
    let steps = with_frames(case["steps"].as_array().map_or(&[], Vec::as_slice));
    swb_automation::run_steps(&mut page, &steps)?;
    let mut rows = Vec::new();
    for (index, result) in results["results"].as_array().unwrap().iter().enumerate() {
        let mut notes = Vec::new();
        let label = result["label"].as_str().unwrap().to_owned();
        let measure = match result["kind"].as_str().unwrap() {
            "js" => {
                let got = answer(&mut page, &label);
                measure_js(&label, &got, &result["value"], &mut notes)
            }
            "pixels" => measure_pixels(&mut page, result, &mut notes),
            other => return Err(format!("unknown row kind {other}")),
        };
        rows.push(Row {
            index,
            label,
            measure,
            notes,
        });
    }
    // A console error is a difference: Chromium's run of the cases has none, and a limit of the
    // scripts shows here.
    let errors = console_errors(&page);
    if !errors.is_empty() {
        rows.push(Row {
            index: rows.len(),
            label: "console errors".to_owned(),
            measure: Measure {
                state: true,
                ..Measure::default()
            },
            notes: errors,
        });
    }
    Ok(rows)
}

/// How many times a case that reached a limit of the scripts runs again.
const LIMIT_RETRIES: usize = 3;

/// True if a row of the case did not answer because the scripts of the page reached a limit
/// (a task over its time, a promise that did not settle, the scripts of the document stopped).
/// Only error answers and console errors count: a wrong value never causes a retry.
fn reached_a_limit(rows: &Result<Vec<Row>, String>) -> bool {
    let limit = |note: &str| {
        note.contains("terminated")
            || note.contains("did not settle")
            || note.contains("stopped")
            || note.contains("time limit")
    };
    match rows {
        // A step that failed on a limit.
        Err(error) => limit(error),
        Ok(rows) => rows.iter().any(|row| {
            row.notes.iter().any(|note| {
                let error =
                    row.label == "console errors" || note.starts_with("swb answered \"error:");
                error && limit(note)
            })
        }),
    }
}

/// The rule of a case, if listed.
fn departure(case: &str) -> Option<usize> {
    DEPARTURES.iter().position(|d| d.case == case)
}

/// What a rule has seen in its rows: the maxima and whether the hash differed.
#[derive(Clone, Copy, Default)]
struct Seen {
    hash: bool,
    grid: i32,
    blocks: i32,
    page: i32,
    rows: usize,
}

/// The failure of a row against its rule (or against no rule: it must be exact).
fn row_failure(rule: Option<&Departure>, m: &Measure) -> Option<String> {
    let (hash, grid, blocks, page) =
        rule.map_or((false, 0, 0, 0), |d| (d.hash, d.grid, d.blocks, d.page));
    let mut over = Vec::new();
    if m.page > page {
        over.push(format!("the page pixels ({} > {page})", m.page));
    }
    if m.state {
        over.push("the state".to_owned());
    }
    if m.hash && !hash {
        over.push("the hash".to_owned());
    }
    if m.grid > grid || m.grid < 0 {
        over.push(format!("the grid ({} > {grid})", m.grid));
    }
    if m.blocks > blocks || m.blocks < 0 {
        over.push(format!("the blocks ({} > {blocks})", m.blocks));
    }
    (!over.is_empty()).then(|| over.join(", "))
}

/// The cases that `just check` runs: one for each works item of M19 (title, start, selection,
/// gather, build, train, minimap, keys) and the two that need the focus fixup rule and the F-keys.
/// The other cases run in the ignored test (`SUBSET_ONLY` false there). See docs/testing.md.
const SUBSET: &[&str] = &[
    "init-script-contract",
    "title-default-96",
    "start-first-frames",
    "select-box-drag",
    "gather-gold",
    "build-farm",
    "train-worker-queue-rally",
    "camera-minimap",
    "keys-menu",
    "keys-command-hotkeys",
];

#[test]
fn the_strategy_game_matches_chromium_but_the_departures() {
    check_cases(true);
}

/// Every case of the file: `cargo test -p swb-automation --test rts_game -- --ignored`.
#[test]
#[ignore = "all 35 cases take about 3 minutes; `just check` runs one for each works item"]
fn every_case_of_the_strategy_game_matches_chromium_but_the_departures() {
    check_cases(false);
}

/// Runs the cases of the file (the subset, or all; or those of `SWB_RTS_CASES`) and checks them.
#[allow(clippy::too_many_lines)]
fn check_cases(subset_only: bool) {
    let probe: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("tools/probes/rts-game.json")).unwrap(),
    )
    .unwrap();
    let answers: Value =
        serde_json::from_str(include_str!("../../engine/tests/data/rts-game.json")).unwrap();
    let only: Option<Vec<String>> = std::env::var("SWB_RTS_CASES")
        .ok()
        .map(|list| list.split(',').map(str::to_owned).collect());
    let report = std::env::var_os("SWB_RTS_REPORT").is_some();
    let cases: Vec<(&Value, &Value)> = answers["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| match &only {
            Some(only) => only.iter().any(|n| a["name"] == *n),
            None => !subset_only || SUBSET.iter().any(|n| a["name"] == *n),
        })
        .map(|answer| {
            let case = probe["cases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == answer["name"])
                .unwrap_or_else(|| panic!("no case {}", answer["name"]));
            (case, answer)
        })
        .collect();
    // A case boots the game (0.4 s of one core in release) and then runs frames: the cases are
    // independent, so several run at once. `SWB_RTS_WORKERS=n` changes the number.
    let workers = std::env::var("SWB_RTS_WORKERS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get().min(4)));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let outcomes = std::sync::Mutex::new(Vec::new());
    let started_all = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            std::thread::Builder::new()
                .stack_size(16 << 20)
                .spawn_scoped(scope, || {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(&(case, results)) = cases.get(i) else {
                            break;
                        };
                        let started = Instant::now();
                        let name = case["name"].as_str().unwrap().to_owned();
                        let mut rows = run_case(&probe, case, results);
                        // The limits of a script are real time (5 s for a task, 30 s for the
                        // long tasks of a document): on a machine that is busy a case can reach
                        // them. A case that did runs again, `LIMIT_RETRIES` times at most.
                        for again in 1..=LIMIT_RETRIES {
                            if !reached_a_limit(&rows) {
                                break;
                            }
                            eprintln!("{name}: a script limit was reached; run {again} again");
                            rows = run_case(&probe, case, results);
                        }
                        eprintln!("{name}: {:.1} s", started.elapsed().as_secs_f64());
                        outcomes.lock().unwrap().push((i, name, rows));
                    }
                })
                .unwrap();
        }
    });
    let mut outcomes = outcomes.into_inner().unwrap();
    outcomes.sort_by_key(|(i, _, _)| *i);
    let mut failures = Vec::new();
    let mut seen = vec![Seen::default(); DEPARTURES.len()];
    let mut equal = 0;
    for (_, name, rows) in &outcomes {
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let mut all_exact = true;
        for row in rows {
            if report {
                eprintln!(
                    "{name} #{} {:?}: {:?} {}",
                    row.index,
                    row.label.chars().take(40).collect::<String>(),
                    row.measure,
                    row.notes.join(" | ")
                );
            }
            all_exact &= row.measure == Measure::default();
            let rule = departure(name);
            if let Some(d) = rule {
                let s = &mut seen[d];
                s.hash |= row.measure.hash;
                s.grid = s.grid.max(row.measure.grid);
                s.blocks = s.blocks.max(row.measure.blocks);
                s.page = s.page.max(row.measure.page);
                s.rows += 1;
            }
            if let Some(over) = row_failure(rule.map(|d| &DEPARTURES[d]), &row.measure) {
                failures.push(format!(
                    "{name} #{} {:?}: differs in {over}: {}",
                    row.index,
                    row.label.chars().take(60).collect::<String>(),
                    row.notes.join(" | ")
                ));
            }
        }
        if all_exact {
            equal += 1;
        }
    }
    eprintln!(
        "rts-game.json: {equal} of {} cases equal to Chromium; wall time {:.0} s on {workers} threads",
        outcomes.len(),
        started_all.elapsed().as_secs_f64()
    );
    if report {
        return;
    }
    let mut stale = Vec::new();
    for (d, s) in DEPARTURES.iter().zip(&seen) {
        let ran = outcomes.iter().any(|(_, name, _)| name == d.case);
        let as_listed =
            s.hash == d.hash && s.grid == d.grid && s.blocks == d.blocks && s.page == d.page;
        if ran && (s.rows == 0 || !as_listed) {
            stale.push(format!(
                "{}: listed hash {} grid {} blocks {} page {}; seen hash {} grid {} blocks {} page {} in {} rows",
                d.case, d.hash, d.grid, d.blocks, d.page, s.hash, s.grid, s.blocks, s.page, s.rows
            ));
        }
    }
    assert!(
        failures.is_empty() && stale.is_empty(),
        "rows that differ ({}):\n{}\ndepartures that are not as listed now:\n{}",
        failures.len(),
        failures.join("\n"),
        stale.join("\n")
    );
}
