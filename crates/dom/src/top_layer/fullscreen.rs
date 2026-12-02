//! The fullscreen state of a document (Fullscreen API,
//! <https://fullscreen.spec.whatwg.org/>; ADR 0048 section 10 and its
//! implementation notes of step 5): the stack of fullscreen elements, their
//! place in the top layer, and the queue of `fullscreenchange` and
//! `fullscreenerror` events that the next rendering update fires.
//!
//! The stack is a list of elements of the document in the order that they
//! entered fullscreen (Chromium measured: a request while another element is
//! fullscreen pushes, an exit pops one level, case `enter-replace-exit` of
//! `tools/probes/fullscreen-api.json`). Each has the flag `FULLSCREEN`
//! (`:fullscreen`) and is in the top layer, where the layer order of the
//! other top-layer elements goes on (a popover shown later is above it). An
//! element that is also a showing popover or a modal dialog stays in the top
//! layer when it leaves fullscreen.
//!
//! The topmost fullscreen element blocks the rest of the document as a modal
//! dialog does (`Document::blocking_dialog`; measured in Chromium 148, probe
//! `tools/probes/fullscreen-focus.json`: `focus()` of an element outside does
//! nothing, Tab stays in the element, and the focus that was outside is
//! lost when the element enters fullscreen).
//!
//! The removing steps ([`Document::top_layer_removed`]) take a removed element
//! out of the stack at once (measured: `fullscreenElement` is null right
//! after `remove()`) and queue a `fullscreenchange` event for it. The event
//! target is decided when the event fires: the element if it is connected
//! then, else the document.
//!
//! The work that page input can cause is bounded: the stack holds at most
//! [`MAX_STACK`] elements, and the queue [`MAX_EVENTS`] events (the oldest
//! are dropped).

use super::flags;
use crate::tree::{Document, NodeId};

/// The most elements in a document's fullscreen stack; a request past it
/// fails like any other.
pub const MAX_STACK: usize = 256;

/// The most events that wait for the next rendering update; the oldest are
/// dropped.
pub const MAX_EVENTS: usize = 1024;

/// The type of a queued fullscreen event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenEventKind {
    /// `fullscreenchange` (or `webkitfullscreenchange`).
    Change,
    /// `fullscreenerror` (or `webkitfullscreenerror`).
    Error,
}

/// A fullscreen event that waits for the next rendering update (Fullscreen
/// "pending fullscreen events").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullscreenEvent {
    /// Change or error.
    pub kind: FullscreenEventKind,
    /// The element that the event is for; the event goes to the document if
    /// the element is not connected when the event fires.
    pub target: NodeId,
    /// True for the `webkit` names (Chromium fires only those for a
    /// `webkitRequestFullscreen()` call).
    pub webkit: bool,
}

impl Document {
    /// The top element of the document's fullscreen stack (Fullscreen "fullscreen
    /// element"), not retargeted.
    pub fn fullscreen_element(&self) -> Option<NodeId> {
        self.top_layer.as_deref()?.fullscreen.last().copied()
    }

    /// The fullscreen stack, bottom first.
    pub fn fullscreen_stack(&self) -> &[NodeId] {
        self.top_layer
            .as_deref()
            .map_or(&[], |s| s.fullscreen.as_slice())
    }

    /// True if an element of the document is fullscreen: one field read.
    #[inline]
    pub fn has_fullscreen(&self) -> bool {
        self.top_layer
            .as_deref()
            .is_some_and(|s| !s.fullscreen.is_empty())
    }

    /// Puts `element` on top of the fullscreen stack and into the top layer
    /// (Fullscreen "request fullscreen", the steps that change the document).
    /// An element that is in the stack moves to the top. False if the stack
    /// is full or `element` is no element.
    pub fn fullscreen_push(&mut self, element: NodeId) -> bool {
        if self.element(element).is_none() {
            return false;
        }
        let state = self.top_layer_state();
        if let Some(index) = state.fullscreen.iter().rposition(|&n| n == element) {
            state.fullscreen.remove(index);
        } else if state.fullscreen.len() >= MAX_STACK {
            return false;
        }
        state.fullscreen.push(element);
        state.add_to_layer(element);
        self.set_flags(element, flags::FULLSCREEN | flags::TOP_LAYER, true);
        self.refresh_blocking();
        self.record_top_layer(element);
        true
    }

    /// Takes `element` out of the fullscreen stack, wherever it is (Fullscreen
    /// "unfullscreen an element"). False if it was not in it.
    pub fn fullscreen_remove(&mut self, element: NodeId) -> bool {
        let Some(state) = self.top_layer.as_deref_mut() else {
            return false;
        };
        let Some(index) = state.fullscreen.iter().rposition(|&n| n == element) else {
            return false;
        };
        state.fullscreen.remove(index);
        self.leave_fullscreen(element);
        true
    }

    /// Takes the top element out of the stack.
    pub fn fullscreen_pop(&mut self) -> Option<NodeId> {
        let element = self.top_layer.as_deref_mut()?.fullscreen.pop()?;
        self.leave_fullscreen(element);
        Some(element)
    }

    /// Empties the stack (Fullscreen "fully exit fullscreen"); returns the
    /// elements, bottom first.
    pub fn fullscreen_clear(&mut self) -> Vec<NodeId> {
        let Some(state) = self.top_layer.as_deref_mut() else {
            return Vec::new();
        };
        let elements = std::mem::take(&mut state.fullscreen);
        for &element in &elements {
            self.leave_fullscreen(element);
        }
        elements
    }

    /// The element left the stack: it loses the flag, and the top layer
    /// unless a popover or a modal dialog keeps it there.
    fn leave_fullscreen(&mut self, element: NodeId) {
        if let Some(state) = self.top_layer.as_deref_mut() {
            state.fullscreen_webkit.retain(|&n| n != element);
        }
        let keep = self
            .element(element)
            .is_some_and(|e| e.flags & (flags::POPOVER_SHOWING | flags::MODAL) != 0);
        self.set_flags(element, flags::FULLSCREEN, false);
        if !keep {
            if let Some(state) = self.top_layer.as_deref_mut() {
                state.remove_from_layer(element);
            }
            self.set_flags(element, flags::TOP_LAYER, false);
        }
        self.refresh_blocking();
        self.record_top_layer(element);
    }

    /// Queues a fullscreen event for the next rendering update.
    pub fn queue_fullscreen_event(&mut self, event: FullscreenEvent) {
        let state = self.top_layer_state();
        if state.fullscreen_events.len() >= MAX_EVENTS {
            state.fullscreen_events.remove(0);
        }
        state.fullscreen_events.push(event);
    }

    /// Takes the queued fullscreen events, oldest first.
    pub fn take_fullscreen_events(&mut self) -> Vec<FullscreenEvent> {
        self.top_layer
            .as_deref_mut()
            .map(|s| std::mem::take(&mut s.fullscreen_events))
            .unwrap_or_default()
    }

    /// True if fullscreen events wait.
    pub fn has_fullscreen_events(&self) -> bool {
        self.top_layer
            .as_deref()
            .is_some_and(|s| !s.fullscreen_events.is_empty())
    }

    /// Records that `element`, which is in the fullscreen stack, entered it
    /// through `webkitRequestFullscreen()` (`on`) or the standard call: the
    /// events of its removal have the same names as those of its entry.
    pub fn set_fullscreen_webkit(&mut self, element: NodeId, on: bool) {
        let Some(state) = self.top_layer.as_deref_mut() else {
            return;
        };
        state.fullscreen_webkit.retain(|&n| n != element);
        if on && state.fullscreen.contains(&element) {
            state.fullscreen_webkit.push(element);
        }
    }

    /// The removing steps for a fullscreen `element` (it was removed): it
    /// leaves the stack and a `fullscreenchange` event is queued (with the
    /// `webkit` name if the element entered through the `webkit` call).
    pub(super) fn fullscreen_removed(&mut self, element: NodeId) {
        let webkit = self
            .top_layer
            .as_deref()
            .is_some_and(|s| s.fullscreen_webkit.contains(&element));
        if self.fullscreen_remove(element) {
            self.queue_fullscreen_event(FullscreenEvent {
                kind: FullscreenEventKind::Change,
                target: element,
                webkit,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::parse_html;

    fn doc() -> Document {
        parse_html("<div id=a></div><div id=b><p id=c></p></div>")
    }

    #[test]
    fn the_stack_pushes_and_pops() {
        let mut doc = doc();
        let (a, b) = (
            doc.element_by_id("a").unwrap(),
            doc.element_by_id("b").unwrap(),
        );
        assert!(!doc.has_fullscreen());
        assert!(doc.fullscreen_push(a));
        assert!(doc.fullscreen_push(b));
        assert_eq!(doc.fullscreen_element(), Some(b));
        assert_eq!(doc.fullscreen_stack(), &[a, b]);
        assert!(doc.element(a).unwrap().in_top_layer());
        // A push of an element in the stack moves it to the top.
        assert!(doc.fullscreen_push(a));
        assert_eq!(doc.fullscreen_stack(), &[b, a]);
        assert_eq!(doc.fullscreen_pop(), Some(a));
        assert!(!doc.element(a).unwrap().in_top_layer());
        assert_eq!(doc.fullscreen_element(), Some(b));
        assert_eq!(doc.fullscreen_clear(), vec![b]);
        assert!(!doc.has_fullscreen());
        assert_eq!(doc.top_layer().unwrap().layer().len(), 0);
    }

    #[test]
    fn removal_leaves_the_stack_and_queues_one_event() {
        let mut doc = doc();
        let (b, c) = (
            doc.element_by_id("b").unwrap(),
            doc.element_by_id("c").unwrap(),
        );
        assert!(doc.fullscreen_push(c));
        assert!(doc.fullscreen_push(b));
        // The removal of the ancestor takes both out.
        doc.remove(b);
        assert!(!doc.has_fullscreen());
        let events = doc.take_fullscreen_events();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.kind == FullscreenEventKind::Change));
        assert!(!doc.has_fullscreen_events());
    }

    #[test]
    fn the_removal_event_of_a_webkit_element_has_the_webkit_name() {
        let mut doc = doc();
        let (a, b) = (
            doc.element_by_id("a").unwrap(),
            doc.element_by_id("b").unwrap(),
        );
        assert!(doc.fullscreen_push(a));
        assert!(doc.fullscreen_push(b));
        doc.set_fullscreen_webkit(a, true);
        doc.set_fullscreen_webkit(b, true);
        // The standard call again for `b` clears the mark.
        doc.set_fullscreen_webkit(b, false);
        doc.remove(a);
        doc.remove(b);
        let flags: Vec<bool> = doc
            .take_fullscreen_events()
            .iter()
            .map(|e| e.webkit)
            .collect();
        assert_eq!(flags, vec![true, false]);
    }

    #[test]
    fn many_removed_nodes_with_an_empty_stack_scan_nothing() {
        // A queued event of a node that left the arena goes to the document
        // (one pass for all the nodes; none without a stack or events).
        let mut doc = doc();
        let (a, b) = (
            doc.element_by_id("a").unwrap(),
            doc.element_by_id("b").unwrap(),
        );
        doc.queue_fullscreen_event(FullscreenEvent {
            kind: FullscreenEventKind::Change,
            target: a,
            webkit: false,
        });
        let _ = doc.forget_top_layer_nodes(&[a, b]);
        let events = doc.take_fullscreen_events();
        assert_eq!(events[0].target, NodeId::DOCUMENT);
        assert_eq!(doc.forget_top_layer_nodes(&[a, b]).len(), 0);
    }

    #[test]
    fn the_stack_and_the_queue_are_bounded() {
        let mut doc = doc();
        let a = doc.element_by_id("a").unwrap();
        for _ in 0..(MAX_EVENTS + 10) {
            doc.queue_fullscreen_event(FullscreenEvent {
                kind: FullscreenEventKind::Error,
                target: a,
                webkit: false,
            });
        }
        assert_eq!(doc.take_fullscreen_events().len(), MAX_EVENTS);
        // Many distinct elements: the stack stops at the limit.
        let mut html = String::new();
        for i in 0..MAX_STACK + 5 {
            let _ = write!(html, "<i id=n{i}></i>");
        }
        let mut doc = parse_html(&html);
        let mut pushed = 0;
        for i in 0..MAX_STACK + 5 {
            let n = doc.element_by_id(&format!("n{i}")).unwrap();
            if doc.fullscreen_push(n) {
                pushed += 1;
            }
        }
        assert_eq!(pushed, MAX_STACK);
    }

    #[test]
    fn a_popover_keeps_the_top_layer_after_fullscreen() {
        let mut doc = doc();
        let a = doc.element_by_id("a").unwrap();
        doc.fullscreen_push(a);
        // As a showing popover would.
        doc.set_flags(a, flags::POPOVER_SHOWING, true);
        assert!(doc.fullscreen_remove(a));
        assert!(doc.element(a).unwrap().in_top_layer());
    }
}
