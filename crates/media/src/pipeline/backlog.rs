//! The audio backlog of the demux thread (ADR 0047 section 6, ADR 0048
//! section 6): the audio packets that were read while the sample ring was
//! full, and the new decoder configurations of a media source between them.
//! Its bound counts the packets and their bytes, and the bytes of the
//! configurations (a page can append many distinct configurations of up to
//! 64 KiB each). A pipeline without video also bounds the media time of the
//! packets (M16 step 2a): see [`AUDIO_ONLY_BACKLOG_US`].

use std::collections::VecDeque;
use std::sync::Arc;

use super::shared::MAX_PACKETS;
use crate::decode::Packet;
use crate::mse::TrackConfig;

/// The bound of the media time in the backlog of a pipeline without a video
/// track: 2 s of packets. The ring holds 1 s, so the thread keeps 3 s of
/// audio ahead of the output and does not read on to the end of a live
/// stream, where a read waits for the next block of the station (2.05 s of
/// audio in 64 KiB at 256 kbit/s) and nothing else moves audio into the
/// ring. The measurements of step 2a are in ADR 0047 ("Implementation notes
/// (M16 step 2a)"). A pipeline with video keeps the large bound: its audio
/// can lie far ahead of its video in the file.
pub(super) const AUDIO_ONLY_BACKLOG_US: i64 = 2_000_000;

/// The media time that a packet without a duration counts for: more than
/// the frame of the usual audio codecs (MP3 26 ms, AAC 21 ms, Opus 20 ms,
/// Vorbis 20 to 100 ms), so that the bound holds in packets (about 40) when
/// the demuxer gives no durations.
pub(super) const UNKNOWN_DURATION_US: i64 = 50_000;

/// What the packets of the backlog hold: bytes and media time.
#[derive(Default)]
struct Level {
    bytes: usize,
    us: i64,
}

impl Level {
    /// Adds a packet of `size` bytes and `duration_us` (when known and
    /// above 0; else [`UNKNOWN_DURATION_US`]).
    fn add(&mut self, size: usize, duration_us: Option<i64>) {
        self.bytes = self.bytes.saturating_add(size);
        self.us = self.us.saturating_add(Self::time(duration_us));
    }

    /// Takes a packet away (the same arguments as [`Level::add`]).
    fn sub(&mut self, size: usize, duration_us: Option<i64>) {
        self.bytes = self.bytes.saturating_sub(size);
        self.us = self.us.saturating_sub(Self::time(duration_us)).max(0);
    }

    /// Whether the level has reached `max_bytes` or `max_us`.
    fn at_bound(&self, max_bytes: usize, max_us: Option<i64>) -> bool {
        self.bytes >= max_bytes || max_us.is_some_and(|max| self.us >= max)
    }

    fn time(duration_us: Option<i64>) -> i64 {
        duration_us
            .filter(|d| *d > 0)
            .unwrap_or(UNKNOWN_DURATION_US)
    }
}

/// An item of the audio that waits for its decoder.
pub(super) enum AudioItem {
    /// A packet, with the time before which its samples are dropped (an
    /// audio frame that the append window of a media source cut).
    Packet(Packet, Option<i64>),
    /// A new decoder configuration of a media source (ADR 0048 section 6):
    /// the decoder drains, then one of this configuration replaces it.
    Config(Arc<TrackConfig>),
}

/// The items in order, and what they hold.
pub(super) struct AudioBacklog {
    items: VecDeque<AudioItem>,
    /// The bytes of the items and the media time of the packets.
    level: Level,
    /// The bound of the bytes.
    max_bytes: usize,
    /// The bound of the media time of the packets, when there is one.
    max_us: Option<i64>,
}

impl AudioBacklog {
    /// An empty backlog that is full at `max_bytes`, at [`MAX_PACKETS`]
    /// items, or (with `max_us`) at that much media time of packets.
    pub(super) fn new(max_bytes: usize, max_us: Option<i64>) -> AudioBacklog {
        AudioBacklog {
            items: VecDeque::new(),
            level: Level::default(),
            max_bytes,
            max_us,
        }
    }

    /// Queues a packet.
    pub(super) fn push_packet(&mut self, packet: Packet, trim_to: Option<i64>) {
        self.level.add(packet.size(), packet.duration_us());
        self.items.push_back(AudioItem::Packet(packet, trim_to));
    }

    /// Queues a configuration; its bytes count against the bound.
    pub(super) fn push_config(&mut self, config: Arc<TrackConfig>) {
        self.level.bytes = self.level.bytes.saturating_add(config.config.len());
        self.items.push_back(AudioItem::Config(config));
    }

    /// Takes the first item.
    pub(super) fn pop(&mut self) -> Option<AudioItem> {
        let item = self.items.pop_front()?;
        match &item {
            AudioItem::Packet(packet, _) => self.level.sub(packet.size(), packet.duration_us()),
            AudioItem::Config(config) => {
                self.level.bytes = self.level.bytes.saturating_sub(config.config.len());
            }
        }
        Some(item)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The number of items (for the debug log of the levels).
    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    /// The bytes that the items hold (for the debug log of the levels).
    pub(super) fn bytes(&self) -> usize {
        self.level.bytes
    }

    /// The media time of the packets, in microseconds (for the debug log of
    /// the levels).
    pub(super) fn media_us(&self) -> i64 {
        self.level.us
    }

    /// The newest configuration in the backlog.
    pub(super) fn newest_config(&self) -> Option<Arc<TrackConfig>> {
        self.items.iter().rev().find_map(|item| match item {
            AudioItem::Config(c) => Some(Arc::clone(c)),
            AudioItem::Packet(..) => None,
        })
    }

    /// Drops every item.
    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.level = Level::default();
    }

    /// Whether the backlog is at its bound: [`MAX_PACKETS`] items, the byte
    /// limit, or the limit of the media time.
    pub(super) fn is_full(&self) -> bool {
        self.items.len() >= MAX_PACKETS || self.level.at_bound(self.max_bytes, self.max_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mse::{
        ByteLease, EntryDetail, Frame, FrameBytes, NoLease, TrackDefaults, TrackKind,
    };

    /// A packet of `size` bytes and `duration_us` (0: none).
    fn packet(size: usize, duration_us: i64) -> Packet {
        let lease: Arc<dyn ByteLease> = Arc::new(NoLease);
        let frame = Frame {
            dts: 0,
            pts: 0,
            duration: duration_us,
            key: true,
            config: 1,
            bytes: FrameBytes::new(vec![0; size], &lease),
            range_start: 0,
            trim_us: 0,
            seq: 1,
        };
        Packet::from_frame(&frame).expect("a packet from bytes")
    }

    fn config(len: usize) -> Arc<TrackConfig> {
        Arc::new(TrackConfig {
            id: 1,
            kind: TrackKind::Audio,
            timescale: 48_000,
            config: vec![0; len].into(),
            detail: EntryDetail::Audio {
                channels: 2,
                sample_rate: 48_000,
                object_type: 0x40,
                audio_object_type: 2,
            },
            defaults: TrackDefaults::default(),
            edit_shift_us: 0,
        })
    }

    /// The media time of packets bounds the level of a pipeline without
    /// video; without a bound of time, only the bytes do. A packet without a
    /// duration counts for [`UNKNOWN_DURATION_US`], so the bound holds in
    /// packets then. Taking a packet away gives its time back.
    #[test]
    fn the_media_time_bounds_the_level() {
        let max = Some(AUDIO_ONLY_BACKLOG_US);
        let mut level = Level::default();
        // 26 ms packets of 800 bytes: 77 of them reach 2 s, 62 KB.
        let mut n = 0;
        while !level.at_bound(16 << 20, max) {
            level.add(800, Some(26_122));
            n += 1;
            assert!(n <= 100);
        }
        assert_eq!(n, 77);
        assert!(!level.at_bound(16 << 20, None), "no bound of time");
        level.sub(800, Some(26_122));
        assert!(!level.at_bound(16 << 20, max));
        // No duration, or one that is not above 0: 50 ms each.
        let mut level = Level::default();
        for d in [None, Some(0), Some(-5)].into_iter().cycle().take(40) {
            assert!(!level.at_bound(16 << 20, max));
            level.add(800, d);
        }
        assert!(level.at_bound(16 << 20, max));
        assert_eq!(level.us, 40 * UNKNOWN_DURATION_US);
        for d in [None, Some(0), Some(-5)].into_iter().cycle().take(40) {
            level.sub(800, d);
        }
        assert_eq!((level.us, level.bytes), (0, 0));
        // The bytes still bound it.
        level.add(1 << 20, Some(1_000));
        assert!(level.at_bound(1 << 20, max));
    }

    /// Many audio configuration changes queued behind a full ring count
    /// their bytes: the backlog reaches its byte limit and the demux thread
    /// stops reading, long before `MAX_PACKETS` items.
    #[test]
    fn configurations_count_against_the_byte_limit() {
        let limit = 1 << 20;
        let mut backlog = AudioBacklog::new(limit, Some(AUDIO_ONLY_BACKLOG_US));
        let mut pushed = 0;
        while !backlog.is_full() {
            backlog.push_config(config(64 * 1024));
            pushed += 1;
            assert!(pushed <= 16, "the byte limit does not bound the backlog");
        }
        assert_eq!(pushed, 16);
        assert!(backlog.bytes() <= limit + 64 * 1024);
        // The bytes go with the items, one at a time and all at once.
        assert!(matches!(backlog.pop(), Some(AudioItem::Config(_))));
        assert_eq!(backlog.bytes(), 15 * 64 * 1024);
        assert!(!backlog.is_full());
        assert!(backlog.newest_config().is_some());
        backlog.clear();
        assert_eq!(backlog.bytes(), 0);
        assert!(backlog.is_empty());
        assert!(backlog.newest_config().is_none());
    }

    /// The backlog counts what its items hold through every way in and out:
    /// packets with and without a duration, a configuration between them,
    /// `pop` in order, and `clear`. A full backlog of a pipeline without
    /// video is full by time; the same packets fill one without a bound of
    /// time only by bytes.
    #[test]
    fn the_backlog_counts_its_items_in_and_out() {
        let mut backlog = AudioBacklog::new(16 << 20, Some(AUDIO_ONLY_BACKLOG_US));
        backlog.push_packet(packet(800, 26_122), None);
        backlog.push_config(config(100));
        backlog.push_packet(packet(700, 0), None);
        assert_eq!(backlog.bytes(), 1_600);
        assert_eq!(backlog.media_us(), 26_122 + UNKNOWN_DURATION_US);
        assert_eq!(backlog.len(), 3);
        assert!(matches!(backlog.pop(), Some(AudioItem::Packet(..))));
        assert_eq!(
            (backlog.bytes(), backlog.media_us()),
            (800, UNKNOWN_DURATION_US)
        );
        assert!(matches!(backlog.pop(), Some(AudioItem::Config(_))));
        assert_eq!(
            (backlog.bytes(), backlog.media_us()),
            (700, UNKNOWN_DURATION_US)
        );
        assert!(matches!(backlog.pop(), Some(AudioItem::Packet(..))));
        assert_eq!((backlog.bytes(), backlog.media_us()), (0, 0));
        assert!(backlog.pop().is_none());

        // 77 packets of 26 ms fill it by time; then `clear` empties it.
        for _ in 0..77 {
            assert!(!backlog.is_full());
            backlog.push_packet(packet(800, 26_122), None);
        }
        assert!(backlog.is_full());
        backlog.clear();
        assert_eq!(
            (backlog.bytes(), backlog.media_us(), backlog.len()),
            (0, 0, 0)
        );
        assert!(!backlog.is_full());

        // Without the bound of time the same packets do not fill it.
        let mut with_video = AudioBacklog::new(16 << 20, None);
        for _ in 0..77 {
            with_video.push_packet(packet(800, 26_122), None);
        }
        assert!(!with_video.is_full());
    }
}
