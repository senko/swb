//! Renderings of SVG images at the sizes they are drawn at, with a memory
//! budget, and the rendering budget of one frame.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use swb_hash::{HashMap, HashSet};
use tiny_skia::{IntSize, Pixmap};

use super::{MAX_FRAME_WORK, SvgImage};
use crate::reduce::{self, ReduceBudget};

/// The memory budget of a cache: the bytes of all pixmaps.
const BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// The maximum number of renderings in a cache.
const MAX_ENTRIES: usize = 1024;

/// The maximum number of renderings of one image that one frame uses;
/// other sizes reuse the closest one.
const MAX_PER_IMAGE: usize = 16;

/// Vector images rendered at the sizes they were drawn at, so that a
/// repaint (for example a scroll) does not render them again.
///
/// The cache never holds more than its memory budget and entry limit. To
/// make room, it drops the least recently used renderings that the current
/// frame has not used yet. If that is not enough (the frame uses them
/// all), or a rendering is larger than the whole budget, the new rendering
/// is drawn but not kept. A dropped rendering that the same frame needs
/// again is rendered again, within the frame's budget.
///
/// The cache is shared through `&self` (the rasterizer gets its images by
/// reference), so it locks a mutex.
#[derive(Debug)]
pub struct VectorCache {
    /// Shared with an [`Attempt`] that made renderings for the cache.
    state: Arc<Mutex<State>>,
    /// Held while a rendering is made, one for each group of keys: the
    /// threads of a raster do not make the same rendering twice.
    making: [Mutex<()>; 8],
}

impl Default for VectorCache {
    fn default() -> Self {
        Self::with_limits(BUDGET_BYTES, MAX_ENTRIES)
    }
}

#[derive(Debug)]
struct State {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    /// Counts lookups, for the least recently used order.
    clock: u64,
    budget_bytes: usize,
    max_entries: usize,
}

/// The number of the next frame. It is unique among all caches, because one
/// rasterization of a page with frames uses several caches with the budget
/// of one.
static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);

/// An image, the pixel size and the concrete object size in CSS px (as
/// bits). The same pixel size can belong to different concrete sizes: an
/// image without `viewBox` is not scaled with the device pixel ratio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Key {
    image: u64,
    width: u32,
    height: u32,
    concrete: (u32, u32),
}

#[derive(Debug)]
struct Entry {
    pixmap: Arc<Pixmap>,
    last_use: u64,
    /// The last frame that used the rendering.
    frame: u64,
}

/// What the bands of a raster on several threads (`raster/bands.rs`) use of
/// the caches, and the renderings and image levels that they made. The caches
/// get them only when the raster counts ([`FrameBudget::absorb`]): a raster
/// that starts again on one thread then finds the caches as they were, and so
/// draws what it would have drawn without the bands.
#[derive(Debug, Default)]
pub(crate) struct Attempt {
    caches: Mutex<HashMap<usize, Staged>>,
    levels: Arc<reduce::Attempt>,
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
    fn is_exact(&self, frame: u64) -> bool {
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
    fn publish(&self, frame: u64) {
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

/// What one frame (one `rasterize` call) may still render. A new rendering
/// whose estimated work does not fit in the rest of [`MAX_FRAME_WORK`] is
/// skipped: the image is drawn from the closest cached rendering of it
/// (scaled), or not at all, until a later repaint has the budget for it.
#[derive(Debug)]
pub(crate) struct FrameBudget {
    /// What the frame may still average for reduced image levels.
    pub(crate) reduce: ReduceBudget,
    work: f64,
    frame: u64,
    skipped: bool,
    /// The renderings that the frame drew from another size or left out
    /// (skips and the fallback of more than [`MAX_PER_IMAGE`] sizes): a
    /// raster cache keeps no entry whose content raised it.
    inexact: u32,
    /// What the bands of the raster use and make; `None` on one thread.
    attempt: Option<Arc<Attempt>>,
    /// How often this band drew a rendering that the bands made.
    borrowed: u32,
}

impl FrameBudget {
    /// The budget of a new frame.
    pub(crate) fn new() -> Self {
        FrameBudget {
            reduce: ReduceBudget::new(),
            work: MAX_FRAME_WORK,
            frame: NEXT_FRAME.fetch_add(1, Ordering::Relaxed),
            skipped: false,
            inexact: 0,
            attempt: None,
            borrowed: 0,
        }
    }

    /// The budget of one band of the raster `attempt` on several threads: all
    /// that the frame has left, for the same frame.
    pub(crate) fn of_band(&self, attempt: &Arc<Attempt>) -> Self {
        FrameBudget {
            reduce: self.reduce.of_band(&attempt.levels),
            work: self.work,
            frame: self.frame,
            skipped: false,
            inexact: 0,
            attempt: Some(Arc::clone(attempt)),
            borrowed: 0,
        }
    }

    /// Takes what the bands of `attempt` used (each from
    /// [`FrameBudget::of_band`]) from the budget, and gives the caches what
    /// they made. False if they left something out, used more than the budget
    /// has, or if one thread can draw something else: the budget and the
    /// caches are then as before.
    pub(crate) fn absorb<'a>(
        &mut self,
        attempt: &Attempt,
        bands: impl Iterator<Item = &'a FrameBudget>,
    ) -> bool {
        let (mut work, mut pixels, mut exact) = (0.0, 0_u64, true);
        for band in bands {
            work += self.work - band.work;
            pixels = pixels.saturating_add(self.reduce.left() - band.reduce.left());
            exact &= band.inexact() == 0 && !band.skipped && !band.reduce.skipped();
        }
        let fits = exact && work <= self.work && pixels <= self.reduce.left();
        let fits = fits && attempt.is_exact(self.frame);
        if fits {
            attempt.publish(self.frame);
            self.work -= work;
            self.reduce.use_up(pixels);
        }
        fits
    }

    /// How many renderings the frame (or its level reductions) drew from
    /// another size or left out so far.
    pub(crate) fn inexact(&self) -> u32 {
        self.inexact.saturating_add(self.reduce.skips())
    }

    /// True if the frame skipped a rendering.
    pub(crate) fn skipped(&self) -> bool {
        self.skipped
    }

    /// The rendering work that the frame may still do, the pixels it may
    /// still reduce, and how often it drew what another band of its raster
    /// paid for: a raster cache keeps no entry whose content changed one of
    /// them (`raster/cache.rs`).
    pub(crate) fn left(&self) -> (f64, u64, u32) {
        let borrowed = self.borrowed.saturating_add(self.reduce.borrowed());
        (self.work, self.reduce.left(), borrowed)
    }

    /// Takes `work` from the budget, or records a skipped rendering and
    /// returns false if the budget does not have it.
    pub(crate) fn take(&mut self, work: f64) -> bool {
        if work <= self.work {
            self.work -= work;
            true
        } else {
            self.skipped = true;
            self.inexact = self.inexact.saturating_add(1);
            false
        }
    }
}

/// What [`VectorCache::find`] says.
enum Found {
    /// Draw this rendering (`None`: nothing).
    Use(Option<Arc<Pixmap>>),
    /// The rendering must be made.
    Make,
}

impl VectorCache {
    fn with_limits(budget_bytes: usize, max_entries: usize) -> Self {
        VectorCache {
            state: Arc::new(Mutex::new(State {
                entries: HashMap::default(),
                bytes: 0,
                clock: 0,
                budget_bytes,
                max_entries,
            })),
            making: std::array::from_fn(|_| Mutex::new(())),
        }
    }

    /// The rendering of `image` into `size` pixels for a concrete object
    /// size of `concrete` CSS px: from the cache, rendered now within the
    /// frame's budget, or else the closest cached rendering of the image.
    pub(crate) fn get(
        &self,
        image: &SvgImage,
        size: IntSize,
        concrete: (f32, f32),
        frame: &mut FrameBudget,
    ) -> Option<Arc<Pixmap>> {
        let key = Key {
            image: image.id(),
            width: size.width(),
            height: size.height(),
            concrete: (concrete.0.to_bits(), concrete.1.to_bits()),
        };
        if let Found::Use(pixmap) = self.find(key, frame) {
            return pixmap;
        }
        // Render without the lock of the cache, but with one that the other
        // threads of the raster that want the same rendering wait for.
        let shard = (key.image as usize ^ key.width as usize) % self.making.len();
        let _making = self
            .making
            .get(shard)
            .map(|m| m.lock().unwrap_or_else(PoisonError::into_inner));
        if let Found::Use(pixmap) = self.find(key, frame) {
            return pixmap;
        }
        if !frame.take(image.render_work(size, concrete)) {
            if frame.attempt.is_some() {
                // The raster starts again on one thread, which must find the
                // cache as it was.
                return None;
            }
            return self.lock().closest(key, frame.frame);
        }
        let pixmap = Arc::new(image.render(size, concrete)?);
        match frame.attempt.clone() {
            None => self.lock().insert(key, Arc::clone(&pixmap), frame.frame),
            Some(attempt) => self.stage(&attempt, key, &pixmap, frame),
        }
        Some(pixmap)
    }

    /// The kept rendering of `key` for `frame`, or the closest one if the
    /// frame uses too many sizes of the image.
    fn find(&self, key: Key, frame: &mut FrameBudget) -> Found {
        if let Some(attempt) = frame.attempt.clone() {
            return self.find_for_band(&attempt, key, frame);
        }
        let mut state = self.lock();
        if let Some(pixmap) = state.touch(&key, frame.frame) {
            return Found::Use(Some(pixmap));
        }
        let used = state
            .entries
            .iter()
            .filter(|(k, e)| k.image == key.image && e.frame == frame.frame)
            .count();
        if used >= MAX_PER_IMAGE {
            frame.inexact = frame.inexact.saturating_add(1);
            return Found::Use(state.closest(key, frame.frame));
        }
        Found::Make
    }

    /// [`VectorCache::find`] for a band of `attempt`. The cache does not
    /// change. With too many sizes of the image the raster starts again on
    /// one thread, and the band draws nothing.
    fn find_for_band(&self, attempt: &Attempt, key: Key, frame: &mut FrameBudget) -> Found {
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
    fn stage(&self, attempt: &Attempt, key: Key, pixmap: &Arc<Pixmap>, frame: &mut FrameBudget) {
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

    /// The number of renderings and their bytes.
    #[cfg(test)]
    fn usage(&self) -> (usize, usize) {
        let state = self.lock();
        (state.entries.len(), state.bytes)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent if a holder panicked: every update
        // completes before the guard is dropped.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Marks the rendering of `key` as used by `frame`, and gives it.
    fn touch(&mut self, key: &Key, frame: u64) -> Option<Arc<Pixmap>> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        entry.last_use = self.clock;
        entry.frame = frame;
        Some(Arc::clone(&entry.pixmap))
    }

    /// Keeps a rendering, dropping the least recently used ones that the
    /// current frame has not used. If that is not enough, the rendering is
    /// not kept.
    fn insert(&mut self, key: Key, pixmap: Arc<Pixmap>, frame: u64) {
        let bytes = pixmap.data().len();
        if bytes > self.budget_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.pixmap.data().len();
        }
        while self.bytes + bytes > self.budget_bytes || self.entries.len() >= self.max_entries {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.frame != frame)
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| *key)
            else {
                return;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.pixmap.data().len();
            }
        }
        self.clock += 1;
        self.bytes += bytes;
        let entry = Entry {
            pixmap,
            last_use: self.clock,
            frame,
        };
        self.entries.insert(key, entry);
    }

    /// The cached rendering of the image of `key` whose size is closest to
    /// the key's: the smallest `|ln(w / w')| + |ln(h / h')|`, so the aspect
    /// ratio counts; ties go to the smallest key. It counts as used by
    /// `frame`.
    fn closest(&mut self, key: Key, frame: u64) -> Option<Arc<Pixmap>> {
        let axis = |a: u32, b: u32| (f64::from(a).ln() - f64::from(b).ln()).abs();
        let distance = |k: &Key| axis(k.width, key.width) + axis(k.height, key.height);
        let (_, entry) = self
            .entries
            .iter_mut()
            .filter(|(k, _)| k.image == key.image)
            .min_by(|(a, _), (b, _)| distance(a).total_cmp(&distance(b)).then(a.cmp(b)))?;
        entry.last_use = self.clock;
        entry.frame = frame;
        Some(Arc::clone(&entry.pixmap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> SvgImage {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">
            <rect width="1" height="1" fill="red"/></svg>"#;
        super::super::decode(svg).unwrap()
    }

    fn size(w: u32, h: u32) -> IntSize {
        IntSize::from_wh(w, h).unwrap()
    }

    #[test]
    fn renders_once_per_size() {
        let cache = VectorCache::default();
        let image = image();
        let mut frame = FrameBudget::new();
        let a = cache
            .get(&image, size(10, 10), (10.0, 10.0), &mut frame)
            .unwrap();
        let b = cache
            .get(&image, size(10, 10), (10.0, 10.0), &mut frame)
            .unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let c = cache
            .get(&image, size(20, 20), (10.0, 10.0), &mut frame)
            .unwrap();
        assert_eq!((c.width(), c.height()), (20, 20));
        assert_eq!(cache.usage(), (2, (100 + 400) * 4));
        assert!(!frame.skipped());
    }

    #[test]
    fn drops_the_least_recently_used_renderings() {
        // Room for two 10x10 renderings.
        let cache = VectorCache::with_limits(800, 100);
        let image = image();
        let get = |concrete: f32| {
            let mut frame = FrameBudget::new();
            cache.get(&image, size(10, 10), (concrete, concrete), &mut frame)
        };
        let first = get(1.0).unwrap();
        get(2.0);
        // Use the first again, so the second is the oldest.
        get(1.0);
        get(3.0);
        assert_eq!(cache.usage(), (2, 800));
        let again = get(1.0).unwrap();
        assert!(
            Arc::ptr_eq(&first, &again),
            "the recently used rendering stays"
        );
        // Too large for the budget: rendered, not kept.
        let mut frame = FrameBudget::new();
        let large = cache
            .get(&image, size(20, 20), (1.0, 1.0), &mut frame)
            .unwrap();
        assert_eq!(large.width(), 20);
        assert_eq!(cache.usage(), (2, 800));
    }

    #[test]
    fn limits_the_number_of_renderings() {
        let cache = VectorCache::with_limits(usize::MAX, 3);
        let image = image();
        for i in 0..10 {
            let mut frame = FrameBudget::new();
            cache.get(&image, size(1, 1), (i as f32, 1.0), &mut frame);
        }
        assert_eq!(cache.usage().0, 3);
    }

    #[test]
    fn one_frame_renders_few_sizes_of_one_image() {
        // 200 widths of one image in one frame: at most MAX_PER_IMAGE
        // renderings; the others reuse the closest.
        let cache = VectorCache::default();
        let image = image();
        let mut frame = FrameBudget::new();
        for width in 1..=200 {
            let pixmap = cache.get(&image, size(width, 10), (width as f32, 10.0), &mut frame);
            assert!(pixmap.is_some());
        }
        assert_eq!(cache.usage().0, MAX_PER_IMAGE);
        // The next frame renders sizes it has not used yet.
        let mut next = FrameBudget::new();
        cache.get(&image, size(300, 10), (300.0, 10.0), &mut next);
        assert_eq!(cache.usage().0, MAX_PER_IMAGE + 1);
    }

    #[test]
    fn the_frame_budget_stops_rendering() {
        let cache = VectorCache::default();
        let image = image();
        let mut frame = FrameBudget::new();
        cache.get(&image, size(10, 10), (10.0, 10.0), &mut frame);
        assert!(!frame.skipped());
        frame.work = 0.0;
        // Out of budget: the closest rendering, and the frame records the skip.
        let closest = cache
            .get(&image, size(40, 40), (40.0, 40.0), &mut frame)
            .unwrap();
        assert_eq!(closest.width(), 10);
        assert!(frame.skipped());
        assert_eq!(cache.usage().0, 1);
    }

    #[test]
    fn the_cache_gets_what_bands_made_only_when_the_raster_counts() {
        let cache = VectorCache::default();
        let image = image();
        let draw = |width: u32, frame: &mut FrameBudget| {
            cache.get(&image, size(width, 10), (width as f32, 10.0), frame)
        };
        // A rendering of an earlier frame.
        draw(1, &mut FrameBudget::new());
        let mut frame = FrameBudget::new();
        let attempt = Arc::default();
        let (mut a, mut b) = (frame.of_band(&attempt), frame.of_band(&attempt));
        let made = draw(2, &mut a).unwrap();
        // The other band gets the same one, and knows that it did not pay.
        let before = b.left();
        draw(1, &mut b);
        assert_eq!(b.left(), before);
        assert!(Arc::ptr_eq(&made, &draw(2, &mut b).unwrap()));
        assert_ne!(b.left(), before);
        assert_eq!(cache.usage().0, 1);
        // An attempt that fails leaves nothing.
        drop((attempt, a, b));
        assert_eq!(cache.usage().0, 1);
        let attempt = Arc::default();
        let mut a = frame.of_band(&attempt);
        draw(2, &mut a);
        let work = frame.left().0;
        assert!(frame.absorb(&attempt, [&a].into_iter()));
        assert!(frame.left().0 < work);
        assert_eq!(cache.usage().0, 2);
    }

    #[test]
    fn one_thread_decides_about_too_many_sizes() {
        // 16 kept sizes and a new one: whether one thread renders the new one
        // depends on the order of the draws.
        let cache = VectorCache::default();
        let image = image();
        let draw = |width: usize, frame: &mut FrameBudget| {
            let width = width as u32;
            cache.get(&image, size(width, 10), (width as f32, 10.0), frame)
        };
        let mut first = FrameBudget::new();
        for width in 1..=MAX_PER_IMAGE {
            draw(width, &mut first);
        }
        for (new, fits) in [(99, false), (1, true)] {
            let mut frame = FrameBudget::new();
            let attempt = Arc::default();
            let mut band = frame.of_band(&attempt);
            draw(new, &mut band);
            for width in 1..=MAX_PER_IMAGE {
                assert!(draw(width, &mut band).is_some());
            }
            assert_eq!(frame.absorb(&attempt, [&band].into_iter()), fits);
            assert_eq!(cache.usage().0, MAX_PER_IMAGE);
        }
    }

    #[test]
    fn a_band_drops_no_rendering() {
        let cache = VectorCache::with_limits(usize::MAX, 2);
        let image = image();
        for width in [1, 2] {
            let mut frame = FrameBudget::new();
            cache.get(&image, size(width, 1), (1.0, 1.0), &mut frame);
        }
        let mut frame = FrameBudget::new();
        let attempt = Arc::default();
        let mut band = frame.of_band(&attempt);
        assert!(
            cache
                .get(&image, size(3, 1), (1.0, 1.0), &mut band)
                .is_some()
        );
        assert!(!frame.absorb(&attempt, [&band].into_iter()));
        assert!(
            cache
                .get(&image, size(1, 1), (1.0, 1.0), &mut band)
                .is_some()
        );
        assert_eq!(cache.usage().0, 2);
    }
}
