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
    open_page_with(mode, MP3, 2, steps)
}

/// [`open_page_in`] for a stream of the file `file`, `repeat` times.
fn open_page_with(
    mode: ClockMode,
    file: &str,
    repeat: usize,
    steps: Vec<Step>,
) -> (Page, Arc<LiveSite>) {
    let html = format!("<!DOCTYPE html>{HELPERS}<body>");
    let site = Arc::new(LiveSite::new(FOLDER, &html, file, repeat, steps));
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

/// M16 step 3b1 (works item 4): the same stream, but the connection is reset
/// after 400,000 bytes (the transport tells a reset from a close now): a wait,
/// never the end. `waiting` where the data ends, `stalled` once, no
/// `durationchange` to a real duration, no `pause`, no `ended`, no `error`,
/// no new request (Chromium, 9.5: `lost-connection`).
///
/// `Step::Reset` makes the simulated fetcher return an I/O error, so this test
/// covers the element's side only and passes without `lost.rs` (step 2c
/// already handled the errors that `ureq` reports). The transport is covered by
/// the swb-net tests (`network/lost.rs`, `media/tests.rs`) and by the probe
/// case `lost-connection`.
#[test]
fn a_stream_that_the_connection_loses_is_a_wait_not_the_end() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(400_000), Step::Reset]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              await a.play();
              await sleep(90000);
              return {log, end: state(a)};
            })()",
        );
        let log = &got["log"];
        let order = names(log);
        for name in ["error", "ended", "pause"] {
            assert!(!order.contains(&name.to_owned()), "{name}: {order:?}");
        }
        // Only the change at the metadata (`Infinity`): the duration is not
        // known, the stream has not ended.
        assert_eq!(times(log, "durationchange").len(), 1, "{log}");
        assert!(!times(log, "waiting").is_empty(), "{log}");
        let stalled = times(log, "stalled");
        assert_eq!(stalled.len(), 1, "stalled once: {log}");
        let end = &got["end"];
        assert_eq!(end["d"], Value::Null, "duration is Infinity: {got}");
        assert_eq!(end["ended"], false, "{got}");
        assert_eq!(end["paused"], false, "{got}");
        assert_eq!(end["err"], Value::Null, "{got}");
        assert_eq!(end["rs"], 2, "{got}");
        assert_eq!(end["ns"], 2, "{got}");
        // The position stopped where the data ends: 400,000 bytes are 33.3 s.
        let ct = end["ct"].as_f64().unwrap();
        assert!((32.0..=33.4).contains(&ct), "stopped at {ct}: {got}");
        assert_eq!(site.requests(), 1, "no reconnect: {got}");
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

/// The element on a live stream (M16 step 3a; Chromium, `docs/live-audio-
/// diagnosis.md` 9.2 and 9.3): `canplay` and `playing` come at
/// `HAVE_FUTURE_DATA`, and `canplaythrough` follows them with `progress` and
/// `suspend`, `readyState` 4 and `networkState` idle, when the byte source stops
/// reading ahead. `buffered` is empty at `loadedmetadata`, `seekable` is `[0,
/// Infinity)` and `duration` `Infinity` while the stream runs.
#[test]
fn a_live_stream_is_at_future_data_until_the_byte_source_stops_reading() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(BURST), Step::Gate("never")]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              const at = [];
              for (const n of ['loadedmetadata', 'canplay', 'playing', 'canplaythrough']) {
                a.addEventListener(n, () => at.push([n, a.buffered.length, a.seekable.length ? a.seekable.end(0) : -1, a.readyState, a.networkState]));
              }
              await a.play();
              await sleep(3000);
              const b = a.buffered;
              return {log, at, d: a.duration, sk: [a.seekable.length, a.seekable.start(0), a.seekable.end(0)],
                      ct: a.currentTime, rs: a.readyState, ns: a.networkState, nb: b.length,
                      b0: b.start(0), b1: b.end(b.length - 1)};
            })()",
        );
        let order = names(&got["log"]);
        assert_eq!(
            order,
            [
                "waiting",
                "loadstart",
                "durationchange",
                "loadedmetadata",
                "canplay",
                "playing",
                "progress",
                "suspend",
                "canplaythrough"
            ],
            "{got}"
        );
        // The states at the events: no range before the data, `seekable`
        // reads Infinity (null in JSON), 3 and then 4 with the network idle.
        let at = got["at"].as_array().unwrap();
        assert_eq!(
            at[0],
            serde_json::json!(["loadedmetadata", 0, null, 1, 2]),
            "{got}"
        );
        assert_eq!(at[1][3], 3, "{got}");
        assert_eq!(at[1][4], 2, "{got}");
        assert_eq!(at[2][3], 3, "{got}");
        assert_eq!(at[3][3], 4, "{got}");
        assert_eq!(at[3][4], 1, "{got}");
        assert_eq!(got["d"], Value::Null, "duration Infinity: {got}");
        assert_eq!(got["sk"], serde_json::json!([1, 0, null]), "{got}");
        assert_eq!(
            (got["rs"].clone(), got["ns"].clone()),
            (4.into(), 1.into()),
            "{got}"
        );
        // One range from 0, ahead of the position by what the demuxer read
        // (a few seconds in real time; in virtual time the pipeline decodes
        // what the page needs), not the burst.
        assert_eq!(got["nb"], 1, "{got}");
        assert_eq!(got["b0"], 0, "{got}");
        let ahead = got["b1"].as_f64().unwrap() - got["ct"].as_f64().unwrap();
        assert!(
            (0.0..=4.0).contains(&ahead),
            "buffered {ahead} s ahead: {got}"
        );
        // The rest of the burst stays in the socket: the byte source read a
        // window and what the demuxer used (3 s of playing: 36 KB), not the
        // 1.1 MB.
        assert!(
            site.bytes_read() < 300_000,
            "{} bytes read",
            site.bytes_read()
        );
    });
}

/// An element that is not played reads about 2.25 s of a live stream and
/// suspends (Chromium, `new Audio(url)`, `preload` `auto`, the 1.fm page's stop
/// makes one): `suspend`, `canplaythrough`, `readyState` 4, no more bytes in
/// 10 s of page time; `play()` then plays from position 0 (the audio that it
/// has, not the live edge) at once. M16 step 3a.
#[test]
fn an_element_that_is_not_played_reads_a_window_of_a_live_stream_and_suspends() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(BURST), Step::Gate("never")]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              await sleep(500);
              const early = state(a);
              await fetch('__wait');
              await sleep(10000);
              const idle = state(a);
              const idleLog = log.length;
              const b = a.buffered;
              const end = b.length ? b.end(b.length - 1) : -1;
              await a.play();
              const started = state(a);
              await sleep(2000);
              return {log, early, idle, idleLog, end, started, played: state(a)};
            })()",
        );
        let order = names(&got["log"]);
        assert_eq!(
            order[..got["idleLog"].as_u64().unwrap() as usize],
            [
                "loadstart",
                "durationchange",
                "loadedmetadata",
                "canplay",
                "progress",
                "suspend",
                "canplaythrough"
            ],
            "{got}"
        );
        assert_eq!(
            (got["idle"]["rs"].clone(), got["idle"]["ns"].clone()),
            (4.into(), 1.into())
        );
        let end = got["end"].as_f64().unwrap();
        assert!((1.0..=5.0).contains(&end), "buffered to {end}: {got}");
        // Nothing but the window was read (the burst is 1.1 MB).
        let read = site.bytes_read();
        assert!(
            read < 200_000,
            "{read} bytes read by an element that does not play"
        );
        // `play()`: from the start, with the audio that it has.
        assert!(got["started"]["ct"].as_f64().unwrap() < 0.5, "{got}");
        let moved = got["played"]["ct"].as_f64().unwrap();
        assert!(
            (1.5..=2.5).contains(&moved),
            "moved to {moved} after 2 s: {got}"
        );
        assert_eq!(got["played"]["err"], Value::Null, "{got}");
        assert_eq!(site.requests(), 1, "one request: {got}");
    });
}

/// A seek on a live stream (Chromium, 9.6): a time inside `buffered` plays
/// from there at once (`seeking`, `waiting`, `seeked`, `canplay`, `playing`); a
/// time past its end shows `seeking` and `waiting` and never `seeked`, with no
/// new request: the position is the target, `readyState` 1 and nothing plays,
/// until the next seek. `seekable` is `[0, Infinity)`, so no seek throws.
#[test]
fn a_seek_on_a_live_stream_plays_inside_buffered_and_waits_past_it() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(BURST), Step::Gate("never")]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              const ev = [];
              for (const n of ['seeking', 'seeked', 'waiting', 'canplay', 'playing', 'canplaythrough', 'error']) {
                a.addEventListener(n, () => ev.push(n));
              }
              await a.play();
              await sleep(6000);
              const out = {};
              ev.length = 0;
              a.currentTime = 1;
              out.insideNow = a.currentTime;
              await sleep(3000);
              out.inside = {ct: a.currentTime, rs: a.readyState, ev: ev.slice(), paused: a.paused};
              const end = a.buffered.end(a.buffered.length - 1);
              ev.length = 0;
              a.currentTime = end + 50;
              await sleep(3000);
              out.beyond = {ct: a.currentTime, target: end + 50, rs: a.readyState, ev: ev.slice(), seeking: a.seeking, paused: a.paused};
              ev.length = 0;
              a.currentTime = 1e6;
              out.far = a.currentTime;
              a.currentTime = 0;
              await sleep(2000);
              out.back = {ct: a.currentTime, rs: a.readyState, ev: ev.slice(), seeking: a.seeking, err: a.error && a.error.code};
              return out;
            })()",
        );
        assert_eq!(got["insideNow"], 1, "reads the target at once: {got}");
        let inside = &got["inside"];
        // From 1 s, 3 s later: about 4 s, playing.
        let ct = inside["ct"].as_f64().unwrap();
        assert!((3.6..=4.4).contains(&ct), "{got}");
        assert_eq!(
            inside["ev"],
            serde_json::json!(["seeking", "waiting", "seeked", "canplay", "playing"]),
            "{got}"
        );
        assert_eq!(inside["rs"], 3, "{got}");
        let beyond = &got["beyond"];
        assert_eq!(
            beyond["ev"],
            serde_json::json!(["seeking", "waiting"]),
            "{got}"
        );
        assert_eq!(beyond["ct"], beyond["target"], "{got}");
        assert_eq!(beyond["rs"], 1, "{got}");
        assert_eq!(beyond["seeking"], true, "{got}");
        assert_eq!(beyond["paused"], false, "{got}");
        assert_eq!(got["far"], 1e6, "{got}");
        let back = &got["back"];
        assert_eq!(back["seeking"], false, "{got}");
        assert!((1.5..=2.5).contains(&back["ct"].as_f64().unwrap()), "{got}");
        assert_eq!(back["err"], Value::Null, "{got}");
        assert_eq!(site.requests(), 1, "no new request: {got}");
    });
}

/// M16 step 3b1: the byte source's cache evicted the start of the stream (a
/// cap of 256 KiB here, 64 MiB in the browser; the stream is 96 kbit/s, so the
/// cache holds about 20 s). `buffered` and `seekable` start at the first
/// cached byte (by the average rate), not at 0; a seek before it goes to that
/// start (HTML "seek": the position is clamped into `seekable`; Chromium's cap
/// is not measured) and plays on from there at once, not for ever at the
/// missing block; a seek inside the cache plays from the target.
#[test]
fn a_seek_before_the_cached_start_of_a_live_stream_goes_to_the_start_of_buffered() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(usize::MAX)]);
        page.set_media_cache_limit(4 * 65_536);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              const ev = [];
              for (const n of ['seeking', 'seeked', 'waiting', 'playing']) a.addEventListener(n, () => ev.push(n));
              await a.play();
              await sleep(70000);
              const rng = () => ({b: [a.buffered.start(0), a.buffered.end(0)], n: a.buffered.length,
                                  s: [a.seekable.start(0), a.seekable.end(0)], ns: a.seekable.length});
              const before = {ct: a.currentTime, ...rng()};
              ev.length = 0;
              a.currentTime = 2;
              const now = a.currentTime;
              await sleep(4000);
              const after = {ct: a.currentTime, ev: ev.slice(), seeking: a.seeking, rs: a.readyState,
                             paused: a.paused, err: a.error && a.error.code, ...rng()};
              ev.length = 0;
              // (The cache moves on while the position does: 1.5 s after
              // its start now, inside it.)
              const inside = a.buffered.start(0) + 1.5;
              a.currentTime = inside;
              await sleep(3000);
              const into = {ct: a.currentTime, target: inside, ev: ev.slice(), seeking: a.seeking};
              return {log, before, now, after, into};
            })()",
        );
        let before = &got["before"];
        let start = before["b"][0].as_f64().unwrap();
        // 70 s played; the cache holds about 20 s up to the read position
        // and the window: the start is well after 0 and before the position.
        assert!(
            (20.0..=65.0).contains(&start),
            "buffered starts at {start}: {got}"
        );
        assert_eq!(before["n"], 1, "{got}");
        // (Both are the time of the first cached byte by the average rate,
        // which the demux thread updates between the two reads.)
        let seekable_start = before["s"][0].as_f64().unwrap();
        assert!(
            (seekable_start - start).abs() < 0.05,
            "seekable starts where buffered does: {got}"
        );
        assert_eq!(before["ns"], 1, "{got}");
        // `seekable` still has no end.
        assert_eq!(before["s"][1], Value::Null, "Infinity: {got}");
        // The seek to 2 s: the position is the start of `buffered` at once
        // (the clamp into `seekable`), then it plays on from there.
        let now = got["now"].as_f64().unwrap();
        assert!(now >= start - 0.05, "{now} is before {start}: {got}");
        let after = &got["after"];
        assert_eq!(after["seeking"], false, "{got}");
        assert_eq!(after["err"], Value::Null, "{got}");
        assert_eq!(after["paused"], false, "{got}");
        let ct = after["ct"].as_f64().unwrap();
        assert!(
            ct >= now + 2.5 && ct <= now + 5.0,
            "played on from {now}, then {ct}: {got}"
        );
        assert_eq!(
            after["ev"],
            serde_json::json!(["seeking", "waiting", "seeked", "playing"]),
            "{got}"
        );
        // A seek inside the cache plays from the target.
        let into = &got["into"];
        let target = into["target"].as_f64().unwrap();
        let moved = into["ct"].as_f64().unwrap();
        // (3 s after the target; a block of the cache that went meanwhile
        // can move the start, and the target with it, by up to 5.5 s.)
        assert!((target + 1.8..=target + 9.0).contains(&moved), "{got}");
        assert_eq!(into["seeking"], false, "{got}");
        assert_eq!(site.requests(), 1, "no new request: {got}");
    });
}

/// Review of step 3a: the gate of a live seek is one for the demuxer and the
/// owner. An `audio` element on a live stream that has a video track reads no
/// video: it seeks inside `buffered` and reports the target as its position (the
/// demuxer played from the target while the owner reported the start). The
/// stream is `live-webm-vp8-vorbis.webm` (WebM in live mode: no duration; VP8
/// and Vorbis, 4 s) that the server holds open after its last byte: it has no
/// length and no ranges.
#[test]
fn an_audio_element_on_a_live_stream_with_video_seeks_inside_buffered() {
    on_page_thread(|| {
        let file = "fixtures/media/live-webm-vp8-vorbis.webm";
        let size = std::fs::metadata(format!("{}/../../{file}", env!("CARGO_MANIFEST_DIR")))
            .unwrap()
            .len() as usize;
        let (mut page, _site) = open_page_with(
            ClockMode::Virtual,
            file,
            1,
            vec![Step::Send(size), Step::Gate("never")],
        );
        let got = evaluate(
            &mut page,
            "(async () => {
              const a = new Audio('live');
              const ev = [];
              for (const n of ['seeking', 'seeked', 'error']) a.addEventListener(n, () => ev.push(n));
              await a.play();
              await sleep(1500);
              const out = {d: a.duration, seekable: a.seekable.length, buffered: a.buffered.length ? a.buffered.end(0) : null};
              ev.length = 0;
              a.pause();
              a.currentTime = 1;
              out.now = a.currentTime;
              await sleep(1000);
              out.after = state(a);
              out.ev = ev.slice();
              return out;
            })()",
        );
        assert_eq!(got["d"], Value::Null, "Infinity: a live stream: {got}");
        assert_eq!(got["now"], 1, "{got}");
        assert_eq!(got["after"]["ct"], 1, "the target is the position: {got}");
        assert_eq!(got["ev"], serde_json::json!(["seeking", "seeked"]), "{got}");
    });
}

/// Review of step 3a: after the end by close the stream has a duration and
/// `seekable` is `[0, 0]`: it is a file that cannot seek, and a seek clamps to
/// its start (HTML "seek": the new position is clamped into `seekable`), as
/// the pipeline does. Before the fix the demuxer (which had no duration)
/// played from the target and the element reported the start.
#[test]
fn a_seek_after_the_end_by_close_goes_to_the_start() {
    on_page_thread(|| {
        let (mut page, _site) = open_page(vec![Step::Send(400_000), Step::Close]);
        let got = evaluate(
            &mut page,
            "(async () => {
              const a = new Audio('live');
              const ev = [];
              for (const n of ['seeking', 'seeked', 'waiting', 'playing', 'error', 'ended']) {
                a.addEventListener(n, () => ev.push(n));
              }
              await a.play();
              await sleep(60000);
              const out = {end: state(a), seekable: [a.seekable.length, a.seekable.length ? a.seekable.end(0) : null]};
              ev.length = 0;
              a.currentTime = 10;
              out.now = a.currentTime;
              await sleep(2000);
              out.after = state(a);
              out.ev = ev.slice();
              return out;
            })()",
        );
        assert_eq!(got["end"]["ended"], true, "{got}");
        assert_eq!(got["seekable"], serde_json::json!([1, 0]), "{got}");
        assert_eq!(
            got["now"], 0,
            "the position is clamped into seekable: {got}"
        );
        assert_eq!(got["after"]["ct"], 0, "{got}");
        assert_eq!(got["after"]["err"], Value::Null, "{got}");
        assert_eq!(got["ev"], serde_json::json!(["seeking", "seeked"]), "{got}");
    });
}

/// `pause()` and `src = ""` (the 1.fm page's stop): `abort`, `emptied`,
/// `loadstart`, `error` with code 4, `networkState` 3, `readyState` 0, and the
/// connection is closed at once (Chromium, 9.6). M16 step 3a.
#[test]
fn src_empty_after_pause_ends_the_load_and_closes_the_connection() {
    on_page_thread(|| {
        let (mut page, site) = open_page(vec![Step::Send(BURST), Step::Gate("never")]);
        let got = evaluate(
            &mut page,
            "(async () => {
              t0 = performance.now();
              const a = new Audio('live');
              watch(a);
              await a.play();
              await sleep(2000);
              const before = log.length;
              a.pause();
              a.src = '';
              const now = state(a);
              for (let i = 0; i < 40; i++) await fetch('__wait');
              return {log, before, now, after: state(a)};
            })()",
        );
        let order = names(&got["log"]);
        let after = &order[got["before"].as_u64().unwrap() as usize..];
        assert_eq!(after, ["abort", "emptied", "loadstart", "error"], "{got}");
        // (`error` is queued after the unit of `src = ""`: `now` has none yet.)
        assert_eq!(got["after"]["err"], 4, "{got}");
        for key in ["now", "after"] {
            assert_eq!(got[key]["ns"], 3, "{got}");
            assert_eq!(got[key]["rs"], 0, "{got}");
            assert_eq!(got[key]["paused"], true, "{got}");
        }
        // The client closed its end: the body was dropped.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while site.closed() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(site.closed(), 1, "the connection was not closed: {got}");
    });
}
