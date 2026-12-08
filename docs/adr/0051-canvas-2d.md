# ADR 0051: Canvas 2D

- Status: accepted (2026-12-08)
- Date: 2026-12-08

## Context

Target 12 (iso3200.net/super-on-and-off-road, M18) is a racing game that
draws everything into one 480 x 300 `<canvas>` with the Canvas 2D API and
scales it to the window with `image-rendering: pixelated`. Until M18 swb had
no Canvas 2D: `getContext('2d')` returned `null` (M12). The game's loading
makes 3.4 million `fillRect` calls, each after a `fillStyle` set of a hex
string; a race frame makes about 1,200 `fillRect`, 700 `globalAlpha` sets,
50 `drawImage` calls (four with `lighter`, `multiply`, `screen` and
`destination-out`), 16 `fillText`, paths, clips and gradients (M18 plan,
"Step 1 results").

Step 1 measured Chromium 148's rules: 105 probe cases in
`tools/probes/canvas-2d.json` with byte-exact answers in
`crates/engine/tests/data/canvas-2d.json` (step 1 notes, section 3). This
ADR records the structure of Canvas 2D in swb, the arithmetic that gives
Chromium's bytes, the rendering of a canvas, the limits, and the order of
the later steps. Step 2a (this ADR's first implementation) has the state,
`fillRect`, `clearRect`, the composite operations, the pixel transfers, the
canvas element in rendering and `image-rendering`.

## Decisions

### 1. Where the bitmap and the state live: the crate `swb-canvas`

A new crate, `crates/canvas` (`swb-canvas`), holds `Canvas`: the bitmap and
the drawing state of one canvas element with its 2D context, and every
drawing operation. It depends on `tiny-skia` (the bitmap type) and `log`
only: no DOM, no script engine, no style. So the arithmetic is tested
without JavaScript (its unit tests run all 26 composite tables of the probe
answers through the canvas), and the dependency rules hold:

- `web` (the bindings) converts a script's arguments and calls `Canvas`;
- `engine` makes the canvases (`EngineHost::new_canvas`), keeps them by
  element in its document state (`document/canvases.rs`) and gives their
  bitmaps to paint as images;
- `paint` knows nothing of canvases: a canvas is the image of its node.

The canvas object is shared: `Rc<RefCell<Canvas>>`, held by the engine's
table (to paint it) and by the script's context object (its host data), so
that a draw goes from the generated glue to the canvas with no look-up by
node, and a context of a canvas in another document draws into its own
canvas. A module of `web` would have made the engine ask the script runtime
for the pixels before each frame (the runtime is lent during tasks, and a
page has several runtimes); a module of `engine` would not be callable by
the bindings (`web` does not depend on `engine`).

The colors come from swb's CSS color parser through `swb_style`
(`parse_canvas_color`, `canvas_color_parts`, `canvas_color_text`): the
bindings resolve a color to straight 8-bit RGBA and keep the text of a
color that serializes in its own form (`color()`, `lab()`, mixes);
`swb-canvas` stores what it gets.

### 2. The interface

`crates/web/idl/canvas.idl` has `CanvasRenderingContext2D` copied from the
HTML standard with its mixins, cut to the members of the steps done (a
member that is not there does not exist for scripts, ADR 0028 section 5).
Step 2a: `canvas`, `getContextAttributes()` (with Chromium's
`toneMapping`), `save`, `restore`, `reset`, `isContextLost`, the transform
methods (`setTransform` with six numbers or a `DOMMatrix2DInit`,
`getTransform` as a new 2D `DOMMatrix`), `globalAlpha`,
`globalCompositeOperation`, `imageSmoothingEnabled`,
`imageSmoothingQuality`, `fillStyle`, `clearRect`, `fillRect`,
`createImageData` (both forms), `getImageData`, `putImageData` (3 and 7
arguments). One member of step 2b is there already: `drawImage` checks its
argument count (3, 5 or 9 and more, else `TypeError`) and draws nothing, so
that a script that draws images (the composite probes, the game) runs on.

- `getContext('2d')` makes the context at the first call and keeps it in
  the element's side table (`Slot::Canvas2d`): the same object on every
  call, also with other options. Other ids return `null` (no WebGL,
  `bitmaprenderer` or `OffscreenCanvas` in M18); with a 2D context the
  WebGL ids do not fire `webglcontextcreationerror`.
- `{alpha: false}` makes an opaque canvas (opaque black; `clearRect` clears
  to opaque black).
- Setting `width` or `height`, also to the old value and also with
  `setAttribute` or `removeAttribute`, resets the bitmap and the state
  (`canvas_2d::size_attribute_changed`, called from the attribute change
  steps of `dom/attrs.rs`). The layout reads the size from the attributes,
  as before.
- `fillStyle` is `[SwbCustom]`: a short Latin-1 string is copied to the
  stack; a hex color (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`) is parsed
  there, another string comes from the context's cache of parsed strings
  (256 entries); so the setter allocates nothing in the game's form. An
  invalid string keeps the old value; a Symbol throws; another value is
  converted with `ToString`. `currentcolor` is the canvas element's `color`
  at the time of the set (black without a style).
- The type of `fillStyle` is `DOMString` until step 3 adds gradients and
  patterns (the standard's union).

### 3. Pixel format and library

The bitmap is premultiplied 8-bit RGBA in a `tiny_skia::Pixmap` behind an
`Arc` (Chromium's results show premultiplied 8-bit storage:
`rgba(10,20,30,0.002)` reads back `00000001`). A frame takes a snapshot by
cloning the `Arc`; the next draw copies the pixels (`Arc::make_mut`) only
while a frame holds the old ones, so a loop of draws between two frames
copies nothing and a frame costs one copy of a changed canvas.

tiny-skia is used for the storage and, in paint, to draw the canvas as an
image. The canvas blends with its own code: Chromium's bytes come from three
different kinds of arithmetic (section 4: a shifted `source-over`, integer
products rounded in two ways, and `f32`), which one blend pipeline does
not give; tiny-skia's blend modes were not compared cell by cell. Its
source code was not read (ADR 0021).

### 4. Chromium's arithmetic (measured, fitted to the probe answers)

- **Premultiply** (`putImageData`, the fill color): `round(c * a / 255)`,
  halves up.
- **Unpremultiply** (`getImageData`): in `f32`,
  `c * (1/255) * (1 / (a * (1/255))) * 255`, rounded to even. A value
  exactly between two levels goes either way by the rounding of the `f32`
  steps (`(15, 30)` gives 127, `(1, 2)` gives 128); this matches all 4 x 256
  round trips of the answers.
- **The source of a fill**: the alpha is `round(globalAlpha * a)` in `f32`
  (alpha 0.3 gives 77).
- **Composite operations**, three families (`swb_canvas::composite`; all 26
  `fill` tables equal but one cell):
  - `source-over`: `S + (D * (256 - Sa)) >> 8` (`S` premultiplied, rounded);
    with a partial coverage `c` the source is first scaled by
    `(c + 1) / 256`, shifted.
  - The other Porter-Duff operators and the separable modes without a
    division: integer arithmetic; a sum of products divided by 255 as
    `(x + 255) >> 8`; the single product of `source-in`, `source-out`,
    `destination-over`, `destination-in`, `destination-out` and `screen`
    rounded exactly; the alpha of a blend mode `Sa + Da * (255 - Sa) / 255`.
  - `color-dodge`, `color-burn`, `soft-light`, `hue`, `saturation`,
    `color`, `luminosity`: `f32` with the source premultiplied in float,
    results rounded to even, the luminance with fused multiply-adds (the
    formulas of Compositing and Blending Level 1 in premultiplied form). One
    cell of `color-dodge` differs (224.49 becomes 225 in Chromium: an
    approximate reciprocal, whose result depends on the CPU).
  - The operations that are not bounded by the source (`source-in`,
    `source-out`, `destination-in`, `destination-atop`, `copy`) clear the
    destination outside the shape (the clip of step 3 will bound this).
    Each of them gives transparent black for a transparent source over any
    destination pixel (a unit test checks it), so the pixels outside the
    shape's bounds are cleared with a plain fill of zeros, and only the
    pixels inside the bounds go through the per-pixel blend (a unit test
    compares the result with a per-pixel pass over the whole bitmap). The
    work of such a draw is the whole bitmap, counted in the work budget
    (section 7).
- **The coverage of an axis-aligned `fillRect`**: the rectangle is clipped
  to the bitmap; along each axis a pixel that one edge cuts has
  `floor(f * 256)` (at most 255) of its covered fraction `f`, a pixel that
  both edges cut `floor(f * 256) - 1`, the others 255; a pixel's coverage is
  the product of its column's and row's divided by 255, truncated. All
  values of the probes are equal (`(0.1, 0.1, 0.8, 0.8)` gives 161).
- **A rotated or sheared `fillRect`**: the exact area of each pixel inside
  the transformed rectangle, `floor(area * 256)`. Chromium's anti-aliasing
  differs by up to 38 levels at edges (the test compares those keys within
  40); tiny-skia's differed by up to about 100.
- **`clearRect`**: the edges rounded half up to whole pixels, no
  anti-aliasing (under a rotation: the pixels whose centers are inside),
  whatever the global alpha and the composite operation.
- **The fast path** of the game's form (whole pixels, an opaque color,
  `source-over`, an integer translation or none): the premultiplied color is
  copied into the rows.

### 5. The state and the transform

`DrawState` is what `save()` keeps: the fill style, `globalAlpha`, the
composite operation, smoothing and its quality, the transform (step 3 adds
the clip, step 4 the text state; the path is not part of it). The transform
is an `f64` affine matrix; non-finite arguments are ignored, a singular
matrix draws nothing, and so does a matrix whose product overflowed to a
non-finite number (`translate(1e308, 1e308)` twice; Chromium's result is
not measured, no probe case has it; `getTransform()` then gives the
non-finite numbers). The matrix stays until `setTransform`, `restore` or
`reset` replaces it, and the same goes for a rectangle whose device corner
is NaN, for example `x + w` overflowing under a matrix with a zero: it
covers nothing, `fillRect` and `clearRect` alike. `rotate` gives exact
zeros at quarter turns (Chromium's
`getTransform()` after `rotate(Math.PI / 2)` is `[0, 1, -1, 0]`), and a
rotation too small to move a corner by a 256th of a pixel fills as
axis-aligned (`rotate(1e-9)` fills whole pixels in Chromium).

### 6. The canvas element in rendering

- Layout makes a canvas (with scripting on) a replaced box whose content is
  the image of its node (`BoxContent::Image`), so paint draws it as an
  `<img>`: placed with `object-fit` and `object-position`, clipped to the
  content box. A canvas without a context (or without a bitmap) has no image
  and paints nothing (transparent).
- Before each render (`Page::render`, `render_update`, `render_regions`,
  screenshots), `DocumentState::sync_canvas_images` gives the document's
  images a snapshot of each connected canvas whose bitmap changed. The new
  image bumps the content generation of the node's image (ADR 0047 section
  9, ADR 0044 section 18): the display list does not change, the damage of
  the frame is the canvas's box, and the region raster draws only it; no
  style or layout work runs. A canvas outside the document keeps its flag
  until it is connected.
- `Page::frame_outdated` is true after a draw (the documents' shared flag,
  `swb_canvas::DocumentCanvasState::changed`), so the GUI's loop requests a frame after
  a task that drew; a draw on a canvas outside the document makes no frame
  after the first.
- `image-rendering` (CSS Images 3 §7.6) is an inherited keyword property
  with the values that Chromium accepts: `auto`, `pixelated`, `crisp-edges`,
  `-webkit-optimize-contrast` (`smooth`, `high-quality` and the SVG names are
  invalid in Chromium 148). `pixelated` and `crisp-edges` draw an image (a
  canvas, an `<img>`, a video poster, a background image) by the nearest
  source pixel at the center of each device pixel, without the reduced
  levels of large reductions; the samples move by 1/1024 of a source pixel
  to the upper left, because Chromium shows the upper-left pixel for a
  center exactly on an edge at most measured points (scale 2.5: device
  pixel 2 shows source pixel 0). `auto` stays bilinear.

### 7. Limits (what a page past them sees)

- A bitmap has at most 32,767 px per side (Chromium's limit) and 64 Mi
  pixels (256 MiB); the bitmaps of all canvases of a document at most 512
  MiB (`swb_canvas::DocumentCanvasState`). A canvas past a limit has no
  bitmap: it draws nothing, `getImageData` reads transparent black, and it
  paints transparent; swb logs a warning. Chromium's limits differ (a larger
  area, and canvases are collected); the game holds about 954 canvases, most
  of them small sprites.
- The memory that the budget does not count: the copy that the next draw
  makes while a frame still holds the old snapshot (section 3; one copy per
  canvas that a frame shows, until the next sync replaces the snapshot that
  the renderer's images hold), and the buffers of
  `getImageData` and `createImageData` (the script heap's limit bounds them,
  `Runtime::array_buffer_fits`). The worst case is a document at its budget
  of 512 MiB with every canvas copied once (another 512 MiB) plus the heap
  limit's worth of image buffers. A held snapshot is not counted because the
  canvas cannot tell when the frame drops it.
- The work of one call is bounded by the bitmap (a fill touches at most its
  pixels; an unbounded composite operation the whole bitmap), and the work
  of one task by a budget: `TASK_PIXELS` = 2^28 pixels (about 3 s of the
  slowest draw at 10 ns per pixel). Each draw counts the pixels it touches:
  the rectangle of `fillRect` and `clearRect` (its bounds under a rotation,
  which also allocates a coverage map of that size), the whole bitmap for an
  unbounded operation (also when its shape is empty: the operation still
  clears the bitmap), the part of the bitmap that `putImageData` writes or
  `getImageData` reads. Past the budget the draws of the task do nothing
  (`getImageData` reads transparent black), and swb logs a warning once for
  the document; the call that crosses the limit still runs, so one draw (at
  most one bitmap) goes past it. A new task resets the count
  (`Runtime::task` calls `EngineHost::begin_task`), and so does each frame
  (`sync_canvas_images`), so a document that a script draws into from
  another document's task does not stay without work. The numbers: the game
  does about 1.2 million pixels of fills and 1.2 million of `drawImage` per
  frame (2.4 million, about 1 % of the budget) and 3.4 million `fillRect`
  calls of a few pixels in its load task (about 1 to 10 % of it); a loop of
  `copy` fills on an 8,192 x 8,192 canvas ends after 4 calls (0.15 s, the
  hostile case `canvas-copy-loop`), a loop of rotated fills that cover it
  after about 4 calls (1.3 s, `canvas-rotated-fill-loop`). The pixels of an
  unbounded draw outside the shape are cleared with a plain fill of zeros,
  not blended (section 4).
- `getImageData` and `createImageData` throw Chromium's `RangeError` when
  the script heap cannot hold the image (`Runtime::array_buffer_fits`),
  before any allocation: `50000 x 50000` throws at once, `4096 x 4096`
  works.
- The save stack holds 262,144 states; further `save()` calls are counted
  and change nothing, and their `restore()` calls pop nothing.
- Canvases live as long as their document (nodes are never freed, ADR 0028
  section 16); the document's budget bounds them.

### 8. The cost

Measured with the release build, a page with a 480 x 300 canvas and a loop
of 1,000,000 iterations, timed in the page with `performance.now()` (real
clock), M18 step 2a:

| Loop body | Time |
|---|---|
| `fillStyle` = one of 200 hex strings, `fillRect(x, y, 1, 1)` | 218 ms (0.22 µs per pair) |
| the same on a plain object with an empty method | 120 ms |
| `fillRect(x, y, 1, 1)` alone | 133 ms |
| `fillStyle` = a hex string alone | 93 ms |
| `fillStyle = 'rgba(1,2,3,0.5)'` (the cache) and `fillRect` | 228 ms |

So the bindings and the canvas add about 0.1 µs per pair to the
interpreter's loop; the game's 3.4 million pairs cost about 0.75 s of
script time in swb.

### 9. The order of the later steps

- **2b `drawImage`**: canvas and image sources, the three forms,
  `imageSmoothingEnabled` (nearest, rounded half up) and the bilinear and
  `high` filters, the source copied when it is the destination; the
  composite operations of an image source (the `image` tables of the
  answers: the `u8` source of the float family).
- **3 paths, `clip` and gradients**: a path coverage replaces the
  rectangle's in `swb_canvas` (the exact-area coverage of section 4 is the
  start; Chromium's supersampling differs at edges), the clip joins the
  drawing state as a coverage mask that every draw multiplies in (and that
  bounds the unbounded operations), and `fillStyle` gets the union type.
- **4 text and `document.fonts`**: `font`, `textAlign`, `textBaseline` in
  the state, `fillText` with swb's text stack and the document's web fonts.

### 10. Tests

- `swb-canvas` unit tests: the composite tables, the round trips, the
  coverage rules, the transfers, the state, the limits.
- `crates/engine/tests/canvas_2d.rs`: the 105 cases of the probe file with
  Chromium's answers, key by key, with the departures by step and reason
  (a departure that is equal now fails the test).
- `crates/engine/tests/damage_oracle.rs`, `a_canvas_that_changes`: the
  damage of each frame after a draw is the canvas's box and the region
  raster equals a full render.
- The hostile-page set, module `canvas` (section 7).

### Departures (backlog)

- Rotated fills: exact area coverage, not Chromium's supersampling (up to
  38 levels at an edge pixel).
- `color-dodge`: one cell of 64 (Chromium's approximate reciprocal).
- Nearest-pixel scaling: at a few points where a device pixel's center is
  exactly on a source pixel edge, Chromium's float rounding takes the other
  pixel (scale 3.5 at row 262; the 481 x 301 sizes).
- `image-rendering: auto` scales a canvas up bilinear; Chromium uses
  another filter for scaling up (2 x 2 to 6 x 6: 175 where bilinear gives
  170).
- The system color `Highlight` in `fillStyle`: swb's CSS value #b5d5ff,
  Chromium's canvas rgba(0, 65, 198, 0.8).
- `getImageData` with `{colorSpace: 'display-p3'}` labels the sRGB pixels
  `display-p3` (no conversion).
- No WebGL: a canvas that asked for WebGL still gets a 2D context.

## Consequences

- A canvas costs its bitmap once, plus one copy per frame in which it
  changed and shows.
- The composite arithmetic is swb's own code: a change of tiny-skia does
  not change canvas pixels; a change of Chromium's needs new answers.
- `DisplayItem::Image` has a `pixelated` flag; the damage diff and the
  equality of items compare it.

## Alternatives

- Bitmap in the script's host data only, and the engine asking the runtime
  for pixels before a frame: the runtime is lent during tasks and a page
  has several, so the engine would need a path into each.
- tiny-skia's blend modes and path filling for the canvas: simpler, but
  one pipeline cannot give the three kinds of arithmetic of section 4, and
  its anti-aliasing was up to about 100 levels off at rotated edges
  (measured on `transform-fill-rect`).
- A canvas as its own display item: the image item already has the damage,
  the region raster, the clips and `object-fit`.
