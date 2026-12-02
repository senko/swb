//! M15 step 4b (ADR 0048 section 9 and its notes of step 4b): the cue
//! timeline of a playing media element in costly and hostile shapes, in a
//! media build (an MP4 of 10 s plays on the media clock in virtual time).
//! The cases that compare with Chromium are in `vtt_tracks.rs`; here are
//! what the probe cannot hold: 100,000 cues with one start, 100,000 cues of
//! 1 ms, a script that changes `startTime` in a `cuechange` handler, and
//! `addCue` and `removeCue` in a loop while the media plays. Each must
//! finish (the evaluation times out at 60 s of real time), keep the active
//! cues consistent, and not panic.

#![cfg(feature = "media")]
// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::media_probe::evaluate_strict as evaluate;
use common::media_site::MediaSite;
use common::{new_page, on_page_thread};
use serde_json::{Value, json};
use swb_engine::{ClockMode, Page, PageClock, Size, Url};
use swb_net::Fetcher;

/// A page with a `video` that has loaded `clip.mp4`'s metadata, in virtual
/// time with JavaScript on.
fn page() -> Page {
    let html = "<!DOCTYPE html><body><video id=v muted src=clip.mp4></video>";
    let mut site = MediaSite::new("case-1", html);
    site.add_file("clip.mp4", "fixtures/media/mp4-h264-aac-long.mp4");
    let mut page = new_page(
        Arc::new(site) as Arc<dyn Fetcher>,
        2,
        Size::new(800.0, 600.0),
    );
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.set_evaluation_activation(true);
    page.navigate(Url::parse(&MediaSite::page_url("case-1")).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page
}

/// Runs `script` (the body of an async function) on a new page and returns
/// its value and the real time that it took.
fn run(script: &str) -> (Value, Duration) {
    let script = script.to_owned();
    on_page_thread(move || {
        let mut page = page();
        let js = format!(
            "(async () => {{
              const v = document.getElementById('v');
              const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
              const seeked = () => new Promise((r) => v.addEventListener('seeked', r, {{once: true}}));
              if (v.readyState < 1) await new Promise((r) => v.addEventListener('loadedmetadata', r, {{once: true}}));
              {script}
            }})()"
        );
        let start = Instant::now();
        let value = evaluate(&mut page, &js);
        (value, start.elapsed())
    })
}

/// 100,000 cues with one start and one end: one update enters them all (one
/// `cuechange`, 100,000 `enter` events at cues that have a listener), one
/// update exits them.
#[test]
fn a_hundred_thousand_cues_with_one_start_enter_in_one_update() {
    let (got, took) = run("const t = v.addTextTrack('metadata');
         let enters = 0, exits = 0, changes = 0, maxActive = 0;
         for (let i = 0; i < 100000; i++) {
           const c = new VTTCue(1, 2, 'x');
           c.addEventListener('enter', () => enters++); c.addEventListener('exit', () => exits++);
           t.addCue(c);
         }
         t.oncuechange = () => { changes++; maxActive = Math.max(maxActive, t.activeCues.length); };
         v.currentTime = 0; await seeked();
         v.play();
         await sleep(3500);
         v.pause();
         return {enters, exits, changes, maxActive, active: t.activeCues.length, n: t.cues.length,
                 playing: v.currentTime > 3};");
    assert_eq!(
        got,
        json!({"enters": 100_000, "exits": 100_000, "changes": 2, "maxActive": 100_000,
               "active": 0, "n": 100_000, "playing": true})
    );
    eprintln!("100,000 cues with one start: {took:?}");
}

/// 100,000 cues of 1 ms on a timeline of 100 s: a boundary every millisecond
/// of the 3 s that play. Each update touches the few cues at the boundary.
#[test]
fn a_boundary_every_millisecond() {
    let (got, took) = run(
        "const t = v.addTextTrack('metadata');
         for (let i = 0; i < 100000; i++) t.addCue(new VTTCue(i / 1000, (i + 1) / 1000, 'x'));
         let changes = 0, maxActive = 0, wrong = 0;
         t.oncuechange = () => {
           changes++; maxActive = Math.max(maxActive, t.activeCues.length);
           for (const c of t.activeCues) if (c.startTime > v.currentTime + 1e-6 || c.endTime < v.currentTime - 1e-6) wrong++;
         };
         v.currentTime = 0; await seeked();
         v.play();
         await sleep(3000);
         v.pause();
         return {many: changes > 2500, maxActive, wrong, n: t.cues.length};",
    );
    assert_eq!(got["many"], json!(true), "{got}");
    assert_eq!(got["wrong"], json!(0), "{got}");
    assert!(got["maxActive"].as_u64().unwrap() <= 2, "{got}");
    assert_eq!(got["n"], json!(100_000));
    eprintln!("100,000 cues of 1 ms, 3 s of play: {took:?}");
}

/// A `cuechange` handler that moves the cue that it saw: each change is one
/// more event in a task of its own, and the script stops it.
#[test]
fn a_script_that_changes_start_time_in_a_cuechange_handler() {
    let (got, _) = run("const t = v.addTextTrack('metadata');
         const c = new VTTCue(0.5, 3, 'x');
         t.addCue(c);
         let n = 0;
         t.oncuechange = () => { n++; if (n < 300) c.startTime = 0.5 + n * 0.001; };
         v.currentTime = 1; await seeked();
         await sleep(100);
         return {n, start: c.startTime, active: t.activeCues.length};");
    assert_eq!(
        got,
        json!({"n": 300, "start": 0.5 + 299.0 * 0.001, "active": 1})
    );
}

/// `addCue` and `removeCue` and the reads of the lists, many times while
/// the media plays: the active cues stay those at the position.
#[test]
fn add_cue_and_remove_cue_in_a_loop_while_playing() {
    let (got, _) = run(
        "const t = v.addTextTrack('metadata');
         let enters = 0;
         v.currentTime = 0; await seeked();
         v.play();
         await sleep(50);
         let last = null, bad = 0, added = 0;
         for (let i = 0; i < 400; i++) {
           await sleep(5);
           const now = v.currentTime;
           const c = new VTTCue(now - 0.002, now + 0.3, 'c' + i);
           c.addEventListener('enter', () => enters++);
           t.addCue(c); added++;
           if (last) t.removeCue(last);
           last = c;
           const act = Array.from(t.activeCues);
           if (act.length !== 1 || act[0] !== c || t.cues.length !== 1) bad++;
         }
         v.pause();
         return {bad, added, active: t.activeCues.length, cues: t.cues.length, enters: enters > 300};",
    );
    assert_eq!(
        got,
        json!({"bad": 0, "added": 400, "active": 1, "cues": 1, "enters": true})
    );
}

/// The M15 step 4b review: 10,000 cues that end before they start, at the
/// position of a seek, and 1,000 `addCue` calls after it. Each call brings
/// the flags to the position; at the same position nothing changes, so no
/// cue fires (each fired `enter` and `exit` at every call before the fix:
/// 2 x 10^7 events waiting). Playback then counts them once, at its first
/// update (the boundary at 1.2 s; HTML step 6: a start at the last
/// position).
#[test]
fn edits_at_the_position_do_not_fire_missed_cues_again() {
    let (got, took) = run("const t = v.addTextTrack('metadata');
         let enters = 0, exits = 0;
         for (let i = 0; i < 10000; i++) {
           const c = new VTTCue(1, 0.5, 'x');
           c.onenter = () => enters++; c.onexit = () => exits++;
           t.addCue(c);
         }
         v.currentTime = 1; await seeked();
         for (let i = 0; i < 1000; i++) t.addCue(new VTTCue(1.2, 6, 'y'));
         await sleep(100);
         const before = [enters, exits];
         v.play();
         await sleep(300);
         v.pause();
         await sleep(100);
         return {before, enters, exits, n: t.cues.length};");
    assert_eq!(
        got,
        json!({"before": [0, 0], "enters": 10_000, "exits": 10_000, "n": 11_000})
    );
    eprintln!("1,000 edits at a position with 10,000 missed cues: {took:?}");
}

/// A track whose cues are all past the end of the media: a boundary that
/// the playback never reaches (no wake-up, no event), and `ended` stays
/// correct.
#[test]
fn cues_past_the_end_do_not_keep_the_element_awake() {
    let (got, _) = run("const t = v.addTextTrack('metadata');
         t.addCue(new VTTCue(50, 60, 'late'));
         let changes = 0; t.oncuechange = () => changes++;
         v.currentTime = 9; await seeked();
         v.play();
         await sleep(2000);
         return {ended: v.ended, paused: v.paused, changes, active: t.activeCues.length};");
    assert_eq!(
        got,
        json!({"ended": true, "paused": true, "changes": 0, "active": 0})
    );
}
