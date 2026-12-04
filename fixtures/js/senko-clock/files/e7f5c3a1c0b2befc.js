// <earth-clock> Web Component
// A clock grounded in astronomy: Earth's rotation (day) and orbit (year).
// South-pole (clockwise) perspective. Jan 1-anchored year ring.
//
// Usage:
//   <earth-clock></earth-clock>
//   <earth-clock locations='[{"lat":45.815,"lng":15.982,"timezone":"Europe/Zagreb","initials":"ZG","name":"Zagreb"}]'></earth-clock>
//   <earth-clock time="2026-06-21T12:00:00Z"></earth-clock>
//
// Location properties:
//   lat, lng        — coordinates (for sunrise/sunset calculation)
//   timezone        — IANA timezone name (e.g. "Europe/Zagreb", "America/Los_Angeles")
//                     auto-handles DST. Primary location defaults to browser timezone.
//   initials, name  — labels
//
// Attributes:
//   locations       — JSON array of location objects (see above)
//   time            — ISO 8601 date/time string (e.g. "2026-06-21T12:00:00Z").
//                     When set, the clock shows that fixed moment (no animation).
//                     When omitted, the clock shows the current time and animates.
//
// CSS custom properties (all inherit into shadow DOM):
//   --ec-size: 400              viewBox & default width/height
//   --ec-month-radius: 190      0 to hide month ring + day ticks
//   --ec-year-radius: 168       0 to hide year ring + month ticks
//   --ec-hour-radius: 110       0 to hide hour ring + ticks + markers
//   --ec-minute-radius: 88      0 to hide
//   --ec-second-radius: 70      0 to hide
//   --ec-stroke-width: 2.5
//   --ec-color-light: rgba(255,255,255,0.85)   day arc, minute arc, year progress
//   --ec-color-dark: rgba(255,255,255,0.45)    night arc, second arc
//   --ec-color-sun: #ffffff
//   --ec-color-tick: rgba(255,255,255,0.2)
//   --ec-color-tick-major: rgba(255,255,255,0.35)
//   --ec-color-marker: #ffffff
//   --ec-sun-radius: 5
//   --ec-tick-length: 6

(function () {
  'use strict';

  const DEFAULT_LOCATIONS = [
    { lat: 45.815, lng: 15.982, timezone: 'Europe/Zagreb', initials: 'ZG', name: 'Zagreb' }
  ];

  // Resolve a location's UTC offset in hours, using IANA timezone (DST-aware).
  // For primary location, defaults to browser's local timezone if neither is specified.
  function resolveOffset(loc, isPrimary, date) {
    const tz = loc.timezone || (isPrimary ? Intl.DateTimeFormat().resolvedOptions().timeZone : null);
    if (tz) return getUtcOffsetHours(tz, date);
    return 0;
  }

  // Get UTC offset in hours for an IANA timezone name at a given date.
  function getUtcOffsetHours(timeZone, date) {
    const utcStr = date.toLocaleString('en-US', { timeZone: 'UTC' });
    const localStr = date.toLocaleString('en-US', { timeZone });
    return (new Date(localStr) - new Date(utcStr)) / 3600000;
  }

  // --- Solar geometry ---

  function isLeapYear(y) { return (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0; }

  function monthDays(y) {
    const feb = isLeapYear(y) ? 29 : 28;
    return [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  }

  function daysInYear(y) { return isLeapYear(y) ? 366 : 365; }

  function getSolarTimes(lat, lng, doy) {
    const decl = 23.45 * Math.sin(2 * Math.PI * (284 + doy) / 365);
    const decRad = decl * Math.PI / 180;
    const latRad = lat * Math.PI / 180;
    const cosHA = -Math.tan(latRad) * Math.tan(decRad);
    const ha = Math.acos(Math.max(-1, Math.min(1, cosHA)));
    const haDeg = ha * 180 / Math.PI;
    const B = 2 * Math.PI * doy / 365;
    const eq = 229.18 * (0.000075 + 0.001868 * Math.cos(B)
      - 0.032077 * Math.sin(B)
      - 0.014615 * Math.cos(2 * B)
      - 0.04089 * Math.sin(2 * B));
    const noon = 720 - 4 * lng - eq;
    return { sunrise: noon - 4 * haDeg, sunset: noon + 4 * haDeg };
  }

  // --- Helpers ---

  function cssVar(style, name, fallback) {
    const v = style.getPropertyValue(name).trim();
    if (v === '' || v === '0') return (v === '0') ? 0 : fallback;
    return parseFloat(v) || fallback;
  }

  function cssVarStr(style, name, fallback) {
    const v = style.getPropertyValue(name).trim();
    return v || fallback;
  }

  // Point on circle at angle (0=top, CW) at given radius from center
  function pointAt(cx, cy, r, angleDeg) {
    const rad = (angleDeg - 90) * Math.PI / 180;
    return { x: cx + r * Math.cos(rad), y: cy + r * Math.sin(rad) };
  }

  // SVG arc path from startDeg to endDeg (CW), on circle (cx,cy,r)
  function arcPath(cx, cy, r, startDeg, endDeg) {
    const span = ((endDeg - startDeg) % 360 + 360) % 360;
    const p1 = pointAt(cx, cy, r, startDeg);
    const p2 = pointAt(cx, cy, r, endDeg);
    const largeArc = span > 180 ? 1 : 0;
    return `M ${p1.x.toFixed(1)},${p1.y.toFixed(1)} A ${r},${r} 0 ${largeArc},1 ${p2.x.toFixed(1)},${p2.y.toFixed(1)}`;
  }

  // Hour to angle (0=top, CW) in south-pole view
  function hourToAngle(h) {
    return ((h - 12 + 24) % 24) / 24 * 360;
  }

  // --- Component ---

  class EarthClock extends HTMLElement {
    static get observedAttributes() { return ['locations', 'time']; }

    constructor() {
      super();
      this.attachShadow({ mode: 'open' });
      this._locations = null;
      this._midnightTimer = null;
    }

    get locations() {
      if (this._locations) return this._locations;
      const attr = this.getAttribute('locations');
      if (attr) {
        try { return JSON.parse(attr); } catch (e) { /* fall through */ }
      }
      return DEFAULT_LOCATIONS;
    }

    set locations(val) {
      this._locations = val;
      this.update();
    }

    connectedCallback() { this.update(); }
    disconnectedCallback() { clearTimeout(this._midnightTimer); }
    attributeChangedCallback(name) {
      if (name === 'locations') this._locations = null;
      this.update();
    }

    update() {
      clearTimeout(this._midnightTimer);
      const style = getComputedStyle(this);

      // Read CSS vars
      const S = cssVar(style, '--ec-size', 400);
      const CX = S / 2, CY = S / 2;
      const monthR = cssVar(style, '--ec-month-radius', 190);
      const yearR = cssVar(style, '--ec-year-radius', 168);
      const hourR = cssVar(style, '--ec-hour-radius', 110);
      const minR = cssVar(style, '--ec-minute-radius', 88);
      const secR = cssVar(style, '--ec-second-radius', 70);
      const sw = cssVar(style, '--ec-stroke-width', 2.5);
      const colorLight = cssVarStr(style, '--ec-color-light', 'rgba(255,255,255,0.85)');
      const colorDark = cssVarStr(style, '--ec-color-dark', 'rgba(255,255,255,0.45)');
      const colorSun = cssVarStr(style, '--ec-color-sun', '#ffffff');
      const colorTick = cssVarStr(style, '--ec-color-tick', 'rgba(255,255,255,0.2)');
      const colorTickMajor = cssVarStr(style, '--ec-color-tick-major', 'rgba(255,255,255,0.35)');
      const colorMarker = cssVarStr(style, '--ec-color-marker', '#ffffff');
      const sunRadius = cssVar(style, '--ec-sun-radius', 5);
      const tickLen = cssVar(style, '--ec-tick-length', 6);

      const locs = this.locations;
      const primary = locs[0];

      // Reference time: fixed (from attribute) or live
      const timeAttr = this.getAttribute('time');
      const now = timeAttr ? new Date(timeAttr) : new Date();
      const isStatic = !!timeAttr;

      const primaryOffset = resolveOffset(primary, true, now);

      // Single local date — all calendar and time values derive from this
      const localDate = new Date(now.getTime() + primaryOffset * 3600000);
      const localHour = localDate.getUTCHours();
      const localMin = localDate.getUTCMinutes();
      const localSec = localDate.getUTCSeconds();
      const localMs = localDate.getUTCMilliseconds();

      // Fractional local hour (for smooth arc positioning)
      const localH24 = localHour + localMin / 60 + localSec / 3600 + localMs / 3600000;

      // Elapsed time in each cycle (for animate begin sync)
      const secElapsed = localSec + localMs / 1000;
      const minElapsed = localMin * 60 + secElapsed;
      const dayElapsed = localHour * 3600 + minElapsed;

      // Calendar values (all from localDate)
      const year = localDate.getUTCFullYear();
      const month = localDate.getUTCMonth();
      const dayOfMonth = localDate.getUTCDate();
      const md = monthDays(year);
      const totalDays = daysInYear(year);
      let doy = dayOfMonth;
      for (let i = 0; i < month; i++) doy += md[i];

      // Jan 1 at top (0°)
      const jan1Angle = 0;

      // Year fraction (from Jan 1)
      const yearFrac = (doy - 1 + localH24 / 24) / totalDays;

      // Solar times for primary location
      const solar = getSolarTimes(primary.lat, primary.lng, doy);
      const sunriseFrac = ((solar.sunrise + primaryOffset * 60) / 1440 + 1) % 1;
      const sunsetFrac = ((solar.sunset + primaryOffset * 60) / 1440 + 1) % 1;
      const sunriseAngle = hourToAngle(sunriseFrac * 24);
      const sunsetAngle = hourToAngle(sunsetFrac * 24);

      // Sun dot position: between year and hour rings
      let sunY;
      if (yearR && hourR) {
        sunY = CY - yearR + (yearR - hourR) / 2;
      } else {
        const outerR = yearR || hourR || minR || secR;
        sunY = CY - outerR - 20;
      }

      // Build SVG
      const parts = [];
      parts.push(`<style>
        :host { display: inline-block; width: ${S}px; height: ${S}px; }
        :host([hidden]) { display: none; }
        svg { width: 100%; height: 100%; }
      </style>`);
      parts.push(`<svg viewBox="0 0 ${S} ${S}" xmlns="http://www.w3.org/2000/svg">`);

      // --- Month ring ---
      if (monthR) {
        const daysThisMonth = md[month];
        const monthFrac = (dayOfMonth - 1 + localH24 / 24) / daysThisMonth;

        // Faint full circle
        parts.push(`<circle cx="${CX}" cy="${CY}" r="${monthR}" fill="none" stroke="${colorLight}" stroke-width="${sw}" opacity="0.33"/>`);

        // Progress arc (from top, clockwise)
        if (monthFrac > 0.001) {
          const endAngle = monthFrac * 360;
          parts.push(`<path d="${arcPath(CX, CY, monthR, 0, endAngle)}" fill="none" stroke="${colorLight}" stroke-width="${sw}"/>`);
        }

        // Day ticks
        for (let d = 0; d < daysThisMonth; d++) {
          const angle = (d / daysThisMonth) * 360;
          const inner = pointAt(CX, CY, monthR - tickLen, angle);
          const outer = pointAt(CX, CY, monthR + tickLen, angle);
          parts.push(`<line x1="${inner.x.toFixed(1)}" y1="${inner.y.toFixed(1)}" x2="${outer.x.toFixed(1)}" y2="${outer.y.toFixed(1)}" stroke="${colorTick}" stroke-width="0.7"/>`);
        }
      }

      // --- Year ring ---
      if (yearR) {
        // Faint full orbit circle
        parts.push(`<circle cx="${CX}" cy="${CY}" r="${yearR}" fill="none" stroke="${colorLight}" stroke-width="${sw}" opacity="0.33"/>`);

        // Year progress arc from Jan 1 to now
        if (yearFrac > 0.001) {
          const startAngle = jan1Angle;
          const endAngle = (jan1Angle + yearFrac * 360) % 360;
          parts.push(`<path d="${arcPath(CX, CY, yearR, startAngle, endAngle)}" fill="none" stroke="${colorLight}" stroke-width="${sw}"/>`);
        }

        // Month ticks
        let cumDays = 0;
        for (let m = 0; m < 12; m++) {
          const angle = (jan1Angle + (cumDays / totalDays) * 360) % 360;
          const inner = pointAt(CX, CY, yearR - tickLen, angle);
          const outer = pointAt(CX, CY, yearR + tickLen, angle);
          parts.push(`<line x1="${inner.x.toFixed(1)}" y1="${inner.y.toFixed(1)}" x2="${outer.x.toFixed(1)}" y2="${outer.y.toFixed(1)}" stroke="${colorTickMajor}" stroke-width="1"/>`);
          cumDays += md[m];
        }

        // Earth dot
        const earthAngle = (jan1Angle + yearFrac * 360) % 360;
        const earthPt = pointAt(CX, CY, yearR, earthAngle);
        parts.push(`<circle cx="${earthPt.x.toFixed(1)}" cy="${earthPt.y.toFixed(1)}" r="3" fill="${colorSun}"/>`);
      }

      // --- Sun dot ---
      parts.push(`<circle cx="${CX}" cy="${sunY.toFixed(1)}" r="${sunRadius}" fill="${colorSun}"/>`);

      // --- Hour ring ---
      if (hourR) {
        // Day arc (light, through top/noon)
        const daySpan = ((sunsetAngle - sunriseAngle) % 360 + 360) % 360;
        if (daySpan > 0 && daySpan < 360) {
          parts.push(`<path d="${arcPath(CX, CY, hourR, sunriseAngle, sunsetAngle)}" fill="none" stroke="${colorLight}" stroke-width="${sw}"/>`);
          parts.push(`<path d="${arcPath(CX, CY, hourR, sunsetAngle, sunriseAngle)}" fill="none" stroke="${colorDark}" stroke-width="${sw}"/>`);
        } else {
          // Edge case: polar day/night
          parts.push(`<circle cx="${CX}" cy="${CY}" r="${hourR}" fill="none" stroke="${colorLight}" stroke-width="${sw}"/>`);
        }

        // Hour ticks
        for (let h = 0; h < 24; h++) {
          const angle = hourToAngle(h);
          const isMajor = h % 6 === 0;
          const len = isMajor ? tickLen : tickLen - 2;
          const inner = pointAt(CX, CY, hourR - tickLen, angle);
          const outer = pointAt(CX, CY, hourR + len, angle);
          const color = isMajor ? colorTickMajor : colorTick;
          const width = isMajor ? 1.2 : 0.7;
          parts.push(`<line x1="${inner.x.toFixed(1)}" y1="${inner.y.toFixed(1)}" x2="${outer.x.toFixed(1)}" y2="${outer.y.toFixed(1)}" stroke="${color}" stroke-width="${width}"/>`);
        }

        // City markers
        const primaryAngle = hourToAngle(localH24);

        if (isStatic) {
          // Static: place markers at computed angles directly
          for (const loc of locs) {
            const locOffset = resolveOffset(loc, false, now);
            const tzDiff = (locOffset - primaryOffset) * 15;
            const markerAngle = primaryAngle + tzDiff;

            const inner = pointAt(CX, CY, hourR - tickLen, markerAngle);
            const outer = pointAt(CX, CY, hourR + tickLen, markerAngle);
            const isPrimary = loc === locs[0];
            const markerColor = isPrimary ? colorMarker : `${colorMarker}aa`;
            parts.push(`<line x1="${inner.x.toFixed(1)}" y1="${inner.y.toFixed(1)}" x2="${outer.x.toFixed(1)}" y2="${outer.y.toFixed(1)}" stroke="${markerColor}" stroke-width="1.5" stroke-linecap="round"/>`);

            if (loc.initials && locs.length > 1) {
              const labelPt = pointAt(CX, CY, hourR + tickLen + 10, markerAngle);
              parts.push(`<text x="${labelPt.x.toFixed(1)}" y="${labelPt.y.toFixed(1)}" fill="${markerColor}" font-family="system-ui,sans-serif" font-size="${Math.max(10, hourR * 0.09).toFixed(0)}" text-anchor="middle" dominant-baseline="middle">${loc.initials}</text>`);
            }
          }
        } else {
          // Animated: rotating group synced to day elapsed
          const midnightAngle = 180;
          parts.push(`<g>`);
          parts.push(`<animateTransform attributeName="transform" type="rotate" from="${midnightAngle} ${CX} ${CY}" to="${midnightAngle + 360} ${CX} ${CY}" dur="86400s" begin="-${dayElapsed.toFixed(3)}s" repeatCount="indefinite"/>`);

          for (const loc of locs) {
            const locOffset = resolveOffset(loc, false, now);
            const tzDiff = (locOffset - primaryOffset) * 15;
            const markerAngle = tzDiff;

            const inner = pointAt(CX, CY, hourR - tickLen, markerAngle);
            const outer = pointAt(CX, CY, hourR + tickLen, markerAngle);
            const isPrimary = loc === locs[0];
            const markerColor = isPrimary ? colorMarker : `${colorMarker}aa`;
            parts.push(`<line x1="${inner.x.toFixed(1)}" y1="${inner.y.toFixed(1)}" x2="${outer.x.toFixed(1)}" y2="${outer.y.toFixed(1)}" stroke="${markerColor}" stroke-width="1.5" stroke-linecap="round"/>`);

            if (loc.initials && locs.length > 1) {
              const labelPt = pointAt(CX, CY, hourR + tickLen + 10, markerAngle);
              parts.push(`<g>`);
              parts.push(`<animateTransform attributeName="transform" type="rotate" from="${-midnightAngle} ${labelPt.x.toFixed(1)} ${labelPt.y.toFixed(1)}" to="${-midnightAngle - 360} ${labelPt.x.toFixed(1)} ${labelPt.y.toFixed(1)}" dur="86400s" begin="-${dayElapsed.toFixed(3)}s" repeatCount="indefinite"/>`);
              parts.push(`<text x="${labelPt.x.toFixed(1)}" y="${labelPt.y.toFixed(1)}" fill="${markerColor}" font-family="system-ui,sans-serif" font-size="${Math.max(10, hourR * 0.09).toFixed(0)}" text-anchor="middle" dominant-baseline="middle">${loc.initials}</text>`);
              parts.push(`</g>`);
            }
          }
          parts.push(`</g>`);
        }
      }

      // --- Minute ring ---
      if (minR) {
        if (isStatic) {
          const minAngle = minElapsed / 3600 * 360;
          if (minAngle > 0.1) {
            parts.push(`<path d="${arcPath(CX, CY, minR, 0, minAngle)}" fill="none" stroke="${colorLight}" stroke-width="${sw}"/>`);
          }
        } else {
          const C = 2 * Math.PI * minR;
          parts.push(`<circle cx="${CX}" cy="${CY}" r="${minR}" fill="none" stroke="${colorLight}" stroke-width="${sw}" stroke-linecap="butt" stroke-dasharray="${C.toFixed(2)}" stroke-dashoffset="${C.toFixed(2)}" transform="rotate(-90,${CX},${CY})">`);
          parts.push(`<animate attributeName="stroke-dashoffset" from="${C.toFixed(2)}" to="0" dur="3600s" begin="-${minElapsed.toFixed(3)}s" repeatCount="indefinite"/>`);
          parts.push(`</circle>`);
        }
      }

      // --- Second ring ---
      if (secR) {
        if (isStatic) {
          const secAngle = secElapsed / 60 * 360;
          if (secAngle > 0.1) {
            parts.push(`<path d="${arcPath(CX, CY, secR, 0, secAngle)}" fill="none" stroke="${colorDark}" stroke-width="${sw}"/>`);
          }
        } else {
          const C = 2 * Math.PI * secR;
          parts.push(`<circle cx="${CX}" cy="${CY}" r="${secR}" fill="none" stroke="${colorDark}" stroke-width="${sw}" stroke-linecap="butt" stroke-dasharray="${C.toFixed(2)}" stroke-dashoffset="${C.toFixed(2)}" transform="rotate(-90,${CX},${CY})">`);
          parts.push(`<animate attributeName="stroke-dashoffset" from="${C.toFixed(2)}" to="0" dur="60s" begin="-${secElapsed.toFixed(3)}s" repeatCount="indefinite"/>`);
          parts.push(`</circle>`);
        }
      }

      parts.push(`</svg>`);
      this.shadowRoot.innerHTML = parts.join('\n');

      // Schedule midnight refresh only for live clocks
      if (!isStatic) {
        this._scheduleMidnight(primaryOffset);
      }
    }

    _scheduleMidnight(offsetHours) {
      const now = new Date();
      const localMs = now.getTime() + offsetHours * 3600000;
      const localMidnight = new Date(localMs);
      localMidnight.setUTCHours(0, 0, 0, 0);
      localMidnight.setUTCDate(localMidnight.getUTCDate() + 1);
      const msUntilMidnight = localMidnight.getTime() - offsetHours * 3600000 - now.getTime();
      this._midnightTimer = setTimeout(() => this.update(), msUntilMidnight + 100);
    }
  }

  customElements.define('earth-clock', EarthClock);
})();
