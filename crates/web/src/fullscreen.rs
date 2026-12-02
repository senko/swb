//! The Fullscreen API for scripts (<https://fullscreen.spec.whatwg.org/>;
//! ADR 0048 section 10): `Element.requestFullscreen()`,
//! `Document.exitFullscreen()`, `fullscreenElement`, `fullscreenEnabled`,
//! their `webkit` names, and the delivery of the promises and of the
//! `fullscreenchange` and `fullscreenerror` events.
//!
//! The state is in the document (`swb_dom::Document::fullscreen_element`
//! and the stack) and the algorithms are the engine's: a call here asks the
//! host ([`EngineHost::fullscreen_request`](crate::EngineHost)), which
//! checks it, takes the user activation and queues it for the next rendering
//! update. The promises live here by the engine's number
//! (`DocState::fullscreen`); the engine settles them in a task of their own
//! ([`ScriptRuntime::fullscreen_settle`]) and fires the events in the next
//! task ([`ScriptRuntime::fullscreen_events`]), so that a `then` callback of
//! the promise runs first (measured in Chromium 148: the promise resolves
//! before `fullscreenchange`).

use swb_dom::NodeId;
use swb_js::{Gc, Object, Runtime, ThrowKind, Value, VmResult};

use crate::bindings::{self as b, Cx};
use crate::events::{DispatchTarget, TrustedEvent};
use crate::host::{FullscreenFire, FullscreenRejection, FullscreenSettle};
use crate::runtime::ScriptRuntime;
use crate::state::{dom, engine, engine_mut, state_mut};

impl ScriptRuntime {
    /// Settles the fullscreen promises of `settles` (one task): resolves
    /// them with `undefined`, or rejects them with a `TypeError`. A number
    /// without a promise (a `webkit` call) is skipped.
    pub fn fullscreen_settle(&mut self, settles: &[FullscreenSettle]) {
        let _ = self.task("a fullscreen promise", |rt| {
            settle(rt, settles).map_err(crate::runtime::task_error)
        });
    }

    /// Fires the fullscreen events of `events`, in order (one task each).
    pub fn fullscreen_events(&mut self, events: Vec<FullscreenFire>) {
        for event in events {
            let _ = self.task("a fullscreen event", |rt| {
                fire(rt, event).map_err(crate::runtime::task_error)
            });
        }
    }
}

/// Chromium's message of a rejection.
fn message(why: FullscreenRejection) -> &'static str {
    match why {
        FullscreenRejection::NotConnected => "Element is not connected",
        FullscreenRejection::Permissions => "Permissions check failed",
        FullscreenRejection::NotActive => {
            "Failed to execute 'exitFullscreen' on 'Document': Document not active"
        }
        FullscreenRejection::TooMany => "Too many fullscreen requests are waiting.",
    }
}

fn settle(rt: &mut Runtime, settles: &[FullscreenSettle]) -> VmResult<()> {
    for one in settles {
        let Some((promise, _realm)) = state_mut(rt)?.doc.fullscreen.remove(&one.id) else {
            continue;
        };
        match one.rejection {
            None => rt.resolve_pending_promise(promise, Value::Undefined)?,
            Some(why) => {
                let error = rt.new_error(ThrowKind::TypeError, message(why))?;
                rt.reject_pending_promise(promise, error.into())?;
            }
        }
    }
    Ok(())
}

fn fire(rt: &mut Runtime, event: FullscreenFire) -> VmResult<()> {
    let name = match (event.error, event.webkit) {
        (false, false) => "fullscreenchange",
        (true, false) => "fullscreenerror",
        (false, true) => "webkitfullscreenchange",
        (true, true) => "webkitfullscreenerror",
    };
    // Fullscreen "fullscreen change steps": a plain `Event` that bubbles and
    // is composed (measured: `bubbles` true, `Event`).
    let mut trusted = TrustedEvent::new(name);
    trusted.bubbles = true;
    trusted.composed = true;
    crate::scripts::fire(rt, DispatchTarget::Node(event.target), &trusted).map(drop)
}

/// A promise that is rejected already.
fn rejected(cx: &mut Cx<'_>, why: FullscreenRejection) -> b::Result<Gc<Object>> {
    let realm = cx.realm();
    let promise = cx.rt.new_pending_promise(realm)?;
    let error = cx.rt.new_error(ThrowKind::TypeError, message(why))?;
    cx.rt.reject_pending_promise(promise, error.into())?;
    Ok(promise)
}

/// A pending promise for the engine's request `id`.
fn pending(cx: &mut Cx<'_>, id: Option<u64>) -> b::Result<Gc<Object>> {
    let Some(id) = id else {
        return rejected(cx, FullscreenRejection::TooMany);
    };
    let realm = cx.realm();
    let promise = cx.rt.new_pending_promise(realm)?;
    state_mut(cx.rt)?
        .doc
        .fullscreen
        .insert(id, (promise, realm));
    Ok(promise)
}

/// `Element.requestFullscreen(options)`.
/// <https://fullscreen.spec.whatwg.org/#dom-element-requestfullscreen>
pub(crate) fn request_fullscreen(cx: &mut Cx<'_>, node: NodeId) -> b::Result<Gc<Object>> {
    let now = state_mut(cx.rt)?.doc.clock.page_now();
    let id = engine_mut(cx.rt)?.fullscreen_request(node, false, now);
    pending(cx, id)
}

/// `webkitRequestFullscreen()` and `webkitRequestFullScreen()`: no promise,
/// the `webkit` events.
pub(crate) fn webkit_request_fullscreen(cx: &mut Cx<'_>, node: NodeId) -> b::Result<()> {
    let now = state_mut(cx.rt)?.doc.clock.page_now();
    let _ = engine_mut(cx.rt)?.fullscreen_request(node, true, now);
    Ok(())
}

/// `Document.exitFullscreen()`.
/// <https://fullscreen.spec.whatwg.org/#dom-document-exitfullscreen>
pub(crate) fn exit_fullscreen(cx: &mut Cx<'_>) -> b::Result<Gc<Object>> {
    let id = engine_mut(cx.rt)?.fullscreen_exit(false);
    pending(cx, id)
}

/// `webkitExitFullscreen()` and `webkitCancelFullScreen()`.
pub(crate) fn webkit_exit_fullscreen(cx: &mut Cx<'_>) -> b::Result<()> {
    let _ = engine_mut(cx.rt)?.fullscreen_exit(true);
    Ok(())
}

/// `fullscreenElement` of the document or shadow root `root`: the top of the
/// document's fullscreen stack, retargeted against `root`, if it is in
/// `root`'s tree (Fullscreen "fullscreen element" with DOM "retarget"; a
/// document other than the window's has none).
pub(crate) fn fullscreen_element(cx: &Cx<'_>, root: NodeId) -> b::Result<Option<NodeId>> {
    let dom = dom(cx.rt)?;
    let Some(top) = dom.fullscreen_element() else {
        return Ok(None);
    };
    if dom.get(top).is_none() || !dom.is_connected(top) {
        return Ok(None);
    }
    let candidate = dom.retarget(top, root);
    Ok((dom.root(candidate) == root).then_some(candidate))
}

/// `document.fullscreenEnabled`: the window's document only.
pub(crate) fn fullscreen_enabled(cx: &Cx<'_>, document: NodeId) -> b::Result<bool> {
    Ok(document == NodeId::DOCUMENT && engine(cx.rt)?.fullscreen_enabled())
}

/// `document.webkitIsFullScreen`.
pub(crate) fn is_fullscreen(cx: &Cx<'_>, document: NodeId) -> b::Result<bool> {
    Ok(document == NodeId::DOCUMENT && dom(cx.rt)?.has_fullscreen())
}
