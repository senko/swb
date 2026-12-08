'use strict';

// ---------------------------------------------------------------------------
// Renderer. The track image is painted once from the track's maps (heights
// shaded and lifted by the three-quarter view) with the empty stands on top
// in the stadium; each frame draws it, then the crowd, the flag man, the
// shadows, and the cars, trees and dust sorted by depth, and the HUD.
// ---------------------------------------------------------------------------
const GROUND = {
  [SURF.GRASS]: '#4c4030',
  [SURF.DIRT]: '#b07a46',
  [SURF.SAND]: '#d2ac6c',
  [SURF.MUD]: '#5e4026',
  [SURF.WATER]: '#3a74b8',
  [SURF.RAMP]: '#c09060',
  [SURF.BERM]: '#7c5430',
  [SURF.TARMAC]: '#46484f',
  [SURF.LEAVES]: '#a85a20',
  [SURF.SNOW]: '#c2cad8',
  [SURF.ICE]: '#a8cce4',
  [SURF.DRIFT]: '#f4f8fc',
  [SURF.TURF]: '#6e8a3c',
  [SURF.ASPHALT]: '#5a5a5e',
  [SURF.MUCK]: '#5e4228',
  [SURF.LAKE]: '#b4d2e8',
  [SURF.SEA]: '#103e70',
  [SURF.BAR]: '#70c8c0',
};
// The stadium floor: dry, yellow earth.
const STADIUM_GROUND = {
  [SURF.GRASS]: '#8c7640',
};
// The forest changes the ground round the road: leaf litter instead of the
// stadium floor, grass banks, puddles rather than a lake.
const FOREST_GROUND = {
  [SURF.GRASS]: '#4e4226',
  [SURF.BERM]: '#5a6a2c',
  [SURF.WATER]: '#4e6274',
  [SURF.MUD]: '#4a3620',
};
// Snow on everything off the road; the bank along the edge is snow too.
const SNOW_GROUND = {
  [SURF.GRASS]: '#eaf0f8',
  [SURF.BERM]: '#e2eaf4',
};
// The Highlands: rough grass off the road, a low grassy bank, peaty puddles.
const HIGHLAND_GROUND = {
  [SURF.GRASS]: '#3e5a2c',
  [SURF.BERM]: '#4c6a32',
  [SURF.WATER]: '#4a5664',
  [SURF.MUD]: '#4a3a24',
};
// Corsica: dry, stony ground off the road, with granite and maquis on it.
const VILLAGE_GROUND = {
  [SURF.GRASS]: '#9a8458',
  [SURF.BERM]: '#968260',
  [SURF.SAND]: '#b8a68a',   // gravel spilled on the corners
};
// The city: sand blown across the road is pale, not golden.
const CITY_GROUND = {
  [SURF.SAND]: '#bca684',
};
// Woodland: the forest floor in the wood, grass on the plains beyond.
const WOOD_GROUND = {
  [SURF.GRASS]: '#2e3e1e',
  [SURF.BERM]: '#3e5426',
};
const PLAINS_GROUND = {
  [SURF.GRASS]: '#6e8238',
  [SURF.BERM]: '#5e7430',
  [SURF.WATER]: '#4a6a80',
};
// The city at night: the sea, beaches, lawns and paving, before the light
// (ambient blue, lamps and neon) is laid over them.
const CITY = {
  sea: [26, 78, 132], shallow: [40, 138, 158], foam: [190, 214, 216],
  beach: [224, 198, 142], lawn: [58, 104, 58], resortLawn: [64, 118, 66], paving: [118, 116, 110],
  seawall: [150, 150, 146], kerb: [176, 176, 172], pavement: [132, 130, 124],
  parapet: [178, 180, 188], walkway: [104, 106, 112],
  steel: [96, 106, 120], gap: [12, 14, 22],
  ambient: [0.33, 0.36, 0.58],   // moonlight
  lamp: [0.95, 0.74, 0.44],      // sodium lamps
};
// The Adriatic (Banana Split): the course deeper blue between the buoys, the
// open sea, turquoise shallows, paler over sand, foam on the beaches, the
// sand, white limestone, and the dry ground on the islands.
const COAST = {
  deep: [16, 62, 112], sea: [24, 94, 144], shallow: [40, 142, 166], shoal: [92, 184, 182],
  foam: [226, 240, 238], sand: [234, 214, 160], wetSand: [198, 178, 128], pebble: [214, 200, 168],
  rock: [218, 214, 200], rockShade: [176, 170, 158], ground: [168, 152, 104], grass: [140, 136, 84],
  path: [236, 220, 172],
};
// Beach clothes, umbrellas' stripes, and the boats at anchor.
const SWIMWEAR = ['#e83030', '#3060e0', '#f0d040', '#f0f0f0', '#30b0a0', '#f08020', '#e050a0', '#202020', '#60c0f0'];
const PARASOLS = [['#e83030', '#f4f4f0'], ['#2a6ad8', '#f4f4f0'], ['#f0c020', '#e83030'], ['#30a070', '#f4f0e0']];
const MOORED_PAINTS = [
  { body: '#f2f0e8', trim: '#2a5a8a', deck: '#d8d4c8', engine: '#3a3a3c' },
  { body: '#e8dcc0', trim: '#f2f0e8', deck: '#8a6a48', engine: '#e8e8e4' },
  { body: '#3a6a9a', trim: '#f2f0e8', deck: '#3c4048', engine: '#2a2a2c' },
];
const LAMP_EVERY = 18;   // samples between street lamps (they alternate sides)
const GRASS_TUFTS = ['#86964a', '#5a6c2c', '#9aa45a'];
const GRANITE = ['#8e8a84', '#a8a29a', '#bcb4aa'];
const MAQUIS = ['#3a4a24', '#4e6430', '#64783a'];
const WALL_STONES = ['#948a7a', '#b0a690', '#7e766a', '#a49a86'];
// Heather in the rough grass, and darker tufts.
const HEATHER = ['#6e4470', '#8c5a8a', '#a87aa4'];
const TUFTS = ['#324a24', '#2c4220'];
// Bunting on the rope round the field.
const FLAGS = ['#d82820', '#f0d020', '#2850d8', '#f4f4f0', '#30a040', '#f07820'];
const LEAVES = ['#c8641c', '#e0a030', '#a8301c', '#7a8a2a', '#8a4a18'];
// Needles and old leaves on the woodland floor.
const NEEDLES = ['#3e4a22', '#4e5a2a', '#5a4a26', '#6a5428'];
// Patches of dry, dead grass on the stadium floor.
const TURF = ['#8c7a38', '#a8944a', '#c8b264'];
// Dust blown off the floor.
const DUST = ['#f0e2b4', '#a88a58', '#fff4d8', '#d8c08c'];

// The stands: tiers of seats from the top of the view down to a wall of
// advertising boards, all in screen rows.
const STANDS = {
  TIERS: 2,
  TIER_H: 8,
  TOP: VIEW_TOP + 3,   // first tier, below a strip of back wall
  WALL_H: 10,
};
STANDS.WALL = STANDS.TOP + STANDS.TIERS * STANDS.TIER_H;
STANDS.BOTTOM = STANDS.WALL + STANDS.WALL_H;

const SHIRTS = ['#e83030', '#3060e0', '#f0d040', '#f0f0f0', '#40b040', '#f08020', '#a040c0', '#202020', '#60c0f0'];
const SKINS = ['#f0c8a0', '#d8a070', '#a86c40', '#704828'];

// Winter (since 0.31.0; the calendar is WINTER in data.js): fresh snow, ice
// on the lakes, and the stadium crowd in coats.
const SNOWY = [236, 242, 250];
const COATS = ['#8a1c1c', '#1c3a6a', '#2a4a2a', '#4a3a2a', '#e8e8e8', '#3a3a44', '#6a2a5a', '#c86a1c', '#1c5a6a'];
// `?winter=MM-DD` dresses the tracks as on that day (tests, previews).
const WINTER_DAY = (() => {
  const m = /[?&]winter=(\d\d)-(\d\d)/.exec(typeof location === 'undefined' ? '' : location.search);
  return m ? [Number(m[1]), Number(m[2])] : null;
})();

// What a track wears now: by the local date, as the control panel says
// (off: summer everywhere; full: as on Christmas Day), or ?winter's day.
function winterNow(id) {
  const now = new Date();
  const [m, d] = WINTER_DAY || (Status.winter === 'off' ? [7, 1] : Status.winter === 'full' ? [12, 25] : [now.getMonth() + 1, now.getDate()]);
  return winterAt(id, m, d);
}

// World position → screen.
function toScreen(x, y, z) {
  return [x, VIEW_TOP + y * VIEW_Y - z * VIEW_Z];
}

const WET_RUTS = 60;   // how far (units) the ruts stay wet after water
const TREE_CELL = 5;   // the tree grid's cells are 32 screen pixels square (as a shift)

const Render = {
  trackCanvas: null,
  trackFor: null,

  // Paint the terrain column by column, back to front, each world cell
  // stretched down to where the next one starts so slopes facing the viewer
  // become visible faces.
  paintTrack(track) {
    const [cv, ctx] = U.canvas(SCREEN_W, SCREEN_H);
    const img = ctx.createImageData(SCREEN_W, SCREEN_H);
    const px = new Uint32Array(img.data.buffer);
    const W = WORLD_W, H = WORLD_H, hm = track.height, sm = track.surface;
    const rnd = U.rng(track.def.seed);
    const noise = new Float32Array(W * H).map(() => rnd() - 0.5);
    const pack = (r, g, b) => 0xff000000 | (U.clamp(b, 0, 255) << 16) | (U.clamp(g, 0, 255) << 8) | U.clamp(r, 0, 255);
    const setting = track.def.setting;
    const forest = setting === 'forest', snow = setting === 'snow', stadium = setting === 'stadium';
    const highland = setting === 'highland', village = setting === 'village', woodland = setting === 'woodland';
    const city = setting === 'city', frozen = track.frozen, coast = setting === 'coast';
    // A sandbar's top, for the sand showing through the water over it.
    const barTop = coast ? Math.max(1, ...track.h.filter((h, i) => track.bar[i])) : 1;
    // How far each cell is from a footpath (`paths`).
    this.footpath = coast ? this.pathDistance(track) : null;
    // The winter dress (WINTER in data.js), worked out once per painting.
    const w = this.winter = winterNow(track.def.id);
    this.winterKey = JSON.stringify(w);
    this.winterChecked = performance.now();
    // The city's lamps and blocks are placed first: they light the ground.
    const plan = city ? this.cityPlan(track) : null;
    const heather = HEATHER.map(U.rgb), tufts = TUFTS.map(U.rgb);
    const base = {};
    for (const k in GROUND) base[k] = U.rgb(GROUND[k]);
    if (stadium) for (const k in STADIUM_GROUND) base[k] = U.rgb(STADIUM_GROUND[k]);
    if (forest) for (const k in FOREST_GROUND) base[k] = U.rgb(FOREST_GROUND[k]);
    if (snow) for (const k in SNOW_GROUND) base[k] = U.rgb(SNOW_GROUND[k]);
    if (highland) for (const k in HIGHLAND_GROUND) base[k] = U.rgb(HIGHLAND_GROUND[k]);
    if (village) for (const k in VILLAGE_GROUND) base[k] = U.rgb(VILLAGE_GROUND[k]);
    if (city) for (const k in CITY_GROUND) base[k] = U.rgb(CITY_GROUND[k]);
    // In woodland the forest's colours hold in the wood, the plains' beyond,
    // mixed in patches across the edge of the wood.
    const plains = {};
    for (const k in base) plains[k] = base[k];
    if (woodland) {
      for (const k in FOREST_GROUND) base[k] = U.rgb(FOREST_GROUND[k]);
      for (const k in WOOD_GROUND) base[k] = U.rgb(WOOD_GROUND[k]);
      // Ramps in the wood are the wet road's brown.
      base[SURF.RAMP] = base[SURF.MUCK];
      for (const k in PLAINS_GROUND) plains[k] = U.rgb(PLAINS_GROUND[k]);
    }
    const grassTufts = GRASS_TUFTS.map(U.rgb);
    const granite = GRANITE.map(U.rgb), maquis = MAQUIS.map(U.rgb), stones = WALL_STONES.map(U.rgb);
    const street = village ? this.streets(track) : null, rb = track.def.roundabout;
    const leaves = (woodland ? NEEDLES : LEAVES).map(U.rgb), turf = TURF.map(U.rgb);
    // Fallen leaves: how many per cell, by surface.
    const litter = forest || woodland ? { [SURF.GRASS]: 0.22, [SURF.BERM]: 0.08, [SURF.TARMAC]: 0.012, [SURF.LEAVES]: 0.5, [SURF.MUCK]: 0.01 } : {};
    const hAt = (x, y) => hm[U.clamp(y, 0, H - 1) * W + U.clamp(x, 0, W - 1)];
    // Two pairs of ruts worn into soft ground: 1 in a rut, else 0.
    const ruts = (x, y) => {
      const lat = Math.abs(track.locate(x + 0.5, y + 0.5).lat);
      return Math.abs(lat - 5) < 1.2 || Math.abs(lat - 12) < 1.2 ? 1 : 0;
    };
    // How much of the ground within 3 cells is sand (a summed-area table), so
    // sand and dirt spill into each other where they meet.
    const sat = new Uint32Array((W + 1) * (H + 1));
    for (let y = 0; y < H; y++) {
      for (let x = 0; x < W; x++) {
        sat[(y + 1) * (W + 1) + x + 1] = (sm[y * W + x] === SURF.SAND ? 1 : 0)
          + sat[y * (W + 1) + x + 1] + sat[(y + 1) * (W + 1) + x] - sat[y * (W + 1) + x];
      }
    }
    const sandNear = (x, y) => {
      const x0 = Math.max(0, x - 3), x1 = Math.min(W, x + 4), y0 = Math.max(0, y - 3), y1 = Math.min(H, y + 4);
      const n = sat[y1 * (W + 1) + x1] - sat[y0 * (W + 1) + x1] - sat[y1 * (W + 1) + x0] + sat[y0 * (W + 1) + x0];
      return n / ((x1 - x0) * (y1 - y0));
    };
    // Units driven since the last water, per sample: the ruts out of it are wet.
    const sinceWater = new Float32Array(track.n).fill(Infinity);
    for (let j = 0, since = Infinity; j < 2 * track.n; j++) {
      since = track.surf[j % track.n] === SURF.WATER ? 0 : since + STEP;
      sinceWater[j % track.n] = since;
    }

    for (let x = 0; x < W; x++) {
      for (let y = 0; y < H; y++) {
        const c = y * W + x, s = sm[c], h = hm[c];
        // Lit from the left and a little behind: slopes facing it are lighter.
        const gx = hAt(x + 1, y) - hAt(x - 1, y), gy = hAt(x, y + 1) - hAt(x, y - 1);
        let light = U.clamp(1 + gx * 0.09 + gy * 0.06, 0.6, 1.3);
        const wk = woodland ? this.woodAt(track, x) : 1;
        const wood = wk > 0.15 + 0.7 * hash(c, track.def.seed + 17, 6);
        let [r, g, b] = wood ? base[s] : plains[s];
        let grain = 0.07;
        // Woodland: a river runs through the wood, a lake lies on the plains.
        const river = woodland && track.dist[c] > track.w ? this.riverAt(track, x + 0.5, y + 0.5) - 3.5 + hash(c, track.def.seed + 11, 3) : 9;
        const lake = woodland && track.dist[c] > track.w + BERM ? Render.lakeAt(track, x, y) : 0;
        if (river < 0 || lake > 1) {
          // Brown water in the forest, blue on the plains, a glint or two.
          [r, g, b] = river < 0 ? [70, 84, 76] : [62, 104, 140];
          grain = 0.04;
          light = 1;
          if ((x * 3 + y * 7) % 29 === 0) light += 0.3;
        } else if (river < 1.5 || lake > 0.8) {
          // Reeds and wet stones along the banks.
          [r, g, b] = rnd() < 0.5 ? [96, 104, 58] : [70, 80, 44];
        } else if (coast && s !== SURF.RAMP) {
          [r, g, b, grain, light] = this.coastGround(track, c, x, y, noise[c], light, barTop);
        } else if (frozen && frozen[c] && s === SURF.GRASS) {
          // The frozen lake: blue-white ice, swept bare in places and drifted
          // with snow in others, the odd crack; open water in the hole, with
          // a rim of broken ice round it.
          const hole = this.lakeAt(track, x, y), seed = track.def.seed;
          grain = 0.025;
          if (hole > 1) {
            [r, g, b] = [30, 56, 84];
            grain = 0.04;
            light = 1;
            if ((x * 3 + y * 7) % 29 === 0) light += 0.4;
          } else if (hole > 0.7) {
            [r, g, b] = hash(c, seed + 75, 2) > 0.45 ? [226, 238, 248] : [150, 188, 216];
          } else if (hash(c, seed + 71, 10) + 0.25 * hash(c, seed + 77, 3) > 0.84) {
            [r, g, b] = SNOWY;
          } else {
            [r, g, b] = [178, 208, 230];
            if ((x * 2 + y * 5) % 37 < 2) light += 0.18;
            if (Math.abs(hash(c, seed + 73, 14) - 0.5) < 0.012) [r, g, b] = [128, 166, 196];
          }
        } else if (frozen && frozen[c] && s === SURF.BERM) {
          // Along the ice, a low ridge of snow ploughed off the road.
          [r, g, b] = track.dist[c] > track.w + BERM - 3 ? [238, 244, 252] : [214, 228, 242];
          grain = 0.03;
        } else if (s === SURF.LAKE) {
          // Lake ice on the road, scored white by studded tyres along the
          // two pairs of tracks, with streaks of shine.
          grain = 0.025;
          if (ruts(x, y)) { [r, g, b] = [212, 228, 242]; grain = 0.04; }
          else if ((x * 2 + y * 5) % 37 < 2) light += 0.2;
        } else if (city && s === SURF.GRASS) {
          [r, g, b] = this.cityGround(track, c, x, y, noise[c]);
          grain = track.land[c] ? 0.08 : 0.03;
        } else if (city && s === SURF.BERM) {
          // Pavement with a kerb on land; on a bridge, a walkway and a parapet
          // with posts.
          const d = track.dist[c] - track.w, i = track.near[c];
          if (track.land[c]) [r, g, b] = d < 1.3 ? CITY.kerb : (x % 6 === 0 || y % 5 === 0) ? CITY.walkway : CITY.pavement;
          else if (d > BERM - 2.5) [r, g, b] = i % 5 === 0 ? CITY.walkway : CITY.parapet;
          else [r, g, b] = CITY.walkway;
          grain = 0.05;
        } else if (city && track.leaf[track.near[c]] && track.dist[c] <= track.w) {
          // The drawbridge: steel leaves, hazard stripes along their lips, the
          // dark gap between them.
          const k = track.leaf[track.near[c]];
          if (k === 3) [r, g, b] = CITY.gap;
          else if (k === 2) [r, g, b] = ((x + y) >> 2) % 2 ? [236, 196, 36] : [28, 28, 28];
          else { [r, g, b] = CITY.steel; if (track.near[c] % 2 === 0) light -= 0.15; }
          grain = 0.04;
        } else if (s === SURF.MUCK) {
          // Wet forest dirt: dark, rutted, with puddles in the ruts.
          grain = 0.1;
          if (ruts(x, y)) {
            if (hash(c, track.def.seed + 13, 5) > 0.6) { [r, g, b] = [86, 92, 88]; grain = 0.04; }
            else light -= 0.16;
          }
        } else if (woodland && !wood && s === SURF.GRASS) {
          // Grass on the plains, in tufts.
          grain = 0.1;
          const k = rnd();
          if (k < 0.2) [r, g, b] = rnd.pick(grassTufts);
        } else if (s === SURF.MUD) {
          // Churned mud: deep ruts, water standing in them here and there.
          grain = 0.12;
          if (ruts(x, y)) {
            if (hash(c, track.def.seed + 13, 4) > 0.7) { [r, g, b] = [96, 92, 80]; grain = 0.04; }
            else light -= 0.22;
          }
        } else if (s === SURF.WATER) {
          grain = 0.03;
          if ((x + y * 3) % 23 === 0 || (x * 7 + y) % 31 === 0) light += 0.25;
        } else if (s === SURF.RAMP) {
          // Planks across the direction of travel.
          const i = track.near[c];
          if (i % 3 === 0) light -= 0.25;
        } else if (village && s === SURF.BERM) {
          // Pavement along the streets; out in the lanes, a verge and a low
          // dry-stone wall.
          if (street[track.near[c]]) {
            [r, g, b] = (x % 5 === 0 || y % 4 === 0) ? [160, 150, 128] : [196, 186, 162];
            grain = 0.05;
          } else if (track.dist[c] > track.w + BERM - 3.5) {
            // Coursed stones with dark joints, a pale cap and a shadow at the foot.
            const d = track.dist[c] - track.w - BERM, row = y >> 1;
            if (d > -0.9) [r, g, b] = [64, 58, 50];
            else if (d < -2.7) [r, g, b] = [206, 198, 180];
            else if (y % 2 === 0 || (x + (row % 2) * 2) % 4 === 0) [r, g, b] = [88, 82, 72];
            else [r, g, b] = stones[(Math.floor((x + (row % 2) * 2) / 4) * 7 + row * 3) % stones.length];
            grain = 0.08;
          } else {
            [r, g, b] = [130, 116, 84];
          }
        } else if (s === SURF.ASPHALT) {
          // Dry, sun-bleached, with a dashed line down the middle (not across
          // the crossroads).
          grain = 0.06;
          const away = !rb || Math.hypot(x - rb.at[0], y - rb.at[1]) > rb.r + track.w;
          const lat = Math.abs(track.locate(x + 0.5, y + 0.5).lat);
          if (away && lat < 0.9 && track.near[c] % 8 < 4) {
            [r, g, b] = [222, 218, 200];
            grain = 0.03;
          } else if (city && lat > track.w - 2.6 && lat < track.w - 1.6) {
            [r, g, b] = [200, 200, 196];   // a white line along each edge
            grain = 0.03;
          }
        } else if (village && s === SURF.GRASS) {
          // Outcrops of granite and clumps of maquis in the dry ground.
          grain = 0.1;
          const seed = track.def.seed;
          if (hash(c, seed + 5, 16) > 0.64) {
            [r, g, b] = noise[c] < -0.4 ? [104, 98, 92] : granite[Math.floor((noise[c] + 0.5) * 2.99)];
            grain = 0.06;
          } else if (hash(c, seed + 9, 7) > 0.62) {
            [r, g, b] = maquis[Math.floor((noise[c] + 0.5) * 2.99)];
          } else if (rnd() < 0.08) {
            [r, g, b] = [178, 160, 110];
          }
        } else if (s === SURF.BERM && track.dist[c] > track.w + BERM - 2.5 && !highland) {
          // Along the top of the bank: a tyre wall, straw bales in the woods, or
          // a ridge of snow with an orange marker pole now and then.
          if (snow) {
            [r, g, b] = track.near[c] % 14 === 0 ? [240, 112, 32] : [250, 252, 255];
            grain = 0.03;
          } else if (forest || woodland) {
            [r, g, b] = track.near[c] % 5 === 0 ? [120, 96, 40] : [204, 170, 80];
            grain = 0.25;
          } else {
            r = 34; g = 32; b = 30; grain = 0.2;
          }
        } else if (s === SURF.DIRT || s === SURF.SAND) {
          grain = 0.1;
          const sand = sandNear(x, y), other = wood ? base : plains;
          // (In the city, sand thins out into the asphalt.)
          if (s === SURF.DIRT ? rnd() < sand * 0.8 : rnd() < (1 - sand) * 0.6) [r, g, b] = city ? base[track.road] : other[s === SURF.DIRT ? SURF.SAND : SURF.DIRT];
          const rut = ruts(x, y), wet = 1 - sinceWater[track.near[c]] / WET_RUTS;
          if (rut && hash(c, track.def.seed + 29, 3) < wet * 1.3) {
            // Wet ruts out of the water, drying in patches as they go.
            if (wet > 0.55 && hash(c, track.def.seed + 31, 2) > 0.72) { [r, g, b] = [104, 110, 106]; grain = 0.04; }
            else { r *= 0.62; g *= 0.6; b *= 0.6; }
          } else if (hash(c, track.def.seed + 33, 3) < (wet - 0.75) * 3) {
            // Right out of the water the whole road is wet, in patches.
            r *= 0.7; g *= 0.68; b *= 0.68;
          } else light -= rut * (s === SURF.DIRT ? 0.14 : 0.09);
        } else if (s === SURF.TARMAC) {
          // Wet: the odd glint of sky.
          grain = 0.06;
          if (rnd() < 0.01) light += 0.3;
        } else if (s === SURF.SNOW) {
          // Packed snow with two pairs of ruts worn into it.
          grain = 0.04;
          light -= ruts(x, y) * 0.1;
        } else if (s === SURF.ICE) {
          // Streaks of shine across the ice.
          grain = 0.02;
          if ((x * 2 + y * 5) % 37 < 2) light += 0.25;
        } else if (s === SURF.TURF) {
          // Worn grass, with two pairs of muddy ruts.
          grain = 0.1;
          if (ruts(x, y)) { r = 98; g = 84; b = 50; }
        } else if (highland && s === SURF.GRASS) {
          grain = 0.12;
          const lake = Render.lakeAt(track, x, y);
          if (lake > 1) {
            // Peaty lochan: dark water, ripples from the rain, reeds round it.
            [r, g, b] = [52, 72, 94];
            grain = 0.04;
            if ((x * 3 + y * 7) % 29 === 0) light += 0.3;
          } else if (lake > 0.8) {
            [r, g, b] = rnd() < 0.5 ? [122, 122, 62] : [82, 96, 48];
          } else {
            // Heather and gorse grow in clumps.
            const k = rnd(), seed = track.def.seed;
            if (hash(c, seed + 3, 9) > 0.62 && k < 0.38) [r, g, b] = rnd.pick(heather);
            else if (k < 0.18) [r, g, b] = rnd.pick(tufts);
          }
        } else if (snow && (s === SURF.GRASS || s === SURF.DRIFT)) {
          // Fresh snow: smooth, with the odd sparkle.
          grain = 0.025;
          if (rnd() < 0.006) light += 0.25;
        }
        if (litter[s] && river > 0 && rnd() < litter[s] * wk && !(s === SURF.BERM && track.dist[c] > track.w + BERM - 2.5)) {
          [r, g, b] = rnd.pick(leaves);
        }
        // The roundabout: a cobbled island inside a red and white kerb.
        if (rb && s !== SURF.BERM) {
          const d = Math.hypot(x + 0.5 - rb.at[0], y + 0.5 - rb.at[1]);
          if (d < rb.r) {
            const a = Math.atan2(y + 0.5 - rb.at[1], x + 0.5 - rb.at[0]);
            if (d > rb.r - 2) [r, g, b] = Math.floor((a + Math.PI) / Math.PI * 8) % 2 ? [200, 40, 32] : [236, 232, 222];
            else [r, g, b] = (x + y) % 3 === 0 || (x - y) % 4 === 0 ? [140, 128, 108] : [178, 166, 142];
            grain = 0.08;
          }
        }
        // The start/finish line: a chequered band across the track.
        let line = false;
        if (track.dist[c] <= track.w && s !== SURF.BERM) {
          const ds = track.near[c] * STEP - track.s0;
          if (Math.abs(ds) < 4) {
            line = true;
            const loc = track.locate(x + 0.5, y + 0.5);
            const on = (Math.floor((loc.lat + 40) / 4) + (ds < 0 ? 1 : 0)) % 2;
            [r, g, b] = on ? [240, 240, 240] : [30, 30, 30];
            grain = 0.02;
          }
        }
        // Ragged patches of dry grass on the stadium floor.
        if (stadium && s === SURF.GRASS && 0.7 * hash(c, track.def.seed, 24) + 0.3 * hash(c, track.def.seed + 7, 6) > 0.6) {
          [r, g, b] = turf[noise[c] > 0.38 ? 2 : noise[c] < -0.3 ? 0 : 1];
          grain = 0.12;
        }
        // Winter: snow over the ground, ice on the lakes, a dusting on the road.
        if (w.snow) [r, g, b, grain, light] = this.snowOver(track, c, x, y, s, [r, g, b], grain, light, { river, city, highland, woodland, line });
        light *= 1 + noise[c] * grain * 2;
        if (plan) {
          r *= plan.light[c * 3]; g *= plan.light[c * 3 + 1]; b *= plan.light[c * 3 + 2];
        }
        const col = pack(Math.round(r * light), Math.round(g * light), Math.round(b * light));
        const y0 = Math.round(VIEW_TOP + y * VIEW_Y - h * VIEW_Z);
        const y1 = y + 1 < H ? Math.round(VIEW_TOP + (y + 1) * VIEW_Y - hm[c + W] * VIEW_Z) : SCREEN_H;
        // Faces dropping toward the viewer are darker than the tops (bluer in snow).
        const face = snow || w.snow ? pack(Math.round(r * 0.7), Math.round(g * 0.76), Math.round(b * 0.86))
          : pack(Math.round(r * 0.62), Math.round(g * 0.62), Math.round(b * 0.62));
        for (let sy = y0; sy < Math.max(y0 + 1, y1); sy++) {
          if (sy < 0 || sy >= SCREEN_H) continue;
          px[sy * SCREEN_W + x] = sy > y0 + 1 && y + 1 < H ? face : col;
        }
      }
    }
    ctx.putImageData(img, 0, 0);
    this.crowd = [];
    this.trees = [];
    this.sheep = [];
    this.bulbs = [];
    if (highland) {
      this.paintEdges(ctx, track);
      // A few Scots pines and green trees, gorse in flower, the odd stone, and sheep.
      this.plant(track, rnd, { tries: 400, min: 3, spread: 5, max: 8, spacing: 2.4,
        kind: rnd => rnd() < 0.5 ? 'pine' : rnd() < 0.75 ? 'green' : 'stone' });
      this.plant(track, rnd, { tries: 160, min: 2, spread: 3, max: 5, spacing: 1.5, kind: () => 'gorse' });
      this.flock(track, rnd);
    } else if (village) {
      // Houses along the streets, then maquis, granite boulders and pines.
      this.houses(track, rnd, street);
      this.plant(track, rnd, { tries: 900, min: 2, spread: 4, max: 7, spacing: 1.6,
        kind: rnd => { const k = rnd(); return k < 0.55 ? 'maquis' : k < 0.8 ? 'stone' : 'pine'; } });
    } else if (forest) {
      this.plant(track, rnd, { tries: 4000, min: 3, spread: 7, max: 9, kind: rnd => rnd() < 0.25 ? 'pine' : 'leafy' });
      this.fog = this.fogLayer(rnd);
    } else if (woodland) {
      for (const l of track.def.lakes || []) if (l.pier) this.pier(ctx, track, l.pier);
      // A wood of pines and broadleaves thinning out into the plains, where
      // there are a few trees, gorse and stones.
      this.plant(track, rnd, { tries: 3600, min: 3, spread: 7, max: 9, where: x => rnd() < this.woodAt(track, x) ** 1.5,
        kind: rnd => { const k = rnd(); return k < 0.4 ? 'pine' : k < 0.93 ? 'green' : 'leafy'; } });
      this.plant(track, rnd, { tries: 400, min: 2, spread: 5, max: 8, spacing: 2, where: x => rnd() < 1 - this.woodAt(track, x),
        kind: rnd => { const k = rnd(); return k < 0.3 ? 'green' : k < 0.8 ? 'gorse' : 'stone'; } });
    } else if (city) {
      this.cityScenery(ctx, track, rnd, plan);
    } else if (coast) {
      // Buoys and bunting along the sea (the islands are the edge where the
      // course touches them), then the islands' scenery and the beaches' crowd.
      this.paintEdges(ctx, track, c => !track.isle[c], true);
      this.coastScenery(ctx, track, rnd);
    } else if (snow) {
      // On a frozen lake, posts and bunting along the ice (the snow banks
      // stay on land), the trees on the shore and penguins on the ice.
      if (frozen) this.paintEdges(ctx, track, c => frozen[c]);
      const ashore = frozen ? (x, y) => !frozen[Math.floor(y) * WORLD_W + Math.floor(x)]
        && !frozen[Math.min(WORLD_H - 1, Math.floor(y) + 5) * WORLD_W + Math.floor(x)] : undefined;
      // Sparse snowy pines in clumps and clearings, and a few rocks.
      this.plant(track, rnd, { tries: 700, min: 3, spread: 6, max: 8, spacing: 2.2, where: ashore,
        kind: rnd => rnd() < 0.82 ? 'snowpine' : 'rock' });
      if (track.def.penguins) this.colonies(track, rnd);
    } else {
      this.paintStands(ctx, rnd);
      // Dry desert scrub and the odd cactus round the infield and below the
      // boards, never over the crowd.
      this.plant(track, rnd, { tries: 500, min: 3, spread: 4, max: 7, kind: rnd => rnd() < 0.1 ? 'cactus' : 'bush', top: STANDS.BOTTOM + 2 });
      this.devils = w.snow ? [] : this.dustDevils(track);
    }
    if (w.lights) this.stringLights(ctx, track);
    if (w.tree) this.christmasTree(track);
    this.bakeTrees(ctx);
    if (this.bulbs.length || w.tree) this.settleBulbs(ctx);
    this.trackCanvas = cv;
    this.trackFor = track;
    return cv;
  },

  // One cell under winter's snow: only its colour changes, never the surface.
  // Off the road, fresh snow with a tuft of the ground showing here and there
  // and ice on the lakes; the sea and the river stay water; the banks, walls
  // and pavements get a cap of it. On the road a dusting, thicker along the
  // edges, with the tyre tracks worn through, so the surface still reads as
  // itself; water stays water and wet mud takes little. Returns [r, g, b,
  // grain, light].
  snowOver(track, c, x, y, s, col, grain, light, o) {
    const seed = track.def.seed;
    const mix = k => col.map((v, i) => v + (SNOWY[i] - v) * k);
    if (track.dist[c] <= track.w && s !== SURF.BERM) {
      if (s === SURF.WATER || s === SURF.SNOW || s === SURF.ICE || s === SURF.DRIFT) return [...col, grain, light];
      const lat = Math.abs(track.locate(x + 0.5, y + 0.5).lat);
      const rut = Math.abs(lat - 5) < 1.2 || Math.abs(lat - 12) < 1.2;
      let k = rut ? 0.08 : lat > track.w - 3 ? 0.7 : 0.35;
      if (s === SURF.MUD || s === SURF.MUCK) k *= 0.45;
      if (o.line) k *= 0.3;
      k *= 0.75 + 0.5 * hash(c, seed + 53, 3);
      return [...mix(Math.min(1, k)), grain, light];
    }
    if (o.river < 0 || (o.city && !track.land[c])) return [...col, grain, light];
    if ((o.highland || o.woodland) && s === SURF.GRASS && this.lakeAt(track, x, y) > 1) {
      return [...((x * 2 + y * 5) % 37 < 2 ? [222, 236, 246] : [180, 206, 226]), 0.02, 1];
    }
    if (s === SURF.BERM) return [...mix(0.65), grain, light];
    if (hash(c, seed + 51, 3) > 0.86) return [...mix(0.4), grain, light];
    return [...SNOWY, 0.03, hash(c, seed + 57, 1) > 0.994 ? light + 0.2 : light];
  },

  // Winter's strings of lights (since 0.31.0): bulbs along the top of the
  // banks on both sides of the road, on a dark wire, every few samples; in
  // the stadium also along the top of the boards (the Highlands' hang on the
  // bunting rope: paintEdges). Painted dim; drawBulbs lights them each frame.
  stringLights(ctx, track) {
    const add = (x, y) => this.bulbs.push({ x, y, col: BULBS[this.bulbs.length % BULBS.length],
      ph: hash(this.bulbs.length, 71, 1) * 6.283, sp: 1.6 + hash(this.bulbs.length, 73, 1) * 2.4 });
    if (track.def.setting === 'stadium') {
      for (let x = 3; x < SCREEN_W; x += 6) add(x, STANDS.WALL - 1);
    }
    if (track.def.setting !== 'highland' && track.def.setting !== 'coast') {   // (the coast's bunting carries its own)
      const off = track.w + BERM - 1;
      for (const side of [-1, 1]) {
        let prev = null;
        for (let i = 0; i < track.n; i += 3) {
          const [x, y] = track.pointAt(i * STEP, side * off);
          const c = Math.floor(y) * WORLD_W + Math.floor(x);
          const near = track.near[c] ?? -1;
          // Not on the inside of tight bends, where the offset folds back.
          // (On a frozen lake, the bunting along the ice carries its own.)
          if (x < 0 || y < 0 || x >= WORLD_W || y >= WORLD_H || near < 0
            || Math.abs(wrapAngle((near - i) / track.n * Math.PI * 2)) > 0.08 || track.dist[c] < track.w + 1
            || (track.frozen && track.frozen[c])) {
            prev = null;
            continue;
          }
          const [sx, sy] = toScreen(x, y, track.heightAt(x, y)).map(Math.round);
          if (prev && Math.abs(prev[0] - sx) + Math.abs(prev[1] - sy) < 12) this.line(ctx, prev[0], prev[1], sx, sy - 1, '#262420');
          add(sx, sy - 1);
          prev = [sx, sy - 1];
        }
      }
    }
    for (const b of this.bulbs) Px.rect(ctx, b.x, b.y, 1, 1, U.shade(b.col, -0.45));
  },

  // The Christmas tree, beside the flag man on free ground that hides no
  // road, below the top of the view (and in the stadium, clear of the
  // stands); a smaller one where a big one doesn't fit.
  christmasTree(track) {
    const [fx, fy] = track.def.flagman;
    const stadium = track.def.setting === 'stadium';
    // Round the flag man, then (Mice City's stands by the sea, at the top
    // of the view) beside the road from the start onwards.
    const spots = [];
    for (const d of [10, 13, 16, 20, 25, 30]) {
      for (let k = 0; k < 16; k++) spots.push([fx + Math.cos(k / 16 * Math.PI * 2) * d, fy + Math.sin(k / 16 * Math.PI * 2) * d * 0.8]);
    }
    const i0 = Math.round(track.s0 / STEP);
    for (let j = 0; j < track.n; j += 4) {
      for (const side of [1, -1]) spots.push(track.pointAt(U.mod(i0 + j, track.n) * STEP, side * (track.w + BERM + 6)));
    }
    for (const [x, y] of spots) {
      for (const r of [9, 7, 5]) {
        const tall = treeHeight('pine', r) + Math.round(3 + r * 0.5);
        if (x < 8 || y < 8 || x >= WORLD_W - 8 || y >= WORLD_H - 2) continue;
        const c = Math.floor(y) * WORLD_W + Math.floor(x);
        if (track.dist[c] < track.w + BERM + 3 || this.lakeAt(track, x, y) > 0.7) continue;
        if (track.def.river && this.riverAt(track, x, y) < 6) continue;
        if (track.land && !track.land[c]) continue;
        if (track.isle && track.isle[c] !== 2) continue;
        const back = Math.floor(y - tall * 0.6 / VIEW_Y);
        if (back >= 0 && track.dist[back * WORLD_W + Math.floor(x)] < track.w + 1) continue;
        const z = track.heightAt(x, y), top = toScreen(x, y, z)[1] - tall;
        if (top < VIEW_TOP + 2 || (stadium && top - 4 < STANDS.BOTTOM)) continue;
        if (this.trees.some(t => t.house ? x > t.x0 - 4 && x < t.x1 + 4 && y > t.y0 - 4 && y < t.y1 + 8
          : Math.hypot(t.x - x, t.y - y) < t.r + r)) continue;
        this.trees.push({ x, y, r, z, ...Sprites.christmasTree(r) });
        return;
      }
    }
  },

  // After baking: bulbs a tree or house was baked over stay dark (drawn each
  // frame, they'd shine through it); the Christmas tree's baubles and star
  // join them, in its place.
  settleBulbs(ctx) {
    const a = ctx.getImageData(0, 0, SCREEN_W, SCREEN_H).data;
    const g = this.groundCanvas.getContext('2d').getImageData(0, 0, SCREEN_W, SCREEN_H).data;
    this.bulbs = this.bulbs.filter(b => {
      if (b.x < 0 || b.y < 0 || b.x >= SCREEN_W || b.y >= SCREEN_H) return false;
      const i = (b.y * SCREEN_W + b.x) * 4;
      return a[i] === g[i] && a[i + 1] === g[i + 1] && a[i + 2] === g[i + 2];
    });
    for (const t of this.trees) {
      if (!t.lights) continue;
      for (const [x, y, col] of t.lights) this.bulbs.push({ x: t.sx + x, y: t.sy + y, col, ph: (x * 7 + y * 3) % 6.283, sp: 2 + (x % 3) });
      this.bulbs.push({ x: t.sx + t.star[0], y: t.sy + t.star[1], col: '#fff4b0', ph: 0, sp: 1.2, star: true });
    }
  },

  // Each frame: the bulbs twinkle, each at its own pace, with a little glow.
  drawBulbs(ctx, time) {
    // Grouped by colour and two glow levels: a handful of fills a frame,
    // not one per bulb.
    const groups = new Map();
    for (const b of this.bulbs) {
      const v = Math.sin(time * b.sp + b.ph);
      if (v < -0.2) continue;
      if (!groups.has(b.col)) groups.set(b.col, [[], []]);
      groups.get(b.col)[v > 0.45 || b.star ? 0 : 1].push(b);
    }
    for (const [col, [bright, soft]] of groups) {
      ctx.fillStyle = col;
      for (const [list, alpha] of [[bright, 0.32], [soft, 0.14]]) {
        if (!list.length) continue;
        ctx.globalAlpha = alpha;
        ctx.beginPath();
        for (const b of list) ctx.rect(b.x - 1, b.y - 1, 3, 3);
        ctx.fill();
      }
      ctx.globalAlpha = 1;
      ctx.beginPath();
      for (const b of bright) ctx.rect(b.x, b.y, 1, 1);
      for (const b of soft) ctx.rect(b.x, b.y, 1, 1);
      ctx.fill();
    }
  },

  // Trees, scrub, rocks and houses never move, so they are painted into the
  // track image once, back to front. Each frame only those overlapping
  // something that moves are drawn again (see world()), found through a grid
  // of screen cells, over the bare ground kept from before.
  bakeTrees(ctx) {
    const [ground, gctx] = U.canvas(SCREEN_W, SCREEN_H);
    gctx.drawImage(ctx.canvas, 0, 0);
    this.groundCanvas = ground;
    this.trees.sort((a, b) => a.y - b.y);
    this.treeGrid = new Map();
    this.trees.forEach((tr, i) => {
      const [sx, sy] = toScreen(tr.x, tr.y, tr.z);
      tr.sx = Math.round(sx - tr.ox);
      tr.sy = Math.round(sy - tr.oy);
      tr.order = i;
      ctx.drawImage(tr.img, tr.sx, tr.sy);
      for (let gy = tr.sy >> TREE_CELL; gy <= (tr.sy + tr.img.height - 1) >> TREE_CELL; gy++) {
        for (let gx = tr.sx >> TREE_CELL; gx <= (tr.sx + tr.img.width - 1) >> TREE_CELL; gx++) {
          const key = gy * 64 + gx;
          if (!this.treeGrid.has(key)) this.treeGrid.set(key, []);
          this.treeGrid.get(key).push(tr);
        }
      }
    });
  },

  // Note a screen rectangle something moving is drawn in: the bare ground goes
  // back under it, and the trees over it are drawn again, clipped to it, in
  // their place in the depth order (once each: some have soft edges).
  over(hit, x, y, w, h) {
    hit.rects.push(x, y, w, h);
    for (let gy = y >> TREE_CELL; gy <= (y + h - 1) >> TREE_CELL; gy++) {
      for (let gx = x >> TREE_CELL; gx <= (x + w - 1) >> TREE_CELL; gx++) {
        for (const tr of this.treeGrid.get(gy * 64 + gx) || []) {
          if (x >= tr.sx + tr.img.width || x + w <= tr.sx || y >= tr.sy + tr.img.height || y + h <= tr.sy) continue;
          let rects = hit.get(tr);
          if (!rects) hit.set(tr, rects = []);
          rects.push(x, y, w, h);
        }
      }
    }
  },

  // Board i of the wall in front of the stands; in a Time Attack, a board with
  // `attack` says that instead (painted over the baked one each frame).
  board(ctx, i, attack) {
    const { WALL, BOTTOM } = STANDS, b = STADIUM.boards[i % STADIUM.boards.length], bw = SCREEN_W / 4, x = i * bw;
    Px.rect(ctx, x, WALL, bw, BOTTOM - WALL, b.bg);
    Px.rect(ctx, x, WALL, 1, BOTTOM - WALL, '#101010');
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, WALL, bw, BOTTOM - WALL);
    ctx.clip();
    Px.text(ctx, attack && b.attack ? b.attack : b.text, x + bw / 2, WALL + 1, 8, b.fg);
    ctx.restore();
    if (attack) Px.rect(ctx, x, WALL, bw, 1, 'rgba(255,255,255,0.35)');
  },

  // The empty stands and the boards. The crowd is drawn each frame, so it can
  // jump; here we only decide who sits where.
  paintStands(ctx, rnd) {
    const { TIERS, TIER_H, TOP, WALL, BOTTOM } = STANDS;
    const w = this.winter;
    Px.rect(ctx, 0, VIEW_TOP, SCREEN_W, TOP - VIEW_TOP, '#22222c');
    if (w.snow) Px.rect(ctx, 0, VIEW_TOP, SCREEN_W, 1, '#e8eef6');
    this.crowd = [];
    for (let i = 0; i < TIERS; i++) {
      const y = TOP + i * TIER_H;
      Px.rect(ctx, 0, y, SCREEN_W, TIER_H, '#5a5a66');
      // In winter, snow on the step of each tier.
      Px.rect(ctx, 0, y + TIER_H - 2, SCREEN_W, 1, w.snow ? '#e8eef6' : '#7a7a86');
      Px.rect(ctx, 0, y + TIER_H - 1, SCREEN_W, 1, '#383842');
      for (let x = 2 + (i % 2) * 1.5; x < SCREEN_W - 2; x += 3 + rnd() * 1.2) {
        if (rnd() < 0.12) continue;
        // The winter crowd wears coats, and one in six a Santa hat.
        this.crowd.push({
          x: Math.round(x), y: y + TIER_H - 2,
          shirt: rnd.pick(w.crowd ? COATS : SHIRTS), skin: rnd.pick(SKINS),
          phase: rnd() * Math.PI * 2, speed: 7 + rnd() * 5,
          hat: w.crowd && this.crowd.length % 6 === 0,
        });
      }
    }
    // Stairs between the blocks of seats.
    for (const x of [96, 240, 384]) {
      Px.rect(ctx, x - 3, TOP, 6, WALL - TOP, '#6e6e78');
      for (let y = TOP + 2; y < WALL; y += 2) Px.rect(ctx, x - 3, y, 6, 1, '#4a4a54');
      this.crowd = this.crowd.filter(p => Math.abs(p.x - x) > 4);
    }
    // The wall of boards, with a highlight along the top and a shadow below.
    for (let i = 0; i < 4; i++) this.board(ctx, i, false);
    Px.rect(ctx, 0, WALL, SCREEN_W, 1, 'rgba(255,255,255,0.35)');
    Px.rect(ctx, 0, BOTTOM, SCREEN_W, 2, 'rgba(0,0,0,0.35)');
  },

  // Trees and bushes wherever the ground is free: big ones out in the open,
  // small ones squeezed between the rows of road. They are drawn each frame,
  // sorted with the cars, so a car can pass behind one. opts: tries, radius
  // (min + up to spread, at most max), kind(rnd), spacing (between plants, in
  // radii), top: the highest screen row a plant may reach, and where(x, y):
  // ground it may grow on.
  plant(track, rnd, opts) {
    const [fx, fy] = track.def.flagman;
    for (let tries = 0; tries < opts.tries; tries++) {
      const x = rnd() * WORLD_W, y = rnd() * WORLD_H;
      if (opts.where && !opts.where(x, y)) continue;
      if (track.def.river && this.riverAt(track, x, y) < 6) continue;
      const free = track.dist[Math.floor(y) * WORLD_W + Math.floor(x)] - track.w - BERM;
      let r = Math.min(opts.max, opts.min + rnd() * opts.spread, free * 0.6);
      const kind = opts.kind(rnd);
      // Shrink a tree in front of the road until it hides no more than the
      // near edge of it.
      const hides = r => {
        const back = y - treeHeight(kind, r) * 0.55 / VIEW_Y;
        return back >= 0 && track.dist[Math.floor(back) * WORLD_W + Math.floor(x)] < track.w;
      };
      while (r >= opts.min && hides(r)) r -= 1;
      if (r < opts.min || Math.hypot(x - fx, y - fy) < 16 || this.lakeAt(track, x, y) > 0.7) continue;
      const z = track.heightAt(x, y);
      if (opts.top && toScreen(x, y, z)[1] - treeHeight(kind, Math.round(r)) - 2 < opts.top) continue;
      if (this.trees.some(t => Math.hypot(t.x - x, t.y - y) < (t.r + r) * (opts.spacing || 0.9))) continue;
      const sp = Sprites.tree(rnd, kind, Math.round(r));
      this.dress(sp.img, kind, free);
      this.trees.push({ x, y, r, z, ...sp });
    }
  },

  // A planted thing in winter: snow on its tops (the snowy pines have
  // their own), and with the lights on, baubles on about one in three
  // evergreens near the road. Never touches the planting's random numbers.
  dress(img, kind, free) {
    if (this.winter.snow && kind !== 'snowpine') Sprites.snowCap(img);
    if (this.winter.lights && (kind === 'pine' || kind === 'snowpine' || kind === 'green') && free < 14 && this.trees.length % 3 === 0) {
      Sprites.baubles(img, 3 + (this.trees.length % 4), this.trees.length);
    }
  },

  // Which samples run through the village (houses along them): 1 or 0.
  streets(track) {
    const out = new Uint8Array(track.n);
    for (const v of track.def.village || []) {
      const c = track.nearestSample(v.at[0], v.at[1]), half = Math.round(v.len / 2 / STEP);
      for (let k = -half; k <= half; k++) out[U.mod(c + k, track.n)] = 1;
    }
    return out;
  },

  // Houses along both sides of the streets, just past the pavement. A house
  // in front of a road is kept low enough to hide none of it.
  houses(track, rnd, street) {
    const W = WORLD_W, edge = track.w + BERM;
    const free = (x, y) => x >= 0 && y >= 0 && x < W && y < WORLD_H && track.dist[Math.floor(y) * W + Math.floor(x)] >= edge;
    for (const side of [-1, 1]) {
      for (let i = 0; i < track.n; i += 3) {
        if (!street[i]) continue;
        const w = 14 + Math.floor(rnd() * 10), d = 10 + Math.floor(rnd() * 5);
        let h = 9 + Math.floor(rnd() * 6);
        const nx = -track.ty[i] * side, ny = track.tx[i] * side;
        const out = edge + 1 + Math.abs(nx) * w / 2 + Math.abs(ny) * d / 2;
        const cx = track.xs[i] + nx * out, cy = track.ys[i] + ny * out;
        const x0 = cx - w / 2, x1 = cx + w / 2, y0 = cy - d / 2, y1 = cy + d / 2;
        let ok = true;
        for (let y = y0; y <= y1 && ok; y += 2) for (let x = x0; x <= x1 && ok; x += 2) ok = free(x, y);
        if (!ok || !free(x1, y1) || !free(x1, y0)) continue;
        if (this.trees.some(t => t.house && x0 < t.x1 + 2 && x1 > t.x0 - 2 && y0 < t.y1 + 2 && y1 > t.y0 - 2)) continue;
        const hides = h => {
          const reach = (h + d * 0.45) * VIEW_Z / VIEW_Y;
          for (let y = y0 - reach; y < y0; y += 1.5) {
            for (let x = x0; x <= x1; x += 2) {
              if (y >= 0 && track.dist[Math.floor(y) * W + Math.floor(x)] < track.w) return true;
            }
          }
          return false;
        };
        while (h >= 6 && hides(h)) h--;
        if (h < 6) continue;
        this.trees.push({ x: cx, y: y1, r: Math.max(w, d) / 2, z: track.heightAt(cx, y1), house: true, x0, x1, y0, y1,
          ...Sprites.house(rnd, w, d, h, this.winter) });
      }
    }
  },

  // The city's plan, before the ground is painted: street lamps along the
  // road (alternating sides), blocks of buildings on the free land, and the
  // light all of them throw on the ground (per world cell, r g b multipliers).
  cityPlan(track) {
    const rnd = U.rng(track.def.seed + 101), W = WORLD_W, H = WORLD_H;
    const [fx, fy] = track.def.flagman;
    const lights = [], lamps = [], blocks = [];
    for (let i = 0, k = 0; i < track.n; i += LAMP_EVERY, k++) {
      const side = k % 2 ? 1 : -1, s = i * STEP;
      const [x, y] = track.pointAt(s, side * (track.w + 3.5));
      const c = Math.floor(y) * W + Math.floor(x);
      if (x < 2 || y < 2 || x >= W - 2 || y >= H - 2 || track.dist[c] < track.w + 1) continue;
      if (Math.abs(wrapAngle((track.near[c] - i) / track.n * Math.PI * 2)) > 0.08) continue;
      if (track.leaf[i] || Math.hypot(x - fx, y - fy) < 22) continue;
      // The arm reaches over the road, to the left or right on the screen.
      const ax = track.ty[i] * side;
      lamps.push({ x, y, arm: Math.abs(ax) > 0.5 ? Math.sign(ax) : 0 });
      const [lx, ly] = track.pointAt(s, side * (track.w - 3));
      lights.push({ x: lx, y: ly, r: 28, col: CITY.lamp });
    }
    // Blocks on free land, away from the road and the shore, not touching.
    const free = (x, y) => {
      if (x < 1 || y < 1 || x >= W - 1 || y >= H - 1) return false;
      const c = Math.floor(y) * W + Math.floor(x);
      return track.land[c] && track.dist[c] >= track.w + BERM + 2 && track.shore[c] > (track.land[c] === 2 ? 10 : 2);
    };
    for (let tries = 0; tries < 5000; tries++) {
      const w = 12 + Math.floor(rnd() * 18), d = 10 + Math.floor(rnd() * 14);
      const x0 = Math.floor(rnd() * W), y0 = Math.floor(rnd() * H), x1 = x0 + w, y1 = y0 + d;
      let ok = true;
      for (let y = y0; y <= y1 && ok; y += 2) for (let x = x0; x <= x1 && ok; x += 2) ok = free(x, y);
      if (!ok || !free(x1, y1) || !free(x1, y0) || !free(x0, y1)) continue;
      if (blocks.some(b => x0 < b.x1 + 4 && x1 > b.x0 - 4 && y0 < b.y1 + 4 && y1 > b.y0 - 4)) continue;
      const resort = track.land[y0 * W + x0] === 2;
      let h = resort ? 8 + Math.floor(rnd() * 6) : 10 + Math.floor(rnd() ** 1.5 * 34);
      // Kept low enough to hide no road, and below the top of the screen.
      const hides = h => {
        if (y0 * VIEW_Y < h * VIEW_Z + 2) return true;
        const reach = (h + d * 0.45) * VIEW_Z / VIEW_Y;
        for (let y = y0 - reach; y < y0; y += 1.5) {
          for (let x = x0; x <= x1; x += 2) {
            if (y >= 0 && track.dist[Math.floor(y) * W + Math.floor(x)] < track.w + 2) return true;
          }
        }
        return false;
      };
      while (h >= 7 && hides(h)) h--;
      if (h < 7) continue;
      const neon = rnd.pick(NEON);
      blocks.push({ x0, x1, y0, y1, w, d, h, resort, neon });
      const n = U.rgb(neon);
      lights.push({ x: (x0 + x1) / 2, y: y1 + 3, r: 14, col: n.map(v => v / 255 * 0.45) });
    }
    // The light: moonlight everywhere, pools of it under lamps and neon,
    // rippled where it falls on the water.
    const light = new Float32Array(W * H * 3);
    for (let c = 0; c < W * H; c++) light.set(CITY.ambient, c * 3);
    for (const l of lights) {
      for (let y = Math.max(0, Math.floor(l.y - l.r)); y < Math.min(H, l.y + l.r); y++) {
        for (let x = Math.max(0, Math.floor(l.x - l.r)); x < Math.min(W, l.x + l.r); x++) {
          const d = Math.hypot(x + 0.5 - l.x, y + 0.5 - l.y);
          if (d >= l.r) continue;
          const c = y * W + x;
          let f = (1 - d / l.r) ** 2;
          if (!track.land[c] && track.dist[c] > track.w + BERM) f *= (y + (x >> 3)) % 3 ? 0.35 : 1.1;
          for (let k = 0; k < 3; k++) light[c * 3 + k] += l.col[k] * f;
        }
      }
    }
    return { light, lamps, blocks };
  },

  // The ground off the road in the city: sea (shallow and turquoise by the
  // shore, foam on the beaches), sand, lawns, paving and seawalls.
  cityGround(track, c, x, y, n) {
    const land = track.land[c], sh = track.shore[c];
    if (!land) {
      let col = CITY.sea;
      if (sh < 7) col = CITY.sea.map((v, k) => U.lerp(CITY.shallow[k], v, sh / 7));
      if (sh < 1.6 && track.def.land.some(l => l.resort) && this.resortNear(track, x, y)) col = CITY.foam;
      if ((x + ((y * 7) % 13)) % 11 < 2 && y % 3 === 0) col = col.map(v => v * 1.25);
      return col;
    }
    if (land === 2) {
      if (sh < 9) return sh < 2.5 ? CITY.beach.map(v => v * 0.8) : CITY.beach;
      return hash(c, track.def.seed + 41, 3) > 0.7 ? CITY.resortLawn.map(v => v * 1.2) : CITY.resortLawn;
    }
    if (sh < 1.5) return CITY.seawall;
    if (hash(c, track.def.seed + 43, 14) > 0.6) return n > 0.3 ? CITY.lawn.map(v => v * 1.15) : CITY.lawn;
    return (x % 8 === 0 || y % 6 === 0) ? CITY.paving.map(v => v * 0.85) : CITY.paving;
  },

  // Is resort land within a few units (for foam on its beaches)?
  resortNear(track, x, y) {
    for (const [dx, dy] of [[-2, 0], [2, 0], [0, -2], [0, 2]]) {
      const X = x + dx, Y = y + dy;
      if (X >= 0 && Y >= 0 && X < WORLD_W && Y < WORLD_H && track.land[Y * WORLD_W + X] === 2) return true;
    }
    return false;
  },

  // The city's buildings, palms, lamps, the toll booth by the start and the
  // ship in the port; and where the drawbridge's warning lights are.
  cityScenery(ctx, track, rnd, plan) {
    for (const b of plan.blocks) {
      const cx = (b.x0 + b.x1) / 2;
      this.trees.push({ x: cx, y: b.y1, r: Math.max(b.w, b.d) / 2, z: track.heightAt(cx, b.y1), house: true,
        x0: b.x0, x1: b.x1, y0: b.y0, y1: b.y1, ...Sprites.tower(rnd, b.w, b.d, b.h, b.resort, b.neon, this.winter.snow) });
    }
    for (const l of plan.lamps) {
      const sp = Sprites.lamp(l.arm);
      if (this.winter.snow) Sprites.snowCap(sp.img);
      this.trees.push({ x: l.x, y: l.y, r: 1, z: track.heightAt(l.x, l.y), ...sp });
    }
    const inBlock = (x, y) => plan.blocks.some(b => x > b.x0 - 3 && x < b.x1 + 3 && y > b.y0 - 3 && y < b.y1 + 3);
    const landAt = (x, y) => track.land[Math.floor(y) * WORLD_W + Math.floor(x)];
    // Palms: thick on the resort, here and there in the city.
    this.plant(track, rnd, { tries: 900, min: 3, spread: 2, max: 5, spacing: 1.3, kind: () => 'palm',
      where: (x, y) => { const l = landAt(x, y); return l && !inBlock(x, y) && (l === 2 || rnd() < 0.35); } });
    const [fx, fy] = track.def.flagman;
    const booth = Sprites.booth();
    if (this.winter.snow) Sprites.snowCap(booth.img);
    this.trees.push({ x: fx - 16, y: fy, r: 5, z: track.heightAt(fx - 16, fy), ...booth });
    if (track.def.ship) this.ship(ctx, track.def.ship);
    // The drawbridge's warning lights, on its parapets at each end.
    this.warnings = [];
    for (let i = 0; i < track.n; i++) {
      if (!track.leaf[i] || track.leaf[(i - 1 + track.n) % track.n] && track.leaf[(i + 1) % track.n]) continue;
      for (const side of [-1, 1]) {
        const [x, y] = track.pointAt(i * STEP, side * (track.w + BERM - 1));
        const [sx, sy] = toScreen(x, y, track.heightAt(x, y));
        Px.rect(ctx, sx, sy - 6, 1, 6, '#5a5e68');
        this.warnings.push({ x: Math.round(sx), y: Math.round(sy) - 7 });
      }
    }
  },

  // The cargo ship moored in the port, bow to the north: a pink hull,
  // containers stacked on the deck, the bridge and funnel at the stern.
  ship(ctx, { at: [cx, cy], len, beam }) {
    const deck = 3, sea = SEA_H, y0 = cy - len / 2, y1 = cy + len / 2, hb = beam / 2;
    const S = (x, y, z) => toScreen(x, y, z).map(Math.round);
    const poly = (pts, col) => {
      ctx.fillStyle = col;
      ctx.beginPath();
      pts.forEach(([x, y, z], k) => { const [sx, sy] = S(x, y, z); k ? ctx.lineTo(sx, sy) : ctx.moveTo(sx, sy); });
      ctx.closePath();
      ctx.fill();
    };
    const hull = [[cx, y0, deck], [cx + hb, y0 + 12, deck], [cx + hb, y1, deck], [cx - hb, y1, deck], [cx - hb, y0 + 12, deck]];
    // Its shadow on the water, the stern's face, then the deck.
    ctx.globalAlpha = 0.35;
    poly(hull.map(([x, y]) => [x + 2, y + 2, sea]), '#000000');
    ctx.globalAlpha = 1;
    poly([[cx - hb, y1, deck], [cx + hb, y1, deck], [cx + hb, y1, sea], [cx - hb, y1, sea]], '#8a2856');
    poly(hull, '#c8407e');
    poly(hull.map(([x, y, z]) => [cx + (x - cx) * 0.82, y + (y < y0 + 1 ? 3 : 0), z]), '#3a2c38');
    // Containers in rows, two stacks across.
    const boxes = ['#7a3a2a', '#2a5a7a', '#6a6a2a', '#7a5a2a', '#3a6a4a', '#6a3a5a'];
    let k = 0;
    for (let y = y0 + 12; y < y1 - 18; y += 5) {
      for (const x of [cx - hb * 0.7, cx + 0.5]) {
        const col = boxes[(k++ * 7) % boxes.length], z = deck + 3 + (k % 3 === 0 ? 2 : 0);
        const [sx, sy] = S(x, y, z), [, fy] = S(x, y + 4, deck);
        Px.rect(ctx, sx, sy, Math.round(hb * 0.7), Math.round(4 * VIEW_Y), U.shade(col, 0.1));
        Px.rect(ctx, sx, sy + Math.round(4 * VIEW_Y), Math.round(hb * 0.7), Math.max(1, fy - sy - Math.round(4 * VIEW_Y)), col);
      }
    }
    // The bridge: a white block with lit windows, the funnel behind it.
    const by0 = y1 - 14, by1 = y1 - 3, top = deck + 15;
    const [bx, bt] = S(cx - hb + 2, by0, top), [, bf] = S(cx, by1, top), [, bb] = S(cx, by1, deck);
    Px.rect(ctx, bx, bt, beam - 4, bf - bt, '#c8ccd8');
    Px.rect(ctx, bx, bf, beam - 4, bb - bf, '#9a9eb0');
    for (let y = bf + 2; y < bb - 1; y += 3) {
      for (let x = bx + 1; x < bx + beam - 5; x += 2) Px.rect(ctx, x, y, 1, 1, (x + y) % 5 ? '#ffd890' : '#40445a');
    }
    const [ux, uy] = S(cx - 2, by0 + 3, top + 7);
    Px.rect(ctx, ux, uy, 4, 6, '#a02a2a');
    Px.rect(ctx, ux, uy, 4, 1, '#1a1a1a');
    // Riding lights: green to starboard at the bow, a white masthead.
    const [gx, gy] = S(cx + hb - 1, y0 + 12, deck + 1), [mx, my] = S(cx, y0 + 6, deck + 6);
    Px.rect(ctx, gx, gy, 1, 1, '#40ff60');
    Px.rect(ctx, mx, my, 1, 5, '#6a6a72');
    Px.rect(ctx, mx, my - 1, 1, 1, '#ffffff');
  },

  // Each frame in the city: headlights on the road ahead of every car.
  headlights(ctx, race, hit, draw) {
    const t = race.track;
    for (const car of race.cars) {
      // In the air, the beams go up with it, fainter the higher it flies.
      const g = t.heightAt(car.x, car.y), ca = Math.cos(car.a), sa = Math.sin(car.a);
      const fade = U.clamp(1 - (car.z - g) / 40, 0.4, 1), z = Math.max(g, car.z);
      const pts = [[6, 0], [36, -13], [40, 0], [36, 13]].map(([f, l]) =>
        toScreen(car.x + ca * f - sa * l, car.y + sa * f + ca * l, z));
      if (!draw) {
        const xs = pts.map(p => p[0]), ys = pts.map(p => p[1]);
        const x0 = Math.floor(Math.min(...xs)), y0 = Math.floor(Math.min(...ys));
        this.over(hit, x0, y0, Math.ceil(Math.max(...xs)) - x0 + 1, Math.ceil(Math.max(...ys)) - y0 + 1);
        continue;
      }
      ctx.globalCompositeOperation = 'lighter';
      const grad = ctx.createLinearGradient(pts[0][0], pts[0][1], pts[2][0], pts[2][1]);
      grad.addColorStop(0, `rgba(150,134,90,${0.5 * fade})`);
      grad.addColorStop(1, 'rgba(150,134,90,0)');
      ctx.fillStyle = grad;
      ctx.beginPath();
      pts.forEach(([x, y], k) => (k ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
      ctx.closePath();
      ctx.fill();
      ctx.globalCompositeOperation = 'source-over';
    }
  },

  // The drawbridge's warning lights, flashing in turn.
  flashers(ctx, time) {
    const on = Math.floor(time * 2.5) % 2;
    this.warnings.forEach((w, k) => {
      if ((k >> 1) % 2 !== on) return;
      ctx.globalAlpha = 0.35;
      Px.ellipse(ctx, w.x, w.y, 3, 2, '#ff3020');
      ctx.globalAlpha = 1;
      Px.rect(ctx, w.x - 1, w.y, 2, 1, '#ff4030');
    });
  },

  // How deep into the wood x is, 1 in it to 0 out on the plains, easing
  // across `woods.blend` units either side of its edge.
  woodAt(track, x) {
    const wd = track.def.woods, t = U.clamp(0.5 - (x - wd.x) / (2 * wd.blend), 0, 1);
    return t * t * (3 - 2 * t);
  },

  // How far (x, y) is from the river.
  riverAt(track, x, y) {
    const river = track.def.river;
    let best = Infinity;
    for (let k = 1; k < river.length; k++) {
      const [ax, ay] = river[k - 1], [bx, by] = river[k];
      const dx = bx - ax, dy = by - ay;
      const t = U.clamp(((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy), 0, 1);
      best = Math.min(best, Math.hypot(x - ax - dx * t, y - ay - dy * t));
    }
    return best;
  },

  // How far into a lake (x, y) is: above 1 is water, 0.8..1 the reedy edge.
  lakeAt(track, x, y) {
    let best = 0;
    for (const l of track.def.lakes || []) {
      const dx = (x - l.at[0]) / l.rx, dy = (y - l.at[1]) / l.ry;
      // `wobble` bends the oval into bays and points.
      const a = Math.atan2(dy, dx), w = l.wobble || 0;
      const e = 1 - Math.hypot(dx, dy) / (1 + w * (0.6 * Math.sin(2 * a + 1.3) + 0.4 * Math.sin(3 * a + 4.1)));
      // Ragged shores.
      const k = e * 6 + 0.3 * (hash(Math.floor(y) * WORLD_W + Math.floor(x), track.def.seed, 5) - 0.5) + 1;
      best = Math.max(best, k);
    }
    return best;
  },

  // A wooden pier out from the shore at `at`, `len` units north into the
  // lake, with a rowing boat tied up beside its end.
  pier(ctx, track, { at: [x0, y0], len }) {
    const z = track.heightAt(x0, y0) + 1;
    const [sx, top] = toScreen(x0 - 3, y0 - len, z), bottom = toScreen(x0, y0, z)[1];
    const X = Math.round(sx), T = Math.round(top), B = Math.round(bottom);
    ctx.fillStyle = '#3a2814';                              // posts and shadow
    ctx.fillRect(X, T, 7, B - T + 2);
    for (let y = T; y < B; y++) {                           // planks
      ctx.fillStyle = (y - T) % 2 ? '#8a6438' : '#b08452';
      ctx.fillRect(X, y, 6, 1);
    }
    // The boat, bow to the east, along the pier's west side.
    const [bx, by] = toScreen(x0 - 17, y0 - len + 4, z - 1.5);
    const P = Math.round(bx), Q = Math.round(by);
    ctx.fillStyle = '#2a1c10';                              // hull and shadow
    ctx.fillRect(P + 1, Q, 11, 6);
    ctx.fillRect(P, Q + 1, 14, 4);
    ctx.fillRect(P + 13, Q + 2, 2, 2);
    ctx.fillStyle = '#8a3a22';                              // red sides
    ctx.fillRect(P + 1, Q + 1, 11, 4);
    ctx.fillRect(P + 12, Q + 2, 2, 2);
    ctx.fillStyle = '#a07040';                              // inside
    ctx.fillRect(P + 2, Q + 2, 9, 2);
    ctx.fillStyle = '#e0d4b8';                              // seats
    ctx.fillRect(P + 4, Q + 2, 1, 2);
    ctx.fillRect(P + 8, Q + 2, 1, 2);
  },

  // Round the field: small wooden posts with a rope and coloured bunting,
  // or a white picket fence on the stretches the layout names. Painted on
  // top of the ground, one side of the road at a time.
  // One cell among the islands: [r, g, b, grain, light]. The sea by depth
  // (the course deeper, shallows by the land, foam on the beaches and a
  // little against the rock, a sandbar showing through), the beaches, the
  // limestone along the shore and the dry ground and maquis on top.
  coastGround(track, c, x, y, n, light, barTop) {
    const isle = track.isle[c], sh = track.shore[c], seed = track.def.seed;
    if (!isle) {
      const k = U.clamp((track.dist[c] - track.w + 1.5) / 3, 0, 1);
      let col = COAST.deep.map((v, j) => U.lerp(v, COAST.sea[j], k));
      if (sh < 12) {
        const beach = this.isleNear(track, x, y, 1, 7), to = beach ? COAST.shoal : COAST.shallow, f = sh / 12;
        col = col.map((v, j) => U.lerp(to[j], v, f * f));
        if (sh < 1.6 && (beach || hash(c, seed + 87, 2) > 0.55)) col = COAST.foam;
      }
      const i = track.near[c];
      if (i >= 0 && track.bar[i]) {
        const t = U.clamp(track.height[c] / barTop, 0, 1);
        col = col.map((v, j) => U.lerp(v, t > 0.82 ? COAST.wetSand[j] : COAST.shoal[j], t > 0.82 ? 0.85 : t * 0.9));
      }
      if ((x + ((y * 7) % 13)) % 11 < 2 && y % 3 === 0) light += 0.16;
      return [...col, 0.025, light];
    }
    if (isle === 1) {
      if (sh < 1.5) return [...COAST.wetSand, 0.05, light];
      return [...(n > 0.4 ? COAST.pebble : COAST.sand), 0.06, light];
    }
    // A sandy footpath, its edges ragged and dotted with stones.
    const fp = this.footpath[c] - 1.6 - 0.8 * hash(c, seed + 91, 3);
    if (fp < 0) return [...(hash(c, seed + 93, 1) > 0.9 ? COAST.pebble : COAST.path), 0.08, light];
    // (A cell over a drop to the south is the top of a cliff: its colour
    // paints the face below it.)
    const drop = y + 2 < WORLD_H ? track.height[c] - track.height[c + 2 * WORLD_W] : 0;
    if (drop > 2 || sh < 3.2 + 2.2 * hash(c, seed + 81, 3) || hash(c, seed + 5, 14) > 0.72) {
      return [...(n < -0.3 ? COAST.rockShade : COAST.rock), 0.07, light];
    }
    if (hash(c, seed + 9, 6) > 0.58) return [...MAQUIS.map(U.rgb)[Math.floor((n + 0.5) * 2.99)], 0.08, light];
    return [...(hash(c, seed + 13, 4) > 0.5 ? COAST.ground : COAST.grass), 0.1, light];
  },

  // The distance from each cell to the nearest footpath (99 far away), the
  // paths swaying a little.
  pathDistance(track) {
    const W = WORLD_W, H = WORLD_H, out = new Float32Array(W * H).fill(99);
    for (const path of track.def.paths || []) {
      for (let k = 0; k + 1 < path.length; k++) {
        const [ax, ay] = path[k], [bx, by] = path[k + 1], dx = bx - ax, dy = by - ay, L = dx * dx + dy * dy;
        for (let y = Math.max(0, Math.floor(Math.min(ay, by)) - 6); y <= Math.min(H - 1, Math.max(ay, by) + 6); y++) {
          for (let x = Math.max(0, Math.floor(Math.min(ax, bx)) - 6); x <= Math.min(W - 1, Math.max(ax, bx) + 6); x++) {
            const t = U.clamp(((x + 0.5 - ax) * dx + (y + 0.5 - ay) * dy) / L, 0, 1);
            const px = ax + dx * t, py = ay + dy * t;
            const d = Math.hypot(x + 0.5 - px, y + 0.5 - py + Math.sin(px * 0.21) * 1.2);
            const c = y * W + x;
            if (d < out[c]) out[c] = d;
          }
        }
      }
    }
    return out;
  },

  // Is land of a kind (1 sand, 2 rock) within r of (x, y)?
  isleNear(track, x, y, kind, r) {
    for (let a = 0; a < 8; a++) {
      for (const d of [r / 2, r]) {
        const X = Math.floor(x + Math.cos(a * Math.PI / 4) * d), Y = Math.floor(y + Math.sin(a * Math.PI / 4) * d);
        if (X >= 0 && Y >= 0 && X < WORLD_W && Y < WORLD_H && track.isle[Y * WORLD_W + X] === kind) return true;
      }
    }
    return false;
  },

  // The islands: pines and maquis on the rock, a chapel, boats at anchor (baked
  // into the ground: the flag man stands on the first), umbrellas and towels
  // on the beaches, and people watching from the sand near the course.
  coastScenery(ctx, track, rnd) {
    const isle = (x, y) => track.isle[Math.floor(y) * WORLD_W + Math.floor(x)];
    const sh = (x, y) => track.shore[Math.floor(y) * WORLD_W + Math.floor(x)];
    for (const [k, m] of (track.def.moored || []).entries()) {
      const sp = Sprites.vehicleAt('boat', MOORED_PAINTS[k % MOORED_PAINTS.length], m.a);
      const [sx, sy] = toScreen(m.at[0], m.at[1], track.heightAt(m.at[0], m.at[1]));
      ctx.globalAlpha = 0.3;
      Px.ellipse(ctx, sx, sy + 1, 9, 4, '#0a2a4a');
      ctx.globalAlpha = 1;
      ctx.drawImage(sp.img, Math.round(sx - sp.ox), Math.round(sy - sp.oy));
    }
    // The chapel, then the trees round it, off the footpaths.
    if (track.def.chapel) {
      const [x, y] = track.def.chapel;
      this.trees.push({ x, y, r: 9, z: track.heightAt(x, y), ...Sprites.chapel() });
    }
    const path = (x, y) => this.footpath[Math.floor(y) * WORLD_W + Math.floor(x)];
    this.plant(track, rnd, { tries: 1400, min: 3, spread: 4, max: 7, spacing: 1.6,
      where: (x, y) => isle(x, y) === 2 && sh(x, y) > 4 && path(x, y) > 5,
      kind: rnd => rnd() < 0.5 ? 'pine' : 'maquis' });
    // Beach spots: sand, out of the wet, a little back from the course.
    const spot = (x, y, near) => x > 2 && y > 2 && x < WORLD_W - 2 && y < WORLD_H - 2 && isle(x, y) === 1 && sh(x, y) > 1.8
      && track.dist[Math.floor(y) * WORLD_W + Math.floor(x)] > track.w + 6
      && track.dist[Math.floor(y) * WORLD_W + Math.floor(x)] < track.w + near;
    for (let tries = 0, n = 0; tries < 600 && n < 9; tries++) {
      const x = rnd() * WORLD_W, y = rnd() * WORLD_H;
      if (!spot(x, y, 60) || this.trees.some(t => Math.hypot(t.x - x, t.y - y) < t.r + 6)) continue;
      const sp = Sprites.parasol(rnd);
      // A towel beside it.
      const [tx, ty] = toScreen(x + 3, y + 2, track.heightAt(x + 3, y + 2)).map(Math.round);
      Px.rect(ctx, tx, ty, 4, 2, rnd.pick(SWIMWEAR));
      this.trees.push({ x, y, r: 3, z: track.heightAt(x, y), ...sp });
      n++;
    }
    // The crowd, in groups, never behind a tree or an umbrella (they are
    // drawn each frame, sorted with the boats).
    const hidden = (sx, sy) => this.trees.some(t => {
      const [tx, ty] = toScreen(t.x, t.y, t.z), x0 = tx - t.ox, y0 = ty - t.oy;
      return sx + 3 > x0 && sx - 2 < x0 + t.img.width && sy + 1 > y0 && sy - 8 < y0 + t.img.height;
    });
    // Where they stand: sand near the course.
    const sand = [];
    for (let y = 3; y < WORLD_H - 3; y += 2) for (let x = 3; x < WORLD_W - 3; x += 2) if (spot(x, y, 30)) sand.push([x, y]);
    this.crowd = [];
    for (let tries = 0; tries < 400 && sand.length && this.crowd.length < 90; tries++) {
      const [x, y] = rnd.pick(sand);
      const group = 2 + Math.floor(rnd() * 5);
      for (let g = 0; g < group; g++) {
        const px = x + (rnd() - 0.5) * 10, py = y + (rnd() - 0.5) * 5;
        if (!spot(px, py, 30) || this.crowd.some(p => Math.hypot(p.wx - px, (p.wy - py) * 1.5) < 3.5)) continue;
        const [sx, sy] = toScreen(px, py, track.heightAt(px, py)).map(Math.round);
        if (hidden(sx, sy)) continue;
        this.crowd.push({ x: sx, y: sy, wx: px, wy: py, shirt: rnd.pick(SWIMWEAR), skin: rnd.pick(SKINS),
          phase: rnd() * Math.PI * 2, speed: 7 + rnd() * 5, hat: false, bare: rnd() < 0.4 });
      }
    }
  },

  // The edge's posts, rope and bunting (or a picket fence); buoys: the posts
  // float on buoys (Banana Split).
  paintEdges(ctx, track, only, buoys) {
    const fenced = (track.def.fences || []).map(f => {
      const c = track.nearestSample(f.at[0], f.at[1]) * STEP;
      return [c - f.len / 2, c + f.len / 2];
    });
    const isFence = s => fenced.some(([a, b]) => U.mod(s - a, track.length) <= b - a);
    const off = track.w + 2.5;
    for (const side of [-1, 1]) {
      let prev = null, flag = 0;
      for (let i = 0; i < track.n; i++) {
        const s = i * STEP;
        const [x, y] = track.pointAt(s, side * off);
        // Skip the inside of tight bends, where the offset folds back on itself.
        const c = Math.floor(y) * WORLD_W + Math.floor(x);
        const near = track.near[c] ?? -1;
        if (x < 0 || y < 0 || x >= WORLD_W || y >= WORLD_H || near < 0
          || Math.abs(wrapAngle((near - i) / track.n * Math.PI * 2)) > 0.08 || track.dist[c] < track.w + 1
          || (only && !only(c))) {
          prev = null;
          continue;
        }
        const [sx, sy] = toScreen(x, y, track.heightAt(x, y));
        if (isFence(s)) {
          if (i % 2) continue;
          Px.rect(ctx, sx, sy - 4, 1, 4, '#f4f4ee');
          Px.rect(ctx, sx, sy - 5, 1, 1, '#d8d8d0');
          if (prev && prev.fence) {
            this.line(ctx, prev.x, prev.y - 3, sx, sy - 3, '#e8e8e0');
            this.line(ctx, prev.x, prev.y - 1, sx, sy - 1, '#d0d0c8');
          }
          prev = { x: sx, y: sy, fence: true };
        } else {
          if (i % 7) continue;
          if (buoys) {
            const col = (i / 7) % 2 ? '#f05028' : '#f8d030';
            Px.rect(ctx, sx - 1, sy - 1, 3, 2, col);
            Px.rect(ctx, sx - 1, sy, 3, 1, U.shade(col, -0.3));
            Px.rect(ctx, sx, sy - 5, 1, 4, '#e0e0d8');
          } else Px.rect(ctx, sx, sy - 5, 1, 5, '#6a4a2a');
          if (prev && !prev.fence) {
            this.line(ctx, prev.x, prev.y - 5, sx, sy - 5, '#3a3028');
            // Three little flags hang from each span (with winter's lights on,
            // a bulb between each two).
            for (let k = 1; k <= 3; k++) {
              const fx = Math.round(U.lerp(prev.x, sx, k / 4)), fy = Math.round(U.lerp(prev.y - 5, sy - 5, k / 4)) + 1;
              ctx.fillStyle = FLAGS[flag++ % FLAGS.length];
              ctx.fillRect(fx - 1, fy, 3, 1);
              ctx.fillRect(fx, fy + 1, 1, 1);
              if (this.winter.lights) {
                const bx = Math.round(U.lerp(prev.x, sx, (k - 0.5) / 4)), by = Math.round(U.lerp(prev.y - 5, sy - 5, (k - 0.5) / 4));
                const n = this.bulbs.length;
                this.bulbs.push({ x: bx, y: by, col: BULBS[n % BULBS.length], ph: hash(n, 71, 1) * 6.283, sp: 1.6 + hash(n, 73, 1) * 2.4 });
              }
            }
          }
          prev = { x: sx, y: sy, fence: false };
        }
      }
    }
  },

  line(ctx, x0, y0, x1, y1, color) {
    ctx.fillStyle = color;
    const n = Math.max(Math.abs(x1 - x0), Math.abs(y1 - y0), 1);
    for (let k = 0; k <= n; k++) ctx.fillRect(Math.round(U.lerp(x0, x1, k / n)), Math.round(U.lerp(y0, y1, k / n)), 1, 1);
  },

  // Small flocks of sheep in the fields, wandering and grazing.
  flock(track, rnd) {
    const ok = (x, y) => x > 4 && y > 4 && x < WORLD_W - 4 && y < WORLD_H - 4
      && track.dist[Math.floor(y) * WORLD_W + Math.floor(x)] > track.w + BERM + 4
      && this.lakeAt(track, x, y) < 0.6;
    let flocks = 0;
    for (let tries = 0; tries < 300 && flocks < 4; tries++) {
      const cx = rnd() * WORLD_W, cy = rnd() * WORLD_H;
      if (!ok(cx, cy) || track.dist[Math.floor(cy) * WORLD_W + Math.floor(cx)] < track.w + BERM + 16) continue;
      flocks++;
      const n = 3 + Math.floor(rnd() * 4);
      for (let i = 0; i < n; i++) {
        const x = cx + (rnd() - 0.5) * 20, y = cy + (rnd() - 0.5) * 14;
        if (!ok(x, y)) continue;
        this.sheep.push({ x, y, home: [cx, cy], face: rnd() < 0.5 ? -1 : 1, walk: 0, t: rnd() * 4, ok });
      }
    }
  },

  // Penguins on the ice, a colony round each of the layout's `penguins`
  // spots: they waddle about and stand around like the sheep graze.
  colonies(track, rnd) {
    const ok = (x, y) => x > 4 && y > 4 && x < WORLD_W - 4 && y < WORLD_H - 4
      && track.frozen[Math.floor(y) * WORLD_W + Math.floor(x)]
      && track.dist[Math.floor(y) * WORLD_W + Math.floor(x)] > track.w + BERM + 3
      && this.lakeAt(track, x, y) < 0.65;
    for (const [cx, cy] of track.def.penguins) {
      const n = 4 + Math.floor(rnd() * 4);
      for (let i = 0; i < n; i++) {
        const x = cx + (rnd() - 0.5) * 18, y = cy + (rnd() - 0.5) * 12;
        if (!ok(x, y)) continue;
        this.sheep.push({ x, y, home: [cx, cy], face: rnd() < 0.5 ? -1 : 1, walk: 0, t: rnd() * 4, ok, penguin: true, speed: 3 });
      }
    }
  },

  updateSheep(track, dt) {
    for (const sh of this.sheep) {
      sh.t -= dt;
      if (sh.t <= 0) {
        // Graze a while, or amble a few steps (back toward the flock if far).
        if (sh.walk) { sh.walk = 0; sh.t = 2 + Math.random() * 5; continue; }
        const [hx, hy] = sh.home;
        const a = Math.hypot(sh.x - hx, sh.y - hy) > 12 ? Math.atan2(hy - sh.y, hx - sh.x) : Math.random() * Math.PI * 2;
        sh.dx = Math.cos(a); sh.dy = Math.sin(a) * 0.7;
        sh.face = sh.dx < 0 ? -1 : 1;
        sh.walk = 1; sh.t = 0.6 + Math.random() * 1.4;
      }
      if (sh.walk) {
        const v = sh.speed || 5, x = sh.x + sh.dx * v * dt, y = sh.y + sh.dy * v * dt;
        if (sh.ok(x, y)) { sh.x = x; sh.y = y; } else sh.t = 0;
      }
    }
  },

  drawSheep(ctx, sh, track) {
    if (sh.penguin) return this.drawPenguin(ctx, sh, track);
    const [sx, sy] = toScreen(sh.x, sh.y, track.heightAt(sh.x, sh.y));
    const x = Math.round(sx), y = Math.round(sy), f = sh.face;
    const step = sh.walk && Math.floor(sh.t * 8) % 2;
    ctx.globalAlpha = 0.35;
    Px.ellipse(ctx, x, y, 4, 1, '#000000');                     // shadow
    ctx.globalAlpha = 1;
    Px.rect(ctx, x - 3, y - 2, 1, 2 + step, '#1c1c1a');         // legs
    Px.rect(ctx, x - 1, y - 2, 1, 2 - step, '#1c1c1a');
    Px.rect(ctx, x + 1, y - 2, 1, 2 + step, '#1c1c1a');
    Px.rect(ctx, x + 3, y - 2, 1, 2 - step, '#1c1c1a');
    Px.ellipse(ctx, x, y - 5, 5, 3, '#3a3a36');                 // fleece, outlined
    Px.ellipse(ctx, x, y - 5, 4, 2, '#e8e6dc');
    Px.rect(ctx, x - 3, y - 7, 5, 1, '#ffffff');                // lit top
    Px.rect(ctx, x - 2, y - 6, 2, 1, '#ffffff');
    const hx = x + f * 5 - (f < 0 ? 2 : 0), hy = sh.walk ? y - 8 : y - 4;   // head down to graze
    Px.rect(ctx, hx - 1, hy - 1, 4, 4, '#3a3a36');
    Px.rect(ctx, hx, hy, 2, 3, '#26241f');
    Px.rect(ctx, hx + (f < 0 ? -1 : 2), hy, 1, 1, '#26241f');   // ear
  },

  // A penguin from the side: black back and head, white front, orange beak
  // and feet; it rocks from foot to foot as it waddles.
  drawPenguin(ctx, sh, track) {
    const [sx, sy] = toScreen(sh.x, sh.y, track.heightAt(sh.x, sh.y));
    const f = sh.face, step = sh.walk ? Math.floor(sh.t * 6) % 2 : 0;
    const x = Math.round(sx), y = Math.round(sy), bx = x + step;
    ctx.globalAlpha = 0.3;
    Px.ellipse(ctx, x, y, 3, 1, '#000000');                     // shadow
    ctx.globalAlpha = 1;
    Px.rect(ctx, x - 2, y - 1, 2, 1, '#f09a20');                // feet
    Px.rect(ctx, x + 1, y - 1, 2, 1, '#f09a20');
    Px.rect(ctx, bx - 2, y - 7, 4, 6, '#16181e');               // body
    Px.rect(ctx, bx - 1, y - 9, 3, 2, '#16181e');               // head
    Px.rect(ctx, f > 0 ? bx : bx - 2, y - 6, 2, 5, '#f4f4f0');  // white front
    Px.rect(ctx, f > 0 ? bx + 2 : bx - 2, y - 8, 1, 1, '#f09a20');   // beak
    Px.rect(ctx, f > 0 ? bx + 1 : bx - 1, y - 9, 1, 1, '#ffffff');   // eye
  },

  // Soft banks of mist, drawn once and drifted across the screen.
  fogLayer(rnd) {
    const [cv, ctx] = U.canvas(SCREEN_W, SCREEN_H);
    for (let i = 0; i < 26; i++) {
      const x = rnd() * SCREEN_W, y = VIEW_TOP + rnd() * (SCREEN_H - VIEW_TOP), r = 30 + rnd() * 60;
      // Drawn three times across, so the layer tiles without a seam.
      for (const dx of [-SCREEN_W, 0, SCREEN_W]) {
        const g = ctx.createRadialGradient(x + dx, y, 0, x + dx, y, r);
        g.addColorStop(0, 'rgba(220,228,232,0.32)');
        g.addColorStop(1, 'rgba(220,228,232,0)');
        ctx.fillStyle = g;
        ctx.fillRect(x + dx - r, y - r, r * 2, r * 2);
      }
    }
    return cv;
  },

  // The mist drifting through.
  mist(ctx, time) {
    const off = U.mod(time * 7, SCREEN_W);
    ctx.globalAlpha = 0.85 + 0.15 * Math.sin(time * 0.2);
    ctx.drawImage(this.fog, Math.round(off), 0);
    ctx.drawImage(this.fog, Math.round(off - SCREEN_W), 0);
    ctx.globalAlpha = 1;
  },

  // Rain slanting down under a grey cast.
  weather(ctx, time) {
    ctx.fillStyle = 'rgba(120,130,140,0.12)';
    ctx.fillRect(0, VIEW_TOP, SCREEN_W, SCREEN_H - VIEW_TOP);
    ctx.globalAlpha = 0.5;
    ctx.fillStyle = '#d4dce8';
    for (let i = 0; i < 140; i++) {
      const a = (i * 0.6180339) % 1, b = (i * 0.7548776) % 1, speed = 260 + b * 120;
      const y = U.mod(a * SCREEN_H + time * speed, SCREEN_H - VIEW_TOP) + VIEW_TOP;
      const x = U.mod(b * SCREEN_W - time * speed * 0.25, SCREEN_W);
      ctx.fillRect(Math.round(x), Math.round(y), 1, 1);
      ctx.fillRect(Math.round(x - 1), Math.round(y + 2), 1, 2);
    }
    ctx.globalAlpha = 1;
  },

  // Where the dust devils spin up: the outside of each corner (the sharpest
  // point of the bend, one per bend). Scenery only; nothing touches the cars.
  dustDevils(track) {
    const n = track.n, W = 12, devils = [];
    let last = -Infinity;
    for (let i = 0; i < n; i++) {
      let peak = track.curv[i] > 0.02;
      for (let j = -W; j <= W && peak; j++) if (track.curv[U.mod(i + j, n)] > track.curv[i]) peak = false;
      if (!peak || i - last < 30) continue;
      last = i;
      const a = U.mod(i + 4, n), b = U.mod(i - 4, n);
      const turn = track.tx[b] * track.ty[a] - track.ty[b] * track.tx[a];
      const out = turn > 0 ? -1 : 1;   // the normal (-ty, tx) points inside a left turn
      devils.push({
        x: track.xs[i] - track.ty[i] * out * track.w * 0.5,
        y: track.ys[i] + track.tx[i] * out * track.w * 0.5,
        tx: track.tx[i], ty: track.ty[i],
        period: 7 + (devils.length * 2.3) % 5, off: (devils.length * 0.618) % 1,
      });
    }
    return devils;
  },

  // Dust devils: a column of grit spinning up, drifting through the corner
  // and dying away, and a few motes blown across the floor.
  dust(ctx, time) {
    for (const d of this.devils) {
      const p = U.mod(time / d.period + d.off, 1);
      if (p > 0.7) continue;
      const life = p / 0.7, strength = Math.sin(Math.PI * life);
      const drift = (life - 0.5) * 36;
      const cx = d.x + d.tx * drift + Math.sin(time * 1.7 + d.off * 9) * 3;
      const cy = d.y + d.ty * drift + Math.cos(time * 1.3 + d.off * 7) * 3;
      // A haze where it lifts off the ground.
      const [gx, gy] = toScreen(cx, cy, 0);
      ctx.globalAlpha = 0.3 * strength;
      ctx.fillStyle = DUST[3];
      ctx.beginPath();
      ctx.ellipse(gx, gy, 15, 15 * VIEW_Y, 0, 0, Math.PI * 2);
      ctx.fill();
      for (let k = 0; k < 110; k++) {
        const h = k / 110, r = 2 + h * 13 * (0.6 + 0.4 * strength);
        const a = time * (7 - h * 3) + k * 2.39996;
        const [sx, sy] = toScreen(cx + Math.cos(a) * r, cy + Math.sin(a) * r, h * 44 * strength);
        ctx.globalAlpha = strength * (1 - h * 0.6) * 0.85;
        ctx.fillStyle = DUST[k % 4];
        const size = h > 0.5 ? 2 : 1;
        ctx.fillRect(Math.round(sx), Math.round(sy), size, size);
      }
    }
    // Grit on the wind.
    for (let i = 0; i < 80; i++) {
      ctx.fillStyle = DUST[i % 2 ? 2 : 1];
      const a = (i * 0.6180339) % 1, b = (i * 0.7548776) % 1, speed = 40 + b * 40;
      const x = U.mod(a * SCREEN_W + time * speed, SCREEN_W);
      const y = STANDS.BOTTOM + U.mod(b * (SCREEN_H - STANDS.BOTTOM) + Math.sin(time * 2 + i) * 6, SCREEN_H - STANDS.BOTTOM);
      ctx.globalAlpha = 0.55 + 0.3 * Math.sin(time * 3 + i * 1.7);
      ctx.fillRect(Math.round(x), Math.round(y), 1, 1);
    }
    ctx.globalAlpha = 1;
  },

  // The crowd bobs up and down; more of them, and higher, when something
  // happens: the start, a truck in the air, the finish.
  drawCrowd(ctx, race) {
    if (race.track.def.setting === 'coast') return;   // (on the beaches: sorted with the boats)
    const excite = race.excitement();
    for (const p of this.crowd) this.drawPerson(ctx, p, race.time, excite);
  },

  // One of the crowd: a shirt (on a beach, swimwear: bare, legs showing),
  // a head, arms in the air when excited.
  drawPerson(ctx, p, t, excite) {
    const up = Math.sin(t * p.speed + p.phase) > 1 - 2 * excite * 0.6;
    const y = p.y - (up ? 1 : 0);
    if (p.bare) {
      Px.rect(ctx, p.x, y - 2, 2, 2, p.skin);
      Px.rect(ctx, p.x, y - 3, 2, 1, p.shirt);
      Px.rect(ctx, p.x, y - 4, 2, 1, p.skin);
    } else {
      Px.rect(ctx, p.x, y - 3, 2, 3, p.shirt);
    }
    Px.rect(ctx, p.x, y - 5, 2, 2, p.skin);
    if (p.hat) {
      Px.rect(ctx, p.x, y - 6, 2, 1, '#d42020');
      Px.rect(ctx, p.x + 1, y - 7, 1, 1, '#ffffff');
    }
    if (up && excite > 0.5) Px.rect(ctx, p.x + (p.phase > 3 ? 2 : -1), y - 7, 1, 3, p.skin);
  },

  // The flag man: green to start, white for the leader's last lap,
  // chequered at the finish; otherwise he stands with the flag down.
  drawFlagman(ctx, race) {
    const [wx, wy, lift = 0] = race.track.def.flagman;   // lift: standing on something (a boat)
    const [sx, sy] = toScreen(wx, wy, race.track.heightAt(wx, wy) + lift);
    const leader = race.standings()[0];
    let flag = 'green', wave = false;
    if (leader.finished) { flag = 'check'; wave = true; }
    else if (leader.lap === race.laps - 1) { flag = 'white'; wave = true; }
    else if (race.time >= 0 && race.time < 2.5) wave = true;
    const raised = wave || race.time < 0;

    ctx.globalAlpha = 0.4;
    Px.ellipse(ctx, sx, sy, 4, 1, '#000000');
    ctx.globalAlpha = 1;
    Px.rect(ctx, sx - 2, sy - 6, 2, 6, '#202838');      // legs
    Px.rect(ctx, sx + 1, sy - 6, 2, 6, '#202838');
    Px.rect(ctx, sx - 2, sy - 12, 5, 6, '#f0f0f0');     // striped shirt
    Px.rect(ctx, sx - 1, sy - 12, 1, 6, '#202020');
    Px.rect(ctx, sx + 1, sy - 12, 1, 6, '#202020');
    Px.rect(ctx, sx - 1, sy - 15, 3, 3, '#f0c8a0');     // head
    Px.rect(ctx, sx - 1, sy - 16, 3, 1, '#202020');     // cap
    Px.rect(ctx, sx + 2, sy - 16, 2, 1, '#202020');     // peak

    const swing = wave ? Math.floor(race.time * 7) % 2 : 0;
    const px = sx + 3;
    let fx, fy;
    if (raised) {
      Px.rect(ctx, px, sy - 24, 1, 13, '#c0c0c0');      // pole held up
      fx = swing ? px + 1 : px - 9;
      fy = sy - 24;
    } else {
      Px.rect(ctx, px, sy - 10, 1, 8, '#c0c0c0');       // pole held down
      fx = px + 1;
      fy = sy - 9;
    }
    const fw = 9, fh = raised ? 6 : 4;
    if (flag === 'check') {
      for (let y = 0; y < fh; y++) {
        for (let x = 0; x < fw; x++) Px.rect(ctx, fx + x, fy + y, 1, 1, (x >> 1) + (y >> 1) & 1 ? '#202020' : '#f0f0f0');
      }
    } else {
      Px.rect(ctx, fx, fy, fw, fh, flag === 'white' ? '#f8f8f8' : '#30c030');
    }
  },

  world(ctx, race) {
    if (this.trackFor !== race.track || this.winterChanged(race)) this.paintTrack(race.track);
    const t = race.track;
    // Where things move this frame, and the trees over them.
    const hit = new Map();   // tree -> the rectangles it is drawn again in
    hit.rects = [];          // all of them
    const [fx, fy, lift = 0] = t.def.flagman;
    const [fsx, fsy] = toScreen(fx, fy, t.heightAt(fx, fy) + lift);
    this.over(hit, Math.round(fsx) - 12, Math.round(fsy) - 27, 28, 31);
    const city = t.def.setting === 'city';
    if (city) this.headlights(ctx, race, hit, false);
    const shadows = race.cars.map(car => {
      const g = t.heightAt(car.x, car.y);
      const up = U.clamp((car.z - g) / 30, 0, 0.6);
      const [sx, sy] = toScreen(car.x, car.y, g);
      const rx = Math.round(8 * (1 - up * 0.5)), ry = Math.round(5 * (1 - up * 0.5));
      this.over(hit, Math.round(sx) - rx - 1, Math.round(sy) + 1 - ry - 1, rx * 2 + 3, ry * 2 + 3);
      return { sx, sy, rx, ry, up };
    });
    const things = [];
    for (const car of race.cars) {
      things.push({ y: car.y, car });
      const [sx, sy] = toScreen(car.x, car.y, car.z);
      const img = Sprites.truck(car.paint, car.a);
      this.over(hit, Math.round(sx - TRUCK_ORIGIN[0]), Math.round(sy - TRUCK_ORIGIN[1]), img.width, img.height);
    }
    // The Time Attack ghost: the player's car in white, half-seen (drawn, never raced).
    const ghost = race.ghost, me = race.human;
    if (ghost && me) {
      things.push({ y: ghost.y, ghost });
      const [sx, sy] = toScreen(ghost.x, ghost.y, ghost.z);
      const img = Sprites.ghost(t.def.vehicle, ghost.a);
      this.over(hit, Math.round(sx - TRUCK_ORIGIN[0]), Math.round(sy - TRUCK_ORIGIN[1]), img.width, img.height);
    }
    for (const p of race.particles) {
      things.push({ y: p.y, p });
      const [sx, sy] = toScreen(p.x, p.y, p.z);
      this.over(hit, Math.round(sx), Math.round(sy), 4, 4);
    }
    if (this.sheep.length) {
      this.updateSheep(t, U.clamp(race.time - (this.sheepTime ?? race.time), 0, 0.1));
      this.sheepTime = race.time;
      for (const sh of this.sheep) {
        things.push({ y: sh.y, sh });
        const [sx, sy] = toScreen(sh.x, sh.y, t.heightAt(sh.x, sh.y));
        this.over(hit, Math.round(sx) - 9, Math.round(sy) - 11, 19, 14);
      }
    }
    for (const [tree, rects] of hit) things.push({ y: tree.y, order: tree.order, tree, rects });
    if (t.def.setting === 'coast') for (const p of this.crowd) things.push({ y: p.wy, person: p });
    const excite = race.excitement();

    ctx.drawImage(this.trackCanvas, 0, 0);
    if (hit.size) {
      ctx.save();
      ctx.beginPath();
      for (let i = 0; i < hit.rects.length; i += 4) ctx.rect(hit.rects[i], hit.rects[i + 1], hit.rects[i + 2], hit.rects[i + 3]);
      ctx.clip();
      ctx.drawImage(this.groundCanvas, 0, 0);
      ctx.restore();
    }
    if (race.alone && t.def.setting === 'stadium') {
      for (let i = 0; i < 4; i++) if (STADIUM.boards[i % STADIUM.boards.length].attack) this.board(ctx, i, true);
    }
    if (this.bulbs.length) this.drawBulbs(ctx, race.time);
    this.drawCrowd(ctx, race);
    if (city) {
      this.headlights(ctx, race, hit, true);
      this.flashers(ctx, race.time);
    }
    this.drawFlagman(ctx, race);
    // Shadows on the ground, smaller and fainter the higher the truck flies.
    for (const sh of shadows) {
      ctx.globalAlpha = 0.4 * (1 - sh.up);
      Px.ellipse(ctx, sh.sx, sh.sy + 1, sh.rx, sh.ry, '#000000');
    }
    ctx.globalAlpha = 1;
    // Trees keep their baked order among themselves (the same y sorts stably).
    things.sort((a, b) => a.y - b.y || (a.tree && b.tree ? a.order - b.order : 0));
    for (const th of things) {
      if (th.sh) {
        ctx.globalAlpha = 1;
        this.drawSheep(ctx, th.sh, t);
      } else if (th.person) {
        ctx.globalAlpha = 1;
        this.drawPerson(ctx, th.person, race.time, excite);
      } else if (th.tree) {
        const tr = th.tree, r = th.rects;
        ctx.globalAlpha = 1;
        ctx.save();
        ctx.beginPath();
        for (let i = 0; i < r.length; i += 4) ctx.rect(r[i], r[i + 1], r[i + 2], r[i + 3]);
        ctx.clip();
        ctx.drawImage(tr.img, tr.sx, tr.sy);
        ctx.restore();
      } else if (th.ghost) {
        const g = th.ghost, [sx, sy] = toScreen(g.x, g.y, g.z);
        ctx.globalAlpha = GHOST.alpha;
        ctx.drawImage(Sprites.ghost(t.def.vehicle, g.a), Math.round(sx - TRUCK_ORIGIN[0]), Math.round(sy - TRUCK_ORIGIN[1]));
        // The fastest ghost's driver, faintly over it.
        if (g.name) { ctx.globalAlpha = GHOST.alpha + 0.2; this.text(ctx, g.name, Math.round(sx), Math.round(sy) - 20, 8, '#ffffff'); }
      } else if (th.car) {
        const car = th.car;
        const [sx, sy] = toScreen(car.x, car.y, car.z);
        const img = Sprites.truck(car.paint, car.a);
        ctx.globalAlpha = 1;
        ctx.drawImage(img, Math.round(sx - TRUCK_ORIGIN[0]), Math.round(sy - TRUCK_ORIGIN[1]));
      } else {
        const p = th.p;
        const [sx, sy] = toScreen(p.x, p.y, p.z);
        ctx.globalAlpha = U.clamp(1 - p.age / p.life, 0, 1) * 0.85;
        const size = p.fall ? 1 : p.flat ? 1 + Math.floor(p.age / p.life * 2) : 1 + Math.floor(p.age / p.life * 3);
        ctx.fillStyle = this.winter.snow ? this.snowDust(p.color) : p.color;
        ctx.fillRect(Math.round(sx), Math.round(sy), size, size);
      }
    }
    ctx.globalAlpha = 1;

    // Snow falls on the snow track and on every track in winter's snow (on
    // the Highlands instead of the rain; no dust devils in the stadium).
    const snowing = t.def.setting === 'snow' || this.winter.snow;
    if (snowing) this.snowfall(ctx, race.time);
    if (t.def.setting === 'highland' && !snowing) this.weather(ctx, race.time);
    if (t.def.setting === 'forest') this.mist(ctx, race.time);
    if (t.def.setting === 'stadium' && !snowing) this.dust(ctx, race.time);
    if (this.atmosphere) this.atmosphere(ctx, race);

    // The player's marker, so you can find yourself in the scrum (a shared
    // replay names its driver: race.marker).
    if (race.human && !race.over) {
      const car = race.human;
      const [sx, sy] = toScreen(car.x, car.y, car.z);
      if (race.time < 3 && Math.floor(race.time * 4) % 2 === 0) {
        Px.text(ctx, race.marker || 'YOU', sx, sy - 20, 8, '#ffe040');
      }
    }
  },

  // Has the winter dress changed since the track was painted (a new day, the
  // control panel)? Looked at twice a second, but only before a race starts
  // or once it's over: never repainted in the middle of one.
  winterChanged(race) {
    if ((race.time > 0 && !race.over) || performance.now() - this.winterChecked < 500) return false;
    this.winterChecked = performance.now();
    return JSON.stringify(winterNow(race.track.def.id)) !== this.winterKey;
  },

  // Dust thrown up in winter: half snow.
  snowDust(col) {
    this.snowDusts ??= new Map();
    if (!this.snowDusts.has(col)) this.snowDusts.set(col, U.mix(col, '#f0f4fa', 0.55));
    return this.snowDusts.get(col);
  },

  // Light snow falling over everything: flakes drifting down and a little
  // sideways, each at its own pace, from fixed seeds so nothing is stored.
  snowfall(ctx, time) {
    ctx.fillStyle = '#ffffff';
    for (let i = 0; i < 70; i++) {
      const a = (i * 0.6180339) % 1, b = (i * 0.7548776) % 1, speed = 14 + b * 22;
      const y = U.mod(a * SCREEN_H + time * speed, SCREEN_H - VIEW_TOP) + VIEW_TOP;
      const x = U.mod(b * SCREEN_W + time * 6 + Math.sin(time * 1.3 + i) * 4, SCREEN_W);
      ctx.globalAlpha = 0.5 + b * 0.4;
      ctx.fillRect(Math.round(x), Math.round(y), i % 5 === 0 ? 2 : 1, i % 5 === 0 ? 2 : 1);
    }
    ctx.globalAlpha = 1;
  },

  text(ctx, str, x, y, size, color, align) {
    Px.text(ctx, str, x + 1, y + 1, size, '#000000', align);
    Px.text(ctx, str, x, y, size, color, align);
  },

  // Watching: a way back, the track, the leader's lap and the clock along
  // the top, the running order with each car's colour below it.
  watchHud(ctx, race) {
    ctx.fillStyle = '#101018';
    ctx.fillRect(0, 0, SCREEN_W, VIEW_TOP);
    const order = race.standings(), leader = order[0];
    this.text(ctx, '< MENU', 4, 2, 8, '#9aa4b4', 'left');
    this.text(ctx, race.track.def.name, SCREEN_W / 2, 2, 8, '#f0d040');
    this.text(ctx, 'LAP ' + race.lapOf(leader) + '/' + race.laps, 316, 2, 8, '#ffffff', 'left');
    const now = leader.finished ? leader.finishTime : Math.max(0, race.time);
    this.text(ctx, U.formatTime(now), SCREEN_W - 4, 2, 8, '#ffffff', 'right');
    ctx.fillStyle = 'rgba(8,10,24,0.6)';
    ctx.fillRect(2, VIEW_TOP + 2, 112, order.length * 10 + 4);
    order.forEach((c, i) => {
      const y = VIEW_TOP + 5 + i * 10;
      this.text(ctx, String(i + 1), 6, y, 8, '#ffffff', 'left');
      Px.rect(ctx, 17, y, 8, 7, c.paint.body);
      Px.rect(ctx, 17, y + 3, 8, 1, c.paint.trim);
      this.text(ctx, c.name, 29, y, 8, c.finished ? '#60f060' : '#ffffff', 'left');
    });
    if (race.time < 1) {
      const n = Math.ceil(-race.time);
      this.text(ctx, n > 0 ? String(n) : 'GO!', SCREEN_W / 2, SCREEN_H / 2 - 16, 32, n > 0 ? '#ffe040' : '#60f060');
    }
  },

  hud(ctx, race) {
    const car = race.human;
    const label = '#f0d040', value = '#ffffff';
    ctx.fillStyle = '#101018';
    ctx.fillRect(0, 0, SCREEN_W, VIEW_TOP);
    if (!car) return;
    this.text(ctx, 'LAP', 4, 2, 8, label, 'left');
    this.text(ctx, race.lapOf(car) + '/' + race.laps, 32, 2, 8, value, 'left');
    if (race.alone) {
      // Time Attack: the last lap's time where the place would be.
      this.text(ctx, 'LAST', 84, 2, 8, label, 'left');
      this.text(ctx, U.formatTime(car.lapTimes[car.lapTimes.length - 1]), 122, 2, 8, value, 'left');
    } else {
      this.text(ctx, 'POS', 92, 2, 8, label, 'left');
      this.text(ctx, U.ordinal(race.positionOf(car)), 120, 2, 8, value, 'left');
    }
    const now = car.finished ? car.finishTime : Math.max(0, race.time);
    this.text(ctx, 'TIME', 196, 2, 8, label, 'left');
    this.text(ctx, U.formatTime(now), 234, 2, 8, value, 'left');
    this.text(ctx, 'BEST', 340, 2, 8, label, 'left');
    this.text(ctx, U.formatTime(car.best), 378, 2, 8, value, 'left');

    if (race.time < 1) {
      const n = Math.ceil(-race.time);
      const str = n > 0 ? String(n) : 'GO!';
      this.text(ctx, str, SCREEN_W / 2, SCREEN_H / 2 - 16, 32, n > 0 ? '#ffe040' : '#60f060');
    }
    if (race.over) return;
    if (car.finished) {
      this.text(ctx, race.alone ? 'FINISHED' : 'FINISHED ' + U.ordinal(race.positionOf(car)), SCREEN_W / 2, SCREEN_H / 2 - 12, 16, '#ffe040');
    } else if (car.lap === race.laps - 1 && race.time - car.lapStart < 2 && race.time > 1) {
      this.text(ctx, 'FINAL LAP', SCREEN_W / 2, SCREEN_H / 2 - 12, 16, '#ffffff');
    }
    // Off its own branch at a crossing, or rolling backwards: big, red and
    // flashing. Over the line without the whole lap: it didn't count.
    if (car.finished) return;
    if (car.wrong && Math.floor(race.time * 4) % 2 === 0) {
      this.text(ctx, 'WRONG DIRECTION', SCREEN_W / 2, SCREEN_H / 2 - 40, 16, '#ff3020');
    } else if (car.uncounted > 0 && !car.wrong) {
      this.text(ctx, 'LAP NOT COUNTED', SCREEN_W / 2, SCREEN_H / 2 - 40, 16, '#ff8a20');
    }
  },
};
