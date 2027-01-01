//! The key types of the invalidation index (ADR 0041, ADR 0042): the keys
//! of an element ([`ElementKeys`], [`AttributeKeys`]), the map from the
//! keys to the entries of the index (`ReachMap`) and the set of subject
//! keys of a plan ([`KeySet`]).

use std::sync::Arc;

use swb_css::BucketKey;
use swb_dom::{ElementData, LocalName};

use crate::hash::{HashMap, HashSet};

/// A subject or element key, owned.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Id(Arc<str>),
    Class(Arc<str>),
    Name {
        name: Arc<str>,
        lower: Arc<str>,
    },
    /// An attribute without a namespace: `lower` on HTML elements, `name`
    /// on others (as the matcher reads it).
    Attr {
        name: Arc<str>,
        lower: Arc<str>,
    },
    Any,
}

impl Key {
    /// An owned copy of `key`.
    pub(super) fn of(key: BucketKey<'_>) -> Key {
        match key {
            BucketKey::Id(id) => Key::Id(id.into()),
            BucketKey::Class(class) => Key::Class(class.into()),
            BucketKey::LocalName { name, lower_name } => Key::Name {
                name: name.into(),
                lower: lower_name.into(),
            },
            BucketKey::Attribute { name, lower_name } => Key::Attr {
                name: name.into(),
                lower: lower_name.into(),
            },
            BucketKey::Universal => Key::Any,
        }
    }

    /// True if this is the key `key`.
    pub(super) fn is(&self, key: BucketKey<'_>) -> bool {
        match (self, key) {
            (Key::Id(a), BucketKey::Id(b)) | (Key::Class(a), BucketKey::Class(b)) => &**a == b,
            (Key::Name { name, .. }, BucketKey::LocalName { name: b, .. })
            | (Key::Attr { name, .. }, BucketKey::Attribute { name: b, .. }) => &**name == b,
            (Key::Any, BucketKey::Universal) => true,
            _ => false,
        }
    }

    /// The key of an HTML element name (already lowercase).
    pub(crate) fn html_name(name: &str) -> Key {
        Key::Name {
            name: name.into(),
            lower: name.into(),
        }
    }
}

/// The keys of some elements (ADR 0042 section 2: the elements of a
/// removed or inserted subtree), for lookups by element key.
#[derive(Clone, Debug, Default)]
pub(crate) struct ElementKeys {
    ids: HashSet<Box<str>>,
    classes: HashSet<Box<str>>,
    html_names: HashSet<Box<str>>,
    other_names: HashSet<Box<str>>,
    /// Attribute names in lowercase (the index buckets them so).
    attributes: HashSet<Box<str>>,
}

impl ElementKeys {
    /// Adds the keys of an element.
    pub(crate) fn add_element(&mut self, data: &ElementData) {
        if let Some(id) = data.id() {
            self.add_id(id);
        }
        for class in data.classes() {
            self.add_class(class);
        }
        let names = if data.is_html() {
            &mut self.html_names
        } else {
            &mut self.other_names
        };
        if !names.contains(&**data.local_name()) {
            names.insert((&**data.local_name()).into());
        }
        for name in attribute_names(data) {
            self.add_attribute(name);
        }
    }

    /// Adds an attribute name.
    pub(crate) fn add_attribute(&mut self, name: &str) {
        let lower = lowercase(name);
        if !self.attributes.contains(&*lower) {
            self.attributes.insert(lower.into());
        }
    }

    /// Adds an ID.
    pub(crate) fn add_id(&mut self, id: &str) {
        if !self.ids.contains(id) {
            self.ids.insert(id.into());
        }
    }

    /// True if `id` was added.
    pub(crate) fn has_id(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// Adds a class.
    pub(crate) fn add_class(&mut self, class: &str) {
        if !self.classes.contains(class) {
            self.classes.insert(class.into());
        }
    }

    /// True if no key was added.
    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
            && self.classes.is_empty()
            && self.html_names.is_empty()
            && self.other_names.is_empty()
            && self.attributes.is_empty()
    }
}

/// The attribute keys of an element whose attributes changed: the names of
/// its attributes without a namespace and the changed names, in lowercase.
/// An attribute change of N changes whether the element has the key N, so
/// the element counts as having it (ADR 0042, amendment of M20 step 7b).
/// Made once per element: its lookups (one per changed name) then cost the
/// smaller of these names and the buckets of a map.
#[derive(Debug, Default)]
pub(crate) struct AttributeKeys(HashSet<Box<str>>);

impl AttributeKeys {
    /// The keys of `data` with the changed names `changed`.
    pub(crate) fn new(data: &ElementData, changed: &[LocalName]) -> Self {
        AttributeKeys(
            attribute_names(data)
                .chain(changed.iter().map(|n| &**n))
                .map(|n| lowercase(n).into())
                .collect(),
        )
    }
}

/// The entries of one dependency, bucketed by the key that the element
/// where the change happened must have (as `RuleMap` buckets rules).
#[derive(Debug, Default)]
pub(super) struct ReachMap {
    ids: HashMap<Box<str>, Vec<u32>>,
    classes: HashMap<Box<str>, Vec<u32>>,
    /// By lowercase local name, for all elements: a superset for the names
    /// of other namespaces, which match case-sensitively.
    names: HashMap<Box<str>, Vec<u32>>,
    /// By lowercase attribute name, for all elements (a superset, as
    /// `names`).
    attributes: HashMap<Box<str>, Vec<u32>>,
    universal: Vec<u32>,
}

/// `name` in ASCII lowercase (no copy if it is lowercase).
pub(super) fn lowercase(name: &str) -> std::borrow::Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(name.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

/// The local name of an element in lowercase (no copy for HTML elements
/// and lowercase names).
pub(super) fn lower_name(data: &ElementData) -> std::borrow::Cow<'_, str> {
    if data.is_html() {
        std::borrow::Cow::Borrowed(&**data.local_name())
    } else {
        lowercase(data.local_name())
    }
}

/// The local names of the attributes of an element that have no namespace:
/// those that attribute selectors match.
pub(crate) fn attribute_names(data: &ElementData) -> impl Iterator<Item = &str> {
    data.attributes()
        .iter()
        .filter(|a| a.name.ns == swb_dom::ns!())
        .map(|a| &*a.name.local)
}

/// Folds `s` to lowercase in quirks mode.
pub(super) fn fold(s: &str, quirks: bool) -> Box<str> {
    if quirks {
        s.to_ascii_lowercase().into_boxed_str()
    } else {
        s.into()
    }
}

/// [`fold`] for a shared string: no copy if it does not change.
fn folded(s: &Arc<str>, quirks: bool) -> Arc<str> {
    if quirks && s.bytes().any(|b| b.is_ascii_uppercase()) {
        s.to_ascii_lowercase().into()
    } else {
        Arc::clone(s)
    }
}

/// Appends `entry` to `list` unless it is among the last entries: the
/// occurrences of one selector come together, and a duplicate that stays does
/// no harm.
fn push_entry(list: &mut Vec<u32>, entry: u32) {
    if !list.iter().rev().take(8).any(|&e| e == entry) {
        list.push(entry);
    }
}

/// Appends `entry` to the list of `key` in `map`, allocating the key only
/// for a new list.
fn push_to(map: &mut HashMap<Box<str>, Vec<u32>>, key: &str, entry: u32) {
    match map.get_mut(key) {
        Some(list) => push_entry(list, entry),
        None => {
            map.insert(key.into(), vec![entry]);
        }
    }
}

/// [`push_to`] with the key folded to lowercase in quirks mode.
pub(super) fn push_folded(
    map: &mut HashMap<Box<str>, Vec<u32>>,
    key: &str,
    entry: u32,
    quirks: bool,
) {
    if quirks && key.bytes().any(|b| b.is_ascii_uppercase()) {
        push_to(map, &key.to_ascii_lowercase(), entry);
    } else {
        push_to(map, key, entry);
    }
}

impl ReachMap {
    /// Gives `f` each key with its entries (for tests).
    #[cfg(test)]
    pub(super) fn each(&self, mut f: impl FnMut(&str, &[u32])) {
        for map in [&self.ids, &self.classes, &self.names, &self.attributes] {
            for (key, entries) in map {
                f(key, entries);
            }
        }
        f("any", &self.universal);
    }

    pub(super) fn insert(&mut self, key: BucketKey<'_>, entry: u32, quirks: bool) {
        match key {
            BucketKey::Id(id) => push_folded(&mut self.ids, id, entry, quirks),
            BucketKey::Class(c) => push_folded(&mut self.classes, c, entry, quirks),
            BucketKey::LocalName { lower_name, .. } => push_to(&mut self.names, lower_name, entry),
            BucketKey::Attribute { lower_name, .. } => {
                push_to(&mut self.attributes, lower_name, entry);
            }
            BucketKey::Universal => push_entry(&mut self.universal, entry),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
            && self.classes.is_empty()
            && self.names.is_empty()
            && self.attributes.is_empty()
            && self.universal.is_empty()
    }

    /// Appends the entries for an element with `data`; with `attributes`,
    /// its attribute keys are those (an element whose attributes changed).
    pub(super) fn candidates(
        &self,
        data: &ElementData,
        attributes: Option<&AttributeKeys>,
        quirks: bool,
        out: &mut Vec<u32>,
    ) {
        if !self.ids.is_empty()
            && let Some(id) = data.id()
        {
            let found = if quirks {
                self.ids.get(&*lowercase(id))
            } else {
                self.ids.get(id)
            };
            out.extend(found.into_iter().flatten());
        }
        if !self.classes.is_empty() {
            for class in data.classes() {
                let found = if quirks {
                    self.classes.get(&*lowercase(class))
                } else {
                    self.classes.get(class)
                };
                out.extend(found.into_iter().flatten());
            }
        }
        if !self.names.is_empty() {
            out.extend(self.names.get(&*lower_name(data)).into_iter().flatten());
        }
        if !self.attributes.is_empty() {
            match attributes {
                // The smaller side is walked: an element with many changed
                // attributes is looked up once per changed name.
                Some(keys) if keys.0.len() > self.attributes.len() => {
                    for (name, list) in &self.attributes {
                        if keys.0.contains(name) {
                            out.extend(list);
                        }
                    }
                }
                Some(keys) => {
                    for name in &keys.0 {
                        out.extend(self.attributes.get(name).into_iter().flatten());
                    }
                }
                None => {
                    for name in attribute_names(data) {
                        out.extend(self.attributes.get(&*lowercase(name)).into_iter().flatten());
                    }
                }
            }
        }
        out.extend(&self.universal);
    }

    /// Appends the entries for an element with one of `keys`.
    pub(super) fn candidates_of_keys(&self, keys: &ElementKeys, quirks: bool, out: &mut Vec<u32>) {
        let get = |map: &HashMap<Box<str>, Vec<u32>>, s: &str, fold: bool| -> Vec<u32> {
            let found = if fold {
                map.get(s.to_ascii_lowercase().as_str())
            } else {
                map.get(s)
            };
            found.cloned().unwrap_or_default()
        };
        for id in &keys.ids {
            out.extend(get(&self.ids, id, quirks));
        }
        for class in &keys.classes {
            out.extend(get(&self.classes, class, quirks));
        }
        for name in &keys.html_names {
            out.extend(get(&self.names, name, false));
        }
        for name in &keys.other_names {
            out.extend(get(&self.names, name, true));
        }
        for name in &keys.attributes {
            out.extend(get(&self.attributes, name, false));
        }
        out.extend(&self.universal);
    }

    /// Appends all entries.
    pub(super) fn all(&self, out: &mut Vec<u32>) {
        for map in [&self.ids, &self.classes, &self.names, &self.attributes] {
            out.extend(map.values().flatten());
        }
        out.extend(&self.universal);
    }
}

/// A set of subject keys: an element matches if it has one of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeySet {
    any: bool,
    ids: HashSet<Arc<str>>,
    classes: HashSet<Arc<str>>,
    html_names: HashSet<Arc<str>>,
    other_names: HashSet<Arc<str>>,
    /// Attribute names: lowercase for HTML elements, as written for others.
    html_attributes: HashSet<Arc<str>>,
    other_attributes: HashSet<Arc<str>>,
}

impl KeySet {
    pub(crate) fn is_empty(&self) -> bool {
        !self.any
            && self.ids.is_empty()
            && self.classes.is_empty()
            && self.html_names.is_empty()
            && self.other_names.is_empty()
            && self.html_attributes.is_empty()
            && self.other_attributes.is_empty()
    }

    /// Adds a key (IDs and classes folded to lowercase in quirks mode).
    pub(crate) fn add(&mut self, key: &Key, quirks: bool) {
        match key {
            Key::Id(id) => {
                self.ids.insert(folded(id, quirks));
            }
            Key::Class(c) => {
                self.classes.insert(folded(c, quirks));
            }
            Key::Name { name, lower } => {
                self.html_names.insert(Arc::clone(lower));
                self.other_names.insert(Arc::clone(name));
            }
            Key::Attr { name, lower } => {
                self.html_attributes.insert(Arc::clone(lower));
                self.other_attributes.insert(Arc::clone(name));
            }
            Key::Any => self.any = true,
        }
    }

    /// A set that matches every element.
    pub(crate) fn any() -> KeySet {
        KeySet {
            any: true,
            ..KeySet::default()
        }
    }

    /// The number of keys.
    pub(crate) fn len(&self) -> usize {
        usize::from(self.any)
            + self.ids.len()
            + self.classes.len()
            + self.html_names.len()
            + self.other_names.len()
            + self.html_attributes.len()
            + self.other_attributes.len()
    }

    /// True if `self` matches every element that `other` matches: it has
    /// every key of `other`, or it matches any element.
    pub(crate) fn contains_all(&self, other: &KeySet) -> bool {
        if self.any {
            return true;
        }
        !other.any
            && other.ids.is_subset(&self.ids)
            && other.classes.is_subset(&self.classes)
            && other.html_names.is_subset(&self.html_names)
            && other.other_names.is_subset(&self.other_names)
            && other.html_attributes.is_subset(&self.html_attributes)
            && other.other_attributes.is_subset(&self.other_attributes)
    }

    /// Adds the keys of `other`.
    pub(crate) fn merge(&mut self, other: &KeySet) {
        if self.any {
            return;
        }
        self.any |= other.any;
        self.ids.extend(other.ids.iter().cloned());
        self.classes.extend(other.classes.iter().cloned());
        self.html_names.extend(other.html_names.iter().cloned());
        self.other_names.extend(other.other_names.iter().cloned());
        self.html_attributes
            .extend(other.html_attributes.iter().cloned());
        self.other_attributes
            .extend(other.other_attributes.iter().cloned());
    }

    /// True if an element with `data` has one of the keys.
    pub(crate) fn matches(&self, data: &ElementData, quirks: bool) -> bool {
        if self.any {
            return true;
        }
        let has = |set: &HashSet<Arc<str>>, value: &str| {
            !set.is_empty()
                && if quirks {
                    set.contains(value.to_ascii_lowercase().as_str())
                } else {
                    set.contains(value)
                }
        };
        if data.id().is_some_and(|id| has(&self.ids, id)) {
            return true;
        }
        if !self.classes.is_empty() && data.classes().any(|c| has(&self.classes, c)) {
            return true;
        }
        let (names, attributes) = if data.is_html() {
            (&self.html_names, &self.html_attributes)
        } else {
            (&self.other_names, &self.other_attributes)
        };
        names.contains(&**data.local_name())
            || (!attributes.is_empty() && attribute_names(data).any(|a| attributes.contains(a)))
    }
}
