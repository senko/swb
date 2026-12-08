//! The `<canvas>` elements of a document that have a 2D context (ADR 0051
//! section 6). The bindings make each canvas through
//! `EngineHost::new_canvas` and draw into it; before a frame, the engine
//! takes a snapshot of each bitmap that changed into the document's images,
//! which bumps the image's content generation: the damage of the frame is
//! the canvas's box, and no style, layout or display list work runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use swb_canvas::{Canvas, DocumentCanvasState};
use swb_dom::NodeId;

use super::DocumentState;

/// The canvases of a document and their shared budgets.
#[derive(Debug, Default)]
pub(crate) struct Canvases {
    memory: DocumentCanvasState,
    by_node: HashMap<NodeId, Rc<RefCell<Canvas>>>,
    /// A canvas outside the document changed since the last frame: its
    /// pixels are taken when it is connected.
    detached_changed: bool,
}

impl Canvases {
    /// The canvas of the element `node`, made with a bitmap of `size` (the
    /// element's `width` and `height`) if it has none.
    pub(crate) fn create(
        &mut self,
        node: NodeId,
        (width, height): (u32, u32),
        opaque: bool,
    ) -> Rc<RefCell<Canvas>> {
        let memory = &self.memory;
        Rc::clone(
            self.by_node.entry(node).or_insert_with(|| {
                Rc::new(RefCell::new(Canvas::new(width, height, opaque, memory)))
            }),
        )
    }

    /// True if a script drew since the last frame took the bitmaps: the
    /// frame is outdated. A canvas outside the document does not count
    /// after that frame.
    pub(crate) fn drawn(&self) -> bool {
        self.memory.changed()
    }

    /// The bytes of the bitmaps (tests).
    pub(crate) fn bytes(&self) -> u64 {
        self.memory.used()
    }

    /// A task starts: the draws may do their share of work again (ADR 0051
    /// section 7).
    pub(crate) fn begin_task(&self) {
        self.memory.begin_task();
    }
}

impl DocumentState {
    /// Gives the images of the document the bitmaps of the connected
    /// canvases that changed since the last call.
    pub(crate) fn sync_canvas_images(&mut self) {
        // A frame is also a point where the work budget is full again: a
        // document that is not the current one of a task (a script draws
        // into the canvas of another document) does not stay out of work.
        self.canvases.begin_task();
        if !self.canvases.memory.take_changed() && !self.canvases.detached_changed {
            return;
        }
        let mut detached_changed = false;
        for (&node, canvas) in &self.canvases.by_node {
            let Ok(mut canvas) = canvas.try_borrow_mut() else {
                detached_changed = true;
                continue;
            };
            if !self.dom.is_connected(node) {
                detached_changed |= canvas.changed();
                continue;
            }
            if canvas.take_changed() {
                self.images.set_canvas(node, canvas.snapshot());
            }
        }
        self.canvases.detached_changed = detached_changed;
    }

    /// A task starts in this document (see [`Canvases::begin_task`]).
    pub(crate) fn begin_canvas_task(&self) {
        self.canvases.begin_task();
    }

    /// The bytes of the document's canvas bitmaps (tests).
    pub(crate) fn canvas_bytes(&self) -> u64 {
        self.canvases.bytes()
    }
}
