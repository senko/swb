'use strict';

// ---------------------------------------------------------------------------
// The atmosphere over the world (since 0.32.0). Everything is painted once per
// track into a few screen-sized layers; a frame only lays them over the
// picture (a handful of drawImage calls, blended by the GPU). ?fx=off turns it
// off; ?fx=haze,sun,shade,clouds,shafts picks parts (for testing); the light
// is ordered-dithered, pixel-art style, unless smooth is among them.
//   haze    the far side of the view (the top) fades towards the sky's colour
//   sun     a soft glow of light from the upper left ('screen'); the moon at night
//   shade   light falling off away from the sun, and a vignette ('multiply')
//   clouds  cloud shadows drifting across the ground ('multiply')
//   shafts  light shafts through the trees, slowly breathing ('screen'), mornings
// The light follows the player's clock and the sun (`sunTimes`, at FX_LAT):
// morning, day, a pink and gold evening, and night, moonlit, with windows,
// headlights and the Christmas lights glowing (those glow a little by day too).
// ?hour=H tries an hour (?winter=MM-DD the day). It changes only before or
// after a race, never during one. On a snowy track (winter) the haze, shade
// and clouds are the snow's. The player's L key (`Looks`) chooses how much of
// it to show; ?fx and ?hour override that choice.
// ---------------------------------------------------------------------------
// The looks the L key cycles through (since 0.39.0), kept in this browser:
// FULL is the light by the clock, DAY always the day's light (cars and boats
// easier to tell apart than at night), PLAIN no atmosphere (for slow devices).
// A change shows at once, even during a race: the player asked for it.
const LOOKS = ['FULL', 'DAY', 'PLAIN'];
const Looks = {
  KEY: 'super-on-and-off-road.looks',
  mode: 'FULL',
  load() {
    try { const v = localStorage.getItem(this.KEY); if (LOOKS.includes(v)) this.mode = v; } catch (e) { /* storage blocked */ }
  },
  // The next looks; returns its name for the on-screen note.
  cycle() {
    this.mode = LOOKS[(LOOKS.indexOf(this.mode) + 1) % LOOKS.length];
    try { localStorage.setItem(this.KEY, this.mode); } catch (e) { /* ignore */ }
    return this.mode;
  },
};

// How far night is lifted towards no darkening at all (0..1).
const NIGHT_LIFT = 0.15;

const FX_SKY = {
  stadium:  { haze: ['#f0d8a8', 0.20], sun: ['#ffd890', 0.34], shade: ['#7c6c88', 0.30], clouds: ['#7c7490', 0.20],
              night: ['#a8b0d0', '#646c98'], flood: true },
  forest:   { haze: ['#c8d8d4', 0.18], sun: ['#fff0c8', 0.22], shade: ['#687c80', 0.34], clouds: null, shafts: ['#fff4d0', 0.16],
              night: ['#7c8cbc', '#323e68'] },
  snow:     { haze: ['#e0ecff', 0.22], sun: ['#fff4e0', 0.26], shade: ['#7080b0', 0.30], clouds: ['#7888b8', 0.18],
              night: ['#a0b0e0', '#4c5890'] },
  highland: { haze: ['#c0c8d0', 0.26], sun: null,                shade: ['#788090', 0.30], clouds: ['#687080', 0.28],
              night: ['#808ab4', '#38426c'] },
  village:  { haze: ['#d0e4f8', 0.12], sun: ['#ffe0a0', 0.22], shade: ['#7c7890', 0.28], clouds: ['#7c80a0', 0.16],
              night: ['#8494c4', '#3a4676'] },
  woodland: { haze: ['#d4e0cc', 0.10], sun: ['#ffe8b0', 0.18], shade: ['#6c7c78', 0.30], clouds: ['#708090', 0.18], shafts: ['#fff0c0', 0.12],
              night: ['#7c8cbc', '#323e68'] },
  coast:    { haze: ['#d8ecf8', 0.14], sun: ['#fff0c0', 0.28], shade: ['#6c7898', 0.26], clouds: ['#6c7c9c', 0.14],
              night: ['#8494c4', '#34426e'] },
  city:     { haze: ['#283868', 0.22], sun: null,                shade: ['#504c78', 0.34], clouds: null, always: 'night' },
};

// What each time of day does to the light, and how much the lamps glow
// (bulbs: Christmas lights; windows: the share of windows lit; lamps: cars).
const PHASES = {
  morning: { sun: '#fff0d0', haze: 1.2, shafts: true, bulbs: 0.45 },
  day:     { bulbs: 0.35 },
  evening: { sun: ['#ffc070', '#ff8098'], sunK: 1.45, haze: '#f4b0a0', shade: '#5c4c88', bulbs: 0.8, windows: 0.35, lamps: 0.5 },
  night:   { bulbs: 1, windows: 0.6, lamps: 1 },
};
const FX_LAT = 45;   // about Zagreb, until the game knows where the player is

// Sunrise and sunset, in local hours, on a date (declination by the day of the
// year, half a day's length from the latitude; noon at 12, 13 in summer time).
function sunTimes(date) {
  const y = date.getFullYear();
  const doy = (Date.UTC(y, date.getMonth(), date.getDate()) - Date.UTC(y, 0, 0)) / 864e5;
  const dec = -23.44 * Math.cos(2 * Math.PI * (doy + 10) / 365) * Math.PI / 180;
  const half = Math.acos(U.clamp(-Math.tan(FX_LAT * Math.PI / 180) * Math.tan(dec), -1, 1)) * 12 / Math.PI;
  const noon = 12 + (new Date(y, 0, 1).getTimezoneOffset() - date.getTimezoneOffset()) / 60;
  return [noon - half, noon + half];
}
function phaseAt(date, hour) {
  const [rise, set] = sunTimes(date);
  if (hour < rise - 0.5 || hour >= set + 0.75) return 'night';
  if (hour < rise + 3) return 'morning';
  if (hour >= set - 1.5) return 'evening';
  return 'day';
}

(function () {
  if (typeof location === 'undefined') return;
  const q = /[?&]fx(?:=([^&]*))?/.exec(location.search) || [];
  if (q[1] === 'off') return;
  const want = new Set((q[1] || '').split(',').filter(Boolean).map(decodeURIComponent));
  if (![...want].some(k => k !== 'smooth')) ['haze', 'sun', 'shade', 'clouds', 'shafts'].forEach(k => want.add(k));
  const hourQ = /[?&]hour=([\d.]+)/.exec(location.search), dayQ = /[?&]winter=(\d\d)-(\d\d)/.exec(location.search);
  const phaseNow = () => {
    if (Looks.mode === 'DAY' && !hourQ) return 'day';
    const now = new Date(), date = dayQ ? new Date(now.getFullYear(), dayQ[1] - 1, +dayQ[2]) : now;
    return phaseAt(date, hourQ ? +hourQ[1] : now.getHours() + now.getMinutes() / 60);
  };
  const W = SCREEN_W, H = SCREEN_H;
  const BAYER = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
  const rgba = (hex, a) => { const [r, g, b] = U.rgb(hex); return `rgba(${r},${g},${b},${a})`; };
  const mixWhite = (hex, k) => { const c = U.rgb(hex); return U.hex(...c.map(v => Math.round(255 + (v - 255) * k))); };
  const hash = (a, b) => { const x = Math.sin(a * 127.1 + b * 311.7) * 43758.5453; return x - Math.floor(x); };

  // Ordered dithering: every channel to steps of `step`, the 4×4 Bayer matrix
  // deciding which pixels round up. Smooth light becomes pixel-art light.
  function dither(cv, step) {
    const ctx = cv.getContext('2d'), img = ctx.getImageData(0, 0, cv.width, cv.height), d = img.data;
    for (let y = 0, i = 0; y < cv.height; y++) {
      for (let x = 0; x < cv.width; x++, i += 4) {
        const t = (BAYER[(x & 3) + (y & 3) * 4] + 0.5) / 16;
        for (let k = 0; k < 4; k++) d[i + k] = Math.min(255, Math.floor(d[i + k] / step + t) * step);
      }
    }
    ctx.putImageData(img, 0, 0);
    return cv;
  }

  // A soft round glow, cached per colour and size.
  const glows = new Map();
  function glow(col, r) {
    const key = col + r;
    if (!glows.has(key)) {
      const [cv, ctx] = U.canvas(r * 2 + 1, r * 2 + 1);
      const g = ctx.createRadialGradient(r + 0.5, r + 0.5, 0, r + 0.5, r + 0.5, r + 0.5);
      g.addColorStop(0, rgba(col, 0.9));
      g.addColorStop(0.35, rgba(col, 0.35));
      g.addColorStop(1, rgba(col, 0));
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, r * 2 + 1, r * 2 + 1);
      glows.set(key, cv);
    }
    return glows.get(key);
  }

  // Value noise, periodic across the width so the layer tiles as it drifts.
  function cloudLayer(rnd, [tint, k]) {
    const s = 4, w = W / s, h = Math.ceil(H / s);
    const octave = cell => {
      const nx = Math.round(w / cell), ny = Math.ceil(h / cell) + 1, g = [];
      for (let i = 0; i < nx * ny; i++) g.push(rnd());
      return (x, y) => {
        const fx = x / cell, fy = y / cell, x0 = Math.floor(fx), y0 = Math.floor(fy);
        const u = (fx - x0) * (fx - x0) * (3 - 2 * (fx - x0)), v = (fy - y0) * (fy - y0) * (3 - 2 * (fy - y0));
        const at = (i, j) => g[(U.mod(i, nx)) + Math.min(j, ny - 1) * nx];
        const a = at(x0, y0) + (at(x0 + 1, y0) - at(x0, y0)) * u;
        const b = at(x0, y0 + 1) + (at(x0 + 1, y0 + 1) - at(x0, y0 + 1)) * u;
        return a + (b - a) * v;
      };
    };
    const o = [octave(24), octave(12), octave(6)];
    const [small, sctx] = U.canvas(w, h);
    const img = sctx.createImageData(w, h), d = img.data, [r, g, b] = U.rgb(tint);
    for (let y = 0, i = 0; y < h; y++) {
      for (let x = 0; x < w; x++, i += 4) {
        const n = o[0](x, y) * 0.55 + o[1](x, y) * 0.3 + o[2](x, y) * 0.15;
        const c = k * U.clamp((n - 0.52) / 0.14, 0, 1);
        d[i] = 255 + (r - 255) * c; d[i + 1] = 255 + (g - 255) * c; d[i + 2] = 255 + (b - 255) * c; d[i + 3] = 255;
      }
    }
    sctx.putImageData(img, 0, 0);
    // Scaled up smoothly (three tiles across, so the seam blurs too).
    const [wide, wctx] = U.canvas(w * 3, h);
    for (let t = 0; t < 3; t++) wctx.drawImage(small, t * w, 0);
    const [cv, ctx] = U.canvas(W, H);
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(wide, -W, 0, W * 3, h * s);
    return cv;
  }

  // The light of a setting at a time of day (and under winter's snow).
  function skyFor(setting, phase, snowy) {
    const base = FX_SKY[setting] || FX_SKY.stadium, sky = { ...base };
    if (base.always) phase = 'day';   // its own light, whatever the hour
    if (snowy && setting !== 'snow' && !base.always) for (const k of ['haze', 'shade', 'clouds']) sky[k] = FX_SKY.snow[k];
    if (phase === 'night') {
      const [moon, dark] = base.night;
      return { ...sky, sun: ['#a8b8f0', 0.10], haze: ['#101830', 0.30], shade: null, clouds: sky.clouds && [sky.clouds[0], sky.clouds[1] * 0.6],
        shafts: null, night: [moon, dark] };
    }
    const ph = PHASES[phase];
    if (ph.haze && sky.haze) sky.haze = typeof ph.haze === 'string' ? [ph.haze, sky.haze[1]] : [sky.haze[0], sky.haze[1] * ph.haze];
    if (ph.sun && sky.sun) sky.sun = [ph.sun, sky.sun[1] * (ph.sunK || 1)];
    if (ph.shade && sky.shade) sky.shade = [ph.shade, sky.shade[1]];
    if (!ph.shafts) sky.shafts = null;
    sky.night = null;
    return sky;
  }

  function build(track, phase) {
    const setting = track.def.setting, base = FX_SKY[setting] || FX_SKY.stadium;
    const sky = skyFor(setting, phase, Render.winter && Render.winter.snow), L = {};
    if (want.has('shade') && sky.night) {
      // Night: everything under moonlight from the upper left; the stadium
      // under floodlights.
      const [cv, ctx] = U.canvas(W, H), [moon, dark] = sky.night;
      const g = ctx.createRadialGradient(-30, -50, 0, -30, -50, 640);
      g.addColorStop(0, moon);
      g.addColorStop(1, dark);
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, W, H);
      if (base.flood) {
        ctx.globalCompositeOperation = 'screen';
        for (const [x, y] of [[40, 40], [W - 40, 40], [40, H - 20], [W - 40, H - 20]]) {
          const f = ctx.createRadialGradient(x, y, 0, x, y, 230);
          f.addColorStop(0, 'rgba(200,204,220,0.55)');
          f.addColorStop(1, 'rgba(200,204,220,0)');
          ctx.fillStyle = f;
          ctx.fillRect(0, 0, W, H);
        }
      }
      ctx.globalCompositeOperation = 'multiply';
      const v = ctx.createRadialGradient(W / 2, H / 2, H * 0.45, W / 2, H / 2, W * 0.62);
      v.addColorStop(0, '#ffffff');
      v.addColorStop(1, '#b0b0c8');
      ctx.fillStyle = v;
      ctx.fillRect(0, 0, W, H);
      // A little lighter overall: dark, but you can still see the road.
      ctx.globalCompositeOperation = 'source-over';
      ctx.globalAlpha = NIGHT_LIFT;
      ctx.fillStyle = '#ffffff';
      ctx.fillRect(0, 0, W, H);
      ctx.globalAlpha = 1;
      L.night = cv;
    }
    if (want.has('haze') && sky.haze) {
      const [cv, ctx] = U.canvas(W, H), [col, a] = sky.haze;
      const g = ctx.createLinearGradient(0, VIEW_TOP, 0, VIEW_TOP + (H - VIEW_TOP) * 0.65);
      g.addColorStop(0, rgba(col, a));
      g.addColorStop(0.5, rgba(col, a * 0.35));
      g.addColorStop(1, rgba(col, 0));
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, W, H);
      L.haze = cv;
    }
    if (want.has('sun') && sky.sun) {
      // One colour, or a core and the colour it fades out in (the evening).
      const [cv, ctx] = U.canvas(W, H), [col, a] = sky.sun, [c0, c1] = [].concat(col, col);
      const g = ctx.createRadialGradient(-30, -50, 0, -30, -50, 420);
      g.addColorStop(0, rgba(c0, a));
      g.addColorStop(0.4, rgba(c1, a * 0.45));
      g.addColorStop(1, rgba(c1, 0));
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, W, H);
      L.sun = cv;
    }
    if (want.has('shade') && sky.shade) {
      const [cv, ctx] = U.canvas(W, H), [col, k] = sky.shade;
      ctx.fillStyle = '#ffffff';
      ctx.fillRect(0, 0, W, H);
      const g = ctx.createLinearGradient(0, 0, W, H);
      g.addColorStop(0, '#ffffff');
      g.addColorStop(0.45, mixWhite(col, k * 0.25));
      g.addColorStop(1, mixWhite(col, k));
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, W, H);
      ctx.globalCompositeOperation = 'multiply';
      const v = ctx.createRadialGradient(W / 2, H / 2, H * 0.45, W / 2, H / 2, W * 0.62);
      v.addColorStop(0, '#ffffff');
      v.addColorStop(1, mixWhite(col, k * 0.9));
      ctx.fillStyle = v;
      ctx.fillRect(0, 0, W, H);
      L.shade = cv;
    }
    if (want.has('clouds') && sky.clouds) L.clouds = cloudLayer(U.rng(setting.length * 7919 + 17), sky.clouds);
    if (want.has('shafts') && sky.shafts) {
      const [cv, ctx] = U.canvas(W, H), [col, a] = sky.shafts, rnd = U.rng(4242);
      // Long beams slanting down from the upper left, soft across their width.
      for (let i = 0; i < 6; i++) {
        const x = -60 + rnd() * (W + 40), w = 14 + rnd() * 26, len = 220 + rnd() * 160;
        ctx.save();
        ctx.translate(x, VIEW_TOP - 20);
        ctx.rotate(-0.55);
        const g = ctx.createLinearGradient(-w / 2, 0, w / 2, 0);
        g.addColorStop(0, rgba(col, 0));
        g.addColorStop(0.5, rgba(col, a * (0.6 + rnd() * 0.4)));
        g.addColorStop(1, rgba(col, 0));
        ctx.fillStyle = g;
        ctx.fillRect(-w / 2, 0, w, len);
        // Fading out along their length.
        ctx.globalCompositeOperation = 'destination-out';
        const f = ctx.createLinearGradient(0, 0, 0, len);
        f.addColorStop(0, 'rgba(0,0,0,0.2)');
        f.addColorStop(0.5, 'rgba(0,0,0,0)');
        f.addColorStop(1, 'rgba(0,0,0,1)');
        ctx.fillStyle = f;
        ctx.fillRect(-w / 2, 0, w, len);
        ctx.restore();
      }
      L.shafts = cv;
    }
    if (!want.has('smooth')) for (const k in L) dither(L[k], k === 'shade' || k === 'clouds' || k === 'night' ? 6 : 5);

    // The lamps: what glows over the darkened picture.
    const glowing = base.always ? { bulbs: 1 } : PHASES[phase];
    L.glow = glowing;
    const px = Render.trackCanvas.getContext('2d').getImageData(0, 0, W, H).data;
    const at = (x, y) => (x >= 0 && y >= 0 && x < W && y < H ? (y * W + x) * 4 : -1);
    const is = (i, [r, g, b]) => i >= 0 && px[i] === r && px[i + 1] === g && px[i + 2] === b;
    // Christmas lights: those drawn each frame, and those baked into the track
    // image (on houses' eaves, the baubles on trees), found by their colours.
    L.bulbs = Render.bulbs.map(b => ({ x: b.x, y: b.y, col: b.col, ph: b.ph, sp: b.sp, star: b.star }));
    if (Render.bulbs.length || (Render.winter && Render.winter.lights)) {
      const seen = new Set(L.bulbs.map(b => b.y * W + b.x)), cols = BULBS.map(c => [c, U.rgb(c)]);
      for (let i = 0; i < W * H; i++) {
        if (seen.has(i)) continue;
        const c = cols.find(([, rgb]) => is(i * 4, rgb));
        if (c) L.bulbs.push({ x: i % W, y: Math.floor(i / W), col: c[0], ph: hash(i, 1) * 6.283, sp: 1.6 + hash(i, 2) * 2.4 });
      }
    }
    // Windows: a share of them lit, where nothing was baked over them; each
    // house's lights and their glow painted once, into a little image of its own.
    L.houses = [];
    if (glowing.windows) {
      const dark = U.rgb('#2a2a30'), halo = glowing.windows >= 0.5 ? 0.8 : 0.45;
      for (const tr of Render.trees) {
        if (!tr.windows) continue;
        const [cv, hctx] = U.canvas(tr.img.width + 12, tr.img.height + 12);
        let any = false;
        for (const [x, y, w, h] of tr.windows) {
          const sx = tr.sx + x, sy = tr.sy + y;
          if (hash(sx, sy) >= glowing.windows) continue;
          const col = WINDOW_LIGHT[Math.floor(hash(sy, sx) * 3)];
          let shown = 0;
          hctx.fillStyle = col;
          for (let yy = sy; yy < sy + h; yy++) {
            for (let xx = sx; xx < sx + w; xx++) {
              if (!is(at(xx, yy), dark)) continue;
              hctx.fillRect(xx - tr.sx + 6, yy - tr.sy + 6, 1, 1);
              shown++;
            }
          }
          if (!shown) continue;
          hctx.globalAlpha = halo;
          hctx.globalCompositeOperation = 'lighter';
          hctx.drawImage(glow(col, 5), x + w / 2 + 0.5, y + h / 2 + 0.5);
          hctx.globalAlpha = 1;
          hctx.globalCompositeOperation = 'source-over';
          any = true;
        }
        if (any) L.houses.push({ img: cv, x: tr.sx - 6, y: tr.sy - 6, depth: tr.sy + tr.oy });
      }
    }
    L.bulbs.sort((a, b) => a.y - b.y);
    return L;
  }

  // What glows, drawn into a layer of its own and then added to the picture.
  // Back to front, like the picture itself: everything standing in front of a
  // light (a car, a tree, a house) erases it from the layer, so no light shows
  // through anything. The beams lie on the ground, under all of it.
  const [lc, lctx] = U.canvas(W, H);
  const YOU_LIT = 0.3;   // how much of your car's own colour comes back at night
  // A boat's lamps (Sprites.boatVoxel's navigation lights): along, across
  // (+ to starboard) and up, in world units, colour and strength.
  const BOAT_LAMPS = [[1.9, -2.1, 5.3, '#ff4a38', 0.8], [1.9, 2.1, 5.3, '#5cff7c', 0.8], [-0.5, 0, 6.2, '#ffffff', 0.7]];
  function lights(ctx, race, L, time) {
    const g = L.glow, k = g.bulbs || 0, t = race.track;
    if (!g.lamps && !k && !L.houses.length) return;
    lctx.globalCompositeOperation = 'source-over';
    lctx.globalAlpha = 1;
    lctx.clearRect(0, 0, W, H);
    const boat = VEHICLES[t.def.vehicle].model === 'boat';
    const cars = race.cars.map(car => {
      const [sx, sy] = toScreen(car.x, car.y, car.z);
      return { car, img: Sprites.truck(car.paint, car.a), x: Math.round(sx - TRUCK_ORIGIN[0]), y: Math.round(sy - TRUCK_ORIGIN[1]),
        depth: toScreen(car.x, car.y, t.heightAt(car.x, car.y))[1] };
    });
    if (g.lamps) {
      lctx.globalAlpha = g.lamps;
      Render.headlights(lctx, race, null, true);
      lctx.globalAlpha = 1;
      lctx.globalCompositeOperation = 'destination-out';
      for (const c of cars) lctx.drawImage(c.img, c.x, c.y);
      for (const tr of Render.trees) {
        if (cars.some(c => tr.sx < c.x + 72 && tr.sx + tr.img.width > c.x - 46 && tr.sy < c.y + 64 && tr.sy + tr.img.height > c.y - 46)) {
          lctx.drawImage(tr.img, tr.sx, tr.sy);
        }
      }
    }
    lctx.globalCompositeOperation = 'lighter';
    const B = L.bulbs;
    let bi = 0;
    const bulbsTo = y => {
      for (; bi < B.length && B[bi].y < y; bi++) {
        const b = B[bi], v = b.star ? 1 : Math.sin(time * b.sp + b.ph);
        if (!k || v < -0.2) continue;
        lctx.globalAlpha = k * (v > 0.45 ? 0.75 : 0.4);
        lctx.drawImage(glow(b.col, 3), b.x - 3, b.y - 3);
        if (k > 0.6) {
          lctx.globalAlpha = 1;
          lctx.fillStyle = b.col;
          lctx.fillRect(b.x, b.y, 1, 1);
        }
      }
      lctx.globalAlpha = 1;
    };
    const items = [...L.houses, ...cars].sort((a, b) => a.depth - b.depth);
    for (const it of items) {
      bulbsTo(it.depth);
      if (!it.car) {
        lctx.drawImage(it.img, it.x, it.y);
        continue;
      }
      lctx.globalCompositeOperation = 'destination-out';
      lctx.drawImage(it.img, it.x, it.y);
      lctx.globalCompositeOperation = 'lighter';
      // At night your own car is lit, so you can find it in the dark: its own
      // colours added back over the darkened picture. Whatever stands in
      // front of it (a tree, a house: further down the world) still hides it.
      if (L.night && it.car === race.human) {
        lctx.globalAlpha = YOU_LIT;
        lctx.drawImage(it.img, it.x, it.y);
        lctx.globalAlpha = 1;
        const w = it.img.width, h = it.img.height;
        lctx.globalCompositeOperation = 'destination-out';
        for (const tr of Render.trees) {
          if (tr.y > it.car.y && tr.sx < it.x + w && tr.sx + tr.img.width > it.x && tr.sy < it.y + h && tr.sy + tr.img.height > it.y) {
            lctx.drawImage(tr.img, tr.sx, tr.sy);
          }
        }
        lctx.globalCompositeOperation = 'lighter';
      }
      if (!g.lamps) continue;
      // Its own lamps, on the face it shows: the front when it faces down the
      // screen, the back when it faces up, fading out as it turns side-on
      // (the face edge-on to the camera, hidden by the body).
      const car = it.car, ca = Math.cos(car.a), sa = Math.sin(car.a);
      if (boat) {
        // A boat's navigation lights instead: red to port, green to
        // starboard, white on top, seen from every side.
        for (const [f, l, z, col, a] of BOAT_LAMPS) {
          lctx.globalAlpha = g.lamps * a;
          const [x, y] = toScreen(car.x + ca * f - sa * l, car.y + sa * f + ca * l, car.z + z);
          lctx.drawImage(glow(col, 2), Math.round(x) - 2, Math.round(y) - 2);
        }
        lctx.globalAlpha = 1;
        continue;
      }
      // Small: a lamp, not the car lit up.
      for (const [f, col, face, a] of [[6, '#fff4d0', sa, 0.7], [-6, '#ff3020', -sa, 0.55]]) {
        const seen = U.clamp((face - 0.05) / 0.35, 0, 1);
        if (!seen) continue;
        lctx.globalAlpha = g.lamps * a * seen;
        for (const l of [-2.5, 2.5]) {
          const [x, y] = toScreen(car.x + ca * f - sa * l, car.y + sa * f + ca * l, car.z + 2.5);
          lctx.drawImage(glow(col, 2), Math.round(x) - 2, Math.round(y) - 2);
        }
      }
      lctx.globalAlpha = 1;
    }
    bulbsTo(Infinity);
    ctx.globalCompositeOperation = 'lighter';
    ctx.drawImage(lc, 0, 0);
    ctx.globalCompositeOperation = 'source-over';
  }

  let forKey = null, layers = null;
  Render.atmosphere = function (ctx, race) {
    if (Looks.mode === 'PLAIN' && q[0] === undefined) return;   // ?fx (any) shows it whatever the looks
    const phase = phaseNow(), idle = race.time <= 0 || race.over;
    const key = [phase, Render.trackCanvas, race.track.def.id].join('|');
    if (!layers || race.track !== layers.track || Render.trackCanvas !== layers.canvas ||
        (key !== forKey && (idle || layers.looks !== Looks.mode))) {
      forKey = key;
      layers = build(race.track, phase);
      layers.track = race.track;
      layers.canvas = Render.trackCanvas;
      layers.looks = Looks.mode;
    }
    const L = layers, time = race.time || performance.now() / 1000;
    if (L.clouds) {
      const off = U.mod(time * 5, W);
      ctx.globalCompositeOperation = 'multiply';
      ctx.drawImage(L.clouds, Math.round(off), 0);
      ctx.drawImage(L.clouds, Math.round(off) - W, 0);
    }
    if (L.night) { ctx.globalCompositeOperation = 'multiply'; ctx.drawImage(L.night, 0, 0); }
    if (L.shade) { ctx.globalCompositeOperation = 'multiply'; ctx.drawImage(L.shade, 0, 0); }
    ctx.globalCompositeOperation = 'source-over';
    if (L.haze) ctx.drawImage(L.haze, 0, 0);
    ctx.globalCompositeOperation = 'screen';
    if (L.sun) ctx.drawImage(L.sun, 0, 0);
    if (L.shafts) {
      ctx.globalAlpha = 0.65 + 0.35 * Math.sin(time * 0.35);
      ctx.drawImage(L.shafts, 0, 0);
      ctx.globalAlpha = 1;
    }
    ctx.globalCompositeOperation = 'source-over';
    // What glows, over all of it.
    lights(ctx, race, L, time);
  };
})();
