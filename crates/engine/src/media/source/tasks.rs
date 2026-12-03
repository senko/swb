//! The tasks of Media Source Extensions: the markers of the queue of media
//! element tasks ([`MseOp`]) that run after the events before them. The
//! append and removal (MSE "buffer append", "range removal"), "initialization
//! segment received" for the source, the growth of the duration, `progress`,
//! and the failure of the element after an error.

use swb_dom::NodeId;
use swb_media::mse::{self, AppendStep, TrackKind};
use swb_web::{MseId, MseTarget};

use super::{BufferRecord, EndError, MseOp, PROGRESS_EVERY_US, append_error_message, frame_total};
use crate::media::select::Cx;
use crate::media::{
    Entry, HAVE_ENOUGH_DATA, HAVE_METADATA, HAVE_NOTHING, Media, NETWORK_IDLE, NETWORK_NO_SOURCE,
    Phase,
};

impl Media {
    /// Runs a marker of the queue.
    pub(in crate::media) fn mse_step(&mut self, cx: &Cx<'_>, op: MseOp) {
        match op {
            MseOp::Append { buffer, serial } => self.run_append(buffer, serial),
            MseOp::Remove {
                buffer,
                serial,
                start,
                end,
            } => self.run_remove(buffer, serial, start, end),
            MseOp::Metadata { source } => self.mse_metadata(cx, source),
            MseOp::Fail { source } => self.run_failure(source),
        }
    }

    /// The buffer `id` if it still waits for the operation `serial`.
    fn current(&mut self, id: MseId, serial: u64) -> Option<&mut BufferRecord> {
        self.sources
            .buffers
            .get_mut(&id)
            .filter(|b| !b.removed && b.updating && b.serial == serial)
    }

    /// MSE "buffer append": the segment parser loop over the bytes, at most
    /// [`mse::limits::FRAMES_PER_TASK`] frames and about
    /// [`mse::limits::TASK_WORK`] steps in this task.
    fn run_append(&mut self, id: MseId, serial: u64) {
        let Some(buffer) = self.current(id, serial) else {
            return;
        };
        let before = frame_total(&buffer.core);
        let started = std::time::Instant::now();
        let step = buffer.core.run(mse::limits::FRAMES_PER_TASK);
        let after = frame_total(&buffer.core);
        // The cost of the parser and of the coded frame processing in this
        // task, for the measurements of the player (docs/testing.md "The
        // videojs.org player"; the log target `task-time`).
        log::trace!(
            target: "task-time",
            "append of buffer {id:?}: {:.3} ms, {} frames",
            started.elapsed().as_secs_f64() * 1e3,
            after.saturating_sub(before)
        );
        let (source, window) = (buffer.source, buffer.window);
        let first = buffer.core.take_first_init();
        if let Some(first) = &first {
            buffer.has_init = true;
            buffer.track_kinds = (
                first.init.track(TrackKind::Video).is_some(),
                first.init.track(TrackKind::Audio).is_some(),
            );
        }
        if !matches!(step, AppendStep::More) {
            buffer.updating = false;
        }
        if first.is_some() {
            self.init_received(source);
        }
        match step {
            AppendStep::More => {
                self.events
                    .push_back(Entry::Mse(MseOp::Append { buffer: id, serial }));
            }
            AppendStep::Done => {
                self.mse_event(source, MseTarget::Buffer(id), "update");
                self.mse_event(source, MseTarget::Buffer(id), "updateend");
                // The duration grows at once; its `durationchange` comes
                // after `updateend` (Chromium's listeners of `updateend`
                // have not seen it, measured in `end-of-stream`).
                self.grow_duration(source);
                self.after_append(source, after != before);
            }
            AppendStep::Error(error) => {
                let message = append_error_message(&error, window);
                self.mse_event(source, MseTarget::Buffer(id), "error");
                self.mse_event(source, MseTarget::Buffer(id), "updateend");
                self.end_of_stream(source, Some(EndError::Append(message)));
            }
        }
    }

    /// The part of "initialization segment received" for the source: the
    /// active buffers (`addsourcebuffer` at `activeSourceBuffers` for a
    /// buffer that became active).
    fn init_received(&mut self, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let mut active = Vec::new();
        let (mut video, mut audio) = (false, false);
        for b in &record.buffers {
            let Some(buffer) = self.sources.buffers.get(b).filter(|b| b.has_init) else {
                continue;
            };
            let (v, a) = buffer.track_kinds;
            if (v && !video) || (a && !audio) {
                active.push(*b);
                video |= v;
                audio |= a;
            }
        }
        let added = active.iter().any(|b| !record.active.contains(b));
        if let Some(record) = self.sources.sources.get_mut(&source) {
            record.active = active;
        }
        if added {
            self.mse_event(source, MseTarget::ActiveBuffers(source), "addsourcebuffer");
        }
    }

    /// The duration grows to the group end of the buffers when the frames
    /// pass it (MSE "coded frame processing", the last step).
    fn grow_duration(&mut self, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        if !record.duration.is_finite() {
            return;
        }
        let end = record
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .map(|b| b.core.group_end())
            .max()
            .unwrap_or(0);
        let end = mse::us_to_seconds(end);
        if end > record.duration {
            self.duration_change(source, end);
        }
    }

    /// After an append: the metadata marker when every buffer has an
    /// initialization segment, and `progress` after new frames.
    fn after_append(&mut self, source: MseId, new_frames: bool) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let Some(node) = record.element else {
            return;
        };
        let all_init = !record.buffers.is_empty()
            && record
                .buffers
                .iter()
                .all(|b| self.sources.buffers.get(b).is_some_and(|b| b.has_init));
        let now = self.now_us;
        // `progress` when the element's buffered ranges grew: an append to
        // one buffer of two that adds nothing to their intersection fires
        // none (measured, `mux-append-order`: `progress` after the audio
        // segment, not after the video segment before it).
        let buffered = new_frames
            .then(|| self.mse_element_buffered(source))
            .filter(|b| !b.is_empty());
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        if all_init && element.ready_state == HAVE_NOTHING && !element.mse_metadata_queued {
            element.mse_metadata_queued = true;
            self.events
                .push_back(Entry::Mse(MseOp::Metadata { source }));
            return;
        }
        let Some(buffered) = buffered else {
            return;
        };
        if element.ready_state >= HAVE_METADATA
            && element.mse_buffered_seen != buffered
            && element
                .mse_progress_at
                .is_none_or(|t| now.saturating_sub(t) >= PROGRESS_EVERY_US)
        {
            element.mse_progress_at = Some(now);
            element.mse_buffered_seen = buffered;
            // While playback waits for data, the append may bring it: its
            // `progress` comes after `canplay` and `canplaythrough` (or when
            // the pipeline settles without the data).
            if element.ready_state < HAVE_ENOUGH_DATA && element.fetch.is_some() {
                element.mse_progress_held = true;
            } else {
                self.queue(node, "progress");
            }
        }
    }

    /// `remove()`'s task: MSE "range removal".
    fn run_remove(&mut self, id: MseId, serial: u64, start: i64, end: i64) {
        let Some(buffer) = self.current(id, serial) else {
            return;
        };
        let source = buffer.source;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map(|s| s.duration)
            .filter(|d| d.is_finite())
            .and_then(mse::seconds_to_us);
        let Some(buffer) = self.sources.buffers.get_mut(&id) else {
            return;
        };
        buffer.core.remove(start, end, duration);
        buffer.updating = false;
        buffer.removing = false;
        self.mse_event(source, MseTarget::Buffer(id), "update");
        self.mse_event(source, MseTarget::Buffer(id), "updateend");
    }

    /// The failure that [`Media::end_of_stream`] put off: code 4 while the
    /// element has nothing (the source detaches), else the code it was
    /// given.
    fn run_failure(&mut self, id: MseId) {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        let (Some((code, message)), Some(node)) = (source.failure.take(), source.element) else {
            return;
        };
        let ready = self
            .elements
            .get(&node)
            .map_or(HAVE_NOTHING, |e| e.ready_state);
        let code = if ready == HAVE_NOTHING { 4 } else { code };
        self.mse_fail(node, id, code, &message);
    }

    /// The element fails with `code`: at `HAVE_NOTHING` the source
    /// detaches (HTML "dedicated media source failure steps"); later the
    /// element keeps it, idle.
    pub(super) fn mse_fail(&mut self, node: NodeId, id: MseId, code: u16, message: &str) {
        let error = self.new_error(code, message);
        let now_ms = self.now_ms();
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        // Playback stops where it is: the pipeline closes, and `readyState`
        // stays (Chromium: 1 after `endOfStream("decode")` right after an
        // append, row `end-of-stream`).
        if element.fetch.is_some() {
            element.frozen = Some(element.position(now_ms));
            element.fetch = None;
            element.mse_progress_held = false;
        }
        element.error = Some(error);
        if code == 4 {
            element.network_state = NETWORK_NO_SOURCE;
            element.phase = Phase::Failed;
            self.queue(node, "error");
            self.mse_detach(node, id);
        } else {
            element.network_state = NETWORK_IDLE;
            self.queue(node, "error");
        }
    }
}
