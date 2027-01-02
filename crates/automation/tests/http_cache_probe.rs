//! The HTTP cache against Chromium 148 (M31 step 2, ADR 0084): the cases of
//! `tools/probes/http-cache.json` and `http-cache-partitions.json` run here with a cache before the
//! simulated probe server of `common/probe_site.rs`, and each query is compared with Chromium's value
//! (`engine/tests/data/http-cache*.json`; the command is in docs/testing.md, three runs equal apart
//! from ports).
//!
//! The cases count requests by the log of the server. `DEPARTURES` lists where swb differs, with
//! the reason.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::probe_site::{
    Probe, every_case_has_chromium_values, expand, family, normalize, open, query,
};
use serde_json::{Value, json};
use swb_automation::run_steps;
use swb_engine::{Key, Modifiers, Page};

const PROBE: Probe = Probe {
    file: "tools/probes/http-cache.json",
    chromium: "crates/engine/tests/data/http-cache.json",
};

/// Measured with the features of Chrome that separate the cache by site: the tests of Chromium run
/// without them.
const PARTITIONS: Probe = Probe {
    file: "tools/probes/http-cache-partitions.json",
    chromium: "crates/engine/tests/data/http-cache-partitions.json",
};

/// A difference of one item in the value of a case: (the start of the name of the case,
/// Chromium's item, swb's item, why). An item is a text, or a list as JSON.
type Departure = (&'static str, &'static str, &'static str, &'static str);

const LOCK: &str = "Chromium makes the second request for a file wait for the first one, also for two \
     consumers that swb does not join (two calls of `fetch()`, two frames), and takes a fresh \
     response from the cache; in swb both go to the server (backlog)";
const RANGE: &str = "`Range` requests go around the cache (backlog)";
const PUT: &str = "as in RFC 9111, each unsafe method removes the stored response";
const OWN_TIME: &str = "the response to a request with a condition of its own is not stored, \
     whatever the condition is";
const NO_RESPONSE: &str = "a 304 that no request asked for is not stored";
const DATE: &str = "swb reads dates as those of cookies, which is the format of HTTP and its two old \
     ones; this is none of them, so it counts as expired";
const PARSER: &str = "the parser of swb asks for a script when it comes to it, and the first one \
     blocks it: the two requests are not at the same time";
const AFTER_LOAD: &str = "swb has no priorities in the loader: a prefetch starts after the `load` of \
     its document";
const CUT: &str = "swb takes a body that ends early for a short one, as for pages and images (it is \
     not stored)";
const OPAQUE: &str = "an opaque response of `fetch()` is not stored, because nobody reads its body \
     (backlog)";
const NESTED: &str = "swb keeps apart what a document asks for below a frame of another site: its \
     requests carry no `SameSite` cookies, so their responses can be different (ADR 0084)";
const FORM_307: &str = "the history of swb keeps no form for a document that came after a redirect: \
     the way back is a `GET` (ADR 0013, backlog)";
const DEPARTURES: &[Departure] = &[
    (
        "cors-check",
        r#"["TypeError"]"#,
        r#"["TypeError","u0.txt@X"]"#,
        OPAQUE,
    ),
    (
        "cors-check",
        r#"["opaque"]"#,
        r#"["opaque","u0.txt@X"]"#,
        OPAQUE,
    ),
    (
        "cors-check",
        r#"["200:1"]"#,
        r#"["200:2","u1.txt@X"]"#,
        OPAQUE,
    ),
    ("partitions-nested", "ask hit hit", "ask ask hit", NESTED),
    (
        "partitions-nested",
        "ask hit hit hit",
        "ask ask hit hit",
        NESTED,
    ),
    (
        "post-307-back",
        concat!(
            r#"["POST p cc=max-age=0","POST result.html cc=max-age=0","act.html","mark-other:","other.html","#,
            r#""mark-back:","mark-fetch:","result.html","mark-unsafe:","POST result.html","result.html"]"#
        ),
        concat!(
            r#"["POST p cc=max-age=0","POST result.html","act.html","mark-other:","other.html","#,
            r#""mark-back:","result.html","mark-fetch:","mark-unsafe:","POST result.html","result.html"]"#
        ),
        FORM_307,
    ),
    (
        "methods",
        r#"["PUT 200","200:2 PUT u","200:1 hit"]"#,
        r#"["PUT 200","200:2 PUT u","200:3 u"]"#,
        PUT,
    ),
    (
        "statuses-3",
        "304: b304 ask hit, b304 ask hit, b304 hit hit, b304 hit hit",
        "304: b304 ask ask, b304 ask ask, b304 ask ask, b304 ask ask",
        NO_RESPONSE,
    ),
    (
        "request-headers",
        r#"["If-Modified-Since: DATE","200:2 u cc=max-age=0 ims","200:2 hit"]"#,
        r#"["If-Modified-Since: DATE","200:2 u cc=max-age=0 ims","200:1 hit"]"#,
        OWN_TIME,
    ),
    (
        "request-headers",
        r#"["Range: bytes=0-0","206:1 hit","200:1 hit"]"#,
        r#"["Range: bytes=0-0","200:2 u range","200:1 hit"]"#,
        RANGE,
    ),
    (
        "request-headers-first",
        r#"["Range: bytes=0-0","200:1 u range","200:1 hit"]"#,
        r#"["Range: bytes=0-0","200:1 u range","200:2 u"]"#,
        RANGE,
    ),
    (
        "range",
        r#"["206:1"]"#,
        r#"["200:2","u1.txt range"]"#,
        RANGE,
    ),
    (
        "freshness-expires",
        "Expires: 2044-11-06 => 200:1 hit",
        "Expires: 2044-11-06 => 200:2 u",
        DATE,
    ),
    (
        "prefetch-events",
        r#"[["g.js"],"error"]"#,
        r#"[["g.js"],"load"]"#,
        CUT,
    ),
    ("prefetch-order", "prefetch", "window", AFTER_LOAD),
    ("prefetch-order", "window", "prefetch", AFTER_LOAD),
    (
        "concurrent",
        "fresh fetch fetch => 200,200 1",
        "fresh fetch fetch => 200,200 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh xhr xhr => xhr200,xhr200 1",
        "fresh xhr xhr => xhr200,xhr200 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh script cors => load,load 1",
        "fresh script cors => load,load 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh script module => load,load 1",
        "fresh script module => load,load 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh script fetch => load,200 1",
        "fresh script fetch => load,200 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh style fetch => load,200 1",
        "fresh style fetch => load,200 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh fetch style => 200,load 1",
        "fresh fetch style => 200,load 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh preload script => load,load 1",
        "fresh preload script => load,load 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh worker worker => ran,ran 1",
        "fresh worker worker => ran,ran 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh frame frame => load,load 1",
        "fresh frame frame => load,load 2",
        LOCK,
    ),
    (
        "concurrent",
        "fresh script style => load,load 1",
        "fresh script style => load,load 2",
        LOCK,
    ),
    (
        "concurrent-frames",
        "Cache-Control: max-age=1000 script 2",
        "Cache-Control: max-age=1000 script 3",
        LOCK,
    ),
    (
        "concurrent-frames",
        "Cache-Control: max-age=1000 link 2",
        "Cache-Control: max-age=1000 link 3",
        LOCK,
    ),
    (
        "concurrent-parser",
        r#"["case2.html","p.css","p.js"]"#,
        r#"["case2.html","p.css","p.js","p.js"]"#,
        PARSER,
    ),
];

/// Cases that do not run here, with the reason.
const SKIPPED: &[(&str, &str)] = &[(
    "frame-back",
    "the history of swb has no entries for the navigations of frames (backlog)",
)];

/// The text of an item of a row.
fn item(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// Replaces Chromium's items of the rows of `case` in `value` by swb's.
fn depart(case: &str, value: &Value) -> Value {
    let text = item(value);
    let row = DEPARTURES
        .iter()
        .find(|row| case.starts_with(row.0) && row.1 == text);
    if let Some(row) = row {
        return match value {
            Value::String(_) => row.2.into(),
            _ => serde_json::from_str(row.2).unwrap(),
        };
    }
    match value {
        Value::Array(items) => items.iter().map(|item| depart(case, item)).collect(),
        Value::Object(members) => members
            .iter()
            .map(|(name, item)| (name.clone(), depart(case, item)))
            .collect(),
        other => other.clone(),
    }
}

/// A reload key of the browser, as the window handles it (`swb/src/gui`): the page gets it first.
fn reload_key(page: &mut Page, keys: &str) {
    let has = |name: &str| keys.contains(name);
    let modifiers = Modifiers {
        ctrl: has("ctrl"),
        shift: has("shift"),
        ..Modifiers::default()
    };
    let key = match (has("F5"), modifiers.shift) {
        (true, _) => Key::Function(5),
        (false, true) => Key::Character("R".into()),
        (false, false) => Key::Character("r".into()),
    };
    if page.key_down_repeating(&key, modifiers, false) {
        return;
    }
    if modifiers.shift || (modifiers.ctrl && has("F5")) {
        page.reload_around_cache();
    } else {
        page.reload();
    }
}

/// Runs the steps of `case`. Each waits for the end of what it started, except for the wait of a case
/// that leaves a page during its load.
fn run(page: &mut Page, case: &Value) -> Result<(), String> {
    let leaves = case["name"] == "leave-during-back";
    for step in case["steps"].as_array().into_iter().flatten() {
        let step: Value = serde_json::from_str(&expand(&step.to_string())).unwrap();
        match step["xkey"].as_str() {
            Some(keys) => reload_key(page, keys),
            None => run_steps(page, std::slice::from_ref(&step))?,
        }
        if !leaves {
            assert!(page.wait_until_idle(Duration::from_millis(50), Duration::from_secs(60)));
            page.update_layout();
            assert!(page.wait_until_idle(Duration::from_millis(20), Duration::from_secs(60)));
        }
    }
    Ok(())
}

/// Runs the case and compares each query with Chromium's value.
fn check(probe: Probe, name: &str) -> Vec<String> {
    if SKIPPED.iter().any(|(skipped, _)| *skipped == name) {
        return Vec::new();
    }
    let case = probe.case(name);
    let mut page = open(&case);
    if let Err(error) = run(&mut page, &case) {
        return vec![format!("{name}: {error}")];
    }
    let want = probe.expected(name);
    let mut failures = Vec::new();
    for (index, q) in case["measure"].as_array().unwrap().iter().enumerate() {
        let got = normalize(&query(&mut page, q["js"].as_str().unwrap(), None));
        let want = depart(name, &normalize(&want[index]));
        for (got, want) in lines(&got).iter().zip(lines(&want)) {
            if *got != want {
                failures.push(format!("{name}\n  expected: {want}\n  actual:   {got}"));
            }
        }
        if got != want && failures.is_empty() {
            failures.push(format!("{name}\n  expected: {want}\n  actual:   {got}"));
        }
    }
    failures
}

/// The lines of a value, so that a failure shows only those that differ.
fn lines(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        Value::Object(members) => members.iter().map(|(k, v)| json!([k, v])).collect(),
        other => vec![other.clone()],
    }
}

family!(
    freshness,
    PROBE,
    check,
    "freshness-",
    "max-age-passes",
    "stale-while"
);
family!(statuses, PROBE, check, "statuses-");
family!(validation, PROBE, check, "validate");
family!(vary, PROBE, check, "vary");
family!(
    the_headers_of_requests,
    PROBE,
    check,
    "request-headers",
    "range"
);
family!(the_cache_modes, PROBE, check, "modes", "only-if-cached");
family!(methods, PROBE, check, "methods", "post", "head");
family!(redirects, PROBE, check, "redirects");
family!(
    cookies_cors_and_bodies,
    PROBE,
    check,
    "set-cookie",
    "damaged",
    "aborted",
    "unread",
    "fragment"
);
family!(
    who_shares,
    PROBE,
    check,
    "destinations",
    "concurrent",
    "one-after-another"
);
family!(timing, PROBE, check, "timing", "navigation-timing");
family!(navigation, PROBE, check, "navigate-again-");
family!(reload, PROBE, check, "reload-", "keys-");
family!(history, PROBE, check, "back-", "leave-");
family!(prefetch, PROBE, check, "prefetch-");
family!(
    partitions,
    PARTITIONS,
    check,
    "partitions",
    "second-visit",
    "prefetch"
);
family!(credentials, PARTITIONS, check, "credentials");
family!(documents, PARTITIONS, check, "document");
family!(origins, PARTITIONS, check, "cors-check", "vary-origin");

every_case_has_chromium_values!(PROBE, PARTITIONS);

/// Every case runs in a family: this file names a prefix of each.
#[test]
fn every_case_is_in_a_family() {
    let families: Vec<&str> = include_str!("http_cache_probe.rs")
        .split("\nfamily!(")
        .skip(1)
        .filter_map(|rest| rest.split(");").next())
        .collect();
    for (probe, file) in [(PROBE, "PROBE"), (PARTITIONS, "PARTITIONS")] {
        for name in probe.case_names() {
            let runs = families.iter().any(|family| {
                let of_file = family.split(',').nth(1).is_some_and(|f| f.trim() == file);
                let mut prefixes = family.split('"').skip(1).step_by(2);
                of_file && prefixes.any(|prefix| name.starts_with(prefix))
            }) || SKIPPED.iter().any(|(skipped, _)| *skipped == name);
            assert!(runs, "{file}: {name}");
        }
    }
}

/// Every row names a case and a text that Chromium gave for it.
#[test]
fn the_departures_name_values_of_cases() {
    fn contains(value: &Value, text: &str) -> bool {
        let inside = match value {
            Value::Array(items) => items.iter().any(|item| contains(item, text)),
            Value::Object(members) => members.values().any(|item| contains(item, text)),
            _ => false,
        };
        inside || item(value) == text
    }
    let cases: Vec<(String, Vec<Value>)> = [PROBE, PARTITIONS]
        .into_iter()
        .flat_map(|probe| {
            let names = probe.case_names().into_iter();
            names.map(move |name| (name.clone(), probe.expected(&name)))
        })
        .collect();
    for (case, chromium, _, _) in DEPARTURES {
        let found = cases
            .iter()
            .filter(|(name, _)| name.starts_with(case))
            .any(|(_, values)| values.iter().any(|v| contains(v, chromium)));
        assert!(found, "{case}: {chromium}");
    }
    for (case, _) in SKIPPED {
        assert!(cases.iter().any(|(name, _)| name == case), "{case}");
    }
}
