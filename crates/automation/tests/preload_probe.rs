//! `link rel=preload` and classic scripts with `crossorigin` against Chromium 148 (M31 step 1,
//! ADR 0084): the cases of `tools/probes/preload-links.json` run here against the simulated probe
//! server of `common/probe_site.rs`, and each query is compared with Chromium's value
//! (`engine/tests/data/preload-links.json`: `uv run --project tools swbtools probe --json
//! tools/probes/preload-links.json`, three runs equal apart from ports).
//!
//! The cases count requests by the log of the server. `DEPARTURES` lists where swb differs, with
//! the reason.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use common::probe_site::{Probe, every_case_has_chromium_values, family, normalize, open, query};
use serde_json::Value;
use swb_automation::run_steps;

const PROBE: Probe = Probe {
    file: "tools/probes/preload-links.json",
    chromium: "crates/engine/tests/data/preload-links.json",
};

/// A difference of one text in the value of a case: (the start of the name of the case,
/// Chromium's text, swb's text, why).
type Departure = (&'static str, &'static str, &'static str, &'static str);

const IMAGE_CORS: &str = "swb does not make the request of an `img` or a style sheet with \
     `crossorigin` a CORS request, so it takes a preload without the attribute and not one with \
     it (M31 step 3)";
const AFTER_THE_TASK: &str = "swb processes a changed `link` after the task of the script, \
     Chromium at each change: a later change of `crossorigin` in the same task counts in swb";
const IMAGE_TABLE: &str = "swb keeps an image for the document, also one that may not be stored: \
     a second `img` makes no request";
const KEEPALIVE: &str = "the network layer does not know `keepalive` (backlog)";
const PREFLIGHT: &str = "as in the standard, a request that needs a CORS preflight does not take \
     a preload: the server did not allow its headers";
const FAILED_REDIRECT: &str = "swb does not know that a failed preload was redirected before, so \
     the request goes to the network itself";
const NO_CORS_REDIRECT: &str = "swb does not give a preload to a `no-cors` request that follows \
     no redirects (which fails for another origin); the result is the same";
const IMAGE_STATUS: &str = "swb shows no image with an error status";
const REDIRECTED_NAME: &str = "swb names a redirected script by its last URL in errors (backlog)";
const WORKER_MODULE: &str = "the imports of a module worker have the destination `script` in swb";

const DEPARTURES: &[Departure] = &[
    (
        "change-type",
        "b.js script cors O -",
        "b.js script no-cors - -",
        AFTER_THE_TASK,
    ),
    (
        "modes-style-image-",
        "style none anonymous 1 load",
        "style none anonymous 0 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "style none use-credentials 1 load",
        "style none use-credentials 0 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "style anonymous anonymous 0 load",
        "style anonymous anonymous 1 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "style use-credentials use-credentials 0 load",
        "style use-credentials use-credentials 1 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "image none anonymous 1 load",
        "image none anonymous 0 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "image none use-credentials 1 load",
        "image none use-credentials 0 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "image anonymous anonymous 0 load",
        "image anonymous anonymous 1 load",
        IMAGE_CORS,
    ),
    (
        "modes-style-image-",
        "image use-credentials use-credentials 0 load",
        "image use-credentials use-credentials 1 load",
        IMAGE_CORS,
    ),
    (
        "origin-header",
        "a.svg image cors O -",
        "a.svg image no-cors - -",
        IMAGE_CORS,
    ),
    (
        "origin-header",
        "a.css style cors O -",
        "a.css style no-cors - -",
        IMAGE_CORS,
    ),
    (
        "origin-header",
        "mi.js worker cors O -",
        "mi.js script cors O -",
        WORKER_MODULE,
    ),
    ("take-image", "1 load again", "0 load again", IMAGE_TABLE),
    (
        "fetch-options",
        "keepalive 1 basic,200,false,4 0",
        "keepalive 0 basic,200,false,4 1",
        KEEPALIVE,
    ),
    (
        "fetch-options-other",
        "header a.txt cors,200,false,4",
        "header a.txt TypeError a.txt@X",
        PREFLIGHT,
    ),
    (
        "fetch-options-other",
        "header asks.txt cors,200,false,4",
        "header asks.txt cors,200,false,4 asks.txt@X asks.txt@X",
        PREFLIGHT,
    ),
    (
        "fetch-options-other",
        "type a.txt cors,200,false,4",
        "type a.txt TypeError a.txt@X",
        PREFLIGHT,
    ),
    (
        "fetch-options-other",
        "type asks.txt cors,200,false,4",
        "type asks.txt cors,200,false,4 asks.txt@X asks.txt@X",
        PREFLIGHT,
    ),
    (
        "redirects",
        "r3.txt manual error 0 opaqueredirect,0,false,0 1",
        "r3.txt manual error 1 opaqueredirect,0,false,0 1",
        FAILED_REDIRECT,
    ),
    (
        "redirects",
        "no-cors error 0 TypeError",
        "no-cors error 1 TypeError",
        NO_CORS_REDIRECT,
    ),
    (
        "failed-preloads",
        "404 svg file load 0 load",
        "404 svg file load 0 error",
        IMAGE_STATUS,
    ),
    (
        "script-errors",
        "Uncaught Error: now|O:rx.js|1|79|now",
        "Uncaught Error: now|X:t.js|1|79|now",
        REDIRECTED_NAME,
    ),
    (
        "script-errors",
        "Uncaught Error: late|O:rx.js|1|28|late",
        "Uncaught Error: late|X:t.js|1|28|late",
        REDIRECTED_NAME,
    ),
];

/// Cases that do not run here, with the reason.
const SKIPPED: &[(&str, &str)] = &[
    (
        "no-javascript",
        "the queries need JavaScript; `engine/tests/preload_links.rs` has the case",
    ),
    ("no-javascript-uses", "as no-javascript"),
    (
        "origin-header-media",
        "the default build loads no media; `origin_header_follows_mode_and_client` of `swb-net` \
         has the rule",
    ),
    (
        "script-errors-muted",
        "swb does not mute the errors of scripts of other origins that came without CORS (backlog)",
    ),
];

/// Replaces Chromium's texts of the rows of `case` in `value` by swb's.
fn depart(case: &str, value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(|item| depart(case, item)).collect(),
        Value::String(text) => DEPARTURES
            .iter()
            .find(|row| case.starts_with(row.0) && row.1 == text)
            .map_or_else(|| value.clone(), |row| Value::String(row.2.to_owned())),
        other => other.clone(),
    }
}

/// Runs the case and compares each query with Chromium's value.
fn check(probe: Probe, name: &str) -> Vec<String> {
    if SKIPPED.iter().any(|(skipped, _)| *skipped == name) {
        return Vec::new();
    }
    let case = probe.case(name);
    let mut page = open(&case);
    let steps: Vec<Value> = case["steps"].as_array().cloned().unwrap_or_default();
    if let Err(error) = run_steps(&mut page, &steps) {
        return vec![format!("{name}: {error}")];
    }
    let want = probe.expected(name);
    let mut failures = Vec::new();
    for (index, q) in case["measure"].as_array().unwrap().iter().enumerate() {
        let got = normalize(&query(&mut page, q["js"].as_str().unwrap(), None));
        let want = depart(name, &normalize(&want[index]));
        if got != want {
            failures.push(format!(
                "{name} #{index}\n  expected: {want}\n  actual:   {got}"
            ));
        }
    }
    failures
}

family!(
    what_a_link_asks_for,
    PROBE,
    check,
    "as-",
    "href-values",
    "types",
    "media",
    "image-candidates",
    "rel-tokens"
);
family!(
    the_events_and_the_load_of_the_window,
    PROBE,
    check,
    "event",
    "window-load-"
);
family!(
    a_link_that_changes_or_leaves,
    PROBE,
    check,
    "change-",
    "removed-",
    "places",
    "base-url",
    "same-url-other-mode"
);
family!(
    links_that_become_style_sheets,
    PROBE,
    check,
    "loadcss",
    "preload-and-stylesheet"
);
family!(
    a_request_takes_a_preload_once,
    PROBE,
    check,
    "take-",
    "two-consumers-in-flight",
    "preload-after-use"
);
family!(
    the_mode_the_credentials_and_the_destination_decide,
    PROBE,
    check,
    "modes-",
    "destinations"
);
family!(fetch_takes_preloads, PROBE, check, "fetch-");
family!(
    redirects_and_failures,
    PROBE,
    check,
    "redirect",
    "failed-",
    "onerror-"
);
family!(
    modules_workers_and_frames,
    PROBE,
    check,
    "module",
    "workers",
    "frames"
);
family!(
    headers_priorities_and_timing,
    PROBE,
    check,
    "referrer",
    "fetchpriority",
    "origin-header",
    "timing"
);
family!(classic_scripts_with_crossorigin, PROBE, check, "script-");

every_case_has_chromium_values!(PROBE);

/// Every row names a case and a text that Chromium gave for it.
#[test]
fn the_departures_name_values_of_cases() {
    fn contains(value: &Value, text: &str) -> bool {
        match value {
            Value::Array(items) => items.iter().any(|item| contains(item, text)),
            other => other == text,
        }
    }
    let names = PROBE.case_names();
    for (case, chromium, _, _) in DEPARTURES {
        let found = names
            .iter()
            .filter(|name| name.starts_with(case))
            .any(|name| PROBE.expected(name).iter().any(|v| contains(v, chromium)));
        assert!(found, "{case}: {chromium}");
    }
    for (case, _) in SKIPPED {
        assert!(names.iter().any(|name| name == case), "{case}");
    }
}
