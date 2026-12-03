//! The bytes of the track buffers on the page's media byte budget (ADR 0048
//! section 5): a [`ByteLease`] (swb-net's `MediaLease` in the browser) that
//! each frame's bytes are charged to, and [`FrameBytes`], which gives its
//! charge back when the last clone of the frame drops (so the frames that
//! the packet feed (`feed.rs`) still holds stay counted).

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

/// A share of a byte budget.
pub trait ByteLease: Send + Sync + fmt::Debug {
    /// Takes `bytes` if the budget has them; never waits.
    fn try_grow(&self, bytes: usize) -> bool;
    /// Takes `bytes` even past the budget: the per-frame overhead of an
    /// append that the quota check let in (at most 64 bytes per frame of
    /// one append).
    fn grow(&self, bytes: usize);
    /// Gives `bytes` back.
    fn shrink(&self, bytes: usize);
}

/// A lease without a budget (tests, and pages without a loader).
#[derive(Debug, Default)]
pub struct NoLease;

impl ByteLease for NoLease {
    fn try_grow(&self, _bytes: usize) -> bool {
        true
    }

    fn grow(&self, _bytes: usize) {}

    fn shrink(&self, _bytes: usize) {}
}

/// The bytes of one coded frame, charged to a lease as their length plus
/// [`super::limits::FRAME_OVERHEAD`] until they drop.
pub struct FrameBytes {
    bytes: Box<[u8]>,
    lease: Arc<dyn ByteLease>,
}

impl FrameBytes {
    /// The frame `bytes`, charged to `lease` (without the limit check: the
    /// quota check of the append took the bytes before).
    pub fn new(bytes: Vec<u8>, lease: &Arc<dyn ByteLease>) -> Arc<FrameBytes> {
        let frame = FrameBytes {
            bytes: bytes.into_boxed_slice(),
            lease: Arc::clone(lease),
        };
        frame.lease.grow(frame.charge());
        Arc::new(frame)
    }

    /// The bytes charged for the frame.
    pub fn charge(&self) -> usize {
        self.bytes.len() + super::limits::FRAME_OVERHEAD
    }
}

impl Deref for FrameBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for FrameBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FrameBytes({} bytes)", self.bytes.len())
    }
}

impl Drop for FrameBytes {
    fn drop(&mut self) {
        self.lease.shrink(self.charge());
    }
}

#[cfg(test)]
pub(crate) mod test_lease {
    //! A counting lease for the tests.

    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::ByteLease;

    /// Counts the bytes taken; refuses past `limit`.
    #[derive(Debug)]
    pub(crate) struct Counting {
        pub(crate) used: AtomicUsize,
        pub(crate) limit: usize,
    }

    impl Counting {
        pub(crate) fn new(limit: usize) -> Counting {
            Counting {
                used: AtomicUsize::new(0),
                limit,
            }
        }

        pub(crate) fn used(&self) -> usize {
            self.used.load(Ordering::Relaxed)
        }
    }

    impl ByteLease for Counting {
        fn try_grow(&self, bytes: usize) -> bool {
            self.used
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                    u.checked_add(bytes).filter(|s| *s <= self.limit)
                })
                .is_ok()
        }

        fn grow(&self, bytes: usize) {
            self.used.fetch_add(bytes, Ordering::Relaxed);
        }

        fn shrink(&self, bytes: usize) {
            self.used.fetch_sub(bytes, Ordering::Relaxed);
        }
    }
}
