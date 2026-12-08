'use strict';

// ---------------------------------------------------------------------------
// Replays (since 0.36.0): a race recorded as it is driven, every car
// REPLAY.hz times a second (position, height, heading, progress along the
// track and a few flags), with the lap times and the sound events, and played
// back through the normal renderer, HUD and race sound (ReplayRace stands in
// for a Race). Positions, not key presses, so a replay plays back exactly in
// any browser. REPLAY on the results plays the race just driven; the best
// race and Time Attack per track are kept in this browser (Replays, IndexedDB).
// Shared (since 0.37.0): a new personal best's replay goes to the server
// (api/replay.php), and the Profile page lists them; it opens the game with
// ?replay=<id> (or ?replay=local:<key>, kept in this browser), a tab that
// only plays that replay (ReplayScreen with no screen to go back to).
// In a file or on the server the data is base64 of the Int16 samples.
//
// A replay: { v, track, sig (Ghost.sig: the layout and records version), mode,
// laps, hz, t0 (race time of the first sample), n (samples), cars: [{ id,
// name, human, comps (race time of each lap counted), finish (or null) }],
// player, date, time (the player's finish, or null), best, assisted, touch,
// ghost ({ name } in a Time Attack the ghost was on), events ([frame (1/60 s
// from t0), code (REPLAY_EVENTS), car, v, other car or -1]), data: Int16Array
// of n samples: per car x, y, z (1/REPLAY.scale units), heading (1/10000
// rad), progress (units), flags (REPLAY_FLAGS); then the ghost's x, y, z,
// heading (x = REPLAY.none where there was none), in a Time Attack only }.
// Recording stops REPLAY.tail s after the last car finishes, or REPLAY.wait s
// after the player does.
// ---------------------------------------------------------------------------
const REPLAY = { v: 1, hz: 20, scale: 32, max: 15 * 60, tail: 2, wait: 30, none: -32768, speeds: [0.25, 0.5, 1, 2, 4], seek: 5,
  hide: 5, fade: 0.5 };   // the bar hides `hide` s after the last key or tap, fading over `fade` s
const REPLAY_EVENTS = ['land', 'wall', 'bump', 'splash', 'lap', 'finish', 'uncounted'];
const REPLAY_FLAGS = { air: 1, wrong: 2, uncounted: 4, brake: 64 };   // bits 3..5: throttle 0..7
const REPLAY_CAR = 6;   // values per car per sample

// Records a race, from the countdown to the moment it is asked for (the
// others keep driving to the line behind the results, so it goes on there).
class ReplayRecorder {
  constructor(race) {
    this.race = race;
    this.t0 = race.time;
    this.ghosts = race.alone;   // the ghost's columns: in a Time Attack
    this.stride = race.cars.length * REPLAY_CAR + (this.ghosts ? 4 : 0);
    this.vals = [];
    this.n = 0;
    this.events = [];
    this.comps = race.cars.map(() => []);
    this.ghostName = null;
    this.hadGhost = false;
  }

  update() {
    const race = this.race, t = race.time, me = race.human;
    if (this.n / REPLAY.hz > REPLAY.max) return;
    if (race.cars.every(c => c.finished) && t > Math.max(...race.cars.map(c => c.finishTime)) + REPLAY.tail) return;
    if (me && me.finished && t > me.finishTime + REPLAY.wait) return;
    race.cars.forEach((c, i) => { if (c.lapTimes.length > this.comps[i].length) this.comps[i].push(c.lapStart); });
    const frame = Math.round((t - this.t0) * 60);
    for (const ev of race.events) {
      const code = REPLAY_EVENTS.indexOf(ev.type);
      if (code >= 0) this.events.push([frame, code, ev.car.id, Math.round(ev.v || 0), ev.other ? ev.other.id : -1]);
    }
    const q = v => U.clamp(Math.round(v * REPLAY.scale), -32767, 32767);
    while (this.t0 + this.n / REPLAY.hz <= t + 1e-9) {
      for (const c of race.cars) {
        const ctl = c.ctl || {};
        const flags = (c.air ? REPLAY_FLAGS.air : 0) | (c.wrong ? REPLAY_FLAGS.wrong : 0) | (c.uncounted > 0 ? REPLAY_FLAGS.uncounted : 0)
          | (Math.round(U.clamp(ctl.throttle || 0, 0, 1) * 7) << 3) | (ctl.brake > 0 ? REPLAY_FLAGS.brake : 0);
        this.vals.push(q(c.x), q(c.y), q(c.z), Math.round(wrapAngle(c.a) * 10000), U.clamp(Math.round(c.progress), -32767, 32767), flags);
      }
      const g = race.ghost;
      if (!this.ghosts) {
        // no ghost columns in a race
      } else if (g) {
        this.hadGhost = true;
        if (g.name) this.ghostName = g.name;
        this.vals.push(q(g.x), q(g.y), q(g.z), Math.round(wrapAngle(g.a) * 10000));
      } else {
        this.vals.push(REPLAY.none, 0, 0, 0);
      }
      this.n++;
    }
  }

  // The replay so far.
  snapshot() {
    const race = this.race, me = race.human;
    return {
      v: REPLAY.v, track: race.track.def.id, sig: Ghost.sig(race.track), mode: race.mode, laps: race.laps,
      hz: REPLAY.hz, t0: this.t0, n: this.n,
      cars: race.cars.map((c, i) => ({ id: c.id, name: c.name, human: !!c.human, comps: this.comps[i].slice(),
        finish: c.finished ? c.finishTime : null })),
      player: typeof Profile !== 'undefined' ? Profile.name : '', date: new Date().toISOString(),
      time: me && me.finished ? me.finishTime : null, best: me && isFinite(me.best) ? me.best : null,
      assisted: !!(me && me.assisted), autopilot: !!race.autopilot, touch: !!race.touch,
      ghost: this.hadGhost ? { name: this.ghostName } : null,
      events: this.events.slice(), data: new Int16Array(this.vals),
    };
  }
}

// A recorded race as the renderer, the HUD and RaceAudio see a Race: cars
// put where they were at `time`, the events on the way, dust thrown up again.
class ReplayRace {
  constructor(rec, track) {
    this.rec = rec;
    this.track = track;
    this.mode = rec.mode;
    this.alone = rec.mode === 'attack';
    this.laps = rec.laps;
    this.vehicle = VEHICLES[track.def.vehicle];
    this.attract = false;
    this.autopilot = false;
    this.particles = [];
    this.events = [];
    this.over = false;
    this.ghost = null;
    this.stride = rec.cars.length * REPLAY_CAR + (rec.mode === 'attack' ? 4 : 0);
    this.start = rec.t0;
    this.end = rec.t0 + Math.max(0, rec.n - 1) / rec.hz;
    const ph = Physics.derive(this.vehicle);
    this.cars = rec.cars.map(c => {
      const laps = c.comps.map((t, i) => t - (i ? c.comps[i - 1] : 0));
      return { id: c.id, name: c.name, human: c.human, paint: this.vehicle.paints[c.id], ph, comps: c.comps, allLaps: laps,
        finishAt: c.finish, x: 0, y: 0, z: 0, a: 0, vx: 0, vy: 0, slide: 0, air: false, surf: SURF.DIRT, progress: 0,
        ctl: { steer: 0, throttle: 0, brake: 0 }, lap: -1, lapTimes: [], lapStart: 0, best: Infinity,
        finished: false, finishTime: 0, wrong: false, uncounted: 0, landed: 0 };
    });
    this.human = this.cars.find(c => c.human) || null;
    this.seek(rec.t0);
  }

  get started() { return this.time >= 0; }

  // Jump to race time t: no dust carried over, the events from there on.
  seek(t) {
    this.time = U.clamp(t, this.start, this.end);
    this.particles = [];
    const frame = (this.time - this.start) * 60;
    this.ei = this.rec.events.findIndex(e => e[0] > frame);
    if (this.ei < 0) this.ei = this.rec.events.length;
    this.pose();
  }

  // On by dt of race time; the events passed go to `events` (for the sound)
  // when `sound`.
  step(dt, sound) {
    this.time = Math.min(this.end, this.time + dt);
    this.events.length = 0;
    this.pose();
    for (const c of this.cars) c.landed = 0;
    const evs = this.rec.events, frame = (this.time - this.start) * 60;
    while (this.ei < evs.length && evs[this.ei][0] <= frame) {
      const [, code, id, v, other] = evs[this.ei++];
      const car = this.cars[id], type = REPLAY_EVENTS[code];
      if (!car) continue;
      if (type === 'land' || (type === 'splash' && v)) car.landed = v;   // (a boat lands with a splash)
      if (sound) this.events.push({ type, car, v, other: other >= 0 ? this.cars[other] : undefined });
    }
    for (const c of this.cars) this.dust(c);
    this.updateParticles(dt);
  }

  // Every car (and the ghost) where it was at this.time, between two samples.
  pose() {
    const r = this.rec, d = r.data, S = REPLAY.scale;
    const f = (this.time - this.start) * r.hz;
    const i = U.clamp(Math.floor(f), 0, Math.max(0, r.n - 2)), k = U.clamp(f - i, 0, 1);
    const j = Math.min(i + 1, r.n - 1);
    const A = i * this.stride, B = j * this.stride;
    this.cars.forEach((c, n) => {
      const a = A + n * REPLAY_CAR, b = B + n * REPLAY_CAR;
      c.x = U.lerp(d[a], d[b], k) / S;
      c.y = U.lerp(d[a + 1], d[b + 1], k) / S;
      c.z = U.lerp(d[a + 2], d[b + 2], k) / S;
      const ha = d[a + 3] / 10000, hb = d[b + 3] / 10000;
      c.a = ha + wrapAngle(hb - ha) * k;
      c.progress = U.lerp(d[a + 4], d[b + 4], k);
      c.vx = (d[b] - d[a]) / S * r.hz;
      c.vy = (d[b + 1] - d[a + 1]) / S * r.hz;
      c.slide = -c.vx * Math.sin(c.a) + c.vy * Math.cos(c.a);
      const fl = d[(k < 0.5 ? a : b) + 5];
      c.air = !!(fl & REPLAY_FLAGS.air);
      c.wrong = !!(fl & REPLAY_FLAGS.wrong);
      c.uncounted = fl & REPLAY_FLAGS.uncounted ? 1 : 0;
      c.ctl.throttle = ((fl >> 3) & 7) / 7;
      c.ctl.brake = fl & REPLAY_FLAGS.brake ? 1 : 0;
      c.surf = this.track.surfaceAt(c.x, c.y);
      // Laps: those counted by now.
      let laps = 0;
      while (laps < c.comps.length && c.comps[laps] <= this.time) laps++;
      if (laps !== c.lap) {
        c.lap = laps;
        c.lapTimes = c.allLaps.slice(0, laps);
        c.lapStart = laps ? c.comps[laps - 1] : 0;
        c.best = laps ? Math.min(...c.lapTimes) : Infinity;
      }
      c.finished = c.finishAt !== null && this.time >= c.finishAt;
      c.finishTime = c.finishAt || 0;
    });
    // The Time Attack ghost, where it was shown.
    const g = A + this.cars.length * REPLAY_CAR, h = B + this.cars.length * REPLAY_CAR;
    if (r.ghost && d[g] !== REPLAY.none && d[h] !== REPLAY.none) {
      const ha = d[g + 3] / 10000, hb = d[h + 3] / 10000;
      this.ghost = { x: U.lerp(d[g], d[h], k) / S, y: U.lerp(d[g + 1], d[h + 1], k) / S, z: U.lerp(d[g + 2], d[h + 2], k) / S,
        a: ha + wrapAngle(hb - ha) * k };
      if (r.ghost.name) this.ghost.name = r.ghost.name;
    } else {
      this.ghost = null;
    }
  }
}
// What a Race does the same way for a replay: places, laps for the HUD, the
// crowd, dust.
for (const m of ['lapOf', 'standings', 'positionOf', 'excitement', 'dust', 'wake', 'updateParticles']) {
  ReplayRace.prototype[m] = Race.prototype[m];
}

// Replays kept in this browser (IndexedDB): the player's best race and best
// Time Attack on each track (by the finish time), keyed `<track>.<mode>`.
// Not where IndexedDB is left alone (?t, ?nocache: headless screenshots).
const Replays = {
  DB: 'super-on-and-off-road-replays',
  STORE: 'replays',
  on: true,

  db(mode, fn) {
    return new Promise(resolve => {
      if (!this.on || typeof indexedDB === 'undefined') return resolve(null);
      try {
        const open = indexedDB.open(this.DB, 1);
        open.onupgradeneeded = () => open.result.createObjectStore(this.STORE);
        open.onerror = () => resolve(null);
        open.onsuccess = () => {
          try {
            const db = open.result, req = fn(db.transaction(this.STORE, mode).objectStore(this.STORE));
            req.onsuccess = () => { resolve(req.result || null); db.close(); };
            req.onerror = () => { resolve(null); db.close(); };
          } catch (e) { resolve(null); }
        };
      } catch (e) { resolve(null); }
    });
  },

  get(track, mode) {
    return this.db('readonly', s => s.get(track + '.' + mode));
  },

  // Keeps a finished race as the best on its board when it is (never one the
  // driving aids helped with, nor the autopilot's).
  keepBest(rec) {
    if (rec.time === null || rec.assisted || rec.autopilot) return;
    const key = rec.track + '.' + rec.mode;
    this.get(rec.track, rec.mode).then(old => {
      if (old && old.sig === rec.sig && old.time <= rec.time) return;
      this.db('readwrite', s => s.put(rec, key));
    });
  },

  // A replay from a file, the server or this browser, with its data as Int16.
  decode(r) {
    if (r && typeof r.data === 'string') r.data = Ghost.decode(r.data);
    return r;
  },

  // Sends a finished race that set a personal best on its board; the server
  // keeps it when it matches the time it logged.
  share(rec) {
    if (location.protocol === 'file:' || rec.time === null || rec.assisted || rec.autopilot) return;
    const replay = Object.assign({}, rec, { data: Ghost.encode(rec.data) });
    delete replay.player; delete replay.assisted; delete replay.autopilot; delete replay.date; delete replay.best;
    fetch('api/replay.php', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ version: RECORDS_VERSION, uuid: Profile.id, replay }),
    }).then(r => r.json()).then(d => { if (d && d.status) Status.set(d.status); }).catch(() => {});
  },

  // The fastest Time Attack ghost on a track (api/ghost.php, this version of
  // it) as a replay of its one lap (since 0.37.2): the car alone from the
  // line, flying; a ghost keeps no throttle or events, so the engine follows
  // the speed and nothing thuds.
  async ghostLap(def) {
    const sig = Ghost.sig({ def });
    const r = await fetch(Ghost.URL + '?track=' + encodeURIComponent(def.id) + '&sig=' + sig, { cache: 'no-store' });
    const g = r.ok ? (await r.json()).ghost : null;
    if (!g || typeof g.data !== 'string' || g.hz !== GHOST.hz) return null;
    const lap = Ghost.decode(g.data), m = lap.length / 4, stride = REPLAY_CAR + 4;
    // The recording stops a frame or two short of the line: the car rolls on
    // past it, slowing, and stops, so the lap is seen to finish.
    const n = Math.max(m, Math.ceil((g.time + 1.5) * GHOST.hz) + 1);
    const data = new Int16Array(n * stride);
    const vx = m > 1 ? lap[(m - 1) * 4] - lap[(m - 2) * 4] : 0, vy = m > 1 ? lap[(m - 1) * 4 + 1] - lap[(m - 2) * 4 + 1] : 0;
    let x = lap[(m - 1) * 4], y = lap[(m - 1) * 4 + 1], k = 1;
    for (let i = 0; i < n; i++) {
      if (i < m) data.set(lap.subarray(i * 4, i * 4 + 4), i * stride);
      else {
        k *= 0.8;
        x += vx * k;
        y += vy * k;
        data.set([Math.round(x), Math.round(y), lap[(m - 1) * 4 + 2], lap[(m - 1) * 4 + 3]], i * stride);
      }
      data[i * stride + 5] = i < m ? 7 << 3 : 0;   // flat out, then off
      data[i * stride + REPLAY_CAR] = REPLAY.none;  // no ghost of its own
    }
    return { v: REPLAY.v, track: def.id, sig, mode: 'attack', laps: 1, hz: GHOST.hz, t0: 0, n, lap: true,
      cars: [{ id: 0, name: 'YOU', human: true, comps: [g.time], finish: g.time }],
      player: g.name, time: g.time, ghost: null, events: [], data };
  },

  // The replay ?replay= names: an id on the server, local:<key> in this
  // browser, or ghost:<track>, the fastest ghost's lap.
  // → { rec } or { error: 'missing' | 'track' | 'version' | 'ghost' }.
  async open(spec) {
    let rec = null;
    try {
      if (spec.startsWith('ghost:')) {
        const def = TRACKS.find(t => t.id === spec.slice(6));
        if (!def) return { error: 'track' };
        rec = await this.ghostLap(def);
        if (!rec) return { error: 'ghost', track: def.name };
        return { rec };
      }
      if (spec.startsWith('local:')) rec = await this.db('readonly', s => s.get(spec.slice(6)));
      else if (/^[0-9a-f]{12}$/.test(spec)) {
        const r = await fetch('api/replay.php?id=' + spec, { cache: 'no-store' });
        if (r.ok) rec = await r.json();
      }
    } catch (e) { rec = null; }
    if (!rec || !Array.isArray(rec.cars) || !rec.data) return { error: 'missing' };
    const def = TRACKS.find(t => t.id === rec.track);
    if (!def) return { error: 'track' };
    if (rec.v !== REPLAY.v || rec.sig !== Ghost.sig({ def })) return { error: 'version', track: def.name };
    return { rec: this.decode(rec) };
  },
};

// A replay tab with nothing to play: why, and that it can be closed.
class NoticeScreen {
  constructor(lines) { this.lines = lines; }
  update() {
    const m = Input.menu();
    if (m.back || m.fire) closeReplayTab();
  }
  draw(ctx) {
    ctx.fillStyle = '#101018';
    ctx.fillRect(0, 0, SCREEN_W, SCREEN_H);
    UI.logo(ctx, SCREEN_W / 2, 40);
    this.lines.forEach((l, i) => UI.text(ctx, l, SCREEN_W / 2, 160 + i * 14, 8, i ? COL.text : COL.title));
    UI.text(ctx, 'CLOSE THIS TAB, OR PRESS FIRE', SCREEN_W / 2, 250, 8, COL.dim);
  }
}

// A replay tab closes when it's done (the Profile page opened it); where the
// browser won't, it goes to the Profile page.
function closeReplayTab() {
  window.close();
  setTimeout(() => { location.href = '../players/'; }, 300);
}


// Watching a replay: the race as it was, with a bar along the bottom: back,
// play or pause, the timeline (laps marked; tap or click to jump), the time,
// and the speed. Keys: fire pauses (or starts again at the end), left and
// right jump REPLAY.seek s, up and down change the speed, back leaves. The bar
// (and the head line) fades out REPLAY.hide s after the last key or tap, so
// the whole track shows (since 0.37.2), and stays while paused or at the end;
// any key brings it back (and does its job), a tap only brings it back.
class ReplayScreen {
  // back: the screen to go back to (the results), or null in a replay tab,
  // which starts paused (a first key or tap lets the browser play sound),
  // names the driver and closes when left.
  constructor(rec, track, back) {
    this.rec = rec;
    this.back = back;
    this.race = new ReplayRace(rec, track);
    if (!back && rec.player) this.race.marker = rec.player.toUpperCase();
    this.audio = null;
    this.speed = REPLAY.speeds.indexOf(1);
    this.paused = !back;
    this.waiting = !back;
    this.t = 0;
    this.seen = 0;   // when the last key or tap came (this.t)
  }

  // The bar's opacity: 1 while it's wanted, fading once it's been idle.
  barAlpha() {
    if (this.waiting || this.paused || this.ended) return 1;
    return U.clamp(1 - (this.t - this.seen - REPLAY.hide) / REPLAY.fade, 0, 1);
  }

  enter() {
    this.audio = new RaceAudio(this.race);
    Music.stop();
  }

  leave() {
    if (this.audio) this.audio.stop();
    Music.stop();
  }

  get ended() { return this.race.time >= this.race.end; }

  jump(t) {
    this.race.seek(t);
    if (this.audio) this.audio.count = null;
  }

  update(dt) {
    this.t += dt;
    const m = Input.menu(), race = this.race, bar = this.bar(), tapped = Input.taps.length > 0;
    const shown = this.barAlpha() > 0;
    if (tapped || m.left || m.right || m.up || m.down || m.fire || m.back) this.seen = this.t;
    // A tap while the bar is hidden only brings it back.
    if (tapped && !shown) for (const k of Object.keys(m)) m[k] = false;
    // Taps on the bar.
    if (!shown) { /* nothing to tap */ } else if (Input.tapIn(...bar.back)) m.back = true;
    else if (Input.tapIn(...bar.play)) m.fire = true;
    else if (Input.tapIn(...bar.speed)) this.speed = U.mod(this.speed + 1, REPLAY.speeds.length);
    else if (Input.tapIn(...bar.line)) {
      const [x0, , x1] = bar.line, x = Input.taps[0].x;
      this.jump(race.start + U.clamp((x - x0) / (x1 - x0), 0, 1) * (race.end - race.start));
    }
    if (m.back) { Sfx.blip(); if (this.back) Game.go(this.back); else closeReplayTab(); return; }
    // A replay tab: the first key or tap starts it.
    if (this.waiting && (m.fire || tapped)) { this.waiting = false; this.paused = false; m.fire = false; }
    if (m.fire) {
      Sfx.blip();
      if (this.ended) { this.jump(race.start); this.paused = false; } else this.paused = !this.paused;
    }
    if (m.left || m.right) this.jump(race.time + (m.right ? 1 : -1) * REPLAY.seek);
    if (m.up || m.down) this.speed = U.clamp(this.speed + (m.up ? 1 : -1), 0, REPLAY.speeds.length - 1);
    const sp = REPLAY.speeds[this.speed];
    if (!this.paused && !this.ended) {
      race.step(dt * sp, sp <= 2);
      // The race's song from GO, as it was heard.
      if (race.started && !this.song && sp <= 2) { this.song = true; Music.play(race.track.def.id); }
    } else {
      race.events.length = 0;
    }
    if (this.paused || this.ended || sp > 2) { if (this.song) { this.song = false; Music.stop(); } }
    if (this.audio) {
      this.audio.paused = this.paused || this.ended;
      this.audio.update();
    }
  }

  // Where the bar's parts are: [x0, y0, x1, y1].
  bar() {
    const y0 = SCREEN_H - 22, y1 = SCREEN_H;
    return { y0, back: [0, y0, 64, y1], play: [64, y0, 112, y1], line: [118, y0, 290, y1], time: [296, y0, 424, y1], speed: [426, y0, SCREEN_W, y1] };
  }

  draw(ctx) {
    const race = this.race, b = this.bar();
    Render.world(ctx, race);
    Render.hud(ctx, race);
    if (this.waiting) {
      UI.panel(ctx, 100, 196, 280, 36);
      UI.text(ctx, Input.phone ? 'TAP TO PLAY' : 'PRESS FIRE TO PLAY', SCREEN_W / 2, 210, 8, UI.blink() ? COL.title : COL.good);
    }
    const alpha = this.barAlpha();
    if (alpha <= 0) return;
    ctx.globalAlpha = alpha;
    ctx.fillStyle = 'rgba(8,10,24,0.82)';
    ctx.fillRect(0, b.y0, SCREEN_W, SCREEN_H - b.y0);
    ctx.fillStyle = 'rgba(255,255,255,0.18)';
    ctx.fillRect(0, b.y0, SCREEN_W, 1);
    const ty = b.y0 + 7;
    UI.text(ctx, this.back ? '< BACK' : '< CLOSE', 6, ty, 8, COL.text, 'left');
    UI.text(ctx, this.ended ? 'AGAIN' : this.paused ? 'PLAY' : '||', 89, ty, 8, COL.title);
    // The timeline: what's been watched, the player's laps, where we are.
    const [x0, , x1] = b.line, ly = b.y0 + 10, span = race.end - race.start || 1;
    const at = t => Math.round(x0 + U.clamp((t - race.start) / span, 0, 1) * (x1 - x0));
    Px.rect(ctx, x0, ly, x1 - x0, 2, 'rgba(255,255,255,0.25)');
    Px.rect(ctx, x0, ly, at(race.time) - x0, 2, COL.good);
    if (race.human) for (const t of race.human.comps) Px.rect(ctx, at(t), ly - 3, 1, 8, COL.text);
    if (race.start < 0) Px.rect(ctx, at(0), ly - 3, 1, 8, COL.dim);
    Px.rect(ctx, at(race.time) - 1, ly - 4, 3, 10, COL.title);
    const now = Math.max(0, race.time), total = Math.max(0, race.end);
    UI.text(ctx, U.formatTime(now) + '/' + U.formatTime(total), (b.time[0] + b.time[2]) / 2, ty, 8, COL.text);
    UI.text(ctx, 'X' + REPLAY.speeds[this.speed], (b.speed[0] + b.speed[2]) / 2, ty, 8, COL.title);
    // REPLAY (in a replay tab: whose, where and how fast), and on a keyboard
    // how to drive it, for the first seconds.
    const head = this.back ? 'REPLAY' : (this.rec.lap ? 'FASTEST LAP: ' : 'REPLAY: ') + (this.rec.player || 'A DRIVER').toUpperCase() + ' - ' + race.track.def.name
      + (this.rec.time ? ' - ' + U.formatTime(this.rec.time) : '');
    if (Math.floor(this.t * 2) % 2 === 0 || this.paused || !this.back) UI.text(ctx, head, SCREEN_W / 2, VIEW_TOP + 6, 8, COL.title);
    if (!Input.phone && this.t < REPLAY.hide && !this.waiting) {
      UI.text(ctx, 'SPACE: PAUSE  LEFT/RIGHT: ' + REPLAY.seek + ' S  UP/DOWN: SPEED  ESC: BACK', SCREEN_W / 2, b.y0 - 12, 8, COL.dim);
    }
    ctx.globalAlpha = 1;
  }
}
