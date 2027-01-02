//! The apply step of a targeted restyle (ADR 0041 sections 2 and 3): what
//! the walk computed ([`Changes`]) goes into the style map, then the counter
//! pass and the `use` instances run again where they need it, and the result
//! is compared with the old styles.

use std::sync::Arc;

use swb_dom::{Document, NodeId};
use swb_hash::{HashMap, HashSet};

use super::{
    FullReason, PaintChanges, Restyle, StylePair, Styler, ancestors, is_counter_input, is_svg_use,
    same,
};
use crate::ComputedStyle;
use crate::container::ContainerSizes;
use crate::dom_changes::DomChanges;
use crate::invalidation::Plan;
use crate::node_set::NodeSet;
use crate::paint::paint_change;
use crate::style_map::{PseudoKind, PseudoStyles, StyleMap, image_urls_of};

/// What the walk computed, applied at the end.
#[derive(Default)]
pub(super) struct Changes {
    /// The new styles of the elements whose style changed.
    pub(super) elements: Vec<(NodeId, Arc<ComputedStyle>)>,
    /// The elements of `elements` that had a style before: the old and the
    /// new style (an element that appears is not a paint change).
    pub(super) replaced: Vec<(NodeId, Arc<ComputedStyle>, Arc<ComputedStyle>)>,
    /// Elements that became `display: none`: their descendants lose their
    /// styles.
    pub(super) cleared: Vec<NodeId>,
    /// The restyled elements whose pseudo-elements are replaced by those in
    /// `pseudos`.
    pub(super) pseudo_nodes: Vec<NodeId>,
    pub(super) pseudos: StyleMap,
    /// A counter input changed (ADR 0041 section 2).
    pub(super) counter_inputs: bool,
    /// A new pseudo-element style has `counter()` or `counters()`.
    pub(super) counter_content: bool,
    /// The restyled elements whose styles or pseudo-element styles looked
    /// for a query container (a condition or a container unit).
    pub(super) readers: NodeSet,
    /// Those whose styles or pseudo-element styles declare or read custom
    /// properties.
    pub(super) custom_readers: NodeSet,
    /// The styles with other custom properties, by the old style and the
    /// parent's custom properties: elements that shared a style share the new
    /// one.
    pub(super) passed_on: HashMap<(usize, usize), Arc<ComputedStyle>>,
    /// The flat ancestors of the elements that looked for a query container
    /// at the last restyle; made when a container changes.
    pub(super) above_readers: Option<NodeSet>,
    /// The restyled elements and those that lost their styles.
    pub(super) touched: Vec<NodeId>,
    /// The restyled elements (they have a style after the pass).
    pub(super) styled: NodeSet,
    /// Nodes that left the document or are no longer rendered after DOM
    /// changes: their styles go (ADR 0042 section 3, "Removed styles").
    pub(super) stale: Vec<NodeId>,
    /// The elements where a descendant reach of the walk ended with
    /// descendants left: a `display: none` element, or a shadow host (its
    /// children may have no slot). These descendants have no style in the map,
    /// but the instance trees of `use` elements that copy them may change.
    pub(super) hidden_reach: Vec<NodeId>,
    /// The marked elements and the roots of the plan that the walk visited:
    /// it does not come to those without a style.
    pub(super) reached: NodeSet,
    pub(super) restyled: usize,
    /// A query container of the walk changed or gives other answers.
    pub(super) containers_changed: bool,
}

impl Styler<'_> {
    /// Adds the nodes whose styles go after the DOM changes `dom` (ADR 0042
    /// section 3, "Removed styles"): in the current subtrees of the inserted
    /// and removed roots, each node with a style that the walk did not
    /// restyle. Such a node left the document or is below an element
    /// without a box. A restyled root's subtree was walked; a node that an
    /// earlier root's walk visited is skipped with its subtree.
    pub(super) fn collect_stale(
        &self,
        map: &StyleMap,
        dom: &DomChanges,
        mut changes: Changes,
    ) -> Changes {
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

    /// Applies the changes of the walk to `map`, runs the counter pass and
    /// the instances of `use` elements again when they need it, and compares
    /// (ADR 0041 sections 2 and 3).
    pub(super) fn finish_targeted(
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
