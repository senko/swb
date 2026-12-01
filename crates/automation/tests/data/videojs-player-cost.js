// The init script of the cost measurement of `videojs_player.rs` (M15 step 3c, the ignored test
// `the_costs_of_the_hero_on_the_page_thread`): counts what the page does with the media
// objects, with `performance.now()` times (the page's time since the navigation).
(() => {
  const now = () => performance.now();
  const cost = (window.__cost = {
    t: {},
    appends: [],
    reads: { currentTime: 0, paused: 0, buffered: 0, sourceBufferBuffered: 0, readyState: 0 },
    xhr: [],
  });
  const once = (name) => {
    if (!(name in cost.t)) cost.t[name] = now();
  };
  const isTypeSupported = MediaSource.isTypeSupported;
  MediaSource.isTypeSupported = function (type) {
    once('firstIsTypeSupported');
    return isTypeSupported.call(this, type);
  };
  const addSourceBuffer = MediaSource.prototype.addSourceBuffer;
  MediaSource.prototype.addSourceBuffer = function (type) {
    const buffer = addSourceBuffer.call(this, type);
    buffer.__kind = type.split('/')[0];
    return buffer;
  };
  const appendBuffer = SourceBuffer.prototype.appendBuffer;
  SourceBuffer.prototype.appendBuffer = function (data) {
    const t0 = now();
    try {
      return appendBuffer.call(this, data);
    } finally {
      cost.appends.push({ t: t0, ms: now() - t0, bytes: data.byteLength, kind: this.__kind });
    }
  };
  const count = (proto, name, key) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    Object.defineProperty(proto, name, {
      ...d,
      get() {
        cost.reads[key]++;
        return d.get.call(this);
      },
    });
  };
  count(HTMLMediaElement.prototype, 'currentTime', 'currentTime');
  count(HTMLMediaElement.prototype, 'paused', 'paused');
  count(HTMLMediaElement.prototype, 'buffered', 'buffered');
  count(HTMLMediaElement.prototype, 'readyState', 'readyState');
  count(SourceBuffer.prototype, 'buffered', 'sourceBufferBuffered');
  // The segments: the time from the request to its completion, and to the append that follows.
  const open = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (method, url) {
    if (/\.m4s/.test(url)) {
      const entry = { url: String(url).split('?')[0].split('/').pop(), t0: now() };
      this.addEventListener('loadend', () => {
        entry.end = now();
        entry.bytes = this.response ? this.response.byteLength : 0;
      });
      cost.xhr.push(entry);
    }
    return open.apply(this, arguments);
  };
  document.addEventListener(
    'canplay',
    (e) => {
      if (e.target.tagName === 'VIDEO') once('canplay');
    },
    true,
  );
  document.addEventListener('click', () => once('click'), true);
  document.addEventListener(
    'playing',
    (e) => {
      if (e.target.tagName === 'VIDEO') once('playing');
    },
    true,
  );
})();
