//! A set of nodes of one document, as bits by node index: the restyle inserts
//! every restyled element and looks up every visited one, so a hash set would
//! cost a hash for each.

use swb_dom::NodeId;

/// See the module comment.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NodeSet {
    words: Vec<u64>,
}

/// The word and the bit of `node`.
fn place(node: NodeId) -> (usize, u64) {
    (node.index() / 64, 1 << (node.index() % 64))
}

impl NodeSet {
    /// Adds `node`. True if it was not in the set.
    pub(crate) fn insert(&mut self, node: NodeId) -> bool {
        let (word, bit) = place(node);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words.get_mut(word).is_some_and(|w| {
            let new = *w & bit == 0;
            *w |= bit;
            new
        })
    }

    /// Removes `node`.
    pub(crate) fn remove(&mut self, node: NodeId) {
        let (word, bit) = place(node);
        if let Some(w) = self.words.get_mut(word) {
            *w &= !bit;
        }
    }

    /// True if `node` is in the set.
    pub(crate) fn contains(&self, node: NodeId) -> bool {
        let (word, bit) = place(node);
        self.words.get(word).is_some_and(|w| w & bit != 0)
    }

    /// The nodes of the set, in the order of their indices.
    pub(crate) fn iter(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.words.iter().enumerate().flat_map(|(at, &word)| {
            (0..64)
                .filter(move |bit| word & (1 << bit) != 0)
                .filter_map(move |bit| NodeId::from_index(at * 64 + bit))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_removes_and_lists_nodes() {
        let node = |i: usize| NodeId::from_index(i).unwrap();
        let mut set = NodeSet::default();
        assert!(!set.contains(node(70)));
        assert!(set.insert(node(70)) && set.insert(node(3)) && !set.insert(node(70)));
        assert_eq!(set.iter().collect::<Vec<_>>(), [node(3), node(70)]);
        set.remove(node(3));
        set.remove(node(900));
        assert!(!set.contains(node(3)) && set.contains(node(70)));
    }
}
