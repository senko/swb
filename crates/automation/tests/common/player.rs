//! The hero of videojs.org for the exit test of M15 (`m15_exit.rs`): the page with the player
//! log of `tools/player/player-log.js` before its scripts (as the Chromium runs of
//! `swbtools replay --init-script`), the steps of a scenario run group by group, and the
//! reductions of the log that the exit test compares with `tools/player/plog.py`'s.
//! `videojs_player.rs` has its own copies (the maintenance review of M15 moves them here).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use swb_automation::run_steps;
use swb_engine::{Page, Url};
use swb_net::ReplayFetcher;

use super::{InitScript, fixture, load_at_capture_animated, value};

/// The player log, run before the page's scripts.
pub(crate) const PLAYER_LOG: &str = include_str!("../../../../tools/player/player-log.js");

/// The hero's page with the player log, `settle` of page time after the load, animations on,
/// media on. `None` (the test skips) without the fixture or without media.
pub(crate) fn hero(settle: Duration) -> Option<Page> {
    let Some(dir) = fixture("videojs-player") else {
        eprintln!("skipped: fixtures/js/videojs-player is missing");
        return None;
    };
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("fixture.json")).unwrap()).unwrap();
    let url = Url::parse(meta["url"].as_str().unwrap()).unwrap();
    let replay = Arc::new(InitScript::new(
        Arc::new(ReplayFetcher::load(&dir).unwrap()),
        url,
        PLAYER_LOG.to_owned(),
    ));
    let mut page = load_at_capture_animated(&dir, settle, replay, true);
    let media = value(
        &mut page,
        "document.createElement('video').canPlayType('video/mp4')",
    );
    if media == json!("") {
        eprintln!("skipped: this build has no media (the Cargo feature `media`)");
        return None;
    }
    Some(page)
}

/// The log of the player so far.
pub(crate) fn player_log(page: &mut Page) -> Vec<Value> {
    let dump = value(page, "window.__finalDump = true, window.__plogDump()");
    let dump: Value = serde_json::from_str(dump.as_str().unwrap()).unwrap();
    dump["log"].as_array().unwrap().clone()
}

/// The page's state (`window.__pstate()`: the video, the skin, the controls, the time display,
/// the menus).
pub(crate) fn state(page: &mut Page) -> Value {
    value(page, "JSON.parse(window.__pstate())")
}

/// What a step group did, as far as the exit test compares it.
#[derive(Debug)]
pub(crate) struct Group {
    /// The group's name in the steps file.
    pub(crate) name: String,
    /// The page's state after the group.
    pub(crate) state: Value,
    /// The events of the page's video (the throttled ones left out; `resize` only in a group
    /// with a seek, as `plog.py groups`).
    pub(crate) events: Vec<String>,
    /// The values that the page wrote to `currentTime`, rounded to 0.1 s.
    pub(crate) seek_targets: Vec<f64>,
    /// The calls and events of the Fullscreen API with the changes of the fullscreen button's
    /// label (`plog.py fullscreen`).
    pub(crate) fullscreen: Vec<String>,
}

/// Runs the groups (`[{name, steps}]`, the format of `tools/player/steps/*.json`) on `page`
/// and returns what each did.
pub(crate) fn run_groups(page: &mut Page, groups: &[Value]) -> Vec<Group> {
    let mut seen = player_log(page).len();
    let mut out = Vec::new();
    for group in groups {
        run_steps(page, group["steps"].as_array().unwrap()).unwrap();
        let log = player_log(page);
        let part = &log[seen.min(log.len())..];
        seen = log.len();
        out.push(Group {
            name: group["name"].as_str().unwrap().to_owned(),
            state: state(page),
            events: video_events(part),
            seek_targets: seek_targets(part),
            fullscreen: fullscreen_events(part),
        });
    }
    out
}

/// The events of the page's video in a part of the log, as `plog.py groups` has them.
fn video_events(part: &[Value]) -> Vec<String> {
    let events: Vec<&Value> = part
        .iter()
        .filter(|e| {
            e["k"] == "media-ev"
                && e["o"] == "video#1"
                && !["timeupdate", "progress", "stalled", "suspend"]
                    .contains(&e["ev"].as_str().unwrap())
        })
        .collect();
    let seeks = events.iter().any(|e| e["ev"] == "seeking");
    events
        .iter()
        .filter(|e| seeks || e["ev"] != "resize")
        .map(|e| e["ev"].as_str().unwrap().to_owned())
        .collect()
}

/// The values that the page wrote to `currentTime`, to 0.1 s.
fn seek_targets(part: &[Value]) -> Vec<f64> {
    part.iter()
        .filter(|e| e["k"] == "set" && e["p"] == "currentTime")
        .map(|e| (e["v"].as_f64().unwrap() * 10.0).round() / 10.0)
        .collect()
}

/// The calls and events of the Fullscreen API in order, and the changes of the fullscreen
/// button's `data-fullscreen` and `aria-label` (`plog.py`'s `fullscreen_groups`).
fn fullscreen_events(part: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in part {
        let kind = entry["k"].as_str().unwrap();
        if kind == "fs" && entry.get("later").is_none() {
            let name = entry["m"]
                .as_str()
                .or_else(|| entry["ev"].as_str())
                .unwrap();
            match entry["target"].as_str().or_else(|| entry["on"].as_str()) {
                Some(target) => out.push(format!("{name} {target}")),
                None => out.push(name.to_owned()),
            }
        } else if kind == "attr"
            && entry["el"]
                .as_str()
                .unwrap()
                .contains("media-fullscreen-button")
            && ["aria-label", "data-fullscreen"].contains(&entry["name"].as_str().unwrap())
        {
            let v = match &entry["v"] {
                Value::Null => "None".to_owned(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.push(format!("attr {}={v}", entry["name"].as_str().unwrap()));
        }
    }
    out
}

/// An element description (`tag#id.class`) without its generated id.
pub(crate) fn without_id(text: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for c in text.chars() {
        if c == '#' {
            skipping = true;
            continue;
        }
        if skipping && (c == '.' || c == '=' || c.is_whitespace()) {
            skipping = false;
        }
        if !skipping {
            out.push(c);
        }
    }
    out
}

/// The step groups of `scenario` in `data/videojs-player-groups-steps.json`.
pub(crate) fn group_steps(all: &str, scenario: &str) -> Vec<Value> {
    let all: Value = serde_json::from_str(all).unwrap();
    all[scenario].as_array().unwrap().clone()
}
