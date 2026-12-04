//! The debug logs of the demux thread (M16 step 1a): the levels of the ring and
//! the backlog, and the reads of the demuxer that waited for data.

use std::time::{Duration, Instant};

use super::DemuxWorker;
use crate::OUTPUT_RATE;

/// The debug log of the levels (`log_levels`) comes at most this often.
const LEVELS_INTERVAL: Duration = Duration::from_secs(1);
/// A read of the demuxer that waits this long for data is logged (debug).
const READ_WAIT_LOG: Duration = Duration::from_millis(100);

impl DemuxWorker {
    /// The audio of the ring in milliseconds (for the debug log).
    fn ring_ms(&self) -> u64 {
        self.ring
            .as_ref()
            .map_or(0, |r| r.available() * 1000 / u64::from(OUTPUT_RATE))
    }

    /// Debug log of the levels at most once a second (M16 step 1a, so that a
    /// live stream's stutter is visible): the audio in the ring, the packets
    /// in the backlog, and where the decoded audio ends.
    pub(super) fn log_levels(&mut self) {
        if self.last_levels.elapsed() < LEVELS_INTERVAL {
            return;
        }
        self.last_levels = Instant::now();
        if !log::log_enabled!(log::Level::Debug) || self.audio_stream.is_none() {
            return;
        }
        let audio_end = self.shared.lock().audio_end_us;
        log::debug!(
            "media levels: ring {} ms, backlog {} packets {} B {} ms, decoded to {:?} us, \
             packet reads {}, blocked inside a packet {}",
            self.ring_ms(),
            self.backlog.len(),
            self.backlog.bytes(),
            self.backlog.media_us() / 1000,
            audio_end,
            self.shared
                .counters
                .packet_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            self.shared.progress.mid_packet_blocks(),
        );
    }

    /// Debug log of a read of the demuxer that waited for data (M16 step 1a):
    /// while the thread waits, nothing refills the ring.
    pub(super) fn log_read_wait(&self, started: Instant) {
        let waited = started.elapsed();
        if waited >= READ_WAIT_LOG && log::log_enabled!(log::Level::Debug) {
            log::debug!(
                "media pipeline: the demuxer waited {} ms for data (ring {} ms, backlog {} packets {} B)",
                waited.as_millis(),
                self.ring_ms(),
                self.backlog.len(),
                self.backlog.bytes(),
            );
        }
    }
}
