//! A live stream that waits for the network (M16 step 2b, ADR 0047 section
//! 11 and "Implementation notes (M16 step 2b)"; Chromium's answers:
//! `docs/live-audio-diagnosis.md` sections 9.4 and 9.5): a pause of the data
//! longer than the buffered audio is `waiting`, `stalled` and no `error`
//! however long, and playback goes on where it stopped when data comes; a
//! stream that sends no byte after the head is no error either, and the page
//! can still free the load; a stream that the server closes has its real
//! `duration` (`durationchange`) before the playback reaches the end, and
//! then `ended`.
//!
//! The server is `common/live_site.rs` (the committed test stream
//! `live-mp3.mp3`, 96 kbit/s, 60 s, served as a station does: no length, no
//! ranges); the page opens its gates with `fetch`, so the order of the
//! stream and of the page's events is fixed. The pages run in virtual time:
//! the media clock and the page's timers move together, and a reader that
//! waits for the network holds virtual time for the pipeline's limit (set to
//! 1 s of real time here, `Page::set_media_stall_limit`) and then lets it
//! go on. The trickle test runs in real time. The tests need the feature
//! `media` (`just test-media`).

#![cfg(feature = "media")]
// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::live_site::{LiveSite, Step};
use common::media_probe::evaluate_strict as evaluate;
use common::on_page_thread;
use serde_json::Value;
use swb_engine::{ClockMode, Page, PageClock, Size, Url};
use swb_net::Fetcher;

const FOLDER: &str = "case-1";
const MP3: &str = "fixtures/media/live-mp3.mp3";
/// The stream is the file twice (120 s). The burst is 17 blocks of 64 KiB of
/// the byte source: 92.8 s of the 96 kbit/s stream, and more than the 1 MiB
/// that the byte source must hold before virtual time delivers the metadata
/// (`SETTLE_BYTES`): a station's burst is 1.07 MB.
const BURST: usize = 17 * 65_536;
const BURST_END_S: f64 = BURST as f64 / 12_000.0;

/// Script helpers: `watch(a)` logs the element's events with their page
/// time (ms); `sleep`; `state(a)`.
const HELPERS: &str = "<script>
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = [];
let t0 = 0;
function watch(a) {
  for (const n of ['loadstart', 'loadedmetadata', 'durationchange', 'playing', 'canplay', 'canplaythrough',
                   'waiting', 'stalled', 'progress', 'suspend', 'pause', 'ended', 'error', 'abort', 'emptied']) {
    a.addEventListener(n, () => log.push([n, Math.round(performance.now() - t0), a.readyState, a.networkState]));
  }
}
const state = (a) => ({ct: a.currentTime, rs: a.readyState, ns: a.networkState, err: a.error && a.error.code,
  paused: a.paused, ended: a.ended, d: a.duration});
</script>";

/// A page of the live site in virtual time, with the pipeline limit of 1 s
/// of real time (a loaded machine that delays a burst by 300 ms must not
/// release virtual time early: review of step 2b).
fn open_page(steps: Vec<Step>) -> (Page, Arc<LiveSite>) {
    open_page_in(ClockMode::Virtual, steps)
}

/// [`open_page`] with the page clock in `mode`.
fn open_page_in(mode: ClockMode, steps: Vec<Step>) -> (Page, Arc<LiveSite>) {
    let html = format!("<!DOCTYPE html>{HELPERS}<body>");
    let site = Arc::new(LiveSite::new(FOLDER, &html, MP3, 2, steps));
    let mut page = common::new_page(
        Arc::clone(&site) as Arc<dyn Fetcher>,
        2,
        Size::new(800.0, 600.0),
    );
    page.set_javascript(true);
    page.set_clock(PageClock::new(mode, None));
    page.set_evaluation_activation(true);
    page.set_media_stall_limit(Duration::from_secs(1));
    page.navigate(Url::parse(&format!("http://main.test/{FOLDER}/{FOLDER}.html")).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    (page, site)
}

/// The log's entries named `name`: their page times in ms.
fn times(log: &Value, name: &str) -> Vec<i64> {
    log.as_array()
        .unwrap()
        .iter()
        .filter(|e| e[0] == name)
        .map(|e| e[1].as_i64().unwrap())
        .collect()
}

fn names(log: &Value) -> Vec<String> {
    log.as_array()
        .unwrap()
        .iter()
        .map(|e| e[0].as_str().unwrap().to_owned())
        .collect()
}

/// A pause of the data that is longer than the buffered audio (the burst
/// is 92.8 s of the 120 s, the pause 20 s of page time): `waiting` where the data ends,
/// `stalled` once, no `error`, `readyState` 2 and `networkState` 2 while it
/// waits; when the data comes `progress`, `canplay`, `playing`, the position
/// goes on where it stopped (no jump), and the end by close follows with
/// `durationchange` and `ended` (Chromium, 9.4 and 9.5).
#[test]
fn a_pause_longer_than_the_buffer_is_a_wait_and_playback_goes_on() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![
            Step::Send(BURST),
            Step::Gate("resume"),
            Step::Send(usize::MAX),
        ]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              await a.play();
              await sleep(115000);
              const mid = state(a);
              const midLog = log.length;
              await fetch('__open/resume');
              // The data reaches the pipeline in real time: wait for it
              // (`__wait` holds virtual time for 25 ms of real time).
              for (let i = 0; i < 400 && a.readyState < 4; i++) await fetch('__wait');
              const resumed = state(a);
              await sleep(60000);
              return {log, mid, midLog, resumed, end: state(a)};
            })()",
        );
        let log = &got["log"];
        let order = names(log);
        // No error, ever: not in the 20 s of the pause, not later.
        assert!(!order.contains(&"error".to_owned()), "{order:?}");
        assert_eq!(got["mid"]["err"], Value::Null, "{got}");
        assert_eq!(got["end"]["err"], Value::Null, "{got}");
        // The wait: the position stopped where the data ends (the 17 blocks
        // are 92.8 s), `HAVE_CURRENT_DATA`, `NETWORK_LOADING`, not paused.
        let mid = &got["mid"];
        let ct = mid["ct"].as_f64().unwrap();
        // (Step 2e: the demux thread decodes its audio backlog before it
        // waits in the source, so the position stops within 0.6 s of the end
        // of the data: the bytes that the source holds back, fewer than 4
        // KiB, are 0.34 s of this stream. Before it was up to 2 s early.)
        assert!(
            (BURST_END_S - 0.6..=BURST_END_S + 0.1).contains(&ct),
            "stopped at {ct}: {got}"
        );
        assert_eq!(mid["rs"], 2, "{got}");
        assert_eq!(mid["ns"], 2, "{got}");
        assert_eq!(mid["paused"], false, "{got}");
        assert_eq!(mid["ended"], false, "{got}");
        // `waiting` at the end of the data, then `stalled`, once (before the
        // resume: the entries up to `midLog`).
        let before: Vec<&Value> = log.as_array().unwrap()
            [..got["midLog"].as_u64().unwrap() as usize]
            .iter()
            .collect();
        let waiting: Vec<i64> = before
            .iter()
            .filter(|e| e[0] == "waiting")
            .map(|e| e[1].as_i64().unwrap())
            .collect();
        let stalled: Vec<i64> = before
            .iter()
            .filter(|e| e[0] == "stalled")
            .map(|e| e[1].as_i64().unwrap())
            .collect();
        assert_eq!(stalled.len(), 1, "stalled once per stall: {order:?}");
        let last_waiting = *waiting.last().expect("waiting");
        let end_ms = (BURST_END_S * 1000.0) as i64;
        assert!(
            (end_ms - 600..=end_ms + 200).contains(&last_waiting),
            "waiting at {last_waiting} ms: {log}"
        );
        let gap = stalled[0] - last_waiting;
        assert!(
            (1_000..=3_400).contains(&gap),
            "stalled {gap} ms after waiting: {log}"
        );
        // The data comes: `progress`, then `canplay` and `playing`, and the
        // playback goes on where it stopped (no jump to the live edge).
        let resumed = &got["resumed"];
        assert_eq!(resumed["rs"], 4, "{got}");
        let moved = resumed["ct"].as_f64().unwrap() - ct;
        assert!((0.0..=1.0).contains(&moved), "moved {moved} s: {got}");
        let after = &order[before.len()..];
        let progress = after
            .iter()
            .position(|n| n == "progress")
            .expect("progress");
        let canplay = after.iter().position(|n| n == "canplay").expect("canplay");
        let playing = after.iter().position(|n| n == "playing").expect("playing");
        assert!(progress < canplay && canplay <= playing, "{after:?}");
        // The end by close: the real duration, then `pause` and `ended`.
        let duration = after
            .iter()
            .position(|n| n == "durationchange")
            .expect("durationchange");
        let ended = after.iter().position(|n| n == "ended").expect("ended");
        assert!(playing < duration && duration < ended, "{after:?}");
        let end = &got["end"];
        assert_eq!(end["ended"], true, "{got}");
        assert_eq!(end["paused"], true, "{got}");
        let d = end["d"].as_f64().unwrap();
        assert!((119.9..=120.2).contains(&d), "duration {d}");
        assert!((end["ct"].as_f64().unwrap() - d).abs() < 0.01, "{got}");
        assert_eq!(site.requests(), 1, "one request: {got}");
    });
}

/// A stream that sends the head and no byte after it (Chromium: `stalled` at
/// 3.24 s, no `error` in 75 s): in 30 s of page time no `error`; the load is
/// not a hang, so the page frees it: `load()` gives `abort` and `emptied` and
/// no pipeline stays; a new `src` plays.
#[test]
fn a_stream_with_no_byte_after_the_head_is_no_error_and_can_be_freed() {
    on_page_thread(|| {
        let (mut page, _site) = open_page(vec![Step::Gate("never")]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              a.play().catch(() => {});
              await sleep(30000);
              const mid = state(a);
              const midLog = log.length;
              a.pause();
              a.removeAttribute('src');
              a.load();
              await sleep(500);
              const freed = state(a);
              a.src = 'file';
              await a.play();
              await sleep(1000);
              return {log, mid, midLog, freed, again: state(a)};
            })()",
        );
        let log = &got["log"];
        let order = names(log);
        assert!(!order.contains(&"error".to_owned()), "{order:?}");
        // 30 s without a byte: still loading, `HAVE_NOTHING`, no error.
        assert_eq!(got["mid"]["err"], Value::Null, "{got}");
        assert_eq!(got["mid"]["rs"], 0, "{got}");
        assert_eq!(got["mid"]["ns"], 2, "{got}");
        // `stalled` once, about 3.24 s after the start of the load.
        let stalled = times(log, "stalled");
        assert_eq!(stalled.len(), 1, "{log}");
        assert!(
            (3_000..=3_600).contains(&stalled[0]),
            "stalled at {} ms: {log}",
            stalled[0]
        );
        // The page frees the load: `abort` and `emptied`, no error.
        let freed = &got["freed"];
        assert_eq!(freed["ns"], 0, "{got}");
        assert_eq!(freed["err"], Value::Null, "{got}");
        assert!(order.contains(&"abort".to_owned()), "{order:?}");
        assert!(order.contains(&"emptied".to_owned()), "{order:?}");
        // A new `src` plays the file.
        assert_eq!(got["again"]["paused"], false, "{got}");
        assert!(got["again"]["ct"].as_f64().unwrap() > 0.5, "{got}");
        assert_eq!(got["again"]["err"], Value::Null, "{got}");
        assert_eq!(page.media_pipelines(), 1, "only the new one runs: {got}");
    });
}

/// A server that closes the connection after 400,000 bytes (33.3 s of audio):
/// `durationchange` to the real duration before the playback reaches the
/// end, then `pause` and `ended` at the duration; no `waiting` or `stalled`
/// at the end (Chromium, 9.5: `close-early`).
#[test]
fn a_stream_that_the_server_closes_ends_with_its_duration() {
    on_page_thread(|| {
        let (mut page, _site) = open_page(vec![Step::Send(400_000), Step::Close]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              const before = a.duration;
              await a.play();
              const atPlay = state(a);
              await sleep(60000);
              return {log, before, atPlay, end: state(a)};
            })()",
        );
        let log = &got["log"];
        let order = names(log);
        assert!(!order.contains(&"error".to_owned()), "{order:?}");
        let changes = times(log, "durationchange");
        // At the metadata (`Infinity`) and when the stream ends.
        assert_eq!(changes.len(), 2, "{log}");
        let ended = times(log, "ended");
        assert_eq!(ended.len(), 1, "{log}");
        // The duration comes before the end (in virtual time how long before
        // depends on how far the demux thread read ahead: in real time it is
        // 2 to 3 s).
        assert!(changes[1] <= ended[0], "the duration comes first: {log}");
        let pause = order.iter().position(|n| n == "pause").expect("pause");
        let end = order.iter().position(|n| n == "ended").expect("ended");
        let dur = order.iter().rposition(|n| n == "durationchange").unwrap();
        assert!(dur < pause && pause < end, "{order:?}");
        assert_eq!(
            got["atPlay"]["d"],
            Value::Null,
            "Infinity before the end: {got}"
        );
        let d = got["end"]["d"].as_f64().unwrap();
        // 400,000 bytes at 12,000 B/s.
        assert!((33.2..=33.5).contains(&d), "duration {d}");
        assert_eq!(got["end"]["ended"], true, "{got}");
        assert_eq!(got["end"]["paused"], true, "{got}");
        assert_eq!(got["end"]["err"], Value::Null, "{got}");
        assert!(
            (got["end"]["ct"].as_f64().unwrap() - d).abs() < 0.01,
            "{got}"
        );
        // Not a stall: the data was all there.
        assert!(!order.contains(&"stalled".to_owned()), "{order:?}");
    });
}

/// A slow link (M16 step 2b, review: `stalled` counted whole blocks of the
/// byte source): 2 KiB every 300 ms is 6.8 kB/s for audio of 12 kB/s, so the
/// stream underruns again and again (`waiting`), but data comes all the
/// time and `stalled` never fires (Chromium, `slow-link`: waits of 1.8 to
/// 8.3 s, no `stalled`). Real time, 11 s. A regression test: it was not shown
/// to fail on the state without the byte counter (`received_bytes`), because
/// after step 2c's partial reads the old read count moved at each read too;
/// the counter's own tests are in `swb-net` and `backend.rs`.
#[test]
fn a_stream_that_trickles_underruns_but_is_not_stalled() {
    on_page_thread(|| {
        let (mut page, _site) = open_page_in(
            ClockMode::Real,
            vec![
                Step::Send(30_000),
                Step::Trickle {
                    bytes: 2048,
                    every: Duration::from_millis(300),
                    times: 60,
                },
            ],
        );
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              await a.play();
              await sleep(11000);
              return {log, end: state(a)};
            })()",
        );
        let log = &got["log"];
        let order = names(log);
        assert!(!order.contains(&"error".to_owned()), "{order:?}");
        // 30 KB are 2.5 s of audio; the link gives 6.8 kB/s, so the buffer is
        // gone after 5.8 s and each later piece is 0.17 s for a wait of 0.3 s.
        // (The first `waiting` is the load's, before the data.)
        let waiting: Vec<i64> = times(log, "waiting")
            .into_iter()
            .filter(|&t| t > 1_000)
            .collect();
        assert!(!waiting.is_empty(), "the stream underruns: {log}");
        assert!(
            waiting.iter().all(|&t| (4_000..=12_000).contains(&t)),
            "waiting at {waiting:?} ms: {log}"
        );
        // Bytes come at least every 300 ms: not once `stalled` (3.24 s
        // after the last data).
        assert!(!order.contains(&"stalled".to_owned()), "{order:?}");
        assert_eq!(got["end"]["err"], Value::Null, "{got}");
        assert_eq!(got["end"]["ended"], false, "{got}");
    });
}
