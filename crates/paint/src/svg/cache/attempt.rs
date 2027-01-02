//! What the bands of a raster on several threads (`raster/bands.rs`, ADR
//! 0082) use of the caches and make for them, until the raster counts.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use swb_hash::{HashMap, HashSet};
use tiny_skia::Pixmap;

use super::{Entry, Found, FrameBudget, Key, MAX_PER_IMAGE, State, VectorCache};
use crate::reduce;

/// What the bands of a raster on several threads (`raster/bands.rs`) use of
/// the caches, and the renderings and image levels that they made. The caches
/// get them only when the raster counts ([`FrameBudget::absorb`]): a raster
/// that starts again on one thread then finds the caches as they were, and so
/// draws what it would have drawn without the bands.
#[derive(Debug, Default)]
pub(crate) struct Attempt {
    caches: Mutex<HashMap<usize, Staged>>,
    pub(super) levels: Arc<reduce::Attempt>,
}

/// What an [`Attempt`] has of one cache (by the address of its state).
#[derive(Debug)]
struct Staged {
    cache: Arc<Mutex<State>>,
    /// The new renderings.
    made: HashMap<Key, Arc<Pixmap>>,
    /// The bytes of `made`.
    bytes: usize,
    /// The renderings of the cache that the bands drew.
    used: HashSet<Key>,
}

impl Attempt {
    fn lock(&self) -> MutexGuard<'_, HashMap<usize, Staged>> {
        self.caches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True if one thread would have made the same renderings in whatever
    /// order it drew: it then uses at most [`MAX_PER_IMAGE`] sizes of each
    /// image that has a new one. `frame` is the frame of the raster.
    pub(super) fn is_exact(&self, frame: u64) -> bool {
        self.lock().values().all(|staged| {
            let state = staged.cache.lock().unwrap_or_else(PoisonError::into_inner);
            staged
                .made
                .keys()
                .all(|k| staged.sizes(&state, k.image, frame) <= MAX_PER_IMAGE)
        })
    }

    /// Gives the caches what the bands of `frame` made and used, in the order
    /// of the keys: what a full cache drops later does not depend on the
    /// threads.
    pub(super) fn publish(&self, frame: u64) {
        for (_, staged) in self.lock().drain() {
            let mut state = staged.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let mut used: Vec<_> = staged.used.into_iter().collect();
            used.sort_unstable();
            for key in &used {
                state.touch(key, frame);
            }
            let mut made: Vec<_> = staged.made.into_iter().collect();
            made.sort_unstable_by_key(|(key, _)| *key);
            for (key, pixmap) in made {
                state.insert(key, pixmap, frame);
            }
        }
        self.levels.publish();
    }
}

impl Staged {
    /// The number of renderings of `image` that the raster of `frame` uses;
    /// `state` is that of the cache.
    fn sizes(&self, state: &State, image: u64, frame: u64) -> usize {
        let used = |(k, e): &(&Key, &Entry)| {
            k.image == image && (e.frame == frame || self.used.contains(*k))
        };
        let made = self.made.keys().filter(|k| k.image == image);
        state.entries.iter().filter(used).count() + made.count()
    }
}

impl VectorCache {
    /// [`VectorCache::find`] for a band of `attempt`. The cache does not
    /// change. With too many sizes of the image the raster starts again on
    /// one thread, and the band draws nothing.
    pub(super) fn find_for_band(
        &self,
        attempt: &Attempt,
        key: Key,
        frame: &mut FrameBudget,
    ) -> Found {
        let mut caches = attempt.lock();
        let staged = self.staged(&mut caches);
        let state = self.lock();
        if let Some(entry) = state.entries.get(&key) {
            staged.used.insert(key);
            return Found::Use(Some(Arc::clone(&entry.pixmap)));
        }
        if let Some(pixmap) = staged.made.get(&key) {
            frame.borrowed = frame.borrowed.saturating_add(1);
            return Found::Use(Some(Arc::clone(pixmap)));
        }
        if staged.sizes(&state, key.image, frame.frame) >= MAX_PER_IMAGE {
            frame.inexact = frame.inexact.saturating_add(1);
            return Found::Use(None);
        }
        Found::Make
    }

    /// Keeps a rendering of a band for the other bands of `attempt`. Without
    /// room for it in the cache, one thread would drop renderings in the
    /// order of its draws: the raster starts again there.
    pub(super) fn stage(
        &self,
        attempt: &Attempt,
        key: Key,
        pixmap: &Arc<Pixmap>,
        frame: &mut FrameBudget,
    ) {
        let mut caches = attempt.lock();
        let staged = self.staged(&mut caches);
        let state = self.lock();
        let bytes = pixmap.data().len();
        if state.bytes + staged.bytes + bytes > state.budget_bytes
            || state.entries.len() + staged.made.len() >= state.max_entries
        {
            frame.inexact = frame.inexact.saturating_add(1);
            return;
        }
        staged.bytes += bytes;
        staged.made.insert(key, Arc::clone(pixmap));
    }

    /// What an attempt has of this cache.
    fn staged<'a>(&self, caches: &'a mut HashMap<usize, Staged>) -> &'a mut Staged {
        caches
            .entry(Arc::as_ptr(&self.state) as usize)
            .or_insert_with(|| Staged {
                cache: Arc::clone(&self.state),
                made: HashMap::default(),
                bytes: 0,
                used: HashSet::default(),
            })
    }
}
