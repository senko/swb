//! What layout keeps from one pass to the next (ADR 0080).
//!
//! A box tree holds everything that layout reads besides the constraints of
//! a box, the fonts and the globals of a pass ([`Globals`]). So the layout of
//! a box whose subtree is equal to that of the last pass, with equal
//! constraints, is the layout of the last pass. [`LayoutStore`] keeps the last
//! box tree; each of its boxes carries its results ([`BoxCache`]). The next
//! pass builds its box tree as before, compares it with the last one
//! (`reuse.rs`), and the equal boxes take over the number and the results of
//! the old ones. A box that changed, and all boxes around it, have no
//! results. The results of a box that is gone go with the last tree.
//!
//! Within one pass the results serve as before: flex, grid and table layout
//! lay a box out several times.
//!
//! # Budgets
//!
//! Some limits count the work of a whole pass (floats, columns, grid spans,
//! collapsed borders). A result holds the work that it took ([`Work`]), with the
//! work of the results from outside it that it used. The first use in a later
//! pass charges that work. So at each place a pass with reuse has spent at
//! least what a full layout has spent there, and more where two results used
//! the same third one. If it reached no limit, a full layout reaches none
//! either, and the results are equal. If it reached one, the pass runs again
//! without the results of earlier passes, and the store forgets the layout:
//! the next pass is a full layout.
//!
//! # Memory
//!
//! Between two layouts a document keeps its box tree and the results in it.
//! [`trim`] drops most results at the end of a pass: the boxes in a box with a
//! small layout keep none, and the others only those of their last sizes.

use std::cell::RefCell;
use std::sync::Arc;

use swb_hash::HashMap;
use swb_style::{ComputedStyle, Display, WhiteSpace};

use crate::block::ContainingBlock;
use crate::box_tree::{BoxTree, IndependentBox, Part, walk};
use crate::fragment::BoxFragment;
use crate::geom::Edges;
use crate::intrinsic::ContentSizes;
use crate::svg::ParsedPaths;
use crate::{LayoutContext, floats};

/// The most layouts of one box that stay for the next pass: a flex or grid
/// item has up to three (its content height, its final size, the other one of
/// a container that is laid out twice).
const KEPT_LAYOUTS: usize = 4;

/// The most content sizes of one box that stay for the next pass.
const KEPT_SIZES: usize = 2;

/// The most boxes and lines in the layout of a small box ([`trim`]).
const SMALL_WORK: u64 = 32;

/// The state of layout that is not in the box tree and not a constraint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Globals {
    pub(crate) scale: f32,
    pub(crate) quirks: swb_dom::QuirksMode,
    /// The state of the web fonts (`FontContext::web_font_state`).
    pub(crate) fonts: u64,
}

/// What a document keeps from its last layout for the next one: pass it to
/// [`crate::layout_with_store`]. An empty store is always correct.
#[derive(Debug, Default)]
pub struct LayoutStore {
    /// The box tree of the last pass with the results in it.
    pub(crate) boxes: Option<BoxTree>,
    pub(crate) globals: Option<Globals>,
    /// The last number that a box got.
    pub(crate) last_id: usize,
    /// The number of the last pass.
    pub(crate) pass: u64,
    /// What box construction derived in the last pass.
    pub(crate) derived: Derived,
    /// The counts of the last pass.
    pub(crate) stats: StoreStats,
    /// True to keep the results inside small boxes too, so that tests on small
    /// pages use results.
    pub(crate) keep_small: bool,
}

/// What the store did in the last pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// The layouts and content sizes of boxes taken from earlier passes.
    pub reused: u64,
    /// The layouts and content sizes of boxes computed.
    pub computed: u64,
    /// True if the pass ran again without the store, because it reached a
    /// limit.
    pub repeated: bool,
}

impl LayoutStore {
    /// Forgets the last layout. The next one is a full layout.
    pub fn clear(&mut self) {
        self.boxes = None;
        self.derived = Derived::default();
    }

    /// What the store did in the last pass.
    pub fn stats(&self) -> StoreStats {
        self.stats
    }
}

/// The work that counts against the limits of a layout pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    /// Steps of float layout (`floats::WORK_BUDGET`).
    pub(crate) floats: u64,
    /// Boxes and lines ([`LayoutContext::layout_units`]).
    pub(crate) units: u64,
    /// Fragments and steps of columns (`columns::ColumnBudget`).
    pub(crate) fragments: u64,
    pub(crate) steps: u64,
    /// Extra tracks of grid items (`grid::SPAN_BUDGET`).
    pub(crate) spans: u64,
    /// Edges of collapsed borders.
    pub(crate) edges: u64,
}

impl Work {
    fn zip(self, other: Work, f: impl Fn(u64, u64) -> u64) -> Work {
        Work {
            floats: f(self.floats, other.floats),
            units: f(self.units, other.units),
            fragments: f(self.fragments, other.fragments),
            steps: f(self.steps, other.steps),
            spans: f(self.spans, other.spans),
            edges: f(self.edges, other.edges),
        }
    }

    pub(crate) fn plus(self, other: Work) -> Work {
        self.zip(other, u64::saturating_add)
    }

    pub(crate) fn minus(self, other: Work) -> Work {
        self.zip(other, u64::saturating_sub)
    }
}

/// The counts of a layout pass for its limits and its results.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    /// The number of the pass.
    pub(crate) pass: u64,
    /// True if the results of earlier passes are valid in this one.
    pub(crate) reuse: bool,
    pub(crate) stats: StoreStats,
    /// Counts the computations and the uses of results, as times.
    clock: u64,
    /// The computations that run, the innermost last.
    running: Vec<Running>,
}

/// A computation that runs.
#[derive(Debug)]
struct Running {
    /// When it started.
    start: u64,
    /// The work of the results that it used and did not compute. Another pass
    /// could have to do it at this place.
    used: Work,
}

/// A result that a pass keeps besides those of boxes, with its work.
#[derive(Debug)]
pub(crate) struct Shared<T> {
    value: T,
    work: Work,
    /// The time of its last use.
    time: u64,
}

impl Meter {
    pub(crate) fn new(pass: u64, reuse: bool) -> Self {
        Meter {
            pass,
            reuse,
            ..Meter::default()
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Notes the use of a result that the pass computed or used last at
    /// `time`. The computations that started later did not do its work.
    fn note_use(&mut self, time: &mut u64, work: Work) {
        for running in self.running.iter_mut().rev() {
            if running.start < *time {
                break;
            }
            running.used = running.used.plus(work);
        }
        *time = self.tick();
    }

    /// A result with the work `work`, just computed.
    pub(crate) fn share<T>(&mut self, value: T, work: Work) -> Shared<T> {
        let time = self.tick();
        Shared { value, work, time }
    }

    /// The value of a result of this pass.
    pub(crate) fn use_shared<'s, T>(&mut self, shared: &'s mut Shared<T>) -> &'s T {
        self.note_use(&mut shared.time, shared.work);
        &shared.value
    }
}

/// The function that lays a box out: the meaning of the sizes in a
/// [`Constraints`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `block::layout_sized`: the content-box width, and the height if given.
    Sized,
    /// `table::layout` of a table in an available width.
    AvailableTable,
    /// `table::cells::layout_cell`: the border-box width, the content height,
    /// and the border of the cell, which collapsed borders take from its
    /// neighbors.
    Cell { border: [u32; 4] },
}

impl Mode {
    /// The mode of a table cell with the border `border`.
    pub(crate) fn cell(border: &Edges) -> Self {
        Mode::Cell {
            border: [border.top, border.right, border.bottom, border.left].map(f32::to_bits),
        }
    }
}

/// The state of a [`LayoutContext`] that the layout and the content sizes of
/// a box depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Ambient {
    intrinsic_height_base: Option<u32>,
    /// See `table::TableCache::percent_free`.
    percent_free: bool,
    skip_spanners: bool,
    /// True in the columns of a multi-column container: the fragments keep
    /// their lines then (`columns/flow.rs`), and the other ones do not. Such
    /// results do not stay for the next pass: they depend on the container.
    in_columns: bool,
}

impl Ambient {
    pub(crate) fn of(ctx: &LayoutContext<'_>) -> Self {
        Ambient {
            intrinsic_height_base: ctx.intrinsic_height_base.map(f32::to_bits),
            percent_free: ctx.tables.is_percent_free(),
            skip_spanners: ctx.skip_spanners,
            in_columns: ctx.columns.is_some(),
        }
    }
}

/// The key of a result.
trait Key: PartialEq + Copy {
    /// False if the result does not stay for the next pass.
    fn lasts(&self) -> bool;
}

impl Key for Ambient {
    fn lasts(&self) -> bool {
        !self.in_columns
    }
}

impl Key for Constraints {
    fn lasts(&self) -> bool {
        self.ambient.lasts()
    }
}

/// What a box is laid out with. Sizes are compared by their bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Constraints {
    mode: Mode,
    width: u32,
    height: Option<u32>,
    cb_width: u32,
    cb_height: Option<u32>,
    ambient: Ambient,
}

/// A result of a box.
#[derive(Debug)]
struct Entry<K, V> {
    key: K,
    value: V,
    /// The work of a full computation.
    work: Work,
    /// The last pass that computed or used it.
    pass: u64,
    /// The time of that in the pass ([`Meter::clock`]).
    time: u64,
}

/// The results of a box, for its constraints. The boxes of a tree are behind
/// shared references during layout.
#[derive(Default)]
pub(crate) struct BoxCache {
    layouts: RefCell<Vec<Entry<Constraints, BoxFragment>>>,
    sizes: RefCell<Vec<Entry<Ambient, ContentSizes>>>,
}

impl std::fmt::Debug for BoxCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoxCache")
    }
}

impl BoxCache {
    /// Keeps the newest results for the next pass, or none.
    fn trim(&self, keep: bool) {
        trim_entries(&self.layouts, if keep { KEPT_LAYOUTS } else { 0 });
        trim_entries(&self.sizes, if keep { KEPT_SIZES } else { 0 });
    }

    /// True if each layout of the box took at most [`SMALL_WORK`].
    pub(crate) fn is_small(&self) -> bool {
        let layouts = self.layouts.borrow();
        !layouts.is_empty() && layouts.iter().all(|e| e.work.units <= SMALL_WORK)
    }

    /// The numbers of layouts and content sizes, and whether all may stay.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize, bool) {
        let (layouts, sizes) = (self.layouts.borrow(), self.sizes.borrow());
        let lasting = layouts.iter().all(|e| e.key.lasts()) && sizes.iter().all(|e| e.key.lasts());
        (layouts.len(), sizes.len(), lasting)
    }
}

/// Drops the results in `boxes` that do not stay for the next pass, at the end
/// of a pass. A small box keeps its own results only: when it changes, laying
/// out the boxes in it again costs less than keeping their results.
pub(crate) fn trim(boxes: &BoxTree, keep_small: bool) {
    for root in boxes.root.iter().chain(&boxes.top_layer) {
        let each_box = |ib: &IndependentBox, in_small: bool| {
            // The layout of a box around does not include this one.
            let in_small = in_small && !ib.base.style.is_absolutely_positioned();
            ib.cache.trim(!in_small);
            in_small || (!keep_small && ib.cache.is_small())
        };
        let each_block = |cache: &BoxCache, in_small: bool| cache.trim(!in_small);
        walk(Part::Box(root), false, each_box, each_block);
    }
}

/// Keeps the entries of the last pass that laid the box out, at most the last
/// `most` of them: the sizes of earlier passes seldom come back.
fn trim_entries<K: Key, V>(entries: &RefCell<Vec<Entry<K, V>>>, most: usize) {
    let mut entries = entries.borrow_mut();
    let last = entries.iter().map(|e| e.pass).max();
    entries.retain(|e| Some(e.pass) == last && e.key.lasts());
    // Later entries of a pass are the results of its final sizes.
    let surplus = entries.len().saturating_sub(most);
    entries.drain(..surplus);
    entries.shrink_to_fit();
}

/// The result of `compute` and its work, with that of the results from outside
/// it that it used.
pub(crate) fn measure_work<V>(
    ctx: &mut LayoutContext<'_>,
    compute: impl FnOnce(&mut LayoutContext<'_>) -> V,
) -> (V, Work) {
    let start = ctx.meter.tick();
    ctx.meter.running.push(Running {
        start,
        used: Work::default(),
    });
    let before = ctx.spent();
    let value = compute(ctx);
    let used = ctx.meter.running.pop().map_or(Work::default(), |r| r.used);
    (value, ctx.spent().minus(before).plus(used))
}

/// The value of `key` in `entries`, or the result of `compute`.
fn cached<K: Key, V: Clone>(
    ctx: &mut LayoutContext<'_>,
    entries: &RefCell<Vec<Entry<K, V>>>,
    key: K,
    compute: impl FnOnce(&mut LayoutContext<'_>) -> V,
) -> V {
    let pass = ctx.meter.pass;
    let reuse = ctx.meter.reuse && key.lasts();
    let mut list = entries.borrow_mut();
    if let Some(entry) = list
        .iter_mut()
        .find(|e| e.key == key && (e.pass == pass || reuse))
    {
        if entry.pass == pass {
            ctx.meter.note_use(&mut entry.time, entry.work);
        } else {
            entry.pass = pass;
            entry.time = ctx.meter.tick();
            ctx.charge(entry.work);
            ctx.meter.stats.reused += 1;
        }
        return entry.value.clone();
    }
    drop(list);
    ctx.meter.stats.computed += 1;
    let (value, work) = measure_work(ctx, compute);
    let entry = Entry {
        key,
        value: value.clone(),
        work,
        pass,
        time: ctx.meter.tick(),
    };
    let mut entries = entries.borrow_mut();
    // The result of an earlier pass that is not valid now.
    entries.retain(|e| e.key != key);
    // Most boxes have one or two results: no spare room.
    entries.reserve_exact(1);
    entries.push(entry);
    value
}

/// The layout of `ib` in the containing block `cb` with the size `size` (its
/// meaning is that of `mode`), which `compute` computes.
pub(crate) fn cached_layout(
    ctx: &mut LayoutContext<'_>,
    ib: &IndependentBox,
    mode: Mode,
    size: (f32, Option<f32>),
    cb: ContainingBlock,
    compute: impl FnOnce(&mut LayoutContext<'_>) -> BoxFragment,
) -> BoxFragment {
    // The base belongs to the content sizes of a container around the box; a
    // flex container lays out items while it computes them.
    let base = ctx.intrinsic_height_base.take();
    let constraints = Constraints {
        mode,
        width: size.0.to_bits(),
        height: size.1.map(f32::to_bits),
        cb_width: cb.width.to_bits(),
        cb_height: cb.height.map(f32::to_bits),
        ambient: Ambient::of(ctx),
    };
    let fragment = cached(ctx, &ib.cache.layouts, constraints, compute);
    ctx.intrinsic_height_base = base;
    fragment
}

/// The content sizes of the box with `cache`, which `compute` computes.
pub(crate) fn cached_sizes(
    ctx: &mut LayoutContext<'_>,
    cache: &BoxCache,
    compute: impl FnOnce(&mut LayoutContext<'_>) -> ContentSizes,
) -> ContentSizes {
    let ambient = Ambient::of(ctx);
    cached(ctx, &cache.sizes, ambient, compute)
}

/// What box construction derives from the document and the next pass can use
/// again. Each value depends on its key alone.
#[derive(Debug, Default)]
pub(crate) struct Derived {
    pub(crate) styles: DerivedStyles,
    pub(crate) paths: ParsedPaths,
}

/// How box construction derives a style from the style of an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Derivation {
    /// The style of an anonymous box with this display type.
    Anonymous(Display),
    /// The style of the element whose `overflow` the viewport takes.
    UsedOverflow,
    /// The style of the text of a form control.
    ControlText(WhiteSpace),
}

/// The styles that box construction derives from styles of the style map.
/// They stay from one pass to the next: a style that is the same object is
/// unchanged, for derived styles too. The key has the address of the source,
/// which the entry keeps alive.
#[derive(Debug, Default)]
pub(crate) struct DerivedStyles {
    last: HashMap<(usize, Derivation), DerivedStyle>,
    now: HashMap<(usize, Derivation), DerivedStyle>,
}

#[derive(Debug)]
struct DerivedStyle {
    _source: Arc<ComputedStyle>,
    style: Arc<ComputedStyle>,
}

impl DerivedStyles {
    /// The style that `make` derives from `source`. `make` depends on
    /// nothing but `source` and `how`.
    pub(crate) fn get(
        &mut self,
        source: &Arc<ComputedStyle>,
        how: Derivation,
        make: impl FnOnce(&ComputedStyle) -> ComputedStyle,
    ) -> Arc<ComputedStyle> {
        let key = (Arc::as_ptr(source).addr(), how);
        if let Some(derived) = self.now.get(&key) {
            return Arc::clone(&derived.style);
        }
        let derived = self.last.remove(&key).unwrap_or_else(|| DerivedStyle {
            _source: Arc::clone(source),
            style: Arc::new(make(source)),
        });
        let style = Arc::clone(&derived.style);
        self.now.insert(key, derived);
        style
    }

    /// The styles for the next pass: those that this pass used.
    pub(crate) fn finish(self) -> Self {
        DerivedStyles {
            last: self.now,
            now: HashMap::default(),
        }
    }
}

// The budgets of a pass: a new limit goes into [`Work`] and these three.
impl LayoutContext<'_> {
    /// The work of this pass so far.
    pub(crate) fn spent(&self) -> Work {
        let floats = match self.bfc_depth.checked_sub(1) {
            Some(innermost) => self.bfcs[innermost].budget,
            None => self.float_budget,
        };
        let (fragments, steps) = self.column_budget.used();
        Work {
            floats: floats::WORK_BUDGET - floats,
            units: self.layout_units,
            fragments,
            steps,
            spans: self.grids.spans_used(),
            edges: self.tables.collapsed_edges.used(),
        }
    }

    /// Takes the work of a result of an earlier pass from the budgets.
    pub(crate) fn charge(&mut self, work: Work) {
        let floats = match self.bfc_depth.checked_sub(1) {
            Some(innermost) => &mut self.bfcs[innermost].budget,
            None => &mut self.float_budget,
        };
        *floats = floats.saturating_sub(work.floats);
        self.layout_units = self.layout_units.saturating_add(work.units);
        self.column_budget.charge(work.fragments, work.steps);
        self.grids.charge(work.spans);
        self.tables.collapsed_edges.charge(work.edges);
    }

    /// True if the pass reached one of the limits of [`Work`], so that its
    /// result can depend on the order of the work.
    pub(crate) fn is_limited(&self) -> bool {
        self.float_budget == 0
            || self.float_budget_spent
            || self.column_budget.is_spent()
            || self.grids.is_limited()
            || self.tables.collapsed_edges.is_limited()
    }
}
