//! The `ch` and `ex` units from the font, and the shadow of a translucent
//! box, against Chromium 148 (M19 step 3b, ADR 0053):
//!
//! - every case of `tools/probes/css-ch-unit.json` (5 cases: the four
//!   weights of a web font, a font stack that falls back, the lede of the
//!   strategy game's title card, the units in several contexts, and a
//!   balanced heading) with the answers in `tests/data/css-ch-unit.json`.
//!   The fonts are web fonts that load after the first style, so each case
//!   covers the restyle when a face arrives. The boxes are within
//!   [`BOX_TOLERANCE`] px (Chromium rounds `ch` to 1/64 px); the rows of
//!   [`DEPARTURES`] differ for the reason listed.
//! - every case of `tools/probes/rts-interface.json` (6 cases: the filters of
//!   the command icons, the inset shadow of the view, the card's shadow, the
//!   shadows of 10 to 100 px blur, the bisection of the card's shadow
//!   (opaque and translucent backgrounds), and the text shadow of the
//!   hotkeys and the wood background) with the answers in
//!   `tests/data/rts-interface.json`.
//!
//! The fonts are files of `fixtures/js/senko-rts/files` (the page's own
//! fonts, OFL); the case pages get them from a fetcher.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::Value;
use swb_engine::{Page, Pixmap, Size, Url};
use swb_net::{Fetcher, NetError, Request, Response};

use common::probe_rows::{self, load_cases, viewport_of};
use common::{CASE_PAGE, answer, html_response, new_page, on_page_threads, repo_root};

/// The largest difference of a box edge, in px: Chromium's `ch` is a
/// fixed-point value (1/64 px at the widest).
const BOX_TOLERANCE: f64 = 0.5;

/// The largest difference of a channel in the pixel rows of
/// `rts-interface.json`.
const PIXEL_TOLERANCE: i32 = 3;

/// Rows of `css-ch-unit.json` that differ from Chromium: (case, label, why).
const DEPARTURES: &[(&str, &str, &str)] = &[
    (
        "ch-units-and-contexts",
        "div[11]",
        "`font-size-adjust` is not supported: Chromium's `ch` is 9 % wider with it",
    ),
    (
        "ch-units-and-contexts",
        "div[12]",
        "`zoom` is not supported (M19 step 1a, item 5)",
    ),
];

/// Rows of `rts-interface.json` with their own tolerance for a channel:
/// (case, label, tolerance, why).
const PIXEL_LIMITS: &[(&str, &str, i32, &str)] = &[(
    "rts-box-shadow-blur-sizes",
    "#b10[1]",
    5,
    "the blur of a 10 px box shadow is up to 5 levels off (backlog, step 1a item 4)",
)];

/// Serves the case page at [`CASE_PAGE`] and the case's files next to it.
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
            Some(body) => {
                let mut response = html_response(request, 200, body.clone());
                response.headers = [("content-type", "font/woff2")].into_iter().collect();
                response
            }
            None => html_response(request, 404, b"not found".to_vec()),
        })
    }
}

/// The page of `case`, loaded with the case's files, and its screenshot.
fn open(case: &Value, results: &Value) -> Page {
    let files = case["files"]
        .as_object()
        .map(|files| {
            files
                .iter()
                .map(|(name, path)| {
                    let path = repo_root().join(path.as_str().unwrap());
                    (name.clone(), std::fs::read(path).unwrap())
                })
                .collect()
        })
        .unwrap_or_default();
    let site = CaseSite {
        html: case["html"].as_str().unwrap().to_owned(),
        files,
    };
    let mut page = new_page(Arc::new(site), 2, viewport_of(results));
    page.set_javascript(true);
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    common::settle(&mut page);
    page
}

/// The failure of a `rects` row: the `n`th client rect of the `i`th
/// element of the selector in the label `SELECTOR[I]#N`.
fn rects_row(case: &str, page: &mut Page, result: &Value) -> Option<String> {
    let label = result["label"].as_str().unwrap();
    let (element, n) = label.rsplit_once('#').unwrap();
    let (selector, i) = element.rsplit_once('[').unwrap();
    let i: usize = i.trim_end_matches(']').parse().unwrap();
    let n: usize = n.parse().unwrap();
    let expression = format!(
        "(() => {{ const r = document.querySelectorAll({selector:?})[{}].getClientRects()[{}]; return [r.x + scrollX, r.y + scrollY, r.width, r.height]; }})()",
        i - 1,
        n - 1
    );
    let got = answer(page, &expression);
    let want: Vec<f64> = result["rect"]
        .as_array()
        .unwrap()
        .iter()
        .map(probe_rows::number)
        .collect();
    let ok = got.as_array().is_some_and(|g| {
        g.iter()
            .zip(&want)
            .all(|(a, b)| (a.as_f64().unwrap_or(f64::NAN) - b).abs() <= BOX_TOLERANCE)
    });
    (!ok).then(|| format!("{case} {label}: swb {got}, Chromium {want:?}"))
}

/// The failures of a `style` row: the computed value of each property of
/// the `n`th match of the selector in the label `SELECTOR[N]`; a length in
/// px within [`BOX_TOLERANCE`] of Chromium's (`466.752px` and `466.751px`
/// are the same `ch` rounded differently).
fn style_row(case: &str, page: &mut Page, result: &Value) -> Vec<String> {
    let label = result["label"].as_str().unwrap();
    let (selector, number) = label.rsplit_once('[').unwrap();
    let number: usize = number.trim_end_matches(']').parse().unwrap();
    let mut failures = Vec::new();
    for (property, want) in result["style"].as_object().unwrap() {
        let expression = format!(
            "getComputedStyle(document.querySelectorAll({selector:?})[{}]).getPropertyValue({property:?})",
            number - 1
        );
        let got = answer(page, &expression);
        let px = |v: &Value| {
            v.as_str()
                .and_then(|s| s.strip_suffix("px")?.parse::<f64>().ok())
        };
        let same = match (px(&got), px(want)) {
            (Some(a), Some(b)) => (a - b).abs() <= BOX_TOLERANCE,
            _ => &got == want,
        };
        if !same {
            failures.push(format!(
                "{case} {label} {property}: swb {got}, Chromium {want}"
            ));
        }
    }
    failures
}

/// The failures of one case of `css-ch-unit.json`, and the departures that
/// matched.
fn run_ch_case(case: &'static Value, answers: &'static Value) -> Vec<String> {
    let name = case["name"].as_str().unwrap();
    let mut page = open(case, answers);
    let shot = page.screenshot(true).unwrap();
    let mut failures = Vec::new();
    for (row, result) in answers["results"].as_array().unwrap().iter().enumerate() {
        let label = result["label"].as_str().unwrap();
        let found: Vec<String> = match result["kind"].as_str().unwrap() {
            "boxes" => probe_rows::existing_box_row(name, row, &mut page, result, BOX_TOLERANCE),
            "rects" => rects_row(name, &mut page, result).into_iter().collect(),
            "style" => style_row(name, &mut page, result),
            "ink" => probe_rows::ink_row(name, row, &shot, result, 0.02, 2.0)
                .into_iter()
                .collect(),
            other => vec![format!("{name}: unknown row kind {other}")],
        };
        let listed = DEPARTURES.iter().any(|(c, l, _)| *c == name && *l == label);
        match (found.is_empty(), listed) {
            (false, false) => failures.extend(found),
            (true, true) => failures.push(format!(
                "{name} {label} matches Chromium now: remove it from DEPARTURES"
            )),
            _ => {}
        }
    }
    failures
}

#[test]
fn ch_and_ex_units_match_chromium() {
    let cases = load_cases(
        "tools/probes/css-ch-unit.json",
        include_str!("data/css-ch-unit.json"),
    );
    let runs = on_page_threads(
        cases
            .into_iter()
            .map(|(case, answers)| move || run_ch_case(case, answers)),
    );
    let failures: Vec<String> = runs.into_iter().flatten().collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A site whose font file waits until the test opens the gate.
struct GatedSite {
    page: CaseSite,
    open: Arc<(Mutex<bool>, Condvar)>,
}

impl Fetcher for GatedSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        if request.url.as_str() != CASE_PAGE {
            let (lock, wake) = &*self.open;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
        }
        self.page.fetch(request)
    }
}

/// The width of `#a` (`font: 17px AS; width: 10ch`) from a script.
fn width_of_a(page: &mut Page) -> f64 {
    answer(
        page,
        "document.getElementById('a').getBoundingClientRect().width",
    )
    .as_f64()
    .unwrap()
}

/// A web font that arrives after the first style: the width in `ch` is the
/// fallback's until the face loads, then the face's (the styles run again).
#[test]
fn the_units_follow_a_web_font_that_loads_late() {
    let font = repo_root().join("fixtures/js/senko-rts/files/b2a5a35a2563a2f9.woff2");
    let html = "<!DOCTYPE html><meta charset=utf-8><style>\
        @font-face{font-family:AS;src:url(as400.woff2)}\
        body{margin:0}#a{font:17px AS,serif;width:10ch;height:10px}\
        #b{font:17px serif;width:10ch;height:10px}</style><div id=a></div><div id=b></div>";
    let open = Arc::new((Mutex::new(false), Condvar::new()));
    let site = GatedSite {
        page: CaseSite {
            html: html.to_owned(),
            files: HashMap::from([("as400.woff2".to_owned(), std::fs::read(font).unwrap())]),
        },
        open: Arc::clone(&open),
    };
    let mut page = new_page(Arc::new(site), 2, Size::new(800.0, 600.0));
    page.set_javascript(true);
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    common::pump_for(&mut page, Duration::from_millis(500));
    let before = width_of_a(&mut page);
    let serif = answer(
        &mut page,
        "document.getElementById('b').getBoundingClientRect().width",
    )
    .as_f64()
    .unwrap();
    assert!(
        (before - serif).abs() < 0.01,
        "the fallback font's ch while the face loads: {before} against {serif}"
    );
    *open.0.lock().unwrap() = true;
    open.1.notify_all();
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    common::settle(&mut page);
    let after = width_of_a(&mut page);
    assert!(
        (after - 89.75).abs() <= BOX_TOLERANCE,
        "the loaded face's ch: {after} (Chromium 89.75)"
    );
}

/// The styles that run again after a font is measured start no
/// transition: the 0.5 em that stood in for the measure is not a value of
/// the page (Chromium's first style has the font's `ch`). Review of M19
/// step 3.
#[test]
fn the_measure_of_a_font_starts_no_transition() {
    let html = "<!DOCTYPE html><meta charset=utf-8><style>body{margin:0}\
        div{font:20px monospace;width:10ch;height:10px}\
        #a{transition:width 100s linear}</style><div id=a></div><div id=b></div>";
    let site = CaseSite {
        html: html.to_owned(),
        files: HashMap::new(),
    };
    let mut page = new_page(Arc::new(site), 2, Size::new(800.0, 600.0));
    page.set_javascript(true);
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    common::settle(&mut page);
    let running = answer(&mut page, "document.getAnimations().length");
    assert_eq!(running.as_f64(), Some(0.0), "transitions after the load");
    let width = |page: &mut Page, id: &str| {
        answer(
            page,
            &format!("getComputedStyle(document.getElementById('{id}')).width"),
        )
    };
    let (a, b) = (width(&mut page, "a"), width(&mut page, "b"));
    assert_eq!(a, b, "the width with a transition and without");
    assert_ne!(b.as_str(), Some("100px"), "monospace's ch is not 0.5 em");
}

/// The failures of one case of `rts-interface.json`.
fn run_interface_case(case: &'static Value, answers: &'static Value) -> Vec<String> {
    let name = case["name"].as_str().unwrap();
    let mut page = open(case, answers);
    let shot: Pixmap = page.screenshot(true).unwrap();
    let mut failures = Vec::new();
    for (row, result) in answers["results"].as_array().unwrap().iter().enumerate() {
        let label = result["label"].as_str().unwrap();
        let limit = PIXEL_LIMITS
            .iter()
            .find(|(c, l, ..)| *c == name && *l == label)
            .map_or(PIXEL_TOLERANCE, |&(_, _, limit, _)| limit);
        let failure = match result["kind"].as_str().unwrap() {
            "pixels" => probe_rows::pixels_row(name, row, &shot, result, |_, _| Some(limit)),
            // The text shadow of the hotkeys has 7 % more ink than
            // Chromium's (backlog, step 1a item 4).
            "ink" => {
                let tolerance = if name == "rts-text-shadow-and-wood" {
                    0.08
                } else {
                    0.02
                };
                probe_rows::ink_row(name, row, &shot, result, tolerance, 2.0)
            }
            other => Some(format!("{name}: unknown row kind {other}")),
        };
        failures.extend(failure);
    }
    failures
}

#[test]
fn the_strategy_games_interface_matches_chromium() {
    let cases = load_cases(
        "tools/probes/rts-interface.json",
        include_str!("data/rts-interface.json"),
    );
    let runs = on_page_threads(
        cases
            .into_iter()
            .map(|(case, answers)| move || run_interface_case(case, answers)),
    );
    let failures: Vec<String> = runs.into_iter().flatten().collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
