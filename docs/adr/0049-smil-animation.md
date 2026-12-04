# ADR 0049: SMIL animation of inline SVG

- Status: accepted (2026-12-04)
- Date: 2026-12-04

## Context

The clock of target 11 (senko.net/clock/) moves with SMIL: its minute and
second rings are circles with an `<animate attributeName="stroke-dashoffset"
from="C" to="0" dur="3600s|60s" begin="-Xs" repeatCount="indefinite">`, and
its markers and their labels are groups with `<animateTransform
attributeName="transform" type="rotate" from="a cx cy" to="a+360 cx cy"
dur="86400s" begin="-Xs" repeatCount="indefinite">` (the labels with the
opposite rotation about their own point). The script builds the SVG once
with `innerHTML` and draws again only at midnight and from the theme button.
Before M17 swb ran no SMIL: the rings were empty and the markers stood still.

M17 step 1 measured Chromium 148 with the probe tool (`tools/probes/smil.json`,
311 cases, and `tools/probes/smil-clock.json`, 44 cases of the clock page;
answers in `crates/engine/tests/data/`; method in docs/testing.md, "Probe SVG
text, dashes and SMIL"). The rules below come from those measurements and
from these specifications:

- SVG Animations Level 2 (<https://svgwg.org/specs/animations/>): the
  animation elements, the value and timing attributes, the time control of
  `SVGSVGElement`;
- SMIL 3.0 Timing and Synchronization
  (<https://www.w3.org/TR/SMIL3/smil-timing.html>): clock values, the
  active duration, intervals, `fill`, `restart`;
- SMIL 3.0 Animation (<https://www.w3.org/TR/SMIL3/smil-animation.html>):
  the animation function (`from`, `to`, `by`, `values`), `calcMode`,
  `keyTimes`, the animation sandwich;
- SVG 2 (<https://svgwg.org/svg2-draft/>): presentation attributes (§6.6),
  the `transform` attribute (§8.5), the interface `SVGSVGElement` (§5.11 and
  the SVG 1.1 members that it refers to).

This ADR is step 3a of M17: the model, the value types of the clock and the
cheap ones next to them, the time control, frames and repaint. Step 3b adds
the rest of `smil.json` (roadmap, M17).

## Decisions

### 1. Where the model lives

The style crate holds the model (`crates/style/src/smil/`): the time values
(`clock.rs`), the intervals of one animation element (`timing.rs`), the
animation function (`values.rs`) and `SmilDocument` (`document.rs`): the
timelines of the `svg` elements, the animation elements as read, and the
animated values of each element. It lives in `DocumentAnimations` (ADR 0044),
which the cascade already reads, so the animated values need no new
parameter through the style passes. The engine drives it
(`crates/engine/src/document/smil.rs`): the drain of the DOM changes notes the
`svg` and animation elements that were inserted or changed, a refresh brings
the values to the current time, and the bindings call the time control
through `EngineHost::svg_timeline`.

Alternatives: a crate of its own (the values must become declarations of the
cascade, whose types are private to the style crate); the engine (it would
put the parsing of property values outside the style crate).

### 2. Timelines

Every `svg` element has a timeline (a time container), nested ones too; an
animation element follows the timeline of its nearest `svg` ancestor
(measured: `origin-nested-svg`: `setCurrentTime()` of the outer `svg` does not
move an animation inside an inner `svg`, the inner one's does).

A timeline is 0 until its `svg` element is connected and a frame runs (a
rendering update or a paint); it then runs with the page clock (measured:
`getCurrentTime()` is 0 in the task that made the `svg` and 0.0 to 0.02 a frame
later; a detached `svg` stays at 0; `display: none` does not stop it). A
replaced `svg` is a new element with a new timeline; the removed one runs on
and keeps its paused state and time (measured: `origin-svg-replaced`,
`update-replaces-the-svg`). The time is that of the document timeline of ADR
0044 section 2 (the frame time at a rendering update, the frame grid time at
or before now for a task), so all reads of one task agree and virtual time
gives the same answers in every run.

`pauseAnimations()` keeps the time, `unpauseAnimations()` runs on from it,
`setCurrentTime(t)` sets it (a negative `t` is 0; `NaN`, the infinities and a
missing argument throw `TypeError`, which the WebIDL `float` conversion
gives); `getCurrentTime()` returns a 32-bit float (measured: 0.001 reads
0.0010000000474974513, 123456.789 reads 123456.7890625; the animated values
follow the rounded time).

Memory: the timelines of removed `svg` elements are kept (scripts can ask
them), at most about 10,000; past it the oldest go when the list doubles, so
a script that replaces its SVG in every frame costs no scan per frame.

### 3. Intervals

Only offset times resolve in swb: `begin` and `end` are lists of offset
values (`2s`, `-46770.250s`, `+2s`, `00:02`, `300ms`; SMIL 3.0 §5.4.1 clock
values, with white space around). An entry of another kind (an event, a
syncbase, `indefinite`, `wallclock(...)`, an access key) or an invalid one
gives no time. `begin` missing is 0; `begin` present without an offset never
begins. A timecount has no exponent (the SMIL grammar; `1e3s` is invalid)
and may start with its fraction (`.5s`, which the grammar does not allow);
neither is measured.

- Simple duration: `dur` as a clock value; missing, `indefinite`, `media`,
  zero, negative or invalid is indefinite (measured, `dur-*`: such an
  animation shows its first value for ever).
- Active duration (SMIL 3.0 §5.4.4): the smaller of `dur` × `repeatCount` and
  `repeatDur` where given, else `dur`. `repeatCount` takes a number with an
  exponent (`1e9`, measured) or `indefinite`; zero, negative and invalid
  values are ignored (measured).
- Intervals (SMIL 3.0 §5.4.5): one per `begin` value in increasing order; it
  ends at its active duration, at the first `end` value at or after its begin
  (an `end` list with offsets but none at or after the begin makes no
  interval: `end-before-begin`, `end-negative`; `end` equal to `begin` makes
  an empty one), and with `restart="always"` (the default) at the next
  begin (`begin-list-overlap`). `whenNotActive` skips begins inside an
  interval, `never` keeps the first interval.
- An interval that ends at or before time 0 is dropped (measured: a negative
  `begin` whose interval ends before 0 shows nothing, also with
  `fill="freeze"`: `begin-negative-past-end-freeze`,
  `begin-negative-exactly-end`). SMIL 3.0 leaves this to the time container's
  begin; Chromium's answer is the rule.
- At a time `t`: the last interval that begins at or before `t`; inside it the
  progress is `((t - begin) mod dur) / dur` (one remainder: a 1 µs duration
  that repeats for ever costs the same as a 1 hour one); after it, with
  `fill="freeze"` the frozen progress (1 when the active duration ends a
  repeat, else the place in the repeat: `repeat-count-fraction` freezes at
  0.5), else no effect.
- Times are whole microseconds: the attribute values are rounded to them, the
  time of a sample is truncated. Derivation: Chromium's answers at 0.45 s for a
  0.3 s animation from 60 to 120 (89.9998, that is 0.449999 s, the `float` 0.45
  truncated to µs) and at 0.5 s for a 1 ms animation that repeats (at its
  start; with `f64` seconds the remainder is 0.000999… and the value at the
  end). A `dur` below 0.5 µs is indefinite.
- At most 10,000 intervals per element (the first `begin` values) and
  100,000 running animation elements per document (`MAX_ANIMATIONS`; one
  warning).

### 4. Values

The animation function (SMIL 3.0 §3.2.2): `values` (a `;` list, white space
trimmed, a trailing `;` ignored) wins; else `from`-`to`, `from`-`by`, `by`
(from the underlying value), `to` (from the underlying value). The underlying
value of a `to` or `by` animation is the target's attribute of the same name,
else 0 (step 3b: the cascaded value). `calcMode="discrete"` changes the value
at equal parts or at `keyTimes`; every other mode is linear (`paced` and
`spline`: step 3b). `keyTimes` must have one entry per value, start at 0,
not decrease, and for `linear` end at 1; otherwise the animation has no
effect (measured, `animate-keytimes-*`). An invalid value anywhere makes the
animation have no effect (`animate-invalid-*`).

Value types:

- Numbers with units (`20`, `20px`, `1em`, `50%`, `10mm`) interpolate in their
  unit; a plain number counts as px next to px; two fixed units interpolate
  in px; other pairs become a `calc()` of the two (resolved by the cascade with
  the element's font size). A number property (`opacity`, `fill-opacity`,
  `stroke-opacity`, `stroke-miterlimit`) takes plain numbers only (measured:
  `opacity` from `100%` has no effect).
- Other values (colors, keywords, lists) change from one to the next at the
  value boundaries; `set` sets its `to`. Step 3b interpolates colors and
  lists.
- `animateTransform`: `type` `translate` (also when missing), `scale`,
  `rotate`, `skewX`, `skewY`; `matrix` and unknown types have no effect
  (measured). A value is a list of numbers (commas or white space): `rotate`
  takes 1 or 3 (angle and centre), `translate` and `scale` 1 or 2, a skew 1;
  another count has no effect (measured: `rotate` with 2 or 4 numbers). The
  numbers interpolate one by one, so a rotation about a moving centre is not
  a rotation about the end points (measured,
  `transform-rotate-different-centers`), and the angle goes past 360 without
  a wrap (`transform-rotate-more-than-360`). The value is one matrix
  (`rotate(a cx cy)` = translate, rotate, translate back).

The value at a progress is the text of an attribute value; the caller parses
it as the attribute or property is parsed, so no value type needs its own
code in the cascade.

### 5. Where the values go

Measured precedence (`css-*` and `transform-*` cases): an animated
presentation attribute beats the attribute, author rules, the `style`
attribute and `:hover`; author and inline `!important` beat it; an
`animateTransform` loses to an author `transform` rule. So the values go to
two levels:

- An animated CSS property (a presentation attribute of
  `svg_attributes.rs`: `stroke-dashoffset`, `opacity`, `fill`, ...) is a
  declaration that the cascade adds right after the `!important` phase and
  before every normal author declaration (`cascade.rs`, `ExtraDeclarations::smil`;
  SVG Animations 2 §3.5.2 puts the animation above the CSS cascade's author
  styles; the `!important` rule is the measured order).
- An animated `transform` attribute (and `width`/`height` of an `svg`
  element) replaces the attribute's presentational hint
  (`svg_attributes::apply_animated_hints`), which stays below all author
  rules.
- An animated geometry attribute (`x`, `y`, `width`, `height`, `r`, `rx`, `ry`,
  `cx`, `cy`, `x1`, `y1`, `x2`, `y2`) is read by the layout of inline SVG
  instead of the attribute (`LayoutInput::smil`); a change drops the layout.

Among the animations of one attribute the one whose current interval began
last wins, then the later one in tree order (SMIL 3.0 §3.3.6, measured:
`fill-freeze-two-animations`); `additive` and `accumulate` are step 3b.

What scripts see (measured): `getAttribute()` and `style` keep the base value;
`getComputedStyle()` shows the animated value. swb has no geometry properties
in CSS: `getComputedStyle()` of `x`, `width`, `r`, ... of an SVG shape reads
the (animated) attribute as Chromium's computed value (px with six
significant digits, a negative size 0), and `transform` of an element inside
inline SVG is its `matrix()` (Chromium's resolved value; swb gave `none`
without a CSS box). `getBBox()`, `getBoundingClientRect()` and hit testing
follow the layout and the paint of the animated values.

The target is the parent element, or the element that `href` or
`xlink:href` names with `#id` in the same tree; only SVG elements are
targets.

### 6. Frames, repaint and the cost of a frame

A refresh runs at each rendering update (the frame time) and before each
style computation (the time of the document timeline). The changed elements
are marked like the owners of CSS animations (ADR 0044 section 3), so the
next style flush restyles them with ADR 0041's targeted walk; a changed
geometry attribute also drops the layout.

Read by a script (`getComputedStyle()` right after `innerHTML`), new
animation elements and new timelines wait for the next frame or a
`setCurrentTime()` (measured: right after an `innerHTML` the computed style
still has the base value, `origin-negative-begin-at-creation`; a removed
animation element loses its effect at once, a reinserted one waits,
`mutation-remove-and-reinsert-animate`). After a task that changed the DOM of
a document that ever made an animation element, the page asks for a frame,
so that new `svg` elements start their timelines at it.

Scheduling (as ADR 0044 section 8): with painted frames (the GUI) an
animation whose value moves needs every frame while its `svg` element is
rendered and its timeline runs; otherwise the next begin or end. An `svg`
with no running animation, a paused timeline or a `display: none` `svg` asks
for no frame. In headless mode values are computed when styles are read, so
no update is needed except to start timelines.

Paint-only frames (ADR 0044 section 9): `stroke-dasharray`,
`stroke-dashoffset`, `fill-opacity` and `stroke-opacity` join the paint
properties (only the drawing commands of inline SVG read them); text,
`tspan` and elements that draw nothing (the animation elements, which inherit
the animated values, `title`, `desc`) are no hazards of SVG content any more.
A paint-only change of a text's style keeps its shaped glyphs
(`SvgContent::replace_styles`), and the text of an `<svg>` is shaped once per
box tree (a cache in `SvgContent`), not at each layout of the box. The
clock's frame is a targeted restyle of 18 elements, a paint-only refresh, a
display list and a damage raster: about 1.3 ms in a release build, 60
frames per second.

### 7. Interfaces

`SVGSVGElement` gets `pauseAnimations`, `unpauseAnimations`,
`animationsPaused`, `getCurrentTime`, `setCurrentTime` and `forceRedraw` (a
no-op); `animate`, `set`, `animateTransform` and `animateMotion` get their
interfaces (`SVGAnimationElement` and the four below it) without members
(`beginElement()` and the others are not in M17).

### 8. Out of scope (step 3b and later)

Event and syncbase times, `min`, `max`, `calcMode` `paced` and `spline`,
`additive`, `accumulate`, colors and lists (`stroke-dasharray`, `d`,
`points`), the strings that switch at half the duration, CSS properties that
are no presentation attribute (`cursor`), the `class` attribute,
`animateMotion`, the members of `SVGAnimationElement`, `animVal` of the
length interfaces, geometry properties as real CSS properties (author rules
for `width`, `!important`), conditional processing attributes, paint servers.
The measured state of each `smil.json` case is the departure list of
`crates/engine/tests/smil.rs`.

## Consequences

- The clock moves: all 44 cases of `smil-clock.json` equal Chromium's (five
  pixels on the edges of label glyphs depart, ADR 0050's unhinted outlines);
  236 of the 311 cases of `smil.json` are equal.
- Pages with SMIL get rendering updates only while an animation runs in a
  rendered `svg`; pages without animation elements pay nothing (the drain
  checks the namespace of inserted elements; the DOM keeps one flag for
  animation elements).
- A geometry animation lays the page out in each frame (step 3b or later can
  rebuild only the SVG content).

## Alternatives

- Values as computed values through the animation input of ADR 0044 (two
  keyframes and a progress): exact for CSS properties, but `transform` must
  stay at the attribute level and the geometry attributes are no properties
  in swb; the text route covers all three with one parser.
- Timelines that start at the first style computation: simpler, but scripts
  would see animated values in the task that made them, against the
  measurements.
- Seconds as `f64` without the µs grid: differs from Chromium at repeat
  boundaries of short durations.
