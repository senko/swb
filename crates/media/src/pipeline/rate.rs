//! The rate of a stream's media in bytes a second, measured over a sliding
//! stretch of the packets that the demux thread read (M16 step 3a): the byte
//! source of a live stream sizes its read-ahead window with it
//! (`Pipeline::input_rate`).
//!
//! The stretch is the last [`RATE_STRETCH_US`] of media time, so a stream that
//! changes its rate is followed within that time. A jump of the timestamps
//! (more than the stretch, either way) starts the stretch again and keeps the
//! old rate until the new packets cover [`RATE_MIN_SPAN_US`]: a broken
//! timestamp cannot make the rate tiny or huge for long.
//!
//! [`AverageRate`] is the other estimate of the packets' rate: all packets
//! since the open, used to map a byte of the stream to a media time.

use std::collections::VecDeque;

/// The media time that the rate is measured over.
pub(crate) const RATE_STRETCH_US: i64 = 4_000_000;
/// The packets of the stretch cover at least this much media time before
/// their bytes give a rate: FFmpeg's buffers make a shorter span misleading.
pub(crate) const RATE_MIN_SPAN_US: i64 = 500_000;

/// The packets of the stretch: media time of the start, bytes.
#[derive(Debug, Default)]
pub(crate) struct RateWindow {
    packets: VecDeque<(i64, u64)>,
    /// The sum of the bytes in `packets`.
    bytes: u64,
    /// The newest start and the newest end of a packet of the stretch.
    newest_start: i64,
    newest_end: i64,
}

impl RateWindow {
    /// Counts a packet that starts at `start_us` and ends at `end_us` (media
    /// time) and has `size` bytes. A packet without a time goes to
    /// [`RateWindow::add_untimed`].
    pub(crate) fn add(&mut self, start_us: i64, end_us: i64, size: u64) {
        if !self.packets.is_empty() && start_us.abs_diff(self.newest_start) > RATE_STRETCH_US as u64
        {
            self.clear();
        }
        if self.packets.is_empty() || start_us > self.newest_start {
            self.newest_start = start_us;
        }
        self.newest_end = self.newest_end.max(end_us.max(start_us));
        self.packets.push_back((start_us, size));
        self.bytes = self.bytes.saturating_add(size);
        let oldest_allowed = self.newest_start.saturating_sub(RATE_STRETCH_US);
        while let Some(&(at, bytes)) = self.packets.front() {
            if at >= oldest_allowed || self.packets.len() == 1 {
                break;
            }
            self.packets.pop_front();
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    /// Counts the bytes of a packet that has no time with the newest packet
    /// (the data is there all the same).
    pub(crate) fn add_untimed(&mut self, size: u64) {
        if let Some(last) = self.packets.back_mut() {
            last.1 = last.1.saturating_add(size);
            self.bytes = self.bytes.saturating_add(size);
        }
    }

    /// The rate in bytes a second, or `None` while the stretch covers less
    /// than [`RATE_MIN_SPAN_US`].
    pub(crate) fn rate(&self) -> Option<f64> {
        let oldest = self.packets.front()?.0;
        let span = self.newest_end.saturating_sub(oldest);
        (span >= RATE_MIN_SPAN_US).then(|| self.bytes as f64 * 1_000_000.0 / span as f64)
    }

    /// Starts again (a seek, a jump of the timestamps).
    pub(crate) fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
        self.newest_start = 0;
        self.newest_end = 0;
    }
}

/// The media time that one packet adds to [`AverageRate`] at most: a hostile
/// duration cannot make the average rate tiny.
pub(crate) const PACKET_TIME_MAX_US: i64 = 4_000_000;

/// The packets must cover this much media time before the average rate maps
/// bytes to times ([`AverageRate::time_of`]).
pub(crate) const AVERAGE_MIN_US: i64 = 10_000_000;

/// The average rate of all packets since the open: the bytes of the packets
/// and the media time that their durations cover (each counted at most
/// [`PACKET_TIME_MAX_US`]). It is another estimate than [`RateWindow`]: it
/// has no window and answers a different question, the media time of a byte
/// (M16 step 3b1).
#[derive(Debug, Default)]
pub(crate) struct AverageRate {
    bytes: u64,
    us: i64,
}

impl AverageRate {
    /// Counts a packet of `size` bytes that covers `duration_us` of media
    /// time (`None`: it has no duration).
    pub(crate) fn count(&mut self, size: u64, duration_us: Option<i64>) {
        self.bytes = self.bytes.saturating_add(size);
        let time = duration_us.unwrap_or(0).clamp(0, PACKET_TIME_MAX_US);
        self.us = self.us.saturating_add(time);
    }

    /// The media time of the byte `byte` of a stream by this rate: exact for
    /// a constant bit rate, an estimate for a variable one, at most `end_us`
    /// (the end of what the demuxer read). `byte` 0 is time 0. `None` before
    /// the packets cover [`AVERAGE_MIN_US`].
    pub(crate) fn time_of(&self, byte: u64, end_us: i64) -> Option<i64> {
        if byte == 0 {
            return Some(0);
        }
        if self.us < AVERAGE_MIN_US || self.bytes == 0 {
            return None;
        }
        let covered = u128::try_from(self.us).unwrap_or(0);
        let us = u128::from(byte) * covered / u128::from(self.bytes);
        Some(i64::try_from(us).unwrap_or(i64::MAX).min(end_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The time of a byte by the average rate (M16 step 3b1): exact for a
    /// constant rate, none before 10 s of packets, never past the data that
    /// was read, and a hostile packet cannot make it absurd or overflow.
    #[test]
    fn the_time_of_a_byte_follows_the_average_rate() {
        let mut average = AverageRate::default();
        assert_eq!(average.time_of(0, 0), Some(0));
        assert_eq!(average.time_of(1_000, 0), None, "no packets yet");
        // 12,000 bytes a second: packets of 300 bytes and 25 ms, 30 s.
        for i in 0..1_200 {
            average.count(300, Some(25_000));
            if i == 100 {
                assert_eq!(
                    average.time_of(1_000, (i + 1) * 25_000),
                    None,
                    "2.5 s: too short"
                );
            }
        }
        assert_eq!(average.time_of(240_000, 30_000_000), Some(20_000_000));
        // Past the data: at most what was read (30 s).
        assert_eq!(average.time_of(10_000_000, 30_000_000), Some(30_000_000));
        // Hostile packets: one with a duration of years and the biggest
        // size; nothing overflows, the time stays within what was read.
        average.count(u64::MAX / 2, Some(i64::MAX));
        average.count(u64::MAX, Some(i64::MIN));
        average.count(5, None);
        let t = average.time_of(u64::MAX, 30_000_000).expect("a time");
        assert!((0..=30_000_000).contains(&t), "{t}");
    }

    /// Feeds `seconds` of packets of 20 ms with `bytes` each from `from_us`.
    fn feed(w: &mut RateWindow, from_us: i64, seconds: i64, bytes: u64) {
        for i in 0..seconds * 50 {
            let at = from_us + i * 20_000;
            w.add(at, at + 20_000, bytes);
        }
    }

    fn near(rate: Option<f64>, expected: f64) -> bool {
        rate.is_some_and(|r| (r - expected).abs() <= 0.03 * expected)
    }

    #[test]
    fn no_rate_before_the_minimum_span() {
        let mut w = RateWindow::default();
        feed(&mut w, 0, 0, 100);
        assert_eq!(w.rate(), None);
        w.add(0, 20_000, 100);
        assert_eq!(w.rate(), None);
        feed(&mut w, 0, 1, 100);
        assert!(w.rate().is_some());
    }

    #[test]
    fn a_steady_stream_gives_its_rate() {
        let mut w = RateWindow::default();
        feed(&mut w, 0, 10, 400);
        // 400 bytes every 20 ms.
        assert!(near(w.rate(), 20_000.0), "{:?}", w.rate());
    }

    #[test]
    fn the_rate_follows_a_change_within_the_stretch() {
        let mut w = RateWindow::default();
        feed(&mut w, 0, 30, 400);
        assert!(near(w.rate(), 20_000.0));
        // The stream's rate drops to a quarter: after the stretch the rate
        // is the new one (a whole-run average would still be near 18,000).
        feed(&mut w, 30_000_000, 5, 100);
        assert!(near(w.rate(), 5_000.0), "{:?}", w.rate());
        // And grows again.
        feed(&mut w, 35_000_000, 5, 800);
        assert!(near(w.rate(), 40_000.0), "{:?}", w.rate());
    }

    #[test]
    fn a_jump_of_the_timestamps_does_not_ruin_the_rate() {
        let mut w = RateWindow::default();
        feed(&mut w, 0, 5, 400);
        // One packet far in the future: the stretch starts again, and the
        // rate is not computed over a span of 1e12 us.
        w.add(1_000_000_000_000, 1_000_000_020_000, 400);
        assert_eq!(w.rate(), None, "the new stretch is too short");
        feed(&mut w, 1_000_000_020_000, 2, 400);
        assert!(near(w.rate(), 20_000.0), "{:?}", w.rate());
        // A jump back.
        feed(&mut w, 0, 2, 400);
        assert!(near(w.rate(), 20_000.0), "{:?}", w.rate());
    }

    #[test]
    fn packets_without_a_time_count_their_bytes() {
        let mut w = RateWindow::default();
        for i in 0..100 {
            let at = i * 20_000;
            w.add(at, at + 20_000, 200);
            w.add_untimed(200);
        }
        assert!(near(w.rate(), 20_000.0), "{:?}", w.rate());
    }

    #[test]
    fn a_hostile_packet_cannot_overflow() {
        let mut w = RateWindow::default();
        w.add(i64::MAX - 5, i64::MAX, u64::MAX);
        w.add(i64::MIN, i64::MIN + 1, u64::MAX);
        w.add(0, i64::MAX, u64::MAX);
        let _ = w.rate();
    }
}
