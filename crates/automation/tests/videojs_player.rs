//! M15 step 3c, the hero player of videojs.org (Video.js 10 with hls.js 1.7.4 over Media
//! Source Extensions) against Chromium: JavaScript on, media on, the replay of the local
//! fixture `fixtures/js/videojs-player` (git-ignored; the tests skip when it is missing, and
//! in a build without the feature `media`), 1280 x 800, the page clock in virtual time from
//! the capture's time, animations on. The pipelines decode in real time.
//!
//! The page runs with `tools/player/player-log.js` before its scripts, as Chromium's runs
//! (`swbtools replay --init-script`, docs/testing.md "The videojs.org player"), and a test
//! compares what `tools/player/plog.py expect` reduces of the log with Chromium's reduction of
//! the first of three runs (`data/videojs-player-chromium.json`; the runs agree except in
//! the playhead of a `resize` by up to 0.03 s and in the clicks of the quality menu, see
//! below): the events of the page's `video` in order with `readyState` and size, the playhead at
//! each `resize` (within [`RESIZE_TOLERANCE`]), the appends and removals of each source buffer
//! (bytes, ranges) and the events and calls of the source (`duration`, `sourceopen`,
//! `endOfStream()`, `sourceended`). The steps are the scenarios `idle`, `play-end` and
//! `quality` of `tools/player/steps/` (`data/videojs-player-steps.json`, made by
//! `tools/player/swb_run.py`): swb's steps take no real time, so the quality menu's clicks
//! wait to come at the playheads of Chromium's first run (7.1, 15.6 and 24.0 s).
//!
//! What the tests check, by the works items of M15 in `docs/roadmap.md`:
//!
//! - [`the_hero_loads_to_canplay_at_960_by_540`]: after the load and 2 s of page time the
//!   source holds the first segments (`readyState` 4, 960 x 540, `[0, 3.962]` buffered), with
//!   Chromium's events (item 1).
//! - [`the_hero_plays_to_the_end`]: a click on play plays the stream to `ended` at 35.925 s:
//!   the switch to 720p appends the init segment and the segments of the level, `resize` to
//!   1280 x 720 at segment 1 (3.96 s), `endOfStream()` after the last append, `pause` and
//!   `ended` (items 1, 8, 9).
//! - [`the_quality_menu_switches_the_rendition_and_the_stream_goes_on`]: the four choices
//!   (1080p 8.6 Mbit/s, 360p, 2160p, Auto): the same `remove` calls, appends, reopenings of
//!   the ended source (`sourceopen`), `duration` writes, `endOfStream()` calls and `resize`
//!   events as Chromium, with no error and no `waiting` (item 8).
//! - [`the_time_slider_shows_the_storyboard_thumbnails`]: the hover over the time slider shows
//!   the popup with the tile of the cue under the pointer and the time (item 3, M15 step 4b).
//!
//! In all of them no console error (item 12). One departure from Chromium's first run:
//! after the choice of 360p Chromium appends the first segment of the audio rendition
//! (51,283 bytes, `0 to 3.968 s`) before the segments ahead of the playhead, because the
//! playlist of the audio rendition arrives while its `remove()` calls still run (they finish
//! some ms after the call, as the reopening of the ended source goes through the demuxer), and
//! hls.js then takes the start position as its load position. swb's `remove()` is finished
//! by the time the playlist arrives, so hls.js loads at the playhead. The segment plays
//! nothing (the playhead is at 15 s).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{
    InitScript, console_errors, fixture, load_at_capture_animated, on_page_thread, value,
};
use serde_json::{Value, json};
use swb_automation::run_steps;
use swb_engine::{Page, Url};
use swb_net::ReplayFetcher;

/// The player log, run before the page's scripts.
const PLAYER_LOG: &str = include_str!("../../../tools/player/player-log.js");

/// What `tools/player/plog.py expect` reduced of Chromium's first run of each scenario.
const CHROMIUM: &str = include_str!("data/videojs-player-chromium.json");

/// The steps of each scenario (`tools/player/swb_run.py steps`).
const STEPS: &str = include_str!("data/videojs-player-steps.json");

/// The most that the playhead at a `resize` may differ from Chromium's (its three runs differ
/// by 0.03 s; the event comes when the first frame of the new size is current).
const RESIZE_TOLERANCE: f64 = 0.1;

/// The audio append that Chromium makes after the choice of 360p and swb does not (see the
/// module comment): the first segment of `audio-lo-0`.
const AUDIO_SEGMENT_0_OF_LO: &str = "append 51283";

/// The hero's page with the player log, `settle` of page time after the load. `None` (the test
/// skips) without the fixture or without media.
fn hero(settle: Duration) -> Option<Page> {
    let Some(dir) = fixture("videojs-player") else {
        eprintln!("skipped: fixtures/js/videojs-player is missing");
        return None;
    };
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("fixture.json")).unwrap()).unwrap();
    let url = Url::parse(meta["url"].as_str().unwrap()).unwrap();
    let fetcher = Arc::new(InitScript::new(
        Arc::new(ReplayFetcher::load(&dir).unwrap()),
        url,
        PLAYER_LOG.to_owned(),
    ));
    let mut page = load_at_capture_animated(&dir, settle, fetcher, true);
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

/// The log of the player after the steps of `scenario`.
fn player_log(page: &mut Page) -> Vec<Value> {
    let dump = value(page, "window.__finalDump = true, window.__plogDump()");
    let dump: Value = serde_json::from_str(dump.as_str().unwrap()).unwrap();
    dump["log"].as_array().unwrap().clone()
}

/// Runs the steps of `scenario`.
fn run_scenario(page: &mut Page, scenario: &str) {
    let steps: Value = serde_json::from_str(STEPS).unwrap();
    let steps = steps[scenario].as_array().unwrap();
    run_steps(page, steps).unwrap();
}

/// `tools/player/plog.py`'s `expected` for the log of a run: the parts that the tests compare.
fn expected(log: &[Value]) -> Value {
    let mut kinds: Vec<String> = Vec::new();
    let mut out = json!({"element": [], "resize": [], "video": [], "audio": [], "source": []});
    let push = |out: &mut Value, part: &str, text: String| {
        out[part].as_array_mut().unwrap().push(json!(text));
    };
    for entry in log {
        let kind = entry["k"].as_str().unwrap();
        let name = entry["m"]
            .as_str()
            .or_else(|| entry["ev"].as_str())
            .unwrap_or("");
        let object = entry["o"].as_str().unwrap_or("");
        let buffer = object
            .strip_prefix("sb#")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| kinds.get(n.checked_sub(1)?).cloned());
        match kind {
            "call" if name == "addSourceBuffer" => {
                let mime = entry["a"][0].as_str().unwrap();
                kinds.push(mime.split('/').next().unwrap().to_owned());
            }
            "call" if buffer.is_some() && name == "appendBuffer" => {
                push(
                    &mut out,
                    &buffer.unwrap(),
                    format!("append {}", entry["bytes"]),
                );
            }
            "call" if buffer.is_some() && name == "remove" => {
                let (a, b) = (
                    entry["a"][0].as_f64().unwrap(),
                    entry["a"][1].as_f64().unwrap(),
                );
                push(&mut out, &buffer.unwrap(), format!("remove {a:.3} {b:.3}"));
            }
            "call" if name == "endOfStream" => push(&mut out, "source", "endOfStream".to_owned()),
            "set" if entry["p"] == "duration" => {
                push(&mut out, "source", format!("duration {}", entry["v"]));
            }
            "ms-ev" => push(&mut out, "source", name.to_owned()),
            "media-ev"
                if object == "video#1"
                    && !["timeupdate", "progress", "stalled", "suspend"].contains(&name) =>
            {
                let (w, h) = (&entry["vw"], &entry["vh"]);
                push(
                    &mut out,
                    "element",
                    format!("{name} rs={} {w}x{h}", entry["rs"]),
                );
                if name == "resize" {
                    let ct = (entry["ct"].as_f64().unwrap() * 100.0).round() / 100.0;
                    out["resize"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!([w, h, ct]));
                }
            }
            _ => {}
        }
    }
    out
}

/// The differences between swb's reduced log and Chromium's `scenario`, `departures` removed
/// from Chromium's part `part` first.
fn differences(scenario: &str, log: &[Value], departures: &[(&str, &str)]) -> Vec<String> {
    let chromium: Value = serde_json::from_str(CHROMIUM).unwrap();
    let mut want = chromium[scenario].clone();
    for (part, text) in departures {
        let list = want[part].as_array_mut().unwrap();
        let before = list.len();
        list.retain(|v| v != text);
        assert!(
            list.len() < before,
            "{scenario}: Chromium's {part} has no {text:?} (departure)"
        );
    }
    let got = expected(log);
    let mut problems = Vec::new();
    for part in ["element", "video", "audio", "source"] {
        if got[part] != want[part] {
            problems.push(format!(
                "{scenario} {part}:\n  swb:      {}\n  Chromium: {}",
                got[part], want[part]
            ));
        }
    }
    let (got, want) = (
        got["resize"].as_array().unwrap(),
        want["resize"].as_array().unwrap(),
    );
    let sizes = |list: &[Value]| {
        list.iter()
            .map(|r| (r[0].clone(), r[1].clone()))
            .collect::<Vec<_>>()
    };
    if sizes(got) != sizes(want) {
        problems.push(format!(
            "{scenario} resize sizes: swb {got:?}, Chromium {want:?}"
        ));
    }
    for (g, w) in got.iter().zip(want) {
        let (g, w) = (g[2].as_f64().unwrap(), w[2].as_f64().unwrap());
        if (g - w).abs() > RESIZE_TOLERANCE {
            problems.push(format!("{scenario} resize at {g} s, Chromium at {w} s"));
        }
    }
    problems
}

/// No console error, no failure of the log's own hooks, no `waiting` of the page's video
/// and no error of the element.
fn assert_clean(page: &mut Page, log: &[Value], scenario: &str) {
    assert_eq!(
        console_errors(page),
        Vec::<String>::new(),
        "{scenario}: console errors"
    );
    let hook: Vec<&Value> = log.iter().filter(|e| e["k"] == "hook-error").collect();
    assert!(
        hook.is_empty(),
        "{scenario}: the log's hooks failed: {hook:?}"
    );
    let waiting = log
        .iter()
        .any(|e| e["k"] == "media-ev" && e["ev"] == "waiting");
    assert!(!waiting, "{scenario}: the video waited for data");
    assert_eq!(
        value(page, "document.querySelector('video').error"),
        Value::Null,
        "{scenario}: the element's error"
    );
}

#[test]
fn the_hero_loads_to_canplay_at_960_by_540() {
    on_page_thread(|| {
        let Some(mut page) = hero(Duration::from_millis(2000)) else {
            return;
        };
        run_scenario(&mut page, "idle");
        let log = player_log(&mut page);
        let state = value(
            &mut page,
            "(() => { const v = document.querySelector('video'); \
             return [v.readyState, v.videoWidth, v.videoHeight, v.paused, v.ended, v.currentTime, \
             v.buffered.length, v.buffered.start(0), Math.round(v.buffered.end(0) * 1000) / 1000, \
             v.duration]; })()",
        );
        assert_eq!(
            state,
            json!([4, 960, 540, true, false, 0, 1, 0, 3.962, 35.95354])
        );
        assert_eq!(differences("idle", &log, &[]), Vec::<String>::new());
        assert_clean(&mut page, &log, "idle");
    });
}

#[test]
fn the_hero_plays_to_the_end() {
    on_page_thread(|| {
        let Some(mut page) = hero(Duration::from_millis(2000)) else {
            return;
        };
        run_scenario(&mut page, "play-end");
        let log = player_log(&mut page);
        let state = value(
            &mut page,
            "(() => { const v = document.querySelector('video'); \
             return [v.readyState, v.videoWidth, v.videoHeight, v.paused, v.ended, \
             Math.round(v.currentTime * 1000) / 1000, v.duration]; })()",
        );
        assert_eq!(state, json!([4, 1280, 720, true, true, 35.925, 35.925_333]));
        assert_eq!(differences("play-end", &log, &[]), Vec::<String>::new());
        assert_clean(&mut page, &log, "play-end");
    });
}

#[test]
fn the_quality_menu_switches_the_rendition_and_the_stream_goes_on() {
    on_page_thread(|| {
        let Some(mut page) = hero(Duration::from_millis(2000)) else {
            return;
        };
        run_scenario(&mut page, "quality");
        let log = player_log(&mut page);
        let problems = differences("quality", &log, &[("audio", AUDIO_SEGMENT_0_OF_LO)]);
        assert_eq!(problems, Vec::<String>::new());
        // The 360p choice shows 640 x 360 at its playhead, and the last frame is 2160p.
        let got = expected(&log);
        let resize: Vec<(u64, u64)> = got["resize"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r[0].as_u64().unwrap(), r[1].as_u64().unwrap()))
            .collect();
        assert_eq!(
            resize,
            [
                (960, 540),
                (1280, 720),
                (1920, 1080),
                (640, 360),
                (3840, 2160)
            ]
        );
        let at_360 = got["resize"][3][2].as_f64().unwrap();
        assert!((19.9..=20.1).contains(&at_360), "640 x 360 at {at_360} s");
        let ended = value(
            &mut page,
            "(() => { const v = document.querySelector('video'); \
             return [v.ended, v.videoWidth, v.videoHeight, Math.round(v.currentTime * 1000) / 1000]; })()",
        );
        assert_eq!(ended, json!([true, 3840, 2160, 35.925]));
        assert_clean(&mut page, &log, "quality");
    });
}

/// The groups of steps of the scenario `hover-timeline` (a move into the player, then the
/// pointer at 25, 50 and 95 % of the time slider and at 0 %, and out of it).
const HOVER_STEPS: &str = include_str!("../../../tools/player/steps/hover-timeline.json");

/// What `tools/player/plog.py thumbs` reduced of Chromium's run of `hover-timeline` after
/// each group: the popup of the preview, its image's transform and the slider's label.
const THUMBNAILS: &str = include_str!("data/videojs-player-thumbnails.json");

/// The state of the timeline preview, reduced as `plog.py thumbs` does.
const THUMBNAIL_STATE: &str = "(() => { const s = JSON.parse(window.__pstate()); \
    const t = s.thumb || {}; const i = s.thumbImg || {}; const p = s.preview || {}; \
    return {popup: t.r, opacity: t.op, transform: i.tr, image: [i.w, i.h, i.nw, i.nh], \
    label: s.timeValue, preview: p.data}; })()";

/// M15 step 4b, works item 3: the hover over the time slider shows the popup with the
/// storyboard tile of the cue under the pointer and the time, as Chromium (diagnosis 3.4:
/// (-577, -110) at 0:08, (-1, -1) at 0:00, 190 x 106 popup that follows the pointer, a fade
/// out when it leaves). The reference is Chromium's run without picture-in-picture
/// (`out/m15-f4b/chromium-hover-timeline-nopip-1.json`, `--init-eval 'window.__PLAYER_OPTS =
/// {delete: ["requestPictureInPicture", "pictureInPictureEnabled"]}'`; the three runs agree):
/// swb reports picture-in-picture unavailable, so the skin renders no button for it, and with
/// the Fullscreen API (M15 step 5) it renders the fullscreen button, so the time slider is as
/// narrow as in that run (936.6 px wide before step 5, when the skin had neither button; 866
/// px with both). The same pointer gives 0:17 and 0:32 and the thumbnail offsets (-385, -326)
/// and (-385, -651); with neither button they were 0:16 and 0:31 and (-193, ...).
#[test]
fn the_time_slider_shows_the_storyboard_thumbnails() {
    on_page_thread(|| {
        let Some(mut page) = hero(Duration::from_millis(2000)) else {
            return;
        };
        let groups: Vec<Value> = serde_json::from_str(HOVER_STEPS).unwrap();
        let want: Vec<Value> = serde_json::from_str(THUMBNAILS).unwrap();
        assert_eq!(groups.len(), want.len());
        for (group, want) in groups.iter().zip(&want) {
            let steps = group["steps"].as_array().unwrap();
            run_steps(&mut page, steps).unwrap();
            let got = value(&mut page, THUMBNAIL_STATE);
            let name = group["name"].as_str().unwrap();
            // The popup of a hidden preview sits at a sub-pixel position that Chromium
            // rounds to 110 and 111 in different runs of the same state: 1 px.
            let near = |a: &Value, b: &Value| {
                let (a, b) = (a.as_array().unwrap(), b.as_array().unwrap());
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(x, y)| (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() <= 1.0)
            };
            assert!(
                near(&got["popup"], &want["popup"]),
                "{name}: popup {} against Chromium's {}",
                got["popup"],
                want["popup"]
            );
            for key in ["opacity", "transform", "image", "label", "preview"] {
                assert_eq!(got[key], want[key], "{name}: {key}");
            }
        }
        let log = player_log(&mut page);
        assert_eq!(
            differences("hover-timeline", &log, &[]),
            Vec::<String>::new()
        );
        assert_clean(&mut page, &log, "hover-timeline");
        // The track holds the storyboard, and no cue is active while the video has not
        // played (Chromium: none until the first seek or start of playback).
        assert_eq!(
            value(
                &mut page,
                "(() => { const t = document.querySelector('video').textTracks[0]; \
                 return [t.cues.length, t.activeCues.length, t.mode]; })()"
            ),
            json!([36, 0, "hidden"])
        );
    });
}

/// The groups of steps of the scenario `fullscreen`: the button, Escape (a key of the page in
/// headless Chromium), the key `f`, the API, a double click and `documentElement`.
const FULLSCREEN_STEPS: &str = include_str!("../../../tools/player/steps/fullscreen.json");

/// What `tools/player/plog.py fullscreen` reduced of Chromium's run of `fullscreen` (the three
/// runs agree) after each group: the fullscreen element, the skin's `data-*` and the calls and
/// events of the Fullscreen API with the changes of the button's label.
const FULLSCREEN: &str = include_str!("data/videojs-player-fullscreen.json");

/// `plog.py`'s `fullscreen_groups` for the log of a run of `fullscreen` and the states after
/// each group: the calls and events of the Fullscreen API in order, and the changes of the
/// fullscreen button's `data-fullscreen` and `aria-label`.
fn fullscreen_events(log: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in log {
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

/// M15 step 5, works item 4: the fullscreen scenario of the hero (the player's button, `f`, a
/// double click, the API on the container and on `documentElement`, and Escape, which is a key
/// of the page in headless Chromium) gives Chromium's states after each group: the fullscreen
/// element, the skin's `data-*` attributes, and the calls and events of the Fullscreen API with
/// the label of the button (`Enter fullscreen`, `Exit fullscreen`). The reference is Chromium's
/// run without picture-in-picture (`out/m15-f5/chromium-fullscreen-nopip-1.json`; the plain
/// runs give the same groups). The container fills the viewport: the log's `rect` of the
/// `fullscreenchange` is 0, 0, 1280 x 800.
#[test]
fn the_fullscreen_scenario_gives_chromiums_states() {
    on_page_thread(|| {
        let Some(mut page) = hero(Duration::from_millis(2000)) else {
            return;
        };
        let groups: Vec<Value> = serde_json::from_str(FULLSCREEN_STEPS).unwrap();
        let want: Vec<Value> = serde_json::from_str(FULLSCREEN).unwrap();
        assert_eq!(groups.len(), want.len());
        let mut seen = 0;
        for (group, want) in groups.iter().zip(&want) {
            let name = group["name"].as_str().unwrap();
            run_steps(&mut page, group["steps"].as_array().unwrap()).unwrap();
            let state = value(&mut page, "JSON.parse(window.__pstate())");
            assert_eq!(
                state["fsEl"], want["fsEl"],
                "{name}: the fullscreen element"
            );
            assert_eq!(
                state["skin"], want["skin"],
                "{name}: the skin's data attributes"
            );
            let log = player_log(&mut page);
            let events = fullscreen_events(&log[seen..]);
            seen = log.len();
            let want_events: Vec<String> = want["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(
                events, want_events,
                "{name}: the Fullscreen API's calls and events"
            );
        }
        // The container filled the viewport while it was fullscreen.
        let log = player_log(&mut page);
        let rects: Vec<&Value> = log
            .iter()
            .filter(|e| e["k"] == "fs" && e["ev"] == "fullscreenchange" && e.get("rect").is_some())
            .collect();
        assert!(rects.len() >= 4);
        assert_eq!(rects[0]["rect"], json!([0, 0, 1280, 800]));
        assert_clean(&mut page, &log, "fullscreen");
    });
}

/// The cost measurement's init script.
const COST_SCRIPT: &str = include_str!("data/videojs-player-cost.js");

/// A page of the hero in real time (the page clock runs from the capture's time), with
/// `script` before the page's scripts if given, 1.5 s after the load.
fn real_time_hero(dir: &std::path::Path, script: Option<&str>) -> Page {
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("fixture.json")).unwrap()).unwrap();
    let url = Url::parse(meta["url"].as_str().unwrap()).unwrap();
    let replay: Arc<dyn swb_net::Fetcher> = Arc::new(ReplayFetcher::load(dir).unwrap());
    let fetcher: Arc<dyn swb_net::Fetcher> = match script {
        Some(script) => Arc::new(InitScript::new(replay, url, script.to_owned())),
        None => replay,
    };
    let (mut page, url) = common::replay_page_with(dir, true, fetcher, true);
    page.set_media(true);
    let captured: jiff::Timestamp = meta["captured"].as_str().unwrap().parse().unwrap();
    page.set_clock(swb_engine::PageClock::new(
        swb_engine::ClockMode::Real,
        Some(captured.as_millisecond() as f64),
    ));
    page.navigate(url);
    assert!(page.wait_until_loaded(Duration::from_secs(60)));
    page.run_event_loop(Duration::from_millis(1500), Duration::from_secs(60));
    page
}

/// The cost of one read of the media members that the page makes thousands of times, in ns
/// (a loop of 200,000 reads; the cost of the loop's own call is taken off).
fn read_costs(page: &mut Page) -> Value {
    value(
        page,
        "(() => { const v = document.querySelector('video'); const N = 200000; \
         const time = (f) => { const t0 = performance.now(); let s = 0; \
           for (let i = 0; i < N; i++) s += f(); return (performance.now() - t0) * 1e6 / N; }; \
         const base = time(() => 1); \
         const net = (f) => Math.round((time(f) - base) * 10) / 10; \
         return { loop: Math.round(base * 10) / 10, currentTime: net(() => v.currentTime), \
           paused: net(() => v.paused ? 1 : 0), readyState: net(() => v.readyState), \
           bufferedLength: net(() => v.buffered.length), \
           bufferedEnd: net(() => v.buffered.end(0)) }; })()",
    )
}

/// The window's frame loop without a window, as `swb --frame-loop-ms` runs it but with no scroll
/// (the hero stays in view): runs for `seconds`, calls `at` after each turn with the time since
/// the start and the page.
fn frame_loop(page: &mut Page, seconds: f64, mut at: impl FnMut(f64, &mut Page)) {
    page.set_paints_frames(true);
    let (w, h) = swb_engine::device_size(page.viewport(), page.scale()).unwrap();
    let mut pixmap = swb_engine::Pixmap::new(w, h).unwrap();
    page.render(&mut pixmap);
    let started = std::time::Instant::now();
    while started.elapsed().as_secs_f64() < seconds {
        page.process_network();
        page.pump();
        if page.frame_outdated() {
            page.render_update(&mut pixmap);
        }
        at(started.elapsed().as_secs_f64(), page);
        let now = std::time::Instant::now();
        let until = page
            .next_task_instant()
            .map_or(now + Duration::from_millis(5), |t| {
                t.min(now + Duration::from_millis(5))
            });
        std::thread::sleep(until.saturating_duration_since(now));
    }
}

/// M15 step 3c, works item 10: the costs of the hero on the page thread, in real time with the
/// media pipelines (run it in a release build; it prints the numbers):
/// `cargo test --release --features swb/media -p swb-automation -p swb --test videojs_player
/// -- --ignored --nocapture`. The numbers are in the notes of ADR 0048 (M15 step 3c).
#[test]
#[ignore = "a measurement: it prints numbers and asserts nothing about them"]
fn the_costs_of_the_hero_on_the_page_thread() {
    on_page_thread(|| {
        let Some(dir) = fixture("videojs-player") else {
            return;
        };
        // The cost of the reads, on a page without the counting script.
        let mut plain = real_time_hero(&dir, None);
        println!("reads (ns each): {}", read_costs(&mut plain));
        drop(plain);
        let mut page = real_time_hero(&dir, Some(COST_SCRIPT));
        let load = value(&mut page, "JSON.stringify(window.__cost.t)");
        println!("load times (ms since the navigation): {load}");
        let before = page.media_counters();
        let counters = std::cell::RefCell::new(Vec::new());
        run_steps(
            &mut page,
            &[
                json!({"hover": [640, 300]}),
                json!({"click": ".media-play-button:visible >> nth=0"}),
            ],
        )
        .unwrap();
        let mut first_shown = None;
        frame_loop(&mut page, 26.0, |t, page| {
            let c = page.media_counters();
            if first_shown.is_none() && c.shown > before.shown {
                first_shown = Some(t);
            }
            // One sample a second.
            let mut done = counters.borrow_mut();
            if t >= done.len() as f64 + 1.0 {
                done.push((t, c));
            }
        });
        println!(
            "first frame shown {first_shown:?} s after the click (shown before: {})",
            before.shown
        );
        let done = counters.borrow();
        let dropped: Vec<u64> = done.iter().map(|(_, c)| c.dropped).collect();
        println!("dropped frames at each second: {dropped:?}");
        let (a, b) = (done[4], done[24]);
        println!(
            "20 s at 720p: {:.2} s: shown {}, dropped {}, decoded {}, converted {} (due {:.0})",
            b.0 - a.0,
            b.1.shown - a.1.shown,
            b.1.dropped - a.1.dropped,
            b.1.decoded - a.1.decoded,
            b.1.converted - a.1.converted,
            (b.0 - a.0) * 24.0
        );
        let cost = value(&mut page, "JSON.stringify(window.__cost)");
        let cost: Value = serde_json::from_str(cost.as_str().unwrap()).unwrap();
        println!("reads by the page in the whole run: {}", cost["reads"]);
        let appends = cost["appends"].as_array().unwrap();
        let slowest = appends
            .iter()
            .map(|a| a["ms"].as_f64().unwrap())
            .fold(0.0, f64::max);
        let video: Vec<f64> = appends
            .iter()
            .filter(|a| a["kind"] == "video" && a["bytes"].as_u64().unwrap() > 100_000)
            .map(|a| a["ms"].as_f64().unwrap())
            .collect();
        println!(
            "appendBuffer calls: {}, slowest {slowest:.2} ms; video segments {} (ms each): {video:.2?}",
            appends.len(),
            video.len()
        );
        println!("{}", cost["xhr"]);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log of a play with one switch, as `player-log.js` writes it.
    fn log() -> Vec<Value> {
        vec![
            json!({"k": "call", "m": "addSourceBuffer", "a": ["video/mp4;codecs=avc1.640020"]}),
            json!({"k": "call", "m": "addSourceBuffer", "a": ["audio/mp4;codecs=mp4a.40.2"]}),
            json!({"k": "call", "o": "sb#1", "m": "appendBuffer", "bytes": 676}),
            json!({"k": "call", "o": "sb#2", "m": "appendBuffer", "bytes": 620}),
            json!({"k": "media-ev", "o": "video#1", "ev": "resize", "rs": 1, "vw": 960, "vh": 540, "ct": 0}),
            json!({"k": "media-ev", "o": "video#1", "ev": "timeupdate", "rs": 4, "vw": 960, "vh": 540, "ct": 1}),
            json!({"k": "media-ev", "o": "video#2", "ev": "volumechange", "rs": 0, "vw": 0, "vh": 0, "ct": 0}),
            json!({"k": "call", "o": "sb#1", "m": "remove", "a": [12.971_288, 35.925_333]}),
            json!({"k": "set", "o": "ms#1", "p": "duration", "v": 35.95354}),
            json!({"k": "ms-ev", "o": "ms#1", "ev": "sourceopen", "rs": "open"}),
            json!({"k": "call", "o": "ms#1", "m": "endOfStream", "a": []}),
        ]
    }

    #[test]
    fn the_reduction_keeps_the_parts_in_order() {
        let got = expected(&log());
        assert_eq!(got["video"], json!(["append 676", "remove 12.971 35.925"]));
        assert_eq!(got["audio"], json!(["append 620"]));
        assert_eq!(got["element"], json!(["resize rs=1 960x540"]));
        assert_eq!(got["resize"], json!([[960, 540, 0.0]]));
        assert_eq!(
            got["source"],
            json!(["duration 35.95354", "sourceopen", "endOfStream"])
        );
    }

    #[test]
    fn a_different_log_is_a_difference() {
        let problems = differences("idle", &log(), &[]);
        let parts: Vec<&str> = problems
            .iter()
            .map(|p| p.split(':').next().unwrap())
            .collect();
        assert_eq!(
            parts,
            ["idle element", "idle video", "idle audio", "idle source"]
        );
    }

    #[test]
    fn a_missing_departure_fails_the_comparison() {
        let result =
            std::panic::catch_unwind(|| differences("idle", &log(), &[("audio", "append 1")]));
        assert!(result.is_err());
    }

    #[test]
    fn the_checked_in_data_has_the_three_scenarios_and_the_steps() {
        let chromium: Value = serde_json::from_str(CHROMIUM).unwrap();
        let steps: Value = serde_json::from_str(STEPS).unwrap();
        for scenario in ["idle", "play-end", "quality"] {
            assert_ne!(chromium[scenario]["element"].as_array().unwrap().len(), 0);
            assert_ne!(steps[scenario].as_array().unwrap().len(), 0);
        }
        assert!(PLAYER_LOG.len() > 1000);
    }
}
