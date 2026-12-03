//! The media element's side of Media Source Extensions: attaching a source
//! to an element and detaching it (MSE "attaching to a media element",
//! "detaching from a media element"), the element's metadata and natural
//! size, the packet feed that plays the track buffers (M15 steps 3b1 and
//! 3b2, ADR 0048 section 6), and what the element reports of its source
//! (`duration`, `buffered`, `seekable`).

use swb_dom::NodeId;
use swb_media::mse::{self, TrackKind};
use swb_web::{MediaInfo, MseId, MseTarget, SourceState};

use super::{Attach, SourceRecord, ranges_to_seconds};
use crate::media::select::Cx;
use crate::media::{Element, Entry, HAVE_METADATA, HAVE_NOTHING, Media, Phase};

impl Media {
    // ----- Attaching and detaching -----

    /// The resource selection chose `url` for `node`: a `MediaSource`'s
    /// URL attaches the source (MSE "attaching to a media element"):
    /// `sourceopen` comes after `loadstart`.
    pub(in crate::media) fn mse_attach(&mut self, node: NodeId, url: &str) -> Attach {
        let Some(id) = self.sources.by_url(url) else {
            return Attach::NotSource;
        };
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return Attach::Failed;
        };
        if source.state != SourceState::Closed || source.was_attached {
            return Attach::Failed;
        }
        source.state = SourceState::Open;
        source.element = Some(node);
        source.owner = Some(node);
        source.was_attached = true;
        if let Some(element) = self.elements.get_mut(&node) {
            element.source = Some(id);
            element.phase = Phase::Source;
        }
        self.mse_event(id, MseTarget::Source(id), "sourceopen");
        Attach::Attached
    }

    /// MSE "detaching from a media element" (the element's load algorithm,
    /// or a failure at `HAVE_NOTHING`): the source closes, its buffers go
    /// (`removesourcebuffer` at each list that had some), `sourceclose`.
    pub(in crate::media) fn mse_detach(&mut self, node: NodeId, id: MseId) {
        if let Some(element) = self.elements.get_mut(&node) {
            element.source = None;
            // The pipeline of the packet feed closes.
            element.fetch = None;
            element.mse_progress_held = false;
        }
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        source.state = SourceState::Closed;
        source.duration = f64::NAN;
        source.element = None;
        source.owner = Some(node);
        let active = std::mem::take(&mut source.active);
        let buffers = std::mem::take(&mut source.buffers);
        for buffer in &buffers {
            self.drop_buffer(*buffer);
        }
        if !active.is_empty() {
            self.mse_event(id, MseTarget::ActiveBuffers(id), "removesourcebuffer");
        }
        if !buffers.is_empty() {
            self.mse_event(id, MseTarget::Buffers(id), "removesourcebuffer");
        }
        self.mse_event(id, MseTarget::Source(id), "sourceclose");
    }

    /// The `MediaSource` attached to `node`, if any.
    pub(in crate::media) fn mse_of(&self, node: NodeId) -> Option<MseId> {
        self.elements.get(&node).and_then(|e| e.source)
    }

    /// The pipeline of `node`'s `MediaSource` failed before it decoded
    /// anything (a decoder that its configuration does not open): the
    /// element fails with the failure's code (ADR 0048 section 6).
    pub(in crate::media) fn mse_pipeline_failed(
        &mut self,
        node: NodeId,
        failure: &crate::media::backend::Failure,
    ) {
        let Some(id) = self.mse_of(node) else {
            return;
        };
        if let Some(element) = self.elements.get_mut(&node) {
            element.fetch = None;
        }
        log::warn!("a media source's pipeline failed: {}", failure.message);
        let code = if failure.code == 4 { 3 } else { failure.code };
        self.mse_fail(node, id, code, &failure.message);
    }

    /// The packet feed of `node`'s `MediaSource` starts (M15 step 3b1, ADR
    /// 0048 section 6): a pipeline over the track buffers of the active
    /// buffers (the first with a video track and the first with an audio
    /// track, in `sourceBuffers` order), with the element's volume and
    /// painted state. The element's metadata comes from the initialization
    /// segments (`mse_metadata`).
    fn mse_start_feed(&mut self, cx: &Cx<'_>, node: NodeId, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let (mut video, mut audio) = (None, None);
        for b in record
            .active
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
        {
            if b.track_kinds.0 && video.is_none() {
                video = Some(b.core.feed_handle());
            }
            if b.track_kinds.1 && audio.is_none() {
                audio = Some(b.core.feed_handle());
            }
        }
        let duration = record.duration;
        let ended = record.state == SourceState::Ended;
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        let Some(mut fetch) = crate::media::Fetch::start_feed(
            &self.ctx,
            cx.loader,
            (video, audio),
            element.video,
            duration,
        ) else {
            return;
        };
        fetch.set_gain(if element.muted {
            0.0
        } else {
            element.volume as f32
        });
        if !element.painted {
            fetch.set_painted(false);
        }
        if ended {
            fetch.set_feed_ended(true);
        }
        element.fetch = Some(fetch);
    }

    /// The source's duration changed: the element's timeline and its
    /// pipeline follow.
    pub(super) fn mse_duration_changed(&mut self, node: NodeId, seconds: f64) {
        if let Some(element) = self.elements.get_mut(&node) {
            if let Some(meta) = &mut element.meta {
                meta.duration = seconds;
            }
            if let Some(fetch) = &mut element.fetch {
                fetch.set_duration(seconds);
            }
        }
    }

    /// `endOfStream()` (or a reopen): the pipeline drains at the end of the
    /// data, or not.
    pub(super) fn mse_feed_ended(&mut self, source: MseId, ended: bool) {
        let Some(node) = self.element_of(source) else {
            return;
        };
        if let Some(fetch) = self.elements.get_mut(&node).and_then(|e| e.fetch.as_mut()) {
            fetch.set_feed_ended(ended);
        }
    }

    /// The element's metadata (HTML "once enough of the media data has been
    /// fetched to determine the duration"): the duration (the
    /// initialization segment's, or +Infinity, when the page set none),
    /// `readyState` 1, the natural size; `durationchange`, `resize` (a video
    /// with a size) and `loadedmetadata`.
    pub(super) fn mse_metadata(&mut self, cx: &Cx<'_>, source: MseId) {
        let Some(record) = self.sources.sources.get(&source) else {
            return;
        };
        let Some(node) = record.element else {
            return;
        };
        let mut init_duration = None;
        let mut size = None;
        let mut has_audio = false;
        for b in record
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
        {
            if let Some(init) = b.core.init() {
                init_duration = init_duration.or(init.duration_us);
                has_audio |= init.track(TrackKind::Audio).is_some();
                if size.is_none() {
                    size = init
                        .track(TrackKind::Video)
                        .and_then(mse::TrackConfig::natural_size);
                }
            }
        }
        if record.duration.is_nan() {
            let duration = init_duration.map_or(f64::INFINITY, mse::us_to_seconds);
            if let Some(record) = self.sources.sources.get_mut(&source) {
                record.duration = duration;
            }
        }
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        element.mse_metadata_queued = false;
        if element.ready_state != HAVE_NOTHING || element.source != Some(source) {
            return;
        }
        element.ready_state = HAVE_METADATA;
        let size = size.filter(|_| element.video);
        element.mse_size = size;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map_or(f64::NAN, |s| s.duration);
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        // The element's timeline (the playback API reads it): from 0, the
        // source's duration, seekable.
        element.meta = Some(crate::media::backend::Meta {
            duration,
            start: 0.0,
            size,
            seekable: true,
            has_audio,
        });
        let start = element.default_start.take().filter(|&t| t > 0.0);
        self.touched.insert(node);
        self.queue(node, "durationchange");
        if size.is_some() {
            self.queue(node, "resize");
        }
        self.queue(node, "loadedmetadata");
        self.mse_start_feed(cx, node, source);
        if let Some(start) = start {
            self.do_seek(node, start);
        }
    }

    /// A frame of the natural size `size` became current (M15 step 3b2, ADR
    /// 0048 section 6): when it differs from the element's natural size,
    /// `videoWidth` and `videoHeight` take it and `resize` fires (Chromium
    /// changes them at the first frame of a new size, not at the append:
    /// rows `resize-on-new-init` and `resize-with-change-type`). Only a
    /// video with a `MediaSource` and its metadata; the first size came from
    /// the initialization segment.
    pub(in crate::media) fn mse_resize(&mut self, node: NodeId, size: (u32, u32)) {
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        if !element.video
            || element.source.is_none()
            || element.ready_state < HAVE_METADATA
            || element.mse_size == Some(size)
            || size.0 == 0
            || size.1 == 0
        {
            return;
        }
        element.mse_size = Some(size);
        if let Some(meta) = &mut element.meta {
            meta.size = Some(size);
        }
        self.touched.insert(node);
        self.queue(node, "resize");
    }

    // ----- What the element shows -----

    /// The element's `buffered` (MSE `HTMLMediaElement.buffered`): the
    /// intersection of the active buffers' ranges, with the ended
    /// extension.
    pub(crate) fn mse_element_buffered(&self, id: MseId) -> Vec<(f64, f64)> {
        let Some(record) = self.sources.sources.get(&id) else {
            return Vec::new();
        };
        let ended = record.state == SourceState::Ended;
        let lists: Vec<Vec<(i64, i64)>> = record
            .active
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .map(|b| b.core.buffered(false))
            .collect();
        let refs: Vec<&[(i64, i64)]> = lists.iter().map(Vec::as_slice).collect();
        ranges_to_seconds(&mse::intersect_tracks(&refs, ended))
    }

    /// Fills the members of `info` that the attached source `id` decides.
    pub(in crate::media) fn mse_fill_info(
        &self,
        id: MseId,
        element: &Element,
        info: &mut MediaInfo,
    ) {
        let Some(record) = self.sources.sources.get(&id) else {
            return;
        };
        let metadata = element.ready_state >= HAVE_METADATA;
        // The source's duration also before the metadata: Chromium's
        // `video.duration` is 36 right after `ms.duration = 36` at
        // `HAVE_NOTHING` (measured, `mux-append-order`).
        info.duration = record.duration;
        info.buffered = self.mse_element_buffered(id);
        info.seekable = if metadata {
            mse_seekable(record, &info.buffered)
        } else {
            Vec::new()
        };
        let size = element.mse_size.filter(|_| metadata);
        info.video_width = size.map_or(0, |s| s.0);
        info.video_height = size.map_or(0, |s| s.1);
    }

    /// True if virtual time must wait for a marker of Media Source
    /// Extensions.
    pub(in crate::media) fn mse_pending(&self) -> bool {
        self.events.iter().any(|e| matches!(e, Entry::Mse(_)))
    }
}

/// MSE `HTMLMediaElement.seekable`: [0, duration] for a finite duration;
/// for +Infinity the live seekable range joined with `buffered`, else [0,
/// the highest buffered end], else nothing.
fn mse_seekable(record: &SourceRecord, buffered: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let duration = record.duration;
    if duration.is_nan() {
        return Vec::new();
    }
    if duration.is_finite() {
        return vec![(0.0, duration)];
    }
    match (record.live_range, buffered.first(), buffered.last()) {
        (Some((a, b)), Some(first), Some(last)) => vec![(a.min(first.0), b.max(last.1))],
        (Some(range), _, _) => vec![range],
        (None, _, Some(last)) => vec![(0.0, last.1)],
        (None, _, None) => Vec::new(),
    }
}
