//! The commands of scripts on `MediaSource` and `SourceBuffer` objects (M15
//! step 3a, ADR 0048 section 4): the checks of the specification and the
//! change of the records; what runs later is in `tasks.rs`.

use std::sync::Arc;

use swb_media::mse::{self, AppendMode, ByteLease, SourceBufferCore};
use swb_web::{
    EndOfStreamKind, MseError, MseId, MseTarget, SourceBufferCommand, SourceCommand, SourceState,
};

use super::{
    BufferRecord, EndError, Lease, MAX_BUFFERS, MAX_BUFFERS_PER_DOCUMENT, MseOp, SourceRecord,
    busy, in_segment, not_found, not_open, removed, us_saturating,
};
use crate::media::select::Cx;
use crate::media::{Entry, HAVE_NOTHING, Media};

impl Media {
    // ----- MediaSource commands -----

    /// A command of a script on the source `id`.
    pub(crate) fn mse_source_command(
        &mut self,
        cx: &Cx<'_>,
        id: MseId,
        command: SourceCommand,
    ) -> Result<Option<MseId>, MseError> {
        match command {
            SourceCommand::AddSourceBuffer(type_) => {
                self.add_source_buffer(cx, id, &type_).map(Some)
            }
            SourceCommand::RemoveSourceBuffer(buffer) => {
                self.remove_source_buffer(id, buffer).map(|()| None)
            }
            SourceCommand::EndOfStream(kind) => self.end_of_stream_call(id, kind).map(|()| None),
            SourceCommand::SetDuration(seconds) => self.set_duration(id, seconds).map(|()| None),
            SourceCommand::SetLiveSeekableRange(start, end) => {
                let source = self.open_source(id)?;
                if start < 0.0 || start > end {
                    return Err(MseError::Type(
                        "The start provided is outside the range [0, end].".to_owned(),
                    ));
                }
                source.live_range = Some((start, end));
                Ok(None)
            }
            SourceCommand::ClearLiveSeekableRange => {
                self.open_source(id)?.live_range = None;
                Ok(None)
            }
        }
    }

    /// The source `id` if it is open.
    fn open_source(&mut self, id: MseId) -> Result<&mut SourceRecord, MseError> {
        self.sources
            .sources
            .get_mut(&id)
            .filter(|s| s.state == SourceState::Open)
            .ok_or_else(not_open)
    }

    /// `addSourceBuffer(type)`.
    fn add_source_buffer(
        &mut self,
        cx: &Cx<'_>,
        id: MseId,
        type_: &str,
    ) -> Result<MseId, MseError> {
        let kinds = mse::parse_type(type_)
            .filter(|_| mse::is_type_supported(type_))
            .map(|t| t.kinds)
            .ok_or_else(|| {
                MseError::NotSupported(format!("The type provided ('{type_}') is unsupported."))
            })?;
        let count = self.sources.sources.get(&id).map_or(0, |s| s.buffers.len());
        if count >= MAX_BUFFERS {
            return Err(MseError::QuotaExceeded(
                "This MediaSource has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.".to_owned(),
            ));
        }
        if self.sources.live_buffers >= MAX_BUFFERS_PER_DOCUMENT {
            return Err(MseError::QuotaExceeded(
                "This document has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.".to_owned(),
            ));
        }
        self.open_source(id)?;
        let buffer = self.sources.new_id();
        let lease: Arc<dyn ByteLease> =
            Arc::new(Lease(swb_net::MediaLease::new(cx.loader.media_budget())));
        self.sources.buffers.insert(
            buffer,
            BufferRecord {
                source: id,
                removed: false,
                updating: false,
                removing: false,
                serial: 0,
                core: SourceBufferCore::new(kinds, lease),
                window: (0.0, f64::INFINITY),
                has_init: false,
                track_kinds: (false, false),
            },
        );
        self.sources.live_buffers += 1;
        if let Some(source) = self.sources.sources.get_mut(&id) {
            source.buffers.push(buffer);
        }
        self.mse_event(id, MseTarget::Buffers(id), "addsourcebuffer");
        Ok(buffer)
    }

    /// `removeSourceBuffer(buffer)`.
    fn remove_source_buffer(&mut self, id: MseId, buffer: MseId) -> Result<(), MseError> {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return Err(not_found());
        };
        let Some(index) = source.buffers.iter().position(|&b| b == buffer) else {
            return Err(not_found());
        };
        source.buffers.remove(index);
        let was_active = source.active.contains(&buffer);
        source.active.retain(|&b| b != buffer);
        let updating = self
            .sources
            .buffers
            .get(&buffer)
            .is_some_and(|b| b.updating);
        self.drop_buffer(buffer);
        if updating {
            self.mse_event(id, MseTarget::Buffer(buffer), "abort");
            self.mse_event(id, MseTarget::Buffer(buffer), "updateend");
        }
        if was_active {
            self.mse_event(id, MseTarget::ActiveBuffers(id), "removesourcebuffer");
        }
        self.mse_event(id, MseTarget::Buffers(id), "removesourcebuffer");
        Ok(())
    }

    /// True if a buffer of the source `id` updates.
    fn any_updating(&self, id: MseId) -> bool {
        self.sources.sources.get(&id).is_some_and(|s| {
            s.buffers
                .iter()
                .any(|b| self.sources.buffers.get(b).is_some_and(|b| b.updating))
        })
    }

    /// `endOfStream(error)`.
    fn end_of_stream_call(
        &mut self,
        id: MseId,
        kind: Option<EndOfStreamKind>,
    ) -> Result<(), MseError> {
        self.open_source(id)?;
        if self.any_updating(id) {
            return Err(MseError::InvalidState(
                "The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.".to_owned(),
            ));
        }
        self.end_of_stream(id, kind.map(EndError::Called));
        Ok(())
    }

    /// `duration = seconds`.
    fn set_duration(&mut self, id: MseId, seconds: f64) -> Result<(), MseError> {
        if seconds.is_nan() || seconds < 0.0 {
            return Err(MseError::Type(format!(
                "The value provided ({seconds}) is negative or NaN."
            )));
        }
        self.open_source(id)?;
        if self.any_updating(id) {
            return Err(MseError::InvalidState(
                "The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.".to_owned(),
            ));
        }
        let highest = self.highest_pts(id);
        if highest.is_some_and(|h| seconds < mse::us_to_seconds(h)) {
            return Err(MseError::InvalidState(
                "Setting duration below highest presentation timestamp of any buffered coded frames is disallowed. Instead, first do asynchronous remove(newDuration, oldDuration) on all sourceBuffers, where newDuration < oldDuration.".to_owned(),
            ));
        }
        self.duration_change(id, seconds);
        Ok(())
    }

    /// The highest presentation time of a buffered frame of the source.
    fn highest_pts(&self, id: MseId) -> Option<i64> {
        let source = self.sources.sources.get(&id)?;
        source
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .filter_map(|b| {
                let store = b
                    .core
                    .store()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store
                    .tracks()
                    .filter_map(mse::TrackBuffer::highest_pts)
                    .max()
            })
            .max()
    }

    /// MSE "end of stream": the source ends (`sourceended`); without an
    /// error the duration becomes the highest buffered end; with one the
    /// element fails in a later task ([`MseOp::Fail`]: Chromium's
    /// `video.error` is still null in the listeners of the `updateend` of
    /// a failed append, measured in `append-busy-and-abort`).
    pub(super) fn end_of_stream(&mut self, id: MseId, error: Option<EndError>) {
        let Some(source) = self.sources.sources.get_mut(&id) else {
            return;
        };
        source.state = SourceState::Ended;
        let node = source.element;
        self.mse_event(id, MseTarget::Source(id), "sourceended");
        self.mse_feed_ended(id, true);
        let ready = node
            .and_then(|n| self.elements.get(&n))
            .map_or(HAVE_NOTHING, |e| e.ready_state);
        let failure = match error {
            None => {
                match self.highest_end(id) {
                    Some(highest) => self.duration_change(id, mse::us_to_seconds(highest)),
                    // Without frames the duration stays, and Chromium fires
                    // `durationchange` anyway (measured: `initOnly` and
                    // `empty` of `end-of-stream`).
                    None => {
                        if let Some(node) = node {
                            self.queue(node, "durationchange");
                        }
                    }
                }
                // No initialization segment: the element fails as an
                // unsupported source (measured, `end-of-stream`).
                let any_init = self.sources.sources.get(&id).is_some_and(|s| {
                    s.buffers
                        .iter()
                        .any(|b| self.sources.buffers.get(b).is_some_and(|b| b.has_init))
                });
                (ready == HAVE_NOTHING && !any_init)
                    .then(|| (4, crate::media::backend::FORMAT_ERROR.to_owned()))
            }
            Some(EndError::Called(EndOfStreamKind::Network)) => Some((
                2,
                "PipelineStatus::CHUNK_DEMUXER_ERROR_EOS_STATUS_NETWORK_ERROR".to_owned(),
            )),
            Some(EndError::Called(EndOfStreamKind::Decode)) => Some((
                3,
                "PipelineStatus::CHUNK_DEMUXER_ERROR_EOS_STATUS_DECODE_ERROR".to_owned(),
            )),
            Some(EndError::Append(message)) => Some((3, message)),
        };
        if let Some(failure) = failure
            && let Some(source) = self.sources.sources.get_mut(&id)
        {
            source.failure = Some(failure);
            self.events
                .push_back(Entry::Mse(MseOp::Fail { source: id }));
        }
    }

    /// The highest end of the buffered ranges of the source's buffers.
    fn highest_end(&self, id: MseId) -> Option<i64> {
        let source = self.sources.sources.get(&id)?;
        source
            .buffers
            .iter()
            .filter_map(|b| self.sources.buffers.get(b))
            .filter_map(|b| b.core.highest_end())
            .max()
    }

    // ----- SourceBuffer commands -----

    /// A command of a script on the buffer `id`.
    pub(crate) fn mse_buffer_command(
        &mut self,
        id: MseId,
        command: SourceBufferCommand,
    ) -> Result<(), MseError> {
        let source = {
            let buffer = self.sources.buffers.get(&id).ok_or_else(removed)?;
            if buffer.removed {
                return Err(removed());
            }
            buffer.source
        };
        match command {
            SourceBufferCommand::Append(bytes) => self.append_buffer(id, source, bytes),
            SourceBufferCommand::Abort => self.abort(id, source),
            SourceBufferCommand::Remove(start, end) => self.remove(id, source, start, end),
            SourceBufferCommand::SetSequence(sequence) => {
                self.check_idle(id)?;
                self.reopen(source);
                let mode = if sequence {
                    AppendMode::Sequence
                } else {
                    AppendMode::Segments
                };
                if !self.buffer_mut(id)?.core.set_mode(mode) {
                    return Err(in_segment());
                }
                Ok(())
            }
            SourceBufferCommand::SetTimestampOffset(seconds) => {
                self.check_idle(id)?;
                self.reopen(source);
                let limit = mse::limits::MAX_TIME_US as f64 * 2.0;
                let us = mse::seconds_to_us(seconds.clamp(-limit / 1e6, limit / 1e6))
                    .unwrap_or_default();
                if !self.buffer_mut(id)?.core.set_timestamp_offset(us) {
                    return Err(in_segment());
                }
                Ok(())
            }
            SourceBufferCommand::SetWindowStart(seconds) => {
                self.check_idle(id)?;
                let buffer = self.buffer_mut(id)?;
                if seconds < 0.0 || seconds >= buffer.window.1 {
                    return Err(MseError::Type(format!(
                        "The value provided ({seconds}) is outside the range [0, {}).",
                        buffer.window.1
                    )));
                }
                buffer.window.0 = seconds;
                let end = buffer.core.append_window().1;
                buffer.core.set_append_window(us_saturating(seconds), end);
                Ok(())
            }
            SourceBufferCommand::SetWindowEnd(seconds) => {
                self.check_idle(id)?;
                let buffer = self.buffer_mut(id)?;
                if seconds.is_nan() || seconds <= buffer.window.0 {
                    return Err(MseError::Type(format!(
                        "The value provided ({seconds}) is less than or equal to appendWindowStart."
                    )));
                }
                buffer.window.1 = seconds;
                let start = buffer.core.append_window().0;
                let end = if seconds.is_infinite() {
                    None
                } else {
                    mse::seconds_to_us(seconds)
                };
                buffer.core.set_append_window(start, end);
                Ok(())
            }
            SourceBufferCommand::ChangeType(type_) => {
                self.check_idle(id)?;
                let kinds = mse::parse_type(&type_)
                    .filter(|_| mse::is_type_supported(&type_))
                    .map(|t| t.kinds)
                    .ok_or_else(|| {
                        MseError::NotSupported(format!(
                            "Changing to the type provided ('{type_}') is not supported."
                        ))
                    })?;
                self.reopen(source);
                self.buffer_mut(id)?.core.change_type(kinds);
                Ok(())
            }
        }
    }

    fn buffer_mut(&mut self, id: MseId) -> Result<&mut BufferRecord, MseError> {
        self.sources.buffers.get_mut(&id).ok_or_else(removed)
    }

    /// `InvalidStateError` while the buffer updates.
    fn check_idle(&self, id: MseId) -> Result<(), MseError> {
        if self.sources.buffers.get(&id).is_some_and(|b| b.updating) {
            return Err(busy());
        }
        Ok(())
    }

    /// `appendBuffer(data)`: MSE "prepare append" (with the eviction and
    /// the quota), then `updatestart` and the append marker.
    fn append_buffer(&mut self, id: MseId, source: MseId, bytes: Vec<u8>) -> Result<(), MseError> {
        self.check_idle(id)?;
        let node = self.element_of(source);
        if node
            .and_then(|n| self.elements.get(&n))
            .is_some_and(|e| e.error.is_some())
        {
            return Err(MseError::InvalidState(
                "The HTMLMediaElement.error attribute is not null.".to_owned(),
            ));
        }
        if self
            .sources
            .sources
            .get(&source)
            .is_none_or(|s| s.state == SourceState::Closed)
        {
            return Err(removed());
        }
        self.reopen(source);
        let now_ms = self.now_ms();
        let current_us = node
            .and_then(|n| self.elements.get(&n))
            .map_or(0, |e| crate::media::playback::to_us(e.position(now_ms)));
        let buffer = self.buffer_mut(id)?;
        if buffer.core.prepare_append(bytes.len(), current_us).is_err() {
            return Err(MseError::QuotaExceeded(
                "The SourceBuffer is full, and cannot free space to append additional buffers."
                    .to_owned(),
            ));
        }
        buffer.core.begin_append(bytes);
        buffer.updating = true;
        buffer.serial += 1;
        let serial = buffer.serial;
        self.mse_event(source, MseTarget::Buffer(id), "updatestart");
        self.events
            .push_back(Entry::Mse(MseOp::Append { buffer: id, serial }));
        Ok(())
    }

    /// `abort()`.
    fn abort(&mut self, id: MseId, source: MseId) -> Result<(), MseError> {
        if self
            .sources
            .sources
            .get(&source)
            .is_none_or(|s| s.state != SourceState::Open)
        {
            return Err(not_open());
        }
        let buffer = self.buffer_mut(id)?;
        if buffer.removing {
            return Err(MseError::InvalidState(
                "Aborting asynchronous remove() operation is disallowed.".to_owned(),
            ));
        }
        let updating = std::mem::take(&mut buffer.updating);
        buffer.serial += 1;
        buffer.core.reset_parser();
        buffer.window = (0.0, f64::INFINITY);
        buffer.core.set_append_window(0, None);
        if updating {
            self.mse_event(source, MseTarget::Buffer(id), "abort");
            self.mse_event(source, MseTarget::Buffer(id), "updateend");
        }
        Ok(())
    }

    /// `remove(start, end)`: the checks, then `updatestart` and the
    /// removal marker.
    fn remove(&mut self, id: MseId, source: MseId, start: f64, end: f64) -> Result<(), MseError> {
        self.check_idle(id)?;
        let duration = self
            .sources
            .sources
            .get(&source)
            .map_or(f64::NAN, |s| s.duration);
        if duration.is_nan() {
            return Err(MseError::Type(
                "The MediaSource's duration is NaN.".to_owned(),
            ));
        }
        if start < 0.0 || start > duration {
            return Err(MseError::Type(format!(
                "The start provided ({start}) is outside the range (0, {duration})."
            )));
        }
        if end.is_nan() || end <= start {
            return Err(MseError::Type(format!(
                "The end value provided ({end}) must be greater than the start value provided ({start})."
            )));
        }
        self.reopen(source);
        let buffer = self.buffer_mut(id)?;
        buffer.updating = true;
        buffer.removing = true;
        buffer.serial += 1;
        let serial = buffer.serial;
        let start = us_saturating(start);
        let end = if end.is_infinite() {
            i64::MAX
        } else {
            mse::seconds_to_us(end).unwrap_or(i64::MAX)
        };
        self.mse_event(source, MseTarget::Buffer(id), "updatestart");
        self.events.push_back(Entry::Mse(MseOp::Remove {
            buffer: id,
            serial,
            start,
            end,
        }));
        Ok(())
    }
}
