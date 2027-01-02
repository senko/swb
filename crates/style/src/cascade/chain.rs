//! The styles of one element and of its ancestors on demand (ADR 0028
//! sections 9 and 10), without a pass over the document.

use std::cell::RefCell;
use std::sync::Arc;

use swb_css::{MediaEnvironment, parse_style_attribute};
use swb_dom::{Document, FlatScopes, NodeId};
use url::Url;

use super::Styler;
use crate::ComputedStyle;
use crate::animation::DocumentAnimations;
use crate::container::ContainerSizes;
use crate::element::{DomElement, ElementStates, StateSet};
use crate::properties::DeclarationBlock;
use crate::style_map::PseudoKind;
use crate::stylist::Stylist;
use crate::values::Display;

/// The styles of an element and its ancestors
/// ([`compute_element_styles_animated`]).
#[derive(Clone, Debug, Default)]
pub struct ElementStyles {
    /// The elements with their styles, from the document element (or the top
    /// of the flat tree that the element is in) down.
    pub chain: Vec<(NodeId, Arc<ComputedStyle>)>,
    /// The index of the first style of `chain` that the cascade computed; the
    /// caller knew the ones before it.
    pub computed_from: usize,
}

/// Computes the styles of the element `node` and of its ancestor elements,
/// from the document element down, as [`compute_styles`] computes them
/// (ADR 0028 section 9, "the style of one element on demand"). Unlike
/// [`compute_styles`], the descendants of `display: none` elements get
/// styles too. Empty if `node` is not an element of the document tree.
/// Pseudo-elements, `use` instances and counters are not computed.
///
/// The ancestors are the flat ancestors (ADR 0036 section 4). For an
/// element outside the flat tree (a light child of a host that no slot
/// takes, unused fallback content, or a node below one), the chain stops at
/// the first element without a flat parent, which inherits from the initial
/// style (measured in Chromium 148: cases `unslotted-computed-style` and
/// `unused-fallback-computed-style` of `tools/probes/shadow-dom.json`).
///
/// With the content boxes of the query containers from the last layout
/// (ADR 0038) and the animated values of the animation records of the
/// elements, brought up to date with their styles (an element below
/// `display: none` has none).
///
/// `known` gives the styles that the caller has from the same inputs: the
/// chain takes them from its top down to the first element without one, and
/// the cascade runs from there. So an element below `display: none` costs the
/// hidden part of its chain, not the whole chain.
#[allow(clippy::too_many_arguments)]
pub fn compute_element_styles_animated(
    doc: &Document,
    stylist: &Stylist,
    env: &MediaEnvironment,
    states: &ElementStates,
    base_url: &Url,
    node: NodeId,
    sizes: &ContainerSizes,
    animations: Option<&RefCell<DocumentAnimations>>,
    known: impl Fn(NodeId) -> Option<Arc<ComputedStyle>>,
) -> ElementStyles {
    let Some(root) = doc.document_element() else {
        return ElementStyles::default();
    };
    if doc.element(node).is_none() || doc.parent(root) != Some(NodeId::DOCUMENT) {
        return ElementStyles::default();
    }
    let mut chain: Vec<NodeId> = std::iter::once(node)
        .chain(
            doc.flat_ancestors(node)
                .take_while(|&n| n != NodeId::DOCUMENT),
        )
        .collect();
    let Some(&top) = chain.last() else {
        return ElementStyles::default();
    };
    // A chain that does not reach the document element: an element outside
    // the flat tree, if it is in the window's document at all.
    if top != root
        && !(doc.has_shadow_state() && doc.shadow_including_root(node) == NodeId::DOCUMENT)
    {
        return ElementStyles::default();
    }
    chain.reverse();
    let scopes = chain_scopes(doc, &chain);
    // Without the per-document tables: a pass over the document would
    // cost more than the cascade of a few elements.
    let state_set = StateSet::lazy(doc, states);
    let mut styler = Styler::new(doc, &state_set, stylist, env, base_url, false, sizes, None);
    styler.animations = animations.map(|a| (a, false));
    let mut parent = Arc::clone(&styler.cx.initial);
    let mut layout_parent = None;
    let mut out = Vec::with_capacity(chain.len());
    // The records of an element are brought up to date with its style
    // (a script changed `animation-*` and reads the style at once), except
    // below `display: none`, where an element has no animations.
    let mut hidden = false;
    let mut computed_from = 0;
    for (id, scope) in chain.into_iter().zip(scopes) {
        let Some(el) = DomElement::new(doc, id, &state_set) else {
            // Only elements are between an element and the document
            // element.
            return ElementStyles::default();
        };
        let is_root = id == root;
        let taken = (computed_from == out.len()).then(|| known(id)).flatten();
        let style = if let Some(style) = taken {
            computed_from += 1;
            // The walk does not see the `style` attribute of this element,
            // which can hold container units.
            styler.attribute_units = true;
            style
        } else {
            styler.scope = scope;
            styler.animations = animations.map(|a| (a, !hidden));
            styler.style_element(&el, &parent, layout_parent, is_root)
        };
        hidden |= style.display == Display::None;
        if is_root {
            styler.cx.root_font_size = style.font_size;
            styler.cx.root_line_height = style.line_height_px();
            styler.containers.set_root_font_size(style.font_size);
        }
        if style.display != Display::Contents {
            layout_parent = Some(style.display);
        }
        styler.containers.push(id, &style);
        parent = Arc::clone(&style);
        out.push((id, style));
    }
    ElementStyles {
        chain: out,
        computed_from,
    }
}

/// The computed style of the pseudo-element `kind` of the element `node`
/// for `getComputedStyle` (ADR 0028 section 10): the cascade of its rules
/// also when it generates no box (then it inherits from the element), with
/// `counter()` kept as written. `chain` is the styles of the element and
/// its ancestors from [`compute_element_styles_animated`] or the full styles, from
/// the document element down to `node`. `None` if `node` is not the last
/// element of the chain.
///
/// With the content boxes of the query containers from the last layout
/// (ADR 0038; the originating element is a query container of its
/// pseudo-element) and the animated values of the pseudo-element's
/// existing animation records (only read).
#[allow(clippy::too_many_arguments)]
pub fn compute_pseudo_element_style_animated(
    doc: &Document,
    stylist: &Stylist,
    env: &MediaEnvironment,
    states: &ElementStates,
    base_url: &Url,
    chain: &[(NodeId, Arc<ComputedStyle>)],
    kind: PseudoKind,
    sizes: &ContainerSizes,
    animations: Option<&RefCell<DocumentAnimations>>,
) -> Option<ComputedStyle> {
    let (node, style) = chain.last()?;
    let state_set = StateSet::lazy(doc, states);
    let mut styler = Styler::new(doc, &state_set, stylist, env, base_url, false, sizes, None);
    styler.animations = animations.map(|a| (a, false));
    if let Some((_, root)) = chain.first() {
        styler.cx.root_font_size = root.font_size;
        styler.cx.root_line_height = root.line_height_px();
        styler.containers.set_root_font_size(root.font_size);
    }
    for (id, s) in chain {
        styler.containers.push(*id, s);
        // The ancestors' `style` attributes can bring container units
        // through `var()`.
        if let Some(css) = doc.element(*id).and_then(|d| d.attr("style")) {
            styler.attribute_units |=
                DeclarationBlock::parse(&parse_style_attribute(css), &styler.author)
                    .uses_container_units;
        }
    }
    // The parent box of the pseudo-element: the element's, or for
    // `display: contents` that of the nearest ancestor with a box.
    let layout_parent = chain
        .iter()
        .rev()
        .map(|(_, s)| s.display)
        .find(|&d| d != Display::Contents);
    let el = DomElement::new(doc, *node, &state_set)?;
    styler.scope = doc.root(*node);
    styler.style_pseudo_element(&el, style, kind, layout_parent, true)
}

/// The tree scope (the root of the element's tree: the document or a
/// shadow root) of each element of `chain`, a path of the flat tree from
/// its top down. Linear in the length of the chain plus the depth of the
/// top in its tree.
fn chain_scopes(doc: &Document, chain: &[NodeId]) -> Vec<NodeId> {
    if !doc.has_shadow_state() {
        return vec![NodeId::DOCUMENT; chain.len()];
    }
    let mut flat = FlatScopes::default();
    let mut scope = chain.first().map_or(NodeId::DOCUMENT, |&top| doc.root(top));
    let mut scopes: Vec<NodeId> = Vec::with_capacity(chain.len());
    for &id in chain {
        scopes.push(scope);
        scope = flat.of_children(doc, id, scope);
    }
    scopes
}
