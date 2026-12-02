# ADR 0020: Media elements

- Status: accepted
- Date: 2026-10-07

## Context

Target 3 (Wikipedia "Web browser") has a video thumbnail:
`<video poster="//thumb.wikimedia.org/...jpg" controls preload="none"
width="250" height="159">` with five `<source>` children, in a
`figure` that is a table with a caption. swb laid `<video>` out as a
non-replaced inline box: the figure showed only its caption, the
`<source>` elements had boxes that Chromium does not have, and the page
below the figure was about 76 px too high.

The specifications are HTML §4.8.8–4.8.11 (media elements,
<https://html.spec.whatwg.org/multipage/media.html>) and the rendering
section (<https://html.spec.whatwg.org/multipage/rendering.html#video>).
Chromium 148 is the reference where they leave room. swb runs no
scripts, and the Chromium references run with JavaScript disabled.

## Decision

### Scope

- `<video>` and `<audio>` are replaced elements. Their children
  (`<source>`, `<track>`, fallback content) are not rendered.
- swb plays no media and never fetches the media resource, also when
  `preload` asks for it. A video shows its poster image.
- `<canvas>` stays a non-replaced element: with scripting disabled it
  represents its fallback content (HTML), as in Chromium with JavaScript
  disabled. (Since M8 feature 2: with the scripting flag of the document
  on, `<canvas>` is a replaced element that paints nothing; see "Update:
  the scripting flag" below.)

### Sizes

- The natural size of a video is its poster's, when the poster is
  loaded. Otherwise a video, and audio, have no natural size, so the
  default object size (300×150) applies without an aspect ratio: Chromium
  gives `<video width=100>` a size of 100×150, not 100×50.
- `width` and `height` are presentational hints (as before), and on
  `<video>` they also map to `aspect-ratio: auto w / h` when both are
  lengths (HTML "map to the aspect-ratio property (using dimension
  rules)"; Chromium's computed value is `auto 250 / 159`). This needed
  `aspect-ratio` to keep `auto`: the computed value is now
  `AspectRatio { auto, ratio }`, and `auto && <ratio>` prefers the
  natural ratio of a replaced element (CSS Sizing 4 §7.1). So the
  Wikipedia video, which has `height: auto` from the site's style sheet,
  is 250×159 with or without its poster.
- `<audio controls>` is 300×54 from the user-agent style sheet;
  `<audio>` without `controls` is `display: none` there.
- Everything else (min/max sizes, flex and grid items, absolutely
  positioned boxes, baselines) is the replaced-element code of `<img>`.
  The layout tests `video-sizing`, `video-aspect-ratio` and
  `media-children` check the sizes against Chromium.

### Poster

The engine loads the poster like an `<img>` source (same URL resolution,
`Destination::Image`, the same rule for `file:` URLs); raster and SVG
posters work. Paint places it with `object-fit` (`contain` from the
user-agent style sheet) and `object-position`, clipped to the content
box. `object-position` is a new longhand; `<img>` now uses both
properties too (they were parsed but ignored before). Placement uses the
default sizing algorithm of backgrounds (`background.rs`), which
matches Chromium for all five `object-fit` values (unit test
`object_fit_and_position_follow_chromium`).

### Controls

HTML exposes a user interface "if the `controls` attribute is present,
or if scripting is disabled for the media element". So every video in
swb has controls, as in Chromium with JavaScript disabled. (With the
scripting flag on, only a video with `controls` has; see "Update: the
scripting flag".)

Chromium's controls are a shadow tree with style sheets and SVG icons.
swb does not build that tree; it draws an approximation of what Chromium
shows before playback, measured at device scale 1 from screenshots of
videos with plain posters (no Chromium code was read):

- a black gradient over the bottom 112 px of the video (alpha stops
  every 10 px);
- 48×48 px buttons centered 48 px above the bottom edge: play at the
  left, the current time ("0:00", 14 px sans-serif) after it, and from
  the right edge the overflow menu, fullscreen and mute;
- a 4 px timeline in white at 30 % from 16 px to the width − 16 px,
  with its bottom edge 20 px above the bottom of the video;
- icons in a 20×20 px box centered in their button, white, or white at
  30 % when the control is not available: play and the menu are
  available if the element has a media resource (`src` or a `<source>`
  with `src`); mute and fullscreen never are, because the metadata never
  loads;
- parts are left out at the widths and heights where Chromium leaves
  them out (play below 122 px, mute below 170, fullscreen below 198, the
  time below 246; below 72 px of height the row is centered 24 px above
  the bottom and the timeline disappears; from 24 to 48 px only the
  timeline shows; below 24 px only the gradient);
- a video without a `poster` attribute is filled with #333 (Chromium's
  default poster); a poster that fails to load shows the background.

Audio controls are a #f1f3f4 panel with round ends: play, "0:00 /
0:00", the timeline, mute and the menu, positioned as measured at the
default size. Unlike the video menu, Chromium draws the audio menu as
available also without a media resource. At other sizes swb uses its
own rules (the time shows if 32 px of timeline remain after it).

Layout decides which parts show and where (`layout/src/media.rs`,
`BoxContent::Media`) and shapes the time text, because it has the fonts;
paint draws the parts (`paint/src/media.rs`). Paint gained one display
item, `Polygon` (a filled polygon), for the icons. In a screenshot of a
250×159 video, the controls differ from Chromium's only in glyph
anti-aliasing.

### Alternatives

- Draw no controls and document the difference: the Wikipedia thumbnail
  is in the first viewport, and its controls cover about 15,000 pixels
  that the pixel score compares.
- Build the controls as generated boxes (like form controls): more
  layout code for a fixed arrangement of icons, and the box tree would
  contain boxes that have no element.

## Consequences

- The Wikipedia figure has Chromium's size; the five `<source>` boxes
  are gone (`extra 5` → 0).
- Not done: playback, the overlay play button and the loading spinner
  that Chromium shows in some states, the video's first frame when
  `preload` would load it (swb shows the poster or the default poster),
  focus and hover states of the controls, interaction (a click does
  nothing), right-to-left controls, controls at device scales other than
  1 (the geometry scales; Chromium may change the layout), the
  `aspect-ratio` hint on `<img>` and image buttons.

## Update: the scripting flag (M8 feature 2, ADR 0028 section 15)

Controls and `<canvas>` follow the scripting flag of the document (the
JavaScript setting when the document was created). With it off, nothing
changes from the text above. With it on (measured in Chromium 148 with
`tools/probes/web-scripting.json`):

- A `<video>` shows its controls only with the `controls` attribute. The
  dark default poster (#333) is part of the controls in Chromium: a video
  without controls and without a loaded poster paints nothing; a poster
  still paints. The boxes do not change. `<audio>` without `controls` is
  still `display: none`.
- `<canvas>` is a replaced element. Its natural size is the size of its
  bitmap: `width` and `height` by the rules for parsing non-negative
  integers (300×150 when missing, invalid or above 2147483647), with the
  natural aspect ratio and an `aspect-ratio: auto w / h` hint. Lengths are
  clamped as for other boxes. It paints its background and border and
  nothing else (no script draws on it yet), and its fallback content is
  not rendered. A bitmap is never allocated.
- `noscript` generates no box (HTML rendering: `display: none !important`
  with scripting enabled; the cascade sets `display: none`, where Chromium
  keeps the authored computed value).

## Update: playback (2026-11-24, ADR 0047)

M14 adds playback in builds with the Cargo feature `media` (ADR 0047).
What changes in this ADR:

- **Scope.** In a media build, swb fetches and plays the media resource
  (ADR 0047 sections 5 to 10); "swb plays no media and never fetches the
  media resource" holds only for builds without the feature. There the
  element API exists in full, `canPlayType()` answers `""`, nothing is
  fetched, and a load fails with `MEDIA_ERR_SRC_NOT_SUPPORTED` (ADR 0047
  section 3); the poster and the controls stay as above.
- **Sizes.** A video's natural size is the stream's (`videoWidth` and
  `videoHeight`, from `loadedmetadata`), except while the poster shows:
  then it is the poster's (Chromium: a 200 x 100 poster keeps the box at
  200 x 100 after the metadata, diagnosis section 3). Before the metadata
  the rules above apply (300 x 150 without a poster). A change of the
  natural size (`resize`) needs a new layout; a new frame does not.
- **Poster and frames.** The poster shows until `play()` or a seek with
  data; then the current frame (ADR 0047 section 9, diagnosis section 8).
  A frame is the element's image (`ImageRef::Node`), placed with
  `object-fit` and `object-position` like the poster; the letterbox area
  stays transparent (measured). The default poster (#333) stays the fill
  of a video with controls and without a poster before its first frame
  (JavaScript off: every video).
- **Controls.** M14 feature 9 makes them respond (play and pause, seek
  by click and drag, mute and the volume slider, the time during
  playback, auto-hide) and draws the states that Chromium draws during
  and after playback (diagnosis section 9). Before playback they look as
  described above. Layout still decides only the parts and their places
  (`MediaContent`); what they show beyond that is a `MediaControlsView`
  that the engine makes from the element's state and the pointer's, and
  that the display list builder reads (`ImageSizes::media_controls`): the
  pause icon, the shaped time "m:ss / m:ss" (whole seconds, `h:mm:ss`
  from an hour), the played part and the thumb, the hover circle, the
  volume pill, the muted icon, the fade of the auto-hide, the loading arc
  (a GUI page only). A change of a view rebuilds the display list and not
  the layout. A press, release or click on a control gives the page no
  pointer event (measured); a click on the picture plays or pauses after
  its `click` event unless a listener canceled it. The fullscreen button
  and the overflow menu draw as before and do nothing (M15 and later).
  Details and measurements: ADR 0047 "Implementation notes (M14 feature
  9)".

## Update: Media Source Extensions, text tracks, fullscreen (2026-11-30, ADR 0048)

M15 (ADR 0048) changes this ADR in three places:

- **Scope.** A media element's resource can be a `MediaSource` (its Blob
  URL as `src`): the element then plays the data that the page appends
  (ADR 0048 sections 6 and 7) and fetches nothing. Without the `media`
  feature `MediaSource` exists and supports no type, so pages fall back as
  before.
- **Sizes.** With MSE the natural size changes when the first frame of a
  new size is shown (a rendition switch), with a `resize` event and a new
  layout; before the first media segment it is the size of the init
  segment's sample entry.
- **Controls.** The fullscreen button of the native controls requests
  fullscreen for the video element with the click's activation (ADR 0048
  section 10; M15 step 5). The captions menu stays absent: cues are not
  rendered in M15 (ADR 0048 section 9). `textTracks` exists (empty in step
  3a; the tracks of the `<track>` children and of `addTextTrack` from step
  4).

Update (M15 step 5, 2026-12-02): the fullscreen button of the native controls works
(ADR 0048 "Implementation notes (M15 step 5)"). After the metadata it requests
fullscreen for the `video` element with the click's activation and leaves
fullscreen when the video is fullscreen; no `click` event reaches the page. In
fullscreen the controls fill the viewport and the button shows the exit icon.
The overflow menu still does nothing.
