// Init script of the 1.fm station page test (M16 step 3c, docs/testing.md "Live streams in swb"):
// records what the page's play button shows and what it does with media elements, with times in
// ms after the click that starts each phase. It runs in Chromium (`swbtools replay
// onefm-chilloutlounge --init-script tools/probes/onefm-states.js`) and in swb (`--init-script`)
// before the page's scripts, and changes no behaviour of the page.
//
//   window.__ofm.watch(name)  the next click (capture phase, before the page's handler) starts the
//                             clock of the phase `name`; until `window.__ofm.stop()` every change of
//                             the hero's state and every media call is recorded
//   window.__ofm.state()      the hero's state now: {label, cls, spinner}
//   window.__ofm.view()       JSON text: the first view's landmarks (title, element count, the hero's
//                             state, the rectangles of the header, the title, the buttons, ...)
//   window.__ofm.dump()       JSON text: {phases: {name: [{t, ev}, ...]}, elements: N, view: {...}}
//
// An event is `state label|classes|spinner` (a change of the hero button: its aria-label, class
// list and whether it holds the spinner `role=progressbar`), `new Audio`, `play()`, `play() resolved`,
// `play() rejected NAME`, `pause()`, `src ""` and the media events of the elements that the page makes
// (`ev NAME`: `playing`, `waiting`, `error` and the others).
(() => {
  if (window.__ofm) return;
  const phases = {};
  let current = null;
  let start = null;
  let armed = null;
  let last = null;
  let elements = 0;
  const now = () => Math.round(performance.now());
  const push = (ev) => {
    if (current !== null && start !== null) phases[current].push({ t: now() - start, ev });
  };

  function hero() {
    return document.querySelector(
      'button[aria-label="Play Chillout Lounge"], button[aria-label="Stop Chillout Lounge"]');
  }
  function state() {
    const b = hero();
    if (!b) return { label: null, cls: null, spinner: false };
    const holder = b.closest('[class*="Station"]') || b;
    return {
      label: b.getAttribute('aria-label'),
      cls: String(holder.className || b.className).trim().split(/\s+/).sort().join(' '),
      spinner: !!document.querySelector('[role="progressbar"]'),
    };
  }
  function poll() {
    if (current === null) return;
    const s = state();
    const key = `${s.label}|${s.cls}|${s.spinner}`;
    if (key !== last) {
      last = key;
      push(`state ${key}`);
    }
  }

  document.addEventListener('click', () => {
    if (armed !== null) {
      current = armed;
      armed = null;
      phases[current] = [];
      start = now();
      last = null;
      poll();
    }
  }, true);
  new MutationObserver(poll).observe(document, {
    subtree: true, childList: true, attributes: true,
  });
  setInterval(poll, 20);

  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () {
    push('play()');
    const promise = play.call(this);
    promise.then(
      () => push('play() resolved'),
      (e) => push(`play() rejected ${e && e.name}`));
    return promise;
  };
  const pause = HTMLMediaElement.prototype.pause;
  HTMLMediaElement.prototype.pause = function () {
    push('pause()');
    return pause.call(this);
  };
  const src = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
  Object.defineProperty(HTMLMediaElement.prototype, 'src', {
    configurable: true,
    enumerable: true,
    get: src.get,
    set(v) {
      if (v === '') push('src ""');
      src.set.call(this, v);
    },
  });
  const NativeAudio = window.Audio;
  const events = ['playing', 'waiting', 'error', 'abort', 'emptied', 'ended', 'stalled'];
  window.Audio = function (...args) {
    elements += 1;
    push('new Audio');
    const a = new NativeAudio(...args);
    for (const name of events) a.addEventListener(name, () => push(`ev ${name}`));
    return a;
  };
  window.Audio.prototype = NativeAudio.prototype;

  // The first view: the rectangles of the landmarks (CSS px, to 0.01), the title, the count of
  // elements. `swbtools replay --record "window.__ofm.view()"` makes Chromium's record.
  const LANDMARKS = [
    'header', 'header a', 'header button', 'main', 'main > div > img', 'h1', 'h2',
    'button[aria-label$="Chillout Lounge"]', 'button[aria-label="Add to favorites"]',
    'button[aria-label^="Previous"]', 'button[aria-label^="Next"]', 'footer',
  ];
  function view() {
    const rects = [];
    for (const selector of LANDMARKS) {
      [...document.querySelectorAll(selector)].slice(0, 6).forEach((e, i) => {
        const r = e.getBoundingClientRect();
        rects.push([selector, i, ...[r.x, r.y, r.width, r.height].map((v) => Math.round(v * 100) / 100)]);
      });
    }
    return {
      title: document.title,
      url: location.href,
      elements: document.getElementsByTagName('*').length,
      hero: state(),
      rects,
    };
  }

  window.__ofm = {
    watch(name) { armed = name; },
    stop() { current = null; start = null; },
    state,
    view() { return JSON.stringify(view()); },
    dump() { return JSON.stringify({ phases, elements, view: view() }); },
  };
})();
