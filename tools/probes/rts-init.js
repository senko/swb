// Init script of the strategy game's probe cases (M19 step 1b; docs/testing.md,
// "Probe the strategy game"). The same file runs in Chromium and in swb, as the
// first script of each case's page (`html_replace` puts a <script src> after
// <body>, before the game's inline script). It makes the game's state and
// canvases depend only on the input and on the number of frames that a test
// asks for:
//
// - requestAnimationFrame callbacks run only inside window.__go(), at times
//   that are exact multiples of 1/60 s (the real frame loop never runs), and
//   each frame is a task of its own (a native setTimeout 0 between frames:
//   swb stops a task at its time limit);
// - performance.now() is virtual: the time of the frame plus PERF_STEP ms for
//   each call within the frame (the counter restarts at each frame). The
//   game renders terrain chunks while performance.now() is less than 6 ms
//   past the start of its loop: the loop calls it once to start and once per
//   test, so with a step of 3.5 ms the loop renders ONE chunk per frame (the
//   first test, 3.5 ms, passes; the second, 7 ms, fails), whatever the speed
//   of the machine. Chunks that the screen shows render at once besides. 3.5
//   is not a divisor of 6, so no frame is a rounding case. The first frame
//   also gets a dt of 13.2 ms instead of 16.7 (the game's `last` is the
//   boot's performance.now()): the game's fixed-step accumulator then has a
//   rest of 0.013 s and never meets a rounding case either;
// - the page's setTimeout (delay > 0 or not) runs at virtual times: a timer is
//   due at the frame time of its creation plus the delay, and runs at the
//   first frame at or after that, before the frame's callbacks (the messages'
//   fade at 3.8 s and removal at 4.5 s: 228 and 270 frames). The init keeps
//   the native setTimeout for its own task boundaries. clearTimeout works;
// - Math.random() is a seeded generator (the title's seed, the units' facing,
//   particles, damage), localStorage is empty, fetch rejects at once, no
//   audio and no indexedDB;
// - helpers: __go(n) n frames; __ff(s) s seconds of frames in fast mode (below);
//   __state() the game's state as one object; __hash(id), __grid(id, step)
//   and __blocks(id) read the canvas 'game' or 'minimap'.
//
// Fast mode (__ff): the same frames as __go, but the draw calls of the two
// canvases are empty functions and the chunk loop renders nothing, so that a
// long wait costs the game's logic only. The game's own `frame` runs, so its
// accumulator, its timers, its effects and its UI are exactly those of
// __go(n) (the cases `ff-frames` and `ff-fast` of rts-game.json prove it for
// the state and the canvases): what differs is the number of chunks that are
// ready (the chunk loop did not run; the screen's chunks render at once). The
// last 7 frames of an __ff are normal ones (see FAST_TAIL).
(() => {
  'use strict';
  const FRAME_MS = 1000 / 60;
  const T0 = 1000;
  const PERF_STEP = 3.5;
  const FAST_STEP = 100;
  let step = PERF_STEP;
  let frames = 0;
  let sub = 0;
  let nextId = 1;
  let queue = [];
  const errors = [];
  // The real time of each frame in ms (the callbacks and the microtasks, not the
  // wait for the next task): for the cost measurements; not in any answer.
  const realNow = Date.now.bind(Date);
  const frameMs = [];
  window.__frameMs = frameMs;

  // Seeded Math.random: mulberry32.
  let seed = 0x2545f491;
  Math.random = function random() {
    seed = (seed + 0x6d2b79f5) >>> 0;
    let t = seed;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  try { localStorage.clear(); } catch (e) { /* no storage */ }
  for (const name of ['indexedDB', 'AudioContext', 'webkitAudioContext', 'OfflineAudioContext']) {
    try { Object.defineProperty(window, name, { value: undefined, configurable: true, writable: true }); } catch (e) { /* ignore */ }
  }
  window.fetch = () => Promise.reject(new TypeError('Failed to fetch'));

  performance.now = () => T0 + frames * FRAME_MS + (sub += step);
  window.requestAnimationFrame = cb => { queue.push([nextId, cb]); return nextId++; };
  window.cancelAnimationFrame = id => { queue = queue.filter(e => e[0] !== id); };

  // Virtual timers.
  const nativeSetTimeout = window.setTimeout.bind(window);
  let timers = [];
  let nextTimer = 1;
  const frameTime = () => T0 + frames * FRAME_MS;
  window.setTimeout = (cb, delay, ...args) => {
    const id = nextTimer++;
    const d = Number(delay);
    timers.push({ id, at: frameTime() + (d > 0 ? d : 0), cb, args });
    return id;
  };
  window.clearTimeout = id => { timers = timers.filter(t => t.id !== id); };
  const runTimers = now => {
    for (;;) {
      let best = -1;
      for (let i = 0; i < timers.length; i++) {
        if (timers[i].at <= now + 1e-6 && (best < 0 || timers[i].at < timers[best].at)) best = i;
      }
      if (best < 0) return;
      const t = timers.splice(best, 1)[0];
      try { if (typeof t.cb === 'function') t.cb(...t.args); } catch (e) { errors.push(String(e)); }
    }
  };

  const drain = async () => { for (let i = 0; i < 12; i++) await 0; };
  const nextTask = () => new Promise(resolve => nativeSetTimeout(resolve, 0));

  // One frame: the virtual time moves on, the due timers run, then the
  // callbacks that were queued before the frame (the ones that they queue run
  // in the next frame), then the microtasks.
  const frame = async () => {
    const started = realNow();
    frames++;
    sub = 0;
    const now = T0 + frames * FRAME_MS;
    runTimers(now);
    const run = queue;
    queue = [];
    for (const [, cb] of run) {
      try { cb(now); } catch (e) { errors.push(String(e)); }
    }
    await drain();
    if (frameMs.length < 100000) frameMs.push(realNow() - started);
    await nextTask();
  };

  window.__go = async n => {
    for (let i = 0; i < n; i++) await frame();
    return frames;
  };
  window.__frame = () => frames;

  // Fast mode.
  const DRAW = ['fill', 'stroke', 'fillRect', 'strokeRect', 'fillText', 'drawImage'];
  const noop = () => {};
  const setFast = on => {
    step = on ? FAST_STEP : PERF_STEP;
    for (const id of ['game', 'minimap']) {
      const cv = document.getElementById(id);
      const c = cv && cv.getContext('2d');
      if (!c) continue;
      for (const m of DRAW) { if (on) c[m] = noop; else delete c[m]; }
    }
  };
  // The last 7 frames are normal ones: the game redraws the minimap every 0.1 s (6 or 7
  // frames), so that the last redraw is a real one and the canvases are those of __go.
  const FAST_TAIL = 7;
  window.__ff = async seconds => {
    const n = Math.round(seconds * 60);
    if (n <= 0) return frames;
    const fast = Math.max(0, n - FAST_TAIL);
    if (fast > 0) {
      setFast(true);
      try {
        for (let i = 0; i < fast; i++) await frame();
      } finally {
        setFast(false);
      }
    }
    for (let i = fast; i < n; i++) await frame();
    return frames;
  };

  const r1 = v => Math.round(v * 10) / 10;
  const r3 = v => Math.round(v * 1000) / 1000;
  const text = el => (el ? el.textContent.replace(/\s+/g, ' ').trim() : null);
  const $ = s => document.querySelector(s);
  const ids = list => list.filter(e => !e.dead).map(e => e.id);

  const entry = e => {
    if (e.kind === 'unit') {
      const o = e.order;
      return [e.id, 'unit', e.type, e.owner, r1(e.x), r1(e.y), r1(e.hp), o.type + (o.stage ? ':' + o.stage : ''),
        e.cargo ? e.cargo.type + e.cargo.amount : '', e.hidden ? 1 : 0, e.facing];
    }
    if (e.kind === 'building') {
      return [e.id, 'building', e.type, e.owner, e.tx, e.ty, r1(e.hp), e.built ? 1 : 0, r3(e.progress),
        e.queue.map(q => q.type + ':' + r3(q.t)).join(','), e.rally ? [e.rally.kind, r1(e.rally.x), r1(e.rally.y)] : null];
    }
    if (e.kind === 'mine') return [e.id, 'mine', 'mine', 'neutral', e.tx, e.ty, e.gold, e.inside, e.discovered ? 1 : 0];
    return [e.id, e.kind, e.type, e.owner, e.tx, e.ty, e.discovered ? 1 : 0];
  };

  const fnv = s => {
    let h = 0x811c9dc5;
    for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
    return (h >>> 0).toString(16);
  };

  // The game's state: its data (`__fogbound.G`) and its interface (the DOM).
  // `full` lists every entity (the creeps, the mines, the chests too); without
  // it only the player's units and buildings are listed, and `others` is the
  // count and the FNV-1a hash of the text of the entries of all the others.
  window.__state = (full = false) => {
    const F = window.__fogbound;
    const G = F && F.G;
    const out = { f: frames, queued: queue.length, timers: timers.length, errors: errors.length ? errors.slice(0, 3) : 0 };
    const cv = $('#game');
    const mm = $('#minimap');
    out.cursor = cv ? cv.style.cursor : null;
    out.canvas = [cv ? cv.width : 0, cv ? cv.height : 0, mm ? mm.width : 0, mm ? mm.height : 0];
    out.overlays = {
      title: !!$('#titleScreen').hidden, menu: !!$('#menuScreen').hidden, help: !!$('#helpScreen').hidden,
      end: !!$('#endScreen').hidden, pause: !!$('#pauseTag').hidden,
    };
    out.title = {
      seed: $('#optSeed').value,
      size: [...$('#optSize').children].filter(b => b.getAttribute('aria-pressed') === 'true').map(b => b.dataset.v).join(),
      wild: [...$('#optWild').children].filter(b => b.getAttribute('aria-pressed') === 'true').map(b => b.dataset.v).join(),
      speed: [...$('#optSpeed').children].filter(b => b.getAttribute('aria-pressed') === 'true').map(b => b.dataset.v).join(),
      menuInfo: text($('#menuInfo')),
    };
    out.top = {
      gold: text($('#gold')), wood: text($('#wood')), food: text($('#food')), foodShort: $('#resFood').classList.contains('short'),
      survey: text($('#surveyPct')), fill: $('#surveyFill').style.width, idle: text($('#idleCount')), clock: text($('#clock')),
      hasIdle: $('#idleBtn').classList.contains('has-idle'),
    };
    out.hint = [!!$('#hint').hidden, text($('#hint'))];
    out.tooltip = [!!$('#tooltip').hidden, text($('#tooltip'))];
    const sp = $('#selPanel');
    out.panel = [sp.firstElementChild ? sp.firstElementChild.className : '', text(sp)];
    out.card = [...$('#cmdCard').children].map((b, i) => {
      if (b.tagName !== 'BUTTON') return 0;
      const icon = b.querySelector('i');
      return [i, icon ? icon.className.replace(/^ic ic-/, '') : '', text(b.querySelector('.hk')),
        b.classList.contains('off') ? 'off' : '', b.classList.contains('on') ? 'on' : ''];
    });
    out.messages = [...$('#messages').children].map(d => [d.textContent, d.className]);
    out.focus = document.activeElement ? document.activeElement.id || document.activeElement.tagName : null;
    if (!G) return out;
    out.N = G.N;
    out.seed = G.opts.seed;
    out.peaceful = !!G.opts.peaceful;
    out.t = r3(G.time);
    out.speed = G.speed;
    out.run = [G.started, G.paused, G.menuPaused, G.won, G.lost];
    out.res = [G.res.gold, G.res.wood];
    out.food = [G.foodUsed, G.foodCap];
    out.explored = G.exploredCount;
    out.chunks = [G.chunks.filter(Boolean).length, G.chunkQueue.length];
    out.sel = ids(G.selection);
    out.groups = {};
    for (const k of Object.keys(G.groups)) out.groups[k] = ids(G.groups[k]);
    out.lastGroup = G.lastGroup || null;
    out.mode = G.mode ? [G.mode.kind, G.mode.cmd || G.mode.btype] : null;
    out.cmdMenu = G.cmdMenu;
    out.cam = [r1(F.cam.x), r1(F.cam.y)];
    out.stats = G.stats;
    const live = G.ents.filter(e => !e.dead);
    if (full) {
      out.ents = live.map(entry);
    } else {
      out.ents = live.filter(e => e.owner === 'player').map(entry);
      const others = live.filter(e => e.owner !== 'player').map(entry);
      out.others = [others.length, fnv(JSON.stringify(others))];
    }
    return out;
  };

  // FNV-1a of the pixels of a canvas ('game' or 'minimap'): the 4 bytes of each pixel.
  const pixels = id => {
    const cv = document.getElementById(id);
    return [cv, cv.getContext('2d').getImageData(0, 0, cv.width, cv.height).data];
  };
  window.__hash = (id = 'game') => {
    const [, d] = pixels(id);
    let h = 0x811c9dc5;
    for (let i = 0; i < d.length; i++) h = Math.imul(h ^ d[i], 16777619);
    return (h >>> 0).toString(16);
  };
  const hex = v => (v < 16 ? '0' : '') + v.toString(16);
  const defaultStep = id => (id === 'minimap' ? 8 : 32);

  // The RGB of the points at the middle of each square of `step` pixels (the
  // game canvas: 32, the minimap: 8), 6 hex digits each, row by row: for a
  // comparison with a tolerance.
  window.__grid = (id = 'game', gs = defaultStep(id)) => {
    const [cv, d] = pixels(id);
    let s = '';
    for (let y = gs >> 1; y < cv.height; y += gs) {
      for (let x = gs >> 1; x < cv.width; x += gs) {
        const k = (y * cv.width + x) * 4;
        s += hex(d[k]) + hex(d[k + 1]) + hex(d[k + 2]);
      }
    }
    return s;
  };

  // The mean RGB of each square of `step` pixels (the last ones partial),
  // rounded, 6 hex digits each, row by row: the means do not see the dither of
  // gradients and the edge pixels of anti-aliased shapes.
  window.__blocks = (id = 'game', gs = defaultStep(id) * 2) => {
    const [cv, d] = pixels(id);
    let s = '';
    for (let by = 0; by < cv.height; by += gs) {
      for (let bx = 0; bx < cv.width; bx += gs) {
        let r = 0, g = 0, b = 0, n = 0;
        for (let y = by; y < Math.min(cv.height, by + gs); y++) {
          for (let x = bx; x < Math.min(cv.width, bx + gs); x++) {
            const k = (y * cv.width + x) * 4;
            r += d[k]; g += d[k + 1]; b += d[k + 2]; n++;
          }
        }
        s += hex(Math.round(r / n)) + hex(Math.round(g / n)) + hex(Math.round(b / n));
      }
    }
    return s;
  };

  // What the cases record, one entry of `window.__snaps` per `__snap(label, level)`
  // (a step `{"eval": "__snap('a', 1)"}`; a case ends with the query `__snaps`):
  // level 0 the state, 1 the state and the hashes of both canvases, 2 the full
  // state, the hashes, the grids and the block means of both canvases.
  window.__snaps = [];
  window.__snap = (label, level = 0) => {
    const entry = { label, state: window.__state(level >= 2) };
    if (level >= 1) entry.hash = [window.__hash('game'), window.__hash('minimap')];
    if (level >= 2) {
      entry.grid = [window.__grid('game'), window.__grid('minimap')];
      entry.blocks = [window.__blocks('game'), window.__blocks('minimap')];
    }
    return window.__snaps.push(entry);
  };
})();
