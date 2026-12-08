'use strict';

// ---------------------------------------------------------------------------
// Procedural pixel art. Vehicles (trucks, rally hatchbacks, boats) are small voxel
// models rendered once per paint at TRUCK_ANGLES headings through the same
// three-quarter projection as the world, so they sit on the ground the way the
// terrain does. Trees are drawn once per variant.
// ---------------------------------------------------------------------------
const TRUCK_ANGLES = 32;
const TRUCK_SPRITE = 26;          // square canvas per frame
const TRUCK_ORIGIN = [13, 16];    // where the ground point under the truck lands
const TRUCK_SCALE = 1.25;         // model units → world units

// Dry desert scrub in the stadium: twigs, then shadow, mid and light foliage.
const SCRUB_PALETTES = [
  ['#8a7254', '#6a5a2c', '#a89048', '#d8c070'],
  ['#7e6a50', '#5e5230', '#9c8c50', '#ccbc78'],
  ['#94785a', '#74582a', '#b48e42', '#e0b45c'],
];
// Gorse: the same shrub, dark green and in yellow flower.
const GORSE_PALETTE = ['#2c3a1c', '#24401c', '#3e6a26', '#f0c828'];
// Corsican maquis: dense, dusty evergreen scrub.
const MAQUIS_PALETTE = ['#4a3a24', '#2e3e1c', '#4e6a2a', '#7a9440'];
// Christmas lights and baubles (winter, since 0.31.0).
const BULBS = ['#ff3a30', '#ffd040', '#40e060', '#40a0ff', '#ff70d0'];

// Village houses: wall colour and its shade, and the shutters.
const HOUSE_WALLS = [
  ['#e8dcc0', '#c8b898'], ['#dcb478', '#b8925a'], ['#e4bca4', '#c09a84'],
  ['#b8b0a0', '#948c7c'], ['#f0e8d8', '#cfc4ae'],
];
const SHUTTERS = ['#3a7a50', '#3a6aa0', '#7a4a2a', '#6a8a9a'];

// Summer greens for the Highlands.
const GREEN_PALETTES = [
  ['#1e3a1a', '#3a6428', '#6a9440'],
  ['#24401e', '#44702e', '#78a04a'],
];

// Autumn crowns: shadow, leaf and highlight colours.
const LEAF_PALETTES = [
  ['#7a3410', '#c8641c', '#eca24a'],
  ['#5e1a14', '#a8301c', '#dc6440'],
  ['#7a5c12', '#c49a20', '#f0d264'],
  ['#3a4618', '#66742a', '#a4a844'],
];

// Lit lamps on a car at night: headlights, the light pod, tail lights.
// A boat's navigation lights (never a paint's colour), lit at night too.
const NAV_LIGHTS = { port: '#f02c1c', starboard: '#1ed04a', top: '#fdfdf4' };
const LAMP_COLOURS = { '#f8f0c0': '#fffbe8', '#fff6c8': '#fffbe8', '#b01818': '#ff3a2a',
  [NAV_LIGHTS.port]: '#ff4a38', [NAV_LIGHTS.starboard]: '#5cff7c', [NAV_LIGHTS.top]: '#ffffff' };

// The city at night: art-deco pastels in the dark (wall and its shade),
// window light, and neon.
const TOWER_WALLS = [
  ['#7a5e86', '#644c70'], ['#4e7a7e', '#3e6266'], ['#8a6468', '#704e52'],
  ['#5e6488', '#4a5070'], ['#7a7464', '#625c4e'], ['#4a6280', '#3a4e68'],
  ['#8a7a5a', '#6e6046'],
];
const WINDOW_LIGHT = ['#ffd890', '#ffe8b0', '#ffc070', '#a8e8ff', '#f8f0d8'];
const NEON = ['#ff3c9c', '#30f0f0', '#b060ff', '#60ff80', '#ffb030', '#ff5050'];
// Palms in the dark: trunk, shadow, frond, lit frond.
const PALM_PALETTE = ['#3a2c22', '#132a20', '#1e4430', '#2e6040'];

// A tree's height in screen pixels, trunk included.
function treeHeight(kind, r) {
  if (kind === 'palm') return Math.round(r * 3.2) + 5;
  if (kind === 'lamp') return 17;
  if (kind === 'bush' || kind === 'gorse' || kind === 'maquis') return Math.round(r * 1.5) + 1;
  if (kind === 'rock' || kind === 'stone') return Math.round(r * 0.9) + 1;
  if (kind === 'cactus') return Math.round(r * 2.4) + 2;
  return Math.round(3 + r * 0.5) + Math.round(r * (kind === 'pine' ? 2.6 : 1.8));
}

const Px = {
  rect(ctx, x, y, w, h, c) {
    ctx.fillStyle = c;
    ctx.fillRect(Math.round(x), Math.round(y), Math.round(w), Math.round(h));
  },
  ellipse(ctx, cx, cy, rx, ry, c) {
    ctx.fillStyle = c;
    for (let dy = -ry; dy <= ry; dy++) {
      const half = Math.floor(rx * Math.sqrt(1 - (dy * dy) / (ry * ry)));
      ctx.fillRect(Math.round(cx - half), Math.round(cy + dy), half * 2 + 1, 1);
    }
  },
  // A true round or oval, for wheels: its rows come from an outline half a
  // pixel bigger, so none narrows to the single pixel ellipse() ends in.
  disc(ctx, cx, cy, rx, ry, c) {
    ctx.fillStyle = c;
    for (let dy = -ry; dy <= ry; dy++) {
      const half = Math.floor((rx + 0.5) * Math.sqrt(1 - (dy * dy) / ((ry + 0.5) * (ry + 0.5))));
      ctx.fillRect(Math.round(cx - half), Math.round(cy + dy), half * 2 + 1, 1);
    }
  },
  text(ctx, str, x, y, size, color, align) {
    ctx.font = size + 'px ' + PIXEL_FONT;
    ctx.textAlign = align || 'center';
    ctx.textBaseline = 'top';
    ctx.fillStyle = color;
    ctx.fillText(str, Math.round(x), Math.round(y));
  },
};

// Built vehicle sprites are kept in IndexedDB so later visits skip the build.
// The key hashes everything the pixels come from, so a change to the models,
// paints, shading or view makes the old entry miss.
const SPRITE_DB = 'super-road-race';
const SPRITE_STORE = 'sprites';

const Sprites = {
  trucks: new Map(),   // paint → array of frames

  // Paints still to build: { name (vehicle class), paint, gen }. The class
  // the game starts on goes first; the rest are built a frame at a time in
  // the background, or at once by ensure() when a track needs them.
  pending: [],
  onDone: null,

  // Takes the cached atlases (one per paint, in VEHICLES order) when there
  // are any, and queues every other paint.
  queue(cached, first) {
    let i = 0;
    const later = [];
    for (const [name, veh] of Object.entries(VEHICLES)) {
      const voxel = this.voxelOf(veh.model);
      for (const paint of veh.paints) {
        const atlas = cached && cached[i++];
        if (atlas) this.trucks.set(paint, this.fromAtlas(atlas));
        else (name === first ? this.pending : later).push({ name, paint, gen: this.buildTruck(paint, voxel, veh.night) });
      }
    }
    this.pending.push(...later);
  },

  ready(name) {
    return !this.pending.some(j => j.name === name);
  },

  // One step of the first job in the queue (a frame of one paint).
  step() {
    const job = this.pending[0];
    if (!job) return;
    const r = job.gen.next();
    if (r.done) this.finish(job, r.value);
  },

  // Builds every paint of a class now.
  ensure(name) {
    for (const job of this.pending.filter(j => j.name === name)) {
      let r;
      while (!(r = job.gen.next()).done);
      this.finish(job, r.value);
    }
  },

  finish(job, frames) {
    this.trucks.set(job.paint, frames);
    this.pending = this.pending.filter(j => j !== job);
    if (!this.pending.length && this.onDone) this.onDone();
  },

  cacheKey() {
    const src = [this.truckVoxel, this.hatchVoxel, this.boatVoxel, this.buildTruck, this.outline, U.shade, U.mix, U.hex]
      .map(f => f.toString()).join('') +
      JSON.stringify(Object.values(VEHICLES).map(v => [v.model, v.night, v.paints])) + JSON.stringify(LAMP_COLOURS) +
      [TRUCK_ANGLES, TRUCK_SPRITE, TRUCK_ORIGIN, TRUCK_SCALE, VIEW_Y, VIEW_Z].join();
    let h = 2166136261;
    for (let i = 0; i < src.length; i++) h = Math.imul(h ^ src.charCodeAt(i), 16777619);
    return 'trucks-' + (h >>> 0).toString(16);
  },

  // Calls fn(store) in a transaction; resolves with the request's result, or
  // null when IndexedDB is missing, blocked or slow (private windows, file://
  // in some browsers).
  db(mode, fn) {
    return new Promise(resolve => {
      setTimeout(() => resolve(null), 1500);
      try {
        const open = indexedDB.open(SPRITE_DB, 1);
        open.onupgradeneeded = () => open.result.createObjectStore(SPRITE_STORE);
        open.onerror = () => resolve(null);
        open.onsuccess = () => {
          try {
            const db = open.result;
            const req = fn(db.transaction(SPRITE_STORE, mode).objectStore(SPRITE_STORE));
            req.onsuccess = () => { resolve(req.result || null); db.close(); };
            req.onerror = () => { resolve(null); db.close(); };
          } catch (e) { resolve(null); }
        };
      } catch (e) { resolve(null); }
    });
  },

  loadCache() {
    return this.db('readonly', s => s.get(this.cacheKey()));
  },

  // Stores the built sprites under the current key, dropping older entries.
  saveCache() {
    const paints = Object.values(VEHICLES).flatMap(v => v.paints);
    const atlases = paints.map(p => this.trucks.get(p)).map(frames => {
      const [, ctx] = U.canvas(TRUCK_SPRITE * TRUCK_ANGLES, TRUCK_SPRITE);
      frames.forEach((cv, k) => ctx.drawImage(cv, k * TRUCK_SPRITE, 0));
      return ctx.getImageData(0, 0, TRUCK_SPRITE * TRUCK_ANGLES, TRUCK_SPRITE);
    });
    return this.db('readwrite', s => { s.clear(); return s.put(atlases, this.cacheKey()); });
  },

  fromAtlas(img) {
    const frames = [];
    for (let k = 0; k < TRUCK_ANGLES; k++) {
      const [cv, ctx] = U.canvas(TRUCK_SPRITE, TRUCK_SPRITE);
      ctx.putImageData(img, -k * TRUCK_SPRITE, 0, k * TRUCK_SPRITE, 0, TRUCK_SPRITE, TRUCK_SPRITE);
      frames.push(cv);
    }
    return frames;
  },

  truck(paint, a) {
    const frames = this.trucks.get(paint);
    return frames[U.mod(Math.round(a / (Math.PI * 2) * TRUCK_ANGLES), TRUCK_ANGLES)];
  },

  // The Time Attack ghost's frames for a vehicle class: its model in
  // GHOST.paint, never lit (not at night either). Built the first time a
  // class asks (a Time Attack's start), kept for the session, not cached.
  ghosts: new Map(),
  ghost(name, a) {
    const model = VEHICLES[name].model;
    let frames = this.ghosts.get(model);
    if (!frames) {
      const gen = this.buildTruck(GHOST.paint, this.voxelOf(model), false);
      let r;
      while (!(r = gen.next()).done);
      this.ghosts.set(model, frames = r.value);
    }
    return a === undefined ? null : frames[U.mod(Math.round(a / (Math.PI * 2) * TRUCK_ANGLES), TRUCK_ANGLES)];
  },

  voxelOf(model) {
    return model === 'hatch' ? this.hatchVoxel : model === 'boat' ? this.boatVoxel : this.truckVoxel;
  },

  // One frame of a vehicle in a paint at heading a, built on its own (boats
  // at anchor: scenery, not raced).
  vehicleAt(model, paint, a) {
    const gen = this.buildTruck(paint, this.voxelOf(model), false, [a]);
    let r;
    while (!(r = gen.next()).done);
    return { img: r.value[0], ox: TRUCK_ORIGIN[0], oy: TRUCK_ORIGIN[1] };
  },

  // The truck in model space: u forward (-7..7), v to the right (-4..4),
  // w up (0..7). Returns a colour, or null for empty space.
  truckVoxel(u, v, w, paint) {
    const au = Math.abs(u), av = Math.abs(v);
    // Wheels: big off-road tyres at the four corners, sticking out the sides.
    // Round, with the rim in the middle of the outer face.
    if (av > 2.4 && av < 4.6) {
      const d = Math.hypot(au - 4.5, w - 1.8);
      if (d < 1.8) return d < 0.6 && av > 4 ? '#8a8a8a' : '#1a1a1a';
    }
    if (av > 3.4) return null;
    // Chassis rails under the body.
    if (w >= 1.5 && w < 2.5 && au < 6.5 && av < 2) return '#303030';
    if (w < 2.5) return null;
    // Front bumper and grille.
    if (u > 6.8) return u < 7.6 && w < 4 && av < 3.2 ? '#b8b8b8' : null;
    if (u < -7.2) return null;
    // Body sides and bed floor.
    if (w < 4.2) return av > 2.6 && Math.abs(u + 0.5) < 0.6 ? paint.trim : paint.body;
    // Bed walls behind the cab (open on top).
    if (u < -1.5) return w < 5 && (av > 2.6 || u < -6.6) ? paint.body : null;
    // Bonnet.
    if (w < 4.8) return paint.body;
    // Cab: the windscreen leans back and the sides lean in, up to a flat roof.
    const rise = Math.min(w, 6.4) - 4.8, front = 2.5 - rise * 0.75, side = 3.4 - rise * 0.25;
    if (w >= 7 || u > front || av > side) return null;
    if (w > 6.4) return paint.trim;
    if (u > front - 0.5) return av < side - 0.3 ? '#1c2c48' : paint.body;
    if (av > side - 0.5 && u > -1 && u < front - 0.6) return '#2a3c5c';
    if (u < -0.9 && w > 5.2 && av < 2.5) return '#1c2c48';
    return paint.body;
  },

  // A rally hatchback, in the same model space as the truck but smaller:
  // u -6.3..6.3, v -3.3..3.3, w 0..6.3. Small wheels under the body, a light
  // pod on the nose, a roof scoop and a spoiler over the hatch.
  hatchVoxel(u, v, w, paint) {
    const au = Math.abs(u), av = Math.abs(v);
    // Round wheels, the rim in the middle of the outer face.
    if (av > 2.2 && av < 3.3) {
      const d = Math.hypot(au - 4, w - 1.3);
      if (d < 1.3) return d < 0.55 && av > 2.9 ? '#d8d8d8' : '#1a1a1a';
    }
    if (av > 3.1 || w < 1) return null;
    if (w < 1.4) return au < 5.4 && av < 2.4 ? '#282828' : null;
    // Bumpers.
    if (u > 5.9) return u < 6.3 && w < 2.7 ? '#202020' : null;
    if (u < -5.9) return u > -6.3 && w < 2.5 ? '#202020' : null;
    // Lower body, with a stripe down the side and headlights in the nose.
    if (w < 3.4) {
      if (u > 5.4 && w > 2.4 && av > 1.5 && av < 2.7) return '#f8f0c0';
      if (u < -5.4 && w > 2.4 && av > 2) return '#b01818';
      return av > 2.8 && w > 2.3 && w < 2.9 ? paint.trim : paint.body;
    }
    // Light pod: four lamps across the front of the bonnet.
    if (u > 4.7 && u < 5.6 && w < 4.3 && av < 2.4) return (v + 3.425) % 1.2 < 0.85 ? '#fff6c8' : '#1a1a1a';
    // Twin stripes over the bonnet and roof.
    const stripe = av > 0.5 && av < 1.3 ? paint.trim : paint.body;
    // Cabin: raked windscreen, side and rear windows, a roof with a scoop.
    const front = 1.9 - (w - 3.4) * 0.9, back = -5.6 + (w - 3.4) * 0.35;
    // Bonnet, up to the foot of the windscreen.
    if (w < 3.8 && u >= front) return av < 2.9 ? stripe : null;
    if (av > 2.7) return null;
    if (w < 5.6 && u < front && u > back) {
      if (u > front - 0.7 && w > 3.7) return '#1c2c48';
      if (u < back + 0.6 && w > 3.8) return '#1c2c48';
      if (av > 2.3 && w > 3.9 && w < 5.2) return '#2a3c5c';
      return w > 5.1 ? stripe : paint.body;
    }
    if (w >= 5.6 && w < 6.1 && u > -1.9 && u < -0.6 && av < 0.7) return '#202020';
    if (w < 6.0 && u > -5.6 && u < -4.6 && w > 5.4) return paint.trim;
    return null;
  },

  // A pasara s kabinom, about 4.5 m: u forward (-7.1..7.2, the outboard to
  // -8), v -2.85..2.85, w up from the waterline. A square stern, a pointed
  // bow whose sheer rises a little, a white (trim) hull below coloured
  // topsides and a dark rubbing strake, a dark foredeck (so the bow reads
  // from above), the cabin in the topsides' colour with its windows, an open
  // cockpit behind it, and the outboard (paint.engine) on the transom.
  boatVoxel(u, v, w, paint) {
    const av = Math.abs(v);
    if (u < -6.9 && u > -8.0 && av < 0.75) {
      if (w >= 2.3 && w < 3.7 && u > -7.9) return w > 3.3 ? U.shade(paint.engine || '#2a2a2c', 0.12) : paint.engine || '#2a2a2c';
      if (w >= 0.2 && w < 2.3 && u > -7.5 && av < 0.4) return '#2a2a2a';
      return null;
    }
    if (u < -7.0 || u > 7.2 || w > 6.4) return null;
    const half = u < 1.5 ? 2.85 - Math.max(0, -u - 5.5) * 0.25 : 2.85 * Math.sqrt(Math.max(0, (7.2 - u) / 5.7));
    if (av > half) return null;
    const deck = 2.0 + Math.max(0, u - 2) * 0.12;
    if (w < deck) {
      const wall = av > half - 0.45 || u < -6.6;
      if (u < -1.8 && !wall && w > 0.9) return null;           // the open cockpit
      if (u < -1.8 && !wall) return '#c8c4b8';                   // its floor
      if (w > deck - 0.4) return '#2a2a2a';                      // the rubbing strake
      return w < 1.1 ? paint.trim : paint.body;
    }
    const h = w - deck, front = 2.7 - h * 0.55, side = Math.min(half - 0.4, 2.3 - h * 0.12);
    // The navigation lights: red to port, green to starboard on the cabin
    // roof's front corners, white on a stub of a mast in the middle.
    if (h >= 2.5 && h < 3.2 && u > -0.75 && u < -0.05 && av < 0.36) return NAV_LIGHTS.top;
    if (h >= 1.85 && h < 2.5 && u > front - 0.75 && u < front && av > side - 0.75 && av < side) {
      return v < 0 ? NAV_LIGHTS.port : NAV_LIGHTS.starboard;
    }
    if (h < 2.5 && u > -1.9 && u < front && av < side) {
      const win = h > 0.9 && h < 1.75;
      if (win && u > front - 0.45 && av < side - 0.5) return '#1c2c48';
      if (win && av > side - 0.45 && u > -1.4 && u < front - 0.8) return '#22344e';
      return paint.body;
    }
    if (h < 0.35 && u >= -1.9) return paint.deck || '#3c3c3c';
    return null;
  },

  // A generator: yields after each frame, returns the frames. At night the
  // body is darker and bluer, and the lamps are lit. headings: the angles to
  // build (all TRUCK_ANGLES by default).
  *buildTruck(paint, voxel, night, headings) {
    const STEP_V = 0.32;
    const at = (u, v, w) => voxel.call(this, u, v, w, paint);
    const vox = [];
    for (let u = -7.6; u <= 7.6; u += STEP_V) {
      for (let v = -4.6; v <= 4.6; v += STEP_V) {
        for (let w = 0; w <= 7.2; w += STEP_V) {
          const c = at(u, v, w);
          if (!c) continue;
          // Simple shading from which neighbours are open.
          const up = !at(u, v, w + STEP_V);
          const nu = !at(u + STEP_V, v, w) ? 1 : !at(u - STEP_V, v, w) ? -1 : 0;
          const nv = !at(u, v + STEP_V, w) ? 1 : !at(u, v - STEP_V, w) ? -1 : 0;
          // Buried on all six sides: never seen, so never drawn.
          if (!up && !nu && !nv && at(u, v, w - STEP_V)) continue;
          vox.push({ u, v, w, c, up, nu, nv });
        }
      }
    }
    yield;
    const frames = [];
    for (let k = 0; k < (headings ? headings.length : TRUCK_ANGLES); k++) {
      const a = headings ? headings[k] : k / TRUCK_ANGLES * Math.PI * 2, ca = Math.cos(a), sa = Math.sin(a);
      const [cv, ctx] = U.canvas(TRUCK_SPRITE, TRUCK_SPRITE);
      const pts = vox.map(p => {
        const u = p.u * TRUCK_SCALE, v = p.v * TRUCK_SCALE;
        const X = u * ca - v * sa, Y = u * sa + v * ca;
        // Light from the upper left of the screen; tops brightest.
        let shade;
        if (p.up) shade = 0.18;
        else {
          const nx = p.nu * ca - p.nv * sa, ny = p.nu * sa + p.nv * ca;
          shade = (-nx * 0.5 - ny * 0.6) * 0.25 - 0.08;
        }
        const w = p.w * TRUCK_SCALE;
        let c = U.shade(p.c, shade);
        if (night) c = LAMP_COLOURS[p.c] || U.mix(c, '#141a34', 0.3);
        return { X, Y, w, depth: Y * VIEW_Z + w * VIEW_Y, c };
      });
      pts.sort((a, b) => a.depth - b.depth);
      for (const p of pts) {
        ctx.fillStyle = p.c;
        ctx.fillRect(
          Math.round(TRUCK_ORIGIN[0] + p.X - 0.5),
          Math.round(TRUCK_ORIGIN[1] + p.Y * VIEW_Y - p.w * VIEW_Z - 0.5), 1, 1);
      }
      this.outline(ctx);
      frames.push(cv);
      yield;
    }
    return frames;
  },

  // A tree of radius r: an autumn broadleaf (a crown of overlapping blobs,
  // dark below, lit from the upper left) or a pine. Returns the canvas and
  // where its foot is, so it can be stood on the ground.
  tree(rnd, kind, r) {
    if (kind === 'bush') return this.bush(rnd, r);
    if (kind === 'gorse') return this.bush(rnd, r, GORSE_PALETTE);
    if (kind === 'maquis') return this.bush(rnd, r, MAQUIS_PALETTE);
    if (kind === 'cactus') return this.cactus(rnd, r);
    if (kind === 'rock' || kind === 'stone') return this.rock(rnd, r, kind === 'rock');
    if (kind === 'palm') return this.palm(rnd, r);
    const trunkH = Math.round(3 + r * 0.5);
    const tall = treeHeight(kind === 'snowpine' ? 'pine' : kind, r) - trunkH;
    const W = Math.ceil(r * 2) + 6, H = trunkH + tall + 4;
    const [cv, ctx] = U.canvas(W, H);
    const fx = Math.floor(W / 2), fy = H - 2;
    Px.rect(ctx, fx - 1, fy - trunkH - 2, r > 6 ? 3 : 2, trunkH + 2, '#4a3220');
    if (kind === 'pine' || kind === 'snowpine') {
      const snowy = kind === 'snowpine';
      const [dark, mid, light] = snowy ? ['#16281e', '#24402e', '#3a5a40'] : ['#1a2c1e', '#2a4430', '#46623c'];
      const top = fy - trunkH - tall;
      for (let y = 0; y < tall; y++) {
        // Tiers: each widens downwards, then steps back in.
        const t = y / tall, tier = (y % Math.max(3, Math.round(tall / 4))) / Math.max(3, Math.round(tall / 4));
        const half = Math.max(0.5, r * t * (0.7 + 0.3 * tier));
        const x0 = Math.round(fx - half), x1 = Math.round(fx + half);
        Px.rect(ctx, x0, top + y, x1 - x0 + 1, 1, mid);
        Px.rect(ctx, x0, top + y, Math.max(1, Math.round(half * 0.5)), 1, light);
        Px.rect(ctx, x1 - Math.round(half * 0.4), top + y, Math.round(half * 0.4) + 1, 1, dark);
        // Snow lies on the top rows of each tier, thickest on the lit side.
        if (snowy && tier < 0.4) {
          const w = Math.max(1, Math.round((x1 - x0 + 1) * (tier < 0.2 ? 0.8 : 0.45)));
          Px.rect(ctx, x0, top + y, w, 1, tier < 0.2 ? '#f4f8fc' : '#c8d4e2');
        }
      }
    } else {
      const pal = rnd.pick(kind === 'green' ? GREEN_PALETTES : LEAF_PALETTES);
      const cx = fx, cy = fy - trunkH - tall * 0.5;
      const blobs = [];
      for (let i = 0; i < 9; i++) {
        const a = rnd() * Math.PI * 2, d = rnd() * r * 0.45;
        blobs.push([cx + Math.cos(a) * d, cy + Math.sin(a) * d * 0.8, r * (0.4 + rnd() * 0.25)]);
      }
      for (const [x, y, br] of blobs) Px.ellipse(ctx, x + 1, y + 1, Math.round(br), Math.round(br * 0.85), pal[0]);
      for (const [x, y, br] of blobs) Px.ellipse(ctx, x, y, Math.round(br * 0.85), Math.round(br * 0.7), pal[1]);
      for (const [x, y, br] of blobs) {
        if (x < cx + 1 && y < cy + 1) Px.ellipse(ctx, x - 1, y - 1, Math.round(br * 0.4), Math.round(br * 0.3), pal[2]);
      }
      // Single leaves of the other colours.
      for (let i = 0; i < r * 2; i++) {
        const a = rnd() * Math.PI * 2, d = rnd() * r * 0.8;
        Px.rect(ctx, cx + Math.cos(a) * d, cy + Math.sin(a) * d * 0.8, 1, 1, rnd.pick(pal));
      }
    }
    this.outline(ctx, W, H);
    return { img: cv, ox: fx, oy: fy };
  },

  // A low, dry desert shrub: a tangle of twigs fanning up from the ground
  // with tufts of dead, yellowish leaves on them (or, with the gorse
  // palette, green with yellow flowers).
  bush(rnd, r, palette) {
    const W = r * 2 + 6, H = treeHeight('bush', r) + 4;
    const [cv, ctx] = U.canvas(W, H);
    const fx = Math.floor(W / 2), fy = H - 2;
    const [twig, dark, mid, light] = palette || rnd.pick(SCRUB_PALETTES);
    ctx.globalAlpha = 0.45;
    Px.ellipse(ctx, fx + 1, fy, r, 1, '#000000');
    ctx.globalAlpha = 1;
    Px.ellipse(ctx, fx, fy - 1, Math.max(1, r - 1), 1, dark);
    const ends = [];
    for (let i = 0; i < 6 + r; i++) {
      const a = -Math.PI * (0.12 + rnd() * 0.76), len = r * (1 + rnd() * 0.5);
      let x = fx + (rnd() - 0.5) * 2, y = fy - 1;
      for (let k = 0; k < len; k++) {
        x += Math.cos(a) + (rnd() - 0.5) * 0.6;
        y += Math.sin(a) * 0.8;
        Px.rect(ctx, x, y, 1, 1, twig);
      }
      ends.push([x, y]);
    }
    // Dead leaves, mostly at the ends of the twigs.
    for (const [x, y] of ends) {
      for (let i = 0; i < 5; i++) Px.rect(ctx, x + (rnd() - 0.5) * 3, y + (rnd() - 0.5) * 2, 1, 1, rnd() < 0.45 ? light : mid);
    }
    for (let i = 0; i < r * 2; i++) Px.rect(ctx, fx + (rnd() - 0.5) * r * 1.6, fy - 1 - rnd() * r, 1, 1, rnd() < 0.5 ? mid : dark);
    return { img: cv, ox: fx, oy: fy };
  },

  // A saguaro: a ribbed green column with an arm or two turned up.
  cactus(rnd, r) {
    const tall = treeHeight('cactus', r);
    const W = r * 2 + 8, H = tall + 4;
    const [cv, ctx] = U.canvas(W, H);
    const fx = Math.floor(W / 2), fy = H - 2, cw = r > 3 ? 3 : 2;
    const [dark, mid, light] = ['#2a5226', '#468036', '#78b456'];
    const column = (x, y0, y1) => {
      Px.rect(ctx, x, y1, cw, y0 - y1, mid);
      Px.rect(ctx, x, y1, 1, y0 - y1, light);
      Px.rect(ctx, x + cw - 1, y1 + 1, 1, y0 - y1 - 1, dark);
    };
    column(fx - 1, fy, fy - tall + 1);
    const arms = rnd() < 0.3 ? 1 : 2;
    for (let i = 0; i < arms; i++) {
      const side = (i === 0) === (rnd() < 0.5) ? -1 : 1;
      const ay = fy - Math.round(tall * (0.35 + rnd() * 0.25));
      const out = 2 + Math.round(rnd());
      const ax = side < 0 ? fx - 1 - out - cw + 1 : fx - 1 + cw + out - 1;
      Px.rect(ctx, Math.min(fx - 1, ax), ay, out + cw, 2, mid);
      column(ax, ay + 2, ay - Math.round(tall * (0.25 + rnd() * 0.15)));
    }
    this.outline(ctx, W, H);
    return { img: cv, ox: fx, oy: fy };
  },

  // A grey boulder, with a cap of snow in winter.
  rock(rnd, r, snowy = true) {
    const W = r * 2 + 6, H = treeHeight('rock', r) + 4;
    const [cv, ctx] = U.canvas(W, H);
    const fx = Math.floor(W / 2), fy = H - 2, ry = Math.max(1, Math.round(r * 0.6));
    Px.ellipse(ctx, fx, fy - ry, r, ry, '#5a6068');
    Px.ellipse(ctx, fx - 1, fy - ry - 1, Math.max(1, r - 1), Math.max(1, ry - 1), '#7a828c');
    if (snowy) Px.ellipse(ctx, fx - 1, fy - ry * 2 + 1, Math.max(1, r - 2), Math.max(1, Math.round(ry * 0.5)), '#f0f4fa');
    this.outline(ctx, W, H);
    return { img: cv, ox: fx, oy: fy };
  },

  // A village house seen from the front: a block w × d world units with
  // walls h high, shuttered windows and a door, under a terracotta roof
  // pitched along its length. Its foot is the middle of the front wall.
  house(rnd, w, d, h, winter = {}) {
    const fh = Math.round(h * VIEW_Z), rise = Math.round(d * 0.45 * VIEW_Z);
    const W = w + 4, H = fh + Math.round(d * VIEW_Y) + 4;
    const [cv, ctx] = U.canvas(W, H);
    const left = 2, base = H - 2, eave = base - fh;
    const ridge = eave - Math.round(d / 2 * VIEW_Y) - rise, back = eave - Math.round(d * VIEW_Y);
    const [wall, shade] = rnd.pick(HOUSE_WALLS), shutter = rnd.pick(SHUTTERS);
    Px.rect(ctx, left, eave, w, fh, wall);
    for (let k = 0; k < w * fh / 12; k++) Px.rect(ctx, left + rnd() * w, eave + 1 + rnd() * (fh - 2), 1, 1, shade);
    Px.rect(ctx, left, base - 1, w, 1, shade);
    // Windows with their shutters open, a row per floor; a door below.
    const n = Math.max(1, Math.floor(w / 7)), floors = fh >= 10 ? 2 : 1, door = Math.floor(rnd() * n);
    const winH = fh >= 7 ? 3 : 2, windows = [];
    for (let f = 0; f < floors; f++) {
      const y = f === 0 ? base - winH - 2 : eave + 2;
      for (let i = 0; i < n; i++) {
        const x = left + Math.round((i + 0.5) * w / n) - 1;
        if (f === 0 && i === door) {
          Px.rect(ctx, x, Math.max(eave + 1, base - 5), 2, Math.min(5, fh - 1), '#5a3a22');
          continue;
        }
        Px.rect(ctx, x, y, 2, winH, '#2a2a30');
        windows.push([x, y, 2, winH]);
        Px.rect(ctx, x - 1, y, 1, winH, shutter);
        Px.rect(ctx, x + 2, y, 1, winH, shutter);
      }
    }
    // The roof: a sliver of the far slope, then the near one down to the eave
    // (in winter under snow, the tiles showing only along the eave).
    const [far, near, rows, cols, top] = winter.snow ? ['#c4cedc', '#eef2f8', '#dce4ee', '#e4eaf2', '#ffffff']
      : ['#8a3e22', '#c0603a', '#a44e2c', '#b25634', '#e08a5a'];
    if (back < ridge) Px.rect(ctx, left - 1, back, w + 2, ridge - back, far);
    Px.rect(ctx, left - 1, ridge, w + 2, eave - ridge, near);
    for (let y = ridge + 2; y < eave; y += 2) Px.rect(ctx, left - 1, y, w + 2, 1, rows);
    for (let x = left + 1; x < left + w; x += 3) Px.rect(ctx, x, ridge + 1, 1, eave - ridge - 1, cols);
    Px.rect(ctx, left - 1, ridge, w + 2, 1, top);
    if (winter.snow) Px.rect(ctx, left - 1, eave - 1, w + 2, 1, '#a44e2c');
    Px.rect(ctx, left, eave, w, 1, shade);
    // Christmas lights along the eave.
    if (winter.lights) for (let x = left + 1, k = 0; x < left + w - 1; x += 2, k++) Px.rect(ctx, x, eave + 1, 1, 1, BULBS[k % BULBS.length]);
    this.outline(ctx, W, H);
    return { img: cv, ox: left + Math.floor(w / 2), oy: base, windows };
  },

  // A small stone chapel on an Adriatic island, its front to the camera:
  // limestone walls, a roof of old tiles, an arched door, a round window,
  // and a bell gable with its bell and an iron cross on the front.
  chapel() {
    const w = 15, fh = 8, rise = 5, back = 10;
    const W = w + 4, H = fh + rise + back + 4;
    const [cv, ctx] = U.canvas(W, H);
    const left = 2, base = H - 2, eave = base - fh, cx = left + (w - 1) / 2, apex = eave - rise;
    const rnd = U.rng(1997);
    const top = x => Math.round(eave - rise * (1 - Math.abs(x - cx) / ((w + 1) / 2)));
    // The roof, from the front gable back: lit on the left, in shade on the right.
    for (let x = left - 1; x <= left + w; x++) {
      const y = top(x), col = x < cx ? '#c0603a' : x > cx ? '#9a4628' : '#d87a50';
      Px.rect(ctx, x, y - back, 1, back + 1, col);
      for (let k = 2; k < back; k += 2) Px.rect(ctx, x, y - k, 1, 1, U.shade(col, -0.12));
      if (x % 3 === 0) Px.rect(ctx, x, y - back + 1, 1, back - 1, U.shade(col, 0.08));
    }
    // The front: the wall and its gable, rough stone.
    for (let x = left; x < left + w; x++) Px.rect(ctx, x, top(x) + 1, 1, base - top(x) - 1, '#ded6c2');
    for (let k = 0; k < 26; k++) {
      const x = left + Math.floor(rnd() * w), y = Math.floor(apex + 2 + rnd() * (base - apex - 2));
      if (y > top(x)) Px.rect(ctx, x, y, 1, 1, rnd() < 0.5 ? '#c2b8a2' : '#ece6d6');
    }
    Px.rect(ctx, left, base - 1, w, 1, '#b4aa94');
    // The arched door with its stone frame, and the round window over it.
    Px.rect(ctx, cx - 2, base - 6, 5, 6, '#f0ead8');
    Px.rect(ctx, cx - 1, base - 5, 3, 5, '#5a3a22');
    Px.rect(ctx, cx, base - 6, 1, 1, '#5a3a22');
    Px.rect(ctx, cx, eave - 1, 1, 1, '#2a2a30');
    // The bell gable on the front's top, the bell in its arch, the cross.
    Px.rect(ctx, cx - 3, apex - 8, 7, 10, '#6a5a4a');
    Px.rect(ctx, cx - 2, apex - 7, 5, 9, '#ece6d4');
    Px.rect(ctx, cx + 2, apex - 7, 1, 9, '#c8bea8');
    Px.rect(ctx, cx - 1, apex - 5, 3, 3, '#2a2a30');
    Px.rect(ctx, cx, apex - 6, 1, 1, '#2a2a30');
    Px.rect(ctx, cx, apex - 5, 1, 2, '#c8963c');
    Px.rect(ctx, cx, apex - 10, 1, 3, '#3a3a3a');
    Px.rect(ctx, cx - 1, apex - 9, 3, 1, '#3a3a3a');
    this.outline(ctx, W, H);
    return { img: cv, ox: Math.floor(cx), oy: base, windows: [] };
  },

  // A palm at night: a thin trunk leaning a little, a crown of drooping
  // fronds.
  palm(rnd, r) {
    const tall = treeHeight('palm', r);
    const W = r * 4 + 8, H = tall + 6;
    const [cv, ctx] = U.canvas(W, H);
    const [trunk, dark, mid, light] = PALM_PALETTE;
    const fx = Math.floor(W / 2), fy = H - 2, lean = (rnd() - 0.5) * r * 1.2;
    ctx.globalAlpha = 0.4;
    Px.ellipse(ctx, fx + 1, fy, 2, 1, '#000000');
    ctx.globalAlpha = 1;
    const top = fy - tall + 3;
    for (let y = fy; y > top; y--) {
      const k = (fy - y) / (fy - top);
      Px.rect(ctx, fx + lean * k * k, y, 1, 1, (fy - y) % 3 ? trunk : '#2a2018');
    }
    const cx = fx + lean, cy = top;
    for (let i = 0; i < 7; i++) {
      const a = Math.PI * 2 * i / 7 + rnd() * 0.5, len = r * (1.4 + rnd() * 0.5);
      const dx = Math.cos(a), dy = Math.sin(a) * 0.5;
      for (let k = 0; k <= len; k++) {
        const t = k / len;
        Px.rect(ctx, cx + dx * k, cy + dy * k + t * t * r * 1.1 - 1, 1, 1, dy < 0 ? light : t > 0.7 ? dark : mid);
      }
    }
    Px.rect(ctx, cx - 1, cy, 2, 1, '#5a4020');
    this.outline(ctx, W, H);
    return { img: cv, ox: fx, oy: fy };
  },

  // A street lamp: a pole with an arm out over the road (to the left or
  // right on the screen, or none) and a lit head with a halo.
  lamp(arm) {
    const W = 15, H = 21, fx = 7, fy = H - 2, top = fy - treeHeight('lamp') + 1;
    const [cv, ctx] = U.canvas(W, H);
    Px.rect(ctx, fx, top, 1, fy - top, '#5a5e68');
    Px.rect(ctx, fx - 1, fy - 1, 3, 1, '#3a3e48');
    const hx = fx + arm * 4;
    if (arm) Px.rect(ctx, Math.min(fx, hx), top, 5, 1, '#5a5e68');
    this.outline(ctx, W, H);
    // The halo, then the lamp itself.
    ctx.globalAlpha = 0.25;
    Px.ellipse(ctx, hx, top + 2, 4, 3, '#ffe0a0');
    ctx.globalAlpha = 0.5;
    Px.ellipse(ctx, hx, top + 1, 2, 1, '#ffeec0');
    ctx.globalAlpha = 1;
    Px.rect(ctx, hx - 1, top + 1, 3, 1, '#fffbe8');
    return { img: cv, ox: fx, oy: fy };
  },

  // A city block at night, w × d world units, walls h high: a front wall of
  // windows, some lit, a flat roof, neon along the roofline or a sign down
  // the side. Low and pastel on the resort. Its foot is the middle of the
  // front wall.
  tower(rnd, w, d, h, resort, neon, snowy = false) {
    const fh = Math.round(h * VIEW_Z), deep = Math.round(d * VIEW_Y);
    const W = w + 4, H = fh + deep + 6;
    const [cv, ctx] = U.canvas(W, H);
    const left = 2, base = H - 2, eave = base - fh, back = eave - deep;
    const [wall, shade] = resort ? rnd.pick([['#7a5a6e', '#644858'], ['#4e6e6a', '#3e5a56'], ['#7a6a52', '#645440']])
      : rnd.pick(TOWER_WALLS);
    // The roof, its edge lit: plant on it in the city, a lit pool on the resort.
    Px.rect(ctx, left, back, w, deep, snowy ? '#c4ccdc' : '#3a3c48');
    Px.rect(ctx, left, back, w, 1, U.shade(wall, 0.15));
    Px.rect(ctx, left, eave - 1, w, 1, '#2a2c36');
    if (resort && w > 12 && deep > 5) {
      Px.rect(ctx, left + 3, back + 2, w - 6, deep - 4, '#e8e4dc');
      Px.rect(ctx, left + 4, back + 3, w - 8, deep - 6, '#40d8e8');
    } else if (w > 10 && deep > 5) {
      for (let k = 0; k < 1 + w / 10; k++) {
        Px.rect(ctx, left + 2 + Math.floor(rnd() * (w - 7)), back + 2 + Math.floor(rnd() * (deep - 5)), 3 + Math.floor(rnd() * 3), 2, snowy ? '#a4aec2' : '#4e5262');
      }
    }
    // The front wall, floors of windows.
    Px.rect(ctx, left, eave, w, fh, wall);
    Px.rect(ctx, left, eave, 1, fh, shade);
    Px.rect(ctx, left + w - 1, eave, 1, fh, shade);
    const lit = 0.3 + rnd() * 0.35, warm = rnd.pick(WINDOW_LIGHT);
    for (let y = eave + 2; y < base - 2; y += 3) {
      for (let x = left + 2; x < left + w - 2; x += 3) {
        const on = rnd() < lit;
        Px.rect(ctx, x, y, 2, 1, on ? (rnd() < 0.85 ? warm : rnd.pick(WINDOW_LIGHT)) : '#1a1c28');
      }
    }
    // A lit doorway.
    Px.rect(ctx, left + Math.floor(w / 2) - 1, base - 3, 3, 3, '#ffe0a0');
    // Neon: a strip under the roofline, and on the taller ones a sign down a corner.
    if (resort || rnd() < 0.7) Px.rect(ctx, left, eave, w, 1, neon);
    if (!resort && fh > 14 && rnd() < 0.5) {
      const sx = rnd() < 0.5 ? left + 1 : left + w - 3, n2 = rnd.pick(NEON);
      Px.rect(ctx, sx, eave + 3, 2, Math.min(fh - 6, 12), n2);
      for (let y = eave + 4; y < eave + 3 + Math.min(fh - 6, 12); y += 3) Px.rect(ctx, sx, y, 2, 1, '#ffffff');
    }
    if (h > 34) Px.rect(ctx, left + Math.floor(w / 2), back - 1, 1, 1, '#ff2020');   // an aircraft light
    this.outline(ctx, W, H);
    return { img: cv, ox: left + Math.floor(w / 2), oy: base };
  },

  // The toll booth at the start line: a little white cabin, a lit window, a
  // striped canopy.
  booth() {
    const W = 18, H = 20, [cv, ctx] = U.canvas(W, H), base = H - 2;
    Px.rect(ctx, 4, base - 9, 10, 9, '#c8ccd4');
    Px.rect(ctx, 4, base - 9, 1, 9, '#9a9ea8');
    Px.rect(ctx, 6, base - 7, 6, 3, '#ffe4a0');
    Px.rect(ctx, 8, base - 7, 1, 3, '#9a9ea8');
    Px.rect(ctx, 2, base - 13, 14, 4, '#e8e8f0');
    for (let x = 2; x < 16; x += 4) Px.rect(ctx, x, base - 11, 2, 2, '#ff3c9c');
    Px.rect(ctx, 2, base - 13, 14, 1, '#30f0f0');
    this.outline(ctx, W, H);
    return { img: cv, ox: 9, oy: base };
  },

  // A beach umbrella: a pole and a striped canopy, lit from the upper left.
  parasol(rnd) {
    const W = 13, H = 14, [cv, ctx] = U.canvas(W, H), base = H - 2, [a, b] = rnd.pick(PARASOLS);
    Px.rect(ctx, 6, base - 8, 1, 8, '#d8d0c0');
    for (let x = 1; x < 12; x++) {
      const col = Math.floor((x - 1) / 2) % 2 ? b : a, top = base - 11 + Math.abs(x - 6) * 0.34;
      Px.rect(ctx, x, Math.round(top), 1, x < 6 ? 3 : 2, x < 6 ? U.shade(col, 0.08) : U.shade(col, -0.12));
    }
    this.outline(ctx, W, H);
    return { img: cv, ox: 6, oy: base };
  },

  // Winter (since 0.31.0): snow on whatever faces up in a sprite, the first
  // two solid pixels under each edge open to the sky.
  snowCap(cv) {
    const ctx = cv.getContext('2d'), W = cv.width, H = cv.height;
    const img = ctx.getImageData(0, 0, W, H), d = img.data;
    const solid = i => d[i * 4 + 3] === 255;
    for (let x = 0; x < W; x++) {
      for (let y = 1; y < H; y++) {
        const i = y * W + x;
        if (!solid(i) || solid(i - W)) continue;
        d.set([244, 248, 252], i * 4);
        if (y + 1 < H && solid(i + W)) {
          const j = (i + W) * 4;
          d[j] = Math.round(d[j] * 0.35 + 206 * 0.65);
          d[j + 1] = Math.round(d[j + 1] * 0.35 + 218 * 0.65);
          d[j + 2] = Math.round(d[j + 2] * 0.35 + 232 * 0.65);
        }
        y++;
      }
    }
    ctx.putImageData(img, 0, 0);
  },

  // Coloured baubles or bulbs on n of a sprite's inner pixels (spread out,
  // the same every time for the same seed). Returns where they went.
  baubles(cv, n, seed) {
    const ctx = cv.getContext('2d'), W = cv.width, H = cv.height;
    const d = ctx.getImageData(0, 0, W, H).data;
    const solid = i => d[i * 4 + 3] === 255;
    const spots = [];
    for (let y = 1; y < H - 3; y++) {
      for (let x = 1; x < W - 1; x++) {
        const i = y * W + x;
        // Inside the green of the crown (not the trunk, not the snow on it).
        if (solid(i) && solid(i - 1) && solid(i + 1) && solid(i - W) && solid(i + W) && d[i * 4 + 1] < 150 && d[i * 4 + 1] >= d[i * 4]) spots.push([x, y]);
      }
    }
    const rnd = U.rng(seed), out = [];
    for (let k = 0; k < n && spots.length; k++) {
      const [x, y] = spots.splice(Math.floor(rnd() * spots.length), 1)[0];
      if (out.some(([a, b]) => Math.abs(a - x) + Math.abs(b - y) < 3)) continue;
      const col = BULBS[k % BULBS.length];
      Px.rect(ctx, x, y, 1, 1, col);
      out.push([x, y, col]);
    }
    return out;
  },

  // The Christmas tree by the start: a big snowy pine hung with baubles,
  // a gold star on top. `lights`: its baubles, which twinkle.
  christmasTree(r) {
    const t = this.tree(U.rng(31), 'snowpine', r);
    const ctx = t.img.getContext('2d'), W = t.img.width;
    const d = ctx.getImageData(0, 0, W, t.img.height).data;
    let top = 0;
    while (top < t.img.height && d[(top * W + t.ox) * 4 + 3] < 255) top++;
    t.lights = this.baubles(t.img, Math.round(r * 2.2), 7);
    // The star: a gold cross with a bright heart.
    Px.rect(ctx, t.ox - 1, top, 3, 1, '#f0b020');
    Px.rect(ctx, t.ox, top - 1, 1, 3, '#f0b020');
    Px.rect(ctx, t.ox, top, 1, 1, '#fff4b0');
    t.star = [t.ox, top];
    return t;
  },

  // A dark edge round the opaque pixels so trucks stand out on any ground.
  outline(ctx, w = TRUCK_SPRITE, h = TRUCK_SPRITE) {
    const img = ctx.getImageData(0, 0, w, h), d = img.data;
    const solid = i => d[i * 4 + 3] > 0;
    const edge = [];
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        const i = y * w + x;
        if (solid(i)) continue;
        if ((x > 0 && solid(i - 1)) || (x < w - 1 && solid(i + 1)) ||
            (y > 0 && solid(i - w)) || (y < h - 1 && solid(i + w))) edge.push(i);
      }
    }
    for (const i of edge) d.set([24, 16, 12, 200], i * 4);
    ctx.putImageData(img, 0, 0);
  },
};
