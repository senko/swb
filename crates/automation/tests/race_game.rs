//! The racing game (target 12, `fixtures/js/super-on-and-off-road`) against Chromium (M18 step 5,
//! ADR 0051): the cases of `tools/probes/race-game.json` with the answers of Chromium 148
//! (`crates/engine/tests/data/race-game.json`; three equal runs).
//!
//! Each case page is built from the case's `html` and `files` (the game's 17 scripts, the pixel
//! font and the init script `tools/probes/race-init.js`, which makes the frames, `performance.now`
//! and `Math.random` depend only on the number of frames) over `file:`, runs in virtual time with
//! the case's `now` and time zone, and takes the case's steps through `swb_automation::run_steps`:
//! the `wait`, `eval`, `key`, `keydown` and `keyup` steps of the probe tool, the keys through swb's
//! own input path (`menu-real-keys-to-race` and the `real-keys-*` cases). The test lives in
//! `swb-automation` for that reason: the step runner is there.
//!
//! The rows run in order. A `js` row that returns the probe's `__look` object is compared in
//! parts: the `state` (screen, selection, time, every car's position and speed, ...) exactly; the
//! FNV-1a `hash` of the 480 x 300 canvas exactly; for `__lookg` also the `grid` (540 sample points)
//! and the `blocks` (the mean colour of each 20 x 20 block) per channel. The other `js` rows are
//! compared exactly. `pixels` and `boxes` rows are the screenshot under the canvas and the canvas
//! element's box.
//!
//! What differs from Chromium is in [`DEPARTURES`]: a rule for the rows of a case that says what
//! may differ (the hash, the grid and the block means up to a largest difference per channel) and
//! why. The largest differences are the measured maxima: the test fails if a row differs more, and
//! also if no row of the rule reaches the maximum or still differs in the way that the rule lists
//! (the rule is out of date: tighten it or remove it). `SWB_RACE_REPORT=1` prints the measure of
//! every row and does not fail; `SWB_RACE_CASES=a,b` runs only those cases.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use swb_engine::{ClockMode, Page, PageClock, Size, TimeZone, Url};
use swb_net::{Fetcher, NetError, Request, Response};

use common::{html_response, repo_root};

/// The address of a case's page (the query of the case follows it).
const CASE_PAGE: &str = "file:///case.html";

/// The largest difference of a number in the `state` of a row (the game rounds to 3 decimals).
const NUMBER_TOLERANCE: f64 = 1e-9;

/// The largest difference of an edge of a `boxes` row.
const BOX_TOLERANCE: f64 = 0.5;

/// How a row of a case differs from Chromium's answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Measure {
    /// The game's state differs (or the row did not answer).
    state: bool,
    /// The hash of the canvas differs.
    hash: bool,
    /// The largest difference of a channel at the grid's points or at the points of a `pixels` row.
    grid: i32,
    /// The largest difference of a channel of the block means.
    blocks: i32,
}

/// A rule for rows that differ from Chromium.
struct Departure {
    /// The case.
    case: &'static str,
    /// The rows (numbers in the case's answer), or all rows if empty.
    rows: &'static [usize],
    /// The state may differ.
    state: bool,
    /// The hash may differ.
    hash: bool,
    /// The largest difference of a channel of the grid that a row has.
    grid: i32,
    /// The largest difference of a channel of the block means that a row has.
    blocks: i32,
    /// Why swb differs.
    why: &'static str,
}

/// Why the canvas pixels of every case differ from Chromium's by a little: the edges of the
/// anti-aliased shapes (the car shadows and the wheels are ellipses and arcs: about 440 pixels of
/// a frame, up to 9 levels; swb's coverage is not Chromium's, ADR 0051 section 10). The game's
/// state is exact in every case, and so are the gradients (ADR 0051 section 14).
const PIXELS: &str = "anti-aliased edges of curves";

/// A rule for all rows of a case whose state is exact and whose pixels differ a little: the hash
/// of the canvas differs in some row, and the 540 grid points and the block means differ by at
/// most `grid` and `blocks` levels (the measured maxima).
const fn pixels(case: &'static str, hash: bool, grid: i32, blocks: i32) -> Departure {
    Departure {
        case,
        rows: &[],
        state: false,
        hash,
        grid,
        blocks,
        why: PIXELS,
    }
}

/// The rules for the rows that differ from Chromium.
const DEPARTURES: &[Departure] = &[
    pixels("loading-default-step", true, 0, 1),
    pixels("loading-slow-step-5ms", true, 2, 1),
    pixels("loading-slow-step-2ms", true, 1, 0),
    pixels("title-frames", true, 1, 1),
    pixels("title-frames-page-pixels", true, 1, 1),
    pixels("menu-down-up", true, 4, 1),
    pixels("menu-wasd", true, 1, 1),
    pixels("menu-race-row-kind", true, 2, 1),
    pixels("menu-track-row-switch", true, 1, 1),
    pixels("menu-driver-rename", true, 2, 1),
    pixels("menu-high-scores", true, 3, 1),
    pixels("menu-almanac-profile-rows", true, 4, 1),
    pixels("menu-present-view", true, 3, 1),
    pixels("menu-keys-m-n-l", true, 4, 1),
    pixels("menu-real-keys-to-race", true, 0, 1),
    pixels("race-start-countdown", true, 2, 1),
    pixels("race-after-go-idle", true, 1, 1),
    pixels("race-page-pixels", true, 3, 1),
    pixels("demo-frames", true, 2, 1),
    pixels("demo-t1", true, 0, 1),
    pixels("demo-t2", true, 0, 1),
    pixels("demo-t5", true, 3, 1),
    pixels("demo-t10", true, 2, 1),
    pixels("demo-t20", true, 2, 1),
    pixels("demo-t40", true, 1, 1),
    pixels("demo-track-2", true, 1, 1),
    pixels("demo-track-3", true, 2, 1),
    pixels("demo-nocache-frames", true, 2, 1),
    pixels("title-t10", true, 0, 0),
    pixels("fps-overlay", true, 0, 1),
    pixels("drive-up-arrow", true, 3, 1),
    pixels("drive-wasd-up", true, 3, 1),
    pixels("drive-steer-left", true, 3, 1),
    pixels("drive-steer-right", true, 3, 1),
    pixels("drive-wasd-steer", true, 3, 1),
    pixels("drive-brake", true, 2, 1),
    pixels("drive-reverse", true, 1, 1),
    pixels("drive-coast", true, 1, 1),
    pixels("drive-false-start", true, 1, 1),
    pixels("drive-before-go", true, 0, 1),
    pixels("drive-a-lap-sequence", true, 2, 1),
    pixels("race-pause-escape", true, 1, 1),
    pixels("race-pause-menu", true, 1, 1),
    pixels("race-fire-keys", true, 1, 1),
    pixels("real-keys-menu-letters", true, 1, 1),
    pixels("real-keys-drive-up", true, 3, 1),
    pixels("real-keys-drive-steer", true, 4, 1),
    pixels("real-keys-drive-wasd-brake", true, 4, 0),
    pixels("real-keys-pause-and-quit", true, 1, 1),
    pixels("demo-t75-finish", true, 3, 1),
    pixels("demo-track-4", true, 2, 1),
];

/// The cases that the test does not run, with the reason: each has a task of the game that takes
/// 3.9 s or more in the release build (1.25 times that in the test profile), and the time limit
/// of a task is 5 s. The ignored test runs them in the release build, where they pass;
/// `SWB_RACE_CASES=name` runs a case anyway. ADR 0051 section 14.
const EXCLUDED: &[(&str, &str)] = &[
    (
        "demo-t75-finish",
        "the boot with `t=75` is one task of 3.9 s (4.8 s in the test profile)",
    ),
    (
        "demo-track-4",
        "the first frame builds the sprites of the vehicle class in one task of 4.0 s",
    ),
];

/// Serves the case page (any query) and the case's files.
struct CaseSite {
    html: String,
    files: HashMap<String, Vec<u8>>,
}

impl Fetcher for CaseSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let url = request.url.as_str();
        let without_query = url.split('?').next().unwrap_or(url);
        if without_query == CASE_PAGE {
            return Ok(html_response(request, 200, self.html.as_bytes().to_vec()));
        }
        let name = without_query.strip_prefix("file:///").unwrap_or(url);
        Ok(match self.files.get(name) {
            Some(body) => html_response(request, 200, body.clone()),
            None => html_response(request, 404, b"not found".to_vec()),
        })
    }
}

/// The milliseconds since the Unix epoch of a UTC time `YYYY-MM-DDTHH:MM:SS(.fff)Z`.
fn iso_utc_ms(text: &str) -> Option<f64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let mut date_parts = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (
        date_parts.next()??,
        date_parts.next()??,
        date_parts.next()??,
    );
    let mut time_parts = time.split(':');
    let hours = time_parts.next()?.parse::<i64>().ok()?;
    let minutes = time_parts.next()?.parse::<i64>().ok()?;
    let seconds: f64 = time_parts.next()?.parse().ok()?;
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(((days * 86_400 + hours * 3600 + minutes * 60) as f64 + seconds) * 1000.0)
}

/// The page of `case`, loaded in virtual time with the case's clock and zone.
fn open(case: &Value, results: &Value) -> Page {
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
        html: case["html"].as_str().unwrap().to_owned(),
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
    let now = case["now"].as_str().and_then(iso_utc_ms);
    let clock = PageClock::new(ClockMode::Virtual, now);
    if let Some(zone) = case["time_zone"].as_str() {
        clock.set_time_zone(TimeZone::from_spec(zone).unwrap());
    }
    page.set_clock(clock);
    let query = case["query"].as_str().unwrap_or("");
    page.navigate(Url::parse(&format!("{CASE_PAGE}{query}")).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page
}

/// The answer to `expression` as JSON: an error is the string `error: MESSAGE`.
fn answer(page: &mut Page, expression: &str) -> Value {
    match page.evaluate(expression, swb_engine::JsonForm::Strict) {
        Some(swb_engine::Evaluation::Value(text)) => serde_json::from_str(&text).unwrap(),
        Some(swb_engine::Evaluation::Error(text)) => Value::String(format!("error: {text}")),
        None => Value::String("error: no script runtime".to_owned()),
    }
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

/// The largest difference of a list of colours of `key` (`grid` or `blocks`) of a `__lookg`
/// answer, or 0 if Chromium's answer has none; -1 (and a note) if swb's is missing.
fn colors(key: &str, got: &Value, want: &Value, notes: &mut Vec<String>) -> i32 {
    let Some(want) = want.get(key) else {
        return 0;
    };
    color_difference(&got[key], want).unwrap_or_else(|| {
        notes.push(format!("{key} is missing or not of the same size"));
        -1
    })
}

/// What a `js` row's value is, as measured against Chromium's.
fn measure_js(got: &Value, want: &Value, notes: &mut Vec<String>) -> Measure {
    if want.get("state").is_none() {
        let equal = got == want;
        if !equal {
            notes.push(format!("swb {got}, Chromium {want}"));
        }
        return Measure {
            state: !equal,
            ..Measure::default()
        };
    }
    if got.get("state").is_none() {
        // An error (`error: MESSAGE`) or another value that is no `__look`.
        notes.push(format!("swb answered {got}"));
        return Measure {
            state: true,
            hash: true,
            grid: -1,
            blocks: -1,
        };
    }
    let mut differences = Vec::new();
    state_differences("state", &got["state"], &want["state"], &mut differences);
    let hash = got["hash"] != want["hash"];
    if hash {
        notes.push(format!(
            "hash swb {}, Chromium {}",
            got["hash"], want["hash"]
        ));
    }
    let grid = colors("grid", got, want, notes);
    let blocks = colors("blocks", got, want, notes);
    notes.extend(differences.iter().take(8).cloned());
    Measure {
        state: !differences.is_empty(),
        hash,
        grid,
        blocks,
    }
}

/// The largest difference of a channel of a `pixels` row (the screenshot's pixels under the area).
fn measure_pixels(page: &mut Page, result: &Value, notes: &mut Vec<String>) -> Measure {
    let pixmap = page.screenshot(true).unwrap();
    // The probe tool rounds the corner of the area half to even (Python's `round`).
    let area: Vec<f64> = result["area"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap().round_ties_even())
        .collect();
    let mut largest = 0;
    let mut bad = 0;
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
        if difference > 0 {
            bad += 1;
            if bad <= 4 {
                notes.push(format!("pixel {point} swb {got:?}, Chromium {want:?}"));
            }
        }
        largest = largest.max(difference);
    }
    Measure {
        grid: largest,
        ..Measure::default()
    }
}

/// The measure of a `boxes` row: the canvas element's border box.
fn measure_boxes(page: &mut Page, result: &Value, notes: &mut Vec<String>) -> Measure {
    let index = result["index"].as_u64().unwrap();
    let expression = format!(
        "(() => {{ const e = document.querySelectorAll('*')[{index}]; const r = e.getBoundingClientRect(); return [e.localName, r.x + scrollX, r.y + scrollY, r.width, r.height]; }})()"
    );
    let got = answer(page, &expression);
    let want = result["rect"].as_array().unwrap();
    let ok = got.as_array().is_some_and(|g| {
        g.first() == Some(&result["tag"])
            && g.iter().skip(1).zip(want).all(|(a, b)| {
                (a.as_f64().unwrap_or(f64::NAN) - b.as_f64().unwrap()).abs() <= BOX_TOLERANCE
            })
    });
    if !ok {
        notes.push(format!("box swb {got}, Chromium {want:?}"));
    }
    Measure {
        state: !ok,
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

/// The rows of one case: the steps, then each row of Chromium's answer in order.
fn run_case(case: &Value, results: &Value) -> Result<Vec<Row>, String> {
    let mut page = open(case, results);
    let steps = case["steps"].as_array().cloned().unwrap_or_default();
    swb_automation::run_steps(&mut page, &steps)?;
    let mut rows = Vec::new();
    for (index, result) in results["results"].as_array().unwrap().iter().enumerate() {
        let mut notes = Vec::new();
        let label = result["label"].as_str().unwrap().to_owned();
        let measure = match result["kind"].as_str().unwrap() {
            "js" => {
                let got = answer(&mut page, &label);
                measure_js(&got, &result["value"], &mut notes)
            }
            "pixels" => measure_pixels(&mut page, result, &mut notes),
            "boxes" => measure_boxes(&mut page, result, &mut notes),
            other => return Err(format!("unknown row kind {other}")),
        };
        rows.push(Row {
            index,
            label,
            measure,
            notes,
        });
    }
    // A console error is a difference: Chromium's run of the cases has none (the game catches
    // what it can fail on), and a limit of the scripts shows here.
    let errors = common::console_errors(&page);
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
    let Ok(rows) = rows else {
        return false;
    };
    let limit = |note: &str| {
        note.contains("terminated") || note.contains("did not settle") || note.contains("stopped")
    };
    rows.iter().any(|row| {
        row.notes.iter().any(|note| {
            let error = row.label == "console errors" || note.starts_with("swb answered \"error:");
            error && limit(note)
        })
    })
}

/// The rule that covers a row, if listed.
fn departure(case: &str, row: usize) -> Option<usize> {
    DEPARTURES
        .iter()
        .position(|d| d.case == case && (d.rows.is_empty() || d.rows.contains(&row)))
}

/// What a rule has seen in its rows: the maxima and whether the hash and the state differed.
#[derive(Clone, Copy, Default)]
struct Seen {
    state: bool,
    hash: bool,
    grid: i32,
    blocks: i32,
    rows: usize,
}

/// The failure of a row against its rule (or against no rule: it must be exact).
fn row_failure(rule: Option<&Departure>, m: &Measure) -> Option<String> {
    let (state, hash, grid, blocks) = rule.map_or((false, false, 0, 0), |d| {
        (d.state, d.hash, d.grid, d.blocks)
    });
    let mut over = Vec::new();
    if m.state && !state {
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

#[test]
fn the_race_game_matches_chromium_but_the_departures() {
    check_cases(false);
}

/// The cases of [`EXCLUDED`], which need the release build to stay within the 5 s of a task:
/// `cargo test --release -p swb-automation --test race_game -- --ignored`.
#[test]
#[ignore = "needs the release build: tasks of 3.6 s and more"]
fn the_slow_cases_of_the_race_game_match_chromium_but_the_departures() {
    check_cases(true);
}

/// Runs the cases of the file that are not in [`EXCLUDED`] (or only those) and checks them.
#[allow(clippy::too_many_lines)]
fn check_cases(excluded: bool) {
    let probe: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("tools/probes/race-game.json")).unwrap(),
    )
    .unwrap();
    let answers: Value =
        serde_json::from_str(include_str!("../../engine/tests/data/race-game.json")).unwrap();
    let only: Option<Vec<String>> = std::env::var("SWB_RACE_CASES")
        .ok()
        .map(|list| list.split(',').map(str::to_owned).collect());
    let report = std::env::var_os("SWB_RACE_REPORT").is_some();
    let cases: Vec<(&Value, &Value)> = answers["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| match &only {
            Some(only) => only.iter().any(|n| a["name"] == *n),
            None => EXCLUDED.iter().any(|(name, _)| a["name"] == *name) == excluded,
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
    // Each case boots the game (3 to 4 s of one core in this profile, against the 5 s limit of a
    // task): few cases at once. `SWB_RACE_WORKERS=n` changes it.
    let workers = std::env::var("SWB_RACE_WORKERS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get().min(3)));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let outcomes = std::sync::Mutex::new(Vec::new());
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
                        let mut rows = run_case(case, results);
                        // The limits of a script are real time (5 s for a task, 30 s for the
                        // long tasks of a document), and the game's boot takes 3 to 4 s in this
                        // profile: on a machine that is busy a case can reach them. A case
                        // that did is run again, `LIMIT_RETRIES` times at most; a case that
                        // needs them alone, without load, fails as before.
                        for again in 1..=LIMIT_RETRIES {
                            if !reached_a_limit(&rows) {
                                break;
                            }
                            eprintln!("{name}: a script limit was reached; run {again} again");
                            rows = run_case(case, results);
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
            let rule = departure(name, row.index);
            if let Some(d) = rule {
                let s = &mut seen[d];
                s.state |= row.measure.state;
                s.hash |= row.measure.hash;
                s.grid = s.grid.max(row.measure.grid);
                s.blocks = s.blocks.max(row.measure.blocks);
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
        "race-game.json: {equal} of {} cases equal to Chromium",
        outcomes.len()
    );
    if report {
        return;
    }
    let mut stale = Vec::new();
    for (d, s) in DEPARTURES.iter().zip(&seen) {
        let ran = outcomes.iter().any(|(_, name, _)| name == d.case);
        if ran
            && (s.rows == 0
                || s.state != d.state
                || s.hash != d.hash
                || s.grid != d.grid
                || s.blocks != d.blocks)
        {
            stale.push(format!(
                "{} {:?} ({}): listed state {} hash {} grid {} blocks {}; seen state {} hash {} grid {} blocks {} in {} rows",
                d.case, d.rows, d.why, d.state, d.hash, d.grid, d.blocks, s.state, s.hash, s.grid,
                s.blocks, s.rows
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
