//! The SMIL animations of a document's inline SVG in the pipeline (ADR
//! 0049): the drain of the DOM changes notes the `svg` and animation
//! elements, a refresh before each style computation and at each rendering
//! update brings the animated values to the current time (marking the
//! changed elements for the targeted restyle, and dropping the layout when
//! a geometry attribute changed), and the time control of `SVGSVGElement`
//! acts on the timelines.
//!
//! The time of a refresh is the page time of the document timeline (ADR
//! 0044 section 2): the frame time at a rendering update, the frame grid
//! time at or before now for a task's read, so that every read of one task
//! sees one time and virtual time is deterministic.

use swb_dom::NodeId;
use swb_web::SvgTimelineCommand;

use super::DocumentState;

impl DocumentState {
    /// Notes the `svg` and animation elements that a drain found inserted
    /// or changed (`nodes`), and whether SVG content went (`removed`).
    pub(super) fn note_smil_changes(&mut self, nodes: &[NodeId], removed: bool) {
        if nodes.is_empty() && !removed {
            return;
        }
        let smil = self.animations.get_mut().smil_mut();
        for &node in nodes {
            smil.note(&self.dom, node);
        }
        if removed {
            smil.note_removed();
        }
    }

    /// The page time (ms) of the document timeline: what a refresh and the
    /// time control use as now.
    fn smil_now(&self) -> f64 {
        self.animations
            .try_borrow()
            .map_or(0.0, |a| a.current_timeline_time() + a.origin())
    }

    /// Brings the SMIL values to the current time (see the module
    /// documentation); `frame` at a rendering update or for a paint, not
    /// for a script's read (`SmilDocument::refresh`). True if a value
    /// changed.
    pub(crate) fn refresh_smil(&mut self, frame: bool) -> bool {
        let now = self.smil_now();
        let styles = self.styles.as_ref();
        // Without styles yet, every `svg` counts as shown: the next refresh
        // knows better.
        let shown = |svg: NodeId| {
            styles.is_none_or(|s| {
                s.get(svg)
                    .is_some_and(|style| style.display != swb_style::Display::None)
            })
        };
        let Ok(mut animations) = self.animations.try_borrow_mut() else {
            return false;
        };
        let (marked, relayout) = animations.refresh_smil(&self.dom, now, &shown, frame);
        drop(animations);
        if relayout {
            self.invalidate_layout();
        }
        relayout || marked
    }

    /// The page time (ms) of the next rendering update that the SMIL
    /// animations need (see `SmilDocument::next_time`); `frames` for painted
    /// frames (the GUI).
    pub(crate) fn smil_time(&self, frames: bool) -> Option<f64> {
        self.animations.try_borrow().ok()?.smil().next_time(frames)
    }

    /// The time control of the `svg` element `svg` (SVG 2 §19.1,
    /// `pauseAnimations()` and the others): runs `command`, returns the
    /// current time and whether the timeline is paused.
    pub(crate) fn script_svg_timeline(
        &mut self,
        svg: NodeId,
        command: SvgTimelineCommand,
    ) -> (f32, bool) {
        let now = self.smil_now();
        let smil = self.animations.get_mut().smil_mut();
        match command {
            SvgTimelineCommand::Read => {}
            SvgTimelineCommand::Pause => smil.pause(svg, now),
            SvgTimelineCommand::Unpause => smil.unpause(svg, now),
            SvgTimelineCommand::Seek(seconds) => smil.set_current_time(svg, seconds, now),
        }
        (smil.current_time(svg, now), smil.paused(svg))
    }
}
