//! Which elements a change of the element states or of the DOM can restyle
//! (ADR 0041, ADR 0042).
//!
//! [`InvalidationIndex`] holds the dependencies of the stylist's selectors
//! ([`swb_css::Selector::for_each_dependency`]): per state flag, class name, ID,
//! attribute name, `:empty`, the structural pseudo-classes and the presence
//! of compounds, indexed as the rule buckets index rules (by the key that
//! the element where the change happened must have). [`Planner`] turns the
//! changes into the elements to restyle ([`Plan`]): some marked one by one,
//! others as the descendants of a root that have one of a set of subject
//! keys. The key types are in `invalidation/keys.rs`. The marking of DOM
//! changes is in `dom_changes.rs`; the restyle itself is in
//! `cascade/targeted.rs`.

use std::sync::{Arc, Mutex, PoisonError};

use swb_css::{BucketKey, DependencyKey, ElementState, Selector, StateReach};
use swb_dom::ElementData;
use swb_hash::HashMap;

use crate::element::CONTROL_STATES;

mod keys;
mod planner;

pub(crate) use keys::{AttributeKeys, ElementKeys, Key, KeySet, attribute_names};
use keys::{ReachMap, fold, lowercase, push_folded};
use planner::{ANCHOR_KINDS, AnchorKeys, POSITIONS, Prepared};
pub(crate) use planner::{At, Plan, Planner, flipped};

/// The state flags whose changes the targeted restyle handles: the five
/// interactive ones, `:target` and the states of form controls.
pub(crate) const TARGETED_STATES: ElementState = ElementState::HOVER
    .union(ElementState::ACTIVE)
    .union(ElementState::FOCUS)
    .union(ElementState::FOCUS_VISIBLE)
    .union(ElementState::FOCUS_WITHIN)
    .union(ElementState::TARGET)
    .union(CONTROL_STATES);

/// The interactive states whose chains follow the tree (ADR 0041 section
/// 1): a DOM change can move the elements of their chains.
pub(crate) const CHAIN_STATES: ElementState = ElementState::HOVER
    .union(ElementState::ACTIVE)
    .union(ElementState::FOCUS)
    .union(ElementState::FOCUS_VISIBLE)
    .union(ElementState::FOCUS_WITHIN);

/// The states that HTML derives from an element's attributes (and from
/// those of its ancestors, the `fieldset`, `optgroup` and editing host):
/// every attribute change of an element flips them on it (ADR 0042 section
/// 2). `:focus-visible` is here because the type of a field and the editing
/// host decide it for the focused element.
pub(crate) const DOM_STATES: ElementState = ElementState::DISABLED
    .union(ElementState::ENABLED)
    .union(ElementState::CHECKED)
    .union(ElementState::DEFAULT)
    .union(ElementState::INDETERMINATE)
    .union(ElementState::REQUIRED)
    .union(ElementState::OPTIONAL)
    .union(ElementState::READ_ONLY)
    .union(ElementState::READ_WRITE)
    .union(ElementState::PLACEHOLDER_SHOWN)
    .union(ElementState::VALID)
    .union(ElementState::INVALID)
    .union(ElementState::USER_VALID)
    .union(ElementState::USER_INVALID)
    .union(ElementState::IN_RANGE)
    .union(ElementState::OUT_OF_RANGE)
    .union(ElementState::OPEN)
    .union(ElementState::FOCUS_VISIBLE);

/// One dependency: a reach (one flag), the subject's key, and the `:has()`
/// anchors (their kind and keys) if the reach starts at them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Dependent {
    reach: StateReach,
    /// The subject key (shared by the entries of one selector).
    subject: Arc<Key>,
    anchor: Option<(StateReach, Box<[Key]>)>,
    /// The keys of the following sibling whose descendants the reach holds
    /// ([`swb_css::DependencyView::sibling_keys`]); empty for any sibling and
    /// for the other reaches.
    sibling: Box<[Key]>,
}

/// The dependencies of a stylist's selectors (ADR 0041 section 1, ADR 0042
/// section 1).
#[derive(Debug, Default)]
pub(crate) struct InvalidationIndex {
    entries: Vec<Dependent>,
    /// By state flag (the flag's bits).
    states: HashMap<u32, ReachMap>,
    /// By class name and ID (folded in quirks mode): the element has (or
    /// had) the name, so no element key.
    classes: HashMap<Box<str>, Vec<u32>>,
    ids: HashMap<Box<str>, Vec<u32>>,
    /// By lowercase attribute name: a superset for the elements of other
    /// namespaces, whose attribute names match case-sensitively.
    attributes: HashMap<Box<str>, ReachMap>,
    empty: ReachMap,
    structural: ReachMap,
    /// The presence entries that reach outside the inserted or removed
    /// subtree: sibling positions, `:has()` anchors and everything.
    presence: ReachMap,
    /// True if a presence entry has `:has()` anchors.
    presence_anchors: bool,
    /// The key sets of the entry lists that restyles looked up.
    prepared: Mutex<PreparedCache>,
}

/// The most entry numbers that the lists of a [`PreparedCache`] hold
/// together; a full cache starts again. Each list counts as [`LIST_IDS`]
/// more, for its key sets. The two values bound the memory of the cache (only
/// roughly: they do not count the bytes); they were chosen and not measured.
const MAX_CACHED_IDS: usize = 1 << 18;
const LIST_IDS: usize = 32;

/// The key sets by entry list: a page changes the same kinds of elements again
/// and again.
#[derive(Debug, Default)]
struct PreparedCache {
    map: HashMap<Box<[u32]>, Arc<Prepared>>,
    /// The size of all lists, in entry numbers.
    ids: usize,
}

impl InvalidationIndex {
    /// Builds the index of `selectors`.
    pub(crate) fn new<'a>(selectors: impl Iterator<Item = &'a Selector>, quirks: bool) -> Self {
        let mut index = InvalidationIndex::default();
        index.extend(selectors, quirks);
        index
    }

    /// Adds the dependencies of `selectors`.
    pub(crate) fn extend<'a>(
        &mut self,
        selectors: impl Iterator<Item = &'a Selector>,
        quirks: bool,
    ) {
        let index = self;
        for selector in selectors {
            let subject = Arc::new(Key::of(selector.invalidation_key()));
            // The entries without anchors of this selector differ only in
            // their reach: each is looked up once.
            let mut plain: [Option<u32>; 9] = [None; 9];
            // The keys of the sibling of the last entry that has some.
            let mut last_sibling: Box<[Key]> = Box::default();
            selector.for_each_dependency(|dependency| {
                let anchored = dependency.anchor.is_some();
                let sibling = dependency.sibling_keys;
                let same_sibling = sibling.len() == last_sibling.len()
                    && sibling.iter().zip(&last_sibling).all(|(a, b)| b.is(*a));
                let slot = (!anchored)
                    .then(|| dependency.reach.bits().trailing_zeros() as usize)
                    .filter(|&i| i < plain.len());
                if dependency.reach == StateReach::FOLLOWING_SIBLING_DESCENDANTS && !same_sibling {
                    last_sibling = sibling.iter().map(|&k| Key::of(k)).collect();
                    if let Some(cell) = slot.and_then(|i| plain.get_mut(i)) {
                        *cell = None;
                    }
                }
                let cached = slot.and_then(|i| plain.get(i).copied().flatten());
                let id = if let Some(id) = cached {
                    id
                } else {
                    let entry = Dependent {
                        reach: dependency.reach,
                        subject: Arc::clone(&subject),
                        anchor: dependency
                            .anchor
                            .map(|(kind, keys)| (kind, keys.iter().map(|&k| Key::of(k)).collect())),
                        sibling: if sibling.is_empty() {
                            Box::default()
                        } else {
                            last_sibling.clone()
                        },
                    };
                    let id = u32::try_from(index.entries.len()).unwrap_or(u32::MAX);
                    index.entries.push(entry);
                    if let Some(cell) = slot.and_then(|i| plain.get_mut(i)) {
                        *cell = Some(id);
                    }
                    id
                };
                let bucket = |map: &mut ReachMap| {
                    if dependency.element_keys.is_empty() {
                        map.insert(BucketKey::Universal, id, quirks);
                    }
                    for &key in dependency.element_keys {
                        map.insert(key, id, quirks);
                    }
                };
                match dependency.key {
                    DependencyKey::State(flags) => {
                        for flag in flags.iter() {
                            bucket(index.states.entry(flag.bits()).or_default());
                        }
                    }
                    DependencyKey::Class(c) => push_folded(&mut index.classes, c, id, quirks),
                    DependencyKey::Id(i) => push_folded(&mut index.ids, i, id, quirks),
                    DependencyKey::Attr { lower, .. } => {
                        if let Some(map) = index.attributes.get_mut(lower) {
                            bucket(map);
                        } else {
                            let mut map = ReachMap::default();
                            bucket(&mut map);
                            index.attributes.insert(lower.into(), map);
                        }
                    }
                    DependencyKey::Empty => bucket(&mut index.empty),
                    DependencyKey::Structural => bucket(&mut index.structural),
                    DependencyKey::Presence => {
                        index.presence_anchors |= anchored;
                        bucket(&mut index.presence);
                    }
                }
            });
        }
    }

    /// The key sets of the entries `ids`, from the cache if it has them.
    fn prepared(&self, ids: &[u32], quirks: bool) -> Arc<Prepared> {
        let mut cache = self.prepared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(prepared) = cache.map.get(ids) {
            return Arc::clone(prepared);
        }
        let prepared = Arc::new(self.prepare(ids, quirks));
        let size = ids.len() + LIST_IDS;
        if cache.ids + size > MAX_CACHED_IDS {
            *cache = PreparedCache::default();
        }
        if size <= MAX_CACHED_IDS {
            cache.ids += size;
            cache.map.insert(ids.into(), Arc::clone(&prepared));
        }
        prepared
    }

    /// The key sets of the entries `ids`.
    fn prepare(&self, ids: &[u32], quirks: bool) -> Prepared {
        let mut prepared = Prepared {
            ids: ids.into(),
            ..Prepared::default()
        };
        // The places in `prepared.siblings` by the siblings' keys.
        let mut by_sibling: HashMap<&[Key], usize> = HashMap::default();
        for &id in ids {
            let Some(entry) = self.entries.get(id as usize) else {
                continue;
            };
            if entry.reach == StateReach::EVERYTHING {
                prepared.everything = true;
                return prepared;
            }
            let Some(slot) = POSITIONS.iter().position(|&r| r == entry.reach) else {
                continue;
            };
            let subject = &*entry.subject;
            Arc::make_mut(&mut prepared.subjects).add(subject, quirks);
            match &entry.anchor {
                Some((kind, keys)) => {
                    let Some(k) = ANCHOR_KINDS.iter().position(|r| r == kind) else {
                        continue;
                    };
                    if let Some(used) = prepared.kinds.get_mut(k) {
                        *used = true;
                    }
                    let known = prepared
                        .anchors
                        .iter()
                        .position(|a| a.kind == k && a.position == slot);
                    let at = known.unwrap_or_else(|| {
                        prepared.anchors.push(AnchorKeys {
                            kind: k,
                            position: slot,
                            keys: KeySet::default(),
                            subjects: KeySet::default(),
                        });
                        prepared.anchors.len() - 1
                    });
                    if let Some(anchors) = prepared.anchors.get_mut(at) {
                        if keys.is_empty() {
                            anchors.keys.add(&Key::Any, quirks);
                        }
                        for key in keys {
                            anchors.keys.add(key, quirks);
                        }
                        anchors.subjects.add(subject, quirks);
                    }
                }
                None if entry.sibling.is_empty() => {
                    if let Some(set) = prepared.plain.get_mut(slot) {
                        Arc::make_mut(set).add(subject, quirks);
                    }
                }
                None => {
                    let i = *by_sibling.entry(&*entry.sibling).or_insert_with(|| {
                        let mut keys = KeySet::default();
                        for key in &entry.sibling {
                            keys.add(key, quirks);
                        }
                        prepared.siblings.push((keys, Arc::default()));
                        prepared.siblings.len() - 1
                    });
                    if let Some((_, subjects)) = prepared.siblings.get_mut(i) {
                        Arc::make_mut(subjects).add(subject, quirks);
                    }
                }
            }
        }
        prepared
    }

    /// The number of distinct entries.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// What the index holds, for the comparison of two in tests: each
    /// dependency with its place (the numbers of the entries do not count).
    #[cfg(test)]
    pub(crate) fn describe(&self) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        let mut add = |place: &str, key: &str, entries: &[u32]| {
            for &entry in entries {
                let dependent = &self.entries[entry as usize];
                out.insert(format!("{place} {key}: {dependent:?}"));
            }
        };
        for (place, map) in [("class", &self.classes), ("id", &self.ids)] {
            for (key, entries) in map {
                add(place, key, entries);
            }
        }
        let attributes = self.attributes.iter();
        let attributes = attributes.map(|(name, map)| (format!("attribute {name}"), map));
        let states = self.states.iter();
        let states = states.map(|(flag, map)| (format!("state {flag}"), map));
        let others = [
            ("empty", &self.empty),
            ("structural", &self.structural),
            ("presence", &self.presence),
        ];
        let others = others.map(|(place, map)| (place.to_owned(), map));
        for (place, map) in attributes.chain(states).chain(others) {
            map.each(|key, entries| add(&place, key, entries));
        }
        out.insert(format!("anchors: {}", self.presence_anchors));
        out
    }

    /// The entries of the state flags `flags` for an element with `data`.
    pub(crate) fn states_of(
        &self,
        data: &ElementData,
        flags: ElementState,
        quirks: bool,
        out: &mut Vec<u32>,
    ) {
        for flag in flags.iter() {
            if let Some(map) = self.states.get(&flag.bits()) {
                map.candidates(data, None, quirks, out);
            }
        }
    }

    /// [`InvalidationIndex::states_of`] for an element whose attributes
    /// changed, with the attribute keys `attributes`.
    pub(crate) fn states_of_changed(
        &self,
        data: &ElementData,
        attributes: &AttributeKeys,
        flags: ElementState,
        quirks: bool,
        out: &mut Vec<u32>,
    ) {
        for flag in flags.iter() {
            if let Some(map) = self.states.get(&flag.bits()) {
                map.candidates(data, Some(attributes), quirks, out);
            }
        }
    }

    /// All entries of the state flags `flags`, for any element.
    pub(crate) fn all_states(&self, flags: ElementState, out: &mut Vec<u32>) {
        for flag in flags.iter() {
            if let Some(map) = self.states.get(&flag.bits()) {
                map.all(out);
            }
        }
    }

    /// The entries of the class `name`.
    pub(crate) fn class(&self, name: &str, quirks: bool, out: &mut Vec<u32>) {
        if let Some(list) = self.classes.get(&*fold(name, quirks)) {
            out.extend(list);
        }
    }

    /// The entries of the ID `id`.
    pub(crate) fn id(&self, id: &str, quirks: bool, out: &mut Vec<u32>) {
        if let Some(list) = self.ids.get(&*fold(id, quirks)) {
            out.extend(list);
        }
    }

    /// The entries of the attribute `name` (its local name) for an element
    /// with `data` whose attributes changed (`name` among them), with the
    /// attribute keys `attributes`.
    pub(crate) fn attribute(
        &self,
        data: &ElementData,
        name: &str,
        attributes: &AttributeKeys,
        quirks: bool,
        out: &mut Vec<u32>,
    ) {
        if let Some(map) = self.attributes.get(&*lowercase(name)) {
            map.candidates(data, Some(attributes), quirks, out);
        }
    }

    /// The `:empty` entries for an element with `data`.
    pub(crate) fn empty(&self, data: &ElementData, quirks: bool, out: &mut Vec<u32>) {
        self.empty.candidates(data, None, quirks, out);
    }

    /// True if some selector has a structural pseudo-class.
    pub(crate) fn has_structural(&self) -> bool {
        !self.structural.is_empty()
    }

    /// The structural entries for an element with `data`.
    pub(crate) fn structural(&self, data: &ElementData, quirks: bool, out: &mut Vec<u32>) {
        self.structural.candidates(data, None, quirks, out);
    }

    /// The presence entries for an inserted or removed element with `data`.
    pub(crate) fn presence(&self, data: &ElementData, quirks: bool, out: &mut Vec<u32>) {
        self.presence.candidates(data, None, quirks, out);
    }

    /// The presence entries for elements with one of `keys`.
    pub(crate) fn presence_of_keys(&self, keys: &ElementKeys, quirks: bool, out: &mut Vec<u32>) {
        self.presence.candidates_of_keys(keys, quirks, out);
    }

    /// True if a presence entry has `:has()` anchors: then the keys of the
    /// whole inserted subtree matter.
    pub(crate) fn has_presence_anchors(&self) -> bool {
        self.presence_anchors
    }

    /// True if the presence map has entries.
    pub(crate) fn has_presence(&self) -> bool {
        !self.presence.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swb_dom::{Document, LocalName, NodeId};

    fn index(css: &str) -> InvalidationIndex {
        let list = swb_css::SelectorList::parse_str(css).expect("valid selectors");
        InvalidationIndex::new(list.iter(), false)
    }

    #[test]
    fn the_entries_of_a_selector_are_shared() {
        // (descendants, .b) for `:hover` and the class `a`, (self, .b) for
        // the class `b`.
        assert_eq!(index(".a:hover .b").len(), 2);
        assert_eq!(index(".a:hover .b, .c:focus .b").len(), 4);
    }

    #[test]
    fn key_sets() {
        let (doc, _) = swb_dom::parse_html_bytes(
            b"<div id=x class='a b'></div><svg><Foo/></svg>",
            Some("utf-8"),
        );
        let div = doc
            .find_element(NodeId::DOCUMENT, |e| e.id() == Some("x"))
            .expect("div");
        let data = doc.element(div).expect("element");
        let mut set = KeySet::default();
        set.add(&Key::Class("b".into()), false);
        assert!(set.matches(data, false));
        let mut set = KeySet::default();
        set.add(&Key::Class("B".into()), true);
        assert!(set.matches(data, true));
        let mut exact = KeySet::default();
        exact.add(&Key::Class("B".into()), false);
        assert!(
            !exact.matches(data, false),
            "classes are case-sensitive outside quirks mode"
        );
        let mut set = KeySet::default();
        set.add(
            &Key::Name {
                name: "DIV".into(),
                lower: "div".into(),
            },
            false,
        );
        assert!(set.matches(data, false));
        let mut bigger = set.clone();
        bigger.add(&Key::Any, false);
        assert!(bigger.contains_all(&set));
        assert!(!set.contains_all(&bigger));
        assert!(
            KeySet::any().contains_all(&set),
            "any element covers all keys"
        );
        assert_eq!(bigger.len(), 3);
    }

    /// Attribute keys (ADR 0042, amendment of M20 step 7b): a key set matches
    /// an element that has the attribute as the matcher reads it (lowercase
    /// on HTML elements, as written on others, no namespace).
    #[test]
    fn attribute_key_sets() {
        let (mut doc, _) = swb_dom::parse_html_bytes(
            b"<div id=h dialog></div><svg><g id=g></g></svg>",
            Some("utf-8"),
        );
        let find = |doc: &Document, id: &str| {
            doc.find_element(NodeId::DOCUMENT, |e| e.id() == Some(id))
                .expect("element")
        };
        let (h, g) = (find(&doc, "h"), find(&doc, "g"));
        let key = Key::of(BucketKey::Attribute {
            name: "DIALOG",
            lower_name: "dialog",
        });
        let mut set = KeySet::default();
        set.add(&key, false);
        assert!(set.matches(doc.element(h).expect("h"), false));
        assert!(!set.matches(doc.element(g).expect("g"), false));
        doc.set_attr(g, "dialog", "").expect("attr");
        assert!(
            !set.matches(doc.element(g).expect("g"), false),
            "an SVG attribute matches by the name as written"
        );
        doc.set_attr(g, "DIALOG", "").expect("attr");
        assert!(set.matches(doc.element(g).expect("g"), false));
        let namespaced =
            swb_dom::QualName::new(None, swb_dom::ns!(xlink), LocalName::from("title"));
        doc.set_attribute(h, &namespaced, "x").expect("attr");
        let mut title = KeySet::default();
        title.add(
            &Key::of(BucketKey::Attribute {
                name: "title",
                lower_name: "title",
            }),
            false,
        );
        assert!(
            !title.matches(doc.element(h).expect("h"), false),
            "an attribute in a namespace is no key"
        );
        let mut bigger = set.clone();
        bigger.add(&Key::Class("c".into()), false);
        assert!(bigger.contains_all(&set) && !set.contains_all(&bigger));
        assert_eq!(set.len(), 2, "the HTML and the other name");
    }

    /// An element has the entries of its attributes, and of the attributes
    /// that changed (it had them, or has them now); the keys of a subtree
    /// hold its attribute names.
    #[test]
    fn attribute_entries_of_elements() {
        let index = index("[data-x] .c, [data-y]:hover .d, [role] ~ .e");
        let (doc, _) =
            swb_dom::parse_html_bytes(b"<div id=a data-y></div><p id=b></p>", Some("utf-8"));
        let find = |id: &str| {
            let n = doc
                .find_element(NodeId::DOCUMENT, |e| e.id() == Some(id))
                .expect("element");
            doc.element(n).expect("element")
        };
        let (a, b) = (find("a"), find("b"));
        let mut out = Vec::new();
        index.attribute(b, "data-x", &AttributeKeys::new(b, &[]), false, &mut out);
        assert!(out.is_empty(), "b has no data-x");
        let changed = AttributeKeys::new(b, &[LocalName::from("data-x")]);
        index.attribute(b, "data-x", &changed, false, &mut out);
        assert_eq!(out.len(), 1, "data-x changed on b");
        // More keys than buckets: the buckets are walked.
        let names: Vec<LocalName> = (0..20)
            .map(|i| LocalName::from(format!("n{i}")))
            .chain([LocalName::from("DATA-X")])
            .collect();
        out.clear();
        index.attribute(b, "data-x", &AttributeKeys::new(b, &names), false, &mut out);
        assert_eq!(out.len(), 1, "the changed names are folded to lowercase");
        out.clear();
        index.states_of(a, ElementState::HOVER, false, &mut out);
        assert_eq!(out.len(), 1);
        out.clear();
        index.states_of(b, ElementState::HOVER, false, &mut out);
        assert!(out.is_empty(), "b has no data-y");
        let mut keys = ElementKeys::default();
        keys.add_element(a);
        index.presence_of_keys(&keys, false, &mut out);
        assert!(out.is_empty(), "no presence entry for data-y");
        keys.add_attribute("ROLE");
        index.presence_of_keys(&keys, false, &mut out);
        assert_eq!(out.len(), 1, "role reaches the following siblings");
    }

    #[test]
    fn presence_keeps_only_entries_that_reach_outside() {
        let index = index(".a + .b, .c .d, .e");
        let mut keys = ElementKeys::default();
        keys.add_class("a");
        keys.add_class("c");
        keys.add_class("e");
        let mut out = Vec::new();
        index.presence_of_keys(&keys, false, &mut out);
        // Only `.a` reaches its following siblings, and any element between
        // `.a` and `.b` changes `+`.
        assert_eq!(out.len(), 2);
    }
}
