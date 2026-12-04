//! The demux thread's steps on the packet feed of a media source (ADR 0048
//! section 6): the packets, the end of a track, a track that has data again
//! after its end, a new configuration of a track (M15 step 3b2) and the wait
//! for the page.

use std::sync::Arc;

use super::{DemuxWorker, Flow, Pump, interrupted};
use crate::MediaError;
use crate::decode::{Input, VideoDecoder};
use crate::feed::FeedRead;
use crate::mse::{TrackConfig, TrackKind};
use crate::pipeline::progress::Counters;
use crate::pipeline::shared::{DemuxWait, VideoItem};

impl DemuxWorker {
    /// A new configuration of the feed's track `kind` (ADR 0048 section 6).
    /// Video: once the video thread has ended the last switch, a decoder of
    /// `config` (its threads for its size) goes into the packet queue; the
    /// video thread drains the old one and takes it. Audio: the
    /// configuration goes into the audio backlog, after the packets of the
    /// old one. A decoder that FFmpeg refuses fails the run (code 3, as at
    /// the open). Then the feed gives the frames of `config`.
    fn switch_config(
        &mut self,
        kind: TrackKind,
        config: Arc<TrackConfig>,
    ) -> Result<(), MediaError> {
        match kind {
            TrackKind::Video if self.video_stream.is_some() => {
                if let Flow::Interrupted = self.wait_video_switch()? {
                    // A seek or the end of the run: the feed gives the
                    // configuration again if it still needs it.
                    return Ok(());
                }
                let decoder = VideoDecoder::from_config(&config)?;
                let mut st = self.shared.lock();
                if st.run != self.run {
                    return Ok(());
                }
                st.video_switching = true;
                // Notifies the video thread (`PacketQueue`).
                st.packets.push(VideoItem::Decoder(Box::new(decoder)));
                drop(st);
                Counters::add(&self.shared.counters.decoder_switches);
            }
            TrackKind::Audio if self.audio_stream.is_some() => {
                self.backlog.push_config(config);
                self.pump_audio(Pump::Bounded)?;
            }
            _ => {}
        }
        if let Input::Feed(feed) = &mut self.input {
            feed.config_applied(kind);
        }
        Ok(())
    }

    /// Waits until the video thread has replaced its decoder by the one of
    /// the last switch (so at most two decoders of the track are alive: the
    /// one that drains and the next). While it waits, audio that waits for
    /// room in the ring is written when the ring has room.
    fn wait_video_switch(&mut self) -> Result<Flow, MediaError> {
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) {
                return Ok(Flow::Interrupted);
            }
            if !st.video_switching {
                return Ok(Flow::Continue);
            }
            let audio_pending = self.audio_pending();
            if audio_pending && !st.ring_full() {
                drop(st);
                if let Flow::Interrupted = self.pump_audio(Pump::Free)? {
                    return Ok(Flow::Interrupted);
                }
                st = shared.lock();
                continue;
            }
            st = shared.wait_demux(st, self.run, DemuxWait::Switch { audio_pending });
        }
    }

    /// One step of the packet feed of a media source (ADR 0048 section 6):
    /// a packet, the end of a track (its decoder drains), a track that has
    /// data again after its end (its decoder is flushed), or a wait for the
    /// page.
    pub(super) fn step_feed(&mut self) -> Result<(), MediaError> {
        let (seen, ended) = {
            let st = self.shared.lock();
            (st.feed_changes, st.feed_ended)
        };
        let Input::Feed(feed) = &mut self.input else {
            return Ok(());
        };
        let read = feed.read(ended)?;
        let video_waits = feed.video_waits();
        {
            let mut st = self.shared.lock();
            if st.run == self.run {
                st.feed_video_waits = video_waits;
            }
        }
        match read {
            FeedRead::Packet {
                kind,
                packet,
                trim_to,
            } => {
                self.shared.progressed();
                self.read_any = true;
                match kind {
                    TrackKind::Video if self.video_stream.is_some() => {
                        self.push_video(VideoItem::Packet(packet))?;
                    }
                    TrackKind::Audio if self.audio_stream.is_some() => {
                        self.queue_audio(packet, trim_to)?;
                    }
                    _ => {}
                }
            }
            FeedRead::End(TrackKind::Video) => {
                if self.video_stream.is_some() {
                    self.push_video(VideoItem::End)?;
                }
            }
            FeedRead::End(TrackKind::Audio) => {
                self.audio_eof = true;
                self.pump_audio(Pump::Free)?;
            }
            FeedRead::Reopened(kind) => self.reopen_track(kind)?,
            FeedRead::Replay { kind, before } => {
                if kind == TrackKind::Video && self.video_stream.is_some() {
                    self.push_video(VideoItem::Replay { before })?;
                }
            }
            FeedRead::Config { kind, config } => self.switch_config(kind, config)?,
            FeedRead::Wait => self.wait_feed(seen, ended),
        }
        Ok(())
    }

    /// The feed waits until the track buffers change (`seen`: the count of
    /// changes before it looked), `endOfStream()` changes (`ended`), a
    /// command comes, or the audio that waits for the ring has room.
    fn wait_feed(&mut self, seen: u64, ended: bool) {
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) || st.feed_changes != seen || st.feed_ended != ended {
                return;
            }
            let audio_pending = self.audio_pending();
            if audio_pending && !st.ring_full() {
                return;
            }
            st.feed_seen = seen;
            st = shared.wait_demux(st, self.run, DemuxWait::Feed { audio_pending });
        }
    }

    /// A track of the feed has data again after its decoder drained (the
    /// source opened again): the decoder is flushed and goes on with the new
    /// frames, like a seek to its position (ADR 0048 section 6,
    /// "Reopening").
    fn reopen_track(&mut self, kind: TrackKind) -> Result<(), MediaError> {
        let epoch = {
            let mut st = self.shared.lock();
            if st.run != self.run {
                return Ok(());
            }
            match kind {
                TrackKind::Video => st.video_drained = None,
                TrackKind::Audio => st.audio_drained = None,
            }
            st.demux_epoch
        };
        match kind {
            TrackKind::Video => {
                if self.video_stream.is_some() {
                    self.push_video(VideoItem::Flush {
                        epoch,
                        target_us: i64::MIN,
                    })?;
                }
            }
            TrackKind::Audio => {
                self.settle_audio_config(false)?;
                if let Some(audio) = &mut self.audio {
                    audio.flush();
                }
                self.audio_eof = false;
                self.audio_finishing = false;
                self.audio_done = false;
            }
        }
        Ok(())
    }
}
