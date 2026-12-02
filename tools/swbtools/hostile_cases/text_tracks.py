"""WebVTT and text tracks, M15 step 7b1 (ADR 0048 section 9 and the notes of steps 4a and 4b).
The pages feed `<track>` elements with Blob URLs (a `<track src=blob:>` is how the probe feeds
the parser) and make cues by script, each sized just past a limit: a file of 4 MiB + 1 (the limit
became 4 MiB in step 4a: one parse is one task of at most 50 ms), 100,001 cues, a cue text of
64 KiB + 1, `addCue` past 100,000, `addTextTrack` past 256, cue times of 1e300, a mode that flips
100,000 times, 40,000 `track` elements that come and go, an active cue that moves 70,000 times.
The page checks the result and calls `console.warn` with `mse-fail ...` when a limit does not act
(the runner forbids that text) and `mse-ok NAME` at the end of the script. The two cases that
play a video (`vtt-cue-retime-flood`, `vtt-1ms-cues-playing`) need a media build."""

from swbtools import paths
from swbtools.hostile_cases.core import Page, case, doc, virtual_run

RUNNING = virtual_run(60_000)
"""Scripts and 60 s of virtual time."""

FORBID = "mse-fail"
"""A page's own check that failed."""

LIB = r"""
const W = (m) => console.warn(m);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function fail(m) { W('mse-fail ' + m); }
function check(c, m) { if (!c) fail(m); }
function run(name, f) {
  (async () => {
    try { const info = await f(); W('mse-ok ' + name + (info ? ' ' + info : '')); }
    catch (e) { fail(name + ' threw ' + e + ' ' + (e && e.stack)); }
  })();
}
const CUE = (a, b, text) => a + ' --> ' + b + '\n' + text + '\n\n';
// A `<track>` that loads `text` as a Blob; resolves to 'load', 'error' or 'timeout'.
function loadTrack(text, v) {
  v = v || document.body.appendChild(document.createElement('video'));
  const t = document.createElement('track');
  t.kind = 'subtitles';
  t.src = URL.createObjectURL(new Blob([text], { type: 'text/vtt' }));
  v.append(t);
  const result = new Promise((res) => {
    const timer = setTimeout(() => res('timeout'), 20000);
    t.addEventListener('load', () => { clearTimeout(timer); res('load'); });
    t.addEventListener('error', () => { clearTimeout(timer); res('error'); });
  });
  t.track.mode = 'hidden';
  return { v, t, result };
}
"""


def _page(script: str, files: dict[str, str | bytes] | None = None, body: str = "") -> Page:
    """A page that runs `LIB` and `script`."""
    return Page(doc(f"{body}<script>{LIB}{script}</script>"), files or {})


@case(
    "WebVTT files at the size limit (M15 step 7b1, ADR 0048 section 9 and notes of step 4a): a "
    "file of 4 MiB + 1 byte gives `error` at the `<track>` and no cues; a file of exactly 4 MiB "
    "of 1-ms cues loads in one task, keeps 100,000 cues and drops the rest with a warning",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok vtt-file-limit",
        "a text track has more than 100000 cues",
    ),
    forbid_log=FORBID,
)
def vtt_file_limit() -> Page:
    script = r"""
const LIMIT = 4 << 20;
const fileOf = (size) => {
  const head = 'WEBVTT\n\n';
  const cue = CUE('00:00:00.001', '00:00:00.002', 'a');
  const n = Math.floor((size - head.length) / cue.length);
  const text = head + cue.repeat(n);
  return text + ' '.repeat(size - text.length);
};
run('vtt-file-limit', async () => {
  const over = fileOf(LIMIT + 1);
  check(over.length === LIMIT + 1, 'size');
  const a = loadTrack(over);
  const ra = await a.result;
  check(ra === 'error', 'a file of 4 MiB + 1: ' + ra);
  check(a.t.track.cues === null || a.t.track.cues.length === 0, 'cues of the refused file');
  const b = loadTrack(fileOf(LIMIT));
  const rb = await b.result;
  check(rb === 'load', 'a file of 4 MiB: ' + rb);
  const kept = b.t.track.cues.length;
  check(kept === 100000, 'cues kept ' + kept);
  return 'over the limit ' + ra + ', at the limit ' + rb + ' with ' + kept + ' cues';
});
"""
    return _page(script)


@case(
    "A WebVTT file of 100,001 cues (M15 step 7b1, ADR 0048 section 9): the track keeps 100,000 "
    "and the parser drops one with a warning; `cues.getCueById` and `length` stay fast; one cue "
    "text of 64 KiB + 1 is cut to 64 KiB, and `getCueAsHTML()` of a cue of 100,000 nested tags "
    "makes at most 64 levels",
    swb_args=RUNNING,
    expect_log=("mse-ok vtt-100001-cues", "a text track has more than 100000 cues: 1 were dropped"),
    forbid_log=FORBID,
)
def vtt_100001_cues() -> Page:
    script = r"""
run('vtt-100001-cues', async () => {
  let text = 'WEBVTT\n\n';
  for (let i = 0; i < 100001; i++) {
    const s = i / 1000;
    text += 'c' + i + '\n' + CUE('00:00:' + String(Math.floor(s) % 60).padStart(2, '0') + '.' + String(i % 1000).padStart(3, '0'), '01:00:00.000', 'x');
  }
  const a = loadTrack(text);
  const r = await a.result;
  check(r === 'load', 'load: ' + r);
  const n = a.t.track.cues.length;
  check(n === 100000, 'cues ' + n);
  check(a.t.track.cues.getCueById('c99999') !== null && a.t.track.cues.getCueById('c100000') === null, 'ids');
  // A cue of 64 KiB + 1 of text, and one with 100,000 nested tags.
  const big = 'a'.repeat(65537);
  const deep = '<b>'.repeat(100000) + 'x';
  const b = loadTrack('WEBVTT\n\n' + CUE('00:00:00.000', '00:00:01.000', big) + CUE('00:00:02.000', '00:00:03.000', deep));
  check(await b.result === 'load', 'load of the big cues');
  const cues = b.t.track.cues;
  check(cues.length === 2, 'two cues, got ' + cues.length);
  check(cues[0].text.length === 65536, 'cut text ' + cues[0].text.length);
  let levels = 0;
  let node = cues[1].getCueAsHTML();
  while (node && node.firstChild) { node = node.firstChild; levels++; }
  check(levels <= 66, 'levels ' + levels);
  return n + ' cues kept, text ' + cues[0].text.length + ', ' + levels + ' levels';
});
"""
    return _page(script)


@case(
    "`addCue` past 100,000 cues, `addTextTrack` past 256 tracks and 300 `<track>` elements on one "
    "video (M15 step 7b1, ADR 0048 section 9): the 100,001st `addCue` and the 257th text track "
    "throw `QuotaExceededError`, the `<track>` elements past 256 are ignored with a warning; a "
    "cue that moves between tracks 10,000 times does not grow either",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok vtt-add-cue-limits",
        "a media element has more than 256 text tracks: the others are ignored",
    ),
    forbid_log=FORBID,
)
def vtt_add_cue_limits() -> Page:
    script = r"""
const nameOf = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
run('vtt-add-cue-limits', async () => {
  const v = document.body.appendChild(document.createElement('video'));
  const t = v.addTextTrack('subtitles');
  t.mode = 'hidden';
  for (let i = 0; i < 100000; i++) t.addCue(new VTTCue(i, i + 1, 'c'));
  check(t.cues.length === 100000, 'cues ' + t.cues.length);
  check(nameOf(() => t.addCue(new VTTCue(0, 1, 'x'))) === 'QuotaExceededError', 'the 100,001st cue');
  check(t.cues.length === 100000, 'cues after ' + t.cues.length);
  const first = t.cues[0];
  t.removeCue(first);
  check(nameOf(() => t.addCue(first)) === 'ok', 'a place after removeCue');
  const u = v.addTextTrack('subtitles');
  const x = v.addTextTrack('subtitles');
  const cue = new VTTCue(0, 1, 'm');
  for (let i = 0; i < 10000; i++) (i % 2 ? x : u).addCue(cue);
  check(u.cues.length + x.cues.length <= 1, 'the moved cue is in at most one track');
  let tracks = 3;
  let name = 'ok';
  while (name === 'ok' && tracks < 300) { name = nameOf(() => v.addTextTrack('captions')); if (name === 'ok') tracks++; }
  check(name === 'QuotaExceededError' && tracks === 256, 'addTextTrack: ' + name + ' at ' + tracks);
  const w = document.body.appendChild(document.createElement('video'));
  for (let i = 0; i < 300; i++) { const e = document.createElement('track'); e.kind = 'subtitles'; w.append(e); }
  const listed = w.textTracks.length;
  check(listed === 256, 'tracks of 300 elements: ' + listed);
  return 'cues ' + t.cues.length + ', addTextTrack stops at ' + tracks + ', track elements listed ' + listed;
});
"""
    return _page(script)


@case(
    "Cue times at the extremes and a mode that flips (M15 step 7b1, ADR 0048 section 9): cues "
    "of 1e300 and -1e300 s, a negative duration, NaN (`TypeError`) and Infinity in `new "
    "VTTCue`, the setters and `addCue` on a `showing` track; 300,000 flips of `mode` between "
    "`hidden`, `showing` and `disabled` on a track of 1,000 loaded cues (each flip queues one "
    "`change` event; at most 65,536 wait, the others are dropped with a warning; 8 million "
    "flips in 3 s took 760 MiB before the bound) and 300 loads of the same file by flipping the "
    "mode of 250 `<track>` elements",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok vtt-times-and-modes",
        "change events of text tracks wait: the others are dropped",
    ),
    forbid_log=FORBID,
)
def vtt_times_and_modes() -> Page:
    script = r"""
const nameOf = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
run('vtt-times-and-modes', async () => {
  const v = document.body.appendChild(document.createElement('video'));
  const t = v.addTextTrack('subtitles');
  t.mode = 'showing';
  for (const [a, b] of [[1e300, 1e301], [-1e300, 1e300], [-1e300, -1e299], [5, -5], [0, 1.7e308], [-0, 0], [5e-324, 1e-323]]) {
    check(nameOf(() => t.addCue(new VTTCue(a, b, 'x'))) === 'ok', 'cue ' + a + ' ' + b);
  }
  for (const bad of [NaN, Infinity, -Infinity]) check(nameOf(() => new VTTCue(bad, 1, 'x')) === 'TypeError', 'start ' + bad);
  check(nameOf(() => new VTTCue(0, NaN, 'x')) === 'TypeError', 'end NaN');
  const c = new VTTCue(0, 1, 'x');
  for (const x of [1e300, -1e300, -5]) { c.startTime = x; c.endTime = x - 1; t.addCue(c); t.removeCue(c); }
  check(nameOf(() => { c.startTime = NaN; }) === 'TypeError', 'startTime NaN');
  check(t.cues.length === 7, 'cues ' + t.cues.length + ' activeCues ' + t.activeCues.length);
  let changes = 0;
  v.textTracks.addEventListener('change', () => changes++);
  let text = 'WEBVTT\n\n';
  for (let i = 0; i < 1000; i++) text += CUE('00:00:00.000', '00:00:10.000', 'x' + i);
  const a = loadTrack(text, v);
  check(await a.result === 'load', 'load');
  const modes = ['hidden', 'showing', 'disabled'];
  for (let i = 0; i < 300000; i++) a.t.track.mode = modes[i % 3];
  await sleep(2000);
  check(a.t.track.cues === null || a.t.track.cues.length === 1000, 'cues after the flips');
  check(changes >= 65000 && changes <= 66000, 'change events ' + changes + ' (at most 65,536 wait)');
  const w = document.body.appendChild(document.createElement('video'));
  const many = [];
  const file = 'WEBVTT\n\n' + CUE('00:00:00.000', '00:00:10.000', 'x');
  const url = URL.createObjectURL(new Blob([file], { type: 'text/vtt' }));
  for (let i = 0; i < 250; i++) {
    const e = document.createElement('track');
    e.kind = 'subtitles';
    e.src = url;
    w.append(e);
    many.push(e);
  }
  for (let i = 0; i < 300; i++) many[i % 250].track.mode = modes[i % 3];
  await sleep(500);
  return 'change events ' + changes;
});
"""
    return _page(script)


@case(
    "`track` elements added and removed in one task (M15 step 7b1 review, ADR 0048 notes of step "
    "4a): 40,000 rounds of `createElement('track')`, `append`, a read of `textTracks.length`, "
    "`remove` and another read, with `addtrack` and `removetrack` listeners; each add and each "
    "remove queues one event, at most 65,536 of both kinds wait and the others are dropped with a "
    "warning (before the bound: 1,191 MiB for 1 million rounds); the page checks that the "
    "listeners saw 65,000 to 65,536 events, that the list is empty and that the queue is free "
    "again afterwards",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok vtt-list-events-flood",
        "more than 65536 addtrack and removetrack events of text tracks wait: the others are dropped",
    ),
    forbid_log=FORBID,
)
def vtt_list_events_flood() -> Page:
    script = r"""
run('vtt-list-events-flood', async () => {
  const v = document.body.appendChild(document.createElement('video'));
  let events = 0;
  v.textTracks.addEventListener('addtrack', () => events++);
  v.textTracks.addEventListener('removetrack', () => events++);
  for (let i = 0; i < 40000; i++) {
    const t = document.createElement('track');
    v.append(t);
    void v.textTracks.length;
    t.remove();
    void v.textTracks.length;
  }
  await sleep(2000);
  check(events >= 65000 && events <= 65536, 'events ' + events + ' (at most 65,536 wait)');
  check(v.textTracks.length === 0, 'tracks ' + v.textTracks.length);
  const before = events;
  v.append(document.createElement('track'));
  void v.textTracks.length;
  await sleep(200);
  check(events === before + 1, 'after the flood: ' + (events - before) + ' more events');
  return events + ' events';
});
"""
    return _page(script)


@case(
    "The start of an active cue moved in a loop over a playing video (M15 step 7b1 review, ADR "
    "0048 notes of step 4b; media build): a hidden metadata track with one cue of 0 to 100,000 s, "
    "70,000 assignments of `startTime` (0 and 0.0001) in one task; each one queues an `enter` "
    "event, at most 65,536 plus two per cue (65,538) wait and the others are dropped with a "
    "warning (before the bound: 1,408 MiB for 12 million assignments); the page checks that the "
    "listener saw 65,000 to 65,538 `enter` events, that `cuechange` fired, that the cue is "
    "active and that the video still plays",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok vtt-cue-retime-flood",
        "more than 65538 enter and exit events of cues wait: the others are dropped",
    ),
    forbid_log=FORBID,
    media_only=True,
)
def vtt_cue_retime_flood() -> Page:
    script = r"""
run('vtt-cue-retime-flood', async () => {
  const v = document.getElementById('v');
  const t = v.addTextTrack('metadata');
  t.mode = 'hidden';
  const cue = new VTTCue(0, 100000, 'x');
  t.addCue(cue);
  let enters = 0, changes = 0;
  cue.addEventListener('enter', () => enters++);
  t.addEventListener('cuechange', () => changes++);
  await v.play().catch((e) => fail('play ' + e));
  await sleep(500);
  const before = [enters, changes];
  for (let i = 0; i < 70000; i++) cue.startTime = i % 2 ? 0 : 0.0001;
  await sleep(1000);
  const got = enters - before[0];
  check(got >= 65000 && got <= 65538, 'enter events ' + got + ' (at most 65,538 wait)');
  check(changes > before[1], 'cuechange events ' + (changes - before[1]));
  check(t.activeCues.length === 1, 'active cues ' + t.activeCues.length);
  check(!v.paused, 'the video stopped');
  return got + ' enter events, ' + (changes - before[1]) + ' cuechange';
});
"""
    return Page(
        doc(
            f"<video id=v src=a.mp4 muted loop width=160 height=90></video><script>{LIB}{script}</script>"
        ),
        {"a.mp4": (paths.repo_root() / "fixtures/media/mp4-h264-high-aac.mp4").read_bytes()},
    )


@case(
    "Cues of 1 ms over a playing video (M15 step 7b1, ADR 0048 section 9 and notes of step 4b; "
    "media build): 2,000 back-to-back cues of 1 ms on a `showing` track (`cuechange` and `enter` "
    "events at the boundaries of the media clock) and a hidden track of 100,000 cues of 1 ms "
    "that start every 20 microseconds; the video loops for 6 s of virtual time; no hang, at "
    "most one active cue, bounded memory",
    swb_args=RUNNING,
    expect_log="mse-ok vtt-1ms-cues-playing",
    forbid_log=FORBID,
    media_only=True,
)
def vtt_1ms_cues_playing() -> Page:
    script = r"""
run('vtt-1ms-cues-playing', async () => {
  const v = document.getElementById('v');
  const a = v.addTextTrack('subtitles');
  a.mode = 'showing';
  for (let i = 0; i < 2000; i++) a.addCue(new VTTCue(i / 1000, (i + 1) / 1000, 'a' + i));
  const b = v.addTextTrack('metadata');
  b.mode = 'hidden';
  for (let i = 0; i < 100000; i++) b.addCue(new VTTCue(i / 50000, i / 50000 + 0.001, 'b'));
  let changes = 0, entered = 0;
  a.addEventListener('cuechange', () => { changes++; });
  for (let i = 0; i < a.cues.length; i++) a.cues[i].addEventListener('enter', () => { entered++; });
  await v.play().catch((e) => fail('play ' + e));
  await sleep(6000);
  v.pause();
  check(changes > 100, 'cuechange events ' + changes);
  check(a.activeCues.length <= 1, 'active cues ' + a.activeCues.length);
  return changes + ' cuechange, ' + entered + ' enter, active ' + a.activeCues.length;
});
"""
    return Page(
        doc(
            f"<video id=v src=a.mp4 muted loop width=160 height=90></video><script>{LIB}{script}</script>"
        ),
        {"a.mp4": (paths.repo_root() / "fixtures/media/mp4-h264-high-aac.mp4").read_bytes()},
    )
