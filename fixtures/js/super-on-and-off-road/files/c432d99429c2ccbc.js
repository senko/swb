'use strict';

// ---------------------------------------------------------------------------
// Synthesised sound (Web Audio), adapted from Drive Challenge. Nothing is
// loaded from disk: engines are oscillators through a filter, tyres and the
// crowd are filtered noise, effects are noise bursts and tones. The context
// can only start after a key press, so init() is called from input.
// Everything goes through `fx`, whose level N steps through.
// ---------------------------------------------------------------------------

// Volume steps, in the order a key press moves through them.
const VOLUME_STEPS = [['HIGH', 1], ['OFF', 0], ['LOW', 0.25], ['MID', 0.5]];
const volumeStep = name => Math.max(0, VOLUME_STEPS.findIndex(([n]) => n === name));

// How the ground sounds under the wheels: a filtered noise per surface.
const TYRE_NOISE = {
  [SURF.DIRT]: { type: 'bandpass', freq: 900, q: 0.8, vol: 0.5 },
  [SURF.SAND]: { type: 'bandpass', freq: 550, q: 0.7, vol: 0.6 },
  [SURF.MUD]: { type: 'lowpass', freq: 280, q: 2, vol: 0.9 },
  [SURF.WATER]: { type: 'highpass', freq: 1600, q: 0.5, vol: 0.8 },
  [SURF.RAMP]: { type: 'bandpass', freq: 300, q: 3, vol: 0.5 },
  [SURF.TARMAC]: { type: 'highpass', freq: 2400, q: 0.5, vol: 0.4 },   // wet hiss
  [SURF.LEAVES]: { type: 'bandpass', freq: 1800, q: 0.6, vol: 0.55 },
  [SURF.SNOW]: { type: 'lowpass', freq: 700, q: 1, vol: 0.5 },          // crunch
  [SURF.ICE]: { type: 'highpass', freq: 3000, q: 0.5, vol: 0.25 },      // thin hiss
  [SURF.DRIFT]: { type: 'lowpass', freq: 380, q: 1.5, vol: 0.8 },       // muffled
  [SURF.ASPHALT]: { type: 'bandpass', freq: 1500, q: 1.2, vol: 0.3 },   // dry: a light hum
  [SURF.MUCK]: { type: 'lowpass', freq: 420, q: 1.6, vol: 0.75 },      // wet slap
  [SURF.LAKE]: { type: 'highpass', freq: 2400, q: 0.7, vol: 0.35 },     // studs on ice: a crisp hiss
  [SURF.SEA]: { type: 'bandpass', freq: 520, q: 0.9, vol: 0.7 },        // a hull slapping the water
  [SURF.BAR]: { type: 'bandpass', freq: 700, q: 0.8, vol: 0.7 },        // shallower: a lighter slap
};

const Sfx = {
  ctx: null,
  master: null,
  fx: null,
  vol: 0,           // index into VOLUME_STEPS
  noise: null,

  get muted() { return VOLUME_STEPS[this.vol][1] === 0; },

  load() {
    try { this.vol = volumeStep(localStorage.getItem('super-on-and-off-road.sound')); } catch (e) { /* storage blocked */ }
  },

  // Next volume step; returns its name for the on-screen note.
  cycle() {
    this.vol = (this.vol + 1) % VOLUME_STEPS.length;
    try { localStorage.setItem('super-on-and-off-road.sound', VOLUME_STEPS[this.vol][0]); } catch (e) { /* ignore */ }
    if (this.fx) this.fx.gain.setTargetAtTime(VOLUME_STEPS[this.vol][1], this.ctx.currentTime, 0.02);
    return VOLUME_STEPS[this.vol][0];
  },

  // Once the page has had a tap or a key, audio the browser left paused (or
  // paused again, as phones do, or as hide() does) is woken, at most once a second.
  wake() {
    const ctx = this.ctx, now = performance.now();
    if (!ctx || ctx.state === 'running' || document.hidden || this.away || now - (this.woke || 0) < 1000) return;
    if (navigator.userActivation && !navigator.userActivation.hasBeenActive) return;
    this.woke = now;
    ctx.resume().catch(() => {});
  },

  // Quiet while the game's tab is hidden (the Almanac opened over it, another
  // tab, another app); wake() brings the sound back.
  hide() {
    if (this.ctx && this.ctx.state !== 'closed') this.ctx.suspend().catch(() => {});
  },

  // Quiet while the window is out of focus on a screen that isn't a race
  // (since 0.33.5; a race pauses itself instead): suspended as by hide(),
  // and everything picks up where it was once the window has the focus again.
  awayFrom(on) {
    this.away = on;
    if (on) this.hide();
    else this.woke = 0;
  },

  init() {
    if (this.ctx) {
      if (this.ctx.state === 'suspended') this.ctx.resume();
      return;
    }
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) return;
    this.ctx = new AC();
    this.master = this.ctx.createGain();
    this.master.gain.value = 0.55;
    this.master.connect(this.ctx.destination);
    this.fx = this.ctx.createGain();
    this.fx.gain.value = VOLUME_STEPS[this.vol][1];
    this.fx.connect(this.master);
    const len = this.ctx.sampleRate * 2;
    this.noise = this.ctx.createBuffer(1, len, this.ctx.sampleRate);
    const d = this.noise.getChannelData(0);
    for (let i = 0; i < len; i++) d[i] = Math.random() * 2 - 1;
  },

  tone(freq, dur, type, vol, delay) {
    if (!this.ctx) return;
    const t = this.ctx.currentTime + (delay || 0);
    const o = this.ctx.createOscillator(), g = this.ctx.createGain();
    o.type = type || 'square';
    o.frequency.value = freq;
    g.gain.setValueAtTime(0, t);
    g.gain.linearRampToValueAtTime(vol || 0.2, t + 0.01);
    g.gain.exponentialRampToValueAtTime(0.001, t + dur);
    o.connect(g).connect(this.fx);
    o.start(t);
    o.stop(t + dur + 0.05);
  },

  noiseBurst(dur, filterFreq, vol, type) {
    if (!this.ctx || vol <= 0.001) return;
    const t = this.ctx.currentTime;
    const src = this.ctx.createBufferSource();
    src.buffer = this.noise;
    const f = this.ctx.createBiquadFilter();
    f.type = type || 'lowpass';
    f.frequency.value = filterFreq;
    const g = this.ctx.createGain();
    g.gain.setValueAtTime(vol, t);
    g.gain.exponentialRampToValueAtTime(0.001, t + dur);
    src.connect(f).connect(g).connect(this.fx);
    src.start(t, Math.random());
    src.stop(t + dur + 0.05);
  },

  beep(freq, dur) { this.tone(freq, dur, 'square', 0.18); },
  blip() { this.tone(660, 0.06, 'square', 0.1); },
  select() { this.tone(520, 0.07, 'square', 0.12); this.tone(1040, 0.1, 'square', 0.12, 0.07); },
  lap() { [784, 988, 1175].forEach((f, i) => this.tone(f, 0.12, 'square', 0.14, i * 0.08)); },
  finalLap() { [659, 784, 659, 784, 1047].forEach((f, i) => this.tone(f, 0.12, 'square', 0.14, i * 0.1)); },
  fanfare(good) {
    const notes = good ? [523, 659, 784, 1047, 784, 1047] : [392, 349, 330, 262];
    notes.forEach((f, i) => this.tone(f, 0.18, 'square', 0.14, i * 0.12));
  },
  // A confetti cannon going off.
  pop() { this.noiseBurst(0.09, 2400, 0.35, 'highpass'); },
  // A time worth celebrating, tier 1..4 (personal best, today's, this week's,
  // track record): the cannons, and a longer, higher flourish for more.
  cheer(tier) {
    this.pop();
    const notes = [[784, 1047, 1319], [659, 784, 1047, 1319], [523, 659, 784, 1047, 1319, 1568],
      [523, 659, 784, 1047, 784, 1047, 1319, 1568, 2093]][tier - 1];
    notes.forEach((f, i) => this.tone(f, i === notes.length - 1 ? 0.35 : 0.12, 'square', 0.13, 0.08 + i * 0.09));
  },
  // k: 0..1 strength, already scaled for distance from the player.
  land(k) { this.noiseBurst(0.3, 260, 0.9 * k); this.tone(52, 0.22, 'sine', 0.5 * k); },
  wall(k) { this.noiseBurst(0.16, 650, 0.7 * k); this.tone(90, 0.1, 'triangle', 0.3 * k); },
  bump(k) { this.noiseBurst(0.1, 1300, 0.55 * k); this.tone(140, 0.07, 'square', 0.12 * k); },
  splash(k) { this.noiseBurst(0.45, 1400, 0.45 * k, 'highpass'); },

  // A sheep somewhere in the field: a nasal, wavering bleat.
  baa(k) {
    if (!this.ctx) return;
    const ac = this.ctx, t = ac.currentTime, len = 0.5 + Math.random() * 0.2;
    const o = ac.createOscillator(), f = ac.createBiquadFilter(), g = ac.createGain();
    const wob = ac.createOscillator(), wobGain = ac.createGain();
    o.type = 'sawtooth';
    const p = 290 + Math.random() * 80;
    o.frequency.setValueAtTime(p, t);
    o.frequency.linearRampToValueAtTime(p * 0.9, t + len);
    wob.frequency.value = 9;
    wobGain.gain.value = 0.35 * 0.04 * k;
    f.type = 'bandpass';
    f.frequency.value = 1000;
    f.Q.value = 2.5;
    g.gain.setValueAtTime(0, t);
    g.gain.linearRampToValueAtTime(0.04 * k, t + 0.06);
    g.gain.setValueAtTime(0.04 * k, t + len - 0.12);
    g.gain.linearRampToValueAtTime(0, t + len);
    wob.connect(wobGain).connect(g.gain);
    o.connect(f).connect(g).connect(this.fx);
    o.start(t); wob.start(t);
    o.stop(t + len + 0.05); wob.stop(t + len + 0.05);
  },

  // A steady hiss of rain (adapted from Drive Challenge).
  rain() {
    if (!this.ctx) return null;
    const ac = this.ctx;
    const src = ac.createBufferSource();
    src.buffer = this.noise;
    src.loop = true;
    const f = ac.createBiquadFilter();
    f.type = 'highpass';
    f.frequency.value = 2500;
    const g = ac.createGain();
    g.gain.value = 0.05;
    src.connect(f).connect(g).connect(this.fx);
    src.start(0, Math.random());
    return {
      update(on) { g.gain.setTargetAtTime(on ? 0.05 : 0, ac.currentTime, 0.1); },
      stop() {
        g.gain.setTargetAtTime(0, ac.currentTime, 0.1);
        setTimeout(() => { try { src.stop(); } catch (e) { /* ignore */ } g.disconnect(); }, 400);
      },
    };
  },

  // A looping engine voice plus the tyres on the ground under it.
  engine(def, volume) {
    if (!this.ctx) return null;
    const ac = this.ctx, E = def.engine;
    const level = volume * 0.7;   // the engine alone; the tyres keep the full volume
    const out = ac.createGain();
    out.gain.value = 0;
    out.connect(this.fx);

    const filter = ac.createBiquadFilter();
    filter.type = 'lowpass';
    filter.Q.value = 4;
    filter.connect(out);

    const main = ac.createOscillator();
    main.type = 'sawtooth';
    main.connect(filter);
    const subGain = ac.createGain();
    subGain.gain.value = E.sub;
    const sub = ac.createOscillator();
    sub.type = 'square';
    sub.connect(subGain).connect(filter);

    // Roughness: amplitude wobble at the firing rate.
    const wobble = ac.createOscillator();
    const wobbleGain = ac.createGain();
    wobbleGain.gain.value = E.rough * 0.15 * level;
    wobble.connect(wobbleGain).connect(out.gain);

    const tyres = ac.createBufferSource();
    tyres.buffer = this.noise;
    tyres.loop = true;
    const tyreFilter = ac.createBiquadFilter();
    const tyreGain = ac.createGain();
    tyreGain.gain.value = 0;
    tyres.connect(tyreFilter).connect(tyreGain).connect(this.fx);

    main.start(); sub.start(); wobble.start(); tyres.start(Math.random());
    let lastSurf = -1;

    return {
      // r: engine speed 0..1, throttle 0..1, grind: how hard the tyres work
      // on the ground 0..1 (0 in the air), surf: surface id; mute silences it (pause).
      update(r, throttle, grind, surf, mute) {
        const t = ac.currentTime;
        const f = E.low + (E.high - E.low) * r;
        main.frequency.setTargetAtTime(f, t, 0.04);
        sub.frequency.setTargetAtTime(f / 2, t, 0.04);
        wobble.frequency.setTargetAtTime(f / 3, t, 0.04);
        filter.frequency.setTargetAtTime(350 + 900 * throttle + 1400 * r, t, 0.05);
        out.gain.setTargetAtTime(mute ? 0 : level * (0.16 + 0.16 * throttle + 0.08 * r), t, 0.05);
        wobbleGain.gain.setTargetAtTime(mute ? 0 : E.rough * 0.15 * level, t, 0.05);
        const n = TYRE_NOISE[surf] || TYRE_NOISE[SURF.DIRT];
        if (surf !== lastSurf) {
          tyreFilter.type = n.type;
          tyreFilter.frequency.setTargetAtTime(n.freq, t, 0.03);
          tyreFilter.Q.setTargetAtTime(n.q, t, 0.03);
          lastSurf = surf;
        }
        tyreGain.gain.setTargetAtTime(volume * n.vol * 0.3 * grind, t, 0.04);
      },
      stop() {
        const t = ac.currentTime;
        out.gain.setTargetAtTime(0, t, 0.05);
        wobbleGain.gain.setTargetAtTime(0, t, 0.05);
        tyreGain.gain.setTargetAtTime(0, t, 0.05);
        setTimeout(() => {
          for (const node of [main, sub, wobble, tyres]) try { node.stop(); } catch (e) { /* already stopped */ }
          out.disconnect();
          tyreGain.disconnect();
        }, 300);
      },
    };
  },

  // The crowd: a murmur of band-passed noise that swells to a roar.
  crowd() {
    if (!this.ctx) return null;
    const ac = this.ctx;
    const src = ac.createBufferSource();
    src.buffer = this.noise;
    src.loop = true;
    const f = ac.createBiquadFilter();
    f.type = 'bandpass';
    f.frequency.value = 700;
    f.Q.value = 0.6;
    const g = ac.createGain();
    g.gain.value = 0;
    src.connect(f).connect(g).connect(this.fx);
    src.start(0, Math.random());
    return {
      update(excite) {
        const t = ac.currentTime;
        g.gain.setTargetAtTime(0.025 + 0.11 * excite * excite, t, excite > 0.5 ? 0.08 : 0.4);
        f.frequency.setTargetAtTime(650 + 350 * excite, t, 0.2);
      },
      stop() {
        g.gain.setTargetAtTime(0, ac.currentTime, 0.1);
        setTimeout(() => { try { src.stop(); } catch (e) { /* ignore */ } g.disconnect(); }, 400);
      },
    };
  },
};

// ---------------------------------------------------------------------------
// The sound of one race: an engine per truck (the player's loudest), the
// crowd, and effects for the race's events. Call update() after every
// race.update(); stop() when leaving.
// ---------------------------------------------------------------------------
class RaceAudio {
  constructor(race, opts = {}) {
    this.race = race;
    this.engines = opts.crowdOnly ? [] : race.cars.map(c => Sfx.engine(race.vehicle, c.human ? 1 : 0.3));
    this.crowd = Sfx.crowd();
    // The Highlands: rain all race, and now and then a sheep.
    this.highland = race.track.def.setting === 'highland';
    this.rain = this.highland ? Sfx.rain() : null;
    this.baaT = 3 + Math.random() * 6;
    this.count = null;
    this.paused = false;
  }

  update() {
    const race = this.race;
    if (this.crowd) this.crowd.update(this.paused ? 0 : race.excitement());
    if (this.rain) this.rain.update(!this.paused);
    if (this.highland && !this.paused && (this.baaT -= 1 / 60) <= 0) {
      Sfx.baa(0.4 + Math.random() * 0.6);
      this.baaT = 6 + Math.random() * 12;
    }
    race.cars.forEach((car, i) => {
      const e = this.engines[i];
      if (!e) return;
      if (this.paused) { e.update(0, 0, 0, car.surf, true); return; }
      const speed = Math.hypot(car.vx, car.vy);
      const ctl = car.ctl || { throttle: 0 };
      // No gears: revs follow road speed, and race when the wheels are off the ground.
      const r = car.air ? Math.min(1.1, speed / car.ph.top + 0.35 * ctl.throttle) : U.clamp(speed / car.ph.top, 0, 1.1);
      const grind = car.air ? 0 : U.clamp(speed / 160 + Math.abs(car.slide) / 50, 0, 1);
      e.update(r, ctl.throttle, grind, car.surf);
    });
    if (this.paused) return;

    // Countdown beeps.
    if (race.time < 0.5) {
      const n = Math.ceil(-race.time);
      if (n !== this.count && n <= 3) {
        if (n > 0) Sfx.beep(440, 0.15);
        else Sfx.beep(880, 0.4);
        this.count = n;
      }
    }

    for (const ev of race.events) {
      const k = this.near(ev.car);
      if (ev.type === 'land') Sfx.land(k * U.clamp(ev.v / 150, 0.2, 1));
      else if (ev.type === 'wall') Sfx.wall(k * U.clamp(ev.v / 120, 0.15, 1));
      else if (ev.type === 'bump') Sfx.bump(Math.max(k, this.near(ev.other)) * U.clamp(ev.v / 100, 0.15, 1));
      else if (ev.type === 'splash') Sfx.splash(k);
      else if (ev.car.human && ev.type === 'lap') {
        if (ev.car.lap === race.laps - 1) Sfx.finalLap();
        else Sfx.lap();
      } else if (ev.car.human && ev.type === 'finish') {
        Sfx.fanfare(race.positionOf(ev.car) === 1);
      }
    }
  }

  // The player's own truck is loudest; the others are quieter.
  near(car) {
    return !car || car.human ? 1 : 0.45;
  }

  stop() {
    for (const e of this.engines) if (e) e.stop();
    if (this.crowd) this.crowd.stop();
    if (this.rain) this.rain.stop();
  }
}
