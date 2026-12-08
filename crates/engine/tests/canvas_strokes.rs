//! Canvas 2D strokes (M19 step 2, ADR 0052): the cases of the Chromium probe
//! `tools/probes/canvas-strokes.json` (30 cases, 1,457 keys) with the
//! answers of Chromium 148 (`tests/data/canvas-strokes.json`; three runs
//! agree byte for byte).
//!
//! Each case page runs in swb with scripts on; its result object `R` is
//! compared key by key, and each key's value in its parts (the items of an
//! object or array, by path `key#item#...`): numbers within
//! [`NUMBER_TOLERANCE`], pixel
//! lists (the probe's `D()`: `rrggbbaa` words, runs as `word*count`) per
//! premultiplied channel, other values exactly.
//!
//! - The pixel lists of a key may differ by the bound of the key in
//!   `tests/data/canvas-strokes-tolerances.tsv` (`case`, `key`, largest
//!   channel difference, number of pixels that differ; a key that is not
//!   listed is exact). The file is the measurement:
//!   `SWB_STROKE_REPORT=<file>` writes it (and the other differences) and
//!   checks nothing. Each key with a bound has its reason in
//!   [`tables::reason`] (ADR 0052 "Departures").
//! - Other parts that differ are in [`tables::DEPARTURES`] with their reason.
//!
//! A bound that is larger than the measurement by more than the slack
//! ([`tables::TOLERANCE_SLACK`] levels, [`tables::pixel_slack`] pixels), and a
//! departure that is equal now, fail the test (the lists are out of date).
//! `SWB_STROKE_DUMP=<file>` writes swb's results in the form of the answers
//! file.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use swb_engine::{ClockMode, Page, PageClock, Url};
use swb_net::{Fetcher, NetError, Request, Response};

use common::probe_rows::{load_cases, viewport_of};
use common::{CASE_PAGE, answer, html_response, new_page, on_page_threads};

#[path = "canvas_strokes/tables.rs"]
mod tables;

use tables::{DEPARTURES, TOLERANCE_SLACK};

/// The largest difference of a number.
const NUMBER_TOLERANCE: f64 = 1e-6;

/// The measured bounds: `case \t key \t largest difference` per line.
const TOLERANCES: &str = include_str!("data/canvas-strokes-tolerances.tsv");

/// Serves the case page.
struct CaseSite {
    html: String,
}

impl Fetcher for CaseSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        if request.url.as_str() == CASE_PAGE {
            return Ok(html_response(request, 200, self.html.as_bytes().to_vec()));
        }
        Ok(html_response(request, 404, b"not found".to_vec()))
    }
}

/// The page of `case`, loaded in virtual time.
fn open(case: &Value, results: &Value) -> Page {
    let html = case["html"].as_str().unwrap().to_owned();
    let mut page = new_page(Arc::new(CaseSite { html }), 2, viewport_of(results));
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(60)));
    page
}

/// The premultiplied pixels of a pixel list (two or more pixels), or `None`
/// if `list` is none (a hash of 8 hex digits is one word, no list).
fn pixels(list: &str) -> Option<Vec<[i32; 4]>> {
    let mut out = Vec::new();
    for word in list.split(' ') {
        let (hex, count) = match word.split_once('*') {
            Some((hex, count)) => (hex, count.parse::<usize>().ok()?),
            None => (word, 1),
        };
        if hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let px = [0, 2, 4, 6].map(|i| i32::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0));
        let a = px[3];
        out.extend(std::iter::repeat_n(
            [px[0] * a / 255, px[1] * a / 255, px[2] * a / 255, a],
            count,
        ));
    }
    (out.len() >= 2).then_some(out)
}

/// How a part of a value differs from Chromium's.
#[derive(Clone, Debug, PartialEq)]
enum Difference {
    /// Two pixel lists of one length: the largest channel difference and
    /// the pixels that differ.
    Pixels(i32, usize),
    /// Anything else that is not equal.
    Other(String),
}

/// The parts of `got` that differ from `want`, by path.
fn compare(path: &str, got: &Value, want: &Value, out: &mut Vec<(String, Difference)>) {
    let other = |out: &mut Vec<(String, Difference)>| {
        out.push((
            path.to_owned(),
            Difference::Other(format!("swb {got:.200}, Chromium {want:.200}")),
        ));
    };
    match (got, want) {
        (Value::Number(a), Value::Number(b)) => {
            if (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() > NUMBER_TOLERANCE {
                other(out);
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                compare(&format!("{path}#{i}"), x, y, out);
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            for (k, y) in b {
                let x = a.get(k).unwrap_or(&Value::Null);
                compare(&format!("{path}#{k}"), x, y, out);
            }
        }
        (Value::String(a), Value::String(b)) if a != b => match (pixels(a), pixels(b)) {
            (Some(ours), Some(theirs)) if ours.len() == theirs.len() => {
                let mut max = 0;
                let mut count = 0;
                for (p, q) in ours.iter().zip(&theirs) {
                    let d = p
                        .iter()
                        .zip(q)
                        .map(|(u, v)| (u - v).abs())
                        .max()
                        .unwrap_or(0);
                    if d > 0 {
                        count += 1;
                        max = max.max(d);
                    }
                }
                if max > 0 {
                    out.push((path.to_owned(), Difference::Pixels(max, count)));
                }
            }
            _ => other(out),
        },
        _ if got != want => other(out),
        _ => {}
    }
}

/// The parts of one case that differ: (key path, difference), and swb's
/// results.
fn run_case(case: &Value, results: &Value) -> (Vec<(String, Difference)>, Vec<Value>) {
    let mut page = open(case, results);
    let mut out = Vec::new();
    let mut values = Vec::new();
    for result in results["results"].as_array().unwrap() {
        let expression = result["label"].as_str().unwrap();
        let got = answer(&mut page, expression);
        let want = &result["value"];
        match want.as_object() {
            Some(keys) => {
                for (key, value) in keys {
                    compare(key, got.get(key).unwrap_or(&Value::Null), value, &mut out);
                }
            }
            None => compare("R", &got, want, &mut out),
        }
        values.push(got);
    }
    (out, values)
}

/// The key of a part's path (its first component; the components are
/// joined by `#`, which no key of the probe has).
fn key_of(path: &str) -> &str {
    path.split('#').next().unwrap_or(path)
}

/// The departure of a part, if listed (by its path or its key).
fn departure(case: &str, path: &str) -> Option<usize> {
    DEPARTURES
        .iter()
        .position(|(c, k, _)| *c == case && (*k == path || *k == key_of(path)))
}

/// The bound of a key: the largest channel difference of its pixel lists
/// and the number of pixels that differ (over all of its lists).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Bound {
    levels: i32,
    pixels: usize,
}

impl Bound {
    /// Adds the difference of one pixel list.
    fn add(&mut self, levels: i32, pixels: usize) {
        self.levels = self.levels.max(levels);
        self.pixels += pixels;
    }

    /// True if `self` (a bound) is larger than the measured `got` by more
    /// than the slack ([`TOLERANCE_SLACK`], [`tables::pixel_slack`]).
    fn stale(&self, got: Bound) -> bool {
        got.levels + TOLERANCE_SLACK < self.levels
            || got.pixels + tables::pixel_slack(self.pixels) < self.pixels
    }
}

/// The bounds of the data file by (case, key).
fn bounds() -> HashMap<(String, String), Bound> {
    TOLERANCES
        .lines()
        .filter(|l| !l.is_empty())
        .map(|line| {
            let mut parts = line.split('\t');
            let case = parts.next().unwrap().to_owned();
            let key = parts.next().unwrap().to_owned();
            let levels = parts.next().unwrap().parse().unwrap();
            let pixels = parts.next().unwrap().parse().unwrap();
            ((case, key), Bound { levels, pixels })
        })
        .collect()
}

/// Every case and the differences of its parts.
fn run_all() -> Vec<(String, String, Difference)> {
    let cases = load_cases(
        "tools/probes/canvas-strokes.json",
        include_str!("data/canvas-strokes.json"),
    );
    let mut all = Vec::new();
    let mut swb = serde_json::Map::new();
    for chunk in cases.chunks(10) {
        let runs = on_page_threads(chunk.iter().map(|&(case, results)| {
            let name = case["name"].as_str().unwrap().to_owned();
            move || (name, run_case(case, results))
        }));
        for (name, (parts, values)) in runs {
            all.extend(parts.into_iter().map(|(p, d)| (name.clone(), p, d)));
            swb.insert(name, Value::Array(values));
        }
    }
    if let Some(file) = std::env::var_os("SWB_STROKE_DUMP") {
        std::fs::write(file, Value::Object(swb).to_string()).unwrap();
    }
    all
}

/// Writes the report of `SWB_STROKE_REPORT`: the bounds (the largest
/// difference of each key's pixel lists and the pixels that differ, sorted)
/// and then the other differences, each line marked `other`; the listed
/// departures are left out.
fn report(file: &std::ffi::OsStr, all: &[(String, String, Difference)]) {
    let mut max: HashMap<(&str, &str), Bound> = HashMap::new();
    let mut others = Vec::new();
    for (case, path, difference) in all {
        if departure(case, path).is_some() {
            continue;
        }
        match difference {
            Difference::Pixels(m, n) => {
                max.entry((case, key_of(path))).or_default().add(*m, *n);
            }
            Difference::Other(text) => others.push(format!("{case}\t{path}\tother\t{text}")),
        }
    }
    let mut lines: Vec<String> = max
        .iter()
        .map(|((c, k), b)| format!("{c}\t{k}\t{}\t{}", b.levels, b.pixels))
        .collect();
    lines.sort();
    lines.extend(others);
    std::fs::write(file, lines.join("\n") + "\n").unwrap();
}

#[test]
fn canvas_stroke_probe_cases_match_chromium_within_the_bounds() {
    let all = run_all();
    if let Some(file) = std::env::var_os("SWB_STROKE_REPORT") {
        report(&file, &all);
        return;
    }
    let bounds = bounds();
    let mut failures = Vec::new();
    let mut used_departures = vec![false; DEPARTURES.len()];
    let mut measured: HashMap<(String, String), Bound> = HashMap::new();
    for (case, path, difference) in &all {
        if let Some(d) = departure(case, path) {
            used_departures[d] = true;
            continue;
        }
        match difference {
            Difference::Pixels(max, count) => {
                let key = (case.clone(), key_of(path).to_owned());
                measured.entry(key).or_default().add(*max, *count);
            }
            Difference::Other(text) => failures.push(format!("{case} {path}: {text}")),
        }
    }
    for (key, got) in &measured {
        match bounds.get(key) {
            Some(b) if got.levels <= b.levels && got.pixels <= b.pixels => {}
            b => failures.push(format!(
                "{} {}: differs by up to {} levels at {} pixels (bound {b:?})",
                key.0, key.1, got.levels, got.pixels
            )),
        }
    }
    let stale: Vec<String> = DEPARTURES
        .iter()
        .zip(&used_departures)
        .filter(|(_, used)| !**used)
        .map(|((c, k, _), _)| format!("departure {c} {k} is equal now"))
        .chain(bounds.iter().filter_map(|((c, k), b)| {
            let got = measured
                .get(&(c.clone(), k.clone()))
                .copied()
                .unwrap_or_default();
            b.stale(got)
                .then(|| format!("bound {c} {k} {b:?}: measured {got:?}"))
        }))
        .chain(
            bounds
                .keys()
                .filter(|(c, k)| tables::reason(c, k).is_none())
                .map(|(c, k)| format!("key {c} {k} has a bound and no reason")),
        )
        .collect();
    assert!(
        failures.is_empty() && stale.is_empty(),
        "parts that differ ({}):\n{}\nout of date: {stale:#?}",
        failures.len(),
        failures.join("\n")
    );
}
