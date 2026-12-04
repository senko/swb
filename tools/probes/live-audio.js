// Helpers of the cases of live-audio.json (M16 step 1b, docs/testing.md "Live
// streams"): the page of a live run as the 1.fm page does it (`new Audio(url)`,
// `volume`, `play()` after a click), with every media event recorded with the
// state of the element and a sample of the state every SAMPLE_MS. The marks have
// the form of `window.__m` of `live_audio.page_html`, so that `live_audio.analyze`
// reads them: `ev` (events: the state plus `e2`, the event's name, and `t`, ms
// since the page loaded), `s` (samples), `play` (the promise of `play()`), `t0`
// (ms of the click), and `marks` (labelled states that a case adds).
//
// The page of `live_audio.page_html` (JavaScript in a Python string) is kept apart from this
// file: the cases need more of the state (`pl`, `er`, `v`, `mu`) and its `lean` and `bare` forms
// do not exist here. Their lists of events differ in one name each: this list has `play` and no
// `timeupdate`, that one has `timeupdate` and no `play`.
const EVENTS = [
  'loadstart', 'durationchange', 'loadedmetadata', 'loadeddata', 'canplay',
  'canplaythrough', 'playing', 'waiting', 'stalled', 'suspend', 'progress', 'pause', 'play',
  'ended', 'error', 'emptied', 'abort', 'seeking', 'seeked', 'ratechange', 'volumechange',
];
const SAMPLE_MS = 250;
const T0 = Date.now();
const now = () => Date.now() - T0;
const m = window.__m = {ev: [], s: [], play: null, t0: null, marks: [], log: []};
let a = null;
let sampler = null;
const rng = t => Array.from({length: t.length}, (_, i) => [t.start(i), t.end(i)]);
const stateOf = el => ({
  ct: el.currentTime, rs: el.readyState, ns: el.networkState, p: el.paused, e: el.ended,
  d: String(el.duration), b: rng(el.buffered), sk: rng(el.seekable), pl: rng(el.played),
  er: el.error ? el.error.code : null, v: el.volume, mu: el.muted,
});
const state = () => stateOf(a);
const sleep = ms => new Promise(r => setTimeout(r, ms));
const mark = label => { const o = state(); o.t = now(); o.label = label; m.marks.push(o); return o; };

// Makes the element (`new Audio(url)` when `o.preload` is not given: then `preload` is
// the default, "auto") and listens. `o.tag` names it in the events.
function liveCreate(url, o = {}) {
  // As the 1.fm page: the constructor takes the URL, then `volume` is set. With a
  // `preload` the case needs the attribute before the source.
  if (o.preload !== undefined) {
    a = new Audio();
    a.preload = o.preload;
  } else {
    a = new Audio(url);
  }
  const tag = o.tag || '';
  const el = a;
  for (const e of EVENTS) {
    el.addEventListener(e, () => {
      const s = stateOf(el);
      s.e2 = e; s.t = now(); s.tag = tag;
      m.ev.push(s);
    });
  }
  if (o.volume !== undefined) a.volume = o.volume;
  if (o.preload !== undefined) a.src = url;
  if (!sampler) {
    sampler = setInterval(() => { const s = state(); s.t = now(); m.s.push(s); }, o.sampleMs || SAMPLE_MS);
  }
  return a;
}

// `play()` as the page does it; `t0` is the time of the call.
function livePlay() {
  m.t0 = now();
  a.play().then(() => { m.play = 'resolved'; mark('play resolved'); },
    e => { m.play = 'rejected ' + e; mark('play rejected'); });
}

// The 1.fm page: a click makes the element, sets the volume and plays.
function liveOnClick(url, o = {}) {
  document.addEventListener('click', () => {
    liveCreate(url, {volume: 0.8, ...o});
    livePlay();
  }, {once: true});
}

// The requests that the case server logged for the stream (`sent`, `late`, `closed_by`).
// `at` is the time of the request in ms after the click (the page's clock and the
// server's wall clock are the machine's), `seconds` how long the connection lasted.
async function liveLog() {
  const log = await (await fetch('__log')).json();
  return log.filter(e => 'sends' in e || /\.(mp3|aac)$/.test(e.path)).map(e => ({
    path: e.path, range: e.headers.range || null, sent: e.sent, sends: e.sends,
    late: e.late, blocked_s: e.blocked_s, closed_by: e.closed_by, seconds: e.seconds,
    at: e.at_ms - (T0 + (m.t0 || 0)),
  }));
}

// Waits until `ms` after the click; the marks and the server's log.
async function liveRun(ms) {
  await sleep(Math.max(0, m.t0 + ms - now()));
  return {m: JSON.parse(JSON.stringify(m)), log: await liveLog(), end: now()};
}

// Waits until a media event of `name` (any element), at most `ms`.
const liveOnce = (name, ms) => new Promise(r => {
  const t = setTimeout(() => r('timeout'), ms);
  a.addEventListener(name, () => { clearTimeout(t); r(name); }, {once: true});
});
