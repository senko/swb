"""The Fullscreen API through the binary, M15 step 7b1 (ADR 0048 section 10 and the notes of
step 5). `crates/engine/tests/fullscreen_hostile.rs` covers the engine (a loop of clicks, a deep
stack and the removal of its root, one request from a `fullscreenchange` handler, an exit while a
request waits, Escape, a navigating frame, a node without a browsing context). These cases add what
needs the whole browser and its input: requests that call each other from `fullscreenchange` and
`fullscreenerror` handlers without end, 30 frames nested and requested from the innermost, and
elements that remove themselves in their `fullscreenchange` handler, 200 clicks each (a click is
the user activation that a request needs; `--steps`). They run in a default build too: the headless
viewport does not change. Each page calls `console.warn` with `mse-ok NAME ...` from a timer and
with `mse-fail ...` when a count is wrong (the runner forbids that text)."""

from swbtools.hostile_cases.core import Page, case, doc, steps_args

FORBID = "mse-fail"
"""A page's own check that failed."""

BUTTON = "<button id=b style='position:fixed;right:0;bottom:0;width:80px;height:40px'>b</button>"
"""A button at the bottom right: a click on it is a user activation, and the fullscreen element
(which covers the viewport) does not hide it from the next click's hit test once it is gone."""

CLICK = {"click": [1250, 780]}
"""The click on `BUTTON` in the 1280 x 800 viewport."""


@case(
    "Requests that call each other from the `fullscreenchange` and `fullscreenerror` handlers "
    "without end (M15 step 7b1, ADR 0048 section 10 and notes of step 5): one click enters "
    "fullscreen, the handler of the entry exits, the handler of the exit requests again without "
    "an activation (rejects with `TypeError` and fires `fullscreenerror`) and the error handler "
    "requests again; the loop runs one round for each rendering update; the page checks that "
    "one request succeeded, at least two `fullscreenchange` events came and the timer fired "
    "(no hang). The bounds of the engine's queues (256 calls, 1,024 events) are tested in "
    "`fullscreen_hostile.rs`, here only the memory limit watches them",
    time_limit_s=20,
    swb_args=steps_args([CLICK, {"wait": 2500}]),
    expect_log="mse-ok fullscreen-request-loop",
    forbid_log=FORBID,
)
def fullscreen_request_loop() -> Page:
    script = r"""
const n = { change: 0, error: 0, ok: 0, rejected: 0 };
const el = document.getElementById('a');
const request = () => el.requestFullscreen().then(() => n.ok++, () => n.rejected++);
document.addEventListener('click', request);
document.addEventListener('fullscreenchange', () => {
  n.change++;
  if (document.fullscreenElement) document.exitFullscreen().catch(() => n.rejected++);
  else request();
});
document.addEventListener('fullscreenerror', () => { n.error++; request(); });
setTimeout(() => {
  if (n.ok < 1 || n.change < 2) console.warn('mse-fail request loop ' + JSON.stringify(n));
  console.warn('mse-ok fullscreen-request-loop ' + JSON.stringify(n));
}, 2000);
"""
    return Page(
        doc(f"{BUTTON}<div id=a style='width:100px;height:100px'></div><script>{script}</script>")
    )


@case(
    "30 frames nested, each `allowfullscreen`, and a request from the innermost document (M15 "
    "step 7b1, ADR 0048 section 10): the stack of each document holds the `iframe` of its child, "
    "an exit pops one level, the removal of the outermost `iframe` in the top document's "
    "`fullscreenchange` handler ends fullscreen for all; five rounds, each with a click. The "
    "page checks only that the five clicks arrived and the timer fired (no crash, no hang); the "
    "state of the stack is printed in the log, not checked",
    time_limit_s=20,
    swb_args=steps_args([CLICK, {"wait": 300}] * 5 + [{"wait": 1000}]),
    expect_log="mse-ok fullscreen-nested-frames",
    forbid_log=FORBID,
)
def fullscreen_nested_frames() -> Page:
    script = r"""
let win = window;
const frames = [];
for (let i = 0; i < 30; i++) {
  const f = win.document.createElement('iframe');
  f.setAttribute('allowfullscreen', '');
  f.style.cssText = 'width:300px;height:200px;border:0';
  win.document.body.append(f);
  frames.push(f);
  win = f.contentWindow;
}
const inner = win.document.createElement('div');
inner.style.cssText = 'width:50px;height:50px';
win.document.body.append(inner);
let round = 0, changes = 0, removed = 0, errors = 0;
document.addEventListener('fullscreenerror', () => errors++);
document.addEventListener('fullscreenchange', () => {
  changes++;
  // On the 3rd change take the outermost frame out of the page.
  if (changes === 3 && frames[0].isConnected) { frames[0].remove(); removed++; }
});
document.addEventListener('click', () => {
  round++;
  const target = round % 2 ? inner : document.getElementById('top');
  if (target.isConnected) target.requestFullscreen().catch(() => {});
  else document.body.requestFullscreen().catch(() => {});
  if (round % 3 === 0) document.exitFullscreen().catch(() => {});
});
setTimeout(() => {
  const state = 'rounds ' + round + ' changes ' + changes + ' errors ' + errors + ' removed ' + removed
    + ' element ' + (document.fullscreenElement ? document.fullscreenElement.localName : null);
  if (round < 5) console.warn('mse-fail clicks ' + state);
  console.warn('mse-ok fullscreen-nested-frames ' + state);
}, 2500);
"""
    return Page(
        doc(f"{BUTTON}<div id=top style='width:20px;height:20px'></div><script>{script}</script>")
    )


@case(
    "200 clicks, each makes an element, requests fullscreen for it and removes it in its own "
    "`fullscreenchange` handler (M15 step 7b1, ADR 0048 section 10 and notes of step 5): the "
    "removing steps take the element out of the stack at once and queue one more "
    "`fullscreenchange`; the page checks that the document ends with no fullscreen element, that "
    "at least 20 clicks arrived and that all but at most two of the requests settled (resolved or "
    "rejected; the last ones may still wait for the frame)",
    time_limit_s=20,
    swb_args=steps_args(([CLICK, {"wait": 20}]) * 200 + [{"wait": 1000}]),
    expect_log="mse-ok fullscreen-removed-in-handler",
    forbid_log=FORBID,
)
def fullscreen_removed_in_handler() -> Page:
    script = r"""
let clicks = 0, settled = 0, changes = 0, made = 0;
document.addEventListener('fullscreenchange', () => changes++);
document.addEventListener('click', () => {
  clicks++;
  const e = document.createElement('div');
  e.style.cssText = 'width:50px;height:50px';
  e.addEventListener('fullscreenchange', () => e.remove());
  document.body.append(e);
  made++;
  e.requestFullscreen().then(() => settled++, () => settled++);
});
setTimeout(() => {
  const state = 'clicks ' + clicks + ' made ' + made + ' settled ' + settled + ' changes ' + changes
    + ' element ' + document.fullscreenElement + ' divs ' + document.querySelectorAll('div').length;
  if (document.fullscreenElement !== null) console.warn('mse-fail still fullscreen ' + state);
  if (clicks < 20) console.warn('mse-fail few clicks ' + state);
  if (made - settled > 2) console.warn('mse-fail requests that never settled ' + state);
  console.warn('mse-ok fullscreen-removed-in-handler ' + state);
}, 4800);
"""
    return Page(doc(f"{BUTTON}<script>{script}</script>"))
