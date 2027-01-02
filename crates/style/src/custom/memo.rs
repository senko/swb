//! The memo of custom-property maps: the map that the same parent map and
//! the same declarations made in an earlier pass (ADR 0007).

use std::hash::Hasher;
use std::sync::{Arc, PoisonError, Weak};

use swb_hash::{HashMap, Keyed};

use super::{CustomPool, CustomProperties};
use crate::properties::CustomDeclaration;
use crate::registered::Registry;

/// The custom-property maps that declarations made, for the next element
/// with the same parent map and the same declarations: a page that sets some
/// of a thousand properties on each component copies the map and compares it
/// with the pooled one for each component otherwise. The stylesheets own the
/// memo, so it lasts as long as their declarations. It holds no map alive.
#[derive(Debug, Default)]
pub(crate) struct CustomMemo {
    entries: HashMap<u64, MemoEntry>,
}

/// The most entries of a [`CustomMemo`]; a full one starts again. It bounds
/// the memory of the memo; the value was chosen and not measured.
const MAX_MEMO_ENTRIES: usize = 256;

#[derive(Debug)]
struct MemoEntry {
    parent: Option<Weak<CustomProperties>>,
    registry: Option<Arc<Registry>>,
    declared: Box<[(Arc<str>, CustomDeclaration)]>,
    result: Weak<CustomProperties>,
}

/// True if both are the same object, or none.
pub(super) fn same_object<T>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
    a.map(Arc::as_ptr) == b.map(Arc::as_ptr)
}

impl MemoEntry {
    fn is_for(&self, query: &MemoQuery<'_>) -> bool {
        // (A weak reference keeps the address from a second use.)
        let parent = self.parent.as_ref().map(Weak::as_ptr);
        parent == query.parent.map(Arc::as_ptr)
            && same_object(self.registry.as_ref(), query.registry)
            && self.declared.len() == query.declared.len()
            && self.declared.iter().zip(query.declared).all(
                |((name, value), (other_name, other))| {
                    Arc::ptr_eq(name, other_name)
                        && match (value, *other) {
                            (CustomDeclaration::Value(a), CustomDeclaration::Value(b)) => {
                                Arc::ptr_eq(a, b)
                            }
                            (CustomDeclaration::CssWide(a), CustomDeclaration::CssWide(b)) => {
                                a == b
                            }
                            _ => false,
                        }
                },
            )
    }
}

/// The input of [`compute_custom_properties`], as a key of the memo.
pub(super) struct MemoQuery<'a> {
    pub(super) parent: Option<&'a Arc<CustomProperties>>,
    pub(super) registry: Option<&'a Arc<Registry>>,
    pub(super) declared: &'a [(&'a Arc<str>, &'a CustomDeclaration)],
}

impl MemoQuery<'_> {
    /// A hash of the addresses.
    pub(super) fn hash(&self) -> u64 {
        let mut h = Keyed::default();
        h.write_usize(self.parent.map_or(0, |p| Arc::as_ptr(p).addr()));
        for (_, value) in self.declared {
            h.write_usize(match value {
                CustomDeclaration::Value(value) => value.as_ptr().addr(),
                CustomDeclaration::CssWide(keyword) => *keyword as usize,
            });
        }
        h.finish()
    }

    /// True if the result depends on nothing else: a registered property
    /// that is declared also reads the font sizes of the element.
    fn is_complete(&self) -> bool {
        self.registry
            .is_none_or(|r| !r.declares_any(self.declared.iter().map(|(name, _)| *name)))
    }
}

impl CustomPool {
    /// The map that the same input made before.
    pub(super) fn remembered(
        &self,
        query: &MemoQuery<'_>,
        hash: u64,
    ) -> Option<Arc<CustomProperties>> {
        let memo = self.memo.as_ref()?;
        let memo = memo.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = memo.entries.get(&hash)?;
        entry.is_for(query).then(|| entry.result.upgrade())?
    }

    pub(super) fn remember(
        &self,
        query: &MemoQuery<'_>,
        hash: u64,
        result: &Arc<CustomProperties>,
    ) {
        let Some(memo) = &self.memo else {
            return;
        };
        if !query.is_complete() {
            return;
        }
        let mut memo = memo.lock().unwrap_or_else(PoisonError::into_inner);
        if memo.entries.len() >= MAX_MEMO_ENTRIES {
            memo.entries.clear();
        }
        let declared = query.declared.iter();
        memo.entries.insert(
            hash,
            MemoEntry {
                parent: query.parent.map(Arc::downgrade),
                registry: query.registry.cloned(),
                declared: declared
                    .map(|(name, value)| (Arc::clone(name), (*value).clone()))
                    .collect(),
                result: Arc::downgrade(result),
            },
        );
    }
}
