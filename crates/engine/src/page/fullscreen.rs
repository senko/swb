//! The Fullscreen API in the page (ADR 0048 section 10;
//! <https://fullscreen.spec.whatwg.org/>): "run the fullscreen steps" of the
//! rendering update. Scripts queue requests and exits in their documents
//! (`document/fullscreen.rs`); the update applies them in the order of the
//! calls, document by document in tree order, then settles the promises and
//! fires the events (measured in Chromium 148: the promise resolves before
//! `fullscreenchange`, and the change is not there before the update).
//!
//! The stack of fullscreen elements is in each document (`swb_dom`,
//! `top_layer/fullscreen.rs`). A document in a frame that enters fullscreen
//! puts the `iframe` element of each ancestor on the stack of the parent's
//! document (measured: the parent's `fullscreenElement` is the `iframe`, and
//! `:fullscreen` matches it); an exit pops one level, and a frame whose
//! stack ran empty leaves its parent's stack. An exit of the parent past its
//! `iframe` empties the frame's stack too.
//!
//! The window: the page tells the front end whether a document is fullscreen
//! ([`Page::is_fullscreen`]); the GUI then hides its toolbar and makes the
//! window fullscreen (ADR 0048 section 10, "The GUI"). Headless runs do
//! nothing more (measured: the viewport does not change).

use swb_dom::{FullscreenEvent, FullscreenEventKind, NodeId};
use swb_net::Origin;
use swb_web::{FullscreenFire, FullscreenRejection, FullscreenSettle};

use super::Page;
use crate::document::DocumentState;
use crate::document::fullscreen::Job;
use crate::frames::FrameId;

/// Deepest chain of frames that an exit walks (a bound; the page's frame
/// depth is smaller).
const MAX_DEPTH: usize = 64;

impl Page {
    /// True if some document has queued fullscreen calls or events: the
    /// next rendering update has work.
    pub(super) fn fullscreen_due(&self) -> bool {
        let due = |d: &DocumentState| d.fullscreen.has_pending() || d.dom.has_fullscreen_events();
        if self.doc.as_deref().is_some_and(due) {
            return true;
        }
        self.frames.count() > 0
            && self
                .frames
                .tree_order()
                .into_iter()
                .skip(1)
                .any(|id| self.doc_of(id).is_some_and(due))
    }

    /// True if an element of the top-level document is fullscreen: the front
    /// end shows the window fullscreen (ADR 0048 section 10).
    pub fn is_fullscreen(&self) -> bool {
        self.doc.as_deref().is_some_and(|d| d.dom.has_fullscreen())
    }

    /// The user left fullscreen through the browser (Escape, or the window
    /// left fullscreen through the desktop): Fullscreen "fully exit
    /// fullscreen". Every document's stack is emptied and the events are
    /// queued for the next rendering update. Returns true if a document was
    /// fullscreen.
    pub fn exit_fullscreen_fully(&mut self) -> bool {
        let ids = self.frames.tree_order();
        let mut any = false;
        let mut waiting = false;
        for id in ids {
            let Some(doc) = self.doc_of_mut(id) else {
                continue;
            };
            for element in doc.dom.fullscreen_clear().into_iter().rev() {
                doc.dom.queue_fullscreen_event(FullscreenEvent {
                    kind: FullscreenEventKind::Change,
                    target: element,
                    webkit: false,
                });
                any = true;
            }
            // Requests that wait fail: the update rejects their promises
            // (and frees their entries).
            waiting |= doc.fullscreen.has_pending();
            doc.fullscreen.fail_requests();
        }
        if any || waiting {
            self.request_frame();
        }
        any
    }

    /// The step "run the fullscreen steps" of the rendering update: applies
    /// the queued calls, then delivers the promises and the events. True if
    /// anything ran.
    pub(super) fn run_fullscreen_steps(&mut self) -> bool {
        if !self.fullscreen_due() {
            return false;
        }
        let ids = self.frames.tree_order();
        let failed = self.settle_failed_calls(&ids);
        let mut settles: Vec<(FrameId, Vec<FullscreenSettle>)> = Vec::new();
        for &id in &ids {
            let jobs = self
                .doc_of_mut(id)
                .map(|d| d.fullscreen.take())
                .unwrap_or_default();
            let mut list = Vec::new();
            for (number, job) in jobs {
                let rejection = self.apply_job(id, job);
                list.push(FullscreenSettle {
                    id: number,
                    rejection,
                });
            }
            settles.push((id, list));
        }
        self.sync_display_mode();
        let mut ran = false;
        for (id, list) in settles {
            if !list.is_empty() {
                ran = true;
                self.run_task_in(id, |script| script.fullscreen_settle(&list));
            }
            let events = self.take_fire_list(id);
            if !events.is_empty() {
                ran = true;
                self.run_task_in(id, |script| script.fullscreen_events(events));
            }
        }
        // The media queries of scripts see the new display mode.
        self.request_frame();
        ran || failed
    }

    /// The calls whose checks failed in their task (no activation, not
    /// allowed, not connected, or the user left fullscreen while they
    /// waited): their promises reject and their `fullscreenerror` events
    /// fire first, document by document in tree order, before the update
    /// applies any call (measured in Chromium 148, cases `one-activation-*`
    /// of `tools/probes/fullscreen-frames.json`: the error comes before the
    /// `fullscreenchange` of a request that passed in the same task, and the
    /// document's `fullscreenElement` is still null in its handler). True
    /// if there were any.
    fn settle_failed_calls(&mut self, ids: &[FrameId]) -> bool {
        let mut ran = false;
        for &id in ids {
            let Some(doc) = self.doc_of_mut(id) else {
                continue;
            };
            let failed = doc.fullscreen.take_failed();
            if failed.is_empty() {
                continue;
            }
            let mut list = Vec::new();
            let mut fires = Vec::new();
            for (number, job) in failed {
                let rejection = match job {
                    Job::Request {
                        element,
                        webkit,
                        error,
                    } => {
                        let event = FullscreenEvent {
                            kind: FullscreenEventKind::Error,
                            target: element,
                            webkit,
                        };
                        fires.push(fire_of(&doc.dom, event));
                        error
                    }
                    Job::Exit { error, .. } => error,
                };
                list.push(FullscreenSettle {
                    id: number,
                    rejection,
                });
            }
            ran = true;
            self.run_task_in(id, |script| script.fullscreen_settle(&list));
            if !fires.is_empty() {
                self.run_task_in(id, |script| script.fullscreen_events(fires));
            }
        }
        ran
    }

    /// The queued events of the document of `id`, with the targets that
    /// they have now: the element if it is connected, else the document
    /// (Fullscreen "fullscreen change steps").
    fn take_fire_list(&mut self, id: FrameId) -> Vec<FullscreenFire> {
        let Some(doc) = self.doc_of_mut(id) else {
            return Vec::new();
        };
        let events = doc.dom.take_fullscreen_events();
        events
            .into_iter()
            .map(|event| fire_of(&doc.dom, event))
            .collect()
    }

    /// Makes `display-mode: fullscreen` follow the top-level document's
    /// stack, in every document of the page.
    fn sync_display_mode(&mut self) {
        let on = self.is_fullscreen();
        for id in self.frames.tree_order() {
            if let Some(doc) = self.doc_of_mut(id) {
                doc.set_display_fullscreen(on);
                doc.sync_controls_fullscreen();
            }
        }
    }

    /// Applies one queued call of the document of `id`; the rejection of its
    /// promise, if it ends in one.
    fn apply_job(&mut self, id: FrameId, job: Job) -> Option<FullscreenRejection> {
        match job {
            Job::Request {
                element,
                webkit,
                error,
            } => {
                let rejection = error.or_else(|| self.apply_request(id, element, webkit));
                if rejection.is_some()
                    && let Some(doc) = self.doc_of_mut(id)
                {
                    doc.dom.queue_fullscreen_event(FullscreenEvent {
                        kind: FullscreenEventKind::Error,
                        target: element,
                        webkit,
                    });
                }
                rejection
            }
            Job::Exit { webkit, error } => error.or_else(|| self.apply_exit(id, webkit)),
        }
    }

    /// Fullscreen "request fullscreen", the steps that change the documents:
    /// the element goes on its document's stack and the `iframe` elements of
    /// its ancestors on theirs, each with a `fullscreenchange` event.
    fn apply_request(
        &mut self,
        id: FrameId,
        element: NodeId,
        webkit: bool,
    ) -> Option<FullscreenRejection> {
        let doc = self.doc_of_mut(id)?;
        if !doc.dom.is_connected(element) {
            return Some(FullscreenRejection::NotConnected);
        }
        // Measured: a request for the fullscreen element resolves with no
        // event.
        if doc.dom.fullscreen_element() == Some(element) {
            return None;
        }
        if !doc.dom.fullscreen_push(element) {
            return Some(FullscreenRejection::TooMany);
        }
        doc.dom.set_fullscreen_webkit(element, webkit);
        doc.dom.queue_fullscreen_event(change(element, webkit));
        let mut frame = id;
        for _ in 0..MAX_DEPTH {
            let Some((parent, container)) = self.parent_and_container(frame) else {
                break;
            };
            let Some(pdoc) = self.doc_of_mut(parent) else {
                break;
            };
            if pdoc.dom.fullscreen_element() != Some(container)
                && pdoc.dom.fullscreen_push(container)
            {
                pdoc.dom.set_fullscreen_webkit(container, webkit);
                pdoc.dom.queue_fullscreen_event(change(container, webkit));
            }
            frame = parent;
        }
        if id == FrameId::TOP {
            self.blur_outside_fullscreen(element);
        }
        None
    }

    /// The focused element of the top-level document loses the focus, with
    /// its events, if it is not in the subtree of the new fullscreen
    /// `element` (measured in Chromium 148, `tools/probes/fullscreen-focus.json`:
    /// `blur` comes before `fullscreenchange`, and the document's
    /// `activeElement` is the body). A document that has no scripts loses it
    /// without events.
    fn blur_outside_fullscreen(&mut self, element: NodeId) {
        let Some(doc) = self.doc.as_deref() else {
            return;
        };
        let Some(focus) = doc.states.focus else {
            return;
        };
        let inside = focus == element || doc.dom.flat_ancestors(focus).any(|a| a == element);
        if inside || self.active_frame != FrameId::TOP {
            return;
        }
        if self.script_input() {
            self.scripted_focus(None, false);
        } else {
            self.update_states(|s| {
                s.focus = None;
                s.focus_visible = false;
            });
        }
    }

    /// Fullscreen "exit fullscreen": the top element leaves the stack of the
    /// document of `id`; a frame whose stack is empty leaves its parent's
    /// stack; the frames below an `iframe` that left are emptied.
    fn apply_exit(&mut self, id: FrameId, webkit: bool) -> Option<FullscreenRejection> {
        let doc = self.doc_of_mut(id)?;
        let Some(top) = doc.dom.fullscreen_pop() else {
            return Some(FullscreenRejection::NotActive);
        };
        doc.dom.queue_fullscreen_event(change(top, webkit));
        self.exit_below(id, top, webkit, 0);
        self.unfullscreen_containers(id, webkit);
        None
    }

    /// The document of frame `id` has no fullscreen element left (or never
    /// had): the `iframe` of its frame leaves the stack of the parent's
    /// document, with a `fullscreenchange` there, and so on up while a
    /// document's stack runs empty.
    fn unfullscreen_containers(&mut self, id: FrameId, webkit: bool) {
        let mut frame = id;
        for _ in 0..MAX_DEPTH {
            if self.doc_of(frame).is_some_and(|d| d.dom.has_fullscreen()) {
                break;
            }
            let Some((parent, container)) = self.parent_and_container(frame) else {
                break;
            };
            let Some(pdoc) = self.doc_of_mut(parent) else {
                break;
            };
            if pdoc.dom.fullscreen_remove(container) {
                pdoc.dom.queue_fullscreen_event(change(container, webkit));
            }
            frame = parent;
        }
    }

    /// The document of frame `id` is about to be replaced by a navigation
    /// (Fullscreen's unloading document cleanup steps: "fully exit
    /// fullscreen" for the unloaded document). Its stack is emptied (the
    /// document and its events go away) and the `iframe` of the frame leaves
    /// the stack of the parent's document, with a `fullscreenchange` there,
    /// the new document gets none (measured in Chromium 148,
    /// `tools/probes/fullscreen-frames.json`, cases `frame-navigates-*`: the
    /// parent's `fullscreenElement` is null and `:fullscreen` no longer
    /// matches the `iframe` after the navigation, and `exitFullscreen()`
    /// then rejects). Without this, the parent would stay fullscreen over
    /// the new document and the window would keep hiding the toolbar.
    pub(super) fn frame_leaves_fullscreen(&mut self, id: FrameId) {
        let Some(doc) = self.doc_of_mut(id) else {
            return;
        };
        // Most documents were never fullscreen: nothing to do.
        if !doc.dom.has_fullscreen() {
            return;
        }
        let _ = doc.dom.fullscreen_clear();
        let _ = doc.dom.take_fullscreen_events();
        self.unfullscreen_containers(id, false);
        self.request_frame();
    }

    /// `element` left the stack of the document of `id`: if it is the
    /// `iframe` of a child frame, that frame's document leaves fullscreen
    /// too (all of its stack), and so on down.
    fn exit_below(&mut self, id: FrameId, element: NodeId, webkit: bool, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        let child = self.frames.get(id).and_then(|f| {
            f.children
                .iter()
                .copied()
                .find(|&c| self.frames.get(c).and_then(|c| c.container) == Some(element))
        });
        let Some(child) = child else {
            return;
        };
        let Some(doc) = self.doc_of_mut(child) else {
            return;
        };
        let cleared = doc.dom.fullscreen_clear();
        for &gone in cleared.iter().rev() {
            doc.dom.queue_fullscreen_event(change(gone, webkit));
        }
        for gone in cleared {
            self.exit_below(child, gone, webkit, depth + 1);
        }
    }

    /// The parent frame of `frame` and the `iframe` element that holds it.
    fn parent_and_container(&self, frame: FrameId) -> Option<(FrameId, NodeId)> {
        let record = self.frames.get(frame)?;
        Some((record.parent?, record.container?))
    }

    /// Whether the document that frame `id` gets, with `origin`, may use the
    /// Fullscreen API: its parent may, and the permissions policy allows
    /// `fullscreen` for it (HTML "allowed to use"; the default allowlist is
    /// `'self'`: a frame of the parent's origin always may unless an `allow`
    /// attribute says `'none'`; another origin needs `allowfullscreen` or an
    /// `allow` attribute with the `fullscreen` directive). Departure: an
    /// `allow` directive with explicit origins counts as allowed.
    pub(super) fn fullscreen_allowed_for(&self, id: FrameId, origin: &Origin) -> bool {
        let Some((parent, container)) = self.parent_and_container(id) else {
            return true;
        };
        let Some(pdoc) = self.doc_of(parent) else {
            return false;
        };
        if !pdoc.fullscreen_allowed {
            return false;
        }
        let Some(element) = pdoc.dom.element(container) else {
            return false;
        };
        let same_origin = self
            .frames
            .get(parent)
            .and_then(|f| f.origin.as_ref())
            .is_some_and(|o| o == origin);
        match allow_directive(element.attr("allow")) {
            Some(Directive::None) => false,
            Some(Directive::Self_) => same_origin,
            Some(Directive::Src) => true,
            None => element.has_attr("allowfullscreen") || same_origin,
        }
    }
}

/// What to fire for a queued event: the target is the element if it is
/// connected now, else the document.
fn fire_of(dom: &swb_dom::Document, event: FullscreenEvent) -> FullscreenFire {
    let connected = dom.element(event.target).is_some() && dom.is_connected(event.target);
    FullscreenFire {
        target: if connected {
            event.target
        } else {
            NodeId::DOCUMENT
        },
        error: event.kind == FullscreenEventKind::Error,
        webkit: event.webkit,
    }
}

/// A fullscreen change event of `element`.
fn change(element: NodeId, webkit: bool) -> FullscreenEvent {
    FullscreenEvent {
        kind: FullscreenEventKind::Change,
        target: element,
        webkit,
    }
}

/// What an `allow` attribute says about `fullscreen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Directive {
    /// `'none'`.
    None,
    /// `'self'`: the parent's origin only.
    Self_,
    /// No allowlist, `*` or `'src'`: the frame's own origin (and an explicit
    /// origin list, which swb does not compare).
    Src,
}

/// The `fullscreen` directive of the `allow` attribute `attribute`, if it has
/// one (the permissions policy's serialized policy directive).
fn allow_directive(attribute: Option<&str>) -> Option<Directive> {
    for directive in attribute?.split(';') {
        let mut tokens = directive.split_ascii_whitespace();
        if tokens.next() != Some("fullscreen") {
            continue;
        }
        let list: Vec<&str> = tokens.collect();
        if list.contains(&"'none'") {
            return Some(Directive::None);
        }
        if list.contains(&"'self'") && !list.contains(&"*") && !list.contains(&"'src'") {
            return Some(Directive::Self_);
        }
        return Some(Directive::Src);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allow_attribute_names_fullscreen() {
        assert_eq!(allow_directive(None), None);
        assert_eq!(allow_directive(Some("camera")), None);
        assert_eq!(allow_directive(Some("fullscreen")), Some(Directive::Src));
        assert_eq!(
            allow_directive(Some("camera; fullscreen *")),
            Some(Directive::Src)
        );
        assert_eq!(
            allow_directive(Some("fullscreen 'none'")),
            Some(Directive::None)
        );
        assert_eq!(
            allow_directive(Some("fullscreen 'self'")),
            Some(Directive::Self_)
        );
    }
}
