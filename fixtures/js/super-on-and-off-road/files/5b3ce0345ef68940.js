'use strict';

// ---------------------------------------------------------------------------
// Track: turns a hand-written layout (TRACKS in data.js) into
//   - the racing line: the centre line resampled every STEP units, with
//     tangents, curvature and the track height at each sample;
//   - hidden world-sized maps: nearest sample, distance from the centre line,
//     surface id and ground height per world cell.
// A layout may cross itself. Where it does, the maps hold whichever branch is
// nearer, which is road either way, so the crossing has no walls; a car is
// located on its own branch by passing the sample it was last at.
// No DOM here, so races can run headlessly; Render paints the image.
// ---------------------------------------------------------------------------
const STEP = 2;          // spacing of racing-line samples
const BERM = 7;          // width of the raised bank outside the track edge
const BERM_H = 7;        // height of the bank and the ground beyond it (a track's `bank` overrides it)
const BANK = 14;         // beyond the berm, hills ease back down to BERM_H over this
const RAGGED = 1.25;     // the stadium's sand and mud bands, stretched for their ragged ends
const SEA_H = -6;        // the sea, below the road and the land (so bridges stand over it)
const LAKE_BANK = 0.5;   // a frozen lake's level: its banks are low ridges of ploughed snow
const SHORE_BLEND = 7;   // over how many units either side of a shore the bank changes height
const GAP_DIP = 1.5;     // how far a drawbridge's gap dips: a car that falls short drives out
const CLIFF_H = 12;      // islands: the height of the rock, at a cliff facing the camera
const BEACH_W = 14;      // and the width of the sand where a shore rises gently out of the sea
const BEACH_FADE = 10;   // an island's beach box fades into its cliffs over this

class Track {
  constructor(def) {
    this.def = def;
    this.w = def.width;
    this.bank = def.bank ?? BERM_H;
    this.buildLine();
    this.buildProfile();
    this.buildMaps();
    this.s0 = this.nearestSample(def.start[0], def.start[1]) * STEP;
  }

  // Centripetal Catmull-Rom through the points (no overshoot on uneven
  // spacing), resampled at even STEP intervals.
  buildLine() {
    const pts = this.def.points, n = pts.length;
    const dense = [];
    for (let i = 0; i < n; i++) {
      const p0 = pts[(i - 1 + n) % n], p1 = pts[i], p2 = pts[(i + 1) % n], p3 = pts[(i + 2) % n];
      for (let k = 0; k < 24; k++) dense.push(catmullRom(p0, p1, p2, p3, k / 24));
    }
    dense.push(dense[0]);
    const xs = [], ys = [];
    let carry = 0;
    for (let i = 1; i < dense.length; i++) {
      const [ax, ay] = dense[i - 1], [bx, by] = dense[i];
      const len = Math.hypot(bx - ax, by - ay);
      let d = carry;
      while (d < len) {
        xs.push(ax + (bx - ax) * d / len);
        ys.push(ay + (by - ay) * d / len);
        d += STEP;
      }
      carry = d - len;
    }
    const N = xs.length;
    this.n = N;
    this.length = N * STEP;
    this.xs = Float32Array.from(xs);
    this.ys = Float32Array.from(ys);
    this.tx = new Float32Array(N);
    this.ty = new Float32Array(N);
    for (let i = 0; i < N; i++) {
      const a = (i + 1) % N, b = (i - 1 + N) % N;
      const dx = xs[a] - xs[b], dy = ys[a] - ys[b], l = Math.hypot(dx, dy) || 1;
      this.tx[i] = dx / l;
      this.ty[i] = dy / l;
    }
    // Curvature (radians per unit) over a short window, for the AI's braking.
    this.curv = new Float32Array(N);
    const K = 4;
    for (let i = 0; i < N; i++) {
      const a = (i + K) % N, b = (i - K + N) % N;
      const turn = Math.atan2(this.ty[a], this.tx[a]) - Math.atan2(this.ty[b], this.tx[b]);
      this.curv[i] = Math.abs(wrapAngle(turn)) / (2 * K * STEP);
    }
  }

  // Track height and surface at each sample, from the features. h is the
  // driving surface; side is the ground either side of it, which follows
  // hills but not ramps, bumps (they stand on their own) or water.
  buildProfile() {
    const N = this.n;
    this.h = new Float32Array(N);
    this.side = new Float32Array(N);
    this.road = SURF[(this.def.road || 'dirt').toUpperCase()];
    this.surf = new Uint8Array(N).fill(this.road);
    this.along = new Float32Array(N);   // -1..1 through a surface patch, for its shape
    this.under = new Uint8Array(N).fill(this.road);   // the road round a patch
    this.leaf = new Int8Array(N);       // drawbridges: 1 on a leaf, 2 its lip, 3 in the gap
    this.bar = new Uint8Array(N);       // sandbars
    for (const f of this.def.features) {
      const c = this.nearestSample(f.at[0], f.at[1]);
      // The stadium's sand and mud get ragged ends (buildMaps), centred on where they'd end.
      const ragged = this.def.setting === 'stadium' && (f.type === 'sand' || f.type === 'mud');
      const half = Math.round(f.len * (ragged ? RAGGED : 1) / 2 / STEP);
      for (let k = -half; k <= half; k++) {
        const i = U.mod(c + k, N);
        const t = (k + half) / (2 * half);   // 0..1 along the feature
        if (f.type === 'ramp') {
          // Rises steadily, then drops straight down: a launch. With `peak`
          // (0..1, where the top is) it comes down a slope instead.
          const p = f.peak ?? 1;
          this.h[i] = f.height * (t <= p ? t / p : (1 - t) / (1 - p));
          this.surf[i] = SURF.RAMP;
        } else if (f.type === 'drawbridge') {
          // Two leaves rising gently to a narrow gap; the gap dips a little,
          // so a car that falls short can drive out of it.
          const u = Math.abs(t - 0.5) * f.len, g = f.gap / 2;
          if (u > g) {
            this.h[i] = f.height * (f.len / 2 - u) / (f.len / 2 - g);
            this.leaf[i] = u < g + 3 ? 2 : 1;
          } else {
            this.h[i] = f.height - GAP_DIP * 0.5 * (1 + Math.cos(Math.PI * u / g));
            this.leaf[i] = 3;
          }
        } else if (f.type === 'hill') {
          this.h[i] = this.side[i] = f.height * Math.sin(t * Math.PI);
        } else if (f.type === 'bump') {
          // A mogul in the road; the banks stay where they are.
          this.h[i] = f.height * Math.sin(t * Math.PI);
        } else if (f.type === 'bar') {
          // A sandbar across the course: a low, smooth hump of sand under the
          // water (level at its feet), so a fast boat hops off its crest.
          this.h[i] = f.height * (1 - Math.cos(t * Math.PI * 2)) / 2;
          this.surf[i] = SURF.BAR;
          this.bar[i] = 1;
        } else if (f.type === 'water') {
          this.h[i] = -3 * Math.sin(t * Math.PI);
          this.surf[i] = SURF.WATER;
        } else {
          this.surf[i] = SURF[f.type.toUpperCase()];
        }
        if (this.surf[i] !== this.road) this.along[i] = t * 2 - 1;
      }
    }
    // Woods on one side (west of `woods.x`): the road there is wet, its
    // edge a ragged blend over the last `woods.blend` units.
    const wd = this.def.woods;
    if (wd && wd.wet) {
      for (let i = 0; i < N; i++) {
        if (this.xs[i] >= wd.x) continue;
        // Mud and water patches in the wood are edged with the wet road.
        if (this.surf[i] !== this.road) { this.under[i] = SURF[wd.wet.toUpperCase()]; continue; }
        this.surf[i] = SURF[wd.wet.toUpperCase()];
        this.along[i] = U.clamp(1 - (wd.x - this.xs[i]) / wd.blend, 0, 1) * 1.1;
      }
    }
  }

  // World maps, stamped sample by sample: every cell within reach of the
  // line remembers its nearest sample and distance.
  buildMaps() {
    const W = WORLD_W, H = WORLD_H, N = this.n;
    const near = new Int32Array(W * H).fill(-1);
    const dist = new Float32Array(W * H).fill(Infinity);
    const R = this.w + BERM + BANK + 2;
    for (let i = 0; i < N; i++) {
      const sx = this.xs[i], sy = this.ys[i];
      const x0 = Math.max(0, Math.floor(sx - R)), x1 = Math.min(W - 1, Math.ceil(sx + R));
      const y0 = Math.max(0, Math.floor(sy - R)), y1 = Math.min(H - 1, Math.ceil(sy + R));
      for (let y = y0; y <= y1; y++) {
        for (let x = x0; x <= x1; x++) {
          const d = Math.hypot(x + 0.5 - sx, y + 0.5 - sy);
          const c = y * W + x;
          if (d < dist[c]) { dist[c] = d; near[c] = i; }
        }
      }
    }
    // Land and sea: polygons of land (1, or 2 for a resort with beaches),
    // basins of water in them; the rest is sea.
    const land = this.def.land ? new Uint8Array(W * H) : null;
    if (land) {
      for (let y = 0; y < H; y++) {
        for (let x = 0; x < W; x++) {
          const px = x + 0.5, py = y + 0.5;
          if ((this.def.basins || []).some(p => inPolygon(p, px, py))) continue;
          const l = this.def.land.find(l => inPolygon(l.poly, px, py));
          if (l) land[y * W + x] = l.resort ? 2 : 1;
        }
      }
    }
    // A frozen lake (Thin Ice): land inside the shore polygons (their edges
    // ragged), the rest is the lake. The road on it is lake ice; the banks
    // drop from the land's height to the lake's across the shore.
    const frozen = this.def.shore ? new Uint8Array(W * H) : null;
    let bankAt = null;
    if (frozen) {
      const seed = this.def.seed;
      for (let y = 0; y < H; y++) {
        for (let x = 0; x < W; x++) {
          const c = y * W + x;
          const jx = 6 * (hash(c, seed + 61, 6) - 0.5), jy = 6 * (hash(c, seed + 63, 6) - 0.5);
          frozen[c] = this.def.shore.some(p => inPolygon(p, x + 0.5 + jx, y + 0.5 + jy)) ? 0 : 1;
        }
      }
      const sd = shoreDistance(frozen.map(k => 1 - k));
      bankAt = new Float32Array(W * H);
      const mid = (this.bank + LAKE_BANK) / 2;
      for (let c = 0; c < W * H; c++) {
        const k = U.clamp(sd[c] / SHORE_BLEND, 0, 1), e = k * k * (3 - 2 * k);
        bankAt[c] = U.lerp(mid, frozen[c] ? LAKE_BANK : this.bank, e);
      }
    }
    this.frozen = frozen;
    // Islands (Banana Split): land inside the polygons (their edges ragged),
    // sea elsewhere, level with the course. The rock rises sheer where a shore
    // faces the camera (the sea to the south) and gently, over a beach, where
    // it faces away, or all round where the layout asks for beaches (`beach`);
    // isle: 0 sea, 1 sand, 2 rock and the ground on it.
    const isle = this.def.islands ? new Uint8Array(W * H) : null;
    let isleH = null;
    if (isle) {
      const seed = this.def.seed, isles = this.def.islands.map(p => p.points ? p : { points: p });
      // How much of a beach the shore is here (0: by its facing, 1: a beach).
      const beachy = new Float32Array(W * H);
      for (let y = 0; y < H; y++) {
        for (let x = 0; x < W; x++) {
          const c = y * W + x;
          const jx = 5 * (hash(c, seed + 61, 5) - 0.5), jy = 5 * (hash(c, seed + 63, 5) - 0.5);
          const k = isles.findIndex(p => inPolygon(p.points, x + 0.5 + jx, y + 0.5 + jy));
          isle[c] = k < 0 ? 0 : 2;
          const b = k < 0 ? null : isles[k].beach;
          if (b === true) beachy[c] = 1;
          else if (b) {
            const out = Math.hypot(Math.max(0, b[0] - x, x - b[2]), Math.max(0, b[1] - y, y - b[3]));
            const t = U.clamp(1 - out / BEACH_FADE, 0, 1);
            beachy[c] = t * t * (3 - 2 * t);
          }
        }
      }
      // How far to the sea, every way, straight south and straight north.
      const sd = shoreDistance(isle), south = new Float32Array(W * H), north = new Float32Array(W * H);
      for (let x = 0; x < W; x++) {
        for (let y = H - 1; y >= 0; y--) { const c = y * W + x; south[c] = !isle[c] ? 0 : y === H - 1 ? 99 : south[c + W] + 1; }
        for (let y = 0; y < H; y++) { const c = y * W + x; north[c] = !isle[c] ? 0 : y === 0 ? 99 : north[c - W] + 1; }
      }
      this.shore = sd;
      isleH = new Float32Array(W * H);
      for (let c = 0; c < W * H; c++) {
        if (!isle[c]) continue;
        // A gentle shore: sand, then a slope up to the rock. A cliff: the rock
        // at once, easing down northwards (never steeper than the view, so it
        // hides nothing behind it).
        const s = sd[c];
        const gentle = s < BEACH_W ? 0.4 + 1.6 * s / BEACH_W : 2 + (s - BEACH_W) * 0.45;
        const cliff = Math.max(0, CLIFF_H - Math.max(0, south[c] - 8) * 0.5) * (1 - beachy[c]);
        isleH[c] = Math.min(CLIFF_H, Math.max(gentle, cliff));
        // Sand close to the water where the shore faces north, or is a beach.
        if (s < BEACH_W && ((north[c] < BEACH_W && gentle >= cliff) || beachy[c] > 0.5)) isle[c] = 1;
      }
    }
    this.isle = isle;
    const blobs = this.def.setting !== 'stadium';
    const surface = new Uint8Array(W * H).fill(SURF.GRASS);
    const height = new Float32Array(W * H).fill(this.bank);
    const x0 = c => c % W, y0 = c => Math.floor(c / W);
    if (bankAt) height.set(bankAt);
    for (let c = 0; c < W * H; c++) {
      const i = near[c];
      if (i < 0) continue;
      const d = dist[c], side = this.side[i], bank = bankAt ? bankAt[c] : this.bank;
      const smooth = t => t * t * (3 - 2 * t);
      if (d <= this.w) {
        surface[c] = frozen && frozen[c] && this.surf[i] === this.road ? SURF.LAKE : this.surf[i];
        height[c] = this.h[i];
        // Outside the stadium, puddles and patches of leaves, mud or ice are ragged blobs
        // rather than bands across the whole road.
        if (blobs && this.surf[i] !== this.road && this.surf[i] !== SURF.RAMP && this.surf[i] !== SURF.BAR) {
          const a = this.along[i], k = d / this.w;
          if (a * a + k * k * 0.7 > 0.8 + 0.3 * hash(c, this.def.seed)) surface[c] = this.under[i];
        } else if (!blobs && (this.surf[i] === SURF.SAND || this.surf[i] === SURF.MUD)) {
          // In the stadium, sand and mud lie across the whole road; their ends are ragged.
          const seed = this.def.seed;
          const r = 0.55 * hash(c, seed + 21, 6) + 0.25 * hash(c, seed + 23, 2) + 0.2 * hash(c, seed + 25, 1);
          if (Math.abs(this.along[i]) > 2 / RAGGED - 1 + (2 - 2 / RAGGED) * r) surface[c] = this.under[i];
        }
      } else if (d <= this.w + BERM) {
        surface[c] = SURF.BERM;
        height[c] = side + bank * smooth((d - this.w) / BERM) + 1;
      } else {
        const t = U.clamp((d - this.w - BERM) / BANK, 0, 1);
        height[c] = U.lerp(side + bank + 1, bank, smooth(t));
      }
      if (land && !land[c] && d > this.w + BERM) height[c] = SEA_H;
      // A sandbar's hump runs smoothly between the samples (elsewhere the
      // height steps from one sample to the next, as it always has), and on
      // past the buoys, sinking into the sea.
      if (this.bar[i] && !(isle && isle[c] && d > this.w)) {
        const p = this.closest(x0(c) + 0.5, y0(c) + 0.5, i, 2), j = (p.i + 1) % N;
        height[c] = U.lerp(this.h[p.i], this.h[j], p.s / STEP - p.i) * U.clamp(1 - Math.max(0, d - this.w) / 30, 0, 1);
      } else if (isle && d > this.w) {
        // Among the islands, beyond the course: the land, or the sea.
        height[c] = isle[c] ? isleH[c] : 0;
      }
    }
    if (isle) {
      for (let c = 0; c < W * H; c++) if (near[c] < 0) height[c] = isle[c] ? isleH[c] : 0;
    }
    if (land) {
      this.shore = shoreDistance(land);
      for (let c = 0; c < W * H; c++) {
        if (near[c] < 0 && !land[c]) height[c] = SEA_H;
        // Beaches slope down into the sea.
        if (land[c] === 2 && dist[c] > this.w + BERM && this.shore[c] < 8) {
          height[c] = U.lerp(SEA_H + 2, this.bank, this.shore[c] / 8);
        }
      }
    }
    this.land = land;
    // A roundabout: a low round island in the road, driven over.
    const rb = this.def.roundabout;
    if (rb) {
      for (let y = Math.floor(rb.at[1] - rb.r); y <= rb.at[1] + rb.r; y++) {
        for (let x = Math.floor(rb.at[0] - rb.r); x <= rb.at[0] + rb.r; x++) {
          const k = 1 - Math.hypot(x + 0.5 - rb.at[0], y + 0.5 - rb.at[1]) / rb.r;
          if (k > 0) height[y * W + x] += rb.height * k * k * (3 - 2 * k);
        }
      }
    }
    this.near = near;
    this.dist = dist;
    this.surface = surface;
    this.height = height;
  }

  nearestSample(x, y) {
    let best = 0, bd = Infinity;
    for (let i = 0; i < this.n; i++) {
      const d = (this.xs[i] - x) ** 2 + (this.ys[i] - y) ** 2;
      if (d < bd) { bd = d; best = i; }
    }
    return best;
  }

  // Where (x, y) is relative to the racing line: distance along it (s), the
  // signed sideways offset (lat, positive to the right of travel) and the
  // unit vector from the line out to the point. null off the mapped ground.
  // hint, the sample a car was last at, keeps it on its own branch through a
  // crossing; it is dropped once the car is past the edge of that branch
  // (it has turned into the other one).
  locate(x, y, hint) {
    const cx = Math.floor(x), cy = Math.floor(y);
    if (cx < 0 || cy < 0 || cx >= WORLD_W || cy >= WORLD_H) return null;
    if (hint >= 0) {
      const own = this.closest(x, y, hint, 6);
      if (own.d <= this.w + BERM) return own;
    }
    const i0 = this.near[cy * WORLD_W + cx];
    if (i0 < 0) return null;
    return this.closest(x, y, i0, 3);
  }

  // Inside the road of any branch, with a margin of `inset`.
  onRoad(x, y, inset = 0) {
    const cx = Math.floor(x), cy = Math.floor(y);
    if (cx < 0 || cy < 0 || cx >= WORLD_W || cy >= WORLD_H) return false;
    return this.dist[cy * WORLD_W + cx] <= this.w - inset;
  }

  // The nearest point on the line within `reach` samples of i0.
  closest(x, y, i0, reach) {
    let best = null;
    for (let k = -reach; k <= reach - 1; k++) {
      const i = U.mod(i0 + k, this.n), j = (i + 1) % this.n;
      const ax = this.xs[i], ay = this.ys[i];
      const dx = this.xs[j] - ax, dy = this.ys[j] - ay;
      const l2 = dx * dx + dy * dy || 1;
      const t = U.clamp(((x - ax) * dx + (y - ay) * dy) / l2, 0, 1);
      const px = ax + dx * t, py = ay + dy * t;
      const d = Math.hypot(x - px, y - py);
      if (!best || d < best.d) best = { i, t, px, py, d };
    }
    const { i, t, px, py, d } = best;
    // Normal to the right of travel (y points down the screen).
    const rx = -this.ty[i], ry = this.tx[i];
    const lat = (x - px) * rx + (y - py) * ry;
    const nx = d > 1e-3 ? (x - px) / d : rx * Math.sign(lat || 1);
    const ny = d > 1e-3 ? (y - py) / d : ry * Math.sign(lat || 1);
    return { i, s: (i + t) * STEP, lat, d, nx, ny };
  }

  // A point on the racing line at distance s, shifted sideways by lat.
  pointAt(s, lat) {
    const i = U.mod(Math.round(s / STEP), this.n);
    return [this.xs[i] - this.ty[i] * lat, this.ys[i] + this.tx[i] * lat];
  }

  // The sharpest curvature in the next `dist` units after s.
  curvAhead(s, dist) {
    const i0 = Math.round(s / STEP), steps = Math.ceil(dist / STEP);
    let k = 0;
    for (let j = 0; j <= steps; j += 2) k = Math.max(k, this.curv[U.mod(i0 + j, this.n)]);
    return k;
  }

  // Ground height, bilinear so slopes are smooth to drive over.
  heightAt(x, y) {
    const fx = U.clamp(x - 0.5, 0, WORLD_W - 1.001), fy = U.clamp(y - 0.5, 0, WORLD_H - 1.001);
    const x0 = Math.floor(fx), y0 = Math.floor(fy), ax = fx - x0, ay = fy - y0;
    const c = y0 * WORLD_W + x0, h = this.height;
    return U.lerp(U.lerp(h[c], h[c + 1], ax), U.lerp(h[c + WORLD_W], h[c + WORLD_W + 1], ax), ay);
  }

  // Is the edge of the course here (x, y: just past it) a hard wall, which
  // bounces a car off, or a soft one (a track's `soft`; among the islands,
  // the buoys on the sea and the beaches), which slows it?
  hardAt(x, y) {
    if (this.def.soft) return false;
    if (!this.isle) return true;
    const cx = U.clamp(Math.floor(x), 0, WORLD_W - 1), cy = U.clamp(Math.floor(y), 0, WORLD_H - 1);
    return this.isle[cy * WORLD_W + cx] === 2;
  }

  surfaceAt(x, y) {
    const cx = U.clamp(Math.floor(x), 0, WORLD_W - 1), cy = U.clamp(Math.floor(y), 0, WORLD_H - 1);
    return this.surface[cy * WORLD_W + cx];
  }
}

// A fixed pseudo-random 0..1 per cell, smoothed over blocks of `size` cells
// so edges are ragged but not speckled.
function hash(c, seed, size = 4) {
  const x = c % WORLD_W, y = Math.floor(c / WORLD_W);
  const at = (i, j) => {
    let h = Math.imul(i, 374761393) + Math.imul(j, 668265263) + Math.imul(seed, 2654435761);
    h = Math.imul(h ^ (h >>> 13), 1274126177);
    return ((h ^ (h >>> 16)) >>> 0) / 4294967296;
  };
  const i = Math.floor(x / size), j = Math.floor(y / size);
  const fx = (x % size) / size, fy = (y % size) / size;
  return U.lerp(U.lerp(at(i, j), at(i + 1, j), fx), U.lerp(at(i, j + 1), at(i + 1, j + 1), fx), fy);
}

// For each cell, roughly how far it is to the nearest cell of the other kind
// (land to sea, sea to land): a two-pass chamfer distance.
function shoreDistance(land) {
  const W = WORLD_W, H = WORLD_H, out = new Float32Array(W * H);
  const isLand = c => land[c] > 0;
  for (let c = 0; c < W * H; c++) out[c] = Infinity;
  for (let y = 0; y < H; y++) {
    for (let x = 0; x < W; x++) {
      const c = y * W + x;
      if ((x > 0 && isLand(c - 1) !== isLand(c)) || (y > 0 && isLand(c - W) !== isLand(c))
        || (x < W - 1 && isLand(c + 1) !== isLand(c)) || (y < H - 1 && isLand(c + W) !== isLand(c))) out[c] = 0.5;
    }
  }
  const pass = (c, n, k) => { if (isLand(n) === isLand(c) && out[n] + k < out[c]) out[c] = out[n] + k; };
  for (let y = 0; y < H; y++) {
    for (let x = 0; x < W; x++) {
      const c = y * W + x;
      if (x > 0) pass(c, c - 1, 1);
      if (y > 0) pass(c, c - W, 1);
      if (x > 0 && y > 0) pass(c, c - W - 1, 1.414);
      if (x < W - 1 && y > 0) pass(c, c - W + 1, 1.414);
    }
  }
  for (let y = H - 1; y >= 0; y--) {
    for (let x = W - 1; x >= 0; x--) {
      const c = y * W + x;
      if (x < W - 1) pass(c, c + 1, 1);
      if (y < H - 1) pass(c, c + W, 1);
      if (x < W - 1 && y < H - 1) pass(c, c + W + 1, 1.414);
      if (x > 0 && y < H - 1) pass(c, c + W - 1, 1.414);
    }
  }
  return out;
}

// Is (x, y) inside the polygon (a list of [x, y])? Even-odd rule.
function inPolygon(poly, x, y) {
  let inside = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const [xi, yi] = poly[i], [xj, yj] = poly[j];
    if ((yi > y) !== (yj > y) && x < xj + (y - yj) * (xi - xj) / (yi - yj)) inside = !inside;
  }
  return inside;
}

function wrapAngle(a) {
  return a - Math.PI * 2 * Math.round(a / (Math.PI * 2));
}

function catmullRom(p0, p1, p2, p3, u) {
  const knot = (a, b) => Math.sqrt(Math.hypot(b[0] - a[0], b[1] - a[1])) || 1e-4;
  const t0 = 0, t1 = t0 + knot(p0, p1), t2 = t1 + knot(p1, p2), t3 = t2 + knot(p2, p3);
  const t = U.lerp(t1, t2, u);
  const mix = (a, b, ta, tb) => [
    ((tb - t) * a[0] + (t - ta) * b[0]) / (tb - ta),
    ((tb - t) * a[1] + (t - ta) * b[1]) / (tb - ta),
  ];
  const a1 = mix(p0, p1, t0, t1), a2 = mix(p1, p2, t1, t2), a3 = mix(p2, p3, t2, t3);
  const b1 = mix(a1, a2, t0, t2), b2 = mix(a2, a3, t1, t3);
  return mix(b1, b2, t1, t2);
}
