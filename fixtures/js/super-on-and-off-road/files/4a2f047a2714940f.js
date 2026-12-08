'use strict';

// ---------------------------------------------------------------------------
// Boot and main loop. The game renders into a 480×300 canvas that CSS scales
// up with nearest-neighbour filtering; logic runs on a fixed 60 Hz step.
// ?demo starts straight into a race with the player's truck on autopilot;
// ?records opens the high scores; ?t=<seconds> fast-forwards the game at boot (for
// screenshots); ?track=<n> picks the track; ?watch starts the spectator loop;
// ?phone forces the phone menus; ?fps shows the frame rate. The first track and its cars are built
// behind a loading screen, the other cars a little each frame afterwards, the
// other tracks when picked; the sprites are cached in IndexedDB (?nocache
// skips that).
// ---------------------------------------------------------------------------
(function () {
  const canvas = document.getElementById('screen');
  canvas.width = SCREEN_W;
  canvas.height = SCREEN_H;
  const ctx = canvas.getContext('2d');
  ctx.imageSmoothingEnabled = false;

  function fit() {
    const k = Math.min(innerWidth / SCREEN_W, innerHeight / SCREEN_H);
    // Whole-number scales stay crisp; below 2× use whatever fits.
    const scale = k >= 2 ? Math.floor(k * 4) / 4 : k;
    canvas.style.width = Math.floor(SCREEN_W * scale) + 'px';
    canvas.style.height = Math.floor(SCREEN_H * scale) + 'px';
  }
  addEventListener('resize', fit);
  fit();

  const STEP = 1 / 60;
  let last = 0, acc = 0, toast = null, showFps = false, fps = 60;

  function frame(now) {
    const raw = (now - last) / 1000 || STEP, dt = Math.min(0.1, raw);
    last = now;
    acc += dt;
    Input.poll();
    if (Input.key('KeyN') && !Input.typing) toast = { text: 'SOUND: ' + Sfx.cycle(), t: 1.5 };
    if (Input.key('KeyM') && !Input.typing) toast = { text: 'MUSIC: ' + Music.cycle(), t: 1.5 };
    if (Input.key('KeyL') && !Input.typing) toast = { text: 'LOOKS: ' + Looks.cycle(), t: 1.5 };
    while (acc >= STEP) {
      Game.update(STEP);
      Input.endFrame();
      acc -= STEP;
    }
    // Build the remaining cars in the background, a few milliseconds a frame.
    for (const end = performance.now() + 3; Sprites.pending.length && performance.now() < end;) Sprites.step();
    Sfx.wake();
    Music.update();
    Game.draw(ctx);
    if (showFps) {
      fps += (1 / Math.max(0.001, raw) - fps) * 0.05;
      Render.text(ctx, Math.round(fps) + ' FPS', 4, SCREEN_H - 10, 8, '#80ff80', 'left');
    }
    if (toast && (toast.t -= dt) > 0) Render.text(ctx, toast.text, SCREEN_W / 2, SCREEN_H - 24, 8, '#ffe040');
    if (Sfx.muted) Render.text(ctx, 'SOUND OFF', SCREEN_W - 4, SCREEN_H - 10, 8, '#ff8060', 'right');
    requestAnimationFrame(frame);
  }
  document.addEventListener('visibilitychange', () => { if (document.hidden) Sfx.hide(); });
  // Out of focus on the menus, high scores or results: no sound until it's back.
  addEventListener('blur', () => { if (!(Game.screen instanceof RaceScreen)) Sfx.awayFrom(true); });
  addEventListener('focus', () => Sfx.awayFrom(false));

  // The loading screen: the logo over a spinning tyre.
  function drawLoading(t) {
    ctx.fillStyle = '#101018';
    ctx.fillRect(0, 0, SCREEN_W, SCREEN_H);
    UI.logo(ctx, SCREEN_W / 2, 40);
    const cx = SCREEN_W / 2, cy = 184, r = 18, spin = t * 7;
    ctx.globalAlpha = 0.4;
    Px.disc(ctx, cx + 2, cy + r + 1, r, 2, '#000000');
    ctx.globalAlpha = 1;
    Px.disc(ctx, cx, cy, r, r, '#1a1a1a');
    for (let i = 0; i < 14; i++) {
      const a = spin + i / 14 * Math.PI * 2;
      Px.rect(ctx, cx + Math.cos(a) * (r - 2) - 1.5, cy + Math.sin(a) * (r - 2) - 1.5, 3, 3, '#3a3a3a');
    }
    Px.disc(ctx, cx, cy, 9, 9, '#808890');
    for (let i = 0; i < 5; i++) {
      const a = spin + i / 5 * Math.PI * 2;
      for (let d = 3; d < 9; d++) Px.rect(ctx, cx + Math.cos(a) * d, cy + Math.sin(a) * d, 1, 1, '#c8d0d8');
    }
    Px.disc(ctx, cx, cy, 3, 3, '#404448');
    Render.text(ctx, 'LOADING' + '...'.slice(0, Math.floor(t * 3) % 4), cx - 28, 220, 8, '#ffe040', 'left');
  }

  // Runs a generator of boot work in slices between frames, drawing the
  // loading screen each frame. Yielding 'wait' ends the slice early.
  function load(work) {
    const t0 = performance.now();
    return new Promise(done => {
      function tick(now) {
        drawLoading((now - t0) / 1000);
        const end = performance.now() + 20;
        let r;
        do r = work.next(); while (!r.done && r.value !== 'wait' && performance.now() < end);
        if (r.done) done(); else requestAnimationFrame(tick);
      }
      requestAnimationFrame(tick);
    });
  }

  // ?nocache and ?t= leave IndexedDB alone, and ?t= (screenshots) builds in
  // one go without the loading screen: headless Chrome's virtual time stalls
  // on an open IndexedDB request, and now and then on the sliced loading.
  function* bootWork(useCache, first) {
    let cached = null, ready = !useCache;
    if (useCache) Sprites.loadCache().then(c => { cached = c; ready = true; });
    while (!ready) yield 'wait';
    const vehicle = TRACKS[first].vehicle;
    Sprites.queue(cached, vehicle);
    if (useCache && !cached) Sprites.onDone = () => Sprites.saveCache();
    while (!Sprites.ready(vehicle)) {
      Sprites.step();
      yield;
    }
    Game.tracks[first] = new Track(TRACKS[first]);
  }

  async function boot() {
    Input.init();
    Input.initTouch(canvas);
    Input.onFirstInput = () => Sfx.init();
    Sfx.load();
    Looks.load();
    Profile.load();
    Profile.watch();
    Music.init();
    const params = new URLSearchParams(location.search);
    Input.forcePhone = params.has('phone');
    showFps = params.has('fps');
    Input.touchDrive = Input.phone;
    // ?replay=<id> (or local:<key>): a tab that only plays that replay (the
    // Profile page opens it); its track is the one built.
    const replay = params.has('replay') ? await Replays.open(params.get('replay')) : null;
    const replayTrack = replay && replay.rec ? TRACKS.findIndex(t => t.id === replay.rec.track) : -1;
    // ?track=<n> picks the track (1-based), for testing.
    const first = replayTrack >= 0 ? replayTrack : U.mod((Number(params.get('track')) || 1) - 1, TRACKS.length);
    if (params.has('t')) for (const work = bootWork(false, first); !work.next().done;);
    else await load(bootWork(!params.has('nocache'), first));
    Game.pickTrack(first);
    if (params.has('track')) Game.testTrack = first;   // stays in the game even if switched off
    // ?ghost shows the Time Attack ghost whatever the control panel says, for testing.
    Ghost.forced = params.has('ghost');
    // ?mode=attack (any MODES id) picks the kind of race, for testing.
    Game.loadMode();
    Ghost.loadPick();
    // Replays stay out of IndexedDB where the sprite cache does (?t, ?nocache).
    Replays.on = !params.has('t') && !params.has('nocache');
    if (params.has('mode')) Game.mode = Math.max(0, MODES.findIndex(m => m.id === params.get('mode')));
    const why = { missing: ['REPLAY NOT FOUND', 'IT MAY HAVE BEEN BEATEN SINCE.'],
      track: ['THIS REPLAY IS FOR A TRACK', 'THIS GAME DOESN\'T HAVE.'],
      ghost: ['NO GHOST ON ' + ((replay && replay.track) || 'THIS TRACK'), 'YET: NOBODY HAS SENT A LAP.'],
      version: ['THIS REPLAY WAS DRIVEN ON ANOTHER', 'VERSION OF ' + ((replay && replay.track) || 'THE TRACK') + '.', 'IT CAN\'T BE PLAYED ON THIS ONE.'] };
    Game.screen = replay ? (replay.rec ? new ReplayScreen(replay.rec, Game.track, null) : new NoticeScreen(why[replay.error]))
      : params.has('demo') ? new RaceScreen({ autopilot: true })
      : params.has('records') ? new RecordsScreen()
      : params.has('watch') ? new WatchScreen() : new TitleScreen();
    if (Game.screen.enter) Game.screen.enter();
    Game.fade = 1;
    Game.fadeDir = -1;
    for (let i = 0; i < (Number(params.get('t')) || 0) * 60; i++) Game.update(STEP);
    requestAnimationFrame(t => { last = t; requestAnimationFrame(frame); });
  }

  // Wait for the pixel font so the first frames are not drawn in a fallback.
  ctx.fillStyle = '#000';
  ctx.fillRect(0, 0, SCREEN_W, SCREEN_H);
  const fontReady = document.fonts && document.fonts.load
    ? Promise.race([document.fonts.load('8px "Press Start 2P"'), new Promise(r => setTimeout(r, 2500))])
    : Promise.resolve();
  fontReady.catch(() => {}).then(boot);
})();
