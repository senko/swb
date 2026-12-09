# ADR 0053: The `ch` and `ex` units from the font

- Status: accepted (2026-12-09)
- Date: 2026-12-09

## Context

swb resolved `1ch` and `1ex` as 0.5em for every font. Chromium measures the
element's first available font: `ch` is the advance of "0", `ex` the x-height
(<https://www.w3.org/TR/css-values-4/#font-relative-lengths>). The strategy
game of target 13 sets the width of its text with `max-width: 52ch` and
`62ch`; with 0.5em its lede (17 px, Alegreya Sans, `ch` 0.5279em) was 442 px
wide, not 466.75 px, and broke one word early. `ch` is common in real pages
(`max-width: 60ch`), so the change moves other layouts.

The style crate has no fonts, and the cascade runs in places that have no
font context (a script's `getComputedStyle`, a targeted restyle, the first
style of a document). A web font that is not loaded is not the first
available font, so the answer changes when a face arrives.

Measurements (M19 step 1a, `tools/probes/css-ch-unit.json`, Chromium 148):
`ch` of Alegreya Sans 0.5279 (400), 0.5249 (500), 0.5209 (700), 0.5179
(800), IM Fell English SC 0.4902, `ex` of Alegreya Sans 400 0.4576; the
letter and word spacing, `font-variant-numeric` and `font-stretch` (with
only one face) do not change `ch`; `font-size-adjust` does; `1ch` in
`font-size` uses the parent's font.

## Decision

1. **Measure.** `FontContext::unit_ratios(&FontQuery)` (`swb-text`) selects
   the first available font and returns `ex` (the x-height of
   [`FontMetrics`]: the OS/2 value, else the outline of `x`) and `ch` (the
   advance of a shaped "0") as fractions of the font size. A font that has no
   "0" glyph, no x-height, or no face at all gives 0.5em, as the specification
   allows. The result is cached per `FontId` (a font id never changes). The
   query uses the family list, the weight, the style and the stretch; not the
   variation settings or `font-size-adjust`.

2. **A table between the cascade and the engine** (`swb-style`,
   `font_units.rs`). `FontUnits` (a shared table, a field of `ContainerSizes`,
   which every cascade entry point already takes) holds the measures by
   `FontUnitKey` (families, weight, style, stretch). The cascade sets the
   font of the element it computes (a thread-local scope that `Styler`
   enters; the check costs one comparison with the last element's font) and
   a conversion of `ex` or `ch` to px reads the measure of that font
   (`LengthContext::font_units` is true inside the cascade of an element;
   a context outside it, such as a parse-time `calc()`, keeps 0.5em).
   A font that is not measured yet gives 0.5em and goes to the pending list.
   `font-weight`, `font-style` and `font-stretch` are computed right after
   `font-family` and `font-size`, before the other longhands, so that every
   length sees the element's own font. `font-size` and registered custom
   properties use the parent's font (CSS Values 4).

3. **The engine measures and restyles** (`DocumentState::update_font_units`).
   Before each layout it takes the pending fonts, measures them with the font
   context (`swb_layout::font_unit_ratios`) and, if a measure differs from
   what the styles used (the earlier measure, or 0.5em), computes the styles
   again in full and drops the layout, at most twice per update. A page that
   uses no `ch` or `ex` has an empty list: no cost. This is the model of the
   container queries (ADR 0038): styles read an input from layout, and the
   engine restyles when it changed. The second computation is not a style
   change event (CSS Transitions 1 §3): the value that the measure replaces
   stood in for the font's, so no transition starts from it, and the styles
   that scripts read stay for the next event (review of M19 step 3: a
   `transition: width` with `width: 10ch` ran from the 0.5em value at load).

4. **Web fonts.** Each change of the faces (the faces set, a face loaded,
   failed or ready from `local()`) calls `FontUnits::invalidate`, which only
   marks the table; the next `update_font_units` measures every font that
   styles used again and restyles if a measure changed. A page with
   thousands of faces pays one measure per used font per update, not one per
   face (the measures are cached per font id). A face that loads changes the
   `ch` and `ex` values without a transition, as in item 3; whether Chromium
   starts one then is not measured (backlog).

5. **Not in this step.** Media queries (`media.rs`) and container queries
   (`container.rs`) keep 0.5em: their `to_px` has no font context and no
   element, and a query that uses `ch` is rare. `font-size-adjust` is not
   supported (Chromium's `ch` is 9 % wider with `0.5`). `zoom` is not
   supported (found on the way, M19 step 1a item 5). A script that reads
   `getComputedStyle` before the first layout sees 0.5em for a font that is
   not measured yet.

## Consequences

- `ch` and `ex` agree with Chromium within 0.02 px for the five cases of the
  probe; the lede of the title card is 466.75 px wide.
- The first style of a document that uses `ch` or `ex` runs twice (the second
  run is a full restyle); the cost is on pages that use the units only.
- The `ContainerSizes` type holds two kinds of layout input now; its name is
  kept (a rename touches every cascade caller).

## Alternatives

- A font context in the cascade (a `&mut FontContext` through every entry
  point): the callers of `compute_styles` that have no fonts (queries,
  targeted restyles, tests) would all change.
- A second, lightweight font context for the style crate: duplicates the
  font database and the web faces.
- Keeping `ch` symbolic in the computed value and resolving it in layout:
  `getComputedStyle` and every consumer of a computed length would change.
