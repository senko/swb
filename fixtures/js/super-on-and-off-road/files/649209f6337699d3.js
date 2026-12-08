'use strict';

// ---------------------------------------------------------------------------
// Game data: screen and view constants, surfaces, the truck, the track
// layout and the computer drivers.
// ---------------------------------------------------------------------------
// VERSION is major.minor.build. Major: something players had no longer carries
// over. Minor: new features. Build: fixes and balance tweaks.
const VERSION = '0.39.2';

// Bump together with RECORDS_VERSION in api/lib.php when a physics or timing
// change makes old records unfair.
const RECORDS_VERSION = 2;

const SCREEN_W = 480;
const SCREEN_H = 300;
const PIXEL_FONT = '"Press Start 2P", monospace';

// The world is a ground plane measured in world units (1 unit = 1 screen pixel
// across), seen from a raised three-quarter angle: ground y is squashed by
// VIEW_Y and height z lifts things up the screen by VIEW_Z. The two are the
// sine and cosine of the camera's elevation, so depth sorting stays consistent.
const WORLD_W = 480;
const WORLD_H = 384;
const VIEW_Y = 0.75;
const VIEW_Z = 0.66;
const VIEW_TOP = 12;      // screen rows above the world, for the HUD

const FIELD_SIZE = 4;

// The kinds of race, chosen on the title's RACE row with left and right:
// id (Race opts.mode, and the high-score board), and the name on the menu.
// TIME ATTACK: the player alone against the clock, from the front of the grid.
const MODES = [
  { id: 'race', name: 'RACE' },
  // laps: on every track; unlock: earned track by track (Game.modeOpen).
  { id: 'attack', name: 'TIME ATTACK', laps: 8, unlock: true },
];

// Surface ids as stored in the track's surface map. Off-track ground (berm,
// grass) is never driven on: the track edge is a wall.
const SURF = {
  GRASS: 0, DIRT: 1, SAND: 2, MUD: 3, WATER: 4, RAMP: 5, BERM: 6, TARMAC: 7, LEAVES: 8,
  SNOW: 9, ICE: 10, DRIFT: 11, TURF: 12, ASPHALT: 13, MUCK: 14, LAKE: 15, SEA: 16, BAR: 17,
};
// grip scales how fast sideways sliding dies out, drag slows the truck,
// top caps its speed. dust is the colour thrown up behind the wheels.
const SURFACES = [
  { name: 'grass' },
  { name: 'dirt', grip: 1.0, drag: 0.0, top: 1.0, dust: '#c8a070' },
  { name: 'sand', grip: 0.7, drag: 0.5, top: 0.85, dust: '#e8d498' },
  { name: 'mud', grip: 0.6, drag: 1.2, top: 0.65, dust: '#6a4a2a' },
  { name: 'water', grip: 0.65, drag: 1.5, top: 0.6, dust: '#c8e8ff', splash: true },
  { name: 'ramp', grip: 1.0, drag: 0.0, top: 1.0, dust: null },
  { name: 'berm' },
  { name: 'tarmac', grip: 1.2, drag: 0.0, top: 1.0, dust: '#aab4bc' },   // wet: spray, not dust
  { name: 'leaves', grip: 0.55, drag: 0.2, top: 0.95, dust: '#c8702a' },
  { name: 'snow', grip: 0.5, drag: 0.15, top: 0.92, dust: '#f4f8fc' },    // packed: less grip than mud
  { name: 'ice', grip: 0.22, drag: 0.0, top: 1.0, dust: '#d8ecf8' },      // keeps your speed, not your line
  { name: 'drift', grip: 0.55, drag: 1.3, top: 0.6, dust: '#ffffff' },    // deep snow
  { name: 'turf', grip: 0.75, drag: 0.1, top: 0.95, dust: '#5a4a30' },    // wet grass: clods fly
  { name: 'asphalt', grip: 1.4, drag: 0.0, top: 1.0, dust: '#b4aea4' },  // dry: the grippiest
  { name: 'muck', grip: 0.7, drag: 0.2, top: 0.96, dust: '#4e3820' },    // wet forest dirt: slithery
  // Thin Ice's frozen lake, for studded tyres: grippier than Wipeout's ice,
  // still a drift. slick: the computer drivers drift on it (Race.aiControl).
  { name: 'lake', grip: 0.3, drag: 0.0, top: 1.0, dust: '#e4f0fa', slick: true },
  // Banana Split's sea, for boats: a hull slides like a car on ice, and
  // leaves a wake (Race.dust) rather than dust. A sandbar is the sea over
  // sand, a little shallow.
  { name: 'sea', grip: 0.55, drag: 0.0, top: 1.0, dust: '#f4f8fc', slick: true, wake: true },
  { name: 'bar', grip: 0.55, drag: 0.2, top: 1.0, dust: '#e8f0e8', slick: true, wake: true },
];

// The vehicle classes. Every car in a race is the same model and they differ
// only through stats (1..5), which Physics.derive turns into numbers. engine
// is its voice: pitch from standstill to top speed (Hz), sub-octave level and
// roughness. model picks the voxel model in sprites.js; the first paint is the
// player's.
const VEHICLES = {
  truck: {
    model: 'truck',
    stats: { speed: 3, accel: 3, grip: 3 },
    engine: { low: 62, high: 215, sub: 0.55, rough: 0.7 },
    // Ironman's four colours.
    paints: [
      { body: '#d82820', trim: '#f8f0e0' },
      { body: '#2850d8', trim: '#f8f0e0' },
      { body: '#e8c020', trim: '#202020' },
      { body: '#909898', trim: '#d82820' },
    ],
  },
  // The trucks again, in winter colours, for the snow.
  snowtruck: {
    model: 'truck',
    stats: { speed: 3, accel: 3, grip: 3 },
    engine: { low: 62, high: 215, sub: 0.55, rough: 0.7 },
    paints: [
      { body: '#d82820', trim: '#1a1a1a' },
      { body: '#eef2f6', trim: '#2050c0' },
      { body: '#26292f', trim: '#f0c020' },
      { body: '#1a8a8a', trim: '#f4f4f0' },
    ],
  },
  hatch: {
    model: 'hatch',
    stats: { speed: 3, accel: 4, grip: 3 },
    engine: { low: 95, high: 340, sub: 0.3, rough: 0.45 },
    // Rally liveries: body colour and the stripe.
    paints: [
      { body: '#d02020', trim: '#f4f4f0' },
      { body: '#ececea', trim: '#2048b8' },
      { body: '#1c2c78', trim: '#f0c020' },
      { body: '#2a8a3a', trim: '#f4f4f0' },
    ],
  },
  // The trucks again, in backwoods colours, for Forest Gorge.
  woodtruck: {
    model: 'truck',
    stats: { speed: 3, accel: 3, grip: 3 },
    engine: { low: 62, high: 215, sub: 0.55, rough: 0.7 },
    paints: [
      { body: '#e0601c', trim: '#1a1a1a' },
      { body: '#4e6a2a', trim: '#f0e8d0' },
      { body: '#d8b048', trim: '#3a2a1a' },
      { body: '#24365c', trim: '#e88020' },
    ],
  },
  // The hatchbacks again, in Tour de Corse colours.
  corsehatch: {
    model: 'hatch',
    stats: { speed: 3, accel: 4, grip: 3 },
    engine: { low: 95, high: 340, sub: 0.3, rough: 0.45 },
    paints: [
      { body: '#f0b418', trim: '#1a1a1a' },
      { body: '#f4f2ea', trim: '#c81e1e' },
      { body: '#1e5aa8', trim: '#f4f2ea' },
      { body: '#6a1a2a', trim: '#e8c060' },
    ],
  },
  // The hatchbacks again, in Miami neon, for Mice City. night: built
  // darker, with the lamps lit.
  neonhatch: {
    model: 'hatch',
    night: true,
    stats: { speed: 3, accel: 4, grip: 3 },
    engine: { low: 95, high: 340, sub: 0.3, rough: 0.45 },
    paints: [
      { body: '#ff3c9c', trim: '#30f0f0' },
      { body: '#24d8e8', trim: '#ff3c9c' },
      { body: '#f4f0f8', trim: '#a040f0' },
      { body: '#ff8a20', trim: '#2a1a40' },
    ],
  },
  // The hatchbacks again, in ice-racing colours, for Thin Ice.
  icehatch: {
    model: 'hatch',
    stats: { speed: 3, accel: 4, grip: 3 },
    engine: { low: 95, high: 340, sub: 0.3, rough: 0.45 },
    paints: [
      { body: '#f07818', trim: '#1a1a1a' },
      { body: '#f2f4f6', trim: '#d81c1c' },
      { body: '#1a1c22', trim: '#38c8f0' },
      { body: '#2c64d0', trim: '#f4e020' },
    ],
  },
  // Pasara s kabinom: a 4.5 m plastic boat with a small cabin and an
  // outboard, for Banana Split. body: the topsides and the cabin, trim: the
  // hull below the rubbing strake, deck: the foredeck, engine: the outboard.
  boat: {
    model: 'boat',
    stats: { speed: 3, accel: 3, grip: 3 },
    engine: { low: 110, high: 380, sub: 0.2, rough: 0.55 },
    paints: [
      { body: '#c43c2c', trim: '#f4f2ec', deck: '#3a3a3a', engine: '#2a2a2c' },
      { body: '#6c88a2', trim: '#f4f2ec', deck: '#3c4048', engine: '#e8e8e4' },
      { body: '#ece0c4', trim: '#7a5030', deck: '#5a4030', engine: '#3a3a3c' },
      { body: '#2e7258', trim: '#f4f2ec', deck: '#34383a', engine: '#c8c8c4' },
    ],
  },

};

// The stadium: stands with a crowd along the top of the screen and
// advertising boards on the wall in front.
const STADIUM = {
  boards: [
    { text: 'ON-AND-OFF', attack: 'TIME ATTACK', bg: '#c82018', fg: '#ffe040' },   // attack: its text in a Time Attack
    { text: 'DUST BOWL', bg: '#f0e8d0', fg: '#203070' },
    { text: 'TURBO TYRES', bg: '#1c1c24', fg: '#ff8020' },
    { text: 'MUD PUPPY', bg: '#2858c0', fg: '#ffffff' },
  ],
};

const AI_NAMES = ['DUSTY', 'BRONCO', 'MAD DOG', 'SIDEWINDER', 'RATTLER', 'BUZZ'];

// Wrong way (Race.wrongWay, the HUD) and laps that don't count (Race.trackProgress):
// a lap counts only within `line` units past the start line, and only once every
// `sector` (units of the lap) has been driven since the last one; the warning
// stays `after` s once a car has strayed into the other branch at a crossing;
// LAP NOT COUNTED shows for `show` s; rolling backwards faster than `speed` (more
// than `cos` of it against the track) for `backFor` s is the wrong way too.
// The Time Attack ghost (js/ghost.js): samples a second, how opaque it's drawn,
// the fixed point of its stored position (1/scale units), and its paint: white,
// whatever the player drives (pale as a ghost, and never the player's colour).
const GHOST = { hz: 20, alpha: 0.45, scale: 32, paint: { body: '#f4f6f8', trim: '#c4d0dc' } };

const WRONG = { line: 40, sector: 50, after: 2.5, show: 2.5, speed: 15, cos: 0.5, backFor: 0.75 };

// How the computer drivers drive (Race.aiControl). DRIVER_DEFAULTS is the plain
// driver, which is also the autopilot (the player's car in ?demo, behind the
// title menu and after the flag) and must stay as it is. Each name in
// DRIVER_PROFILES changes some of it; the physics are the same for everyone.
const DRIVER_DEFAULTS = {
  courage: 26,        // cornering: vmax = sqrt(courage · grip · surface grip / curvature)
  brakeAt: 1.12,      // brakes above vmax × this; between vmax and that, it coasts
  look: 16,           // steers at a point look + speed · lookSpeed ahead
  lookSpeed: 0.25,
  gain: 2.6,          // steering per radian off the aim
  wobble: 0.15,       // sloppiness: a random walk in steps of this,
  wobbleMax: 0.25,    // clamped to ±this
  wander: 16,         // lane changes: up to ±wander/2 at a time,
  wanderEvery: 1.5,   // every wanderEvery to wanderEvery + 2.5 s
  anticipate: 1,      // how far ahead it looks for bends (× 20 + speed / 2)
  give: 14,           // how far it moves aside for a truck ahead
  stuckWait: 0.8,     // reverses out after this long below speed 10
  // On slick ground (a surface with `slick`, only Thin Ice's lake):
  drift: 1.8,         // the nose points this many times as far off the slide as the aim is
  slip: 0.7,          // but no more than this (radians) off it
  trust: 2.6,         // it reads the surface's grip as this many times what it is
  // Off in the plain driver:
  aware: 0,           // 0..1: slows for the slipperiest ground ahead, not the ground it's on
  loose: 1,           // courage on loose ground (dirt, sand, mud, snow, grass)
  firm: 1,            // and on firm ground (tarmac, asphalt, ice)
  lean: 0,            // 0..1: leans on a truck alongside instead of keeping its lane
  block: 0,           // 0..1: moves into the line of a truck close behind, on straights
  temper: 0,          // after a wall hit: > 0 angry (braver), < 0 rattled (cautious, shaky)
  learns: false,      // pushes harder every clean lap, backs off after a crash
  push: 1,            // its courage multiplier at the start,
  pushStep: 1,        // times this after each clean lap,
  pushMax: 1,         // up to this
};
// Catch-up (Race.catchUp), hidden: computer drivers well ahead of a struggling
// player ease off, never below `min` of their pace, and recover once the
// player closes up. Leads are in the player's seconds (distance over their
// average speed so far).
const CATCHUP = {
  on: 8,           // help builds up while the leader is further ahead than this,
  off: 3,          // and winds down while it is closer than this
  helpRise: 0.1,   // per second (none to full in 10 s)
  helpFall: 0.01,  // per second (full to none in 100 s, over the next races too)
  // Each driver's band of lead, rearmost first: further ahead than its band it
  // eases off, behind it recovers, inside it holds its pace.
  bands: [[-1, 1], [0.5, 3], [2, 5]],
  rise: 0.05,      // easing per second (none to the most in 10 s)
  fall: 0.03,      // recovering per second (the most to none in ~17 s)
  min: 0.5,        // the slowest a driver will go, as a share of its own pace
  speed: 0.8,      // the player's speed, × top, for the first 5 s
};

// Driving aids for a struggling player (Race.assist), as strong as the
// catch-up's help: hidden, off for everyone else.
const ASSIST = {
  off: 0.5,         // anti-spin: from this angle (radians) between the nose and the road ahead,
  offFull: 1.2,     // steering further away fades, gone by this at full help;
  look: 16,         // the road ahead: this far along the line,
  lookSpeed: 0.25,  // plus this × speed (as the computer drivers look)
  minSpeed: 25,     // (not when crawling)
  wallSlow: 40,     // wall recovery: below this speed,
  wallAhead: 10,    // with the edge this close ahead of the nose,
  wallFacing: 0.35, // and the nose into it (more than ~20°),
  pivot: 2.5,       // the truck turns towards the track at this rate (radians/s)
  lift: 1.15,       // bend speed: the throttle lifts above this × the bend's safe speed (÷ help)
};

// The six computer drivers, one character each (shown in the Almanac).
const DRIVER_PROFILES = {
  // Reckless: brave in the bends, late on the brakes, leans on other trucks,
  // and a crash or a knock only makes it angrier.
  'MAD DOG': { courage: 25, brakeAt: 1.16, look: 13, gain: 3.2, wobble: 0.26, wobbleMax: 0.38, give: 6, lean: 1, temper: 1 },
  // The veteran: smooth, sees bends coming early, and slippery ground before it's on it;
  // drifts a little more warily than the rest.
  'BRONCO': { courage: 29.5, brakeAt: 1.02, anticipate: 1.15, wobble: 0.06, wobbleMax: 0.1, wander: 4,
    aware: 1, trust: 2.45 },
  // The rookie: cautious, shaky, and rattled for a while by a crash or a knock.
  'RATTLER': { courage: 26.6, brakeAt: 1.06, gain: 2.3, wobble: 0.3, wobbleMax: 0.4, temper: -1 },
  // The blocker: average pace, but moves across into the line of whoever is close behind.
  'SIDEWINDER': { courage: 26, block: 0.8, aware: 0.5 },
  // The experimenter: starts careful and pushes harder every clean lap until a crash.
  'BUZZ': { courage: 26, push: 0.94, pushStep: 1.06, pushMax: 1.2, learns: true, aware: 0.5 },
  // The dirt specialist: flat out on loose ground, careful on tarmac and ice.
  'DUSTY': { loose: 1.06, firm: 0.92, aware: 0.5 },
};

// A new player's name until they choose one, picked from their profile UUID
// (Profile.defaultName): rally, Dakar, Baja and Le Mans drivers, slightly bent. At most
// NAME_MAX characters from NAME_CHARS. The same list, in the same order, is in
// api/lib.php, which renames old PLAYER profiles with it.
const DRIVER_NAMES = [
  // Rally
  'S. LOAB', 'S. OGEAR', 'C. MCRAY', 'C. SAINS', 'T. MAKKINEN', 'J. KANKUNEN', 'M. ALEEN',
  'A. VATAINEN', 'W. ROHRLE', 'S. BLOMKVIST', 'H. MIKOLA', 'M. MUTTON', 'D. ORIOLE',
  'M. GRUNHOLM', 'P. SOLBURG', 'R. BURNES', 'K. ROVANPERO', 'O. TANNAK', 'T. NEUVILLA',
  'H. TOIVO', 'B. WALDGARD', 'S. MUNARRI', 'M. BIASSION', 'J. LATVALLA', 'E. EVANZ',
  // Dakar
  'S. PETERHANS', 'N. AL-ATIYAH', 'J. KLEINSMIT', 'H. MASUOKO', 'N. ROMAS', 'C. DESPREZ',
  'M. COMMA', 'V. CHAGINE', 'K. LOPRAIZ', 'J. ICKS', 'K. SHINOZUKO', 'R. METGEE', 'T. PRYCE',
  // Baja
  'I. STEWERT', 'R. GORDAN', 'W. EVENS', 'R. HALLE', 'P. JONAS', 'L. RAGLIND',
  'B. MENZEES', 'A. MCMILLAN', 'R. MACACHREN', 'S. MCQUEAN', 'M. SMITHE',
  // Le Mans
  'T. KRISTENZ', 'D. BELLE', 'A. MCNISCH', 'H. PESKAROLO', 'F. BIELLA', 'A. LOTTERAR',
  'H. HAYWOOT', 'O. GENDEBIAN',
];

// Hand-written tracks. points is the centre line (a closed loop, in the order
// cars drive it); the game builds the drawn image, the surface and height maps
// and the racing line from it. Features sit at the centre-line point nearest
// `at` and run `len` units along the track. road is the surface between the
// features, setting the scenery around it (stadium, forest, snow, highland or
// village), vehicle the
// class that races there, flagman where he stands in the infield. id keys the
// online records (api/lib.php lists the same ids). Optional: bank, the height
// of the banks and the ground beyond (BERM_H by default); lakes, scenery
// water off the track; fences, stretches of edge with a picket fence (the
// rest has posts, rope and bunting) where the edge is decorated; village,
// stretches lined with houses (the rest has a low stone wall); roundabout, a
// low round island the cars drive over; woods and river (see Forest Gorge);
// land, basins and ship (see Mice City); shore, soft and penguins (see Thin
// Ice); islands, moored, paths and chapel (see Banana Split).
// A layout may cross itself at grade: each car keeps to its own branch
// through the crossing. A ramp with `peak` comes down a slope after its top.
const TRACKS = [
  {
    id: 'dust-bowl',
    name: 'DUST BOWL',
    seed: 1989,
    setting: 'stadium',
    vehicle: 'truck',
    road: 'dirt',
    width: 22,              // half-width of the driveable surface
    laps: 4,
    start: [150, 343],      // start/finish line; the grid forms behind it
    flagman: [150, 306],
    points: [
      [70, 344], [250, 344], [380, 342], [420, 327], [430, 299], [412, 273], [380, 265],
      [300, 266], [215, 263], [175, 254], [154, 232], [162, 205], [195, 190],
      [300, 188], [380, 186], [418, 172], [428, 143], [410, 119], [375, 110],
      [250, 110], [120, 112], [62, 113], [42, 139], [40, 198],
      // An S-bend after the hill, just before the last corner.
      [46, 224], [70, 246], [84, 268], [76, 290], [58, 308], [54, 326],
    ],
    features: [
      { type: 'sand', at: [428, 299], len: 90 },
      { type: 'water', at: [300, 266], len: 44 },
      { type: 'sand', at: [158, 222], len: 70 },
      { type: 'ramp', at: [290, 188], len: 30, height: 12 },
      { type: 'mud', at: [230, 110], len: 56 },
      { type: 'hill', at: [40, 170], len: 70, height: 12 },
    ],
  },
  // Ironman's second track, Huevos Grande, simplified and moved into a foggy
  // autumn wood: up the right side, then back and forth down the middle.
  // Called HUEVOS GRANDE too until 0.19.0; the id stays, as it keys the records.
  {
    id: 'huevos-grande',
    name: 'FOGBANK HOLLOW',
    seed: 1990,
    setting: 'forest',
    vehicle: 'hatch',
    road: 'tarmac',
    width: 20,
    laps: 4,
    start: [200, 340],
    flagman: [215, 300],
    points: [
      [80, 340], [200, 340], [330, 340], [410, 338], [440, 318], [447, 280], [447, 200],
      [447, 110], [440, 82], [415, 70], [330, 70], [220, 70], [150, 72], [118, 85],
      [105, 110], [118, 136], [150, 150], [250, 150], [335, 150], [368, 163], [381, 190],
      [368, 217], [335, 230], [260, 230], [150, 230], [90, 232], [55, 250], [42, 285],
      [48, 320],
    ],
    features: [
      { type: 'leaves', at: [330, 340], len: 50 },
      { type: 'hill', at: [447, 200], len: 70, height: 14 },
      { type: 'water', at: [350, 70], len: 28 },
      { type: 'water', at: [220, 70], len: 28 },
      { type: 'leaves', at: [105, 110], len: 50 },
      { type: 'hill', at: [250, 150], len: 44, height: 11 },
      { type: 'water', at: [260, 230], len: 46 },
      { type: 'mud', at: [45, 285], len: 40 },
    ],
  },
  // Ironman's Wipeout, simplified and snowed in: a long, wide run down the
  // left, up the right, back along the middle, a wide hairpin, moguls, and the
  // frozen pond along the top.
  {
    id: 'wipeout',
    name: 'WIPEOUT',
    seed: 1991,
    setting: 'snow',
    vehicle: 'snowtruck',
    road: 'snow',
    width: 20,
    laps: 3,                // laps are slower on snow
    start: [200, 344],
    flagman: [215, 300],
    points: [
      [90, 344], [200, 344], [330, 344], [410, 342], [440, 325], [447, 290], [447, 248],
      [440, 224], [415, 210], [330, 210], [240, 210], [175, 210], [143, 199], [131, 167],
      [143, 135], [175, 125], [250, 125], [330, 125], [400, 125], [432, 112], [447, 84],
      [438, 56], [415, 42], [330, 40], [220, 40], [140, 40], [105, 48], [88, 80],
      [72, 150], [58, 220], [48, 280], [52, 320], [68, 340],
    ],
    features: [
      { type: 'ice', at: [440, 315], len: 34 },
      { type: 'drift', at: [290, 210], len: 44 },
      { type: 'bump', at: [262, 125], len: 22, height: 6 },
      { type: 'bump', at: [290, 125], len: 22, height: 6 },
      { type: 'bump', at: [318, 125], len: 22, height: 6 },
      { type: 'ice', at: [290, 40], len: 56 },
      { type: 'hill', at: [72, 150], len: 110, height: 14 },
    ],
  },
  // Windy Gulch in the Highlands, laid out after Ironman's Fandango: an
  // upright figure 8 that doesn't join in the middle. Each end turns in hard,
  // kinks toward the waist and turns out again. Rain; sheep.
  {
    id: 'windy-gulch',
    name: 'WINDY GULCH',
    seed: 1992,
    setting: 'highland',
    vehicle: 'hatch',
    road: 'turf',
    width: 20,
    bank: 3,                // an open field: the edge is a low bank
    laps: 4,
    start: [200, 345],
    flagman: [215, 305],
    points: [
      [110, 345], [240, 345], [370, 345], [415, 335], [428, 310], [410, 280], [345, 232],
      [305, 200], [345, 168], [410, 120], [428, 90], [415, 65], [370, 55], [240, 55],
      [110, 55], [65, 65], [52, 90], [70, 120], [135, 168], [175, 200], [135, 232],
      [70, 280], [52, 310], [65, 335],
    ],
    features: [
      { type: 'water', at: [300, 345], len: 30 },
      { type: 'hill', at: [375, 145], len: 56, height: 11 },
      { type: 'mud', at: [305, 200], len: 40 },
      { type: 'water', at: [180, 55], len: 30 },
      { type: 'mud', at: [175, 200], len: 40 },
      { type: 'hill', at: [105, 255], len: 56, height: 11 },
    ],
    lakes: [
      { at: [40, 200], rx: 26, ry: 40 },
      { at: [442, 200], rx: 26, ry: 40 },
    ],
    fences: [
      { at: [200, 345], len: 200 },   // the start straight
      { at: [240, 55], len: 160 },    // and the top straight
    ],
  },
  // Tour de Corse: a figure 8 laid on the diagonal through a Corsican
  // village, dry asphalt, the grippiest track. Two square lobes meet in a
  // proper crossroads in the village square, with a low roundabout island in
  // the middle; houses line the streets near the square, dry-stone walls the
  // lanes out in the granite and maquis.
  {
    id: 'tour-de-corse',
    name: 'TOUR DE CORSE',
    seed: 1993,
    setting: 'village',
    vehicle: 'corsehatch',
    road: 'asphalt',
    width: 20,
    bank: 2,                // a low wall, not a bank
    laps: 5,                // short, quick laps on dry asphalt
    start: [330, 357],
    flagman: [345, 322],
    points: [
      [120, 195], [180, 195], [240, 195], [300, 195], [360, 195], [405, 203], [428, 228],
      [434, 262], [420, 288], [432, 316], [404, 348], [360, 357], [300, 357], [262, 350],
      [244, 325], [240, 290], [240, 250], [240, 195], [240, 140], [240, 95], [232, 60],
      [208, 38], [165, 30], [134, 42], [100, 32], [64, 46], [48, 80], [48, 125], [58, 165],
      [85, 190],
    ],
    features: [
      { type: 'hill', at: [48, 110], len: 70, height: 11 },
      { type: 'hill', at: [432, 250], len: 50, height: 8 },
      { type: 'sand', at: [208, 38], len: 28 },
      { type: 'sand', at: [262, 350], len: 26 },
    ],
    roundabout: { at: [240, 195], r: 13, height: 1.5 },
    village: [
      { at: [220, 195], len: 300 },   // the street across the square
      { at: [240, 215], len: 300 },   // and the one down through it
    ],
  },
  // Forest Gorge: trucks from a wood out onto grassy plains with a lake. The
  // loop in the wood crosses the long run down the middle twice, jumping it:
  // a ramp either side of each crossing, so it jumps either way round, and
  // the far side of each ramp is a slope a truck can just climb. The road in
  // the wood is wet and slithery, out on the plains dry dirt. woods: the wood
  // lies west of `x`, thinning out over `blend` units either side of it;
  // `wet` is the road surface in it. river: scenery water through the wood
  // (the road fords it).
  {
    id: 'forest-gorge',
    name: 'FOREST GORGE',
    seed: 1994,
    setting: 'woodland',
    vehicle: 'woodtruck',
    road: 'dirt',
    width: 20,
    bank: 4,
    laps: 4,
    start: [345, 34],
    flagman: [330, 66],
    points: [
      [420, 34], [345, 34], [275, 34], [240, 42], [227, 62], [225, 108], [225, 186],
      [225, 264], [227, 318], [240, 340], [270, 348], [340, 348], [410, 348], [438, 336],
      [448, 308], [438, 278], [410, 264], [330, 264], [225, 264], [150, 264], [80, 262],
      [52, 248], [42, 220], [42, 150], [52, 122], [80, 108], [150, 108], [225, 108],
      [300, 108], [380, 108], [418, 104], [440, 90], [448, 71], [442, 50],
    ],
    features: [
      { type: 'ramp', at: [181, 108], len: 44, height: 10, peak: 0.55 },
      { type: 'ramp', at: [269, 108], len: 44, height: 10, peak: 0.45 },
      { type: 'ramp', at: [269, 264], len: 44, height: 10, peak: 0.55 },
      { type: 'ramp', at: [181, 264], len: 44, height: 10, peak: 0.45 },
      { type: 'water', at: [80, 108], len: 28 },
      { type: 'water', at: [117, 264], len: 28 },
      { type: 'mud', at: [42, 190], len: 40 },
      { type: 'bump', at: [380, 348], len: 22, height: 5 },
    ],
    woods: { x: 225, blend: 70, wet: 'muck' },
    river: [[40, 0], [58, 50], [78, 100], [100, 150], [118, 200], [122, 236], [117, 270], [97, 316], [75, 352], [56, 384]],
    lakes: [
      { at: [334, 184], rx: 50, ry: 24, wobble: 0.2, pier: { at: [318, 204], len: 20 } },
    ],
  },
  // Mice City: hatchbacks at night, half in a neon-lit seaside city, half
  // on bridges over the bay. From the start on a bridge, round a sandy corner
  // across a resort island, back over a long causeway with a drawbridge to
  // jump, a hairpin, along the waterfront past the port, and home through the
  // city. land: polygons of dry land, the rest is sea (lower than the road,
  // so the bridges stand above it); basins: water inside the land. ship: the
  // cargo ship moored in the port, bow to the north.
  {
    id: 'mice-city',
    name: 'MICE CITY',
    seed: 1995,
    setting: 'city',
    vehicle: 'neonhatch',
    road: 'asphalt',
    width: 20,
    bank: 1,                // a kerb, or the bridge's parapet
    laps: 4,
    start: [243, 46],
    flagman: [262, 19],
    points: [
      [180, 49], [243, 46], [310, 48], [362, 55], [400, 70], [421, 96], [425, 128],
      [413, 156], [384, 171], [320, 171], [250, 170], [180, 170], [138, 174], [112, 190],
      [104, 210], [114, 230], [142, 241], [210, 242], [290, 243], [350, 247], [388, 262],
      [404, 290], [396, 320], [366, 338], [310, 334], [250, 325], [190, 330], [130, 336],
      [88, 326], [60, 300], [46, 262], [44, 210], [48, 152], [62, 108], [88, 76], [126, 56],
    ],
    features: [
      { type: 'sand', at: [425, 120], len: 54 },
      { type: 'drawbridge', at: [292, 171], len: 50, height: 5, gap: 10 },
    ],
    land: [
      // The city: west and south, round the port.
      { poly: [[0, 52], [28, 52], [62, 70], [92, 104], [114, 134], [152, 146], [190, 150],
        [198, 204], [262, 212], [340, 212], [398, 208], [426, 218], [440, 232], [440, 302],
        [480, 304], [480, 384], [0, 384]] },
      // The resort island, with beaches.
      { resort: true, poly: [[364, 98], [374, 78], [398, 64], [436, 50], [462, 38], [480, 34], [480, 202],
        [448, 198], [420, 190], [398, 186], [374, 150], [362, 122]] },
    ],
    basins: [
      [[232, 270], [252, 264], [300, 264], [324, 272], [318, 284], [262, 288], [238, 284]],
    ],
    ship: { at: [458, 262], len: 62, beam: 16 },
  },
  // Thin Ice: hatchbacks racing on a frozen lake and the snowy shore round
  // it. Down the long right side onto the ice, a clean crossing at the bottom
  // into the loop round the hole in the ice (and out through the crossing
  // again), back up the left over the ice, and a chicane on the snow before
  // the last corner. shore: polygons of land; the rest is the frozen lake,
  // where the road is lake ice, the banks are low and the edge is posts and
  // bunting (snow banks on land). soft: the edge slows a car rather than
  // bouncing it. drift: the computer drivers drift on the snow too.
  // lakes: the open water in the ice. penguins: where a colony lives.
  {
    id: 'thin-ice',
    name: 'THIN ICE',
    seed: 1996,
    setting: 'snow',
    vehicle: 'icehatch',
    road: 'snow',
    width: 20,
    laps: 4,
    soft: true,
    drift: true,
    start: [268, 44],
    flagman: [292, 84],
    points: [
      [110, 46], [190, 44], [268, 44], [340, 45], [392, 52], [422, 72], [434, 108],
      [438, 150], [428, 200], [440, 250], [432, 296], [416, 326], [388, 346], [345, 352],
      [305, 343], [280, 326], [255, 305], [230, 283], [202, 258], [173, 232], [152, 200],
      [147, 168], [158, 140], [186, 124], [228, 120], [274, 128], [310, 152], [328, 190],
      [326, 232], [306, 265], [280, 286], [255, 305], [230, 326], [205, 344], [165, 353],
      [110, 352], [70, 340], [48, 312], [46, 282], [51, 252], [46, 222],
      // The chicane, on the snow, into the last corner.
      [46, 194], [60, 174], [76, 154], [80, 130], [70, 108], [60, 86], [64, 66], [82, 51],
    ],
    features: [
      // A crest in the chicane, over its first kink: taken fast, a jump
      // (further on, cars landed in the last corner).
      { type: 'hill', at: [67, 170], len: 50, height: 9 },
    ],
    shore: [
      // The north shore: the start, the chicane and the top of the loop.
      [[0, 0], [480, 0], [480, 180], [446, 175], [404, 170], [366, 168], [334, 162],
        [298, 157], [262, 154], [226, 157], [192, 164], [160, 178], [128, 194], [96, 208],
        [62, 216], [28, 222], [0, 226]],
      // The south-west shore.
      [[0, 286], [36, 284], [84, 290], [128, 295], [168, 301], [200, 314], [222, 332],
        [246, 350], [274, 362], [294, 384], [0, 384]],
    ],
    lakes: [{ at: [240, 208], rx: 26, ry: 18, wobble: 0.25 }],
    penguins: [[262, 236], [372, 262], [112, 256]],
  },
  // Banana Split: boats on the Adriatic, clockwise round a course of buoys
  // between the islands. Along the top, down the long straight on the right
  // (a jump half way), back through the zigzag between the little islands at
  // the bottom, up the left past the big island, and round its banana-shaped
  // point to the line. islands: polygons of land; the rest is sea, level with
  // the course. An island's shore facing the camera (south) is a cliff, one
  // facing away a beach; { beach, points } has beaches all round (true) or
  // inside a box ([x0, y0, x1, y1], fading out over BEACH_FADE). The edge of
  // the course is a soft line of buoys on the sea and the beaches, a hard
  // wall of rock elsewhere (Track.hardAt). moored: boats at anchor (scenery);
  // the flag man stands on the first. paths: sandy footpaths over the land
  // (scenery); chapel: where a small stone chapel stands.
  {
    id: 'banana-split',
    name: 'BANANA SPLIT',
    seed: 1997,
    setting: 'coast',
    vehicle: 'boat',
    road: 'sea',
    width: 20,
    laps: 4,
    start: [281, 49],
    flagman: [270, 81, 3],  // on the deck of the first boat at anchor
    points: [
      [281, 49], [356, 49], [391, 54], [414, 63], [434, 85], [438, 99], [438, 124], [429, 189],
      [425, 293], [418, 312], [395, 332], [381, 336], [368, 330], [331, 297], [304, 283],
      [286, 292], [266, 320], [244, 331], [230, 324], [192, 286], [173, 280], [145, 291],
      [117, 326], [88, 331], [69, 325], [58, 302], [52, 278], [51, 248], [56, 219], [78, 208],
      [167, 198], [179, 188], [187, 164], [186, 149], [177, 137], [155, 126], [121, 117],
      [104, 106], [100, 92], [105, 73], [131, 58], [175, 49],
    ],
    features: [
      { type: 'ramp', at: [430, 200], len: 30, height: 10 },
    ],
    islands: [
      // The big island on the left, its banana-shaped point inside the top-left bend.
      { beach: [46, 128, 184, 206], points: [[-4, -4], [178, -4], [178, 20], [174, 28], [176, 30], [174, 32], [156, 34], [116, 46],
        [98, 56], [84, 76], [84, 102], [86, 110], [96, 124], [114, 134], [148, 140], [154, 146],
        [166, 150], [172, 156], [168, 176], [160, 184], [128, 188], [100, 190], [90, 192],
        [74, 192], [50, 198], [40, 210], [36, 218], [36, 276], [34, 278], [32, 276], [18, 294],
        [12, 296], [-4, 294]] },
      [[172, 66], [178, 66], [180, 68], [178, 70], [188, 80], [188, 90], [182, 106], [172, 112],
        [172, 116], [162, 110], [144, 106], [130, 104], [120, 98], [116, 92], [118, 84], [134, 74]],
      { beach: true, points: [[370, 68], [392, 70], [406, 78], [416, 86], [422, 98], [424, 118], [420, 142], [414, 152],
        [412, 148], [408, 150], [380, 148], [360, 136], [354, 128], [348, 102], [354, 88],
        [360, 78], [370, 72], [368, 70]] },
      // The middle island, inside the zigzag.
      { beach: true, points: [[240, 180], [260, 182], [276, 186], [300, 200], [314, 212], [320, 220], [324, 236],
        [322, 248], [306, 262], [308, 264], [288, 270], [278, 276], [256, 306], [246, 314],
        [212, 280], [192, 262], [196, 262], [182, 246], [176, 230], [178, 218], [176, 214],
        [194, 198], [200, 188], [202, 192], [216, 186]] },
      { beach: true, points: [[392, 256], [404, 256], [408, 260], [410, 256], [412, 260], [410, 274], [410, 292],
        [408, 300], [384, 320], [374, 314], [354, 292], [358, 292], [360, 274], [366, 266],
        [380, 262]] },
      [[90, 264], [102, 266], [110, 272], [118, 274], [126, 282], [130, 282], [120, 292],
        [114, 308], [110, 312], [102, 314], [84, 314], [78, 308], [70, 282], [72, 278],
        [74, 280], [76, 278], [82, 268]],
      // The islets along the bottom, between the legs of the zigzag.
      [[174, 296], [178, 296], [192, 306], [220, 340], [216, 340], [214, 352], [202, 362],
        [188, 368], [174, 370], [162, 370], [152, 366], [142, 356], [138, 338], [134, 336],
        [140, 330], [148, 314], [158, 302]],
      [[304, 300], [326, 314], [354, 342], [350, 342], [338, 360], [316, 366], [304, 368],
        [286, 360], [280, 352], [278, 338], [274, 338], [296, 308]],
    ],
    moored: [
      { at: [270, 82], a: 0 },
      { at: [96, 245], a: 3.1 },
      { at: [343, 257], a: 0.2 },
    ],
    // From the beach on the big island's point, over the hill and away.
    paths: [[[122, 141], [108, 144], [98, 148], [80, 150], [62, 157], [44, 158], [26, 164], [10, 163], [-6, 167]]],
    chapel: [256, 226],
  },
];

// Winter (since 0.31.0): the tracks dress for the festive season one at a
// time, only in looks (the surface, grip and everything else stay), every
// year by the local date. Per track: the December day snow comes (null: a
// snow track already, or the sea), the December day its lights come on (one track
// behind the snow: when the next one turns white), and the January day it
// thaws (snow and lights gone). The Christmas tree by the start stands on
// every track from WINTER_TREE[0] December until WINTER_TREE[1] January
// (after Three Kings). Changing these? Nothing else depends on them.
const WINTER = {
  'wipeout': [null, 1, 22],
  'thin-ice': [null, 1, 22],
  'windy-gulch': [1, 5, 22],
  'forest-gorge': [5, 9, 19],
  'huevos-grande': [9, 13, 16],
  'mice-city': [13, 17, 13],
  'tour-de-corse': [17, 21, 10],
  'dust-bowl': [21, 24, 7],
  'banana-split': [null, 24, 7],
};
const WINTER_TREE = [21, 7];

// What a track wears on a day (month 1..12): snow (on a track that isn't
// snowy already), lights, the Christmas tree, and the stadium's winter crowd
// (with its snow).
function winterAt(id, month, day) {
  const w = WINTER[id];
  if (!w) return { snow: false, lights: false, tree: false, crowd: false };
  const [snowFrom, lightsFrom, thaw] = w;
  const on = from => from !== null && ((month === 12 && day >= from) || (month === 1 && day < thaw));
  const snow = on(snowFrom);
  return { snow, lights: on(lightsFrom), tree: (month === 12 && day >= WINTER_TREE[0]) || (month === 1 && day < WINTER_TREE[1]), crowd: snow };
}
