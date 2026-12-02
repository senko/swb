//! The media clock's side of the cues of text tracks (M15 step 4b, ADR
//! 0048 section 9 and its implementation notes for step 4b; HTML "time
//! marches on",
//! <https://html.spec.whatwg.org/multipage/media.html#time-marches-on>).
//!
//! The cue records and the algorithm are in the bindings
//! (`swb-web`'s `text_tracks.rs` and `cue_timeline.rs`): they hold the cue
//! objects and fire the events. This module has what only the media clock
//! knows. The bindings tell it for each media element whether a text track
//! is enabled and the next *boundary*: the media time (whole microseconds)
//! that the playback position must pass for the active cues to change. The
//! engine then
//!
//! - makes the boundary one of the media due times ([`Media::next_due`]): the
//!   page wakes at the page time at which the position passes it (the clock
//!   runs at rate 1), so the events come within a millisecond of the
//!   boundary in virtual time, and within [`CUE_MIN_GAP_US`] of it in real
//!   time (Chromium: within 50 ms, not at the 4 Hz of `timeupdate`);
//! - queues a [`MediaTask::Cues`] when the position has passed it (one unit
//!   of the step, [`Media::step_cues`]) and when a seek ends or a load
//!   starts, which change the position at once;
//! - answers the bindings' reads of the position ([`Media::cue_clock`]).
//!
//! The bindings answer a task with the next boundary
//! ([`Media::set_cues`]), which lets the engine queue the next task. The
//! engine keeps one small record for each media element with tracks, not for
//! each cue: the cost of a boundary is the bindings' (`cue_timeline.rs`).

use swb_dom::NodeId;
use swb_web::{CueCause, CueClock, MediaTask};

use super::backend::Fetch;
use super::{Element, Media};

/// In real time the engine wakes for cue boundaries at most this often (in
/// microseconds of page time; 60 times a second): a track of 100,000 cues
/// of 1 ms must not wake the GUI 1,000 times a second. Boundaries that come
/// between two wakes are handled together by the next update, which treats
/// the cues that began and ended in between as "missed" cues (HTML "time
/// marches on" step 6). Virtual time wakes at every boundary: its results
/// do not depend on the speed of the machine.
pub(crate) const CUE_MIN_GAP_US: i64 = 16_000;

/// What the bindings told the engine about the cues of a media element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CueWatch {
    /// A text track of the element is enabled: a seek or a load queues a
    /// task for the bindings.
    pub(crate) watching: bool,
    /// The media time (microseconds) that the position must pass for the
    /// next change of the active cues.
    pub(crate) boundary: Option<i64>,
    /// A task is queued and the bindings have not answered it yet.
    pub(crate) queued: bool,
    /// The page time (microseconds) at which the last task was queued.
    pub(crate) last_task_us: i64,
}

impl Element {
    /// Whether the media time moves with the page clock: playing, with a
    /// running clock (or the element counts its own time after a late
    /// failure).
    fn clock_moves(&self) -> bool {
        if self.paused || self.seeking || self.ended {
            return false;
        }
        self.emulation.is_some() || self.fetch.as_ref().is_some_and(Fetch::clock_running)
    }

    /// The playback position in whole microseconds at page time `now_ms`.
    fn position_us(&self, now_ms: f64) -> i64 {
        super::playback::to_us(self.position(now_ms))
    }
}

impl Media {
    /// What the bindings read of the clock of `node` (`media_cue_clock`).
    pub(crate) fn cue_clock(&self, node: NodeId) -> CueClock {
        self.elements
            .get(&node)
            .map_or_else(CueClock::default, |e| CueClock {
                position_us: e.position_us(self.now_ms()),
                seeking: e.seeking,
                started: e.cues_started,
            })
    }

    /// The bindings' answer (`media_set_cues`): replaces what the engine
    /// knows and lets it queue the next task.
    pub(crate) fn set_cues(&mut self, node: NodeId, watching: bool, boundary: Option<i64>) {
        if !watching && boundary.is_none() {
            self.cue_watch.remove(&node);
            return;
        }
        let watch = self.cue_watch.entry(node).or_default();
        watch.watching = watching;
        watch.boundary = boundary;
        watch.queued = false;
    }

    /// A seek ended, playback started or a load started: the position was
    /// set, so the active cues are brought up to date (a task for the
    /// bindings; [`CueCause`]).
    pub(super) fn queue_cues(&mut self, node: NodeId, cause: CueCause) {
        let now_us = self.now_us;
        let Some(watch) = self.cue_watch.get_mut(&node) else {
            return;
        };
        if !watch.watching {
            return;
        }
        watch.queued = true;
        watch.last_task_us = now_us;
        self.push_task(node, node, MediaTask::Cues(cause));
    }

    /// The unit of the step for the cues of `node`: the position passed the
    /// boundary, so the bindings bring the active cues up to date. True if
    /// it queued the task.
    pub(super) fn step_cues(&mut self, node: NodeId) -> bool {
        let now_us = self.now_us;
        let Some(watch) = self.cue_watch.get(&node) else {
            return false;
        };
        let (Some(boundary), false) = (watch.boundary, watch.queued) else {
            return false;
        };
        let passed = self
            .elements
            .get(&node)
            .is_some_and(|e| e.clock_moves() && e.position_us(self.now_ms()) > boundary);
        if !passed {
            return false;
        }
        if let Some(watch) = self.cue_watch.get_mut(&node) {
            watch.queued = true;
            watch.last_task_us = now_us;
        }
        self.push_task(node, node, MediaTask::Cues(CueCause::Boundary));
        true
    }

    /// The page time (ms) of the next cue boundary of any element: the page
    /// time at which the position passes it, while the clock runs. With
    /// `coarse` (real time) not sooner than [`CUE_MIN_GAP_US`] after the
    /// last task of the element.
    pub(super) fn cue_due(&self, coarse: bool, now_us: i64) -> Option<f64> {
        self.cue_watch
            .iter()
            .filter_map(|(node, watch)| {
                let boundary = watch.boundary.filter(|_| !watch.queued)?;
                let element = self.elements.get(node)?;
                if !element.clock_moves() {
                    return None;
                }
                let position = element.position_us(now_us as f64 / 1000.0);
                // Whole microseconds: the position passes the boundary one
                // microsecond after it. The media time moves at rate 1: the
                // clock runs at 1 whatever `playbackRate` says (M14 backlog).
                // When other rates play, divide the distance by the rate, or
                // a rate below 1 wakes the page many times per boundary
                // (`step_cues` stays the guard: an early wake queues nothing).
                let mut due = now_us
                    .saturating_add(boundary.saturating_add(1).saturating_sub(position).max(0));
                if coarse {
                    due = due.max(watch.last_task_us.saturating_add(CUE_MIN_GAP_US));
                }
                Some(due as f64 / 1000.0)
            })
            .reduce(f64::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record of an element is made and dropped by the bindings' calls.
    #[test]
    fn set_cues_keeps_a_record_only_while_it_has_something() {
        let mut media = Media::new(super::super::MediaContext::new());
        let node = NodeId::DOCUMENT;
        media.set_cues(node, true, Some(500_000));
        assert_eq!(
            media.cue_watch.get(&node).map(|w| (w.watching, w.boundary)),
            Some((true, Some(500_000)))
        );
        media.set_cues(node, false, None);
        assert!(media.cue_watch.is_empty());
        // No element: no clock, no due time, no task.
        media.set_cues(node, true, Some(1));
        assert_eq!(media.cue_clock(node), CueClock::default());
        assert_eq!(media.cue_due(false, 0), None);
        assert!(!media.step_cues(node));
    }

    /// A jump (a seek, a load) queues a task only while a track is
    /// enabled, and the answer of the bindings lets the engine queue the
    /// next one.
    #[test]
    fn a_jump_queues_one_task_for_a_watched_element() {
        let mut media = Media::new(super::super::MediaContext::new());
        let node = NodeId::DOCUMENT;
        media.queue_cues(node, CueCause::Jump);
        assert_eq!(media.event_count(), 0);
        media.set_cues(node, true, None);
        media.queue_cues(node, CueCause::Jump);
        assert_eq!(media.event_count(), 1);
        assert!(media.cue_watch[&node].queued);
        media.set_cues(node, true, Some(7));
        assert!(!media.cue_watch[&node].queued);
    }
}
