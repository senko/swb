'use strict';

// ---------------------------------------------------------------------------
// Online records: fastest laps and race times per track, kept by
// api/records.php (adapted from Drive Challenge). Every call fails quietly:
// from file://, on a static server or offline, the game simply has no
// records to show.
// ---------------------------------------------------------------------------
const Records = {
  URL: 'api/records.php',
  data: null,
  state: 'idle',     // idle | loading | ready | failed
  // This device's player note from the server (its own: a player's devices
  // are noted apart): struggling players get the
  // hidden catch-up and driving aids from the start of every race. Kept
  // across reloads of the tables; never shown. `won`: the tracks this device
  // has won a race on, in the order first won, and `played`: those it raced
  // before 0.23.0 (both open TIME ATTACK: Game.modeOpen). `name`, `named`:
  // the name the server keeps (Profile.adopt takes it when chosen later);
  // `id`, only when this browser's UUID was merged into another (Profile.become).
  me: { struggling: false, won: [], played: [] },

  load() {
    this.state = 'loading';
    // The server marks this device's rows (`mine`) instead of sending out
    // everyone's UUID; it goes in a header, not the address, to stay out of logs.
    fetch(this.URL, { cache: 'no-store', headers: { 'X-Player': Profile.id, 'X-Device': Profile.device } })
      .then(r => (r.ok ? r.json() : Promise.reject(r.status)))
      .then(d => {
        if (d.version !== RECORDS_VERSION) throw new Error('records version ' + d.version);
        this.data = d;
        if (d.me) { this.me = d.me; Profile.become(d.me.id); Profile.adopt(d.me.name, d.me.named); }
        this.state = 'ready';
      })
      .catch(() => { this.state = 'failed'; });
  },

  // entries: [{kind: 'lap'|'race', track, car, value, touch}]; race: a finished
  // race's summary for the player notes ({track, time, place, help, assisted,
  // touch}), or null. `done` gets the server's results ([{kind, track, rank,
  // improved, cheer}]) and the achievements earned since the last race
  // ([{name, n}]); it is not called when the submission fails. `closed` gets
  // why the control panel's switches turned it away (Status: 'maintenance',
  // 'track' or 'attack'); other failures stay quiet.
  submit(entries, race, done, closed) {
    if ((!entries.length && !race) || location.protocol === 'file:') return;
    fetch(this.URL, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(Object.assign({ version: RECORDS_VERSION, uuid: Profile.id, device: Profile.device, name: Profile.name, named: Profile.named, entries },
        race ? { race } : {})),
    })
      .then(r => r.json().catch(() => ({})).then(d => [r.ok, d]))
      .then(([ok, d]) => {
        if (d.status) Status.set(d.status);
        if (!ok) { if (d.closed && closed) closed(d.closed); return; }
        this.data = null;           // tables changed; reload on the next visit
        this.state = 'idle';
        if (d.me) { this.me = d.me; Profile.become(d.me.id); Profile.adopt(d.me.name, d.me.named); }
        if (done) done(d.results || [], d.feats || []);
      })
      .catch(() => {});
  },

  // A race left after GO without finishing it (quit, restarted, the tab
  // closed): how long was driven and the laps completed ({track, mode, time,
  // laps}), for the driving time and laps on the Profile page. Fire and
  // forget; `keepalive` lets it go out while the page closes.
  unfinished(u) {
    if (location.protocol === 'file:') return;
    try {
      fetch(this.URL, {
        method: 'POST',
        keepalive: true,
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ version: RECORDS_VERSION, uuid: Profile.id, device: Profile.device, name: Profile.name, named: Profile.named,
          entries: [], unfinished: u }),
      }).catch(() => {});
    } catch (e) { /* a page closing may refuse it */ }
  },
};

// ---------------------------------------------------------------------------
// The control panel's switches (api/status.php, set on the admin page's
// Control tab): maintenance (no racing: the title shows `message` instead of
// the menu), the tracks switched off (`off`: left out of the game), Time
// Attack (`attack`) and the tracks' winter dress (`winter`, since 0.31.0).
// The server refuses what they close. Until it answers
// (offline, file://, a static server) everything is on.
// ---------------------------------------------------------------------------
const Status = {
  URL: 'api/status.php',
  maintenance: false,
  message: '',
  off: [],
  attack: true,
  winter: 'auto',       // the tracks' winter dress: auto (the calendar), off or full (since 0.31.0)
  ghost: false,         // the Time Attack ghost (since 0.34.0), off until the server says so
  checked: -Infinity,   // performance.now() of the last check
  busy: false,

  check() {
    this.checked = performance.now();
    if (this.busy || location.protocol === 'file:') return;
    this.busy = true;
    fetch(this.URL, { cache: 'no-store' })
      .then(r => (r.ok ? r.json() : Promise.reject(r.status)))
      .then(d => this.set(d))
      .catch(() => {})
      .finally(() => { this.busy = false; });
  },

  // Check again once `seconds` have passed since the last time.
  poll(seconds) {
    if (performance.now() - this.checked > seconds * 1000) this.check();
  },

  set(d) {
    if (!d || typeof d !== 'object') return;
    this.maintenance = d.maintenance === true;
    this.message = typeof d.message === 'string' ? d.message : '';
    this.off = Array.isArray(d.off) ? d.off.filter(id => typeof id === 'string') : [];
    this.attack = d.attack !== false;
    this.winter = ['off', 'full'].includes(d.winter) ? d.winter : 'auto';
    this.ghost = d.ghost === true;
  },

  trackOn(id) { return !this.off.includes(id); },
};
