//! The restyle after a change of the element states (ADR 0041 section 2)
//! and after DOM changes (ADR 0042): only the elements that the analysis
//! marks, the descendants of its roots that have one of the roots' subject
//! keys, and the children of elements whose style changed are matched and
//! cascaded again; the other styles stay, and the styles of nodes that left
//! the document go.
//!
//! [`restyle_targeted`] walks the flat tree from the document element like
//! `Styler::run`, with the same per-element step, but enters only the
//! elements on the way to work: so the ancestor Bloom filter, the tree
//! scopes, the query container stack and the root font size are those of
//! a full walk. Nothing is written to the style map until the walk ends;
//! a case that this pass cannot handle exactly ([`FullReason`]) leaves the
//! map as it was, and the caller restyles the whole document.

use std::cell::RefCell;
use std::sync::Arc;

use swb_css::MediaEnvironment;
use swb_dom::{Document, FlatScopes, NodeId};
use url::Url;

use super::Styler;
use super::use_instances::is_svg_use;
use crate::ComputedStyle;
use crate::animation::DocumentAnimations;
use crate::animation::transition_properties::TransitionStyle;
use crate::container::{ContainerLog, ContainerSizes};
use crate::custom::CustomProperties;
use crate::dom_changes::{DomChanges, plan_dom};
use crate::element::{DomElement, ElementStates, StateSet};
use crate::hash::{HashMap, HashSet};
use crate::invalidation::{KeySet, Plan, Planner, TARGETED_STATES, flipped};
use crate::node_set::NodeSet;
use crate::paint::{PaintDelta, paint_change};
use crate::style_map::{PseudoKind, PseudoStyles, StyleMap, image_urls_of};
use crate::stylist::Stylist;
use crate::values::{Content, ContentItem, Display};

/// Why a state change needs a restyle of the whole document (ADR 0041
/// section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FullReason {
    /// A state other than hover, active, focus, focus-visible and
    /// focus-within changed, or the dimension sources of images changed.
    OtherStates,
    /// A changed element has a dependency that the analysis does not
    /// handle (`:nth-child(of S)`, some `:has()` shapes).
    Everything,
    /// The root element's font size changed (`rem`).
    RootFontSize,
    /// Counter values may change while pseudo-elements hold counter text,
    /// or the counter text reached its limit.
    Counters,
    /// Too many DOM changes, or the marking would do more work than a full
    /// restyle (ADR 0042 section 5).
    TooLarge,
    /// The document element or the `body` element was inserted or removed
    /// (ADR 0042 section 5).
    Structure,
}

/// A style that a restyle replaced: the style of one element or of one
/// of its pseudo-elements, before and after.
#[derive(Clone, Debug, PartialEq)]
pub struct StylePair {
    /// The element.
    pub node: NodeId,
    /// The pseudo-element, or `None` for the element itself.
    pub pseudo: Option<PseudoKind>,
    /// The style before the restyle (the object that the layout holds).
    pub old: Arc<ComputedStyle>,
    /// The style after it.
    pub new: Arc<ComputedStyle>,
    /// What the change touches.
    pub delta: PaintDelta,
}

/// The changes of a restyle that changed paint properties only (ADR 0044
/// section 9).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintChanges {
    /// The replaced styles.
    pub styles: Vec<StylePair>,
}

/// The inputs of a restyle that stay the same between the old and the new
/// styles: they must be those of the style map that is brought up to date.
/// Only the container sizes may be those of a later layout: a container whose
/// new size gives other answers restyles its readers.
#[derive(Clone, Copy)]
pub struct RestyleInputs<'a> {
    /// The document.
    pub doc: &'a Document,
    /// The stylist.
    pub stylist: &'a Stylist,
    /// The media environment.
    pub env: &'a MediaEnvironment,
    /// The base URL of the author styles.
    pub base_url: &'a Url,
    /// The sizes of the query containers.
    pub sizes: &'a ContainerSizes,
}

/// The result of [`restyle_states`] and [`restyle_targeted`].
#[derive(Clone, Debug, PartialEq)]
pub enum Restyle {
    /// The map is up to date for the new states.
    Done {
        /// True if a style, an ordinal or a `use` instance changed.
        changed: bool,
        /// The elements that were matched and cascaded again.
        restyled: usize,
        /// The image URLs of the new styles (the others were seen before).
        image_urls: Vec<Arc<str>>,
        /// `Some` if `changed` and every change is a change of paint
        /// properties only (ADR 0044 section 9): the layout stays, and the
        /// pairs say which styles to replace in it.
        paint: Option<PaintChanges>,
    },
    /// The map is unchanged; restyle the whole document.
    Full(FullReason),
}

/// Brings `map`, the styles of `doc` for the states `old`, up to date for
/// the states `new`, restyling only the elements that the change can affect
/// (ADR 0041). The other inputs (the DOM, the stylist, the environment)
/// must be those of `map` ([`RestyleInputs`]). On [`Restyle::Full`], `map`
/// is unchanged.
pub fn restyle_states(
    inputs: &RestyleInputs<'_>,
    old: &ElementStates,
    new: &ElementStates,
    map: &mut StyleMap,
) -> Restyle {
    restyle_targeted(inputs, old, new, &DomChanges::default(), map)
}

/// Brings `map`, the styles of `doc` before the DOM changes `dom` and for
/// the states `old`, up to date for the current DOM and the states `new`,
/// restyling only the elements that the changes can affect (ADR 0041, ADR
/// 0042). The other inputs as for [`restyle_states`]. On [`Restyle::Full`],
/// `map` is unchanged.
pub fn restyle_targeted(
    inputs: &RestyleInputs<'_>,
    old: &ElementStates,
    new: &ElementStates,
    dom: &DomChanges,
    map: &mut StyleMap,
) -> Restyle {
    restyle_animated(inputs, old, new, dom, &[], None, None, map)
}

/// [`restyle_targeted`] with the document's animations (ADR 0044 section
/// 3): the elements of `marked` (the owners of animations whose values can
/// have changed) are restyled too, the restyled elements' animation records
/// are brought up to date, and their styles take the animated values. The
/// records of elements without a style or an animation name afterwards are
/// cancelled ([`super::sweep_animations`]). With `transitions`, the
/// restyle is a style change event: the restyled elements' transitions
/// start from their styles in `map` (CSS Transitions 1 §3).
#[allow(clippy::too_many_arguments)]
pub fn restyle_animated(
    inputs: &RestyleInputs<'_>,
    old: &ElementStates,
    new: &ElementStates,
    dom: &DomChanges,
    marked: &[NodeId],
    animations: Option<&RefCell<DocumentAnimations>>,
    transitions: Option<super::TransitionInputs<'_>>,
    map: &mut StyleMap,
) -> Restyle {
    let RestyleInputs {
        doc,
        stylist,
        env,
        base_url,
        sizes,
    } = *inputs;
    let unchanged = Restyle::Done {
        changed: false,
        restyled: 0,
        image_urls: Vec::new(),
        paint: None,
    };
    let changed = old.changes(new) & stylist.state_dependencies();
    let same_sources = Arc::ptr_eq(&old.dimension_sources, &new.dimension_sources)
        || old.dimension_sources == new.dimension_sources;
    if !same_sources || !(changed - TARGETED_STATES).is_empty() {
        return Restyle::Full(FullReason::OtherStates);
    }
    if let Some(reason) = dom.full_reason() {
        return Restyle::Full(reason);
    }
    // The containers whose answers the styles have from other sizes: a layout
    // gave new ones (ADR 0038 section 4).
    let containers = map.container_log().outdated(sizes, map);
    if changed.is_empty() && dom.is_empty() && marked.is_empty() && containers.is_empty() {
        map.update_container_log(ContainerLog::default(), sizes);
        return unchanged;
    }
    if !dom.is_empty() && dom.too_many_added(doc, map.styled_count()) {
        return Restyle::Full(FullReason::TooLarge);
    }
    let index = stylist.invalidation_index();
    // The marking may do at most about the work of a full restyle: a unit
    // of marking (a key check, a lookup) costs far less than the cascade of
    // an element.
    let budget = doc.len().saturating_mul(16).saturating_add(10_000);
    let mut planner = Planner::new(doc, index, stylist.quirks(), budget);
    if !changed.is_empty() {
        planner.flip_states(&flipped(doc, old, new, changed));
    }
    if !dom.is_empty() && !planner.done() {
        plan_dom(&mut planner, dom, old, new, map.use_sources());
    }
    for &node in marked {
        if planner.done() {
            break;
        }
        if doc.element(node).is_some() && doc.is_connected(node) {
            planner.mark_one(node);
        }
    }
    for node in containers {
        if doc.is_connected(node) {
            planner.plan.containers.insert(node);
        }
    }
    let plan = planner.finish();
    if plan.everything {
        return Restyle::Full(FullReason::Everything);
    }
    if plan.too_large {
        return Restyle::Full(FullReason::TooLarge);
    }
    if plan.is_empty() && dom.is_empty() {
        map.update_container_log(ContainerLog::default(), sizes);
        return unchanged;
    }
    // The tables of a full state set cost a pass over the document; the
    // lazy set answers the few elements of a targeted restyle without it.
    let states = StateSet::lazy(doc, new);
    let mut styler = Styler::new(doc, &states, stylist, env, base_url, true, sizes, None);
    styler.animations = animations.map(|a| (a, true));
    styler.change = transitions.map(|t| super::ChangeSource {
        previous: None,
        queried: t.queried,
        element: None,
        pseudos: None,
        all: !t.inherited_only,
        parent_changed: false,
    });
    let changes = styler
        .run_targeted(map, &plan)
        .map(|changes| styler.collect_stale(map, dom, changes));
    match changes {
        Ok(changes) => styler.finish_targeted(&changes, &plan, map, sizes),
        Err(reason) => Restyle::Full(reason),
    }
}

/// An element that the walk visits.
struct Visit {
    node: NodeId,
    /// The parent's style (kept or new).
    parent: Arc<ComputedStyle>,
    /// The display of the parent box, now and in the old styles.
    layout_parent: Option<Display>,
    old_layout_parent: Option<Display>,
    depth: usize,
    scope: NodeId,
    /// True if the element takes a value from its parent that changed: it is
    /// restyled.
    parent_changed: bool,
    /// True if only the custom properties that it inherits changed.
    custom_only: bool,
    /// True inside an inserted subtree (ADR 0042): a moved element with an
    /// old style counts as appearing for the counter pass.
    inserted: bool,
    /// True below a query container that changed or gives other answers: the
    /// elements that read a container are restyled.
    containers_changed: bool,
    /// The subject keys of the roots above the element.
    active: Option<Arc<KeySet>>,
}

/// What the walk computed, applied at the end.
#[derive(Default)]
struct Changes {
    /// The new styles of the elements whose style changed.
    elements: Vec<(NodeId, Arc<ComputedStyle>)>,
    /// The elements of `elements` that had a style before: the old and the
    /// new style (an element that appears is not a paint change).
    replaced: Vec<(NodeId, Arc<ComputedStyle>, Arc<ComputedStyle>)>,
    /// Elements that became `display: none`: their descendants lose their
    /// styles.
    cleared: Vec<NodeId>,
    /// The restyled elements whose pseudo-elements are replaced by those in
    /// `pseudos`.
    pseudo_nodes: Vec<NodeId>,
    pseudos: StyleMap,
    /// A counter input changed (ADR 0041 section 2).
    counter_inputs: bool,
    /// A new pseudo-element style has `counter()` or `counters()`.
    counter_content: bool,
    /// The restyled elements whose styles or pseudo-element styles looked
    /// for a query container (a condition or a container unit).
    readers: NodeSet,
    /// Those whose styles or pseudo-element styles declare or read custom
    /// properties.
    custom_readers: NodeSet,
    /// The styles with other custom properties, by the old style and the
    /// parent's custom properties: elements that shared a style share the new
    /// one.
    passed_on: HashMap<(usize, usize), Arc<ComputedStyle>>,
    /// The flat ancestors of the elements that looked for a query container
    /// at the last restyle; made when a container changes.
    above_readers: Option<NodeSet>,
    /// The restyled elements and those that lost their styles.
    touched: Vec<NodeId>,
    /// The restyled elements (they have a style after the pass).
    styled: NodeSet,
    /// Nodes that left the document or are no longer rendered after DOM
    /// changes: their styles go (ADR 0042 section 3, "Removed styles").
    stale: Vec<NodeId>,
    /// The elements where a descendant reach of the walk ended with
    /// descendants left: a `display: none` element, or a shadow host (its
    /// children may have no slot). These descendants have no style in the map,
    /// but the instance trees of `use` elements that copy them may change.
    hidden_reach: Vec<NodeId>,
    /// The marked elements and the roots of the plan that the walk visited:
    /// it does not come to those without a style.
    reached: NodeSet,
    restyled: usize,
    /// A query container of the walk changed or gives other answers.
    containers_changed: bool,
}

/// True if a style that appears or goes away (a new or removed element or
/// pseudo-element) changes what the counter pass computes: a list item or
/// counter properties. Another element without a box of its own for
/// counters changes no counter value (ADR 0042 section 4).
fn is_counter_input(style: &ComputedStyle) -> bool {
    style.display == Display::ListItem
        || !style.counter_reset.is_empty()
        || !style.counter_increment.is_empty()
        || !style.counter_set.is_empty()
        || has_quotes(style)
}

/// True if the style's `content` has quotation marks, which count levels.
fn has_quotes(style: &ComputedStyle) -> bool {
    matches!(&style.content, Content::Items(items)
        if items.iter().any(|i| matches!(i, ContentItem::Quote { .. })))
}

/// The values of a style that the counter pass reads (ADR 0041 section 2):
/// whether it has a box, its display as far as counters care, and the
/// counter properties.
fn counter_inputs_differ(a: Option<&ComputedStyle>, b: Option<&ComputedStyle>) -> bool {
    let kind = |d: Display| match d {
        Display::None => 0,
        Display::Contents => 1,
        Display::ListItem => 2,
        _ => 3,
    };
    match (a, b) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            kind(a.display) != kind(b.display)
                || a.counter_reset != b.counter_reset
                || a.counter_increment != b.counter_increment
                || a.counter_set != b.counter_set
                || ((has_quotes(a) || has_quotes(b)) && a.content != b.content)
        }
        (Some(s), None) | (None, Some(s)) => is_counter_input(s),
    }
}

/// True if the style's `content` has `counter()`, `counters()` or a
/// quotation mark, which the counter pass writes.
fn has_counters(style: &ComputedStyle) -> bool {
    matches!(&style.content, Content::Items(items)
        if items.iter().any(|i| matches!(i, ContentItem::Counter { .. } | ContentItem::Quote { .. })))
}

/// Notes whether the new pseudo-elements of `node` change a counter input
/// or hold counters.
fn note_pseudo_counters(map: &StyleMap, node: NodeId, inserted: bool, changes: &mut Changes) {
    let (olds, news) = (
        map.pseudo_styles_of(node),
        changes.pseudos.pseudo_styles_of(node),
    );
    if olds.is_none() && news.is_none() {
        return;
    }
    for kind in [PseudoKind::Before, PseudoKind::After, PseudoKind::Marker] {
        let old = olds.and_then(|p| p[kind as usize].as_ref());
        let new = news.and_then(|p| p[kind as usize].as_ref());
        changes.counter_inputs |= counter_inputs_differ(old.map(|s| &**s), new.map(|s| &**s));
        // A moved element's pseudo-elements move with it.
        changes.counter_inputs |=
            inserted && old.into_iter().chain(new).any(|s| is_counter_input(s));
        changes.counter_content |= new.is_some_and(|s| has_counters(s));
    }
}

/// The ancestors by `parent` of the elements of `nodes`, each visited once.
fn ancestors(
    doc: &Document,
    nodes: &NodeSet,
    parent: impl Fn(&Document, NodeId) -> Option<NodeId>,
) -> NodeSet {
    let mut above = NodeSet::default();
    for node in nodes.iter().filter(|&n| doc.get(n).is_some()) {
        let mut current = parent(doc, node);
        while let Some(ancestor) = current.filter(|&n| above.insert(n)) {
            current = parent(doc, ancestor);
        }
    }
    above
}

/// True if both styles are the same object or equal.
fn same(a: &Arc<ComputedStyle>, b: &Arc<ComputedStyle>) -> bool {
    Arc::ptr_eq(a, b) || **a == **b
}

/// The most keys of an active key set. A walk below many nested roots with
/// different keys would copy a growing set at each root (quadratic in the
/// depth); a larger set becomes "any element", which restyles more
/// elements, never fewer.
const MAX_ACTIVE_KEYS: usize = 256;

/// The active key set below `node`: `active` with the keys of `node` if it
/// is a root (a new set only if the root adds keys).
fn enter_root(active: Option<Arc<KeySet>>, root: Option<&Arc<KeySet>>) -> Option<Arc<KeySet>> {
    let Some(root) = root else {
        return active;
    };
    match active {
        Some(a) if a.contains_all(root) => Some(a),
        Some(a) if a.len() + root.len() > MAX_ACTIVE_KEYS => Some(Arc::new(KeySet::any())),
        Some(a) => {
            let mut merged = (*a).clone();
            merged.merge(root);
            Some(Arc::new(merged))
        }
        None => Some(Arc::clone(root)),
    }
}

/// Which children of an element the change of its style restyles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Children {
    /// None: the style did not change.
    None,
    /// Those that take the value of a property that is not inherited from the
    /// parent, and the animated ones: the inherited values are the same.
    Dependent,
    /// All, but the inherited values differ only in the custom properties: an
    /// element that does not read them takes them without a new match.
    Custom,
    /// All.
    All,
}

/// Which children the change of a style from `old` to `new` restyles.
fn children_of_change(old: &ComputedStyle, new: &ComputedStyle) -> Children {
    if !old.passes_same_longhands(new) {
        Children::All
    } else if same_custom(
        old.custom_properties.as_ref(),
        new.custom_properties.as_ref(),
    ) {
        Children::Dependent
    } else {
        Children::Custom
    }
}

/// True if both custom-property maps are the same object or equal.
fn same_custom(a: Option<&Arc<CustomProperties>>, b: Option<&Arc<CustomProperties>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
        (None, None) => true,
        _ => false,
    }
}

/// The display of the box that the children of an element with `style` are in,
/// if the element itself is in a box of the display `outer`.
fn passed_box(style: &ComputedStyle, outer: Option<Display>) -> Option<Display> {
    match style.display {
        Display::Contents => outer,
        display => Some(display),
    }
}

/// What the walk does below a visited element: the style that its children
/// inherit, the boxes it passes on (now and before), and which of its
/// children are restyled.
struct Descend {
    style: Arc<ComputedStyle>,
    layout_parent: Option<Display>,
    old_layout_parent: Option<Display>,
    children: Children,
    active: Option<Arc<KeySet>>,
    /// True if the element was pushed on the query container stack.
    pushed: bool,
    /// True inside an inserted subtree.
    inserted: bool,
    /// See [`Visit::containers_changed`].
    containers_changed: bool,
}

impl Styler<'_> {
    /// The pruned walk (ADR 0041 section 2). Fails with the reason of a
    /// late fallback.
    fn run_targeted(&mut self, map: &StyleMap, plan: &Plan) -> Result<Changes, FullReason> {
        let mut changes = Changes {
            pseudos: StyleMap::with_capacity(0),
            ..Changes::default()
        };
        let Some(root) = self.doc.document_element() else {
            return Ok(changes);
        };
        // The walk does not read the `style` attributes of the elements it
        // skips; this only turns on the tracking of container unit reads.
        self.attribute_units = true;
        let shadow = self.doc.has_shadow_state();
        let mut stack = vec![Visit {
            node: root,
            parent: Arc::clone(&self.cx.initial),
            layout_parent: None,
            old_layout_parent: None,
            depth: 0,
            scope: NodeId::DOCUMENT,
            parent_changed: false,
            custom_only: false,
            inserted: false,
            containers_changed: false,
            active: None,
        }];
        let mut path: Vec<NodeId> = Vec::new();
        let mut children = Vec::new();
        let mut scopes = FlatScopes::default();
        while let Some(visit) = stack.pop() {
            while path.len() > visit.depth {
                if let Some(ancestor) = path.pop() {
                    self.containers.pop_if(ancestor);
                    self.leave_filter(ancestor);
                }
            }
            let node = visit.node;
            let Some(el) = DomElement::new(self.doc, node, self.states) else {
                continue;
            };
            let Some(descend) = self.visit_targeted(&el, &visit, root, map, plan, &mut changes)?
            else {
                continue;
            };
            let all = matches!(descend.children, Children::Custom | Children::All)
                || descend.active.is_some();
            // The ways to the readers of query containers, if a container changed.
            let readers = if descend.containers_changed && !all {
                let above = changes.above_readers.get_or_insert_with(|| {
                    ancestors(self.doc, map.container_readers(), Document::flat_parent)
                });
                Some((map.container_readers(), &*above))
            } else {
                None
            };
            children.clear();
            children.extend(self.doc.flat_element_children(node).filter(|c| {
                all || self.takes_change(*c, map, descend.children)
                    || plan.below.contains(c)
                    || plan.marked.contains(c)
                    || plan.roots.contains_key(c)
                    || plan.containers.contains(c)
                    || readers.is_some_and(|(r, above)| r.contains(*c) || above.contains(*c))
            }));
            if !children.is_empty() {
                self.filter_due.push(node);
                path.push(node);
            } else if descend.pushed {
                self.containers.pop_if(node);
            }
            let child_scope = if shadow {
                scopes.of_children(self.doc, node, visit.scope)
            } else {
                visit.scope
            };
            for &child in children.iter().rev() {
                stack.push(Visit {
                    node: child,
                    parent: Arc::clone(&descend.style),
                    layout_parent: descend.layout_parent,
                    old_layout_parent: descend.old_layout_parent,
                    depth: visit.depth + 1,
                    scope: child_scope,
                    parent_changed: self.takes_change(child, map, descend.children),
                    custom_only: descend.children == Children::Custom
                        && !self.takes_change(child, map, Children::Dependent),
                    inserted: descend.inserted,
                    containers_changed: descend.containers_changed,
                    active: descend.active.clone(),
                });
            }
        }
        Ok(changes)
    }

    /// Adds the ancestors of the walk to the ancestor filter, before an
    /// element is matched.
    fn fill_filter(&mut self) {
        let quirks = self.cx.quirks;
        for ancestor in self.filter_due.drain(..) {
            if let (Some(filter), Some(e)) = (&mut self.filter, self.doc.element(ancestor)) {
                filter.push_element(e, quirks);
            }
        }
    }

    /// Takes the last ancestor of the walk out of the ancestor filter.
    fn leave_filter(&mut self, ancestor: NodeId) {
        if self.filter_due.pop_if(|due| *due == ancestor).is_some() {
            return;
        }
        if let (Some(filter), Some(e)) = (&mut self.filter, self.doc.element(ancestor)) {
            filter.pop_element(e, self.cx.quirks);
        }
    }

    /// True if the element `child` is restyled because of its parent's style,
    /// which changed for its `children`.
    fn takes_change(&self, child: NodeId, map: &StyleMap, children: Children) -> bool {
        match children {
            Children::None => false,
            Children::Custom | Children::All => true,
            Children::Dependent => {
                map.get(child).is_none_or(|style| style.inherits_reset)
                    || self.has_animations(child)
            }
        }
    }

    /// Visits one element of the walk: restyles it if it needs it (with its
    /// pseudo-elements) and says what to do below it; `None` if the walk does
    /// not go below it (no style, or `display: none`).
    fn visit_targeted(
        &mut self,
        el: &DomElement<'_>,
        visit: &Visit,
        root: NodeId,
        map: &StyleMap,
        plan: &Plan,
        changes: &mut Changes,
    ) -> Result<Option<Descend>, FullReason> {
        let node = el.node_id();
        let is_root = node == root;
        self.scope = visit.scope;
        let active = enter_root(visit.active.clone(), plan.roots.get(&node));
        let marked = plan.marked.contains(&node);
        if marked || plan.roots.contains_key(&node) {
            changes.reached.insert(node);
        }
        let inserted = visit.inserted || plan.inserted.contains(&node);
        let old = map.get(node).cloned();
        let resized = plan.containers.contains(&node);
        // (A container's pseudo-elements read it: its own mark as a reader.)
        let mut restyle = marked
            || ((visit.containers_changed || resized) && map.container_readers().contains(node))
            || active
                .as_ref()
                .is_some_and(|a| a.matches(el.data(), self.cx.quirks));
        let passed_on = old
            .as_ref()
            .filter(|old| visit.custom_only && !restyle && self.only_passes_custom(node, old, map))
            .map(|old| self.pass_on_custom(node, old, &visit.parent, changes));
        restyle |= visit.parent_changed && passed_on.is_none();
        if let Some(change) = &mut self.change {
            change.element.clone_from(&old);
            change.pseudos = map.pseudo_styles_of(node).cloned();
            change.parent_changed = visit.parent_changed;
        }
        // The style that the transitions of the children start from, before and
        // after: they can see a change that the style itself does not show.
        let mut keeps = restyle && self.kept_style(node).is_some();
        let (style, changed) = if restyle {
            self.restyle_one(el, visit, (is_root, inserted), old.as_ref(), changes)?
        } else if let Some(passed_on) = passed_on {
            passed_on
        } else if let Some(old) = old.clone() {
            (old, false)
        } else {
            // No style: not rendered, as in a full restyle.
            return Ok(None);
        };
        if is_root {
            self.enter_root_style(&style);
        }
        if active.is_some()
            && (style.display == Display::None || self.doc.shadow_root(node).is_some())
        {
            changes.hidden_reach.push(node);
        }
        if style.display == Display::None {
            if restyle {
                self.note_reads(node, changes);
                if old.as_ref().is_some_and(|o| o.display != Display::None) {
                    self.clear_subtree(map, node, changes);
                }
            }
            return Ok(None);
        }
        let pushed = self.containers.push(node, &style);
        let layout_parent = passed_box(&style, visit.layout_parent);
        let old_layout_parent = old
            .as_ref()
            .and_then(|old| passed_box(old, visit.old_layout_parent));
        if restyle {
            if let Some(change) = &mut self.change {
                change.parent_changed |= changed;
            }
            if changed && old.is_some() && marked {
                self.note_value_changed(node);
            }
            self.style_pseudo_elements(el, &style, layout_parent, &mut changes.pseudos);
            self.note_reads(node, changes);
            note_pseudo_counters(map, node, inserted, changes);
        }
        let other_answers = |old: &Arc<ComputedStyle>| {
            let sizes = self.containers.sizes();
            map.container_log()
                .changes_answers(node, old, &style, sizes)
        };
        let containers_changed = visit.containers_changed
            || resized
            || (changed && old.as_ref().is_some_and(other_answers));
        changes.containers_changed |= containers_changed;
        keeps |= changed && self.kept_style(node).is_some();
        let children = match &old {
            _ if super::has_items(layout_parent) != super::has_items(old_layout_parent) => {
                Children::All
            }
            _ if !changed => Children::None,
            Some(old) if !keeps => children_of_change(old, &style),
            _ => Children::All,
        };
        Ok(Some(Descend {
            style,
            layout_parent,
            old_layout_parent,
            children,
            active,
            pushed,
            inserted,
            containers_changed,
        }))
    }

    /// The root element has `style`: the units of the others read its fonts.
    fn enter_root_style(&mut self, style: &ComputedStyle) {
        self.cx.root_font_size = style.font_size;
        self.cx.root_line_height = style.line_height_px();
        self.containers.set_root_font_size(style.font_size);
    }

    /// Notes what the styles of `node` and of its pseudo-elements, computed just
    /// now, read: a query container, custom properties.
    fn note_reads(&mut self, node: NodeId, changes: &mut Changes) {
        if self.containers.take_read() {
            changes.readers.insert(node);
        }
        if self.cx.custom_read.get() {
            changes.custom_readers.insert(node);
        }
        changes.pseudo_nodes.push(node);
    }

    /// True if other custom properties of the parent change nothing in the
    /// style `old` of `node` but the custom properties that it passes on.
    fn only_passes_custom(&self, node: NodeId, old: &ComputedStyle, map: &StyleMap) -> bool {
        map.only_passes_custom(node)
            && !TransitionStyle::may_transition(old)
            && self.kept_style(node).is_none()
            // (The style without the effects of scripts inherits them too.)
            && old.unscripted.is_none()
    }

    /// The style of the element `node`, which was `old`, with the custom
    /// properties that it inherits from `parent`, and whether that changes it.
    /// The element declares none and no value reads them.
    fn pass_on_custom(
        &self,
        node: NodeId,
        old: &Arc<ComputedStyle>,
        parent: &ComputedStyle,
        changes: &mut Changes,
    ) -> (Arc<ComputedStyle>, bool) {
        let passed = parent.custom_properties.as_ref();
        let key = (
            Arc::as_ptr(old).addr(),
            passed.map_or(0, |p| Arc::as_ptr(p).addr()),
        );
        let new = changes.passed_on.entry(key).or_insert_with(|| {
            let custom = self.inherited_custom(passed);
            if same_custom(old.custom_properties.as_ref(), custom.as_ref()) {
                return Arc::clone(old);
            }
            let mut style = (**old).clone();
            style.custom_properties = custom;
            Arc::new(style)
        });
        let new = Arc::clone(new);
        if Arc::ptr_eq(old, &new) {
            return (new, false);
        }
        changes.touched.push(node);
        changes.styled.insert(node);
        changes.elements.push((node, Arc::clone(&new)));
        changes
            .replaced
            .push((node, Arc::clone(old), Arc::clone(&new)));
        (new, true)
    }

    /// Matches and cascades one element again, the root element if `is_root`, one
    /// of an inserted subtree if `inserted`. Returns its style (the old object
    /// if equal) and whether it changed; fails on a late fallback.
    fn restyle_one(
        &mut self,
        el: &DomElement<'_>,
        visit: &Visit,
        (is_root, inserted): (bool, bool),
        old: Option<&Arc<ComputedStyle>>,
        changes: &mut Changes,
    ) -> Result<(Arc<ComputedStyle>, bool), FullReason> {
        let node = el.node_id();
        self.fill_filter();
        self.containers.take_read();
        self.cx.custom_read.set(false);
        // The custom-property pool gets the element's old map, so that an
        // unchanged map keeps its object (ADR 0007): only these, not the maps
        // of the whole document.
        if let Some(custom) = old.and_then(|o| o.custom_properties.as_ref()) {
            self.cx.custom_pool.seed(custom);
        }
        let new = self.style_element(el, &visit.parent, visit.layout_parent, is_root);
        if self.containers.take_read() {
            changes.readers.insert(node);
        }
        changes.restyled += 1;
        changes.touched.push(node);
        changes.styled.insert(node);
        // A moved element changes the counters where it left and where it arrived.
        changes.counter_inputs |=
            inserted && (is_counter_input(&new) || old.is_some_and(|old| is_counter_input(old)));
        let Some(old) = old else {
            changes.counter_inputs |= is_counter_input(&new);
            changes.elements.push((node, Arc::clone(&new)));
            return Ok((new, true));
        };
        if same(old, &new) {
            return Ok((Arc::clone(old), false));
        }
        // `rem` and `rlh` of every element depend on the root's font size and
        // line height.
        if is_root
            && (old.font_size != new.font_size || old.line_height_px() != new.line_height_px())
        {
            return Err(FullReason::RootFontSize);
        }
        changes.counter_inputs |= counter_inputs_differ(Some(old), Some(&new));
        changes.elements.push((node, Arc::clone(&new)));
        changes
            .replaced
            .push((node, Arc::clone(old), Arc::clone(&new)));
        Ok((new, true))
    }

    /// Adds the nodes whose styles go after the DOM changes `dom` (ADR 0042
    /// section 3, "Removed styles"): in the current subtrees of the inserted
    /// and removed roots, each node with a style that the walk did not
    /// restyle. Such a node left the document or is below an element
    /// without a box. A restyled root's subtree was walked; a node that an
    /// earlier root's walk visited is skipped with its subtree.
    fn collect_stale(&self, map: &StyleMap, dom: &DomChanges, mut changes: Changes) -> Changes {
        let doc = self.doc;
        let mut visited: HashSet<NodeId> = HashSet::default();
        let mut stack = Vec::new();
        for &root in dom.roots() {
            if doc.get(root).is_none() || changes.styled.contains(root) {
                continue;
            }
            stack.push(root);
            while let Some(n) = stack.pop() {
                if !visited.insert(n) {
                    continue;
                }
                stack.extend(doc.children(n));
                if let Some(shadow) = doc.shadow_root(n) {
                    stack.push(shadow);
                }
                if changes.styled.contains(n) {
                    continue;
                }
                let Some(old) = map.get(n) else {
                    continue;
                };
                changes.counter_inputs |= is_counter_input(old)
                    || [PseudoKind::Before, PseudoKind::After, PseudoKind::Marker]
                        .into_iter()
                        .filter_map(|kind| map.pseudo(n, kind))
                        .any(|s| is_counter_input(s));
                changes.touched.push(n);
                changes.stale.push(n);
            }
        }
        changes
    }

    /// Notes the descendants of `node`, which became `display: none`, as
    /// losing their styles.
    fn clear_subtree(&self, map: &StyleMap, node: NodeId, changes: &mut Changes) {
        changes.cleared.push(node);
        let mut stack: Vec<NodeId> = self.doc.flat_element_children(node).collect();
        while let Some(n) = stack.pop() {
            if map.get(n).is_none() {
                continue;
            }
            changes.touched.push(n);
            stack.extend(self.doc.flat_element_children(n));
        }
    }

    /// Applies the changes of the walk to `map`, runs the counter pass and
    /// the instances of `use` elements again when they need it, and compares
    /// (ADR 0041 sections 2 and 3).
    fn finish_targeted(
        &mut self,
        changes: &Changes,
        plan: &Plan,
        map: &mut StyleMap,
        sizes: &ContainerSizes,
    ) -> Restyle {
        let (counter_text, counter_limit) = map.counter_flags();
        let counter_inputs = changes.counter_inputs || plan.counter_inputs;
        let resolve = counter_inputs || changes.counter_content;
        if resolve && (counter_limit || (counter_inputs && counter_text)) {
            return Restyle::Full(FullReason::Counters);
        }
        let mut changed = !changes.elements.is_empty()
            || !changes.cleared.is_empty()
            || !changes.stale.is_empty();
        // True if something other than the styles of existing elements and
        // pseudo-elements changed: the layout cannot stay (ADR 0044
        // section 9).
        let mut structural = !changes.cleared.is_empty()
            || !changes.stale.is_empty()
            || changes.replaced.len() != changes.elements.len();
        map.fit(self.doc.len());
        for &node in &changes.stale {
            map.clear_element(node);
        }
        let mut image_urls = image_urls_of(changes.elements.iter().map(|(_, s)| s));
        for (node, style) in &changes.elements {
            map.set(*node, Arc::clone(style));
        }
        for &node in &changes.cleared {
            let mut stack: Vec<NodeId> = self.doc.flat_element_children(node).collect();
            while let Some(n) = stack.pop() {
                if map.get(n).is_none() {
                    continue;
                }
                map.clear_element(n);
                stack.extend(self.doc.flat_element_children(n));
            }
        }
        // The pseudo-elements: the old ones, to compare after the counter
        // pass (which writes counter text into the new ones).
        let old_pseudos: Vec<(NodeId, PseudoStyles)> = changes
            .pseudo_nodes
            .iter()
            .map(|&node| (node, map.pseudos_of(node)))
            .collect();
        for &node in &changes.pseudo_nodes {
            map.replace_pseudos(node, changes.pseudos.pseudos_of(node));
        }
        let before = resolve.then(|| map.ordinals().clone());
        // The ordinals of the default summaries that the walk set, before
        // the counter pass (which overwrites those of list items; without it,
        // a `details` that is a list item itself keeps its own).
        for (&node, &value) in changes.pseudos.ordinals() {
            if resolve || map.list_item_ordinal(node).is_none() {
                map.set_list_item_ordinal(node, value);
            }
        }
        if let Some(before) = before {
            map.reset_ordinals();
            // The level of a quotation mark can change in a style that was not computed
            // again.
            let quotes_changed = crate::counters::resolve(self.doc, map);
            changed |= quotes_changed;
            structural |= quotes_changed;
            let ordinals_changed = *map.ordinals() != before;
            changed |= ordinals_changed;
            structural |= ordinals_changed;
        }
        let pseudo_changes = compare_pseudos(map, old_pseudos, &mut image_urls);
        changed |= pseudo_changes.changed;
        structural |= pseudo_changes.structural;
        self.sweep(map);
        if plan.uses || self.uses_outdated(changes, plan, map) {
            let (instances, root_uses) = map.take_instances();
            self.expand_uses(map);
            let instances_changed = !map.same_instances(&instances, &root_uses);
            changed |= instances_changed;
            structural |= instances_changed;
            if !instances_changed {
                map.put_instances((instances, root_uses));
            }
        }
        for &node in &changes.pseudo_nodes {
            map.set_container_reader(node, changes.readers.contains(node));
            map.set_custom_reader(node, changes.custom_readers.contains(node));
        }
        map.update_container_log(self.containers.take_log(), sizes);
        if changed && map.has_hidden_contents() {
            map.recompute_hidden_contents();
        }
        image_urls.dedup();
        let paint = (changed && !structural)
            .then(|| self.paint_changes(changes, pseudo_changes.pairs))
            .flatten();
        Restyle::Done {
            changed,
            restyled: changes.restyled,
            image_urls,
            paint,
        }
    }

    /// The paint changes of the walk if every replaced style differs from
    /// its old style in paint properties only (ADR 0044 section 9), else
    /// `None`. The comparison runs only for styles that changed.
    fn paint_changes(&self, changes: &Changes, pseudos: Vec<PseudoPair>) -> Option<PaintChanges> {
        let mut styles = Vec::with_capacity(changes.replaced.len() + pseudos.len());
        for (node, old, new) in &changes.replaced {
            // A hazard of the SVG content that layout bakes in (clip
            // paths, `use` copies, symbols).
            if svg_content_hazard(self.doc, *node) {
                return None;
            }
            let delta = paint_change(old, new)?;
            styles.push(StylePair {
                node: *node,
                pseudo: None,
                old: Arc::clone(old),
                new: Arc::clone(new),
                delta,
            });
        }
        for (node, kind, old, new) in pseudos {
            let delta = paint_change(&old, &new)?;
            styles.push(StylePair {
                node,
                pseudo: Some(kind),
                old,
                new,
                delta,
            });
        }
        Some(PaintChanges { styles })
    }

    /// True if the instance trees of `use` elements may differ from those
    /// that a full restyle makes: a `use` element was restyled or lost its
    /// style (also one that had no style, and so no instance, before), an
    /// element that an instance copies was restyled or would be if it had a
    /// style in the document ([`Changes::hidden_reach`]), or a query container
    /// changed, which the styles of an instance may read.
    fn uses_outdated(&self, changes: &Changes, plan: &Plan, map: &StyleMap) -> bool {
        if changes
            .touched
            .iter()
            .any(|&n| self.doc.element(n).is_some_and(is_svg_use))
        {
            return true;
        }
        let Some(uses) = map.use_sources().filter(|_| map.has_instances()) else {
            return false;
        };
        if changes.containers_changed || changes.touched.iter().any(|&n| uses.nodes.contains(n)) {
            return true;
        }
        let hidden: Vec<NodeId> = plan
            .targets()
            .filter(|&n| !changes.reached.contains(n))
            .chain(changes.hidden_reach.iter().copied())
            .collect();
        if hidden.is_empty() {
            return false;
        }
        let flat = ancestors(self.doc, &uses.nodes, Document::flat_parent);
        let tree = ancestors(self.doc, &uses.nodes, Document::parent);
        hidden
            .into_iter()
            .any(|n| uses.nodes.contains(n) || flat.contains(n) || tree.contains(n))
    }
}

/// A pseudo-element style that a restyle replaced: the element, the kind,
/// the old and the new style.
type PseudoPair = (NodeId, PseudoKind, Arc<ComputedStyle>, Arc<ComputedStyle>);

/// What the comparison of the pseudo-element styles found.
#[derive(Default)]
struct PseudoChanges {
    /// A pseudo-element style changed, appeared or went.
    changed: bool,
    /// One appeared or went (a box appears or goes).
    structural: bool,
    /// The styles that changed.
    pairs: Vec<PseudoPair>,
}

/// Compares the pseudo-element styles of the restyled elements with the
/// old ones `old_pseudos`, after the counter pass. An equal style keeps the
/// old object. The image URLs of changed styles go to `image_urls`.
fn compare_pseudos(
    map: &mut StyleMap,
    old_pseudos: Vec<(NodeId, PseudoStyles)>,
    image_urls: &mut Vec<Arc<str>>,
) -> PseudoChanges {
    let mut found = PseudoChanges::default();
    for (node, old) in old_pseudos {
        let mut new = map.pseudos_of(node);
        let mut kept = false;
        for (kind, (old, new)) in PseudoKind::ALL
            .into_iter()
            .zip(old.iter().zip(new.iter_mut()))
        {
            match (old, &*new) {
                (Some(a), Some(b)) if same(a, b) => {
                    // Keep the old object.
                    *new = Some(Arc::clone(a));
                    kept = true;
                }
                (None, None) => {}
                (Some(a), Some(b)) => {
                    found.changed = true;
                    found.pairs.push((node, kind, Arc::clone(a), Arc::clone(b)));
                    image_urls.extend(image_urls_of(std::iter::once(b)));
                }
                _ => {
                    found.changed = true;
                    found.structural = true;
                    if let Some(b) = &*new {
                        image_urls.extend(image_urls_of(std::iter::once(b)));
                    }
                }
            }
        }
        if kept {
            map.replace_pseudos(node, new);
        }
    }
    found
}

/// True if `node` is an SVG element whose style layout bakes into content
/// other than the drawing of a shape or a group: a clip path, a symbol,
/// a `use` element or something inside one (`layout/src/svg/mod.rs`). A
/// change of its style is not a paint change. Elements outside SVG and
/// plain shapes, groups, texts and elements that draw nothing below an
/// `<svg>` are not hazards.
fn svg_content_hazard(doc: &Document, node: NodeId) -> bool {
    let plain = |n: NodeId| {
        doc.element(n).is_some_and(|e| {
            // The styles of animation elements change with the values that
            // they inherit from their animated targets.
            swb_dom::is_svg_animation_element(e)
                || (e.name.ns == swb_dom::ns!(svg)
                    && matches!(
                        &**e.local_name(),
                        "svg"
                            | "g"
                            | "a"
                            | "path"
                            | "rect"
                            | "circle"
                            | "ellipse"
                            | "line"
                            | "polyline"
                            | "polygon"
                            // A text keeps its shaped glyphs on a paint change
                            // (ADR 0049 section 6).
                            | "text"
                            | "tspan"
                            // Elements that draw nothing.
                            | "title"
                            | "desc"
                    ))
        })
    };
    let in_svg = |n: NodeId| {
        doc.element(n)
            .is_some_and(|e| e.name.ns == swb_dom::ns!(svg))
    };
    if !in_svg(node) {
        return false;
    }
    let mut at = Some(node);
    while let Some(n) = at.filter(|&n| in_svg(n)) {
        if !plain(n) {
            return true;
        }
        at = doc.parent(n);
    }
    false
}
