'use strict';

// ---------------------------------------------------------------------------
// Screens: title (with a demo race behind it), records, the race and the
// results, and watching (the phone's spectator loop).
// Each screen has update(dt) and draw(ctx); Game.go() switches with a fade.
// ---------------------------------------------------------------------------
const COL = {
  title: '#ffe040',
  text: '#ffffff',
  dim: '#9aa4b4',
  bad: '#ff6050',
  good: '#60f060',
  panel: 'rgba(8,10,24,0.78)',
};

const Game = {
  screen: null,
  next: null,
  fade: 0,          // 0 = clear, 1 = black
  fadeDir: 0,
  time: 0,
  tracks: [],
  trackIndex: 0,
  track: null,
  help: 0,          // the computer drivers' hidden catch-up (Race.catchUp), kept between races
  mode: 0,          // the kind of race (MODES), remembered on this device
  testTrack: -1,    // the track ?track= picked: in the game even where it's switched off (testing)

  // A track is in the game unless the control panel switched it off (Status).
  trackOn(i) { return i === this.testTrack || Status.trackOn(TRACKS[i].id); },

  // The next track on from i going dir (±1), round the list; i where no other is.
  stepTrack(i, dir) {
    for (let k = 1; k <= TRACKS.length; k++) {
      const j = U.mod(i + dir * k, TRACKS.length);
      if (this.trackOn(j)) return j;
    }
    return i;
  },

  // The tracks in the game, as indexes in order.
  onTracks() { return TRACKS.map((t, i) => i).filter(i => this.trackOn(i)); },

  // The track after this one (not round to the first): null after the last.
  nextTrack() {
    for (let j = this.trackIndex + 1; j < TRACKS.length; j++) if (this.trackOn(j)) return j;
    return null;
  },

  // A kind of race is offered unless the control panel switched it off.
  modeOn(i) { return MODES[i].id !== 'attack' || Status.attack; },

  // What the RACE row offers, in order: [mode index, ghost pick or null]. While
  // the ghost is on (since 0.35.0), Time Attack comes twice: against your own
  // ghost and against the fastest (Ghost.pick).
  get choices() {
    const out = [];
    MODES.forEach((m, i) => {
      if (!this.modeOn(i)) return;
      if (m.id === 'attack' && Ghost.on()) out.push([i, 'mine'], [i, 'fastest']);
      else out.push([i, null]);
    });
    return out;
  },
  get modesOn() { return this.choices.length; },

  // The ghost the RACE row shows for the kind chosen ('YOUR GHOST', …), or null.
  get ghostLabel() {
    return MODES[this.kind].id === 'attack' && Ghost.on() ? (Ghost.pick === 'fastest' ? 'FASTEST GHOST' : 'YOUR GHOST') : null;
  },

  // The kind chosen, or a plain race while it's switched off (the choice is kept).
  get kind() { return this.modeOn(this.mode) ? this.mode : 0; },

  // The next choice on the RACE row, going dir (±1): the kind of race, and
  // for Time Attack with the ghost on, which ghost.
  stepMode(dir) {
    const c = this.choices;
    if (!c.length) return;
    const at = Math.max(0, c.findIndex(([i, p]) => i === this.kind && (p === null || p === Ghost.pick)));
    const [i, p] = c[U.mod(at + dir, c.length)];
    this.pickMode(i);
    if (p) Ghost.choose(p);
  },

  // The kind of race the RACE row starts, remembered for the next visit.
  pickMode(i) {
    this.mode = U.mod(i, MODES.length);
    try { localStorage.setItem('super-on-and-off-road.mode', MODES[this.mode].id); } catch (e) { /* ignore */ }
  },

  // TIME ATTACK (a mode with `unlock`) opens track by track: winning a new
  // track opens the one first won before it, and every track is open once
  // all are won ("win two to unlock one"; all the tracks switched on). Tracks
  // a player had raced before 0.23.0 stay open (Records.me.played).
  modeOpen(i, track = this.track.def.id) {
    if (!MODES[i].unlock || (Records.me.played || []).includes(track)) return true;
    const won = this.wins(), at = won.indexOf(track);
    return at >= 0 && (at < won.length - 1 || TRACKS.every(t => !Status.trackOn(t.id) || won.includes(t.id)));
  },

  // What it takes to open a locked track.
  unlockHint(track = this.track.def.id) {
    return this.wins().includes(track) ? 'WIN ANOTHER TRACK TO UNLOCK!' : 'WIN THIS TRACK TO UNLOCK!';
  },

  // The tracks won, in the order first won: the server's (Records.me.won),
  // then this device's own newer ones (offline, or not yet sent).
  wins() {
    let mine = [];
    try { mine = JSON.parse(localStorage.getItem('super-on-and-off-road.won') || '[]'); } catch (e) { /* storage blocked */ }
    const won = (Records.me.won || []).slice();
    for (const t of Array.isArray(mine) ? mine : []) if (!won.includes(t)) won.push(t);
    return won;
  },

  noteWin(track) {
    const won = this.wins();
    if (won.includes(track)) return;
    won.push(track);
    try { localStorage.setItem('super-on-and-off-road.won', JSON.stringify(won)); } catch (e) { /* ignore */ }
  },

  loadMode() {
    let id = null;
    try { id = localStorage.getItem('super-on-and-off-road.mode'); } catch (e) { /* storage blocked */ }
    this.mode = Math.max(0, MODES.findIndex(m => m.id === id));
  },

  // The kind of race a race starts with: a plain race where the chosen kind
  // is locked on this track or switched off.
  get modeIndex() { return this.modeOpen(this.kind) ? this.kind : 0; },
  get modeId() { return MODES[this.modeIndex].id; },

  // Tracks are built the first time they are picked, and their cars' sprites
  // finished if the background build hasn't got to them yet.
  pickTrack(i) {
    this.trackIndex = U.mod(i, TRACKS.length);
    if (!this.tracks[this.trackIndex]) this.tracks[this.trackIndex] = new Track(TRACKS[this.trackIndex]);
    Sprites.ensure(TRACKS[this.trackIndex].vehicle);
    this.track = this.tracks[this.trackIndex];
  },

  go(screen) {
    this.next = screen;
    this.fadeDir = 1;
  },

  update(dt) {
    this.time += dt;
    if (this.fadeDir) {
      this.fade = U.clamp(this.fade + this.fadeDir * dt * 4, 0, 1);
      if (this.fadeDir > 0 && this.fade >= 1) {
        if (this.screen.leave) this.screen.leave();
        this.screen = this.next;
        this.next = null;
        if (this.screen.enter) this.screen.enter();
        this.fadeDir = -1;
      } else if (this.fadeDir < 0 && this.fade <= 0) {
        this.fadeDir = 0;
      }
      if (this.fadeDir > 0) return; // no input while fading out
    }
    this.screen.update(dt);
  },

  draw(ctx) {
    this.screen.draw(ctx);
    if (this.fade > 0) {
      ctx.fillStyle = 'rgba(0,0,0,' + this.fade + ')';
      ctx.fillRect(0, 0, SCREEN_W, SCREEN_H);
    }
  },
};

const UI = {
  text(ctx, str, x, y, size, color, align) {
    Render.text(ctx, str, x, y, size, color, align);
  },

  panel(ctx, x, y, w, h) {
    ctx.fillStyle = COL.panel;
    ctx.fillRect(x, y, w, h);
    ctx.fillStyle = 'rgba(255,255,255,0.18)';
    ctx.fillRect(x, y, w, 1);
    ctx.fillRect(x, y + h - 1, w, 1);
  },

  // A big tappable box for phones: a 16px label, and a value under it.
  button(ctx, x, y, w, h, label, value, on) {
    ctx.fillStyle = on ? 'rgba(60,52,8,0.85)' : 'rgba(8,10,24,0.82)';
    ctx.fillRect(x, y, w, h);
    ctx.fillStyle = on ? COL.title : 'rgba(255,255,255,0.35)';
    ctx.fillRect(x, y, w, 1);
    ctx.fillRect(x, y + h - 1, w, 1);
    ctx.fillRect(x, y, 1, h);
    ctx.fillRect(x + w - 1, y, 1, h);
    const ly = value ? y + 6 : y + Math.floor((h - 16) / 2);
    UI.text(ctx, label, x + w / 2, ly, 16, on ? COL.title : COL.text);
    if (value) UI.text(ctx, value, x + w / 2, y + h - 13, 8, COL.good);
  },

  logo(ctx, x, y) {
    const lines = [['SUPER', 16, '#ffffff'], ['ON-AND-OFF', 24, '#ffffff'], ['ROAD', 32, '#ffd030']];
    let yy = y;
    for (const [word, size, color] of lines) {
      Px.text(ctx, word, x + 3, yy + 3, size, '#000000');
      Px.text(ctx, word, x, yy + 1, size, '#a01818');
      Px.text(ctx, word, x, yy, size, color);
      yy += size + 4;
    }
  },

  blink() {
    return Math.floor(Game.time * 3) % 2 === 0;
  },
};

// ---- title -----------------------------------------------------------------
// A menu over the demo race: race, choose the track (left/right on any row
// but RACE), rename the driver, see the high scores, open the Almanac. The
// RACE row is also the kind of race (MODES): left and right on it change it,
// and it reads RACE, TIME ATTACK, … The cursor starts on the track row, so
// left/right/fire at once still picks a track and races. On a phone: big
// buttons for a thumb, two by three: race (its ends, or a swipe on it, change
// the kind), the track, the driver (typed into a hidden text field, for the
// soft keyboard), the high scores and the sound levels, and a slim one across
// under them for the Almanac and the Profile page, side by side.
const TITLE_ITEMS = ['RACE', 'TRACK', 'DRIVER', 'HIGH SCORES', 'ALMANAC', 'PROFILE'];
const PHONE_ITEMS = ['RACE', 'TRACK', 'DRIVER', 'HIGH SCORES', 'SOUND', 'MUSIC', 'ALMANAC', 'PROFILE'];
const MODE_END = 56;   // a tap this near either end of the phone's RACE button changes the kind

// The Almanac (almanac/, next to the game) and the Profile page (the site's
// player panel, ../players/: name, bests, linking devices): in a new tab, so
// the game stays as it is, when the browser allows one (after a key or a
// tap); otherwise in this tab (a gamepad press doesn't count as a click).
// Both link back.
const PAGES = { ALMANAC: 'almanac/', PROFILE: '../players/' };
// The year-end Wrapped (the Profile page's wrapped/, since 0.30.0): from 7
// December to the end of January PROFILE says so, and goes straight to it.
function yearHint(d = new Date()) {
  if (d.getMonth() === 11 && d.getDate() >= 7) return 'YOUR ' + d.getFullYear() + '!';
  if (d.getMonth() === 0) return 'YOUR ' + (d.getFullYear() - 1) + '!';
  return null;
}
function pageUrl(item) {
  return item === 'PROFILE' && yearHint() ? PAGES.PROFILE + 'wrapped/' : PAGES[item];
}
function openPage(url) {
  if (!window.open(url, '_blank')) location.href = url;
}

// The hidden text field a phone types its name into.
function nameField() {
  let f = document.getElementById('name');
  if (f) return f;
  f = document.createElement('input');
  Object.assign(f, { id: 'name', type: 'text', maxLength: NAME_MAX, autocomplete: 'off', spellcheck: false });
  f.setAttribute('autocapitalize', 'characters');
  f.setAttribute('enterkeyhint', 'done');
  document.body.appendChild(f);
  return f;
}

// Full screen and landscape where the browser allows it (Android); iPhones
// keep the address bar.
function goFullscreen() {
  try {
    const el = document.documentElement;
    if (!el.requestFullscreen || document.fullscreenElement) return;
    el.requestFullscreen({ navigationUI: 'hide' })
      .then(() => screen.orientation && screen.orientation.lock && screen.orientation.lock('landscape'))
      .catch(() => {});
  } catch (e) { /* not allowed */ }
}

// The presentation view (undocumented, for showing the game off): P on the
// title or the results hides the menu and the HUD, leaving the track and the
// cars racing; P or Esc brings them back. Meanwhile the menu takes no keys.
// Returns whether the screen is in it (or just left it: that key is spent).
function presenting(screen) {
  if (Input.phone) return false;
  if (Input.key('KeyP') || (screen.present && Input.key('Escape'))) {
    screen.present = !screen.present;
    return true;
  }
  return !!screen.present;
}

class TitleScreen {
  constructor() {
    this.sel = Input.phone ? 0 : 1;   // RACE on a phone, the track row otherwise
    this.edit = null;     // { text, error } while renaming
    this.newDemo();
  }

  enter() {
    Music.play('title');
    // The tables, and with them this device's player note (Records.me), and
    // the control panel's switches.
    if (Records.state === 'idle') Records.load();
    Status.check();
    // The soft keyboard only opens from inside the tap itself.
    // A tap on the DRIVER row opens it; a tap anywhere else closes it.
    Input.onTap = p => {
      if (!Input.phone) return;
      const i = this.items.indexOf('DRIVER'), [x0, y0, x1, y1] = this.box(i);
      const onRow = p.x >= x0 && p.x < x1 && p.y >= y0 && p.y < y1;
      if (this.edit && this.edit.field) { if (!onRow) this.edit.field.blur(); }
      else if (onRow && !this.edit) { this.sel = i; this.startEdit(); }
    };
  }

  // Rename the driver. On a phone the name goes into the hidden text field
  // (the soft keyboard types there); leaving the field keeps the name.
  startEdit() {
    this.edit = { text: Profile.name, error: null };
    Input.typing = true;
    if (!Input.phone) return;
    const f = this.edit.field = nameField();
    f.value = Profile.name;
    f.onblur = () => {
      const e = this.edit;
      if (!e || e.field !== f) return;
      if (!Profile.problem(e.text)) { Profile.rename(e.text); Sfx.select(); }
      this.edit = null;
    };
    f.focus();
    f.setSelectionRange(f.value.length, f.value.length);
  }

  newDemo() {
    this.demo = new Race({ track: Game.track, attract: true });
    // Let the field get going before we show it.
    for (let i = 0; i < 60 * 5; i++) this.demo.update(1 / 60, null);
  }

  update(dt) {
    // Only the crowd on the title; the audio may start with the first key.
    if (!this.audio && Sfx.ctx) this.audio = new RaceAudio(this.demo, { crowdOnly: true });
    this.demo.update(dt, null);
    if (this.audio) this.audio.update();
    if (this.demo.cars.every(c => c.finished)) {
      this.newDemo();
      if (this.audio) this.audio.race = this.demo;
    }
    // The control panel's switches, checked every minute here (more often
    // during maintenance, to open again soon after it). A track switched off
    // gives way to the next one on; maintenance shows its message, no menu.
    Status.poll(Status.maintenance ? 20 : 60);
    if (!Game.trackOn(Game.trackIndex)) this.switchTrack(1);
    if (Status.maintenance) {
      if (this.edit) { const f = this.edit.field; this.edit = null; if (f) f.blur(); }
      Input.typing = false;
      return;
    }
    if (this.edit) return this.updateEdit();
    if (presenting(this)) return;

    const items = this.items, m = Input.menu(), race = items.indexOf('RACE');
    this.sel = Math.min(this.sel, items.length - 1);
    // A tap on a row chooses it; on the track row, the left half goes back;
    // on the phone's RACE button, its ends change the kind of race.
    let mode = 0;
    items.forEach((item, i) => {
      const [x0, y0, x1, y1] = this.box(i);
      if (!Input.tapIn(x0, y0, x1, y1) || item === 'DRIVER') return;   // DRIVER: onTap
      this.sel = i;
      const x = Input.taps[0].x;
      if (item === 'TRACK') m[x < (x0 + x1) / 2 ? 'left' : 'right'] = true;
      else if (item === 'RACE' && Input.phone && Game.modesOn > 1 && x < x0 + MODE_END) mode = -1;
      else if (item === 'RACE' && Input.phone && Game.modesOn > 1 && x >= x1 - MODE_END) mode = 1;
      else m.fire = true;
    });
    if (m.up) { this.sel = U.mod(this.sel - 1, items.length); Sfx.blip(); }
    if (m.down) { this.sel = U.mod(this.sel + 1, items.length); Sfx.blip(); }
    // Left and right change the kind of race on the RACE row (on a phone: a
    // swipe that starts on its button), the track anywhere else (there too
    // while only one kind of race is on).
    if (!mode && Game.modesOn > 1 && (m.left || m.right) && (Input.phone ? Input.swipedFrom(...this.box(race)) : this.sel === race)) {
      mode = m.right ? 1 : -1;
    }
    if (mode) {
      Sfx.blip();
      Game.stepMode(mode);
    } else if (m.left || m.right) {
      Sfx.blip();
      this.switchTrack(m.right ? 1 : -1);
    } else if (m.fire && this.locked && (items[this.sel] === 'RACE' || items[this.sel] === 'TRACK')) {
      Sfx.beep(196, 0.15);   // locked on this track: the title says how to open it
    } else if (m.fire) {
      Sfx.select();
      const item = items[this.sel];
      if (item === 'DRIVER') this.startEdit();
      else if (item === 'HIGH SCORES') Game.go(new RecordsScreen());
      else if (PAGES[item]) openPage(pageUrl(item));
      else if (item === 'SOUND') Sfx.cycle();
      else if (item === 'MUSIC') Music.cycle();
      else { if (Input.phone) goFullscreen(); Game.go(new RaceScreen()); }   // RACE, or fire on the track row
    }
    Input.typing = !!this.edit;
  }

  // Choose the next track on, going dir (±1); the demo behind the title
  // switches with it, and the sound (rain and sheep come with the Highlands).
  switchTrack(dir) {
    Game.pickTrack(Game.stepTrack(Game.trackIndex, dir));
    this.newDemo();
    if (this.audio) { this.audio.stop(); this.audio = new RaceAudio(this.demo, { crowdOnly: true }); }
  }

  get items() { return Input.phone ? PHONE_ITEMS : TITLE_ITEMS; }

  // The chosen kind of race is locked on this track: shown greyed, with how to open it.
  get locked() { return !Game.modeOpen(Game.kind); }

  rowY(i) { return 156 + i * 12; }

  // Where item i can be tapped: [x0, y0, x1, y1]. On a phone, the buttons.
  box(i) {
    if (!Input.phone) { const y = this.rowY(i); return [80, y - 2, 400, y + 10]; }
    if (PHONE_ITEMS[i] === 'ALMANAC') return [24, 242, 236, 266];
    if (PHONE_ITEMS[i] === 'PROFILE') return [244, 242, 456, 266];
    const x = 24 + (i % 2) * 220, y = 104 + (i >> 1) * 46;
    return [x, y, x + 212, y + 40];
  }

  // Type on the keyboard, or build the name a letter at a time with the
  // arrows / d-pad: up and down change the last letter, right adds one,
  // left deletes one.
  updateEdit() {
    const e = this.edit, pad = Input.padMenu();
    if (e.field) return this.updateField();
    let text = e.text;
    for (const c of Input.typed) {
      const ch = c.toUpperCase();
      if (NAME_CHARS.includes(ch) && text.length < NAME_MAX) text += ch;
    }
    if (Input.key('Backspace') || Input.key('ArrowLeft') || pad.left) text = text.slice(0, -1);
    if ((Input.key('ArrowRight') || pad.right) && text.length < NAME_MAX) text += 'A';
    const step = (Input.key('ArrowUp') || pad.up ? 1 : 0) - (Input.key('ArrowDown') || pad.down ? 1 : 0);
    if (step) {
      if (!text) text = step > 0 ? ' ' : 'A';
      const k = NAME_CHARS.indexOf(text[text.length - 1]);
      text = text.slice(0, -1) + NAME_CHARS[U.mod(k + step, NAME_CHARS.length)];
    }
    if (text !== e.text) { e.text = text; e.error = null; Sfx.blip(); }

    if (Input.key('Escape') || pad.back) {
      this.edit = null;
      Sfx.blip();
    } else if (Input.key('Enter') || Input.key('NumpadEnter') || pad.fire) {
      e.error = Profile.problem(text);
      if (e.error) Sfx.beep(150, 0.25);
      else { Profile.rename(text); this.edit = null; Sfx.select(); }
    }
    Input.typing = !!this.edit;
  }

  // The phone's name field: the text is whatever the field holds, in the
  // characters a name may have. Done (Enter) checks it; leaving the field
  // (a tap anywhere) keeps it if it's good.
  updateField() {
    const e = this.edit, f = e.field;
    const text = f.value.toUpperCase().split('').filter(c => NAME_CHARS.includes(c)).join('').slice(0, NAME_MAX);
    if (f.value !== text) f.value = text;
    if (text !== e.text) { e.text = text; e.error = null; Sfx.blip(); }
    if (Input.key('Escape')) {
      this.edit = null;
      f.blur();
    } else if (Input.key('Enter') || Input.key('NumpadEnter')) {
      e.error = Profile.problem(text);
      if (e.error) Sfx.beep(150, 0.25);
      else f.blur();
    }
    Input.typing = !!this.edit;
  }

  leave() {
    Input.onTap = null;
    if (this.edit && this.edit.field) { this.edit = null; nameField().blur(); }
    Input.typing = false;
    if (this.audio) this.audio.stop();
  }

  draw(ctx) {
    Render.world(ctx, this.demo);
    if (this.present) return;
    Render.hud(ctx, this.demo);
    if (Status.maintenance) return this.drawMaintenance(ctx);
    if (Input.phone) return this.drawPhone(ctx);
    UI.panel(ctx, 80, 56, 320, 208);
    UI.logo(ctx, SCREEN_W / 2, 66);
    const values = {
      TRACK: '<  ' + Game.track.def.name + '  >',
      DRIVER: this.edit ? this.edit.text + (UI.blink() ? '_' : ' ') : Profile.name,
      SOUND: VOLUME_STEPS[Sfx.vol][0],
      MUSIC: VOLUME_STEPS[Music.vol][0],
      ALMANAC: 'ACHIEVEMENTS, MAPS',
      PROFILE: yearHint() || 'BESTS, DEVICES',
    };
    const year = yearHint();
    this.items.forEach((item, i) => {
      const y = this.rowY(i), on = i === this.sel;
      const c = on ? COL.title : COL.text;
      if (item === 'RACE') {
        // The kind of race, with arrows while it can be changed.
        const name = MODES[Game.kind].name, ghost = Game.ghostLabel;
        UI.text(ctx, on && Game.modesOn > 1 ? '< ' + name + ' >' : (on ? '> ' : '  ') + name, 112, y, 8, this.locked ? COL.dim : c, 'left');
        if (ghost) UI.text(ctx, ghost, 300, y, 8, this.locked ? COL.dim : on ? c : COL.good);
      } else if (values[item]) {
        UI.text(ctx, (on ? '> ' : '  ') + item, 112, y, 8, c, 'left');
        UI.text(ctx, values[item], 300, y, 8, (this.edit && item === 'DRIVER') || (item === 'PROFILE' && year) ? COL.good : PAGES[item] && !on ? COL.dim : c);
      } else {
        UI.text(ctx, (on ? '> ' : '  ') + item, 112, y, 8, c, 'left');
      }
    });
    let help = (this.items[this.sel] === 'RACE' && Game.modesOn > 1 ? 'LEFT/RIGHT: MODE' : 'LEFT/RIGHT: TRACK') + '  M: MUSIC  N: SOUND';
    if (this.edit) help = this.edit.error || 'TYPE A NAME  ENTER: OK  ESC: CANCEL';
    if (this.locked && !this.edit) { UI.text(ctx, Game.unlockHint(), SCREEN_W / 2, 234, 8, UI.blink() ? COL.title : COL.good); help = null; }
    if (help) UI.text(ctx, help, SCREEN_W / 2, 234, 8, this.edit && this.edit.error ? COL.bad : COL.dim);
    UI.text(ctx, 'ARROWS/WASD  ENTER/SPACE  L: LOOKS', SCREEN_W / 2, 248, 8, COL.dim);
    UI.text(ctx, 'V' + VERSION, SCREEN_W - 4, SCREEN_H - 10, 8, COL.dim, 'right');
  }

  // Maintenance (the control panel's switch): the attract race behind, and in
  // place of the menu the message, wrapped to the panel. No racing until it ends.
  drawMaintenance(ctx) {
    const phone = Input.phone, top = phone ? 12 : 66;
    if (phone) UI.panel(ctx, 12, 4, SCREEN_W - 24, 286);
    else UI.panel(ctx, 80, 56, 320, 196);
    UI.logo(ctx, SCREEN_W / 2, top);   // 84 high
    const y = phone ? 124 : 158;
    UI.text(ctx, 'MAINTENANCE', SCREEN_W / 2, y, 16, COL.title);
    wrapText(Status.message || 'BACK SOON!', 36).slice(0, phone ? 6 : 4)
      .forEach((line, i) => UI.text(ctx, line, SCREEN_W / 2, y + 26 + i * (phone ? 14 : 12), 8, COL.text));
    UI.text(ctx, 'NO RACING FOR NOW', SCREEN_W / 2, phone ? 262 : 236, 8, UI.blink() ? COL.title : COL.dim);
    UI.text(ctx, 'V' + VERSION, SCREEN_W - 4, SCREEN_H - 10, 8, COL.dim, 'right');
  }

  drawPhone(ctx) {
    UI.panel(ctx, 12, 4, SCREEN_W - 24, 286);
    UI.logo(ctx, SCREEN_W / 2, 12);
    const values = {
      TRACK: '<  ' + Game.track.def.name + '  >',
      DRIVER: this.edit ? this.edit.text + (UI.blink() ? '_' : ' ') : Profile.name,
      SOUND: VOLUME_STEPS[Sfx.vol][0],
      MUSIC: VOLUME_STEPS[Music.vol][0],
    };
    this.items.forEach((item, i) => {
      const [x0, y0, x1, y1] = this.box(i);
      const on = i === this.sel;
      if (item === 'RACE') {
        // The kind of race; the arrows at the ends change it.
        UI.button(ctx, x0, y0, x1 - x0, y1 - y0, this.locked ? '' : MODES[Game.kind].name, this.locked ? null : Game.ghostLabel, on);
        if (this.locked) UI.text(ctx, MODES[Game.kind].name, (x0 + x1) / 2, y0 + 12, 16, COL.dim);
        if (Game.modesOn < 2) return;
        const ay = y0 + (y1 - y0) / 2 - 4, ac = on ? COL.title : COL.good;
        UI.text(ctx, '<', x0 + 5, ay, 8, ac, 'left');
        UI.text(ctx, '>', x1 - 5, ay, 8, ac, 'right');
        return;
      }
      if (!PAGES[item]) { UI.button(ctx, x0, y0, x1 - x0, y1 - y0, item, values[item], on); return; }
      // The slim ones under the grid, side by side.
      UI.button(ctx, x0, y0, x1 - x0, y1 - y0, '', null, on);
      const year = item === 'PROFILE' && yearHint();
      UI.text(ctx, year || item, (x0 + x1) / 2, y0 + 4, 16, on ? COL.title : year ? COL.good : COL.text);
    });
    let help = 'TAP TO CHOOSE  -  SWIPE: TRACK' + (Game.modesOn > 1 ? '  -  < >: MODE' : '');
    if (this.edit) help = this.edit.error || 'TYPE A NAME, THEN DONE';
    if (this.locked && !this.edit) { UI.text(ctx, Game.unlockHint(), SCREEN_W / 2, 276, 8, UI.blink() ? COL.title : COL.good); help = null; }
    if (help) UI.text(ctx, help, SCREEN_W / 2, 276, 8, this.edit && this.edit.error ? COL.bad : COL.dim);
    // The soft keyboard covers the lower half: the name shows up top too.
    if (this.edit) {
      UI.panel(ctx, 72, 16, 336, 34);
      UI.text(ctx, 'DRIVER  ' + this.edit.text + (UI.blink() ? '_' : ' '), SCREEN_W / 2, 25, 16, COL.good);
    }
    UI.text(ctx, 'V' + VERSION, SCREEN_W - 4, SCREEN_H - 10, 8, COL.dim, 'right');
  }
}

// Words into lines of at most `width` characters (a longer word on its own).
function wrapText(text, width) {
  const lines = [];
  for (const word of text.split(' ')) {
    const last = lines.length - 1;
    if (last >= 0 && (lines[last] + ' ' + word).length <= width) lines[last] += ' ' + word;
    else lines.push(word);
  }
  return lines;
}

// ---- high scores ---------------------------------------------------------------
// A little phone after the name: the time was driven on a touch screen.
function phoneMark(ctx, x, y, col) {
  Px.rect(ctx, x, y - 1, 5, 9, col);
  Px.rect(ctx, x + 1, y, 3, 6, '#0c0e1a');
}

// A page per track: the fastest laps, and the best race times or Time Attack
// times (up and down, or a tap on their heading, switch; it opens on the
// kind of race chosen on the title).
const BOARDS = [['races', 'BEST RACE TIMES'], ['attacks', 'TIME ATTACK']];

class RecordsScreen {
  constructor() {
    this.page = Game.trackIndex;
    this.board = Game.modeId === 'attack' ? 1 : 0;
    if (Records.state !== 'ready') Records.load();
  }

  enter() { Music.play('title'); }

  update() {
    const m = Input.menu();
    // Taps: the lower table's heading switches it, the left and right thirds
    // turn the page, the middle goes back.
    if (Input.tapIn(0, 152, SCREEN_W, 168)) m.down = true;
    else if (Input.tapIn(0, 24, 160, SCREEN_H)) m.left = true;
    else if (Input.tapIn(320, 24, SCREEN_W, SCREEN_H)) m.right = true;
    else if (Input.tapIn(160, 24, 320, SCREEN_H)) m.fire = true;
    if (m.left || m.right) { this.page = Game.stepTrack(this.page, m.right ? 1 : -1); Sfx.blip(); }
    if (m.up || m.down) { this.board = 1 - this.board; Sfx.blip(); }
    if (m.fire || m.back) { Sfx.select(); Game.go(new TitleScreen()); }
  }

  draw(ctx) {
    const def = TRACKS[this.page];
    ctx.fillStyle = '#0c0e1a';
    ctx.fillRect(0, 0, SCREEN_W, SCREEN_H);
    UI.text(ctx, 'HIGH SCORES - ' + def.name, SCREEN_W / 2, 8, 16, COL.title);
    // A page for each track in the game (the control panel may switch some off).
    const pages = Game.onTracks(), page = pages.indexOf(this.page) + 1 + ' OF ' + pages.length;
    const help = Input.phone ? '<  TAP THE SIDES: PAGE ' + page + '  >   MIDDLE: BACK'
      : '< >  PAGE ' + page + '   UP/DOWN: BOARD   FIRE: BACK';
    UI.text(ctx, help, SCREEN_W / 2, SCREEN_H - 14, 8, COL.dim);
    if (Records.state !== 'ready') {
      const msg = Records.state === 'failed' ? 'HIGH SCORES ARE ONLY AVAILABLE ONLINE' : 'LOADING...';
      UI.text(ctx, msg, SCREEN_W / 2, 140, 8, COL.text);
      return;
    }
    const D = Records.data, lower = (D[BOARDS[this.board][0]] || {})[def.id];
    if ([D.laps[def.id], lower].some(rows => rows && rows.some(r => r.touch))) {
      phoneMark(ctx, 404, 32, COL.dim);
      UI.text(ctx, 'PHONE', 414, 32, 8, COL.dim, 'left');
    }
    this.table(ctx, 'FASTEST LAPS', D.laps[def.id], 32);
    // Both boards' names, the one shown lit, like tabs.
    const [a, b] = BOARDS.map(([, name]) => name), gap = 32;
    const x = SCREEN_W / 2 - (a.length + b.length) * 4 - gap / 2;
    UI.text(ctx, a, x, 156, 8, this.board === 0 ? COL.good : COL.dim, 'left');
    UI.text(ctx, b, x + a.length * 8 + gap, 156, 8, this.board === 1 ? COL.good : COL.dim, 'left');
    this.table(ctx, null, lower, 156);
  }

  table(ctx, title, rows, y) {
    const rowH = 11;
    if (title) UI.text(ctx, title, SCREEN_W / 2, y, 8, COL.good);
    if (!rows || !rows.length) {
      UI.text(ctx, 'NO TIMES YET', SCREEN_W / 2, y + 16, 8, COL.dim);
      return;
    }
    rows.forEach((r, i) => {
      const yy = y + 13 + i * rowH, mine = !!r.mine;
      const c = mine ? COL.title : COL.text;
      if (mine) { ctx.fillStyle = 'rgba(255,255,255,0.12)'; ctx.fillRect(16, yy - 2, SCREEN_W - 32, rowH); }
      UI.text(ctx, String(i + 1), 50, yy, 8, c, 'right');
      UI.text(ctx, r.name, 64, yy, 8, c, 'left');
      let x = 64 + r.name.length * 8;
      // A second device under the same name: 2, 3, … in the order they first raced.
      if (r.dev) { UI.text(ctx, String(r.dev), x + 4, yy, 8, COL.dim, 'left'); x += 4 + String(r.dev).length * 8; }
      if (r.touch) phoneMark(ctx, x + 6, yy, c);
      UI.text(ctx, U.formatTime(r.value), 330, yy, 8, c, 'right');
      UI.text(ctx, r.date, 450, yy, 8, COL.dim, 'right');
    });
  }
}

// ---- race ------------------------------------------------------------------
const BACK_OUT = 5;    // below this speed (stopped; flat out is ~100) both thumbs reverse

// A touch control in a bottom corner: a white arrow on a faint black disc,
// a quarter of the screen high; a little stronger while held.
function touchArrow(ctx, x, y, dir, held) {
  const r = 37;
  ctx.save();
  ctx.fillStyle = held ? 'rgba(0,0,0,0.3)' : 'rgba(0,0,0,0.15)';
  ctx.beginPath();
  ctx.arc(x, y, r, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = held ? 'rgba(255,255,255,0.75)' : 'rgba(255,255,255,0.5)';
  ctx.beginPath();
  const pts = [[-19, 0], [-2, -16], [-2, -7], [17, -7], [17, 7], [-2, 7], [-2, 16]];
  pts.forEach(([px, py], i) => ctx[i ? 'lineTo' : 'moveTo'](x + px * -dir, y + py));
  ctx.closePath();
  ctx.fill();
  ctx.restore();
}

const PAUSE_ITEMS = ['CONTINUE', 'RESTART', 'QUIT'];
// Why the server turned a race's times away (the control panel's switches).
const CLOSED_TEXT = { maintenance: 'MAINTENANCE', track: 'TRACK CLOSED', attack: 'TIME ATTACK CLOSED' };

class RaceScreen {
  constructor(opts = {}) {
    // A player the server notes as struggling gets the full hidden help from GO
    // (not in Time Attack, which Race never helps).
    const help = Math.max(Game.help, Records.me.struggling ? 1 : 0);
    this.opts = opts;
    this.race = new Race({ track: Game.track, mode: opts.mode || Game.modeId, autopilot: opts.autopilot, names: opts.names, help });
    this.helpStart = this.race.help;
    this.ghost = new GhostRun(this.race);   // Time Attack: records the laps, shows the best
    this.recorder = new ReplayRecorder(this.race);   // for REPLAY on the results
    this.paused = false;
    this.sel = 0;
  }

  enter() {
    this.audio = new RaceAudio(this.race);
    // Quiet for the countdown; the track's song starts at GO, a little lower
    // than on the menus so the engines come through.
    Music.stop();
    Music.level(0.6);
    // A phone call or a switch to another app pauses the race, and so does
    // the window losing focus while it stays in view (since 0.33.4: a click on
    // another window); not on autopilot, and not once the race is over.
    this.onHide = () => { if (document.hidden && !this.paused) this.togglePause(); };
    document.addEventListener('visibilitychange', this.onHide);
    this.onBlur = () => { if (!this.paused && !this.race.over && !this.race.autopilot) this.togglePause(); };
    addEventListener('blur', this.onBlur);
    // The tab closed mid-race: its laps and time still count.
    this.onGone = () => this.reportUnfinished();
    addEventListener('pagehide', this.onGone);
  }

  leave() {
    document.removeEventListener('visibilitychange', this.onHide);
    removeEventListener('blur', this.onBlur);
    removeEventListener('pagehide', this.onGone);
    this.reportUnfinished();
    this.keepHelp();
    // The results screen takes the sound over while the others finish.
    if (!this.handedOver) this.audio.stop();
    Music.pause(false);
    Music.level(1);
  }

  togglePause() {
    this.paused = !this.paused;
    this.audio.paused = this.paused;
    Music.pause(this.paused);
    this.audio.update();
    this.sel = 0;
    Sfx.blip();
  }

  update(dt) {
    if (Input.pause()) return this.togglePause();
    if (this.paused) {
      const m = Input.menu();
      PAUSE_ITEMS.forEach((s, i) => {
        const [x0, y0, x1, y1] = this.pauseBox(i);
        if (Input.tapIn(x0, y0, x1, y1)) { this.sel = i; m.fire = true; }
      });
      if (m.up || m.down) { this.sel = U.mod(this.sel + (m.up ? -1 : 1), PAUSE_ITEMS.length); Sfx.blip(); }
      if (m.fire) {
        Sfx.select();
        const item = PAUSE_ITEMS[this.sel];
        if (item === 'CONTINUE') this.togglePause();
        else if (item === 'RESTART') this.restart();
        else Game.go(new TitleScreen());
      }
      return;
    }
    // Both thumbs back out only when nearly stopped, and not before the truck
    // has got going (thumbs held at GO launch it).
    const me = this.race.human, fwd = me.vx * Math.cos(me.a) + me.vy * Math.sin(me.a);
    if (fwd > 20) this.moved = true;
    let ctl = Input.drive(this.moved && fwd < BACK_OUT);
    // On a phone the truck waits at GO for the first touch, then is flat out.
    if (Input.touchDrive && !this.rolling) {
      if (this.race.started && Input.touches.size) this.rolling = true;
      else ctl = { steer: ctl.steer, throttle: 0, brake: 0 };
    }
    // Any of the race driven by touch marks its records.
    if (Input.touchDrive && Input.touches.size && this.race.started && !this.race.human.finished) this.race.touch = true;
    this.race.update(dt, ctl);
    this.ghost.update();
    this.recorder.update();
    this.audio.update();
    // The song runs from GO until you cross the line (the fanfare takes over).
    const human = this.race.human;
    if (this.race.started && !this.songOn && !human.finished) { this.songOn = true; Music.play(this.race.track.def.id); }
    if (human.finished && this.songOn) { this.songOn = false; Music.stop(); }
    if (this.race.over && !this.handedOver) {
      this.handedOver = true;
      Game.go(new ResultsScreen(this.race, this.audio, this.recorder));
    }
  }

  draw(ctx) {
    Render.world(ctx, this.race);
    Render.hud(ctx, this.race);
    if (Input.touchDrive && !this.paused && !this.race.over) {
      const { left, right } = Input.thumbs();
      touchArrow(ctx, 44, SCREEN_H - 44, -1, left);
      touchArrow(ctx, SCREEN_W - 44, SCREEN_H - 44, 1, right);
    }
    if (Input.touchDrive && this.race.time < 0 && !this.paused) {
      UI.panel(ctx, 84, 176, 312, 92);
      UI.text(ctx, 'TOUCH TO GO!', SCREEN_W / 2, 182, 16, COL.title);
      UI.text(ctx, 'LEFT/RIGHT: STEER', SCREEN_W / 2, 204, 16, COL.text);
      UI.text(ctx, 'STUCK? HOLD BOTH', SCREEN_W / 2, 226, 16, COL.text);
      UI.text(ctx, 'TAP TOP: PAUSE', SCREEN_W / 2, 248, 16, COL.dim);
    }
    if (this.paused && Input.phone) {
      UI.panel(ctx, 120, 52, 240, 200);
      UI.text(ctx, 'PAUSED', SCREEN_W / 2, 64, 16, COL.title);
      PAUSE_ITEMS.forEach((s, i) => {
        const [x0, y0, x1, y1] = this.pauseBox(i);
        UI.button(ctx, x0, y0, x1 - x0, y1 - y0, s, null, i === this.sel);
      });
    } else if (this.paused) {
      UI.panel(ctx, 160, 110, 160, 84);
      UI.text(ctx, 'PAUSED', SCREEN_W / 2, 120, 8, COL.title);
      PAUSE_ITEMS.forEach((s, i) => {
        const on = i === this.sel;
        UI.text(ctx, (on ? '> ' : '  ') + s + (on ? ' <' : '  '), SCREEN_W / 2, 142 + i * 14, 8, on ? COL.title : COL.text);
      });
    }
  }

  // A race left after GO without crossing the line (quit, restart, the tab
  // closed) goes to the server once, for the driving time and laps; a
  // finished one went with the results. Never the autopilot's.
  reportUnfinished() {
    const race = this.race, me = race.human;
    if (this.reported || this.handedOver || race.autopilot || !me || me.finished || race.time < 1) return;
    this.reported = true;
    Records.unfinished({ track: race.track.def.id, mode: race.mode, time: +race.time.toFixed(2), laps: me.lap });
  }

  // The hidden help to carry over: a finished race's as it ended; a race given
  // up (quit or restarted) no more than it began with, so a crash and a restart
  // don't bring help (and a race with no records) to a player up with the field.
  keepHelp() {
    if (!this.race.catchup) return;
    Game.help = this.handedOver ? this.race.help : Math.min(this.race.help, this.helpStart);
  }

  // The same race from the countdown: same track, same kind, same rivals on the same grid.
  // The hidden help carries over as from a quit (leave() would do it too, but
  // only after the new race is made).
  restart() {
    this.keepHelp();
    // No new race during maintenance (the control panel): back to the title.
    if (Status.maintenance) { Game.go(new TitleScreen()); return; }
    const names = this.race.cars.filter(c => !c.human).map(c => c.name);
    Game.go(new RaceScreen({ ...this.opts, mode: this.race.mode, names }));
  }

  // The pause menu's choices, where they can be tapped: [x0, y0, x1, y1].
  pauseBox(i) {
    if (!Input.phone) return [160, 139 + i * 14, 320, 152 + i * 14];
    return [140, 88 + i * 54, 340, 132 + i * 54];
  }
}

// ---- results ---------------------------------------------------------------
// What a time can be worth (the server's `cheer`), smallest first.
const CHEERS = ['best', 'day', 'week', 'record'];
const CHEER_TEXT = { best: 'PERSONAL BEST!', day: 'FASTEST TODAY!', week: 'FASTEST THIS WEEK!', record: 'TRACK RECORD!' };

// Paper confetti over the screen: shot up from both bottom corners, then
// tumbling down (a piece turns, so it narrows and widens). tier 1..4 (best,
// day, week, record) sets how much; a track record fires twice and rains
// from the top as well.
class Confetti {
  constructor() { this.bits = []; this.later = []; }

  burst(tier) {
    const n = [0, 50, 90, 130, 170][tier];
    this.fire(n);
    if (tier >= 4) this.later.push([0.5, () => { this.fire(n); Sfx.pop(); }], [0.9, () => this.rain(80)]);
  }

  fire(n) {
    for (let i = 0; i < n; i++) {
      // Left cannon (in = 1) and right (in = -1), aimed up and inwards.
      const inw = i % 2 ? 1 : -1, a = 0.1 + Math.random() * 0.5, v = 420 + Math.random() * 220;
      this.add(inw > 0 ? 8 : SCREEN_W - 8, SCREEN_H - 4, inw * Math.sin(a) * v, -Math.cos(a) * v);
    }
  }

  rain(n) {
    for (let i = 0; i < n; i++) this.add(Math.random() * SCREEN_W, -10 - Math.random() * 120, (Math.random() - 0.5) * 30, 20);
  }

  add(x, y, vx, vy) {
    this.bits.push({ x, y, vx, vy, c: CONFETTI_COLS[Math.floor(Math.random() * CONFETTI_COLS.length)],
      turn: Math.random() * 6.3, spin: 6 + Math.random() * 10, sway: Math.random() * 6.3 });
  }

  update(dt) {
    this.later = this.later.filter(l => ((l[0] -= dt) > 0 ? true : (l[1](), false)));
    for (const b of this.bits) {
      // Air holds paper back hard: it shoots up, stops and flutters down.
      const drag = Math.exp(-1.2 * dt);
      b.vx *= drag;
      b.vy = Math.min(b.vy * drag + 130 * dt, 45);
      b.turn += b.spin * dt;
      b.sway += 3 * dt;
      b.x += (b.vx + Math.sin(b.sway) * 14) * dt;
      b.y += b.vy * dt;
    }
    this.bits = this.bits.filter(b => b.y < SCREEN_H + 4);
  }

  draw(ctx) {
    for (const b of this.bits) {
      const w = Math.max(1, Math.round(Math.abs(Math.cos(b.turn)) * 3));
      ctx.fillStyle = b.c;
      ctx.fillRect(Math.round(b.x - w / 2), Math.round(b.y), w, 2);
    }
  }
}
const CONFETTI_COLS = ['#ffe040', '#ff6050', '#60f060', '#40c8ff', '#ff70e0', '#ffffff', '#ffa030'];

// The finishing order, the player's records, and what next: on to the next
// track (if there is one), race this one again, or back to the title.
class ResultsScreen {
  constructor(race, audio, recorder = null) {
    this.race = race;
    this.audio = audio;
    this.recorder = recorder;   // the race's replay, still recording while the others finish
    this.rows = race.standings();
    this.t = 0;
    this.nextIndex = Game.nextTrack();
    const next = this.nextIndex === null ? null : TRACKS[this.nextIndex];
    this.next = next;
    this.choicesOpen = next ? ['YES', 'RACE AGAIN', 'TITLE'] : ['RACE AGAIN', 'TITLE'];
    this.closed = null;   // why the server turned the times away (Status), or null
    Status.check();
    this.sel = 0;
    this.records = [];
    const car = race.human, track = race.track.def.id, vehicle = race.track.def.vehicle, entries = [];
    const touch = !!race.touch;
    // A race the driving aids helped with sets no records (Race.assist); it
    // still goes to the player notes. Nor does the autopilot (?demo).
    if (!car.assisted && !race.autopilot) {
      if (isFinite(car.best)) entries.push({ kind: 'lap', track, car: vehicle, value: +car.best.toFixed(2), touch, mode: race.mode });
      // Time Attack's race times have their own board; its laps count for the lap board.
      if (car.finished) entries.push({ kind: race.alone ? 'attack' : 'race', track, car: vehicle, value: +car.finishTime.toFixed(2), touch, mode: race.mode });
    }
    // A win on a new track opens TIME ATTACK on the one before (on all, with
    // the last): the results say where.
    const attack = MODES.findIndex(m => m.unlock), shut = TRACKS.filter(t => !Game.modeOpen(attack, t.id));
    if (car.finished && !race.autopilot && !race.alone && race.positionOf(car) === 1) Game.noteWin(track);
    this.unlocked = shut.filter(t => Game.modeOpen(attack, t.id)).map(t => t.name);
    const summary = car.finished && !race.autopilot ? { track, time: +car.finishTime.toFixed(2), place: race.positionOf(car),
      help: +race.help.toFixed(2), assisted: !!car.assisted, touch, mode: race.mode } : null;
    this.confetti = new Confetti();
    this.feats = [];
    // A Time Attack's best lap goes to the server's ghosts once its times are in.
    const share = race.alone && !race.autopilot ? () => Ghost.share(race.track) : () => {};
    Records.submit(entries, summary, (res, feats) => { this.celebrate(res, feats); share(); }, why => { this.closed = why; });
  }

  // During maintenance the only way on is back to the title (or the replay).
  // REPLAY sits on the row on a keyboard; on a phone it's a slim button of
  // its own (replayBox), the row being full.
  get items() {
    const items = Status.maintenance ? ['TITLE'] : this.choicesOpen;
    return this.recorder && !Input.phone ? items.slice(0, -1).concat('REPLAY', items[items.length - 1]) : items;
  }

  replayBox() { return [348, 58, 436, 78]; }

  // Watch the race just driven; back here afterwards.
  watchReplay() {
    Game.go(new ReplayScreen(this.recorder.snapshot(), this.race.track, this));
  }

  // The server's verdict on the times: a line each, and confetti and a fanfare
  // for the best of them (more for a bigger one); new achievements get a line
  // (the newest, and how many more) and at least the day's-best confetti.
  celebrate(res, feats = []) {
    this.records = res;
    this.feats = feats;
    // A personal best on the race's own board: its replay goes to the server
    // when the results are left (the others have finished by then, mostly).
    this.shareReplay = res.some(r => (r.kind === 'race' || r.kind === 'attack') && r.improved);
    const tier = Math.max(feats.length || this.unlocked.length ? 2 : 0, ...res.map(r => CHEERS.indexOf(r.cheer) + 1));
    if (!tier || Game.screen !== this) return;
    this.confetti.burst(tier);
    Sfx.cheer(tier);
  }

  enter() {
    Music.play('title');
    // Back from the replay: the race's sound again.
    if (this.audioStopped) { this.audio = new RaceAudio(this.race); this.audioStopped = false; }
  }

  leave() {
    this.audio.stop();
    this.audioStopped = true;
    // The race (so far) is kept as the best on its board when it is, here
    // and (a personal best) on the server, once.
    if (this.recorder) {
      const rec = this.recorder.snapshot();
      if (Replays.on) Replays.keepBest(rec);
      if (this.shareReplay && !this.shared) { this.shared = true; Replays.share(rec); }
    }
  }

  update(dt) {
    this.t += dt;
    // The others keep driving to the line behind the table.
    this.race.update(dt, null);
    if (this.recorder) this.recorder.update();
    this.audio.update();
    this.confetti.update(dt);
    if (presenting(this)) return;
    const m = Input.menu();
    this.sel = Math.min(this.sel, this.items.length - 1);
    this.choices().forEach(([x0, x1], i) => {
      if (Input.phone ? Input.tapIn(x0, 208, x1, 242) : Input.tapIn(x0, 206, x1, 224)) { this.sel = i; m.fire = true; }
    });
    if (m.left || m.up) { this.sel = U.mod(this.sel - 1, this.items.length); Sfx.blip(); }
    if (m.right || m.down) { this.sel = U.mod(this.sel + 1, this.items.length); Sfx.blip(); }
    if (m.back) { Sfx.blip(); Game.go(new TitleScreen()); return; }
    if (this.recorder && Input.phone && Input.tapIn(...this.replayBox()) && this.t > 0.5) { Sfx.select(); this.watchReplay(); return; }
    if (m.fire && this.t > 0.5) {
      Sfx.select();
      const item = this.items[this.sel];
      if (item === 'YES') { Game.pickTrack(this.nextIndex); Game.go(new RaceScreen()); }
      else if (item === 'RACE AGAIN') Game.go(new RaceScreen());
      else if (item === 'REPLAY') this.watchReplay();
      else Game.go(new TitleScreen());
    }
  }

  draw(ctx) {
    Render.world(ctx, this.race);
    if (this.present) return;
    Render.hud(ctx, this.race);
    if (Input.phone) UI.panel(ctx, 40, 54, 400, 200);
    else UI.panel(ctx, 40, 54, 400, 196);   // wide enough for > YES < and REPLAY
    if (this.race.alone) this.drawLaps(ctx);
    else this.drawOrder(ctx);
    // What the times are worth: the race first, then the lap, with a new
    // place in the online top 10. A kind of race just unlocked takes the lap's line.
    const lines = this.records.filter(r => r.cheer && !(this.unlocked.length && r.kind === 'lap')).sort((a, b) => (a.kind === 'lap' ? 1 : -1))
      .map(r => (r.kind === 'lap' ? 'LAP: ' : r.kind === 'attack' ? 'TIME ATTACK: ' : 'RACE: ') + CHEER_TEXT[r.cheer]
        + (r.improved && r.rank > 1 ? ' ' + U.ordinal(r.rank) + ' ALL TIME' : ''));
    const opened = this.unlocked;
    if (opened.length) lines.push('TIME ATTACK: ' + (opened.length > 1 ? opened.length + ' TRACKS' : opened[0]) + ' UNLOCKED!');
    if (this.closed) lines.push('TIMES NOT SAVED: ' + CLOSED_TEXT[this.closed]);
    if (this.feats.length) {
      const f = this.feats[0], more = this.feats.length - 1;
      lines.push(more ? 'ACHIEVEMENTS: ' + f.name + ' +' + more : 'ACHIEVEMENT: ' + f.name + (f.n > 1 ? ' X' + f.n : ''));
    }
    const y0 = [174, 174, 166, 160][lines.length] ?? 154;
    lines.forEach((line, i) => {
      const feat = this.feats.length && i === lines.length - 1, refused = line.startsWith('TIMES NOT SAVED');
      UI.text(ctx, line, SCREEN_W / 2, y0 + i * 12, 8, refused ? COL.bad : feat ? COL.title : UI.blink() ? COL.title : COL.good);
    });
    if (this.recorder && Input.phone) {
      const [x0, y0, x1, y1] = this.replayBox();
      UI.button(ctx, x0, y0, x1 - x0, y1 - y0, '', null, false);
      UI.text(ctx, 'REPLAY', (x0 + x1) / 2, y0 + 6, 8, COL.title);
    }
    this.confetti.draw(ctx);
    // On to the next track in the kind chosen, or a plain race where that's locked.
    const kind = this.next && Game.kind ? ': ' + MODES[Game.modeOpen(Game.kind, this.next.id) ? Game.kind : 0].name : '';
    const ask = Status.maintenance ? 'MAINTENANCE: NO MORE RACING FOR NOW' : this.next ? 'ON TO ' + this.next.name + kind + '?' : 'WHAT NEXT?';
    UI.text(ctx, ask, SCREEN_W / 2, 196, 8, Status.maintenance ? COL.bad : COL.text);
    this.choices().forEach(([x0, x1], i) => {
      const on = i === this.sel, item = this.items[i];
      if (Input.phone) UI.button(ctx, x0, 208, x1 - x0, 34, item, null, on);
      else UI.text(ctx, (on ? '> ' : '  ') + item + (on ? ' <' : '  '), (x0 + x1) / 2, 214, 8, on ? COL.title : COL.dim);
    });
  }

  // The finishing order: positions are fixed when the player finishes; times
  // fill in as the others do.
  drawOrder(ctx) {
    UI.text(ctx, 'RESULTS - ' + this.race.track.def.name, SCREEN_W / 2, 66, 8, COL.title);
    UI.text(ctx, 'POS', 80, 88, 8, COL.dim, 'left');
    UI.text(ctx, 'DRIVER', 124, 88, 8, COL.dim, 'left');
    UI.text(ctx, 'TIME', 300, 88, 8, COL.dim, 'right');
    UI.text(ctx, 'BEST LAP', 400, 88, 8, COL.dim, 'right');
    this.rows.forEach((c, i) => {
      const y = 104 + i * 16;
      const col = c.human ? COL.title : COL.text;
      // Positions are fixed when the player finishes; times fill in as the others do.
      UI.text(ctx, String(i + 1), 80, y, 8, col, 'left');
      Px.rect(ctx, 104, y, 10, 7, c.paint.body);
      UI.text(ctx, c.human ? Profile.name : c.name, 124, y, 8, col, 'left');
      UI.text(ctx, c.finished ? U.formatTime(c.finishTime) : '--:--.--', 300, y, 8, col, 'right');
      UI.text(ctx, U.formatTime(c.best), 400, y, 8, col, 'right');
    });
  }

  // Time Attack: the driver, the time and the best lap, and every lap's
  // time under them (the best in yellow).
  drawLaps(ctx) {
    const c = this.race.human, laps = c.lapTimes;
    UI.text(ctx, 'TIME ATTACK - ' + this.race.track.def.name, SCREEN_W / 2, 66, 8, COL.title);
    UI.text(ctx, 'DRIVER', 80, 88, 8, COL.dim, 'left');
    UI.text(ctx, 'TIME', 300, 88, 8, COL.dim, 'right');
    UI.text(ctx, 'BEST LAP', 400, 88, 8, COL.dim, 'right');
    Px.rect(ctx, 80, 104, 10, 7, c.paint.body);
    UI.text(ctx, Profile.name, 98, 104, 8, COL.title, 'left');
    UI.text(ctx, c.finished ? U.formatTime(c.finishTime) : '--:--.--', 300, 104, 8, COL.title, 'right');
    UI.text(ctx, U.formatTime(c.best), 400, 104, 8, COL.title, 'right');
    // Every lap: one row of up to six, or two rows (seconds only, to fit six).
    const n = this.race.laps, rows = n > 6 ? 2 : 1, per = Math.ceil(n / rows), w = 320 / per;
    for (let i = 0; i < n; i++) {
      const row = Math.floor(i / per), x = 80 + w * (i % per + 0.5), t = laps[i];
      const y = rows === 1 ? 124 : 120 + row * 24;
      UI.text(ctx, 'LAP ' + (i + 1), x, y, 8, COL.dim);
      UI.text(ctx, t === undefined ? '--.--' : t < 60 ? t.toFixed(2) : U.formatTime(t), x, y + (rows === 1 ? 12 : 10), 8, t === c.best ? COL.title : COL.text);
    }
  }

  // Where each choice sits on its row: [left, right]. Big buttons on a phone.
  choices() {
    const gap = Input.phone ? 8 : 16;
    const widths = this.items.map(s => (Input.phone ? s.length * 16 + 24 : (s.length + 4) * 8));
    let x = SCREEN_W / 2 - (widths.reduce((a, b) => a + b) + gap * (this.items.length - 1)) / 2;
    return widths.map(w => [x, (x += w + gap) - gap]);
  }
}

// ---- watch -----------------------------------------------------------------
// Spectating, for phones: the computer drivers race a track, the results
// show for a few seconds, then on to the next track, for as long as you like.
const WATCH_RESULTS = 7;   // seconds the results stay up

class WatchScreen {
  constructor(opts = {}) {
    this.advance = !!opts.advance;   // move on to the next track first
  }

  enter() {
    // Built here, behind the fade, so a new track doesn't stall the old one.
    if (this.advance || !Game.trackOn(Game.trackIndex)) Game.pickTrack(Game.stepTrack(Game.trackIndex, 1));
    this.race = new Race({ track: Game.track, attract: true });
    this.done = 0;
    this.audio = new RaceAudio(this.race);
    Music.stop();
    Music.level(0.6);
    // Keep the phone awake while it shows.
    try { navigator.wakeLock.request('screen').then(l => { this.lock = l; }, () => {}); } catch (e) { /* none */ }
  }

  leave() {
    this.audio.stop();
    Music.level(1);
    if (this.lock) this.lock.release().catch(() => {});
  }

  update(dt) {
    const race = this.race;
    race.update(dt, null);
    this.audio.update();
    Status.poll(60);
    if (race.started && !this.songOn) { this.songOn = true; Music.play(race.track.def.id); }
    if (race.cars.every(c => c.finished)) {
      this.done += dt;
      if (this.done > WATCH_RESULTS + 1.5 && !Game.next) Game.go(new WatchScreen({ advance: true }));
    }
    if (Input.menu().back) { Sfx.blip(); Game.go(new TitleScreen()); }
  }

  draw(ctx) {
    const race = this.race;
    Render.world(ctx, race);
    Render.watchHud(ctx, race);
    if (this.done < 1.5) return;
    UI.panel(ctx, 60, 60, 360, 176);
    UI.text(ctx, 'RESULTS - ' + race.track.def.name, SCREEN_W / 2, 72, 8, COL.title);
    UI.text(ctx, 'POS', 80, 94, 8, COL.dim, 'left');
    UI.text(ctx, 'DRIVER', 124, 94, 8, COL.dim, 'left');
    UI.text(ctx, 'TIME', 300, 94, 8, COL.dim, 'right');
    UI.text(ctx, 'BEST LAP', 400, 94, 8, COL.dim, 'right');
    race.standings().forEach((c, i) => {
      const y = 110 + i * 16;
      UI.text(ctx, String(i + 1), 80, y, 8, COL.text, 'left');
      Px.rect(ctx, 104, y, 10, 7, c.paint.body);
      UI.text(ctx, c.name, 124, y, 8, COL.text, 'left');
      UI.text(ctx, U.formatTime(c.finishTime), 300, y, 8, COL.text, 'right');
      UI.text(ctx, U.formatTime(c.best), 400, y, 8, COL.text, 'right');
    });
    const next = TRACKS[Game.stepTrack(Game.trackIndex, 1)];
    UI.text(ctx, 'NEXT: ' + next.name, SCREEN_W / 2, 206, 8, UI.blink() ? COL.title : COL.text);
  }
}
