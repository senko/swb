"""Media Source Extensions, M15 step 7b1 (ADR 0048 sections 4, 5 and 8, the limits of hostile
appends). The pages build their segments in the script (a small fragmented-MP4 writer, `LIB`)
or take the test segments of `fixtures/media/mse/` as base64 text, and append them to a
`SourceBuffer` of a `MediaSource` that a `<video>` plays. Each case sizes its input just past
a limit of section 8; the page checks what the limit does (an `error` event, a
`QuotaExceededError`, a bound on a count) and calls `console.warn` with `mse-fail ...` when it
does not; the cases forbid that text (`forbid_log`) and expect `mse-ok NAME` at the end of the
script, so that a script that hangs or stops fails with `inactive`. The cases that need a
decoder or a `SourceBuffer` are `media_only` (a default build answers `isTypeSupported` with
false and `addSourceBuffer` throws); the ones that touch only the API objects run in both.
`swbtools hostile --swb PATH NAME...` runs them (docs/testing.md "Hostile-page set")."""

import base64

from swbtools import paths
from swbtools.hostile_cases.core import Page, case, doc, virtual_run

LIB = r"""
const W = (m) => console.warn(m);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const b64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const VT = 'video/mp4; codecs="avc1.64001e"';
const AT = 'audio/mp4; codecs="mp4a.40.2"';
const SUPPORTED = (() => { try { return MediaSource.isTypeSupported(VT); } catch (e) { return false; } })();
function fail(m) { W('mse-fail ' + m); }
function check(c, m) { if (!c) fail(m); }
function cat(parts) {
  let n = 0; for (const p of parts) n += p.length;
  const o = new Uint8Array(n); let k = 0;
  for (const p of parts) { o.set(p, k); k += p.length; }
  return o;
}
const be32 = (n) => new Uint8Array([(n >>> 24) & 255, (n >>> 16) & 255, (n >>> 8) & 255, n & 255]);
const tag = (t) => new Uint8Array([t.charCodeAt(0), t.charCodeAt(1), t.charCodeAt(2), t.charCodeAt(3)]);
const zeros = (n) => new Uint8Array(n);
function bx(t, ...p) { const body = cat(p); return cat([be32(body.length + 8), tag(t), body]); }
function full(t, vf, ...p) { return bx(t, be32(vf), ...p); }
// An initialization segment with one H.264 track (id 1) whose `avcC` payload is `cfg`.
function initVideo(cfg = [1, 0x64, 0, 0x1e, 0xff, 0xe0, 0], ts = 90000, w = 320, h = 240) {
  const avc1 = cat([zeros(24), new Uint8Array([w >> 8, w & 255, h >> 8, h & 255]), zeros(50), bx('avcC', new Uint8Array(cfg))]);
  const tkhd = full('tkhd', 3, zeros(8), be32(1), zeros(72));
  const mdhd = full('mdhd', 0, zeros(8), be32(ts), zeros(8));
  const hdlr = full('hdlr', 0, zeros(4), tag('vide'), zeros(13));
  const stsd = full('stsd', 0, be32(1), bx('avc1', avc1));
  const trak = bx('trak', tkhd, bx('mdia', mdhd, hdlr, bx('minf', bx('stbl', stsd))));
  const mvhd = full('mvhd', 0, zeros(8), be32(1000), be32(0), zeros(80));
  const trex = full('trex', 0, be32(1), new Uint8Array([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
  return cat([bx('ftyp', tag('isom'), be32(1), tag('isom'), tag('iso6')), bx('moov', mvhd, trak, bx('mvex', trex))]);
}
// A media segment: `n` frames of `size` bytes and `dur` ticks from `tfdt`; frame i is a key
// frame when `key(i)`. `moofSize` and `mdatSize` replace the sizes in the box headers.
function seg(o = {}) {
  const n = o.n ?? 1, size = o.size ?? 5, dur = o.dur ?? 3000, tfdt = o.tfdt ?? 0;
  const key = o.key ?? ((i) => i === 0);
  const cts = typeof o.cts === 'function' ? o.cts : () => o.cts ?? 0;
  const trunLen = 8 + 4 + 4 + 4 + n * 16;
  const moofLen = 8 + 16 + 8 + 16 + 20 + trunLen;
  const out = new Uint8Array(moofLen + 8 + n * size);
  const dv = new DataView(out.buffer);
  let p = 0;
  const w32 = (v) => { dv.setUint32(p, v >>> 0); p += 4; };
  const wt = (t) => { for (let i = 0; i < 4; i++) out[p++] = t.charCodeAt(i); };
  w32(o.moofSize ?? moofLen); wt('moof');
  w32(16); wt('mfhd'); w32(0); w32(1);
  w32(8 + 16 + 20 + trunLen); wt('traf');
  w32(16); wt('tfhd'); w32(0x020000); w32(1);
  w32(20); wt('tfdt'); w32(0x01000000); w32(Math.floor(tfdt / 4294967296)); w32(tfdt % 4294967296);
  w32(o.trunSize ?? trunLen); wt('trun'); w32(0x01000f01); w32(o.count ?? n); w32(moofLen + 8);
  for (let i = 0; i < n; i++) {
    w32(dur); w32(size); w32(key(i) ? 0x02000000 : 0x01010000); dv.setInt32(p, cts(i)); p += 4;
  }
  w32(o.mdatSize ?? (8 + n * size)); wt('mdat');
  if (size >= 5) for (let i = 0; i < n; i++) { dv.setUint32(p, size - 4); out[p + 4] = 0x65; p += size; }
  return o.cut === undefined ? out : out.subarray(0, o.cut);
}
// The result of one append: 'update', 'error', 'abort', or 'throws NAME'.
function app(sb, data) {
  return new Promise((res) => {
    let r = '?';
    const T = ['update', 'error', 'abort', 'updateend'];
    const on = (e) => { if (e.type === 'updateend') { off(); res(r); } else r = e.type; };
    const off = () => T.forEach((t) => sb.removeEventListener(t, on));
    T.forEach((t) => sb.addEventListener(t, on));
    try { sb.appendBuffer(data); } catch (e) { off(); res('throws ' + e.name); }
  });
}
function rm(sb, a, b) {
  return new Promise((res) => {
    let r = '?';
    const T = ['update', 'error', 'abort', 'updateend'];
    const on = (e) => { if (e.type === 'updateend') { off(); res(r); } else r = e.type; };
    const off = () => T.forEach((t) => sb.removeEventListener(t, on));
    T.forEach((t) => sb.addEventListener(t, on));
    try { sb.remove(a, b); } catch (e) { off(); res('throws ' + e.name); }
  });
}
// A video element on a new `MediaSource`, open.
async function open() {
  const ms = new MediaSource();
  const v = document.createElement('video');
  v.muted = true;
  document.body.append(v);
  v.src = URL.createObjectURL(ms);
  await new Promise((r) => ms.addEventListener('sourceopen', r, { once: true }));
  return { ms, v };
}
// Runs `f` (an async function that returns the text for the log) and ends with
// `mse-ok NAME text`; `media` is false for a function that also runs without MSE.
function run(name, f, media = true) {
  (async () => {
    try {
      if (media && !SUPPORTED) { W('mse-ok ' + name + ' unsupported'); return; }
      const info = await f();
      W('mse-ok ' + name + (info ? ' ' + info : ''));
    } catch (e) { fail(name + ' threw ' + e + ' ' + (e && e.stack)); }
  })();
}
"""


def _fixture(name: str) -> bytes:
    """The bytes of a test file of `fixtures/media/`."""
    return (paths.repo_root() / "fixtures/media" / name).read_bytes()


def _b64(name: str) -> str:
    """The base64 text of a test segment of `fixtures/media/mse/`."""
    return base64.b64encode(_fixture(f"mse/{name}")).decode()


def _page(script: str, files: dict[str, str | bytes] | None = None) -> Page:
    """A page that runs `LIB` and `script`."""
    return Page(doc(f"<script>{LIB}{script}</script>"), files or {})


RUNNING = virtual_run(60_000)
"""Scripts and 60 s of virtual time (appends and events take no virtual time; the cases
that wait use `sleep` and finish long before the end)."""

FORBID = "mse-fail"
"""A page's own check that failed."""


@case(
    "The broken test segments `v-1-badsize`, `v-1-noise` and `v-1-truncated` appended between good "
    "ones while the muted element plays (M15 step 7b1, ADR 0048 sections 2 and 8): the append ends "
    "with an `error` event (or, for the truncated one, the next append does), the element fails "
    "with code 3, the page keeps running; three rounds of each, and a control with good segments "
    "only",
    swb_args=RUNNING,
    expect_log=("mse-ok mse-broken-test-segments", "a media source append failed"),
    forbid_log=FORBID,
    media_only=True,
)
def mse_broken_test_segments() -> Page:
    script = (
        f"const INIT = b64('{_b64('v-init.mp4')}');"
        f"const GOOD = [{','.join(repr(_b64(f'v-{i}.m4s')) for i in (0, 1, 2, 3))}].map(b64);"
        f"const BAD = {{badsize: b64('{_b64('v-1-badsize.m4s')}'),"
        f"noise: b64('{_b64('v-1-noise.m4s')}'),truncated: b64('{_b64('v-1-truncated.m4s')}')}};"
        r"""
run('mse-broken-test-segments', async () => {
  const lines = [];
  for (const kind of ['control', 'badsize', 'noise', 'truncated']) {
    const rounds = [];
    for (let round = 0; round < 3; round++) {
      const { ms, v } = await open();
      const sb = ms.addSourceBuffer(VT);
      const r = [await app(sb, INIT), await app(sb, GOOD[0]), await app(sb, GOOD[1])];
      v.play().catch(() => {});
      await sleep(300);
      r.push(await app(sb, kind === 'control' ? GOOD[2] : BAD[kind]));
      await sleep(100);
      r.push(await app(sb, GOOD[3]));
      await sleep(300);
      rounds.push(r.join(',') + ' error=' + (v.error ? v.error.code : null));
      v.remove();
    }
    check(rounds.every((x) => x === rounds[0]), kind + ' rounds differ: ' + rounds.join(' | '));
    // The control and `badsize` (a moof that claims 16 MiB: it waits and holds the later
    // bytes) end without an error; `noise` fails at its own append, `truncated` at the next.
    const want = {
      control: 'update,update,update,update,update error=null',
      badsize: 'update,update,update,update,update error=null',
      noise: 'update,update,update,error,throws InvalidStateError error=3',
      truncated: 'update,update,update,update,error error=3',
    }[kind];
    check(rounds[0] === want, kind + ': ' + rounds[0] + ' (wanted ' + want + ')');
    lines.push(kind + '=[' + rounds[0] + ']');
  }
  return lines.join(' ');
});
"""
    )
    return _page(script)


@case(
    "Boxes just past the limits of ADR 0048 section 8, each in a new source: a `moof` that claims "
    "16 MiB + 1 and one that claims 4 GiB (with 1 MiB of bytes after the header), a `trun` that "
    "counts more frames than its box holds (1,000,000 and 4,294,967,295), 100,001 frames in one "
    "`moof`, a frame of 16 MiB + 1, an `avcC` of 64 KiB + 1, a `moov` nested 100,000 levels, "
    "and 66 init segments with different `avcC` (65 configurations alive in one track buffer): "
    "each append ends with an `error` event (the page checks `error`, except for the nested "
    "`moov`, where it accepts `update` or `error`: the reader skips unknown boxes whole, without "
    "recursion, so this variant checks only that the append ends), none panics, none allocates "
    "the claimed size",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok mse-hostile-boxes",
        "the bytes of a moov or moof box passes swb's limit",
        "frames of a moof passes swb's limit",
        "the bytes of a frame passes swb's limit",
        "the decoder configuration passes swb's limit",
        "decoder configurations of a track passes swb's limit",
    ),
    forbid_log=FORBID,
    media_only=True,
)
def mse_hostile_boxes() -> Page:
    script = r"""
const INIT = initVideo();
function nested(depth) {
  const out = new Uint8Array(depth * 8), dv = new DataView(out.buffer);
  for (let i = 0; i < depth; i++) { dv.setUint32(i * 8, (depth - i) * 8); out.set(tag('udta'), i * 8 + 4); }
  return out;
}
const cfgs = Array.from({ length: 66 }, (_, i) => [1, 0x64, i, 0x1e, 0xff, 0xe0, 0]);
const variants = {
  'moof-16mib+1': [INIT, cat([seg({ moofSize: (16 << 20) + 1 }), zeros(1 << 20)])],
  'moof-4gib': [INIT, cat([seg({ moofSize: 0xFFFFFFFF }), zeros(1 << 20)])],
  'trun-count-1m': [INIT, seg({ n: 10, count: 1000000 })],
  'trun-count-max': [INIT, seg({ n: 10, count: 0xFFFFFFFF })],
  'moof-frames-100001': [INIT, seg({ n: 100001, size: 5 })],
  'frame-16mib+1': [INIT, seg({ n: 1, size: (16 << 20) + 1 })],
  'avcC-64kib+1': [initVideo([1, 0x64, 0, 0x1e, 0xff, 0xe0, 0].concat(new Array(65537 - 7).fill(0)))],
};
// A `moov` whose last child is a box nested 100,000 levels (the box before it is the real track).
{
  const init = initVideo();
  const deep = nested(100000);
  const dv = new DataView(init.buffer);
  const ftyp = dv.getUint32(0);
  const moovLen = dv.getUint32(ftyp);
  const moov = cat([init.subarray(ftyp, ftyp + moovLen), deep]);
  new DataView(moov.buffer).setUint32(0, moov.length);
  variants['moov-nested'] = [cat([init.subarray(0, ftyp), moov])];
}
variants['configs-66'] = [];
for (let i = 0; i < 66; i++) {
  variants['configs-66'].push(initVideo(cfgs[i]), seg({ tfdt: i * 90000, dur: 90000 }));
}
run('mse-hostile-boxes', async () => {
  const lines = [];
  for (const [name, parts] of Object.entries(variants)) {
    const { ms, v } = await open();
    const sb = ms.addSourceBuffer(VT);
    const r = [];
    for (const p of parts) { r.push(await app(sb, p)); if (r[r.length - 1] !== 'update') break; }
    const last = r[r.length - 1];
    await sleep(50);
    const summary = r.length > 4 ? r.filter((x) => x === 'update').length + 'x update,' + last : r.join(',');
    lines.push(name + '=[' + summary + ' error=' + (v.error ? v.error.code : null) + ']');
    if (name === 'moov-nested') check(last === 'update' || last === 'error', name + ' ' + last);
    else check(last === 'error', name + ' did not fail: ' + summary);
    v.remove();
  }
  return lines.join(' ');
});
"""
    return _page(script)


@case(
    "Boxes that claim more bytes than follow (M15 step 7b1, ADR 0048 sections 2 and 8): an `mdat` "
    "that claims 4 GiB after the 10 frames that it has, and a top-level `free` box that claims "
    "4 GiB, each followed by 16 appends of 8 MiB of zeros (the parser skips the bytes of the "
    "claimed box as they come and holds none of them): every append succeeds, `buffered` keeps "
    "the 10 frames, memory stays far below the bytes appended",
    swb_args=RUNNING,
    expect_log="mse-ok mse-boxes-that-claim-more",
    forbid_log=FORBID,
    media_only=True,
)
def mse_boxes_that_claim_more() -> Page:
    script = r"""
const INIT = initVideo();
run('mse-boxes-that-claim-more', async () => {
  const lines = [];
  const kinds = {
    mdat: seg({ n: 10, size: 1000, mdatSize: 0xFFFFFFFF, dur: 3000 }),
    free: cat([be32(0xFFFFFFFF), tag('free'), zeros(1000)]),
  };
  for (const [name, first] of Object.entries(kinds)) {
    const { ms, v } = await open();
    const sb = ms.addSourceBuffer(VT);
    const r = [await app(sb, INIT), await app(sb, first)];
    const big = zeros(8 << 20);
    for (let i = 0; i < 16; i++) r.push(await app(sb, big));
    const ok = r.every((x) => x === 'update');
    check(ok, name + ': ' + r.join(','));
    const frames = sb.buffered.length ? Math.round((sb.buffered.end(0) - sb.buffered.start(0)) / (3000 / 90000)) : 0;
    check(frames === (name === 'mdat' ? 10 : 0), name + ' frames ' + frames);
    lines.push(name + '=[' + r.length + ' appends, ' + frames + ' frames]');
    v.remove();
  }
  return lines.join(' ');
});
"""
    return _page(script)


@case(
    "A segment that never ends (M15 step 7b1, ADR 0048 sections 5 and 8): a `moof` that claims "
    "16 MiB and gets 1 MiB, then 5,000 appends of one byte each (the page checks only that each "
    "ends with `update`: 5 KB cannot reach the quota of a video buffer); in an audio buffer "
    "(quota 11,830,000 bytes) 1 MiB appends after such a `moof` throw `QuotaExceededError` at "
    "the next append past the quota (the page checks the exception and 10 to 12 MiB accepted: "
    "the held bytes count against the quota); 20 buffers in a row each hold a moof of 16 MiB - 8 "
    "bytes and are dropped: memory stays bounded (the RSS limit)",
    swb_args=RUNNING,
    expect_log="mse-ok mse-segment-that-never-ends",
    forbid_log=FORBID,
    media_only=True,
)
def mse_segment_that_never_ends() -> Page:
    script = (
        f"const AINIT = b64('{_b64('a-init.mp4')}');"
        r"""
const INIT = initVideo();
const claim = (claimed, delivered) => cat([be32(claimed), tag('moof'), zeros(delivered - 8)]);
run('mse-segment-that-never-ends', async () => {
  let { ms, v } = await open();
  let sb = ms.addSourceBuffer(VT);
  check(await app(sb, INIT) === 'update', 'init');
  check(await app(sb, claim(16 << 20, 1 << 20)) === 'update', 'partial moof');
  let ones = 0;
  for (let i = 0; i < 5000; i++) {
    const r = await app(sb, new Uint8Array([0]));
    if (r !== 'update') { fail('one byte ' + i + ': ' + r); break; }
    ones++;
  }
  v.remove();
  ({ ms, v } = await open());
  sb = ms.addSourceBuffer(AT);
  check(await app(sb, AINIT) === 'update', 'audio init');
  check(await app(sb, claim(16 << 20, 1 << 20)) === 'update', 'audio partial moof');
  let accepted = 1, thrown = null;
  for (let i = 0; i < 20; i++) {
    const r = await app(sb, zeros(1 << 20));
    if (r !== 'update') { thrown = r; break; }
    accepted++;
  }
  check(thrown === 'throws QuotaExceededError', 'audio quota: ' + thrown);
  check(accepted >= 10 && accepted <= 12, 'audio accepted ' + accepted + ' MiB');
  v.remove();
  for (let i = 0; i < 20; i++) {
    ({ ms, v } = await open());
    sb = ms.addSourceBuffer(VT);
    const r = [await app(sb, INIT), await app(sb, claim(16 << 20, 8)), await app(sb, zeros((16 << 20) - 16))];
    check(r.every((x) => x === 'update'), 'held ' + i + ': ' + r.join(','));
    ms.removeSourceBuffer(sb);
    v.remove();
  }
  return ones + ' one-byte appends, audio accepted ' + accepted + ' MiB then ' + thrown;
});
"""
    )
    return _page(script)


@case(
    "Appends past the quota in a loop (M15 step 7b1, ADR 0048 section 5): 4 MiB frames in a "
    "video buffer (150 MiB) with the playhead at 0 (nothing can be evicted): `appendBuffer` "
    "throws `QuotaExceededError` after about 37 appends and every later append throws again "
    "without growth; then the same loop with a `remove()` of the oldest half at each "
    "`QuotaExceededError` (400 appends in all succeed); an audio buffer (11,830,000 bytes) with "
    "100 KB frames; memory stays near the quota",
    swb_args=RUNNING,
    expect_log="mse-ok mse-appends-past-the-quota",
    forbid_log=FORBID,
    media_only=True,
)
def mse_appends_past_the_quota() -> Page:
    script = (
        f"const AINIT = b64('{_b64('a-init.mp4')}');"
        r"""
const INIT = initVideo();
// The `tfdt` of a segment made by `seg` sits at byte 60 (high word) and 64 (low word).
const setTfdt = (b, t) => { const dv = new DataView(b.buffer); dv.setUint32(60, Math.floor(t / 4294967296)); dv.setUint32(64, t % 4294967296); };
async function fill(sb, frame, step, max, onQuota) {
  // Appends one frame per segment at t = i * step ticks; `onQuota(i)` runs at a QuotaExceededError.
  let accepted = 0, quotaHits = 0;
  for (let i = 0; accepted < max && i < max + 100; i++) {
    setTfdt(frame, accepted * step);
    const r = await app(sb, frame);
    if (r === 'update') { accepted++; continue; }
    if (r !== 'throws QuotaExceededError') { fail('append ' + i + ': ' + r); break; }
    quotaHits++;
    if (!(await onQuota(accepted))) break;
  }
  return { accepted, quotaHits };
}
run('mse-appends-past-the-quota', async () => {
  let { ms, v } = await open();
  let sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  const frame = seg({ n: 1, size: 4 << 20, dur: 90000 });
  let r = await fill(sb, frame, 90000, 100, async () => false);
  check(r.accepted >= 35 && r.accepted <= 38, 'video accepted ' + r.accepted);
  for (let i = 0; i < 20; i++) check(await app(sb, frame) === 'throws QuotaExceededError', 'a later append did not throw');
  const first = r.accepted;
  v.remove();
  ({ ms, v } = await open());
  sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  let t = 0, removed = 0, total = 0;
  while (total < 400) {
    setTfdt(frame, t * 90000);
    const res = await app(sb, frame);
    if (res === 'update') { t++; total++; continue; }
    if (res !== 'throws QuotaExceededError') { fail('loop append ' + total + ': ' + res); break; }
    const to = removed + 20;
    check(await rm(sb, removed, to) === 'update', 'remove');
    removed = to;
  }
  check(total === 400, 'with remove(): ' + total + ' of 400 appends');
  v.remove();
  ({ ms, v } = await open());
  sb = ms.addSourceBuffer(AT);
  await app(sb, AINIT);
  const audio = seg({ n: 1, size: 100000, dur: 48000 });
  r = await fill(sb, audio, 48000, 1000, async () => false);
  check(r.accepted >= 100 && r.accepted <= 120, 'audio accepted ' + r.accepted);
  return 'video ' + first + ' x 4 MiB, with remove() 400 appends, audio ' + r.accepted + ' x 100 KB';
});
"""
    )
    return _page(script)


@case(
    "33 `SourceBuffer`s in one source and 4,096 in a document (M15 step 7b1, ADR 0048 sections 1, "
    "4 and 8): the 33rd `addSourceBuffer` of a source and the 4,097th of a document throw "
    "`QuotaExceededError`, the count is of the buffers that are not removed (32 added, 32 removed "
    "and 32 added again 100 times work), 129 sources with their elements",
    swb_args=RUNNING,
    expect_log="mse-ok mse-many-source-buffers",
    forbid_log=FORBID,
    media_only=True,
)
def mse_many_source_buffers() -> Page:
    script = r"""
run('mse-many-source-buffers', async () => {
  let { ms, v } = await open();
  const first = [];
  for (let i = 0; i < 32; i++) first.push(ms.addSourceBuffer(VT));
  let name = null;
  try { ms.addSourceBuffer(VT); } catch (e) { name = e.name; }
  check(name === 'QuotaExceededError', '33rd buffer of a source: ' + name);
  check(ms.sourceBuffers.length === 32, 'length ' + ms.sourceBuffers.length);
  for (let round = 0; round < 100; round++) {
    for (const sb of first.splice(0)) ms.removeSourceBuffer(sb);
    for (let i = 0; i < 32; i++) first.push(ms.addSourceBuffer(VT));
  }
  check(ms.sourceBuffers.length === 32, 'length after rounds ' + ms.sourceBuffers.length);
  for (const sb of first) ms.removeSourceBuffer(sb);
  let total = 0, rejected = null;
  const keep = [];
  for (let s = 0; s < 130 && rejected === null; s++) {
    const o = await open();
    keep.push(o);
    for (let i = 0; i < 32; i++) {
      try { o.ms.addSourceBuffer(VT); total++; } catch (e) { rejected = e.name + ' at ' + total; break; }
    }
  }
  check(total === 4096 && rejected === 'QuotaExceededError at 4096', 'document: ' + total + ' ' + rejected);
  return 'per source 32, per document ' + total + ' then ' + rejected;
});
"""
    return _page(script)


@case(
    "Object URLs of `MediaSource` objects (M15 step 7b1, ADR 0048 sections 1 and 8; runs in a "
    "default build too): `URL.createObjectURL` throws `QuotaExceededError` at 16,384 URLs "
    "(`MAX_BLOB_URLS`, shared with Blobs), a revoked URL frees its place (3 rounds of 16,384), "
    "100,000 `MediaSource` objects without a URL, and 70,000 that the page keeps, pass the 65,536 "
    "records (the others stay closed, with a warning). The page checks the URL limit and the "
    "rounds; the bound of 65,536 records is proved by the warning in the log (`expect_log`) "
    "and the memory limit, the page itself only sees that the loops end",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok mse-many-object-urls",
        "a document has too many Blob URLs",
        "more than 65536 MediaSource objects",
    ),
    forbid_log=FORBID,
)
def mse_many_object_urls() -> Page:
    script = r"""
run('mse-many-object-urls', async () => {
  const urls = [];
  let name = null;
  for (let round = 0; round < 3; round++) {
    name = null;
    try { for (let i = 0; i < 20000; i++) urls.push(URL.createObjectURL(new MediaSource())); } catch (e) { name = e.name; }
    check(name === 'QuotaExceededError' && urls.length === 16384, 'round ' + round + ': ' + name + ' ' + urls.length);
    for (const u of urls.splice(0)) URL.revokeObjectURL(u);
  }
  // Loose objects, then objects that the page keeps: records past 65,536 are not made (the log
  // has the warning; an unattached source is `closed` either way, so the page checks no state).
  for (let i = 0; i < 100000; i++) new MediaSource();
  const keep = [];
  for (let i = 0; i < 70000; i++) keep.push(new MediaSource());
  return 'URL limit 16384, 100000 loose sources, ' + keep.length + ' kept';
}, false);
"""
    return _page(script)


@case(
    "66,000 `MediaSource` objects attached one after the other to one `<video>`, each with a URL "
    "that is revoked at once (M15 step 7b1, ADR 0048 notes of step 3a: a record lives as long as "
    "its wrapper, at most 65,536 per document): the records of the replaced sources are freed, "
    "so all 66,000 open; no growth",
    swb_args=RUNNING,
    expect_log="mse-ok mse-many-attached-sources",
    forbid_log=FORBID,
    media_only=True,
)
def mse_many_attached_sources() -> Page:
    script = r"""
run('mse-many-attached-sources', async () => {
  const v = document.createElement('video');
  document.body.append(v);
  let opened = 0, closed = 0;
  for (let i = 0; i < 66000; i++) {
    const ms = new MediaSource();
    const url = URL.createObjectURL(ms);
    v.src = url;
    const state = await new Promise((res) => {
      ms.addEventListener('sourceopen', () => res('open'), { once: true });
      setTimeout(() => res('closed'), 20);
    });
    if (state === 'open') opened++; else closed++;
    URL.revokeObjectURL(url);
  }
  check(opened === 66000, 'opened ' + opened + ', closed ' + closed);
  return opened + ' opened, ' + closed + ' stayed closed';
});
"""
    return _page(script)


@case(
    "Segments of tiny frames (M15 step 7b1, ADR 0048 sections 4 and 8): one append of two `moof` "
    "boxes of 100,000 frames of 5 bytes (200,000 frames, continuation tasks), then appends of "
    "the same until the track buffer passes 1,000,000 frames: the append that would pass the "
    "limit throws `QuotaExceededError` or ends with an `error` event, the frames stay at 1,000,000 "
    "or fewer (the page compares the frames that `buffered` counts with the limit) and memory "
    "stays below the 69 MB that the frames are charged",
    swb_args=RUNNING,
    expect_log="mse-ok mse-tiny-frames",
    forbid_log=FORBID,
    media_only=True,
)
def mse_tiny_frames() -> Page:
    script = r"""
const INIT = initVideo();
const DUR = 3000;
run('mse-tiny-frames', async () => {
  const { ms, v } = await open();
  const sb = ms.addSourceBuffer(VT);
  check(await app(sb, INIT) === 'update', 'init');
  const half = (k) => seg({ n: 100000, size: 5, dur: DUR, tfdt: k * 100000 * DUR, key: (i) => i % 1000 === 0 });
  const results = [];
  let frames = 0;
  for (let k = 0; k < 6; k++) {
    const r = await app(sb, cat([half(2 * k), half(2 * k + 1)]));
    results.push(r);
    if (r === 'update') frames += 200000; else break;
  }
  const end = sb.buffered.length ? sb.buffered.end(sb.buffered.length - 1) : 0;
  const counted = Math.round(end / (DUR / 90000));
  check(results.slice(0, 5).every((x) => x === 'update'), 'first five: ' + results.join(','));
  check(results[5] !== 'update', 'the sixth append (frames 1,000,001 to 1,200,000) went in: ' + results.join(','));
  check(counted <= 1000000, 'frames ' + counted + ' are more than the limit of 1,000,000');
  check(counted >= 1000000, 'frames ' + counted + ' are fewer than the five appends that fit');
  return results.join(',') + ' buffered end ' + end.toFixed(1) + ' s = ' + counted + ' frames';
});
"""
    return _page(script)


@case(
    "The worst overlap (M15 step 7b1, ADR 0048 sections 4 and 8): 200,000 one-frame GOPs in one "
    "range, then one append of 100,000 key frames that each replace one of them and recompute "
    "the range; the work limit of 1,000,000,000 steps ends it with an append error within "
    "about 10 s of work (125 million steps a second measured; the in-crate tests use a cap of "
    "100 million), the page keeps running",
    time_limit_s=20,
    swb_args=RUNNING,
    expect_log=(
        "mse-ok mse-worst-overlap",
        "a media source append failed: the work of an append passes swb's limit",
    ),
    forbid_log=FORBID,
    media_only=True,
)
def mse_worst_overlap() -> Page:
    script = r"""
const INIT = initVideo();
const DUR = 1024;
run('mse-worst-overlap', async () => {
  const { ms, v } = await open();
  const sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  const keys = (k, n) => seg({ n, size: 5, dur: DUR, tfdt: k * DUR, key: () => true });
  check(await app(sb, keys(0, 100000)) === 'update', 'first 100,000');
  check(await app(sb, keys(100000, 100000)) === 'update', 'second 100,000');
  check(sb.buffered.length === 1, 'one range, got ' + sb.buffered.length);
  const r = await app(sb, keys(50000, 100000));
  check(r === 'error', 'the overlapping append: ' + r);
  await sleep(10);
  return 'overlap append ended with ' + r + ', video.error=' + (v.error ? v.error.code : null);
});
"""
    return _page(script)


@case(
    "Time stamps at the extremes (M15 step 7b1, ADR 0048 sections 3 and 8): `timestampOffset` of "
    "NaN, Infinity and -Infinity throws `TypeError`; an offset of 1e300 or -1e300, one just "
    "past 2^53 microseconds (9007199255 s), a `tfdt` of 2^60 ticks and one near 2^53 us each "
    "end the append with an `error` event; the ones just inside (9007199254 s, -9007199254 s, "
    "a `tfdt` of 8e14 ticks) go in; `appendWindowStart` and `appendWindowEnd` of NaN, "
    "negative values, 0, Infinity, 5e-324 and 1.8e308 throw or drop the frames, never fail",
    swb_args=RUNNING,
    expect_log=("mse-ok mse-time-extremes", "a time stamp is out of range"),
    forbid_log=FORBID,
    media_only=True,
)
def mse_time_extremes() -> Page:
    script = r"""
const INIT = initVideo();
async function fresh() {
  const { ms, v } = await open();
  const sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  return { ms, v, sb };
}
const setter = (sb, prop, val) => { try { sb[prop] = val; return 'ok'; } catch (e) { return e.name; } };
run('mse-time-extremes', async () => {
  const out = [];
  let { v, sb } = await fresh();
  for (const bad of [NaN, Infinity, -Infinity]) check(setter(sb, 'timestampOffset', bad) === 'TypeError', 'timestampOffset ' + bad);
  v.remove();
  const frames = seg({ n: 10, size: 5, dur: 3000 });
  const offsets = [[1e300, 'error'], [-1e300, 'error'], [9007199255, 'error'], [-9007199255, 'error'], [9007199254, 'update'], [-9007199254, 'update']];
  for (const [offset, want] of offsets) {
    ({ v, sb } = await fresh());
    check(setter(sb, 'timestampOffset', offset) === 'ok', 'offset ' + offset + ' was refused');
    const r = await app(sb, frames);
    check(r === want, 'offset ' + offset + ': ' + r + ' (wanted ' + want + ')');
    out.push('offset ' + offset + '=' + r);
    v.remove();
  }
  for (const [tfdt, want] of [[2 ** 60, 'error'], [8e14, 'update'], [1e15, 'error']]) {
    ({ v, sb } = await fresh());
    const r = await app(sb, seg({ n: 10, size: 5, dur: 3000, tfdt }));
    check(r === want, 'tfdt ' + tfdt + ': ' + r + ' (wanted ' + want + ')');
    out.push('tfdt ' + tfdt + '=' + r);
    v.remove();
  }
  // The append window.
  ({ v, sb } = await fresh());
  check(setter(sb, 'appendWindowEnd', 0) === 'TypeError', 'end 0');
  check(setter(sb, 'appendWindowEnd', NaN) === 'TypeError', 'end NaN');
  check(setter(sb, 'appendWindowEnd', -1) === 'TypeError', 'end -1');
  check(setter(sb, 'appendWindowStart', Infinity) === 'TypeError', 'start Infinity');
  check(setter(sb, 'appendWindowStart', -1) === 'TypeError', 'start -1');
  check(setter(sb, 'appendWindowStart', NaN) === 'TypeError', 'start NaN');
  check(setter(sb, 'appendWindowEnd', Number.MIN_VALUE) === 'ok', 'end 5e-324');
  let r = await app(sb, frames);
  check(r === 'update' && sb.buffered.length === 0, 'window end 5e-324: ' + r + ' ' + sb.buffered.length);
  check(setter(sb, 'appendWindowEnd', Infinity) === 'ok', 'end Infinity');
  check(setter(sb, 'appendWindowStart', Number.MAX_VALUE) === 'ok', 'start 1.8e308');
  r = await app(sb, frames);
  check(r === 'update' && sb.buffered.length === 0, 'window start 1.8e308: ' + r + ' ' + sb.buffered.length);
  check(setter(sb, 'appendWindowStart', 1e300) === 'ok', 'start 1e300');
  check(setter(sb, 'appendWindowEnd', Number.MAX_VALUE) === 'ok', 'end 1.8e308');
  r = await app(sb, frames);
  check(r === 'update' && sb.buffered.length === 0, 'window 1e300 to 1.8e308: ' + r);
  check(await rm(sb, 1e300, Infinity) === 'update', 'remove(1e300, Infinity)');
  check(await rm(sb, 0, 1e300) === 'update', 'remove(0, 1e300)');
  for (const [a, b] of [[NaN, 1], [-1, 1], [1, 0], [0, NaN]]) {
    let name = null;
    try { sb.remove(a, b); } catch (e) { name = e.name; }
    check(name === 'TypeError', 'remove(' + a + ', ' + b + '): ' + name);
  }
  return out.join(' ');
});
"""
    return _page(script)


@case(
    "A `remove()` that splits ranges past 4,096 (M15 step 7b1, ADR 0048 sections 3 and 8): 15,000 "
    "key frames, then 5,000 awaited `remove()` calls that each take out two of every three "
    "frames, which leaves 5,000 ranges (swb does not refuse a `remove()`; Chromium has no "
    "limit); an append that would add a range then ends with an `error` event; `remove(0, "
    "Infinity)` clears the buffer",
    swb_args=RUNNING,
    expect_log=(
        "mse-ok mse-remove-splits-ranges",
        "ranges of a track buffer passes swb's limit",
    ),
    forbid_log=FORBID,
    media_only=True,
)
def mse_remove_splits_ranges() -> Page:
    script = r"""
const INIT = initVideo();
const DUR = 3000, F = DUR / 90000;
run('mse-remove-splits-ranges', async () => {
  const { ms, v } = await open();
  const sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  const N = 15000;
  check(await app(sb, seg({ n: N, size: 5, dur: DUR, key: () => true })) === 'update', 'append');
  let removes = 0;
  for (let k = 0; k < N / 3; k++) {
    const r = await rm(sb, (3 * k + 1) * F - 0.0001, (3 * k + 3) * F - 0.0001);
    if (r !== 'update') { fail('remove ' + k + ': ' + r); break; }
    removes++;
  }
  const ranges = sb.buffered.length;
  check(ranges > 4096, 'ranges ' + ranges);
  const far = await app(sb, seg({ n: 1, size: 5, dur: DUR, tfdt: 90000 * 100000, key: () => true }));
  check(far === 'error', 'an append that adds a range: ' + far);
  return removes + ' removes, ' + ranges + ' ranges, then the append ' + far;
});
"""
    return _page(script)


def _good_segments() -> str:
    """The script constants `INIT` and `GOOD` (the test segments `v-init` and `v-0` to `v-3`)."""
    return (
        f"const INIT = b64('{_b64('v-init.mp4')}');"
        f"const GOOD = [{','.join(repr(_b64(f'v-{i}.m4s')) for i in (0, 1, 2, 3))}].map(b64);"
    )


@case(
    "A loop of 350 lifecycles of a playing source with calls while an append is in flight (M15 "
    "step 7b1, ADR 0048 section 4): `endOfStream()` (throws `InvalidStateError`), `abort()`, "
    "`removeSourceBuffer()`, `removeAttribute('src')` with `load()`, a replaced `src`, "
    "`remove()` of the element, `endOfStream()` and a reopening append, each 50 times; the "
    "page keeps running, no call throws anything but `InvalidStateError`",
    swb_args=RUNNING,
    expect_log="mse-ok mse-lifecycle-loop",
    forbid_log=FORBID,
    media_only=True,
)
def mse_lifecycle_loop() -> Page:
    script = (
        _good_segments()
        + r"""
const once = (t, type) => new Promise((res) => { const timer = setTimeout(() => res('timeout'), 2000); t.addEventListener(type, () => { clearTimeout(timer); res(type); }, { once: true }); });
const tryIt = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
run('mse-lifecycle-loop', async () => {
  const seen = {};
  const note = (k, v) => { const key = k + ':' + v; seen[key] = (seen[key] || 0) + 1; };
  for (let round = 0; round < 350; round++) {
    const kind = round % 7;
    const { ms, v } = await open();
    const sb = ms.addSourceBuffer(VT);
    await app(sb, INIT);
    v.play().catch(() => {});
    switch (kind) {
      case 0:
        sb.appendBuffer(GOOD[0]);
        note('eos-while-updating', tryIt(() => ms.endOfStream()));
        note('updateend', await once(sb, 'updateend'));
        break;
      case 1:
        sb.appendBuffer(GOOD[0]);
        sb.abort();
        note('abort', await once(sb, 'updateend'));
        note('append', await app(sb, GOOD[0]));
        note('eos', tryIt(() => ms.endOfStream()));
        await sleep(10);
        note('reopen', await app(sb, GOOD[1]));
        break;
      case 2:
        sb.appendBuffer(GOOD[0]);
        note('remove-buffer', tryIt(() => ms.removeSourceBuffer(sb)));
        note('append-removed', tryIt(() => sb.appendBuffer(GOOD[1])));
        break;
      case 3:
        sb.appendBuffer(GOOD[0]);
        v.removeAttribute('src');
        v.load();
        await sleep(20);
        note('detached', ms.readyState);
        note('append-detached', tryIt(() => sb.appendBuffer(GOOD[1])));
        break;
      case 4:
        note('append', await app(sb, GOOD[0]));
        v.src = URL.createObjectURL(new MediaSource());
        await sleep(20);
        note('replaced', ms.readyState);
        break;
      case 5:
        sb.appendBuffer(GOOD[0]);
        v.remove();
        await sleep(20);
        note('removed-element', ms.readyState);
        break;
      default:
        sb.appendBuffer(GOOD[0]);
        note('eos-error-while-updating', tryIt(() => ms.endOfStream('network')));
        await once(sb, 'updateend');
        note('eos-network', tryIt(() => ms.endOfStream('network')));
        await sleep(10);
        note('duration', tryIt(() => { ms.duration = 5; }));
    }
    await sleep(30);
    v.remove();
  }
  const bad = Object.keys(seen).filter((k) => /:(TypeError|NotSupportedError|QuotaExceededError|timeout)$/.test(k));
  check(bad.length === 0, 'unexpected results: ' + bad.join(' '));
  return Object.entries(seen).map(([k, n]) => k + '=' + n).join(' ');
});
"""
    )
    return _page(script)


@case(
    "A video that plays from a source and is removed from the document (M15 step 7b1, ADR 0048 "
    "section 7): the element goes out of the document in its own `updateend`, `timeupdate` and "
    "`playing` listeners while 80 appends of the four test segments go on (each shifted by "
    "`timestampOffset`), comes back, and goes again; the detached element and its source "
    "buffer stay usable, nothing panics",
    swb_args=RUNNING,
    expect_log="mse-ok mse-element-removed-while-playing",
    forbid_log=FORBID,
    media_only=True,
)
def mse_element_removed_while_playing() -> Page:
    script = (
        _good_segments()
        + r"""
run('mse-element-removed-while-playing', async () => {
  const { ms, v } = await open();
  const sb = ms.addSourceBuffer(VT);
  await app(sb, INIT);
  await app(sb, GOOD[0]);
  let removals = 0;
  const drop = () => { if (v.isConnected && removals < 40) { removals++; v.remove(); } };
  v.addEventListener('playing', drop);
  v.addEventListener('timeupdate', () => { if (removals % 2 === 0) drop(); });
  sb.addEventListener('updateend', () => { if (removals % 3 === 1) drop(); });
  v.play().catch(() => {});
  const results = [];
  for (let i = 0; i < 80; i++) {
    sb.timestampOffset = Math.floor(i / 4) * 4;
    results.push(await app(sb, GOOD[i % 4]));
    if (i % 5 === 4 && !v.isConnected) { document.body.append(v); v.play().catch(() => {}); }
    await sleep(50);
  }
  check(removals > 0, 'the element was never removed');
  const bad = results.filter((x) => x !== 'update');
  check(bad.length === 0, 'appends: ' + bad.join(','));
  return removals + ' removals, 80 appends, buffered ' + sb.buffered.length + ' ranges';
});
"""
    )
    return _page(script)


# END OF CASES
