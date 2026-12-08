'use strict';

// ---------------------------------------------------------------------------
// The Time Attack ghost (since 0.34.0): the player's best Time Attack lap on a
// track, recorded GHOST.hz times a second (position, height, heading) and
// played back, white (since 0.34.1), half-transparent, silent and unlit, from
// the start of every lap.
// It is only drawn: never one of the race's cars, so nothing can touch it and
// the race, its timing and records never see it.
//
// Saved in this browser per track, with the track's layout signature and the
// records version, so a ghost from another version of a track is never shown.
// Shown when the control panel's Ghost switch is on (Status.ghost), or with
// ?ghost (testing; it also records laps driven on autopilot).
//
// Shared (since 0.35.0): the best lap is also sent to the server (api/ghost.php,
// `share`), which keeps each player's best Time Attack lap per track once it
// matches a lap time the records took. A Time Attack can then chase YOUR GHOST
// or the FASTEST one (`pick`, chosen on the RACE row): the quickest lap the
// server has for this version of the track, or your own where that's quicker.
// ---------------------------------------------------------------------------
const Ghost = {
  KEY: 'super-on-and-off-road.ghost.',
  PICK_KEY: 'super-on-and-off-road.ghost-pick',
  URL: 'api/ghost.php',
  forced: false,
  best: {},        // track id -> { time, data: Int16Array } (loaded or set this session)
  top: {},         // track id -> the server's fastest { name, time, data } or null (fetched each Time Attack)
  pick: 'mine',    // which ghost a Time Attack shows: 'mine' | 'fastest'

  on() { return this.forced || Status.ghost; },

  loadPick() {
    try { this.pick = localStorage.getItem(this.PICK_KEY) === 'fastest' ? 'fastest' : 'mine'; } catch (e) { /* storage blocked */ }
  },
  choose(pick) {
    this.pick = pick === 'fastest' ? 'fastest' : 'mine';
    try { localStorage.setItem(this.PICK_KEY, this.pick); } catch (e) { /* ignore */ }
  },

  // Int16 samples to base64 and back (as stored and as sent).
  encode(data) {
    const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    let bin = '';
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin);
  },
  decode(b64) {
    const bin = atob(b64), bytes = new Uint8Array(bin.length & ~1);
    for (let i = 0; i < bytes.length; i++) bytes[i] = bin.charCodeAt(i);
    return new Int16Array(bytes.buffer);
  },

  // A short signature of what a lap is driven over: the layout and the
  // records version (a physics change bumps it).
  sig(track) {
    const d = track.def, s = JSON.stringify([RECORDS_VERSION, d.points, d.features, d.width, d.shore || null]);
    let h = 2166136261;
    for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
    return (h >>> 0).toString(36);
  },

  // The best lap kept for this track, or null.
  load(track) {
    const id = track.def.id;
    if (id in this.best) return this.best[id];
    let g = null;
    try {
      const o = JSON.parse(localStorage.getItem(this.KEY + id) || 'null');
      if (o && o.sig === this.sig(track) && o.hz === GHOST.hz && typeof o.time === 'number' && typeof o.data === 'string') {
        g = { time: o.time, data: this.decode(o.data) };
      }
    } catch (e) { /* storage blocked or a bad entry: no ghost */ }
    this.best[id] = g;
    return g;
  },

  // A lap just driven: kept (and saved) if it beats the ghost.
  offer(track, time, samples) {
    const g = this.load(track);
    if (!samples.length || (g && g.time <= time)) return false;
    const data = new Int16Array(samples);
    this.best[track.def.id] = { time, data };
    try {
      localStorage.setItem(this.KEY + track.def.id, JSON.stringify({ sig: this.sig(track), hz: GHOST.hz, time, data: this.encode(data) }));
    } catch (e) { /* storage full or blocked: kept for this session */ }
    return true;
  },

  // Sends this browser's best lap on a track to the server, once (the entry
  // is then marked `shared`). The server keeps it only if it is a Time Attack
  // lap the records took (the same time, on the lap board) and the player's
  // best; any answer marks it, a failure (offline, closed) leaves it for later.
  share(track) {
    if (location.protocol === 'file:' || typeof Profile === 'undefined') return;
    const key = this.KEY + track.def.id;
    let o;
    try { o = JSON.parse(localStorage.getItem(key) || 'null'); } catch (e) { return; }
    if (!o || o.shared || o.sig !== this.sig(track) || o.hz !== GHOST.hz) return;
    fetch(this.URL, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ version: RECORDS_VERSION, uuid: Profile.id, track: track.def.id, sig: o.sig, hz: o.hz,
        time: +o.time.toFixed(2), data: o.data }),
    })
      .then(r => r.json().catch(() => ({})).then(d => [r.ok, d]))
      .then(([ok, d]) => {
        if (d.status) Status.set(d.status);
        if (!ok) return;
        const now = JSON.parse(localStorage.getItem(key) || 'null');
        // Only the lap that was sent (a better one may have come since).
        if (now && now.time === o.time) localStorage.setItem(key, JSON.stringify(Object.assign(now, { shared: true })));
      })
      .catch(() => {});
  },

  // The fastest ghost the server has for this version of the track, into
  // this.top (null for none; kept from before while it's asked again).
  fetchTop(track) {
    const id = track.def.id;
    if (location.protocol === 'file:') { this.top[id] = null; return; }
    fetch(this.URL + '?track=' + encodeURIComponent(id) + '&sig=' + this.sig(track), { cache: 'no-store' })
      .then(r => (r.ok ? r.json() : Promise.reject(r.status)))
      .then(d => {
        const g = d && d.ghost;
        this.top[id] = g && typeof g.data === 'string' && g.hz === GHOST.hz && typeof g.time === 'number'
          ? { name: String(g.name || ''), time: g.time, data: this.decode(g.data) } : null;
      })
      .catch(() => { if (!(id in this.top)) this.top[id] = null; });
  },

  // The ghost a Time Attack shows: your own best, or with FASTEST picked the
  // quicker of yours and the server's fastest (named, for the label).
  chosen(track) {
    const mine = this.load(track);
    if (this.pick !== 'fastest') return mine;
    const top = this.top[track.def.id];
    if (top && (!mine || top.time < mine.time)) return top;
    return mine ? Object.assign({ name: Profile.name }, mine) : null;
  },

  // One sample of a car: x, y and height in 1/GHOST.scale units, the heading
  // in 1/10000 radians.
  sample(car) {
    const q = v => U.clamp(Math.round(v * GHOST.scale), -32768, 32767);
    return [q(car.x), q(car.y), q(car.z), Math.round(wrapAngle(car.a) * 10000)];
  },

  // Where the ghost is `t` seconds into its lap: { x, y, z, a }, or null once
  // its lap is over.
  at(g, t) {
    const n = g.data.length / 4, f = t * GHOST.hz, i = Math.floor(f);
    if (t < 0 || i >= n - 1) return null;
    const k = f - i, d = g.data, a = i * 4, b = a + 4, s = GHOST.scale;
    const ha = d[a + 3] / 10000, hb = d[b + 3] / 10000;
    return {
      x: U.lerp(d[a], d[b], k) / s, y: U.lerp(d[a + 1], d[b + 1], k) / s, z: U.lerp(d[a + 2], d[b + 2], k) / s,
      a: ha + wrapAngle(hb - ha) * k,
    };
  },
};

// Records the player's laps in a Time Attack, offers each one finished to
// the ghost, and puts the ghost where it is now (race.ghost, for the renderer).
class GhostRun {
  constructor(race) {
    this.race = race;
    this.rec = race.alone && race.human && (!race.autopilot || Ghost.forced);
    this.samples = [];
    this.laps = 0;
    if (this.rec && typeof Sprites !== 'undefined') {
      // The white car, built now rather than when the ghost first appears.
      Sprites.ghost(race.track.def.vehicle);
      // A lap kept here but never sent (driven before 0.35.0, or offline) goes now;
      // the fastest ghost is asked for afresh.
      Ghost.share(race.track);
      if (Ghost.on() && Ghost.pick === 'fastest') Ghost.fetchTop(race.track);
    }
  }

  update() {
    const race = this.race, me = race.human;
    if (!race.alone || !me) return;
    if (this.rec && race.started) {
      // A lap just counted: what was recorded is that lap.
      if (me.lapTimes.length > this.laps) {
        this.laps = me.lapTimes.length;
        Ghost.offer(race.track, me.lapTimes[this.laps - 1], this.samples);
        this.samples = [];
      }
      if (!me.finished) {
        const k = Math.floor((race.time - me.lapStart) * GHOST.hz);
        while (this.samples.length / 4 <= k) this.samples.push(...Ghost.sample(me));
      }
    }
    const g = Ghost.on() && race.started && !me.finished ? Ghost.chosen(race.track) : null;
    const at = g ? Ghost.at(g, race.time - me.lapStart) : null;
    // The fastest ghost carries its driver's name (the renderer writes it over the car).
    race.ghost = at && g.name ? Object.assign(at, { name: g.name }) : at;
  }
}
