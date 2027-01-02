//! Carries the results of the last layout over to the boxes that did not
//! change (`store.rs`, ADR 0080).
//!
//! [`inherit`] compares the box tree of this pass with that of the last one.
//! A box is equal to the old one if all that layout reads from it and its
//! descendants is equal: then it takes over the number and the results of the
//! old box. Each comparison names every field of its type, so a new field
//! does not compile until it is compared (or is named as not read).
//!
//! Styles are equal if they are the same object. An element whose style did
//! not change keeps the object (`swb_style`), and the styles that box
//! construction derives are kept (`store::DerivedStyles`). An equal style in
//! another object counts as a change: paint finds the fragments of a style by
//! the object (`paint_restyle.rs`).

use std::collections::VecDeque;
use std::sync::Arc;

use swb_dom::NodeId;
use swb_hash::HashMap;
use swb_style::{ComputedStyle, PseudoKind};

use crate::box_tree::{
    BlockContainer, BlockInInline, BlockLevelBox, BoxBase, BoxTree, IndependentBox,
    IndependentContents, InlineFormattingContext, InlineItem, Marker, Replaced,
};
use crate::control::{ControlBox, ControlContents};

/// What generated a box: an old box is compared with the new box of the same
/// source only. `(None, None)` for anonymous boxes.
pub(crate) type Identity = (Option<NodeId>, Option<PseudoKind>);

/// A part of the box tree that is compared with a part of the last tree.
pub(crate) trait Inherit {
    /// See [`Identity`].
    fn identity(&self) -> Identity;

    /// Compares `self` with `old`, and gives the results of the equal boxes
    /// in `old` to those in `self`. True if all is equal.
    fn inherit(&mut self, old: &mut Self) -> bool;
}

/// Gives the results in the last box tree `old` to the equal boxes of `new`.
pub(crate) fn inherit(new: &mut BoxTree, mut old: BoxTree) {
    if let (Some(new), Some(old)) = (&mut new.root, &mut old.root) {
        new.inherit(old);
    }
    inherit_list(&mut new.top_layer, &mut old.top_layer);
}

/// [`Inherit::inherit`] for the children of a box. Boxes that moved among
/// them are found by their identity; anonymous boxes go in their order.
pub(crate) fn inherit_list<T: Inherit>(new: &mut [T], old: &mut [T]) -> bool {
    let aligned = new
        .iter()
        .zip(old.iter())
        .take_while(|(new, old)| new.identity() == old.identity())
        .count();
    let mut same = new.len() == old.len() && aligned == new.len();
    for (new, old) in new.iter_mut().zip(old.iter_mut()).take(aligned) {
        same &= new.inherit(old);
    }
    let (new, old) = (&mut new[aligned..], &mut old[aligned..]);
    if new.is_empty() || old.is_empty() {
        return same;
    }
    let mut places: HashMap<Identity, VecDeque<usize>> = HashMap::default();
    for (index, old) in old.iter().enumerate() {
        places.entry(old.identity()).or_default().push_back(index);
    }
    for new in new {
        let index = places
            .get_mut(&new.identity())
            .and_then(VecDeque::pop_front);
        if let Some(old) = index.and_then(|i| old.get_mut(i)) {
            new.inherit(old);
        }
    }
    false
}

fn same_style(new: &Arc<ComputedStyle>, old: &Arc<ComputedStyle>) -> bool {
    Arc::ptr_eq(new, old)
}

/// True if two boxes have the same source and style.
pub(crate) fn same_base(new: &BoxBase, old: &BoxBase) -> bool {
    let BoxBase {
        node,
        pseudo,
        style,
        id: _,
    } = new;
    *node == old.node && *pseudo == old.pseudo && same_style(style, &old.style)
}

fn same_marker(new: Option<&Marker>, old: Option<&Marker>) -> bool {
    match (new, old) {
        (None, None) => true,
        (Some(new), Some(old)) => {
            let Marker {
                base,
                text,
                outside,
            } = new;
            same_base(base, &old.base) && *text == old.text && *outside == old.outside
        }
        _ => false,
    }
}

impl Inherit for IndependentBox {
    fn identity(&self) -> Identity {
        (self.base.node, self.base.pseudo)
    }

    fn inherit(&mut self, old: &mut Self) -> bool {
        let IndependentBox {
            base,
            contents,
            marker,
            cache,
        } = self;
        // The children first, also when the box itself changed.
        let same = inherit_contents(contents, &mut old.contents)
            && same_base(base, &old.base)
            && same_marker(marker.as_deref(), old.marker.as_deref());
        if same {
            base.id = old.base.id;
            *cache = std::mem::take(&mut old.cache);
        }
        same
    }
}

impl Inherit for &mut IndependentBox {
    fn identity(&self) -> Identity {
        IndependentBox::identity(self)
    }

    fn inherit(&mut self, old: &mut Self) -> bool {
        IndependentBox::inherit(self, old)
    }
}

fn inherit_contents(new: &mut IndependentContents, old: &mut IndependentContents) -> bool {
    use IndependentContents::{Control, Flex, Flow, Grid, Replaced, Table};
    match (new, old) {
        (Flow(new), Flow(old)) => inherit_container(new, old),
        (Flex(new), Flex(old)) | (Grid(new), Grid(old)) => inherit_list(new, old),
        (Table(new), Table(old)) => new.inherit(old),
        (Replaced(new), Replaced(old)) => same_replaced(new, old),
        (Control(new), Control(old)) => inherit_control(new, old),
        (Flow(_) | Flex(_) | Grid(_) | Table(_) | Replaced(_) | Control(_), _) => false,
    }
}

fn inherit_control(new: &mut ControlBox, old: &mut ControlBox) -> bool {
    use ControlContents::{Flex, Flow, Grid, None, Text};
    let ControlBox { control, contents } = new;
    let same = match (contents, &mut old.contents) {
        (None, None) => true,
        (
            Text { ifc, style },
            Text {
                ifc: old,
                style: old_style,
            },
        ) => inherit_inline(ifc, old) && same_style(style, old_style),
        (Flow(new), Flow(old)) => inherit_container(new, old),
        (Flex(new), Flex(old)) | (Grid(new), Grid(old)) => inherit_list(new, old),
        (None | Text { .. } | Flow(_) | Flex(_) | Grid(_), _) => false,
    };
    same && *control == old.control
}

fn same_replaced(new: &mut Replaced, old: &mut Replaced) -> bool {
    let Replaced {
        node,
        natural_size,
        media,
        svg,
        frame,
    } = new;
    let same_svg = match (svg, &old.svg) {
        (None, None) => true,
        (Some(new), Some(old)) => {
            let same = new.same_content(old);
            if same {
                // With its shaped text.
                *new = Arc::clone(old);
            }
            same
        }
        _ => false,
    };
    same_svg
        && *node == old.node
        && *natural_size == old.natural_size
        && *media == old.media
        && *frame == old.frame
}

fn inherit_container(new: &mut BlockContainer, old: &mut BlockContainer) -> bool {
    match (new, old) {
        (BlockContainer::Blocks(new), BlockContainer::Blocks(old)) => inherit_list(new, old),
        (BlockContainer::Inline(new), BlockContainer::Inline(old)) => inherit_inline(new, old),
        (BlockContainer::Blocks(_) | BlockContainer::Inline(_), _) => false,
    }
}

impl Inherit for BlockLevelBox {
    fn identity(&self) -> Identity {
        match self {
            BlockLevelBox::Block { base, .. } => (base.node, base.pseudo),
            BlockLevelBox::Independent(ib)
            | BlockLevelBox::Float(ib)
            | BlockLevelBox::AbsolutelyPositioned(ib) => ib.identity(),
            BlockLevelBox::InInline(b) => b.block.identity(),
        }
    }

    fn inherit(&mut self, old: &mut Self) -> bool {
        use BlockLevelBox::{AbsolutelyPositioned, Block, Float, InInline, Independent};
        match (self, old) {
            (
                Block {
                    base,
                    contents,
                    marker,
                    cache,
                },
                Block {
                    base: old_base,
                    contents: old_contents,
                    marker: old_marker,
                    cache: old_cache,
                },
            ) => {
                let same = inherit_container(contents, old_contents)
                    && same_base(base, old_base)
                    && same_marker(marker.as_deref(), old_marker.as_deref());
                if same {
                    *cache = std::mem::take(old_cache);
                }
                same
            }
            (Independent(new), Independent(old))
            | (Float(new), Float(old))
            | (AbsolutelyPositioned(new), AbsolutelyPositioned(old)) => new.inherit(old),
            (InInline(new), InInline(old)) => {
                let BlockInInline {
                    inline_boxes,
                    block,
                    in_positioned_inline,
                } = &mut **new;
                block.inherit(&mut old.block)
                    && inline_boxes.len() == old.inline_boxes.len()
                    && inline_boxes
                        .iter()
                        .zip(&old.inline_boxes)
                        .all(|(new, old)| same_base(new, old))
                    && *in_positioned_inline == old.in_positioned_inline
            }
            (
                Block { .. } | Independent(_) | Float(_) | AbsolutelyPositioned(_) | InInline(_),
                _,
            ) => false,
        }
    }
}

fn inherit_inline(new: &mut InlineFormattingContext, old: &mut InlineFormattingContext) -> bool {
    let InlineFormattingContext { id, items, text } = new;
    let same_boxes = inherit_list(&mut boxes_of(items), &mut boxes_of(&mut old.items));
    let same = same_boxes
        && *text == old.text
        && items.len() == old.items.len()
        && items
            .iter()
            .zip(&old.items)
            .all(|(new, old)| same_item(new, old));
    if same {
        *id = old.id;
    }
    same
}

/// The boxes among the items of an inline formatting context.
fn boxes_of(items: &mut [InlineItem]) -> Vec<&mut IndependentBox> {
    items
        .iter_mut()
        .filter_map(|item| match item {
            InlineItem::Atomic { inner, offset: _ } => Some(&mut **inner),
            InlineItem::Float(ib) | InlineItem::AbsolutelyPositioned(ib) => Some(&mut **ib),
            InlineItem::StartBox { .. }
            | InlineItem::EndBox { .. }
            | InlineItem::Text { .. }
            | InlineItem::LineBreak(_) => None,
        })
        .collect()
}

/// True if two items are equal, without the content of their boxes
/// ([`boxes_of`]).
fn same_item(new: &InlineItem, old: &InlineItem) -> bool {
    use InlineItem::{AbsolutelyPositioned, Atomic, EndBox, Float, LineBreak, StartBox, Text};
    match (new, old) {
        (
            StartBox { base, continued },
            StartBox {
                base: old,
                continued: old_continued,
            },
        ) => same_base(base, old) && continued == old_continued,
        (EndBox { split }, EndBox { split: old }) => split == old,
        (
            Text {
                node,
                style,
                range,
                source,
            },
            Text {
                node: old_node,
                style: old_style,
                range: old_range,
                source: old_source,
            },
        ) => {
            node == old_node
                && same_style(style, old_style)
                && range == old_range
                && source == old_source
        }
        (
            Atomic { inner: _, offset },
            Atomic {
                inner: _,
                offset: old,
            },
        ) => offset == old,
        (LineBreak(Some(new)), LineBreak(Some(old))) => same_base(new, old),
        (LineBreak(None), LineBreak(None))
        | (Float(_), Float(_))
        | (AbsolutelyPositioned(_), AbsolutelyPositioned(_)) => true,
        (
            StartBox { .. }
            | EndBox { .. }
            | Text { .. }
            | Atomic { .. }
            | LineBreak(_)
            | Float(_)
            | AbsolutelyPositioned(_),
            _,
        ) => false,
    }
}
