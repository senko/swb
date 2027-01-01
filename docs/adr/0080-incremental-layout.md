# ADR 0080: A layout takes the results of the layout before

- Status: accepted (M30 step 7: independent formatting contexts, absolutely positioned boxes and
  content sizes)
- Date: 2027-01-01
- Applies to: `crates/layout`, `crates/engine`, `crates/style`, `crates/text`
- Amends: ADR 0010 (each layout started without results), ADR 0041 and 0042 (the restyle keeps
  the objects of equal styles), ADR 0044 (the paint-only refresh of fragments)

## Context

A layout after any change laid out the whole page. On Ars Technica each step of a scroll changes
the styles of three elements; the layout for them took 13 ms on a slow core, and ran twice per
frame. Most of that time goes to boxes that make an independent formatting context: flex and grid
items, table cells, scroll containers, absolutely positioned boxes. Their layout has a small
interface: the box, its sizes and its containing block go in, a fragment comes out whose position
is relative to its parent.

Layout already kept the results of a box within one pass, because flex, grid and table layout lay
a box out several times. The results went away with the pass.

## Decision

1. **The full layout is the reference.** A layout with the store equals a layout without it in
   every field of every fragment, with exact floats. `swb_layout::layout` is the full layout;
   `layout_with_store` takes a `LayoutStore`, which each document keeps. An empty store is always
   correct.

2. **The box tree says what changed, not the caller.** Everything that layout proper reads is in
   the box tree, in the constraints of a box, in the fonts, or is a global of the pass. The
   document, the style map, the sizes of images and the states of form controls are read only
   while the box tree is built. So the store keeps the last box tree with the results in its
   boxes, the next pass builds its box tree as before, and `reuse.rs` compares the two. A box
   whose subtree is equal takes the number and the results of the old box. A changed box and all
   boxes around it have none. A result of a box that is gone goes with the last tree, so there is
   no list of results to clean up.

   The alternative was a set of changed nodes that the engine collects from every cause of a
   layout (27 callers of `invalidate_layout`: DOM changes, restyles, slots, form values, images,
   video frames, SMIL, canvases). One forgotten cause shows a wrong page, and each new feature can
   add one. The comparison has no such list: each of its functions names every field of its type
   (destructuring without `..`), so a new field of a box does not compile until somebody decides
   about it. The cost is that the box tree is built and compared in every pass (see
   "Consequences").

3. **Equal styles are equal objects.** The comparison looks at the address of a style only. A
   targeted restyle keeps the objects of the elements whose style stays equal. A full restyle now
   puts the old object back where the new style is equal (`StyleMap::keep_objects`). The styles
   that box construction derives (anonymous boxes, control texts, the used `overflow`) are kept
   per source object (`DerivedStyles`). The parsed path data of SVG `path` elements is kept by
   its text (`ParsedPaths`): it was a fifth of the box tree build on Ars Technica. An equal style in another object counts as a change; this
   is also necessary, because the paint-only refresh finds the fragments of a style by the
   object.

4. **The key of a result** is the function that lays the box out (sized, table in an available
   width, table cell with its borders), the sizes, the containing block, and the state of the
   layout context that the result depends on (`Ambient`). Sizes are compared by their bits.
   `intrinsic_height_base` was a hidden input: a flex container that lays out its items while it
   computes content sizes passed it on. It is now unset while a box is laid out, and part of the
   key for content sizes. Results from inside the columns of a multi-column container do not stay
   for the next pass; the container as a whole does.

5. **Resets.** The store forgets the layout when the scale, the quirks mode or the state of the web
   fonts changes (`FontContext::web_font_state`: a number that is new after each change of the
   faces or of their load state; a page that inserts rules without new faces keeps it), when a
   document is retired or its pipeline starts again, and when a pass reaches a limit (next item). The viewport size is no reset: the keys carry it.
   Container query passes need none: each pass is compared with the one before.

6. **Budgets.** Six limits count the work of a pass (floats, boxes and lines, column fragments and
   steps, grid spans, collapsed borders). Each result has the work that a full computation takes.
   The first use of it in a later pass charges that work. So a pass with the store spends at least
   what a full layout spends, and more where two results used the same third one. If it stays
   within the limits, a full layout does too, and both are equal. If a limit is reached, the order of the work matters: the pass runs again without the store, and the
   store forgets the layout. Such a page gets full layouts, as before.

7. **Fragments are shared, and changed by copies.** A kept fragment and the tree that is painted
   share their children. Steps after the layout that changed fragments in place (out-of-flow
   boxes, `hide_contents`, columns, the paint-only refresh) now copy only the path to what they
   change. `BoxFragment::marks` says whether a subtree contains a placeholder or hidden contents, so
   these steps skip the others.

8. **Bounds.** At the end of a pass `store::trim` drops what does not pay. A box keeps the layouts and
   content sizes of the last pass that laid it out, at most 4 and 2. The boxes inside a box with a
   small layout (at most 32 boxes and lines) keep none: when that box changes, laying them out again
   costs less than keeping them. Results from inside columns go too. The store holds one box tree
   and nothing of elements that are gone; the vectors of the box tree have no spare room.

9. **The check mode** (`engine/src/document/layout_check.rs`) is on where the restyle check is on, in
   builds with debug assertions: after each layout that used the store it makes a full layout and
   panics with the first difference. `swb_engine::set_layout_check` turns it on alone.

## Consequences

- A layout costs the build of the box tree, the comparison, the layout of the changed boxes and
  their ancestors, and the steps after the layout. On Ars Technica the median of a pass in a
  scroll goes from 8.1 to 2.0 ms on a slow core. docs/performance.md has the numbers.
- The box tree build is now the largest part (60 % on Ars Technica). To skip it for unchanged parts
  needs knowledge of what changed in the document, that is, the set of decision 2 with its risk.
  If it comes, this comparison can check it.
- Blocks in normal flow keep only their content sizes. Their layout depends on margins, clearance
  and floats from outside. In the traces all layout proper takes 0.2 to 0.6 ms of a pass on a slow
  core (GitHub: 1.9 ms), so these blocks can save less than that.
- The store holds the last box tree with its results between two layouts. Before, the tree was
  dropped at the end. docs/performance.md has the peak memory.
- A box tree where every box changed costs the comparison on top, and the steps that skip
  subtrees save about as much: the hostile cases take the time that they took before.
- One result changed: content sizes of a flex container whose items have percentage heights no
  longer depend on which box asked first.
