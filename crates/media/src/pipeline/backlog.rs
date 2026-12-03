//! The audio backlog of the demux thread (ADR 0047 section 6, ADR 0048
//! section 6): the audio packets that were read while the sample ring was
//! full, and the new decoder configurations of a media source between them.
//! Its bound counts the packets and their bytes, and the bytes of the
//! configurations (a page can append many distinct configurations of up to
//! 64 KiB each).

use std::collections::VecDeque;
use std::sync::Arc;

use super::shared::MAX_PACKETS;
use crate::decode::Packet;
use crate::mse::TrackConfig;

/// An item of the audio that waits for its decoder.
pub(super) enum AudioItem {
    /// A packet, with the time before which its samples are dropped (an
    /// audio frame that the append window of a media source cut).
    Packet(Packet, Option<i64>),
    /// A new decoder configuration of a media source (ADR 0048 section 6):
    /// the decoder drains, then one of this configuration replaces it.
    Config(Arc<TrackConfig>),
}

/// The items in order, and the bytes that they hold.
pub(super) struct AudioBacklog {
    items: VecDeque<AudioItem>,
    bytes: usize,
    /// The bound of `bytes`.
    max_bytes: usize,
}

impl AudioBacklog {
    pub(super) fn new(max_bytes: usize) -> AudioBacklog {
        AudioBacklog {
            items: VecDeque::new(),
            bytes: 0,
            max_bytes,
        }
    }

    /// Queues a packet.
    pub(super) fn push_packet(&mut self, packet: Packet, trim_to: Option<i64>) {
        self.bytes = self.bytes.saturating_add(packet.size());
        self.items.push_back(AudioItem::Packet(packet, trim_to));
    }

    /// Queues a configuration; its bytes count against the bound.
    pub(super) fn push_config(&mut self, config: Arc<TrackConfig>) {
        self.bytes = self.bytes.saturating_add(config.config.len());
        self.items.push_back(AudioItem::Config(config));
    }

    /// Takes the first item.
    pub(super) fn pop(&mut self) -> Option<AudioItem> {
        let item = self.items.pop_front()?;
        let size = match &item {
            AudioItem::Packet(packet, _) => packet.size(),
            AudioItem::Config(config) => config.config.len(),
        };
        self.bytes = self.bytes.saturating_sub(size);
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
        self.bytes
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
        self.bytes = 0;
    }

    /// Whether the backlog is at its bound: [`MAX_PACKETS`] items or the
    /// byte limit.
    pub(super) fn is_full(&self) -> bool {
        self.items.len() >= MAX_PACKETS || self.bytes >= self.max_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mse::{EntryDetail, TrackDefaults, TrackKind};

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

    /// Many audio configuration changes queued behind a full ring count
    /// their bytes: the backlog reaches its byte limit and the demux thread
    /// stops reading, long before `MAX_PACKETS` items.
    #[test]
    fn configurations_count_against_the_byte_limit() {
        let limit = 1 << 20;
        let mut backlog = AudioBacklog::new(limit);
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
}
