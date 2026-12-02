// The marks of the videojs.org hero in the GUI (M15 step 7a, `swbtools media-gui hero:...`).
//
// An init script (`swb --init-script`, which also works in the window since step 7a): it runs
// before the page's own scripts and writes lines to the console, which swb's log prints at the
// warn level (`RUST_LOG=warn`). The tool reads them from swb's standard error. No call into
// the page is needed, so the same page runs with and without the automation server (a run with
// sound has none).
//
//   swbmark NAME EPOCH_MS PERF_MS JSON
//       an event of the page's `video` (loadstart, loadedmetadata, loadeddata, canplay, play,
//       playing, pause, waiting, seeking, seeked, ended, resize, error, stalled) and the input
//       events `click`, `pointerdown`. EPOCH_MS is `Date.now()` (the tool maps it to the
//       clock of the frame log), PERF_MS `performance.now()` (the time since the navigation:
//       `canplay` is the budget's "navigation to canplay"). JSON: `t` the video's
//       `currentTime`, `rs` its `readyState`, `w` and `h` its `videoWidth` and `videoHeight`,
//       `p` whether it is paused; a click has `x` and `y`.
//   swbrect NAME X Y W H
//       the viewport rectangle (CSS px) of a control that the tool clicks (the first visible
//       element of the selector with the text), written when it changes; `none` after the
//       name when the element is gone or hidden. The poll runs every 250 ms: a menu item
//       exists only while its menu is open. With the automation server the tool stops the
//       timer (`window.__swbPollStop()`) and runs one poll (`window.__swbPoll()`) at a time,
//       only while it waits for a control.
(() => {
  const line = (name, extra) => {
    const v = document.querySelector('video');
    const state = v
      ? {t: Math.round(v.currentTime * 1000) / 1000, rs: v.readyState, w: v.videoWidth,
         h: v.videoHeight, p: v.paused}
      : {};
    Object.assign(state, extra || {});
    console.warn('swbmark ' + name + ' ' + Date.now() + ' ' +
                 Math.round(performance.now() * 10) / 10 + ' ' + JSON.stringify(state));
  };
  const events = ['loadstart', 'loadedmetadata', 'loadeddata', 'canplay', 'play', 'playing',
                  'pause', 'waiting', 'seeking', 'seeked', 'ended', 'resize', 'error', 'stalled'];
  for (const name of events) {
    window.addEventListener(name, (e) => {
      if (e.target && e.target.tagName === 'VIDEO') line(name);
    }, true);
  }
  window.addEventListener('click', (e) => line('click', {x: e.clientX, y: e.clientY}), true);
  window.addEventListener('pointerdown', (e) => line('pointerdown', {x: e.clientX, y: e.clientY}),
                          true);
  window.addEventListener('keydown', (e) => line('keydown', {key: e.key}), true);

  const specs = {
    play: ['.media-play-button', ''],
    slider: ['.media-time-slider', ''],
    settings: ['.media-settings-menu-trigger', ''],
    // The open menu: its items are clipped by it (a long list scrolls in it).
    popup: ['.media-popup-surface:popover-open', ''],
    quality: ['.media-menu-trigger-item', 'Quality'],
    q360: ['[role=menuitemradio]', '360p'],
    q2160: ['[role=menuitemradio]', '2160p'],
    qauto: ['[role=menuitemradio]', 'Auto'],
  };
  const last = {};
  const poll = () => {
    const open = document.querySelectorAll(':popover-open').length;
    if (last.open !== open) {
      last.open = open;
      console.warn('swbstate popovers ' + open);
    }
    for (const [name, [selector, text]] of Object.entries(specs)) {
      let found = 'none';
      // The items of the menus exist only while a menu is open (and this keeps the
      // console lines few: the document's first 1000 go to the log at their level).
      const inMenu = text !== '';
      for (const e of inMenu && !open ? [] : document.querySelectorAll(selector)) {
        if (text && !e.textContent.includes(text)) continue;
        const r = e.getBoundingClientRect();
        if (r.width > 0 && r.height > 0) {
          found = [r.x, r.y, r.width, r.height].map((n) => Math.round(n * 10) / 10).join(' ');
          break;
        }
      }
      if (last[name] !== found) {
        last[name] = found;
        console.warn('swbrect ' + name + ' ' + found);
      }
    }
  };
  const timer = setInterval(poll, 250);
  // A run with the automation server (the silent runs) stops the timer after the load and
  // calls `__swbPoll()` itself while it waits for a control: the poll is a forced layout, and
  // the budgets must not include it (docs/performance.md "The hero's main thread").
  window.__swbPoll = poll;
  window.__swbPollStop = () => clearInterval(timer);
})();
