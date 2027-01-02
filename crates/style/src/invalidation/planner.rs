//! Marking: turns the changes of element states and of the DOM into the
//! [`Plan`] of a targeted restyle, by the entries of the
//! [`InvalidationIndex`] (ADR 0041 section 2, ADR 0042 section 2).

use std::collections::hash_map::Entry;
use std::sync::Arc;

use swb_css::{ElementState, StateReach};
use swb_dom::{Document, NodeId};
use swb_hash::{HashMap, HashSet};

use super::{InvalidationIndex, KeySet};
use crate::element::{CONTROL_STATES, ElementStates};

/// What a change restyles (ADR 0041 section 2, "Marking"; ADR 0042 section
/// 2).
#[derive(Debug, Default)]
pub(crate) struct Plan {
    /// Elements to restyle.
    pub(crate) marked: HashSet<NodeId>,
    /// Roots whose descendants with one of the keys are restyled.
    pub(crate) roots: HashMap<NodeId, Arc<KeySet>>,
    /// The flat ancestors of the marked elements and of the roots: the
    /// walk enters them.
    pub(crate) below: HashSet<NodeId>,
    /// The roots of inserted subtrees (also roots in `roots`).
    pub(crate) inserted: HashSet<NodeId>,
    /// The query containers whose new sizes give other answers: the elements
    /// below them that read a container are restyled.
    pub(crate) containers: HashSet<NodeId>,
    /// A dependency that the analysis does not handle: restyle all.
    pub(crate) everything: bool,
    /// The marking did more work than a full restyle would.
    pub(crate) too_large: bool,
    /// An attribute that the counter pass reads changed.
    pub(crate) counter_inputs: bool,
    /// The instance trees of `use` elements may change (an ID, a reference
    /// or the tree changed in a document with `use` elements).
    pub(crate) uses: bool,
}

impl Plan {
    /// True if nothing is restyled.
    pub(crate) fn is_empty(&self) -> bool {
        self.marked.is_empty()
            && self.roots.is_empty()
            && self.containers.is_empty()
            && !self.everything
            && !self.too_large
    }

    /// The marked elements and the roots (an element can be both).
    pub(crate) fn targets(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.marked.iter().chain(self.roots.keys()).copied()
    }

    /// Marks the flat ancestors of the marked elements, of the roots and of
    /// the containers: each ancestor once.
    fn mark_ancestors(&mut self, doc: &Document) {
        let starts: Vec<NodeId> = self
            .marked
            .iter()
            .chain(self.roots.keys())
            .chain(&self.containers)
            .copied()
            .collect();
        for start in starts {
            let mut current = doc.flat_parent(start);
            while let Some(node) = current {
                if !self.below.insert(node) {
                    break;
                }
                current = doc.flat_parent(node);
            }
        }
    }
}

/// The element and its flat ancestor elements, as `StateSet` makes the
/// hover, active and focus chains.
fn chain(doc: &Document, node: Option<NodeId>) -> HashSet<NodeId> {
    let Some(node) = node.filter(|&n| doc.get(n).is_some()) else {
        return HashSet::default();
    };
    std::iter::once(node)
        .chain(doc.flat_ancestors(node))
        .filter(|&n| doc.element(n).is_some())
        .collect()
}

/// The hosts whose shadow trees hold `focus` (they match `:focus`).
fn focus_hosts(doc: &Document, focus: Option<NodeId>) -> HashSet<NodeId> {
    let mut hosts = HashSet::default();
    let Some(mut at) = focus.filter(|&n| doc.get(n).is_some()) else {
        return hosts;
    };
    while let Some(host) = doc.shadow_host(doc.root(at)) {
        if !hosts.insert(host) {
            break;
        }
        at = host;
    }
    hosts
}

/// The control states that differ between two maps, per element.
fn control_flips(
    a: &HashMap<NodeId, ElementState>,
    b: &HashMap<NodeId, ElementState>,
    add: &mut dyn FnMut(NodeId, ElementState),
) {
    for (&node, &state) in a {
        let flips = match b.get(&node) {
            Some(&other) => (state ^ other) & CONTROL_STATES,
            None => CONTROL_STATES,
        };
        if !flips.is_empty() {
            add(node, flips);
        }
    }
    for &node in b.keys() {
        if !a.contains_key(&node) {
            add(node, CONTROL_STATES);
        }
    }
}

/// The elements whose flags among `changed` (a subset of
/// [`TARGETED_STATES`]) differ between `old` and `new`, with those flags
/// (ADR 0041 section 1, "Terms"). The sets may be larger than needed.
pub(crate) fn flipped(
    doc: &Document,
    old: &ElementStates,
    new: &ElementStates,
    changed: ElementState,
) -> Vec<(NodeId, ElementState)> {
    let mut flips: HashMap<NodeId, ElementState> = HashMap::default();
    let mut add = |node: NodeId, flag: ElementState| {
        *flips.entry(node).or_default() |= flag;
    };
    let pairs = [
        (old.hover, new.hover, ElementState::HOVER),
        (old.active, new.active, ElementState::ACTIVE),
        (old.focus, new.focus, ElementState::FOCUS_WITHIN),
    ];
    for (a, b, flag) in pairs {
        if changed.intersects(flag) && a != b {
            let (a, b) = (chain(doc, a), chain(doc, b));
            for &node in a.symmetric_difference(&b) {
                add(node, flag);
            }
        }
    }
    if changed.intersects(ElementState::FOCUS) && old.focus != new.focus {
        for node in [old.focus, new.focus].into_iter().flatten() {
            add(node, ElementState::FOCUS);
        }
        let (a, b) = (focus_hosts(doc, old.focus), focus_hosts(doc, new.focus));
        for &node in a.symmetric_difference(&b) {
            add(node, ElementState::FOCUS);
        }
    }
    if changed.intersects(ElementState::FOCUS_VISIBLE)
        && (old.focus != new.focus || old.focus_visible != new.focus_visible)
    {
        for node in [old.focus, new.focus].into_iter().flatten() {
            add(node, ElementState::FOCUS_VISIBLE);
        }
    }
    if changed.intersects(ElementState::TARGET) && old.target != new.target {
        for node in [old.target, new.target].into_iter().flatten() {
            add(node, ElementState::TARGET);
        }
    }
    if changed.intersects(CONTROL_STATES) && !Arc::ptr_eq(&old.controls, &new.controls) {
        control_flips(&old.controls, &new.controls, &mut add);
    }
    let mut out: Vec<(NodeId, ElementState)> = flips
        .into_iter()
        .filter(|(node, _)| doc.element(*node).is_some())
        .map(|(node, flags)| (node, flags & changed))
        .filter(|(_, flags)| !flags.is_empty())
        .collect();
    out.sort_unstable_by_key(|(node, _)| *node);
    out
}

/// The position reaches, in the order of the slots of [`Planner`].
pub(super) const POSITIONS: [StateReach; 5] = [
    StateReach::SELF,
    StateReach::CHILDREN,
    StateReach::DESCENDANTS,
    StateReach::FOLLOWING_SIBLINGS,
    StateReach::FOLLOWING_SIBLING_DESCENDANTS,
];

/// The `:has()` anchor kinds, in the order of the slots of [`Planner`].
pub(super) const ANCHOR_KINDS: [StateReach; 3] = [
    StateReach::HAS_ANCESTORS,
    StateReach::HAS_PRECEDING_SIBLINGS,
    StateReach::HAS_PRECEDING_SIBLINGS_OF_ANCESTORS,
];

/// How a change relates to the element that [`Planner::apply`] gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// The change happened on the element.
    Element,
    /// The change happened on the element and on all its descendants (an
    /// attribute that the states of the subtree read).
    Subtree,
    /// The changed element was a child of this element and is gone (a
    /// removal).
    RemovedChild,
}

/// The anchors of one kind: the starts, and per position the keys of the
/// anchors and of the subjects (of all entries together: a superset).
#[derive(Debug, Default)]
struct Anchors {
    /// The elements to start from; true if the change was below the start
    /// (the start is an anchor candidate itself, and its children are
    /// preceding siblings).
    starts: Vec<(NodeId, bool)>,
    slots: [(KeySet, Arc<KeySet>); 5],
}

/// The key sets of a list of entries, for [`Planner::apply`]: the subject
/// keys per position, all subject keys, and the anchor kinds used.
#[derive(Debug, Default)]
pub(super) struct Prepared {
    pub(super) ids: Box<[u32]>,
    pub(super) plain: [Arc<KeySet>; 5],
    /// The subject keys below the following siblings that have given keys.
    pub(super) siblings: Vec<(KeySet, Arc<KeySet>)>,
    pub(super) subjects: Arc<KeySet>,
    pub(super) kinds: [bool; 3],
    /// The keys of the anchors and of their subjects, by anchor kind and
    /// position.
    pub(super) anchors: Vec<AnchorKeys>,
    pub(super) everything: bool,
}

/// The anchor keys and the subject keys of an anchor kind and a position
/// (slots of [`Planner`]).
#[derive(Debug)]
pub(super) struct AnchorKeys {
    pub(super) kind: usize,
    pub(super) position: usize,
    pub(super) keys: KeySet,
    pub(super) subjects: KeySet,
}

/// Turns changes into a [`Plan`] (ADR 0041 section 2, ADR 0042 section 2).
/// Each element is visited a bounded number of times per change that
/// reaches it; ancestor walks stop at ancestors that an earlier walk
/// visited. The work is counted: past `budget`, the plan is too large.
pub(crate) struct Planner<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) index: &'a InvalidationIndex,
    pub(crate) quirks: bool,
    pub(crate) plan: Plan,
    anchors: [Anchors; 3],
    work: usize,
    budget: usize,
    /// Scratch space for entry lists.
    pub(crate) scratch: Vec<u32>,
    /// The key sets of the last entry list: the children of one parent
    /// often have the same entries.
    last: Option<Arc<Prepared>>,
    /// The key sets whose anchor keys are in `anchors`, by address.
    anchored: HashMap<usize, Arc<Prepared>>,
}

impl<'a> Planner<'a> {
    /// A planner with an empty plan; `budget` bounds the marking work.
    pub(crate) fn new(
        doc: &'a Document,
        index: &'a InvalidationIndex,
        quirks: bool,
        budget: usize,
    ) -> Self {
        Planner {
            doc,
            index,
            quirks,
            plan: Plan::default(),
            anchors: Default::default(),
            work: 0,
            budget,
            scratch: Vec::new(),
            last: None,
            anchored: HashMap::default(),
        }
    }

    /// True if the plan cannot be targeted any more.
    pub(crate) fn done(&self) -> bool {
        self.plan.everything || self.plan.too_large
    }

    /// Counts `n` units of marking work.
    pub(crate) fn count(&mut self, n: usize) {
        self.work = self.work.saturating_add(n);
        if self.work > self.budget {
            self.plan.too_large = true;
        }
    }

    /// Marks `n` (an element that a change restyles).
    pub(crate) fn mark_one(&mut self, n: NodeId) {
        self.count(1);
        self.plan.marked.insert(n);
    }

    /// Makes `n` a root whose descendants with one of `keys` are restyled.
    pub(crate) fn root(&mut self, n: NodeId, keys: &Arc<KeySet>) {
        self.count(1);
        match self.plan.roots.entry(n) {
            Entry::Vacant(entry) => {
                entry.insert(Arc::clone(keys));
            }
            Entry::Occupied(mut entry) => {
                let held = entry.get_mut();
                if !Arc::ptr_eq(held, keys) && !held.contains_all(keys) {
                    Arc::make_mut(held).merge(keys);
                }
            }
        }
    }

    /// Marks `n` if it has one of `keys`.
    fn mark(&mut self, n: NodeId, keys: &KeySet) {
        self.count(1);
        if self
            .doc
            .element(n)
            .is_some_and(|d| keys.matches(d, self.quirks))
        {
            self.plan.marked.insert(n);
        }
    }

    /// The state flips of ADR 0041 (and of `:target` and the control
    /// states).
    pub(crate) fn flip_states(&mut self, flips: &[(NodeId, ElementState)]) {
        let mut ids = std::mem::take(&mut self.scratch);
        for &(node, flags) in flips {
            let Some(data) = self.doc.element(node) else {
                continue;
            };
            ids.clear();
            self.index.states_of(data, flags, self.quirks, &mut ids);
            self.apply(node, &ids, At::Element);
            if self.done() {
                break;
            }
        }
        self.scratch = ids;
    }

    /// Applies the entries `ids` to a change at `node` (ADR 0041 section 2,
    /// "Marking"; ADR 0042 section 2).
    pub(crate) fn apply(&mut self, node: NodeId, ids: &[u32], at: At) {
        if ids.is_empty() {
            return;
        }
        let prepared = match self.last.take() {
            Some(last) if *last.ids == *ids => last,
            _ => {
                let prepared = self.index.prepared(ids, self.quirks);
                self.add_anchor_keys(&prepared);
                prepared
            }
        };
        self.apply_prepared(node, &prepared, at);
        self.last = Some(prepared);
    }

    /// Adds the anchor keys of `prepared` to those of the plan, once.
    fn add_anchor_keys(&mut self, prepared: &Arc<Prepared>) {
        if prepared.anchors.is_empty() {
            return;
        }
        if let Entry::Vacant(entry) = self.anchored.entry(Arc::as_ptr(prepared).addr()) {
            entry.insert(Arc::clone(prepared));
            for added in &prepared.anchors {
                if let Some(anchors) = self.anchors.get_mut(added.kind)
                    && let Some((keys, subjects)) = anchors.slots.get_mut(added.position)
                {
                    keys.merge(&added.keys);
                    Arc::make_mut(subjects).merge(&added.subjects);
                }
            }
        }
    }

    /// [`Planner::apply`] with the key sets of the entries.
    fn apply_prepared(&mut self, node: NodeId, prepared: &Prepared, at: At) {
        if prepared.everything {
            self.plan.everything = true;
            return;
        }
        for (k, &used) in prepared.kinds.iter().enumerate() {
            if used && let Some(anchors) = self.anchors.get_mut(k) {
                anchors.starts.push((node, at != At::Element));
            }
        }
        match at {
            At::Element | At::Subtree => {
                for (reach, keys) in POSITIONS.into_iter().zip(&prepared.plain) {
                    if !keys.is_empty() {
                        self.position(node, reach, keys);
                    }
                }
                if !prepared.siblings.is_empty() {
                    self.below_siblings(self.doc.next_sibling_element(node), prepared);
                }
                if at == At::Subtree && !prepared.subjects.is_empty() {
                    self.root(node, &prepared.subjects);
                }
            }
            At::RemovedChild => {
                // The removed element's position is gone: its following
                // siblings are among all children of `node`.
                if !prepared.siblings.is_empty() {
                    self.below_siblings(self.doc.first_element_child(node), prepared);
                }
                let [_, _, _, following, following_descendants] = &prepared.plain;
                if !following.is_empty() || !following_descendants.is_empty() {
                    let mut child = self.doc.first_element_child(node);
                    while let Some(c) = child {
                        if !following.is_empty() {
                            self.mark(c, following);
                        }
                        if !following_descendants.is_empty() {
                            self.root(c, following_descendants);
                        }
                        child = self.doc.next_sibling_element(c);
                    }
                }
            }
        }
    }

    /// Makes `first` and its following siblings roots of the subject keys that
    /// `prepared` has for siblings with their keys.
    fn below_siblings(&mut self, first: Option<NodeId>, prepared: &Prepared) {
        let mut sibling = first;
        while let Some(s) = sibling {
            if self.plan.too_large {
                return;
            }
            self.count(prepared.siblings.len());
            if let Some(data) = self.doc.element(s) {
                for (keys, subjects) in &prepared.siblings {
                    if keys.matches(data, self.quirks) {
                        self.root(s, subjects);
                    }
                }
            }
            sibling = self.doc.next_sibling_element(s);
        }
    }

    /// Marks the elements at `reach` from `node` that have one of `keys`.
    fn position(&mut self, node: NodeId, reach: StateReach, keys: &Arc<KeySet>) {
        let doc = self.doc;
        match reach {
            StateReach::SELF => self.mark(node, keys),
            StateReach::CHILDREN => {
                let children: Vec<NodeId> = doc
                    .element_children(node)
                    .chain(doc.flat_element_children(node))
                    .collect();
                for child in children {
                    self.mark(child, keys);
                }
            }
            StateReach::DESCENDANTS => self.root(node, keys),
            StateReach::FOLLOWING_SIBLINGS | StateReach::FOLLOWING_SIBLING_DESCENDANTS => {
                let mut sibling = doc.next_sibling_element(node);
                while let Some(s) = sibling {
                    if reach == StateReach::FOLLOWING_SIBLINGS {
                        self.mark(s, keys);
                    } else {
                        self.root(s, keys);
                    }
                    if self.plan.too_large {
                        return;
                    }
                    sibling = doc.next_sibling_element(s);
                }
            }
            _ => {}
        }
    }

    /// Applies the slots of `anchors` to the candidate `n`.
    fn anchor_candidate(&mut self, anchors: &Anchors, n: NodeId) {
        let Some(data) = self.doc.element(n) else {
            return;
        };
        self.count(1);
        for (reach, (anchor_keys, subjects)) in POSITIONS.into_iter().zip(&anchors.slots) {
            if !subjects.is_empty() && anchor_keys.matches(data, self.quirks) {
                self.position(n, reach, subjects);
            }
        }
    }

    /// Visits the preceding siblings of `n` as anchor candidates, up to one
    /// that an earlier start visited (its preceding siblings were visited
    /// then).
    fn preceding_candidates(
        &mut self,
        anchors: &Anchors,
        n: NodeId,
        visited: &mut HashSet<(NodeId, Step)>,
    ) {
        let mut sibling = self.doc.prev_sibling_element(n);
        while let Some(s) = sibling {
            if !visited.insert((s, Step::Sibling)) {
                break;
            }
            self.anchor_candidate(anchors, s);
            sibling = self.doc.prev_sibling_element(s);
        }
    }

    /// Marks the `:has()` anchors and what their positions reach (ADR 0042
    /// section 1): the keys of all changes together (a superset), so that
    /// each candidate is visited once per kind.
    fn mark_anchors(&mut self) {
        let doc = self.doc;
        for (k, kind) in ANCHOR_KINDS.into_iter().enumerate() {
            let Some(slot) = self.anchors.get_mut(k) else {
                continue;
            };
            let mut anchors = std::mem::take(slot);
            let starts = std::mem::take(&mut anchors.starts);
            let mut visited = HashSet::default();
            for (start, below) in starts {
                if self.done() {
                    return;
                }
                // A change below `start`: its children are preceding
                // siblings of the changed position (a superset).
                if below && kind != StateReach::HAS_ANCESTORS {
                    let children: Vec<NodeId> = doc.element_children(start).collect();
                    for c in children {
                        if visited.insert((c, Step::Sibling)) {
                            self.anchor_candidate(&anchors, c);
                        }
                    }
                }
                match kind {
                    StateReach::HAS_ANCESTORS => {
                        if below && visited.insert((start, Step::Parent)) {
                            self.anchor_candidate(&anchors, start);
                        }
                        for step in [Step::Parent, Step::FlatParent] {
                            let mut current = step.next(doc, start);
                            while let Some(n) = current {
                                if !visited.insert((n, step)) {
                                    break;
                                }
                                self.anchor_candidate(&anchors, n);
                                current = step.next(doc, n);
                            }
                        }
                    }
                    StateReach::HAS_PRECEDING_SIBLINGS => {
                        if !below {
                            self.preceding_candidates(&anchors, start, &mut visited);
                        }
                    }
                    _ => {
                        for step in [Step::Parent, Step::FlatParent] {
                            let mut current = Some(start);
                            while let Some(n) = current {
                                if n != start && !visited.insert((n, step)) {
                                    break;
                                }
                                self.preceding_candidates(&anchors, n, &mut visited);
                                current = step.next(doc, n);
                            }
                        }
                    }
                }
            }
        }
    }

    /// The plan: the anchors marked, and the ancestors of all marks.
    pub(crate) fn finish(mut self) -> Plan {
        if !self.done() {
            self.mark_anchors();
        }
        let mut plan = self.plan;
        if !plan.everything && !plan.too_large {
            plan.mark_ancestors(self.doc);
        }
        plan
    }
}

/// A step up the tree: to the DOM parent or the flat tree parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    Parent,
    FlatParent,
    /// For the visited marks of preceding siblings.
    Sibling,
}

impl Step {
    /// The parent element of `node` by this step.
    fn next(self, doc: &Document, node: NodeId) -> Option<NodeId> {
        let parent = match self {
            Step::Parent | Step::Sibling => doc.parent(node),
            Step::FlatParent => doc.flat_parent(node),
        };
        parent.filter(|&p| doc.element(p).is_some())
    }
}
