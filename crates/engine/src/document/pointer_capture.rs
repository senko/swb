//! The document's side of the pointer capture of scripts (M15 step 6a): `setPointerCapture()`,
//! `releasePointerCapture()` and `hasPointerCapture()` change the pending capture target; the
//! page makes it effective before the next pointer event and fires `gotpointercapture` and
//! `lostpointercapture` (`page/events.rs`).
//!
//! Pointer Events, "Setting pointer capture", "Releasing pointer capture" and "Process pending
//! pointer capture": <https://www.w3.org/TR/pointerevents3/#setting-pointer-capture>. Measured
//! in Chromium 148 (`tools/probes/pointer-capture.json`): the mouse is the pointer with id 1,
//! which is always there; a call with another id throws `NotFoundError`; a call for a detached
//! element throws `InvalidStateError`; a call while no button is held does nothing;
//! `hasPointerCapture()` is true as soon as the call returned (the capture is pending); a
//! `setPointerCapture()` of another element replaces the target.

use swb_dom::NodeId;
use swb_web::PointerCaptureError;

use super::DocumentState;

/// The pointer id of the mouse in Chromium's pointer events.
pub(crate) const MOUSE_POINTER_ID: i32 = 1;

/// What scripts asked for, and the buttons that decide whether a request counts.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PointerCapture {
    /// The element that the next pointer event makes the capture target.
    pub(crate) pending: Option<NodeId>,
    /// The mouse buttons held (the page's `buttons`): a request counts only while one is.
    pub(crate) buttons: u16,
}

impl DocumentState {
    /// `element.setPointerCapture(pointerId)`.
    pub(crate) fn script_set_pointer_capture(
        &mut self,
        node: NodeId,
        pointer_id: i32,
    ) -> Result<(), PointerCaptureError> {
        if pointer_id != MOUSE_POINTER_ID {
            return Err(PointerCaptureError::NoPointer);
        }
        if !self.dom.is_connected(node) {
            return Err(PointerCaptureError::NotConnected);
        }
        // The pointer is not in the active buttons state: no effect.
        if self.pointer_capture.buttons != 0 {
            self.pointer_capture.pending = Some(node);
        }
        Ok(())
    }

    /// `element.releasePointerCapture(pointerId)`: only the element that is the pending target
    /// releases it.
    pub(crate) fn script_release_pointer_capture(
        &mut self,
        node: NodeId,
        pointer_id: i32,
    ) -> Result<(), PointerCaptureError> {
        if pointer_id != MOUSE_POINTER_ID {
            return Err(PointerCaptureError::NoPointer);
        }
        if self.pointer_capture.pending == Some(node) {
            self.pointer_capture.pending = None;
        }
        Ok(())
    }

    /// `element.hasPointerCapture(pointerId)`.
    pub(crate) fn script_has_pointer_capture(&self, node: NodeId, pointer_id: i32) -> bool {
        pointer_id == MOUSE_POINTER_ID && self.pointer_capture.pending == Some(node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state with one pending target is what the calls read; the rules of the calls are
    /// tested against Chromium's answers in `crates/engine/tests/pointer_capture.rs`.
    #[test]
    fn the_default_state_has_no_target() {
        let state = PointerCapture::default();
        assert_eq!(state.pending, None);
        assert_eq!(state.buttons, 0);
    }
}
