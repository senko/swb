//! Calls of browser functions and built-in functions by the short ways of the
//! interpreter and of the glue (ADR 0026 section 21, ADR 0028 "Member calls
//! notes"): every query of the case of `tools/probes/native-calls.json` with
//! Chromium's values (`tests/data/native-calls.json`: three equal runs of
//! `swbtools probe --json --compact`): a wrong receiver, a receiver or a
//! function of another realm, `Reflect` and proxies, an `Attr` as a node, the
//! order and the exceptions of the argument conversions, the places of the
//! custom element reactions and of the mutation observer's job, and a call that
//! removes the frame of its own function. Each query calls from the same place
//! four times, so the last calls use the caches. A departure has a row with its
//! reason.

use super::open;
use crate::common::{evaluate_json as evaluate, on_page_thread};
use serde_json::Value as Json;

/// A query where swb departs on purpose: (case, query index, swb's value, why).
const DEPARTURES: &[(&str, usize, &str, &str)] = &[(
    "native-calls",
    50,
    "other TypeError: Method get Map.prototype.size called on incompatible receiver #<Set>",
    "V8 writes an object of another realm than the function's as `[object Set]`; backlog",
)];

fn probe() -> Json {
    serde_json::from_str(include_str!("../../../../tools/probes/native-calls.json")).unwrap()
}

fn chromium() -> Json {
    serde_json::from_str(include_str!("../data/native-calls.json")).unwrap()
}

/// Runs the queries of a case in a page with JavaScript on and returns the differences.
fn run_case(name: &str) -> Vec<String> {
    let probe = probe();
    let case = probe["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"));
    let html = case["html"].as_str().unwrap();
    let data = chromium();
    let results = data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no Chromium values for {name}"))["results"]
        .as_array()
        .unwrap()
        .clone();
    let (mut page, _sim) = open(html, &[], true);
    let mut failures = Vec::new();
    for (index, result) in results.iter().enumerate() {
        let source = result["label"].as_str().unwrap();
        let got = evaluate(&mut page, source);
        let want = match DEPARTURES.iter().find(|d| d.0 == name && d.1 == index) {
            Some(d) => serde_json::from_str(d.2).unwrap_or_else(|_| Json::String(d.2.to_owned())),
            None => result["value"].clone(),
        };
        if got != want {
            failures.push(format!(
                "{name} #{index}: {source}\n  expected: {want}\n  actual:   {got}"
            ));
        }
    }
    failures
}

#[test]
fn calls_of_natives_give_what_chromium_gives() {
    on_page_thread(|| {
        let failures = run_case("native-calls");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}
