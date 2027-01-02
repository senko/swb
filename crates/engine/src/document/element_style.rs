//! The style of one element on demand (ADR 0028 section 9): a query of a
//! script while the styles are outdated computes that element and its
//! ancestors only ([`DocumentState::query_element_style`]). The styles of
//! these queries are kept until the next change.

use std::sync::Arc;
use std::time::Instant;

use super::DocumentState;

impl DocumentState {
    /// The computed style of the element `node` for a query of a script,
    /// with its ancestors' styles computed too (ADR 0028 section 9, "the
    /// style of one element on demand"): from the styles of the document
    /// if they are current and `node` has one, else from the cascade of
    /// `node` and of its ancestors without a current style, which is kept
    /// until the next change ([`DocumentState::element_styles`]). The DOM
    /// changes are processed first. `None` if the element is not in the document or the style
    /// sheets have not arrived (rendering waits for them).
    pub(crate) fn query_element_style(
        &mut self,
        node: swb_dom::NodeId,
    ) -> Option<Arc<swb_style::ComputedStyle>> {
        self.process_changes();
        self.settle_animations();
        self.refresh_smil(false);
        // Animated values that can have changed: the targeted restyle of
        // their owners (a seek by a script, the timeline).
        if self.animations.borrow().has_marked() {
            if self.styles.is_some() {
                let outer = std::mem::replace(&mut self.in_query, true);
                self.update_style();
                self.in_query = outer;
            } else {
                // No current styles: the next pass has the new values (it
                // restyles the marked elements if it starts from the stale
                // map), and the styles of single elements are old.
                let marked = self.animations.get_mut().take_marked();
                if self.stale_styles.is_some() {
                    self.owed_marks.extend(marked);
                }
                self.clear_element_styles();
            }
        }
        if !self.styles_stale
            && let Some(style) = self.styles.as_ref().and_then(|s| s.get(node))
        {
            return Some(Arc::clone(style));
        }
        if let Some(style) = self.element_styles.get(&node) {
            return Some(Arc::clone(style));
        }
        if !self.stylesheets_settled() {
            return None;
        }
        // Many queries without a change between them (a script that reads
        // the style of every element): one full restyle costs less than
        // the cascade of each element with its ancestors. (With current
        // styles the queries are for elements that a restyle gives no style.)
        if (self.styles.is_none() || self.styles_stale)
            && self.element_styles.len() > (self.dom.len() / 16).max(256)
        {
            let outer = std::mem::replace(&mut self.in_query, true);
            self.update_style();
            self.in_query = outer;
            if let Some(style) = self.styles.as_ref().and_then(|s| s.get(node)) {
                return Some(Arc::clone(style));
            }
        }
        if self.images.sources_outdated {
            self.select_image_sources();
        }
        let env = self.media_environment();
        self.ensure_stylist(&env);
        // The states of the form controls only if a selector depends on
        // them: their rebuild after a DOM change walks the document.
        if self
            .stylist
            .as_ref()
            .is_some_and(|s| s.state_dependencies().intersects(swb_style::CONTROL_STATES))
        {
            self.refresh_forms();
        }
        let containers = self.stylist.as_ref()?.has_container_dependence();
        let styles = self.element_chain(node)?;
        let chain = styles.chain;
        // An element of the chain that can start a transition, or that has
        // one: the read is a style change event (ADR 0044 section 3), which
        // the style pass of the document runs.
        if self.chain_transitions(&chain) {
            let outer = std::mem::replace(&mut self.in_query, true);
            self.update_style();
            self.in_query = outer;
            if !self.styles_stale
                && let Some(style) = self.styles.as_ref().and_then(|s| s.get(node))
            {
                return Some(Arc::clone(style));
            }
        }
        self.note_queried(&chain);
        // An element inside a query container: its style can depend on the
        // container's size in the current layout (measured: a script's
        // change of a container's width shows in `getComputedStyle` at
        // once). A forced layout flush, then the full styles (ADR 0038
        // section 6). Elements outside containers and pages without
        // container rules and units keep the cheap path.
        let inside_container = containers
            && chain
                .iter()
                .rev()
                .skip(1)
                .any(|(_, s)| s.is_query_container());
        if inside_container && let Some(style) = self.style_after_layout(node) {
            return Some(style);
        }
        self.keep_chain(chain, styles.computed_from)
    }

    /// The styles of `node` and its ancestors: the current ones of the
    /// document and of the queries since the last change, from the top down,
    /// and the cascade of the others (on a page with a closed menu, a script
    /// that reads the styles in it: only the elements below `display: none`).
    /// `None` without a stylist.
    fn element_chain(&mut self, node: swb_dom::NodeId) -> Option<swb_style::ElementStyles> {
        let env = self.media_environment();
        let stylist = self.stylist.as_ref()?;
        let started = Instant::now();
        let compute = |known: &dyn Fn(swb_dom::NodeId) -> Option<Arc<swb_style::ComputedStyle>>| {
            swb_style::compute_element_styles_animated(
                &self.dom,
                stylist,
                &env,
                &self.states,
                self.base_url.value(),
                node,
                &self.container_sizes,
                Some(&self.animations),
                known,
            )
        };
        let styles = compute(&|n| self.current_style(n));
        let elapsed = started.elapsed();
        #[cfg(debug_assertions)]
        if super::restyle_check::enabled() && styles.computed_from > 0 {
            let full = compute(&|_| None);
            assert!(
                full.chain == styles.chain,
                "the styles of {node:?} from known ancestors differ from those of a full chain"
            );
        }
        self.flushes.element_style(elapsed);
        Some(styles)
    }

    /// True if an element of `chain` can start a transition (its style
    /// has one with a duration) or has running ones.
    fn chain_transitions(
        &self,
        chain: &[(swb_dom::NodeId, Arc<swb_style::ComputedStyle>)],
    ) -> bool {
        let animations = self.animations.borrow();
        chain.iter().any(|(node, style)| {
            swb_style::animation::transition_properties::TransitionStyle::may_transition(style)
                || !animations
                    .transition_ids_of(swb_style::animation::AnimationOwner {
                        node: *node,
                        pseudo: None,
                    })
                    .is_empty()
        })
    }

    /// Keeps the styles of `chain` (from the document element down) as the
    /// before-change styles of the next style change event, up to the first
    /// `display: none` element (an element below one has no before-change
    /// style).
    fn note_queried(&mut self, chain: &[(swb_dom::NodeId, Arc<swb_style::ComputedStyle>)]) {
        for (node, style) in chain {
            if style.display == swb_style::Display::None {
                break;
            }
            self.queried_styles.insert(*node, Arc::clone(style));
        }
    }

    /// The style of `node` after a forced layout flush: from the full
    /// styles, or for an element without one (below `display: none`) from
    /// its chain with the container sizes of the new layout. `None` if the
    /// flush cannot run (no fonts lent: not in a script task).
    fn style_after_layout(
        &mut self,
        node: swb_dom::NodeId,
    ) -> Option<Arc<swb_style::ComputedStyle>> {
        if !self.script_layout_flush() {
            return None;
        }
        if !self.styles_stale
            && let Some(style) = self.styles.as_ref().and_then(|s| s.get(node))
        {
            return Some(Arc::clone(style));
        }
        let styles = self.element_chain(node)?;
        self.keep_chain(styles.chain, styles.computed_from)
    }

    /// Keeps the computed part of `chain` (from `computed_from` on) for the
    /// next queries and returns the style of its last element.
    fn keep_chain(
        &mut self,
        chain: Vec<(swb_dom::NodeId, Arc<swb_style::ComputedStyle>)>,
        computed_from: usize,
    ) -> Option<Arc<swb_style::ComputedStyle>> {
        let style = chain.last().map(|(_, s)| Arc::clone(s));
        self.element_styles
            .extend(chain.into_iter().skip(computed_from));
        style
    }
}
