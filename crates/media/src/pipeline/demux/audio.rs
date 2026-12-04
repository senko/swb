//! The audio path of the demux thread: the packets that wait in the backlog
//! are decoded and the samples go into the sample ring at their time (a small
//! gap becomes silence, an overlap is cut, a large jump starts a new base),
//! and a new configuration of a media source replaces the decoder.

use std::sync::Arc;

use super::{DemuxWorker, Flow, Pump, interrupted};
use crate::decode::{AudioChunk, AudioDecoder, Packet, Receive};
use crate::mse::TrackConfig;
use crate::pipeline::backlog::AudioItem;
use crate::pipeline::progress::Counters;
use crate::pipeline::shared::DemuxWait;
use crate::ring::{RingBase, frames_to_us, us_to_frames};
use crate::{MediaError, OUTPUT_CHANNELS};

/// A gap or overlap of the audio timestamps up to this size is filled with
/// silence or cut; a larger one starts a new timeline base (a broken file).
const AUDIO_MAX_GAP_US: i64 = 10_000_000;
/// Timestamp jitter that is not a gap (WebM times blocks in milliseconds).
const AUDIO_JITTER_US: i64 = 1_000;

/// The result of one write into the ring.
enum Write {
    /// Samples were written (or nothing was left).
    Progress,
    /// The ring is full.
    Full,
    Interrupted,
}

/// Samples of a decoded chunk that wait for room in the ring.
pub(super) struct Rest {
    /// Silence before the samples (a gap in the times).
    silence: u64,
    samples: Vec<f32>,
    /// The next sample value to write.
    at: usize,
}

impl DemuxWorker {
    /// Queues an audio packet for its decoder and decodes what fits.
    pub(super) fn queue_audio(
        &mut self,
        packet: Packet,
        trim_to: Option<i64>,
    ) -> Result<(), MediaError> {
        self.backlog.push_packet(packet, trim_to);
        self.pump_audio(Pump::Bounded)?;
        Ok(())
    }

    /// The audio that waits for the decoder goes (a seek), or the decoder is
    /// flushed (a reopen): a new configuration among it, or one whose drain
    /// runs, replaces the decoder now, as the feed has applied it.
    /// `with_backlog`: the backlog goes too (a seek).
    pub(super) fn settle_audio_config(&mut self, with_backlog: bool) -> Result<(), MediaError> {
        let queued = if with_backlog {
            self.backlog.newest_config()
        } else {
            None
        };
        let Some(config) = queued.or_else(|| self.audio_next.take()) else {
            return Ok(());
        };
        // `take()` did not run when `queued` had a configuration: the one
        // that waits for the drain is older, and the backlog's newest
        // replaces it.
        self.audio_next = None;
        self.replace_audio_decoder(&config)
    }

    /// A decoder of `config` replaces the audio decoder (which ends here).
    fn replace_audio_decoder(&mut self, config: &TrackConfig) -> Result<(), MediaError> {
        let Some(audio) = &mut self.audio else {
            return Ok(());
        };
        let mut next = AudioDecoder::from_config(config)?;
        audio.hand_over(&mut next);
        *audio = next;
        Counters::add(&self.shared.counters.decoder_switches);
        Ok(())
    }

    /// Whether audio waits for room in the ring (decoded or compressed).
    pub(super) fn audio_pending(&self) -> bool {
        self.rest.is_some() || !self.backlog.is_empty()
    }

    /// Decodes the backlog and writes the samples into the ring, as far as
    /// `mode` says.
    pub(super) fn pump_audio(&mut self, mode: Pump) -> Result<Flow, MediaError> {
        loop {
            if self.rest.is_some() {
                let block = match mode {
                    Pump::Free => false,
                    Pump::Bounded => self.backlog.is_full(),
                    Pump::All => true,
                };
                match self.write_rest(block) {
                    Write::Progress => continue,
                    Write::Full => return Ok(Flow::Continue),
                    Write::Interrupted => return Ok(Flow::Interrupted),
                }
            }
            if self.audio_done {
                return Ok(Flow::Continue);
            }
            let Some(audio) = &mut self.audio else {
                return Ok(Flow::Continue);
            };
            match audio.receive()? {
                Receive::Ready(chunk) => {
                    self.shared.progressed();
                    if let Flow::Interrupted = self.place_chunk(chunk) {
                        return Ok(Flow::Interrupted);
                    }
                }
                Receive::NeedsInput => match self.backlog.pop() {
                    Some(AudioItem::Packet(packet, trim_to)) => {
                        if let Some(at) = trim_to {
                            audio.trim_to(at);
                        }
                        if !audio.send(&packet)? {
                            return Err(MediaError::Decode(
                                "the audio decoder neither takes packets nor gives samples"
                                    .to_owned(),
                            ));
                        }
                    }
                    // A new configuration: the decoder drains first (its
                    // samples go into the ring), then `Ended` replaces it.
                    Some(AudioItem::Config(config)) => {
                        audio.finish()?;
                        self.audio_next = Some(config);
                    }
                    None if self.audio_eof && !self.audio_finishing => {
                        audio.finish()?;
                        self.audio_finishing = true;
                    }
                    None => return Ok(Flow::Continue),
                },
                Receive::Ended if self.audio_next.is_some() => {
                    if let Some(config) = self.audio_next.take() {
                        self.replace_audio_decoder(&config)?;
                    }
                }
                Receive::Ended => {
                    self.audio_done = true;
                    let mut st = self.shared.lock();
                    if st.run == self.run {
                        st.audio_drained = Some(st.demux_epoch);
                    }
                    let wants = st.take_wants_notify();
                    drop(st);
                    self.shared.wake_owner(wants);
                    return Ok(Flow::Continue);
                }
            }
        }
    }

    /// Places a decoded chunk at its time (a small gap becomes silence, an
    /// overlap is cut, a large jump starts a new base) as the samples that
    /// wait for the ring.
    fn place_chunk(&mut self, chunk: AudioChunk) -> Flow {
        let Some(ring) = self.ring.clone() else {
            return Flow::Continue;
        };
        let channels = OUTPUT_CHANNELS as usize;
        let pts = chunk.pts_us.saturating_sub(self.timeline.offset_us);
        let mut at = 0;
        let mut silence = 0u64;
        let mut st = self.shared.lock();
        if interrupted(&st, self.run) {
            return Flow::Interrupted;
        }
        let new_base = match st.ring_base {
            None => true,
            Some((pos, base)) => {
                let written = ring.write_position().saturating_sub(pos);
                let expected = base.saturating_add(frames_to_us(written));
                let diff = pts.saturating_sub(expected);
                if diff.abs() > AUDIO_MAX_GAP_US {
                    log::debug!("media pipeline: the audio times jump by {diff} us");
                    true
                } else {
                    if diff > AUDIO_JITTER_US {
                        silence = us_to_frames(diff);
                    } else if diff < -AUDIO_JITTER_US {
                        at = usize::try_from(us_to_frames(-diff))
                            .unwrap_or(usize::MAX)
                            .saturating_mul(channels)
                            .min(chunk.samples.len());
                    }
                    false
                }
            }
        };
        if new_base {
            let position = ring.write_position();
            st.ring_base = Some((position, pts));
            // Published before the first frame of the base is written.
            ring.set_base(RingBase {
                position,
                media_us: pts,
                epoch: st.demux_epoch,
            });
        }
        drop(st);
        self.rest = Some(Rest {
            silence,
            samples: chunk.samples,
            at,
        });
        Flow::Continue
    }

    /// Writes the waiting samples into the ring as far as they fit; with
    /// `block`, waits for room first.
    fn write_rest(&mut self, block: bool) -> Write {
        let Some(ring) = self.ring.clone() else {
            self.rest = None;
            return Write::Progress;
        };
        let channels = OUTPUT_CHANNELS as usize;
        let shared = Arc::clone(&self.shared);
        let mut st = shared.lock();
        loop {
            if interrupted(&st, self.run) {
                return Write::Interrupted;
            }
            if ring.free() > 0 {
                break;
            }
            if !block {
                return Write::Full;
            }
            st = shared.wait_demux(st, self.run, DemuxWait::Ring);
        }
        let Some(rest) = &mut self.rest else {
            return Write::Progress;
        };
        if rest.silence > 0 {
            rest.silence -= ring.push_silence(rest.silence);
        } else {
            let n = ring.push(rest.samples.get(rest.at..).unwrap_or_default());
            rest.at = rest.at.saturating_add(n * channels);
        }
        if rest.silence == 0 && rest.at >= rest.samples.len() {
            self.rest = None;
        }
        if let Some((pos, base)) = st.ring_base {
            let written = ring.write_position().saturating_sub(pos);
            st.audio_end_us = Some(base.saturating_add(frames_to_us(written)));
        }
        let wants = st.take_wants_notify();
        drop(st);
        shared.progressed();
        shared.wake_owner(wants);
        Write::Progress
    }
}
