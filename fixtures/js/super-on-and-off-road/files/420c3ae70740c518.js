'use strict';

// ---------------------------------------------------------------------------
// The player's profile, kept in localStorage (adapted from Drive Challenge's
// profiles.js, for one player). The UUID is the identity the online records
// are kept under; the name is only a label and can be changed. It must not
// clash with a computer driver.
//
// Since 0.26.0 it is also the site's player (`iso3200.player`, which other
// games on iso3200.net read), and the Profile page (../players/) can change
// it: linking this device to another one gives it that one's UUID and name,
// in another tab (the `storage` event). `named` is when the player chose the
// name (ms; 0: never), so the newest choice wins across devices (adopt()).
//
// `device` is the browser's own id (`iso3200.device`, since 0.26.1), which
// never changes, not even when the browser is linked: the server keeps each
// race under it and notes a player's devices apart (the hidden help for a
// slow phone stays on the phone). It starts as the player's UUID of the time.
// ---------------------------------------------------------------------------
const NAME_MAX = 12;
const NAME_CHARS = ' ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-\'';

const Profile = {
  KEY: 'super-on-and-off-road.player',
  SITE_KEY: 'iso3200.player',
  DEVICE_KEY: 'iso3200.device',
  id: null,
  device: null,
  name: '',
  named: 0,

  uuid() {
    if (crypto.randomUUID) return crypto.randomUUID();
    // randomUUID needs a secure context; plain http on a LAN address is not one.
    const b = crypto.getRandomValues(new Uint8Array(16));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = Array.from(b, x => x.toString(16).padStart(2, '0')).join('');
    return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
  },

  load() {
    const read = key => {
      try {
        const p = JSON.parse(localStorage.getItem(key));
        return p && typeof p.id === 'string' && /^[0-9a-f-]{36}$/.test(p.id) && typeof p.name === 'string' ? p : null;
      } catch (e) { return null; }   // storage blocked or corrupt
    };
    // The site's player first: the Profile page may have linked this device.
    const p = read(this.SITE_KEY) || read(this.KEY);
    this.id = p ? p.id : this.uuid();
    // A new profile, or one still called PLAYER (before 0.15.0), gets a driver's name.
    this.name = p && !this.problem(p.name) ? this.clean(p.name) : this.defaultName(this.id);
    this.named = p && Number.isFinite(p.named) ? p.named : 0;
    if (!this.device) {
      let d = null;
      try { d = localStorage.getItem(this.DEVICE_KEY); } catch (e) { /* storage blocked */ }
      this.device = d && /^[0-9a-f-]{36}$/.test(d) ? d : this.id;
      try { localStorage.setItem(this.DEVICE_KEY, this.device); } catch (e) { /* ignore */ }
    }
    this.save();
  },

  // Follow the Profile page when it links or renames this device in another tab.
  watch() {
    addEventListener('storage', e => {
      if (e.key !== this.SITE_KEY && e.key !== this.KEY) return;
      const id = this.id;
      this.load();
      if (this.id !== id && typeof Records !== 'undefined') Records.load();   // as the new player
    });
  },

  // The player this browser is now, when the server says so (`me.id`: its
  // UUID was merged into another one, e.g. by the admin recovering a lost
  // browser's history). The device stays.
  become(id) {
    if (typeof id !== 'string' || !/^[0-9a-f-]{36}$/.test(id) || id === this.id) return false;
    this.id = id;
    this.save();
    return true;
  },

  // The name the server keeps, when it was chosen later than this device's.
  adopt(name, named) {
    if (typeof name !== 'string' || !Number.isFinite(named) || named <= this.named || this.problem(name)) return;
    this.name = this.clean(name);
    this.named = named;
    this.save();
  },

  // The same pick as default_name() in api/lib.php: the UUID's first 32 bits.
  defaultName(id) {
    return DRIVER_NAMES[parseInt(id.slice(0, 8), 16) % DRIVER_NAMES.length];
  },

  save() {
    const p = JSON.stringify({ id: this.id, name: this.name, named: this.named });
    try { localStorage.setItem(this.KEY, p); localStorage.setItem(this.SITE_KEY, p); } catch (e) { /* ignore */ }
  },

  // Upper-case, allowed characters only, single spaces, trimmed, clipped.
  clean(name) {
    const up = String(name).toUpperCase().split('').filter(c => NAME_CHARS.includes(c)).join('');
    return up.replace(/ +/g, ' ').trim().slice(0, NAME_MAX);
  },

  // Why `name` can't be used, or null when it can.
  problem(name) {
    const n = this.clean(name);
    if (!n) return 'NAME IS EMPTY';
    if (AI_NAMES.includes(n) || n === 'YOU' || n === 'PLAYER') return 'NAME TAKEN';
    return null;
  },

  rename(name) {
    if (this.problem(name)) return false;
    if (this.clean(name) === this.name) return true;
    this.name = this.clean(name);
    this.named = Date.now();
    this.save();
    return true;
  },
};
