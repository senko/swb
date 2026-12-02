// Init script of the player diagnosis (M15 step 1a, docs/player-diagnosis.md):
// records what the videojs.org player does with the media APIs, in order,
// with `performance.now()` stamps. Run it in Chromium with
//   swbtools replay videojs-player --init-script tools/player/player-log.js \
//     --steps STEPS --record "window.__plogDump()"
// (docs/testing.md, "The player log"). It changes no behaviour of the page
// except through the options below. It only wraps the page's own frames; a
// dedicated worker has no log (what the page posts to it and gets from it is
// logged on the page side).
//
// Options: a script that runs before this one sets `window.__PLAYER_OPTS`
// (`replay --init-eval 'window.__PLAYER_OPTS = {...}'`):
//   delete:       names to delete from `window`, `navigator` and the
//                 prototypes of the media element, the element, the document
//                 and the navigator, before the page's scripts run (a
//                 browser that lacks them);
//   nocodecs:     `MediaSource.isTypeSupported` answers false and `canPlayType`
//                 answers "" (a build without codecs);
//   frames:       after `loadeddata`, `seeked` and `playing`, log the time of
//                 the next presented frame (`requestVideoFrameCallback`:
//                 kind `frame`), for the budgets;
//   traceAbsent:  also install reading traces for names that Chromium lacks
//                 (`ManagedMediaSource`); this makes `in` true for them.
//
// Output: `window.__plogDump()` is a JSON string of
//   {log: [{t, k, ...}], counts: {...}, features: {...}}
// Kinds (k): create, call, set, settled, media-ev, ms-ev, sb-ev, worker,
// worker-in, worker-out, worker-ev, blob, blob-head, track-ev, cue, fs, attr,
// input, feature, hook-error.
(() => {
  if (window.__plog) return;
  const opts = window.__PLAYER_OPTS || {};
  // Taken before any wrapper, so that the log's own use is not a read of the page.
  const rvfc = window.HTMLVideoElement && HTMLVideoElement.prototype.requestVideoFrameCallback;
  const MAX_LOG = 60000;
  const log = [];
  const counts = {};
  const features = {};
  window.__plog = log;
  const now = () => Math.round(performance.now() * 10) / 10;
  // The page loads over 250 resources; the default buffer would drop the media requests.
  try { performance.setResourceTimingBufferSize(20000); } catch (e) { /* no timing */ }
  const push = (k, o) => {
    if (log.length < MAX_LOG) log.push(Object.assign({ t: now(), k }, o));
  };
  const count = (name) => {
    const c = counts[name];
    if (c) {
      c.n++;
      c.last = now();
    } else {
      counts[name] = { n: 1, first: now(), last: now() };
    }
  };
  const safe = (what, fn) => {
    try {
      return fn();
    } catch (e) {
      push('hook-error', { what, err: String(e) });
      return undefined;
    }
  };

  // ---- summaries -----------------------------------------------------
  const ids = new WeakMap();
  const nextId = {};
  const idOf = (o, prefix) => {
    if (!o || (typeof o !== 'object' && typeof o !== 'function')) return String(o);
    let id = ids.get(o);
    if (!id) {
      nextId[prefix] = (nextId[prefix] || 0) + 1;
      id = prefix + '#' + nextId[prefix];
      ids.set(o, id);
    }
    return id;
  };
  const ctorName = (v) => (v && v.constructor && v.constructor.name) || typeof v;
  const sum = (v, depth = 0) => {
    if (v === null || v === undefined) return String(v);
    switch (typeof v) {
      case 'string':
        return v.length > 80 ? v.slice(0, 80) + '...(' + v.length + ')' : v;
      case 'number':
      case 'boolean':
        return v;
      case 'function':
        return 'fn';
      default:
    }
    if (v instanceof ArrayBuffer) return 'ArrayBuffer(' + v.byteLength + ')';
    if (ArrayBuffer.isView(v)) return ctorName(v) + '(' + v.byteLength + ')';
    if (typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer)
      return 'SharedArrayBuffer(' + v.byteLength + ')';
    if (v instanceof Blob) return 'Blob(' + v.size + ',' + v.type + ')';
    if (typeof Element !== 'undefined' && v instanceof Element) return elDesc(v);
    if (typeof Event !== 'undefined' && v instanceof Event) return 'Event(' + v.type + ')';
    if (Array.isArray(v)) {
      if (depth > 1) return '[' + v.length + ']';
      return '[' + v.length + ': ' + v.slice(0, 4).map((x) => sum(x, depth + 1)).join(', ') + (v.length > 4 ? ', ...' : '') + ']';
    }
    if (depth > 2) return '{...}';
    const out = {};
    let n = 0;
    for (const key of Object.keys(v)) {
      if (n++ >= 14) {
        out['...'] = true;
        break;
      }
      let value;
      try {
        value = v[key];
      } catch (e) {
        value = 'throws';
      }
      out[key] = sum(value, depth + 1);
    }
    if (ctorName(v) !== 'Object') out.$ = ctorName(v);
    return out;
  };
  const elDesc = (e) => {
    if (!e || !e.tagName) return String(e);
    const cls = typeof e.className === 'string' && e.className ? '.' + e.className.trim().split(/\s+/).slice(0, 2).join('.') : '';
    return e.tagName.toLowerCase() + (e.id ? '#' + e.id : '') + cls;
  };
  const ranges = (tr) => {
    try {
      const out = [];
      for (let i = 0; i < tr.length; i++) out.push(+tr.start(i).toFixed(3) + '-' + +tr.end(i).toFixed(3));
      return out.join(' ');
    } catch (e) {
      return 'throws';
    }
  };
  const where = () => {
    const stack = String(new Error().stack || '').split('\n').slice(2);
    return stack
      .map((l) => l.replace(/^\s*at\s+/, '').replace(/https?:\/\/[^/]*\//, '/').replace(/\?dpl=\w+/, ''))
      .filter((l) => !l.includes('<anonymous>'))
      .slice(0, 3)
      .join(' < ');
  };

  // ---- generic wrappers -----------------------------------------------
  const QUIET = new Set(['addEventListener', 'removeEventListener', 'dispatchEvent', 'getVideoPlaybackQuality']);
  // Members of the media element prototype that are logged also when read.
  const wrapMethod = (proto, name, label, extra) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    if (!d || typeof d.value !== 'function' || d.value.__plogged) return;
    const orig = d.value;
    const f = function (...args) {
      count(label + '.' + name + '()');
      const rec = { o: label === 'sb' || label === 'ms' || label === 'track' ? idOf(this, label) : label, m: name, a: args.map((a) => sum(a)) };
      if (extra) safe('extra ' + name, () => extra.call(this, args, rec));
      let r;
      try {
        r = orig.apply(this, args);
      } catch (e) {
        rec.threw = String(e);
        push('call', rec);
        throw e;
      }
      if (r !== undefined && !(r && typeof r.then === 'function')) rec.ret = sum(r);
      push('call', rec);
      if (r && typeof r.then === 'function') {
        r.then(
          () => push('settled', { o: rec.o, m: name, ok: true }),
          (e) => push('settled', { o: rec.o, m: name, ok: false, err: String(e) }),
        );
      }
      return r;
    };
    f.__plogged = true;
    Object.defineProperty(proto, name, Object.assign({}, d, { value: f }));
  };
  const wrapAccessor = (proto, name, label, logSet) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    if (!d || (!d.get && !d.set)) return;
    const nd = Object.assign({}, d);
    if (d.get)
      nd.get = function () {
        count(label + '.get.' + name);
        return d.get.call(this);
      };
    if (d.set)
      nd.set = function (v) {
        count(label + '.set.' + name);
        if (logSet) push('set', { o: label === 'sb' || label === 'ms' || label === 'track' ? idOf(this, label) : label, p: name, v: sum(v) });
        return d.set.call(this, v);
      };
    Object.defineProperty(proto, name, nd);
  };
  const instrument = (proto, label, o = {}) => {
    if (!proto) return;
    for (const name of Object.getOwnPropertyNames(proto)) {
      if (name === 'constructor') continue;
      const d = Object.getOwnPropertyDescriptor(proto, name);
      if (typeof d.value === 'function') {
        if (!(o.quiet && o.quiet.has(name))) wrapMethod(proto, name, label, o.extra && o.extra[name]);
      } else if (d.get || d.set) {
        wrapAccessor(proto, name, label, !(o.quietSet && o.quietSet.has(name)));
      }
    }
  };

  // ---- options: deleted names, no codecs ------------------------------------
  const HOLDERS = () =>
    [
      window,
      typeof navigator !== 'undefined' ? navigator : null,
      typeof Navigator !== 'undefined' ? Navigator.prototype : null,
      HTMLMediaElement.prototype,
      HTMLVideoElement.prototype,
      Element.prototype,
      Document.prototype,
    ].filter(Boolean);
  for (const name of opts.delete || []) {
    safe('delete ' + name, () => {
      let hit = 0;
      for (const h of HOLDERS()) {
        if (Object.prototype.hasOwnProperty.call(h, name)) {
          delete h[name];
          hit++;
        }
      }
      push('feature', { name, deleted: hit });
    });
  }
  if (opts.nocodecs) {
    safe('nocodecs', () => {
      if (window.MediaSource) MediaSource.isTypeSupported = () => false;
      HTMLMediaElement.prototype.canPlayType = () => '';
    });
  }

  // ---- feature tests -----------------------------------------------------
  // Reading traces on members that the media API of swb lacks (the ABSENT list
  // of crates/engine/tests/media_exit.rs). A member that Chromium has gets an
  // accessor that returns the original value and logs the read, so `in` and
  // `typeof` stay as in Chromium. `in` itself cannot be seen from a script.
  const FEATURE_NAMES = [
    'ManagedMediaSource', 'ManagedSourceBuffer', 'WebKitMediaSource', 'webkitMediaSource',
    'AudioContext', 'webkitAudioContext', 'OfflineAudioContext', 'MediaStream',
    'captureStream', 'srcObject', 'requestVideoFrameCallback', 'cancelVideoFrameCallback',
    'requestPictureInPicture', 'disablePictureInPicture', 'onenterpictureinpicture', 'onleavepictureinpicture',
    'pictureInPictureEnabled', 'pictureInPictureElement', 'exitPictureInPicture', 'PictureInPictureWindow',
    'VideoPlaybackQuality', 'getVideoPlaybackQuality', 'webkitDecodedFrameCount', 'webkitDroppedFrameCount',
    'webkitAudioDecodedByteCount', 'webkitVideoDecodedByteCount',
    'MediaKeys', 'mediaKeys', 'setMediaKeys', 'onencrypted', 'onwaitingforkey', 'requestMediaKeySystemAccess',
    'RemotePlayback', 'remote', 'disableRemotePlayback', 'MediaCapabilities', 'mediaCapabilities',
    'MediaSession', 'mediaSession', 'mediaDevices', 'sinkId', 'setSinkId', 'preservesPitch', 'controlsList',
    'loading', 'connection', 'hardwareConcurrency', 'deviceMemory',
    'webkitRequestFullscreen', 'webkitExitFullscreen', 'webkitEnterFullscreen', 'webkitDisplayingFullscreen',
    'webkitSupportsFullscreen', 'webkitFullscreenElement', 'webkitFullscreenEnabled', 'webkitIsFullScreen',
    'fullscreenElement', 'fullscreenEnabled', 'webkitCurrentFullScreenElement', 'mozRequestFullScreen', 'msRequestFullscreen',
    'WebAssembly', 'MediaSourceHandle', 'canConstructInDedicatedWorker', 'SharedArrayBuffer', 'OffscreenCanvas',
  ];
  const traceRead = (name, holderName, read) => {
    const f = features[name] || (features[name] = { reads: 0, holder: holderName, where: [] });
    f.reads++;
    f.lastValueType = typeof read;
    if (f.reads > 6) return;
    const w = where();
    if (f.where.length < 4 && !f.where.includes(w)) f.where.push(w);
    if (f.reads <= 3) push('feature', { name, holder: holderName, read: typeof read, where: w });
  };
  for (const name of FEATURE_NAMES) {
    safe('trace ' + name, () => {
      let installed = false;
      for (const [hn, h] of [['window', window], ['navigator', typeof navigator !== 'undefined' ? navigator : null], ['Navigator.prototype', typeof Navigator !== 'undefined' ? Navigator.prototype : null],
        ['HTMLMediaElement.prototype', HTMLMediaElement.prototype], ['HTMLVideoElement.prototype', HTMLVideoElement.prototype],
        ['Element.prototype', Element.prototype], ['Document.prototype', Document.prototype]]) {
        if (!h) continue;
        const d = Object.getOwnPropertyDescriptor(h, name);
        if (!d || !d.configurable) continue;
        installed = true;
        if (d.get || d.set) {
          Object.defineProperty(h, name, Object.assign({}, d, {
            get: d.get ? function () { const v = d.get.call(this); traceRead(name, hn, v); return v; } : undefined,
          }));
        } else {
          let value = d.value;
          Object.defineProperty(h, name, {
            configurable: true,
            enumerable: d.enumerable,
            get() { traceRead(name, hn, value); return value; },
            set(v) { value = v; },
          });
        }
      }
      if (!installed && opts.traceAbsent && !(name in window)) {
        Object.defineProperty(window, name, { configurable: true, get() { traceRead(name, 'window(absent)', undefined); return undefined; } });
      }
    });
  }

  // ---- Media Source Extensions ---------------------------------------------
  const listen = (target, events, kind, label, snap) => {
    for (const ev of events) {
      target.addEventListener(ev, (e) => {
        const o = { o: label(target), ev };
        if (snap) Object.assign(o, snap(target, e));
        push(kind, o);
      }, true);
    }
  };
  const SB_EVENTS = ['updatestart', 'update', 'updateend', 'error', 'abort'];
  const MS_EVENTS = ['sourceopen', 'sourceended', 'sourceclose'];
  const hookSourceBuffer = (sb) => {
    safe('hook sb', () => {
      if (ids.has(sb)) return;
      idOf(sb, 'sb');
      listen(sb, SB_EVENTS, 'sb-ev', (s) => idOf(s, 'sb'), (s) => ({ buf: ranges(s.buffered), up: s.updating }));
    });
  };
  safe('MediaSource', () => {
    const MS = window.MediaSource;
    if (!MS) return;
    wrapMethod(MS, 'isTypeSupported', 'MediaSource');
    instrument(MS.prototype, 'ms', {
      extra: {
        addSourceBuffer(args, rec) {
          rec.dur = this.duration;
          rec.rs = this.readyState;
        },
      },
    });
    // The wrapped addSourceBuffer returns the buffer: hook it after the call.
    const add = MS.prototype.addSourceBuffer;
    MS.prototype.addSourceBuffer = function (type) {
      const sb = add.call(this, type);
      hookSourceBuffer(sb);
      return sb;
    };
    MS.prototype.addSourceBuffer.__plogged = true;
    if (window.SourceBuffer) {
      instrument(SourceBuffer.prototype, 'sb', {
        extra: {
          appendBuffer(args, rec) {
            const b = args[0];
            rec.bytes = b && b.byteLength;
            rec.ts = this.timestampOffset;
            rec.win = this.appendWindowStart + '-' + this.appendWindowEnd;
            rec.mode = this.mode;
            rec.bufBefore = ranges(this.buffered);
          },
          remove(args, rec) {
            rec.bufBefore = ranges(this.buffered);
          },
        },
      });
    }
    if (window.SourceBufferList) instrument(SourceBufferList.prototype, 'sbl');
    const proxy = new Proxy(MS, {
      construct(target, args, newTarget) {
        const ms = Reflect.construct(target, args, newTarget);
        safe('new MediaSource', () => {
          push('create', { o: idOf(ms, 'ms'), what: 'MediaSource', where: where() });
          listen(ms, MS_EVENTS, 'ms-ev', (s) => idOf(s, 'ms'), (s) => ({ rs: s.readyState, dur: s.duration }));
          listen(ms.sourceBuffers, ['addsourcebuffer', 'removesourcebuffer'], 'ms-ev', () => idOf(ms, 'ms'), (s) => ({ n: s.length }));
        });
        return ms;
      },
    });
    window.MediaSource = proxy;
  });

  // ---- object URLs and workers ---------------------------------------------
  const blobUrls = {};
  safe('createObjectURL', () => {
    const create = URL.createObjectURL;
    URL.createObjectURL = function (obj) {
      const url = create.call(this, obj);
      const rec = { what: obj instanceof Blob ? 'Blob' : ctorName(obj), url: url.slice(0, 48) };
      if (obj instanceof Blob) {
        rec.size = obj.size;
        rec.type = obj.type;
        if (obj.size < 4_000_000 && (obj.type === '' || /javascript|text/.test(obj.type))) {
          obj.slice(0, 160).text().then((head) => {
            blobUrls[url] = head;
            push('blob-head', { url: url.slice(0, 48), head: head.replace(/\s+/g, ' ') });
          });
        }
      } else if (obj) {
        rec.o = idOf(obj, 'ms');
      }
      rec.where = where();
      push('blob', Object.assign({ m: 'createObjectURL' }, rec));
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      push('blob', { m: 'revokeObjectURL', url: String(url).slice(0, 48) });
      return revoke.call(this, url);
    };
  });
  safe('Worker', () => {
    const W = window.Worker;
    if (!W) return;
    window.Worker = new Proxy(W, {
      construct(target, args, newTarget) {
        const w = Reflect.construct(target, args, newTarget);
        const id = idOf(w, 'worker');
        safe('new Worker', () => {
          const url = String(args[0]);
          push('worker', { o: id, m: 'new', url: url.slice(0, 64), opts: sum(args[1]), where: where(), blobHead: (blobUrls[url] || '').slice(0, 100) });
          const post = w.postMessage;
          w.postMessage = function (data, transfer) {
            const tl = Array.isArray(transfer) ? transfer : transfer && transfer.transfer;
            push('worker-out', { o: id, data: sum(data), transfer: tl ? tl.map((x) => sum(x)) : [] });
            return post.apply(this, arguments);
          };
          const term = w.terminate;
          w.terminate = function () {
            push('worker', { o: id, m: 'terminate' });
            return term.call(this);
          };
          w.addEventListener('message', (e) => {
            push('worker-in', { o: id, data: sum(e.data), ports: e.ports ? e.ports.length : 0 });
          });
          for (const ev of ['error', 'messageerror']) {
            w.addEventListener(ev, (e) => push('worker-ev', { o: id, ev, msg: e.message || '' }));
          }
        });
        return w;
      },
    });
  });

  // ---- text tracks ------------------------------------------------------------
  safe('text tracks', () => {
    if (window.TextTrack) {
      instrument(TextTrack.prototype, 'track', { quiet: QUIET });
    }
    if (window.TextTrackList) instrument(TextTrackList.prototype, 'ttl');
    if (window.TextTrackCueList) instrument(TextTrackCueList.prototype, 'cuelist');
    if (window.HTMLTrackElement) instrument(HTMLTrackElement.prototype, 'trackel');
    if (window.VTTCue) {
      instrument(VTTCue.prototype, 'cue', { quiet: QUIET });
      window.VTTCue = new Proxy(VTTCue, {
        construct(target, args, newTarget) {
          count('VTTCue.new');
          if ((counts['VTTCue.new'].n | 0) <= 20) push('cue', { m: 'new VTTCue', a: args.map((a) => sum(a)) });
          return Reflect.construct(target, args, newTarget);
        },
      });
    }
  });
  const hookedTracks = new WeakSet();
  const hookTrack = (track) => {
    safe('hook track', () => {
      if (hookedTracks.has(track)) return;
      hookedTracks.add(track);
      const cues = (t) => {
        const c = t.cues;
        return { mode: t.mode, kind: t.kind, label: t.label, ncues: c ? c.length : null, active: t.activeCues ? Array.from(t.activeCues).map((q) => [q.startTime, q.endTime, String(q.text).slice(0, 50)]) : null };
      };
      push('track-ev', Object.assign({ ev: 'seen', o: idOf(track, 'track') }, cues(track)));
      track.addEventListener('cuechange', () => push('track-ev', Object.assign({ ev: 'cuechange', o: idOf(track, 'track') }, cues(track))));
    });
  };

  // ---- the media element ----------------------------------------------------
  const MEDIA_EVENTS = ['loadstart', 'durationchange', 'loadedmetadata', 'loadeddata', 'canplay', 'canplaythrough', 'playing', 'play', 'pause',
    'waiting', 'seeking', 'seeked', 'timeupdate', 'ended', 'error', 'ratechange', 'volumechange', 'progress', 'stalled', 'suspend',
    'emptied', 'abort', 'resize', 'enterpictureinpicture', 'leavepictureinpicture', 'encrypted', 'waitingforkey', 'webkitbeginfullscreen', 'webkitendfullscreen'];
  const hooked = new WeakSet();
  const lastLogged = {};
  const hookMedia = (v) => {
    safe('hook media', () => {
      if (hooked.has(v)) return;
      hooked.add(v);
      const id = idOf(v, v.tagName.toLowerCase());
      push('create', { o: id, what: elDesc(v), where: 'hook' });
      for (const ev of MEDIA_EVENTS) {
        v.addEventListener(ev, () => {
          count('media-ev.' + ev);
          if (ev === 'timeupdate' || ev === 'progress') {
            const t = now();
            if (t - (lastLogged[ev] || -1e9) < 1000) return;
            lastLogged[ev] = t;
          }
          push('media-ev', {
            o: id, ev, ct: +v.currentTime.toFixed(3), rs: v.readyState, ns: v.networkState, paused: v.paused,
            dur: v.duration, buf: ranges(v.buffered), err: v.error ? v.error.code + ':' + v.error.message : undefined,
            vw: v.videoWidth, vh: v.videoHeight,
          });
        }, true);
      }
      if (opts.frames && rvfc) {
        for (const ev of ['loadeddata', 'seeked', 'playing']) {
          v.addEventListener(ev, () => {
            rvfc.call(v, (t, md) => push('frame', { after: ev, mt: +md.mediaTime.toFixed(3), presented: md.presentedFrames, w: md.width, h: md.height }));
          }, true);
        }
      }
      const tl = v.textTracks;
      if (tl) {
        for (const t of Array.from(tl)) hookTrack(t);
        tl.addEventListener('addtrack', (e) => {
          push('track-ev', { ev: 'addtrack', n: tl.length });
          hookTrack(e.track);
        });
        tl.addEventListener('removetrack', () => push('track-ev', { ev: 'removetrack', n: tl.length }));
        tl.addEventListener('change', () => push('track-ev', { ev: 'list-change', n: tl.length, modes: Array.from(tl).map((t) => t.mode) }));
      }
    });
  };
  safe('media proto', () => {
    const ex = {
      load(args, rec) { rec.src = this.currentSrc; },
    };
    instrument(HTMLMediaElement.prototype, 'media', { quiet: QUIET, extra: ex });
    instrument(HTMLVideoElement.prototype, 'video', { quiet: QUIET });
    // Hook an element on its first use by the page.
    for (const name of ['play', 'pause', 'load', 'canPlayType']) {
      const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, name);
      const f = d.value;
      Object.defineProperty(HTMLMediaElement.prototype, name, Object.assign({}, d, {
        value: Object.defineProperty(function (...a) { hookMedia(this); return f.apply(this, a); }, '__plogged', { value: true }),
      }));
    }
    for (const name of ['src', 'srcObject', 'currentTime', 'volume', 'muted']) {
      const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, name);
      if (d && d.set) {
        const set = d.set;
        Object.defineProperty(HTMLMediaElement.prototype, name, Object.assign({}, d, { set(v) { hookMedia(this); set.call(this, v); } }));
      }
    }
    // The wrapper above calls the logging wrapper of `instrument`; both log.
    const origCreate = Document.prototype.createElement;
    Document.prototype.createElement = function (tag, o) {
      const el = origCreate.call(this, tag, o);
      const t = String(tag).toLowerCase();
      if (t === 'video' || t === 'audio' || t === 'track' || t === 'canvas' || t === 'source') {
        push('create', { what: t, where: where() });
        if (t === 'video' || t === 'audio') hookMedia(el);
      }
      return el;
    };
  });
  safe('MediaCapabilities', () => {
    if (window.MediaCapabilities) instrument(MediaCapabilities.prototype, 'mediacap');
  });

  // ---- fullscreen -------------------------------------------------------------
  const vp = () => ({
    iw: innerWidth, ih: innerHeight, sw: screen.width, sh: screen.height, ow: outerWidth, oh: outerHeight,
    cw: document.documentElement.clientWidth, ch: document.documentElement.clientHeight, dpr: devicePixelRatio,
  });
  safe('fullscreen', () => {
    for (const name of ['requestFullscreen', 'webkitRequestFullscreen', 'webkitRequestFullScreen']) {
      const d = Object.getOwnPropertyDescriptor(Element.prototype, name);
      if (!d || typeof d.value !== 'function') continue;
      const f = d.value;
      Object.defineProperty(Element.prototype, name, Object.assign({}, d, {
        value: function (...a) {
          push('fs', { m: name, on: elDesc(this), where: where(), opts: sum(a[0]), vp: vp() });
          const r = f.apply(this, a);
          if (r && r.then) r.then(() => push('fs', { m: name + ' resolved', fsEl: elDesc(document.fullscreenElement) }), (e) => push('fs', { m: name + ' rejected', err: String(e) }));
          return r;
        },
      }));
    }
    for (const name of ['exitFullscreen', 'webkitExitFullscreen', 'webkitCancelFullScreen']) {
      const d = Object.getOwnPropertyDescriptor(Document.prototype, name);
      if (!d || typeof d.value !== 'function') continue;
      const f = d.value;
      Object.defineProperty(Document.prototype, name, Object.assign({}, d, {
        value: function (...a) {
          push('fs', { m: name, where: where(), fsEl: elDesc(document.fullscreenElement) });
          const r = f.apply(this, a);
          if (r && r.then) r.then(() => push('fs', { m: name + ' resolved' }), (e) => push('fs', { m: name + ' rejected', err: String(e) }));
          return r;
        },
      }));
    }
    for (const ev of ['fullscreenchange', 'fullscreenerror', 'webkitfullscreenchange']) {
      document.addEventListener(ev, (e) => {
        const el = document.fullscreenElement;
        const snap = () => Object.assign({ ev, fsEl: elDesc(el), target: elDesc(e.target), vp: vp() }, el ? { rect: (({ x, y, width, height }) => [x, y, width, height])(el.getBoundingClientRect()) } : {});
        push('fs', snap());
        setTimeout(() => push('fs', Object.assign({ later: 300 }, snap())), 300);
      }, true);
    }
  });

  // ---- input, attributes of the player ------------------------------------------
  safe('input', () => {
    for (const ev of ['pointermove', 'pointerdown', 'pointerup', 'click', 'dblclick', 'keydown', 'keyup', 'wheel', 'touchstart', 'focusin']) {
      window.addEventListener(ev, (e) => {
        const o = { ev };
        if (e.clientX !== undefined) {
          o.x = Math.round(e.clientX);
          o.y = Math.round(e.clientY);
        }
        if (e.key !== undefined) o.key = e.key;
        if (e.target && e.target.tagName) o.on = elDesc(e.target);
        push('input', o);
      }, true);
    }
  });
  safe('attribute observer', () => {
    const interesting = (name) => name.startsWith('data-') || name === 'aria-label' || name === 'aria-pressed' || name === 'aria-expanded' || name === 'hidden' || name === 'open';
    const mo = new MutationObserver((records) => {
      for (const r of records) {
        if (r.type === 'attributes') {
          if (!interesting(r.attributeName)) continue;
          const t = r.target;
          if (!t.closest || !t.closest('.media-container, [role="dialog"], [data-hero-video]')) continue;
          push('attr', { el: elDesc(t), name: r.attributeName, old: r.oldValue === null ? null : String(r.oldValue).slice(0, 40), v: t.getAttribute(r.attributeName) === null ? null : String(t.getAttribute(r.attributeName)).slice(0, 40) });
        } else {
          for (const n of r.addedNodes) {
            if (n.nodeType !== 1) continue;
            const vs = n.matches && n.matches('video,audio') ? [n] : n.querySelectorAll ? Array.from(n.querySelectorAll('video,audio')) : [];
            for (const v of vs) hookMedia(v);
            const ts = n.matches && n.matches('track') ? [n] : n.querySelectorAll ? Array.from(n.querySelectorAll('track')) : [];
            for (const t of ts) {
              push('create', { what: 'track element', src: String(t.getAttribute('src')).slice(0, 80), kind: t.kind });
              for (const ev of ['load', 'error']) t.addEventListener(ev, () => push('track-ev', { ev: 'element-' + ev, rs: t.readyState, ncues: t.track && t.track.cues ? t.track.cues.length : null, mode: t.track && t.track.mode }));
              if (t.track) hookTrack(t.track);
            }
          }
        }
      }
    });
    mo.observe(document, { subtree: true, childList: true, attributes: true, attributeOldValue: true });
  });

  // ---- the state of the player, for `--record` -------------------------------------
  window.__pstate = () => {
    const v = document.querySelector('video');
    const skin = document.querySelector('.media-container');
    const data = {};
    if (skin) for (const a of skin.attributes) if (a.name.startsWith('data-')) data[a.name] = a.value;
    const vis = (sel) => {
      const e = document.querySelector(sel);
      if (!e) return null;
      const r = e.getBoundingClientRect();
      const s = getComputedStyle(e);
      return { r: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)], op: s.opacity, vis: s.visibility, disp: s.display, data: Array.from(e.attributes).filter((a) => a.name.startsWith('data-')).map((a) => a.name + '=' + a.value).join(' ') };
    };
    return JSON.stringify({
      t: now(),
      video: v && { ct: +v.currentTime.toFixed(3), paused: v.paused, ended: v.ended, rs: v.readyState, ns: v.networkState, dur: v.duration, muted: v.muted, vol: v.volume, rate: v.playbackRate, vw: v.videoWidth, vh: v.videoHeight, src: v.currentSrc.slice(0, 40), buf: ranges(v.buffered), seeking: v.seeking, err: v.error && v.error.code },
      skin: data,
      controls: vis('.video-controls'),
      buffering: vis('.media-buffering-indicator'),
      poster: vis('.media-poster'),
      preview: vis('.media-slider-preview'),
      thumb: vis('.media-slider-thumbnail'),
      thumbImg: (() => {
        const i = document.querySelector('.media-slider-thumbnail-image');
        if (!i) return null;
        const s = getComputedStyle(i);
        return { w: s.width, h: s.height, tr: s.transform, ml: s.marginLeft, mt: s.marginTop, nw: i.naturalWidth, nh: i.naturalHeight, cx: i.getAttribute('crossorigin') };
      })(),
      timeValue: (document.querySelector('.media-time-slider-value') || {}).textContent,
      current: (document.querySelector('.video-controls-current-time-value') || {}).textContent,
      remaining: (document.querySelector('.video-controls-remaining-time-value') || {}).textContent,
      menu: Array.from(document.querySelectorAll('.media-menu-trigger-item, [role="menuitemradio"], [role="menuitem"]')).map((e) => (e.textContent || '').trim().slice(0, 40) + (e.getAttribute('aria-checked') ? ' [' + e.getAttribute('aria-checked') + ']' : '') + (e.hidden ? ' (hidden)' : '')),
      volSlider: vis('.media-volume-slider'),
      statusText: (document.querySelector('.media-status-announcer') || {}).textContent,
      dialogs: Array.from(document.querySelectorAll('[role="alertdialog"], [role="dialog"], dialog, .media-dialog-popup')).map((e) => ({ cls: String(e.className).slice(0, 30), text: (e.textContent || '').trim().slice(0, 120), open: e.matches(':popover-open') || e.open === true })),
      fsEl: elDesc(document.fullscreenElement),
      // M15 step 6a: the focus, the open popovers and the expanded triggers.
      active: elDesc(document.activeElement),
      popovers: Array.from(document.querySelectorAll('[popover]')).filter((e) => e.matches(':popover-open')).map(elDesc),
      expanded: Array.from(document.querySelectorAll('[aria-expanded]')).map((e) => elDesc(e) + '=' + e.getAttribute('aria-expanded')),
      pressed: Array.from(document.querySelectorAll('[aria-pressed]')).map((e) => elDesc(e) + '=' + e.getAttribute('aria-pressed')),
      vp: vp(),
    });
  };
  // The resource timing entries of the media requests (when each segment was
  // asked for and when its answer came: the slow replay's delays show here).
  const resources = () =>
    performance.getEntriesByType('resource')
      .filter((r) => !/\.(js|css|woff2?|svg|png|ico)(\?|$)/.test(r.name))
      .map((r) => ({
        u: r.name.replace(/^https?:\/\/[^/]*/, '').replace(/\?.*$/, '').slice(-40),
        q: r.name.includes('?') ? r.name.slice(r.name.indexOf('?'), r.name.indexOf('?') + 20) : '',
        it: r.initiatorType, s: Math.round(r.startTime), rs: Math.round(r.responseStart), re: Math.round(r.responseEnd),
        b: r.encodedBodySize,
      }));
  window.__plogDump = () => JSON.stringify({ log, counts, features, resources: resources() });
})();
