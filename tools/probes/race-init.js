// Init script of the racing game's probe cases (M18 step 1; docs/testing.md,
// "Probe Canvas 2D and the racing game"). The same file runs in Chromium and in
// swb, as the first script of each case's page (a `files` entry). It makes
// the game's canvas depend only on the number of frames that a test asks for:
//
// - requestAnimationFrame callbacks run only inside window.__go(), at times
//   that are exact multiples of 1/60 s (the real frame loop never runs);
// - performance.now() is virtual: the time of the frame plus 1 ms for each
//   call within the frame (the game's 3 ms and 20 ms work slices then take 2
//   and 20 steps of building, whatever the speed of the machine; the first
//   version of the probe used 0.25 ms, 11 and 80 steps, which took swb 0.5 s
//   a frame: M18 step 5);
// - Math.random() is a seeded generator, crypto.randomUUID() a fixed UUID (the
//   driver name on the title screen comes from it), localStorage is empty
//   (settings of an earlier case), indexedDB and the Web Audio contexts do not
//   exist (the game runs silent and with no sprite cache, as in swb);
// - window.__go(n) runs n frames; window.__run(plan) runs a key plan; window.
//   __state() reads the game's state.
// The frames wait on the microtasks of the frame and then on a timer task (each
// frame is a task of its own, as in a browser; swb limits the time of a task),
// so a step `{"eval": "__go(60)"}` is finished when the step returns (both
// browsers wait for the promise). The game's boot waits for
// `document.fonts.load('8px "Press Start 2P"')` (a real task, or the game's
// 2.5 s timeout when `document.fonts` is missing). Chromium's cases are stable
// because the probe waits for the fonts before the steps; swb must finish the
// font load before the first step too, or the boot has not happened.
(() => {
  'use strict';
  const FRAME_MS = 1000 / 60;
  const T0 = 1000;
  let frames = 0;
  let sub = 0;
  let nextId = 1;
  let queue = [];

  // Seeded Math.random: mulberry32.
  let seed = 0x2545f491;
  Math.random = function random() {
    seed = (seed + 0x6d2b79f5) >>> 0;
    let t = seed;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  try {
    crypto.randomUUID = () => '3f2a9c1e-5b7d-4e08-9a64-1d2c3b4a5f60';
  } catch (e) { /* no crypto: the game has its own fallback */ }
  try { localStorage.clear(); } catch (e) { /* no storage */ }
  for (const name of ['indexedDB', 'AudioContext', 'webkitAudioContext', 'OfflineAudioContext']) {
    try { Object.defineProperty(window, name, { value: undefined, configurable: true, writable: true }); } catch (e) { /* ignore */ }
  }

  // A case can set window.__PERF_STEP (ms per call, default 1) before this
  // file runs: a larger step makes the game's work slices shorter, so that the
  // loading screen and the background builds last more frames.
  performance.now = () => T0 + frames * FRAME_MS + (sub += window.__PERF_STEP || 1);
  // No network: the game's calls (records, status, ghosts) fail at once, in a
  // microtask, so that no answer arrives between two frames at a random time.
  window.fetch = () => Promise.reject(new TypeError('Failed to fetch'));
  window.requestAnimationFrame = cb => { queue.push([nextId, cb]); return nextId++; };
  window.cancelAnimationFrame = id => { queue = queue.filter(e => e[0] !== id); };

  const drain = async () => { for (let i = 0; i < 12; i++) await 0; };
  // Each frame is a task of its own, as in a browser: the microtasks of a frame
  // run, then a timer task starts the next one. (swb limits the time of a task
  // and the total of its long tasks; a loop of frames in microtasks would be
  // one task. The game's own state does not see the difference.)
  const nextTask = () => new Promise(resolve => setTimeout(resolve, 0));

  // Runs n frames. The callbacks that were queued before the frame run at its
  // time; the ones that they queue run in the next frame.
  window.__go = async n => {
    for (let i = 0; i < n; i++) {
      frames++;
      sub = 0;
      const now = T0 + frames * FRAME_MS;
      const run = queue;
      queue = [];
      for (const [, cb] of run) cb(now);
      await drain();
      await nextTask();
    }
    return frames;
  };

  // Keys by `code`, as synthetic events on the window (the game listens there).
  const held = new Set();
  const send = (type, code) => window.dispatchEvent(new KeyboardEvent(type, { code, key: code.replace(/^(Key|Arrow)/, ''), bubbles: true }));
  window.__keys = codes => {
    for (const c of [...held]) if (!codes.includes(c)) { held.delete(c); send('keyup', c); }
    for (const c of codes) if (!held.has(c)) { held.add(c); send('keydown', c); }
  };
  // plan: [[frames, [codes held]], ...]
  window.__run = async plan => {
    for (const [n, codes] of plan) {
      window.__keys(codes);
      await window.__go(n);
    }
    window.__keys([]);
    return frames;
  };

  // Presses a key for `hold` frames, then waits `after` frames.
  window.__tap = async (code, hold = 2, after = 3) => {
    window.__keys([code]);
    await window.__go(hold);
    window.__keys([]);
    return window.__go(after);
  };

  const r3 = v => Math.round(v * 1000) / 1000;
  window.__state = () => {
    const sc = Game.screen, race = sc && sc.race;
    const out = { frame: frames, queued: queue.length, screen: sc ? sc.constructor.name : null, sel: sc && sc.sel !== undefined ? sc.sel : null,
      fade: r3(Game.fade), track: Game.track ? Game.track.def.id : null, mode: Game.mode, pending: Sprites.pending.length };
    if (race) {
      out.time = r3(race.time);
      out.over = race.over;
      out.cars = race.cars.map(c => [c.human ? 1 : 0, c.name, r3(c.x), r3(c.y), r3(c.a), r3(Math.hypot(c.vx, c.vy)), c.lap, r3(c.progress), c.finished ? 1 : 0]);
      out.particles = race.particles.length;
    }
    return out;
  };

  // FNV-1a of the pixels of the game's canvas (the 4 bytes of each pixel).
  window.__hash = () => {
    const cv = document.getElementById('screen');
    const d = cv.getContext('2d').getImageData(0, 0, cv.width, cv.height).data;
    let h = 0x811c9dc5;
    for (let i = 0; i < d.length; i++) h = Math.imul(h ^ d[i], 16777619);
    return (h >>> 0).toString(16);
  };

  // The RGB of 540 points of the canvas (x = 8 + 16 i for i < 30, y = 8 + 16 j
  // for j < 18), 6 hex digits each, row by row: for a comparison with a
  // tolerance.
  window.__grid = () => {
    const cv = document.getElementById('screen');
    const d = cv.getContext('2d').getImageData(0, 0, cv.width, cv.height).data;
    const hex = v => (v < 16 ? '0' : '') + v.toString(16);
    let s = '';
    for (let j = 0; j < 18; j++) {
      for (let i = 0; i < 30; i++) {
        const k = ((8 + 16 * j) * cv.width + 8 + 16 * i) * 4;
        s += hex(d[k]) + hex(d[k + 1]) + hex(d[k + 2]);
      }
    }
    return s;
  };

  // The mean RGB of each block of 20 x 20 pixels of the canvas (24 x 15
  // blocks), rounded, 6 hex digits each, row by row: the means do not see the
  // dither of gradients and the edge pixels of anti-aliased shapes, so a
  // comparison with a small tolerance still finds a missing sprite or shadow.
  window.__blocks = () => {
    const cv = document.getElementById('screen');
    const d = cv.getContext('2d').getImageData(0, 0, cv.width, cv.height).data;
    const hex = v => (v < 16 ? '0' : '') + v.toString(16);
    let s = '';
    for (let by = 0; by < 15; by++) {
      for (let bx = 0; bx < 24; bx++) {
        let r = 0, g = 0, b = 0;
        for (let y = by * 20; y < by * 20 + 20; y++) {
          for (let x = bx * 20; x < bx * 20 + 20; x++) {
            const k = (y * cv.width + x) * 4;
            r += d[k]; g += d[k + 1]; b += d[k + 2];
          }
        }
        s += hex(Math.round(r / 400)) + hex(Math.round(g / 400)) + hex(Math.round(b / 400));
      }
    }
    return s;
  };

  // The state and the hash (what the cases record), and with the grid and the
  // block means.
  window.__look = () => ({ state: window.__state(), hash: window.__hash() });
  window.__lookg = () => ({ state: window.__state(), hash: window.__hash(), grid: window.__grid(), blocks: window.__blocks() });
})();
