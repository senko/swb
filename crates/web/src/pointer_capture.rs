//! `Element.setPointerCapture()`, `releasePointerCapture()` and `hasPointerCapture()`
//! (Pointer Events, "Setting pointer capture",
//! <https://www.w3.org/TR/pointerevents3/#setting-pointer-capture>; M15 step 6a: the time slider
//! of the hero captures the pointer at `pointerdown`, so that the drag goes on outside it).
//!
//! The state is the engine's ([`EngineHost::set_pointer_capture`](crate::EngineHost)): the pending
//! capture target, and the capture that the next pointer event makes effective, with
//! `gotpointercapture` and `lostpointercapture`. The errors and their messages are Chromium 148's
//! (`tools/probes/pointer-capture.json`, case `capture-api-edges`).

use swb_dom::NodeId;

use crate::bindings::{self as b, Cx, Exception};
use crate::host::PointerCaptureError;
use crate::state::engine_mut;

/// The exception of a failed call (the bindings add `Failed to execute 'METHOD' on 'Element': `).
fn error(why: PointerCaptureError) -> Exception {
    match why {
        PointerCaptureError::NoPointer => Exception::dom(
            "NotFoundError",
            "No active pointer with the given id is found.",
        ),
        PointerCaptureError::NotConnected => {
            Exception::dom("InvalidStateError", "InvalidStateError")
        }
    }
}

/// `element.setPointerCapture(pointerId)`.
pub(crate) fn set(cx: &mut Cx<'_>, node: NodeId, pointer_id: i32) -> b::Result<()> {
    engine_mut(cx.rt)?
        .set_pointer_capture(node, pointer_id)
        .map_err(error)
}

/// `element.releasePointerCapture(pointerId)`.
pub(crate) fn release(cx: &mut Cx<'_>, node: NodeId, pointer_id: i32) -> b::Result<()> {
    engine_mut(cx.rt)?
        .release_pointer_capture(node, pointer_id)
        .map_err(error)
}

/// `element.hasPointerCapture(pointerId)`.
pub(crate) fn has(cx: &mut Cx<'_>, node: NodeId, pointer_id: i32) -> b::Result<bool> {
    Ok(engine_mut(cx.rt)?.has_pointer_capture(node, pointer_id))
}
