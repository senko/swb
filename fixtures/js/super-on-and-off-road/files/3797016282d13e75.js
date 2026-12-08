'use strict';

// ---------------------------------------------------------------------------
// Race: the grid, the countdown, the computer drivers, truck-to-truck
// contact, lap timing, positions and the dust thrown up by the wheels.
// No DOM here: tools/sim.js runs races headlessly.
// ---------------------------------------------------------------------------
const COUNTDOWN = 3;

class Race {
  // opts: { track, mode ('race', or 'attack': Time Attack, the player alone
  //         against the clock), attract (no human: everyone on autopilot), autopilot,
  //         names (the computer drivers, in grid order; random by default),
  //         catchup (default: on while a human drives, off on autopilot),
  //         help (catch-up carried over from the last race, 0..1) }
  constructor(opts) {
    this.track = opts.track;
    this.attract = !!opts.attract;
    this.autopilot = !!opts.autopilot;
    this.mode = !opts.attract && opts.mode === 'attack' ? 'attack' : 'race';
    this.alone = this.mode === 'attack';
    this.laps = MODES.find(m => m.id === this.mode).laps || this.track.def.laps;
    this.vehicle = VEHICLES[this.track.def.vehicle];
    this.time = -COUNTDOWN;   // race clock; negative during the countdown
    this.particles = [];
    this.events = [];         // this step's landings, hits, splashes, laps (for sound)
    this.over = false;
    const names = AI_NAMES.slice();
    this.cars = [];
    for (let i = 0; i < (this.alone ? 1 : FIELD_SIZE); i++) {
      const human = i === 0 && !this.attract;
      const name = human ? 'YOU' : opts.names ? opts.names[i - (this.attract ? 0 : 1)]
        : names.splice(Math.floor(Math.random() * names.length), 1)[0];
      this.cars.push(this.makeCar(i, name, human));
    }
    this.human = this.cars.find(c => c.human) || null;
    // Time Attack is never helped: nobody to ease off, and no driving aids,
    // even for a struggling player (0.25.0).
    this.catchup = !this.alone && (opts.catchup ?? (!!this.human && !this.autopilot));
    this.help = this.catchup ? U.clamp(opts.help || 0, 0, 1) : 0;
    this.start = this.human ? this.human.progress : 0;
  }

  makeCar(i, name, human) {
    const t = this.track;
    // Two rows of two behind the line; the player starts at the back, or alone
    // at the front, in the middle of the road.
    const slot = this.alone ? 0 : FIELD_SIZE - 1 - i;
    const back = 14 + Math.floor(slot / 2) * 22;
    const lat = this.alone ? 0 : slot % 2 ? 9 : -9;
    const [x, y] = t.pointAt(t.s0 - back, lat);
    const k = Math.round((t.s0 - back) / STEP);
    const a = Math.atan2(t.ty[U.mod(k, t.n)], t.tx[U.mod(k, t.n)]);
    return {
      id: i, name, human, paint: this.vehicle.paints[i], ph: Physics.derive(this.vehicle),
      x, y, a, vx: 0, vy: 0, z: t.heightAt(x, y), vz: 0, air: false,
      surf: SURF.DIRT, slide: 0, wallHit: 0, landed: 0,
      progress: -back, lastS: U.mod(t.s0 - back, t.length), si: U.mod(k, t.n),
      lap: 0, lapStart: 0, lapTimes: [], best: Infinity,
      finished: false, finishTime: 0,
      // The lap's sectors driven since the last lap counted (trackProgress).
      seen: new Uint8Array(Math.ceil(t.length / WRONG.sector)), seenN: 0,
      ai: Race.driver(lat, Race.profile(human ? null : name)),
    };
  }

  // A computer driver's state, starting in lane `lat`.
  static driver(lat, p) {
    return { lane: lat, laneT: 0, err: 0, stuck: 0, reverse: 0, p, mood: 0, push: p.push, safe: p.push,
      lap: 0, crashed: false, settled: false, ease: 0 };
  }

  // A driver's profile: the defaults with the name's own changes on top.
  static profile(name) {
    return Object.assign({}, DRIVER_DEFAULTS, DRIVER_PROFILES[name]);
  }

  get started() { return this.time >= 0; }

  update(dt, humanCtl) {
    this.time += dt;
    this.events.length = 0;
    if (this.catchup && this.started) this.catchUp(dt);
    for (const car of this.cars) {
      let ctl = { steer: 0, throttle: 0, brake: 0 };
      if (this.started) {
        const auto = !car.human || this.autopilot || car.finished;
        ctl = auto ? this.aiControl(car, dt) : humanCtl || ctl;
        if (!auto && !this.alone && this.help > 0) ctl = this.assist(car, ctl, dt);
      }
      car.ctl = ctl;
      const surf = car.surf;
      Physics.stepCar(car, ctl, this.track, dt);
      if (car.landed > 30) this.events.push({ type: SURFACES[car.surf].wake ? 'splash' : 'land', car, v: car.landed });
      if (car.wallHit > 25) this.event({ type: 'wall', car, v: car.wallHit });
      if (car.surf === SURF.WATER && surf !== SURF.WATER && Math.hypot(car.vx, car.vy) > 25) {
        this.events.push({ type: 'splash', car });
      }
    }
    for (let i = 0; i < this.cars.length; i++) {
      for (let j = i + 1; j < this.cars.length; j++) {
        const a = this.cars[i], b = this.cars[j];
        const v = Physics.collide(a, b);
        if (v > 15) {
          this.event({ type: 'bump', car: a, other: b, v });
          for (const c of [a, b]) c.ai.mood = U.clamp(c.ai.mood + c.ai.p.temper * 0.25, -1, 1);
        }
      }
    }
    for (const car of this.cars) {
      // The pushes from contact can land a truck in a wall.
      Physics.walls(car, this.track, 0);   // (a soft edge's drag acted in stepCar)
      this.trackProgress(car, dt);
      this.dust(car);
    }
    this.updateParticles(dt);
    for (const car of this.cars) car.hitCool = Math.max(0, (car.hitCool || 0) - dt);
    if (this.human && this.human.finished && this.time > this.human.finishTime + 2.5) this.over = true;
  }

  // A wall or truck hit, at most one every 0.12 s per truck so scraping
  // along a wall doesn't machine-gun.
  event(ev) {
    if (ev.car.hitCool > 0) return;
    ev.car.hitCool = 0.12;
    this.events.push(ev);
  }

  // How worked up the crowd is, 0..1: the start, a truck in the air, a finish.
  excitement() {
    if (this.time > -0.3 && this.time < 2) return 1;
    if (this.cars.some(c => c.finished && this.time - c.finishTime < 3)) return 1;
    if (this.cars.some(c => c.air)) return 0.55;
    return 0.12;
  }

  // Distance driven along the racing line, laps and timing.
  trackProgress(car, dt = 1 / 60) {
    const tk = this.track, loc = tk.locate(car.x, car.y, car.si);
    if (!loc) return;
    const L = tk.length;
    let ds = loc.s - car.lastS;
    ds -= L * Math.round(ds / L);
    // A jump means the car turned into the other branch at a crossing: no
    // distance for that, so it is no short cut.
    const jumped = Math.abs(ds) > 40;
    if (jumped) {
      ds = 0;
      car.strayed = WRONG.after;
    }
    this.wrongWay(car, loc, dt);
    const before = U.mod(car.lastS - tk.s0, L), past = U.mod(loc.s - tk.s0, L);
    car.lastS = loc.s;
    car.si = loc.i;
    // Every sector of the lap must be driven (not jumped past at a crossing)
    // before the line counts the lap; until then its progress can't run
    // ahead of what it has driven, so a car going round the fast bits of a
    // track (or skipping a loop) gains no places either.
    const S = WRONG.sector, K = car.seen.length, sector = Math.min(K - 1, Math.floor(past / S));
    if (!jumped && !car.seen[sector]) { car.seen[sector] = 1; car.seenN++; }
    car.progress += ds;
    if (car.seenN < K) car.progress = Math.min(car.progress, car.lap * L + car.seenN * S);
    // progress is measured from the start line, so laps complete at L, 2L, ...,
    // and only at the line itself: whatever a car drove beyond a lap is
    // dropped there, so a lap that wasn't counted gains nothing.
    const lap = Math.floor(car.progress / L);
    const over = past > L / 2 ? past - L : past;   // how far past the line (just short of it: < 0)
    const crossed = before > L / 2 && past < WRONG.line && ds >= 0;
    if (car.finished || !this.started) return;
    if (lap > car.lap && over > -1 && over < WRONG.line && car.seenN >= K) {
      car.seen.fill(0);
      car.seen[sector] = 1;
      car.seenN = 1;
      if (car.progress - lap * L - over > 1) car.progress = lap * L + over;
      car.lap = lap;
      const t = this.time - car.lapStart;
      car.lapTimes.push(t);
      car.best = Math.min(car.best, t);
      car.lapStart = this.time;
      if (lap >= this.laps) {
        car.finished = true;
        car.finishTime = this.time;
        this.events.push({ type: 'finish', car });
      } else {
        this.events.push({ type: 'lap', car });
      }
    } else if (crossed && car.progress > car.lap * L + L / 4) {
      // Over the line without the whole lap: it doesn't count (the HUD says so).
      this.events.push({ type: 'uncounted', car });
      car.uncounted = WRONG.show;
    }
  }

  // Wrong way: on the road but off its own branch (at a crossing, turning
  // into the other one), or rolling backwards for a while. car.wrong is set
  // while it is (and for a moment after a car strays into the other branch),
  // car.uncounted for a moment after a lap that didn't count. For the HUD.
  wrongWay(car, loc, dt) {
    const t = this.track, speed = Math.hypot(car.vx, car.vy);
    const back = speed > WRONG.speed && (car.vx * t.tx[loc.i] + car.vy * t.ty[loc.i]) < -WRONG.cos * speed;
    car.backT = back ? (car.backT || 0) + dt : 0;
    const off = loc.d > t.w && t.onRoad(car.x, car.y);
    car.strayed = Math.max(0, (car.strayed || 0) - dt);
    car.uncounted = Math.max(0, (car.uncounted || 0) - dt);
    car.wrong = this.started && !car.finished && (off || car.strayed > 0 || car.backT > WRONG.backFor);
  }

  // The lap the car is on, 1-based, for the HUD.
  lapOf(car) {
    return U.clamp(car.lap + 1, 1, this.laps);
  }

  standings() {
    return this.cars.slice().sort((a, b) =>
      (b.finished - a.finished) ||
      (a.finished ? a.finishTime - b.finishTime : b.progress - a.progress));
  }

  positionOf(car) {
    return this.standings().indexOf(car) + 1;
  }

  // ---- computer drivers ----------------------------------------------------
  // Steer at a point ahead on the racing line (in the driver's own lane),
  // ease off for tight bends, step aside for a truck ahead, back out when stuck.
  // What a driver does beyond that comes from its profile (DRIVER_DEFAULTS).
  aiControl(car, dt) {
    const t = this.track, ai = car.ai, p = ai.p;
    const loc = t.locate(car.x, car.y, car.si);
    if (!loc) return { steer: 0, throttle: 1, brake: 0 };
    const speed = Math.hypot(car.vx, car.vy);
    this.moods(car, dt);

    if (ai.reverse > 0) {
      ai.reverse -= dt;
      return { steer: -ai.reverseSteer, throttle: 0, brake: 1 };
    }

    // Change lanes now and then, and to get round a slower truck.
    if ((ai.laneT -= dt) <= 0) {
      ai.lane = U.clamp(ai.lane + (Math.random() - 0.5) * p.wander, -12, 12);
      ai.laneT = p.wanderEvery + Math.random() * 2.5;
    }
    let lane = ai.lane;
    let ahead = false;
    ai.blocking = ai.leaning = false;
    for (const o of this.cars) {
      if (o === car) continue;
      const dx = o.x - car.x, dy = o.y - car.y, d = Math.hypot(dx, dy);
      if (d > 34) continue;
      const fwd = (dx * Math.cos(car.a) + dy * Math.sin(car.a)) / d;
      const side = -dx * Math.sin(car.a) + dy * Math.cos(car.a);
      if (fwd > 0.7) {
        lane = U.clamp(loc.lat + (side > 0 ? -p.give : p.give), -14, 14);
        ahead = true;
      } else if (p.lean && !ahead && Math.abs(fwd) < 0.5 && d < 22) {
        // A truck alongside: lean on it (a little closer than the trucks fit).
        lane = U.clamp(U.lerp(lane, loc.lat + side - Math.sign(side) * 9, p.lean), -14, 14);
        ai.leaning = true;
      } else if (p.block && !ahead && fwd < -0.7 && d < 30 && t.curvAhead(loc.s, 30) < 0.02) {
        // Someone close behind on a straight: move across into their line.
        const theirs = t.locate(o.x, o.y, o.si);
        if (theirs) lane = U.clamp(U.lerp(lane, theirs.lat, p.block), -12, 12);
        ai.blocking = true;
      }
    }

    const look = p.look + speed * p.lookSpeed;
    const [tx, ty] = t.pointAt(loc.s + look, lane);
    const shaky = 1 + Math.max(0, -ai.mood);
    ai.err = U.clamp(ai.err + (Math.random() - 0.5) * p.wobble * shaky, -p.wobbleMax * shaky, p.wobbleMax * shaky);
    const want = Math.atan2(ty - car.y, tx - car.x);
    let diff = wrapAngle(want - car.a);
    // On slick ground (Thin Ice's lake), or anywhere on a track that's all
    // about drifting (a layout's `drift`), it drifts: it steers the way the car
    // is going rather than its nose, pointing the nose past the aim so the
    // slide carries it round (and back in line with the slide to catch it).
    const drifty = sf => sf.slick || !!t.def.drift;
    if (drifty(SURFACES[car.surf]) && speed > 25) {
      const travel = Math.atan2(car.vy, car.vx);
      diff = wrapAngle(travel + U.clamp(wrapAngle(want - travel) * p.drift, -p.slip, p.slip) - car.a);
    }
    const steer = U.clamp(diff * p.gain + ai.err * 0.4, -1, 1);

    // How fast it dares take the bend: its courage (lifted or dented by its
    // mood, and by the kind of ground), the truck's grip and the surface's.
    // An aware driver goes by the slipperiest ground on the way into the bend.
    // Drifting, it trusts slick ground for more than its grip (`trust`).
    const k = t.curvAhead(loc.s, (20 + speed * 0.5) * p.anticipate);
    const read = sf => (sf.grip || 1) * (drifty(sf) ? p.trust : 1);
    let surf = read(SURFACES[car.surf]);
    if (p.aware) {
      let low = surf;
      for (let d = 10; d <= 20 + speed * 0.5; d += 10) {
        const [x, y] = t.pointAt(loc.s + d, lane);
        low = Math.min(low, read(SURFACES[t.surfaceAt(x, y)]));
      }
      surf = U.lerp(surf, low, p.aware);
    }
    const firm = car.surf === SURF.TARMAC || car.surf === SURF.ASPHALT || car.surf === SURF.ICE || SURFACES[car.surf].slick;
    let courage = p.courage * ai.push * (firm ? p.firm : p.loose) * (1 + 0.25 * ai.mood);
    if (ai.ease > 0) courage *= (1 - ai.ease) ** 2;   // and in the bends
    const vmax = k > 0.004 ? Math.sqrt(courage * car.ph.grip * surf / k) : Infinity;
    let throttle = speed < vmax ? 1 : 0;
    let brake = speed > vmax * p.brakeAt ? 1 : 0;
    // Easing off for a player far behind (catchUp): slower on the straights.
    if (ai.ease > 0) {
      const cap = (1 - ai.ease) * car.ph.top;
      if (speed >= cap) throttle = 0;
      if (speed > cap * 1.25) brake = 1;
    }

    // Stuck against a wall or another truck: reverse out.
    if (this.started && speed < 10 && !car.air) {
      if ((ai.stuck += dt) > p.stuckWait) {
        ai.stuck = 0;
        ai.reverse = 0.6;
        ai.reverseSteer = steer >= 0 ? 1 : -1;
      }
    } else {
      ai.stuck = 0;
    }
    return { steer, throttle, brake };
  }

  // Catch-up, hidden from the player. While the leader is far ahead of the
  // player (CATCHUP.on, in the player's own seconds), `help` builds up; once the
  // player is close to the leader (CATCHUP.off) it winds down, slowly, and it
  // carries over to the next race. With help, a computer driver further ahead
  // than its band eases off (down to CATCHUP.min of its pace at full help) and
  // recovers once inside it: the rearmost races the player wheel to wheel, the
  // next sits just ahead, the leader a little further. Nobody ever drives
  // faster than its own pace, so a player up with the field races it as it is.
  catchUp(dt) {
    const me = this.human, C = CATCHUP;
    if (!me || me.finished) return;
    // The player's average speed so far, to turn distances into their seconds.
    const v = this.time < 5 ? C.speed * me.ph.top : Math.max(10, (me.progress - this.start) / this.time);
    const rivals = this.cars.filter(c => c !== me).sort((a, b) => a.progress - b.progress);
    const leader = (rivals[rivals.length - 1].progress - me.progress) / v;
    if (leader > C.on) this.help = Math.min(1, this.help + C.helpRise * dt);
    else if (leader < C.off) this.help = Math.max(0, this.help - C.helpFall * dt);
    rivals.forEach((car, i) => {
      const [lo, hi] = C.bands[i];
      const lead = (car.progress - me.progress) / v, ai = car.ai;
      if (lead > hi) ai.ease += C.rise * dt;
      else if (lead < lo) ai.ease -= C.fall * dt;
      ai.ease = U.clamp(ai.ease, 0, (1 - C.min) * this.help);
    });
  }

  // Driving aids for a struggling player, hidden like the catch-up and as
  // strong as its `help`. Anti-spin: a key held too long turns the truck right
  // round (it grips, so it follows its nose into a wall or the wrong way), so
  // once the nose is well off the road ahead, steering further away from it
  // fades out (steering back towards it never does). Wall recovery: slow, at
  // the edge and facing into it, the truck pivots towards the way the track
  // runs, so the throttle drives it out.
  assist(car, ctl, dt) {
    const A = ASSIST, h = this.help, t = this.track;
    if (car.air) return ctl;
    const speed = Math.hypot(car.vx, car.vy);
    const fx = Math.cos(car.a), fy = Math.sin(car.a);
    let steer = ctl.steer;
    if (steer && speed > A.minSpeed && car.vx * fx + car.vy * fy > 0) {
      const loc = t.locate(car.x, car.y, car.si);
      if (loc) {
        const [ax, ay] = t.pointAt(loc.s + A.look + speed * A.lookSpeed, loc.lat * 0.5);
        const off = wrapAngle(car.a - Math.atan2(ay - car.y, ax - car.x));
        if (Math.sign(steer) === Math.sign(off)) {
          steer *= 1 - h * U.clamp((Math.abs(off) - A.off) / (A.offFull - A.off), 0, 1);
        }
      }
    }
    if (speed < A.wallSlow && !t.onRoad(car.x + fx * A.wallAhead, car.y + fy * A.wallAhead)) {
      const loc = t.locate(car.x, car.y, car.si);
      if (loc && fx * loc.nx + fy * loc.ny > A.wallFacing) {
        const diff = wrapAngle(Math.atan2(t.ty[loc.i], t.tx[loc.i]) - car.a);
        car.a += Math.sign(diff) * Math.min(Math.abs(diff), A.pivot * h * dt);
        car.assisted = true;
      }
    }
    // Bend speed: far too fast for the bend ahead (by the plain computer
    // driver's reckoning), the throttle lifts. Never a brake.
    let throttle = ctl.throttle;
    if (throttle > 0 && h > 0 && speed > A.minSpeed) {
      const loc = t.locate(car.x, car.y, car.si);
      const k = loc ? t.curvAhead(loc.s, 20 + speed * 0.5) : 0;
      if (k > 0.004) {
        const vmax = Math.sqrt(DRIVER_DEFAULTS.courage * car.ph.grip * (SURFACES[car.surf].grip || 1) / k);
        if (speed > vmax * A.lift / h) throttle = 0;
      }
    }
    if (steer !== ctl.steer || throttle !== ctl.throttle) car.assisted = true;
    return steer === ctl.steer && throttle === ctl.throttle ? ctl : Object.assign({}, ctl, { steer, throttle });
  }

  // Moods: a hard wall hit (or, less, a hard knock from another truck) makes
  // a driver angry (braver) or rattled (more cautious and shakier), by its
  // temper, wearing off over a few seconds. A
  // driver that learns pushes a little harder every clean lap, and after a lap
  // with a crash goes back to the last pace that was clean.
  moods(car, dt) {
    const ai = car.ai, p = ai.p;
    if (p.temper) {
      if (car.wallHit > 25) ai.mood = U.clamp(ai.mood + p.temper * 0.5, -1, 1);
      ai.mood *= Math.exp(-dt / 4);
    }
    if (p.learns) {
      if (car.wallHit > 25) ai.crashed = true;
      if (car.lap !== ai.lap) {
        ai.lap = car.lap;
        if (ai.crashed) { ai.push = ai.safe; ai.settled = true; }
        else { ai.safe = ai.push; if (!ai.settled) ai.push = Math.min(p.pushMax, ai.push * p.pushStep); }
        ai.crashed = false;
      }
    }
  }

  // ---- dust, mud and spray -------------------------------------------------
  dust(car) {
    if (car.air || !this.started) return;
    const surf = SURFACES[car.surf];
    if (!surf.dust) return;
    const speed = Math.hypot(car.vx, car.vy);
    if (surf.wake) return this.wake(car, surf, speed);
    const rate = speed / 160 * 0.5 + Math.abs(car.slide) / 60 + (car.landed > 40 ? 3 : 0);
    let n = Math.floor(rate) + (Math.random() < rate % 1 ? 1 : 0);
    if (surf.splash && speed > 20) n += 1;
    const bx = car.x - Math.cos(car.a) * 6, by = car.y - Math.sin(car.a) * 6;
    while (n-- > 0 && this.particles.length < 300) {
      const side = Math.random() < 0.5 ? -1 : 1;
      this.particles.push({
        x: bx - Math.sin(car.a) * 3.5 * side + (Math.random() - 0.5) * 2,
        y: by + Math.cos(car.a) * 3.5 * side + (Math.random() - 0.5) * 2,
        z: car.z + 1,
        vx: car.vx * 0.15 + (Math.random() - 0.5) * 20,
        vy: car.vy * 0.15 + (Math.random() - 0.5) * 20,
        vz: surf.splash ? 30 + Math.random() * 30 : 6 + Math.random() * 12,
        life: 0.4 + Math.random() * 0.5,
        age: 0,
        color: surf.dust,
        fall: !!surf.splash,
      });
    }
  }

  // On the sea: a wake spreading from the stern and lying on the water, and
  // spray thrown up in a slide or when landing from a jump.
  wake(car, surf, speed) {
    const ca = Math.cos(car.a), sa = Math.sin(car.a);
    let n = speed / 60;
    n = Math.floor(n) + (Math.random() < n % 1 ? 1 : 0);
    const bx = car.x - ca * 8, by = car.y - sa * 8;
    while (n-- > 0 && this.particles.length < 420) {
      const side = Math.random() < 0.5 ? -1 : 1, out = 6 + Math.random() * 8;
      this.particles.push({
        x: bx - sa * 2 * side + (Math.random() - 0.5) * 2, y: by + ca * 2 * side + (Math.random() - 0.5) * 2, z: car.z,
        vx: -sa * out * side + car.vx * 0.05, vy: ca * out * side + car.vy * 0.05, vz: 0,
        life: 0.8 + Math.random() * 0.6, age: 0, color: surf.dust, flat: true,
      });
    }
    let spray = Math.abs(car.slide) / 45 + (car.landed > 30 ? 8 : 0);
    spray = Math.floor(spray) + (Math.random() < spray % 1 ? 1 : 0);
    while (spray-- > 0 && this.particles.length < 420) {
      const side = Math.random() < 0.5 ? -1 : 1;
      this.particles.push({
        x: car.x - sa * 4 * side + (Math.random() - 0.5) * 4, y: car.y + ca * 4 * side + (Math.random() - 0.5) * 4, z: car.z + 1,
        vx: car.vx * 0.2 + (Math.random() - 0.5) * 30, vy: car.vy * 0.2 + (Math.random() - 0.5) * 30,
        vz: 25 + Math.random() * 35, life: 0.4 + Math.random() * 0.4, age: 0, color: '#ffffff', fall: true,
      });
    }
  }

  updateParticles(dt) {
    for (const p of this.particles) {
      p.age += dt;
      p.x += p.vx * dt;
      p.y += p.vy * dt;
      p.z += p.vz * dt;
      if (!p.flat) p.vz -= (p.fall ? 160 : 10) * dt;
      p.vx *= 0.96;
      p.vy *= 0.96;
    }
    this.particles = this.particles.filter(p => p.age < p.life && p.z > -4);
  }
}
