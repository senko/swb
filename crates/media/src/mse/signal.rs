//! What the packet feed of the pipeline shares with a `SourceBuffer` (ADR
//! 0048 section 6): the track buffers behind their mutex, and a signal that
//! wakes the feeds that read them when their frames change.
//!
//! The feed waits on its pipeline's condition variable, whose predicate has
//! the pipeline's commands (stop, seek, suspend, close, `endOfStream()`) and
//! a count of changes of the track buffers: a feed's waker, which
//! [`FeedSignal::notify`] calls after an append task, a removal or an
//! eviction, raises that count under the pipeline's lock and notifies. So a
//! change that comes between the feed's look into the track buffers and its
//! wait is not lost: the feed reads the count before it looks, and waits only
//! while the count is the same.
//!
//! Lock order: the track buffers' mutex is never held while a waker runs
//! (it takes the pipeline's lock), and the feed never holds its pipeline's
//! lock while it takes the track buffers' mutex.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::buffer::TrackStore;

/// A waker of a feed (it holds the pipeline only weakly).
pub type FeedWaker = Arc<dyn Fn() + Send + Sync>;

/// Wakes the feeds that read a `SourceBuffer`'s track buffers.
#[derive(Default)]
pub struct FeedSignal {
    /// The wakers of the feeds, held weakly: a feed that ended (its pipeline
    /// closed) drops its waker, and the next notify forgets it.
    wakers: Mutex<Vec<Weak<dyn Fn() + Send + Sync>>>,
}

/// The most feeds that one signal wakes (one element reads a buffer; a
/// closed pipeline's waker goes at the next notify or subscribe).
const MAX_WAKERS: usize = 16;

/// A signal has as many live feeds as it takes: the feed that asked is not
/// woken, so it must not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("too many media elements read one source buffer")]
pub struct TooManyFeeds;

impl FeedSignal {
    /// Wakes `waker` at each change of the frames, while it lives. The
    /// wakers of closed pipelines are dropped first; a live waker is never
    /// dropped: when [`MAX_WAKERS`] live ones remain, this fails.
    pub fn subscribe(&self, waker: &FeedWaker) -> Result<(), TooManyFeeds> {
        let mut wakers = self.wakers.lock().unwrap_or_else(PoisonError::into_inner);
        wakers.retain(|w| w.strong_count() > 0);
        if wakers.len() >= MAX_WAKERS {
            return Err(TooManyFeeds);
        }
        wakers.push(Arc::downgrade(waker));
        Ok(())
    }

    /// The frames changed: calls each live waker (outside the signal's
    /// lock).
    pub fn notify(&self) {
        let live: Vec<FeedWaker> = {
            let mut wakers = self.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            wakers.retain(|w| w.strong_count() > 0);
            wakers.iter().filter_map(Weak::upgrade).collect()
        };
        for waker in live {
            waker();
        }
    }
}

impl fmt::Debug for FeedSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .wakers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("FeedSignal")
            .field("wakers", &count)
            .finish()
    }
}

/// A `SourceBuffer`'s track buffers and their signal, for the packet feed
/// ([`super::SourceBufferCore::feed_handle`]).
#[derive(Clone, Debug)]
pub struct FeedHandle {
    /// The track buffers.
    pub store: Arc<Mutex<TrackStore>>,
    /// Wakes the feed when the frames change.
    pub signal: Arc<FeedSignal>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_signal_wakes_the_live_wakers_only() {
        let signal = FeedSignal::default();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let waker: FeedWaker = Arc::new(move || {
            c.fetch_add(1, Ordering::Relaxed);
        });
        signal.subscribe(&waker).unwrap();
        signal.notify();
        assert_eq!(count.load(Ordering::Relaxed), 1);
        drop(waker);
        signal.notify();
        assert_eq!(count.load(Ordering::Relaxed), 1);
        // A flood of subscriptions: the cap is a hard error, and no live
        // waker is dropped.
        let wakers: Vec<FeedWaker> = (0..MAX_WAKERS + 4)
            .map(|_| {
                let c = Arc::clone(&count);
                Arc::new(move || {
                    c.fetch_add(1, Ordering::Relaxed);
                }) as FeedWaker
            })
            .collect();
        let results: Vec<_> = wakers.iter().map(|w| signal.subscribe(w)).collect();
        assert!(results[..MAX_WAKERS].iter().all(Result::is_ok));
        assert!(
            results[MAX_WAKERS..]
                .iter()
                .all(|r| *r == Err(TooManyFeeds))
        );
        signal.notify();
        assert_eq!(count.load(Ordering::Relaxed), 1 + MAX_WAKERS);
        // A closed pipeline's waker makes room.
        let mut wakers = wakers;
        wakers.truncate(MAX_WAKERS - 1);
        let extra: FeedWaker = Arc::new(|| {});
        assert_eq!(signal.subscribe(&extra), Ok(()));
    }
}
