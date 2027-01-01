# ADR 0082: The raster in bands on several threads

- Status: accepted
- Date: 2027-01-01 (M30 step 8a)

## Context

The raster of a frame ran on the thread of the page. Only the rows of large layers, copies and
image draws went to several threads (ADR 0068). On a slow core a full raster of Ars Technica took
13 ms, of BBC 14 ms and of the YouTube watch page 40 ms of the 16.7 ms that a frame has. The
pixels must not depend on the number of threads: the damage and scroll oracles (ADR 0044 section
18, ADR 0075), the snapshots and the scores compare bytes.

## Decision

### 1. A band is a raster of parts

`paint/src/raster/bands.rs` cuts the rows that a raster draws into bands. Each band is drawn as a
raster of parts (`region.rs`, ADR 0044 section 18) draws its parts:

- with the coordinates and the clipping of the whole target. tiny-skia cuts a path at the edge of
  its pixmap, and its curves then have another coverage; the same path at another row rounds
  differently in `f32`. So an anti-aliased path, a scaled image and a shader need a pixmap of the
  whole target;
- with the items culled to the band, layers only as large as the band needs.

The region oracle already proved that the pixels of a part are those of a full raster. So one
thread and several give the same bytes, wherever the cuts are; section 4 has the one exception, a
frame that leaves something out. It also works for a raster of parts itself (the strips of a scroll,
the area of an animation).

A cut never goes through the box of a `backdrop-filter`, which reads all of its box. A band that
would read rows of another band stops the raster, and one thread draws it.

**What a band has in memory** (`raster/target.rs`). A band of a full raster has its own rows of the
target and no others. Most drawings compute each pixel from whole numbers (text, filled rectangles,
images on whole pixels, the composites of layers): they draw straight into these rows. The drawings
that need a pixmap of the whole target get a canvas: a pixmap of that size into which the rows of the
drawing are copied, and out of which they are copied back. The threads have one canvas in common, and
it stays for the next frame, where a raster of parts on one thread uses it too. With one canvas for
each thread the peak of Wikipedia at scale 2 grew by 16 MiB for a few rounded corners, because the
system gives memory in pieces of 2 MiB, which are 200 rows there. A thread that waited for the canvas
8 times in a raster takes one of its own (a page full of paths).

A raster of parts keeps the pixels outside the parts. Each of its threads draws into a pixmap of the
target's size and copies the parts.

### 2. The threads

- `std::thread::scope` for each raster: an idle page has no threads, and none is left when the
  page goes. The start of a thread takes about 25 us, and all of them draw after 100 to 170 us
  (measured); a pool would save about 0.1 ms of a frame of 3 ms or more, and it would need
  a shutdown, a rule for panics and shared ownership of the page's data.
- Two bands for each thread. A thread takes its own bands first, which are the same rows in each
  frame, and then the last ones of the thread that has the most. The calling thread works too;
  if a thread cannot start, the others do its work.
- A panic in a band is the panic of the raster (the scope waits for the other threads).
- The draws inside a band start no threads of their own (ADR 0068).

### 3. When

`raster/gain.rs` decides from the cost of the last rasters of the document on one thread.

**The cost.** The time of a raster goes mostly with its pixels, but each band does some work whole:
the layer of a turned group (a transform that is not a translation), a mask, a clip path, an SVG
path. The rasterizer measures the time of each of these, with the rows that it draws in. The cost of a
raster on threads is the sum of its bands with each of them once (the most that a band took), not the
plain sum, which grows with the repeated work. The cost of the next raster is that of the last two that
were not much smaller, and the lower of both: the rest per pixel, and the repeated work that is in its
rows.

**The plan.**

- Below 5 ms: one thread. Such a raster leaves enough of a frame for the rest.
- From 5 ms on: one thread for each 2 ms, at most three, and at most the cores that the process may
  use.
- A cut moves by up to half a band to the row where it costs the least: out of the repeated work, but
  not far from equal bands.
- The costs of the bands are added up, with the repeated work in each band that it reaches. Threads
  draw only if the raster then takes at most 75 % of its time on one thread, and all threads together
  at most 125 %. The plans are tried with two bands for each thread, with one, and with two threads.
- The cuts of the last raster stay while they are at most 10 % worse than the best ones. The cache of
  filter results holds the part of a layer that a band drew, so a cut that moves makes it useless: on
  the YouTube watch page cuts that followed each measurement gave rasters of 43 ms among those of 20.
- The first two rasters of a document, lists of fewer than 16 items (the scroll indicators),
  areas below 128 Ki pixels, and sources that cannot be shared (section 5) use one thread. A
  screenshot of a page is its first raster, so it uses one thread.

**The check.** The plan is an estimate, and the threads share the memory and can wait for cores. So
each raster on threads is measured: its time against its cost on one thread (the lower of the computed
cost and the median of the last 3 that were measured on one thread for about as many pixels). Above
85 %, or above 150 % for the sum of the threads, it is no gain. These bounds are higher than those of
the plan: the content changes with each scroll step, and with one bound for both BBC, whose
rasters take about 75 % with two slow cores, went to and fro and lost a fifth of its gain.
Three in a row send the document back to one thread: for
2 rasters, which measure the cost on one thread again, and if threads lose again, for 8, 16, and up to
960. 4 gains end this. The pauses start short because other programs on the same cores also take the
gain for a moment; work that the plan does not know then costs 3 slower rasters for each pause.

At most three, and not below 5 ms, because of the memory: each thread has buffers for its layers. With
up to six threads, the peak of Hacker News grew from 85 to 118 MiB for 0.1 ms of a raster of 1.6 ms.
Section 7 has the numbers.

After 30 rasters that used fewer pixmaps of the target's size than are kept, the cache drops the others.

### 4. Budgets

The budgets of a raster (ADR 0044, ADR 0049) bound its whole work and decide what a frame leaves
out. They must decide the same with bands, and one band does not know the work of the others.
So the bands do not decide:

- A band has the whole budgets, and notes what each item charged (`Ledger`, by the address of the
  item).
- When all bands are done, the charges of the whole raster are the sum over the items of the most
  that one band charged for it. If these fit and no band left anything out, one thread would have
  drawn everything too, and the result counts.
- Otherwise the rows are put back, the raster is made again on one thread, and the next 30 rasters
  of the document start there.
- The layer budget is one for the raster: the open layers of all bands count together
  (`Shared::open_pixels`), so the memory of hostile pages stays bounded as before.
- The budgets for renderings of SVG images and for averages of large images depend on what the caches
  hold. So the bands put new renderings and image levels aside (`Attempt` in `svg/cache.rs` and
  `reduce.rs`), where all bands find them. The caches get them when the result counts. A raster that
  starts again on one thread finds the caches as they were, and draws what it would have drawn without
  the bands. The result also does not count where the order of the draws decides on one thread what a
  cache holds: more than 16 sizes of an SVG image that has a new one, or no room for a new rendering. A
  composited layer that used something put aside by another band is not kept: its charges would be too
  low. A composited layer or a clip mask that a band draws when the raster is cancelled is not kept
  either: the band draws nothing more from that moment on, so it can have only a part.

The one exception to equal bytes: bands do not see work that shows nowhere on the target, such as
content of a turned group outside of it, and do not charge it; one thread does. If this work alone
makes one thread run out of a budget and leave something out, the bands still draw it. Several threads
so never draw less than one thread; the frames of a page near such a limit can differ with the number of
threads. The tests check that the bands never charge less for lists without turned groups.

### 5. What the threads share

- `ImageSource::shared` gives the page's resources for other threads. The images of a document
  hold a decoder, and its frames hold values of the JavaScript engine, which belong to one
  thread. So the engine gives what a raster reads and nothing else: the maps of the decoded
  images, canvases, videos and caches (`ShownImages`), and the lists of the frames inside the page,
  looked up before the threads start (`SharedFrameSource`). The rasters of canvases, WebGL and
  workers are not changed. A source that gives `None` is drawn on one thread.
- The fonts are behind a mutex. A band takes it for the look-up of the masks of one run of text,
  not for the drawing (`Glyphs`). With three threads on slow cores the
  waits for this lock are together 0.05 ms of a median frame, of 11 to 15 ms of work (Ars Technica,
  BBC). If the system takes the core from the thread that holds it, a wait takes 2 to 3 ms.
- The raster cache, the reduced levels of each image and the renderings of SVG images are behind
  mutexes. Work that two bands want at once is done once: the second waits for a lock of this
  work (the composited layer, the levels of this image, the renderings with the same hash), not of
  the cache.
- The bounds of the items are computed once before the threads start.
- `cull_counts` adds the counts of the threads to those of the calling thread.

### 6. Less work for each pixel

Profiles of full rasters showed costs that are general, and that the bands would have repeated.
These changes give the same bytes as before (random tests against the general path):

- `raster/solid.rs`, `raster/rounded.rs`: filled rectangles on whole pixels, the inside of rounded
  boxes, and the straight sides of borders are written without tiny-skia's pipeline. tiny-skia
  draws the corners. The arithmetic was measured as a black box:
  `d' = s + ((d * (255 - sa) + 255) >> 8)`.
- `raster/rounded_clip.rs`: the coverage of a clip to a rounded box is computed for its corners
  only; the rows between are whole. Clips whose lower curves cross the edge of the layer take the
  general path.
- `raster/coverage.rs`, `raster/composite.rs`: the multiplication of a layer by a coverage skips
  runs of 32 whole pixels; layers with an opacity composite by swb's own loop.
- `raster/layers.rs`: a group gets its pixmap with the first item that draws in it.
- `raster/spare.rs`: the buffers of layers and masks are used again inside a raster.
- `raster/filter_layer.rs`: in a raster of parts a small filter layer (at most 256 Ki pixels and four
  times the part) is drawn whole. Its result is then the one that the cache of filter results
  holds, and not a new one for each band or strip of a scroll. 200 cards with shadows: a scroll
  step 10.2 to 4.7 ms on one thread.
- `rasterize_over` fills the target with the background in the bands, instead of a pass before.

### 7. Measurements

In `docs/performance.md`, "M30 step 8a". The peak memory of the real pages stays within 5 % of the
base at scales 1 and 2. Each thread has layers of its own, so a page of large layers can need more: 40
layers of the size of the window one after another 78 to 90 MiB (scale 2: 104 to 113), 12 nested
filters 97 to 108 MiB at scale 2; 40 nested groups with opacity need less than before.

### 8. Tests

- Every raster of the unit tests of `paint` runs again on 2, 3 or 6 threads in turn and must give
  the same bytes, report and charges (`raster/tests/on_threads.rs`); this includes the random
  lists of `damage/random_pairs.rs` and of `damage/scroll/tests.rs`. In tests that force the threads
  a band can have one row, so small targets have bands too.
- The oracles of the engine (`DamageOracle`, `region_oracle.rs`) draw the updates on 2, 3, 6 and
  one thread in turn and the full render on one (`force_raster_threads`).
- The plan, the cost and the check of the gain have tests with given times, which do not depend on the
  machine (`raster/gain.rs`).
- Fresh caches for each number of threads, for an SVG image at 60 sizes and for 20 images of 4 Mpx:
  one thread and several draw the same twice in a row.
- Tests of one row and of 16,384 rows, 40 nested layers over all bands, a layer budget that only
  all bands together use up, a path budget that runs out in one band, a panic in a thread, and the
  choice of the number of threads.
- Hostile cases `raster-bands-*` and `scroll-shift-3000-scaled-pictures`.

## Consequences

- A full raster that is above 5 ms on one slow core takes 55 to 80 % of its time with three. With
  section 6 the scroll steps of Ars Technica and BBC take a half to a third of their time before.
- The instructions of such a raster grow by 11 % (BBC) to 19 % (Ars Technica): each band walks the
  whole list, and work that does not depend on the band (the outline of a path) is repeated.
- The first two frames of a document are as slow as on one thread.
- Pages whose cost is in turned groups, masks or clip paths that fill the window keep one thread and the
  memory that they had. Dividing this work needs layers that are composited in parts with the same
  rounding.
- The bands found three bugs of rasters of parts, which are fixed: the bounds of fixed content in a
  group with a filter did not include the reach of the filter; a `backdrop-filter` in a turned
  group read pixels that a raster of parts had not drawn; the image source of frames did not
  forward `rounds_size`.

## Alternatives

- Bands with pixmaps of their own size for all drawings: other pixels (section 1).
- A pixmap of the target's size for each band, from which the rows are copied: all rows are twice in
  memory while the bands are drawn (up to 16 MiB at scale 2).
- To undo what a failed raster added to the caches: it also changed which entries are old and which ones
  were dropped.
- Tiles of a page that stay in memory, drawn before they are visible: more memory for each page,
  and another design of damage.
- A pool of threads: section 2.
- The choice by the number of pixels or items: a raster of 1 Mpx takes between 1 and 30 ms.
- The raster on a thread beside the page's thread: the page could run scripts during it, but a
  frame would not be ready earlier. A later step can do both.
