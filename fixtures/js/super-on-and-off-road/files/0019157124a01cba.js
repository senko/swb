'use strict';

// ---------------------------------------------------------------------------
// Truck physics, top-down. Every truck – human or computer – runs through
// stepCar(), so the stats shape the AI exactly as they shape the player.
//
// A truck has a heading (a) and a 2D velocity. Steering turns the heading;
// grip then pulls the velocity round to follow it, so low grip slides.
// Height: on the ground the truck follows the height map; when the ground
// drops away faster than gravity pulls (the lip of a ramp, a crest taken
// fast) it flies, with no steering or throttle until it lands.
//
// Rating → simulation mapping (world units per second)
//   speed 1..5 → top speed      115..155 (105 + 10 * rating)
//   accel 1..5 → thrust          70..130 (55 + 15 * rating)
//   grip  1..5 → slide damping  4.2..9.0 per second (3 + 1.2 * rating)
// ---------------------------------------------------------------------------
const PHYS = {
  TURN: 3.6,          // heading change at full lock, radians per second
  TURN_V: 45,         // below this speed steering weakens
  BRAKE: 240,
  COAST: 35,
  REVERSE: 50,        // top speed backwards
  SLOPE: 180,         // pull of gravity along a slope
  GRAVITY: 340,       // in the air
  LAUNCH: 8,          // the ground must fall away this much faster than gravity to fly
  LAND_HARD: 110,     // landing faster than this bounces and costs speed
  RADIUS: 7,          // for walls and truck-to-truck contact
  WALL_BOUNCE: 0.4,   // share of the speed into the wall that bounces back
  WALL_SCRUB: 0.935,  // speed kept along a wall after a hit (as in Ironman, hits cost little)
  // A soft edge (a track's `soft`: snow banks, a rope on the ice; buoys and
  // beaches among the islands: Track.hardAt) slows a car
  // rather than bouncing it, so riding the wall is no way round.
  SOFT_BOUNCE: 0.1,
  SOFT_DRAG: 3,       // per second, while the car leans on it
};

const Physics = {
  derive(def) {
    const s = def.stats;
    return {
      top: 105 + 10 * s.speed,
      accel: 55 + 15 * s.accel,
      grip: 3 + 1.2 * s.grip,
    };
  },

  // Advance one truck by dt. ctl = { steer -1..1, throttle 0..1, brake 0..1 }.
  stepCar(car, ctl, track, dt) {
    const ph = car.ph;
    const ground = track.heightAt(car.x, car.y);
    car.surf = track.surfaceAt(car.x, car.y);
    const surf = SURFACES[car.surf].grip ? SURFACES[car.surf] : SURFACES[SURF.DIRT];

    if (!car.air) {
      let fx = Math.cos(car.a), fy = Math.sin(car.a);
      let vl = car.vx * fx + car.vy * fy;
      const steerK = U.clamp(Math.abs(vl) / PHYS.TURN_V, 0, 1) * U.sign(vl);
      car.a += ctl.steer * PHYS.TURN * steerK * dt;
      fx = Math.cos(car.a);
      fy = Math.sin(car.a);
      vl = car.vx * fx + car.vy * fy;
      let vs = -car.vx * fy + car.vy * fx;

      const top = ph.top * surf.top;
      if (ctl.brake > 0 && vl > 4) {
        vl = Math.max(0, vl - PHYS.BRAKE * ctl.brake * dt);
      } else if (ctl.brake > 0) {
        vl = Math.max(-PHYS.REVERSE, vl - ph.accel * 0.6 * ctl.brake * dt);
      } else if (ctl.throttle > 0) {
        const r = vl / top;
        vl += ph.accel * ctl.throttle * Math.max(0, 1 - r * r) * dt;
      } else {
        vl -= U.sign(vl) * Math.min(Math.abs(vl), PHYS.COAST * dt);
      }
      // Above this surface's top speed (running into water, say) drag bites hard.
      if (vl > top) vl = U.lerp(vl, top, 1 - Math.exp(-2.5 * dt));
      vl *= Math.exp(-surf.drag * dt);
      vs *= Math.exp(-ph.grip * surf.grip * dt);
      car.slide = vs;

      car.vx = vl * fx - vs * fy;
      car.vy = vl * fy + vs * fx;
      // Gravity along the slope.
      const gx = (track.heightAt(car.x + 1, car.y) - track.heightAt(car.x - 1, car.y)) / 2;
      const gy = (track.heightAt(car.x, car.y + 1) - track.heightAt(car.x, car.y - 1)) / 2;
      car.vx -= PHYS.SLOPE * gx * dt;
      car.vy -= PHYS.SLOPE * gy * dt;
    } else {
      car.slide = 0;
    }

    const px = car.x, py = car.y;
    car.x += car.vx * dt;
    car.y += car.vy * dt;
    car.wallHit = 0;
    if (!this.walls(car, track, dt)) {
      car.x = px;
      car.y = py;
      car.vx *= -0.3;
      car.vy *= -0.3;
    }

    // Vertical: follow the ground, or fly when it falls away.
    const g2 = track.heightAt(car.x, car.y);
    car.landed = 0;
    if (!car.air) {
      const follow = (g2 - ground) / dt;
      const ballistic = car.vz - PHYS.GRAVITY * dt;
      if (ballistic > follow + PHYS.LAUNCH && ballistic > 0) {
        car.air = true;
        car.vz = ballistic;
        car.z = ground + car.vz * dt;
      } else {
        car.vz = follow;
        car.z = g2;
      }
    } else {
      car.vz -= PHYS.GRAVITY * dt;
      car.z += car.vz * dt;
      if (car.z <= g2) {
        car.landed = -car.vz;
        car.z = g2;
        if (car.vz < -PHYS.LAND_HARD) {
          // A hard landing bounces and scrubs speed.
          car.vz = -car.vz * 0.3;
          car.z = g2 + 0.01;
          car.vx *= 0.82;
          car.vy *= 0.82;
        } else {
          car.vz = 0;
          car.air = false;
        }
      }
    }
  },

  // Keep the truck inside the track edge (of its own branch, but never where
  // another branch's road crosses it). Returns false if it left the map.
  walls(car, track, dt = 1 / 60) {
    const loc = track.locate(car.x, car.y, car.si);
    if (!loc) return false;
    const lim = track.w - PHYS.RADIUS * 0.7;
    if (loc.d > lim && !track.onRoad(car.x, car.y, PHYS.RADIUS * 0.7)) {
      car.x -= loc.nx * (loc.d - lim);
      car.y -= loc.ny * (loc.d - lim);
      const vn = car.vx * loc.nx + car.vy * loc.ny;
      if (!track.hardAt(car.x + loc.nx * BERM / 2, car.y + loc.ny * BERM / 2)) {
        const keep = Math.exp(-PHYS.SOFT_DRAG * dt);
        if (vn > 0) {
          car.vx = (car.vx - vn * loc.nx) - vn * PHYS.SOFT_BOUNCE * loc.nx;
          car.vy = (car.vy - vn * loc.ny) - vn * PHYS.SOFT_BOUNCE * loc.ny;
          car.wallHit = vn;
        }
        car.vx *= keep;
        car.vy *= keep;
      } else if (vn > 0) {
        car.vx = (car.vx - vn * loc.nx) * PHYS.WALL_SCRUB - vn * PHYS.WALL_BOUNCE * loc.nx;
        car.vy = (car.vy - vn * loc.ny) * PHYS.WALL_SCRUB - vn * PHYS.WALL_BOUNCE * loc.ny;
        car.wallHit = vn;
      }
    }
    return true;
  },

  // Push two trucks apart and trade the speed along the line between them.
  collide(a, b) {
    const dx = b.x - a.x, dy = b.y - a.y;
    const d = Math.hypot(dx, dy), min = PHYS.RADIUS * 2;
    if (d >= min || d < 1e-4 || Math.abs(a.z - b.z) > 8) return 0;
    const nx = dx / d, ny = dy / d, push = (min - d) / 2;
    a.x -= nx * push; a.y -= ny * push;
    b.x += nx * push; b.y += ny * push;
    const rel = (a.vx - b.vx) * nx + (a.vy - b.vy) * ny;
    if (rel <= 0) return 0;
    const j = rel * 0.75;   // equal masses, restitution 0.5
    a.vx -= j * nx; a.vy -= j * ny;
    b.vx += j * nx; b.vy += j * ny;
    return rel;
  },
};
