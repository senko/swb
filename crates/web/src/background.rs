//! [`Background`]: a few threads that do work ahead of a page (ADR 0081): the parses of fetched
//! scripts and style sheets.
//!
//! The work is a function without access to the page; its result goes into a [`BackgroundResult`], which the
//! page holds. When the page needs the result it calls [`BackgroundResult::take`], and one of three things
//! holds:
//!
//! - the work has finished: the page gets the result;
//! - it runs: the page waits for it;
//! - it has not started: the page gets [`Taken::NotStarted`] and does the work itself, so a long
//!   queue never delays it.
//!
//! So the page does the same things in the same order with and without the threads, at the same
//! virtual time.
//!
//! Bounds. All pages of a process share one pool of at most [`MAX_THREADS`] threads (one less than
//! the machine has processors: with one processor no work starts here). A thread ends when it had
//! nothing to do for [`IDLE_TIME`]. Work starts only while the results that wait, and the
//! estimates for those in work, are below [`MAX_WAITING_BYTES`]; the rest stays in the queue, where
//! the pages take it. A work that is larger than the bound runs when nothing else counts. A result
//! that no page took for [`RESULT_TIME`] goes, and its page does the work itself if it ever needs
//! it: so results that a page never takes do not hold the bound for the life of the page. A dropped
//! [`BackgroundResult`] (its page closed) removes its work from the queue, or drops the result. The work
//! itself cannot be interrupted, so its owner bounds its size. A panic ends neither the thread nor
//! the process: the page gets [`Taken::Failed`].

use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

/// The most threads of a process.
const MAX_THREADS: usize = 3;

/// How long a thread waits for work before it ends: a page that is idle keeps
/// no thread. Chosen and not measured.
const IDLE_TIME: Duration = Duration::from_secs(2);

/// The bytes of waiting results above which no new work starts. It bounds the
/// memory of results that no page has taken yet; 32 to 256 MiB were measured on
/// page loads (M30 step 5): more was a little faster, 128 was chosen.
const MAX_WAITING_BYTES: usize = 128 << 20;

/// How long a result waits for its page: a result that no page takes (a
/// module that is preloaded and never imported) holds its memory no longer
/// (ADR 0081 section 4). Chosen and not measured.
const RESULT_TIME: Duration = Duration::from_secs(10);

/// The stack of a thread: that of a page thread, for the recursion budget of the parsers.
const STACK: usize = 16 << 20;

/// What a page gets from [`BackgroundResult::take`].
#[derive(Debug, PartialEq, Eq)]
pub enum Taken<T> {
    /// The result.
    Ready(T),
    /// No thread has begun the work, and none will: the page does it.
    NotStarted,
    /// The work panicked.
    Failed,
}

/// Starts work on the threads of the process, or not (the module comment).
#[derive(Clone, Debug)]
pub struct Background {
    mode: Mode,
}

#[derive(Clone, Debug)]
enum Mode {
    Off,
    Pool(Arc<Pool>),
    Fixed(Stage),
}

/// Where the work of a [`Background::fixed`] is when the page takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Finished.
    Finished,
    /// Started; it goes on when the page waits for it.
    Running,
    /// In the queue.
    NotStarted,
    /// It panicked.
    Panicked,
}

impl Background {
    /// The threads that all pages of the process share.
    pub fn shared() -> Background {
        static SHARED: OnceLock<Background> = OnceLock::new();
        SHARED
            .get_or_init(|| {
                let processors = std::thread::available_parallelism().map_or(1, usize::from);
                match processors.saturating_sub(1).min(MAX_THREADS) {
                    0 => Background::off(),
                    threads => {
                        Background::with_pool(Pool::new(threads, MAX_WAITING_BYTES, RESULT_TIME))
                    }
                }
            })
            .clone()
    }

    /// Starts nothing: the page does all work itself.
    pub fn off() -> Background {
        Background { mode: Mode::Off }
    }

    /// For tests: each work is at `stage` when its page takes it.
    pub fn fixed(stage: Stage) -> Background {
        Background {
            mode: Mode::Fixed(stage),
        }
    }

    fn with_pool(pool: Pool) -> Background {
        Background {
            mode: Mode::Pool(Arc::new(pool)),
        }
    }

    /// True if [`Background::start`] starts nothing.
    pub fn is_off(&self) -> bool {
        matches!(self.mode, Mode::Off)
    }

    /// Queues `work`, whose result has about `estimate` bytes before it is there and `size` of it
    /// after. `None`: the page does the work itself.
    pub fn start<T: Send + 'static>(
        &self,
        estimate: usize,
        size: fn(&T) -> usize,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<BackgroundResult<T>> {
        let (pool, stage) = match &self.mode {
            Mode::Off => return None,
            Mode::Pool(pool) => (Some(Arc::clone(pool)), None),
            Mode::Fixed(stage) => (None, Some(*stage)),
        };
        let slot = Arc::new(Slot {
            state: Mutex::new(State::Queued(Box::new(work))),
            changed: Condvar::new(),
            estimate,
            size,
            pool,
        });
        match (&slot.pool, stage) {
            (Some(pool), _) => Pool::push(pool, Arc::clone(&slot) as Arc<dyn Work>),
            (None, Some(stage)) => slot.bring_to(stage),
            (None, None) => {}
        }
        Some(BackgroundResult { slot })
    }
}

/// The result of background work, for the page that started it. Dropping it cancels the work.
pub struct BackgroundResult<T: Send + 'static> {
    slot: Arc<Slot<T>>,
}

impl<T: Send + 'static> std::fmt::Debug for BackgroundResult<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackgroundResult")
    }
}

impl<T: Send + 'static> BackgroundResult<T> {
    /// The result, for which it waits if a thread is at work; or the work falls to the page.
    pub fn take(self) -> Taken<T> {
        self.slot.take()
    }
}

impl<T: Send + 'static> Drop for BackgroundResult<T> {
    fn drop(&mut self) {
        self.slot.cancel();
    }
}

/// Where the work is.
enum State<T> {
    Queued(Box<dyn FnOnce() -> T + Send>),
    /// A thread does it. `wanted`: the page waits for it, or dropped it.
    Running {
        wanted: bool,
        cancelled: bool,
    },
    /// The result and the bytes that count for it.
    Finished(T, usize),
    Panicked,
    /// The page took the result or the work, or dropped the handle.
    Gone,
}

/// The place of a work and its result.
struct Slot<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
    estimate: usize,
    size: fn(&T) -> usize,
    /// The pool that counts the bytes.
    pool: Option<Arc<Pool>>,
}

/// A work in the queue of a pool.
trait Work: Send + Sync {
    /// The bytes to count when it starts; `None` if it is gone.
    fn estimate(&self) -> Option<usize>;
    /// Does the work, for which the pool counted the estimate.
    fn run(&self);
    /// Drops the result, if it still waits: the page does the work.
    fn expire(&self);
}

impl<T: Send> Slot<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the bytes that the pool counts for this work.
    fn count(&self, old: usize, new: usize) {
        if let Some(pool) = &self.pool {
            Pool::count(pool, old, new);
        }
    }

    /// Marks the work as running and returns it.
    fn begin(&self) -> Option<Box<dyn FnOnce() -> T + Send>> {
        let mut state = self.state();
        let running = State::Running {
            wanted: false,
            cancelled: false,
        };
        match std::mem::replace(&mut *state, running) {
            State::Queued(work) => Some(work),
            other => {
                *state = other;
                None
            }
        }
    }

    /// Runs the begun `work` and puts its result into the slot.
    fn finish(&self, work: Box<dyn FnOnce() -> T + Send>) {
        // The work owns all that it touches, so a panic leaves nothing half done.
        let result = panic::catch_unwind(AssertUnwindSafe(work)).ok();
        let bytes = result.as_ref().map_or(0, self.size);
        // Before the page can take the result and give the bytes back.
        self.count(self.estimate, bytes);
        let unwanted = {
            let mut state = self.state();
            let cancelled = matches!(
                *state,
                State::Running {
                    cancelled: true,
                    ..
                }
            );
            let (next, unwanted) = match result {
                Some(value) if !cancelled => (State::Finished(value, bytes), None),
                Some(value) => (State::Gone, Some(value)),
                None => (State::Panicked, None),
            };
            *state = next;
            unwanted
        };
        self.changed.notify_all();
        if let Some(value) = unwanted {
            drop(value);
            self.count(bytes, 0);
        }
    }

    fn take(&self) -> Taken<T> {
        let mut state = self.state();
        loop {
            match std::mem::replace(&mut *state, State::Gone) {
                State::Running { cancelled, .. } => {
                    *state = State::Running {
                        wanted: true,
                        cancelled,
                    };
                    self.changed.notify_all();
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                State::Finished(value, bytes) => {
                    drop(state);
                    self.count(bytes, 0);
                    return Taken::Ready(value);
                }
                State::Panicked => return Taken::Failed,
                State::Queued(_) | State::Gone => return Taken::NotStarted,
            }
        }
    }

    fn cancel(&self) {
        let mut state = self.state();
        match std::mem::replace(&mut *state, State::Gone) {
            State::Running { .. } => {
                *state = State::Running {
                    wanted: true,
                    cancelled: true,
                };
                drop(state);
                self.changed.notify_all();
            }
            State::Finished(value, bytes) => {
                drop(state);
                drop(value);
                self.count(bytes, 0);
            }
            old => {
                drop(state);
                drop(old);
            }
        }
    }

    /// Waits until the page waits for the running work.
    fn wait_until_wanted(&self) {
        let mut state = self.state();
        while matches!(*state, State::Running { wanted: false, .. }) {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl<T: Send + 'static> Slot<T> {
    /// Brings the work of a [`Background::fixed`] to `stage`, on a thread of its own.
    fn bring_to(self: &Arc<Self>, stage: Stage) {
        if stage == Stage::Panicked {
            *self.state() = State::Panicked;
        }
        if !matches!(stage, Stage::Finished | Stage::Running) {
            return;
        }
        let Some(work) = self.begin() else {
            return;
        };
        let slot = Arc::clone(self);
        let thread = std::thread::Builder::new()
            .name("swb-background-test".to_owned())
            .stack_size(STACK)
            .spawn(move || {
                if stage == Stage::Running {
                    slot.wait_until_wanted();
                }
                slot.finish(work);
            });
        match thread {
            Ok(thread) if stage == Stage::Finished => {
                let _ = thread.join();
            }
            Ok(_) => {}
            // The work is lost with its thread.
            Err(_) => *self.state() = State::Gone,
        }
    }
}

impl<T: Send> Work for Slot<T> {
    fn estimate(&self) -> Option<usize> {
        matches!(*self.state(), State::Queued(_)).then_some(self.estimate)
    }

    fn run(&self) {
        match self.begin() {
            Some(work) => self.finish(work),
            None => self.count(self.estimate, 0),
        }
    }

    fn expire(&self) {
        let mut state = self.state();
        match std::mem::replace(&mut *state, State::Gone) {
            State::Finished(value, bytes) => {
                drop(state);
                drop(value);
                self.count(bytes, 0);
            }
            other => *state = other,
        }
    }
}

/// The threads and their queue.
struct Pool {
    shared: Mutex<PoolState>,
    /// New work, or bytes that became free.
    wake: Condvar,
    max_threads: usize,
    max_bytes: usize,
    /// How long a result waits.
    result_time: Duration,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Arc<dyn Work>>,
    /// The threads, and those of them that wait.
    threads: usize,
    idle: usize,
    /// The bytes of the results that wait and the estimates of the work that runs.
    bytes: usize,
    /// The finished work, whose pages may not have taken the results yet, with the time of its end.
    finished: VecDeque<(Instant, Weak<dyn Work>)>,
}

impl PoolState {
    /// Whether a result still waits for its page. Forgets the work that its page has dropped or
    /// taken.
    fn has_results(&mut self) -> bool {
        self.finished.retain(|(_, work)| work.strong_count() > 0);
        !self.finished.is_empty()
    }
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("max_threads", &self.max_threads)
            .finish_non_exhaustive()
    }
}

impl Pool {
    fn new(max_threads: usize, max_bytes: usize, result_time: Duration) -> Pool {
        Pool {
            shared: Mutex::default(),
            wake: Condvar::new(),
            max_threads,
            max_bytes,
            result_time,
        }
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts `new` bytes in the place of `old`.
    fn count(pool: &Arc<Pool>, old: usize, new: usize) {
        let mut shared = pool.lock();
        shared.bytes = shared.bytes.saturating_sub(old).saturating_add(new);
        if new < old {
            Pool::wake(pool, shared);
        }
    }

    /// Puts `work` at the end of the queue.
    fn push(pool: &Arc<Pool>, work: Arc<dyn Work>) {
        let mut shared = pool.lock();
        shared.queue.push_back(work);
        Pool::wake(pool, shared);
    }

    /// Sends a thread to the queue: one that waits, and a new one if more work waits than threads.
    fn wake(pool: &Arc<Pool>, mut shared: MutexGuard<'_, PoolState>) {
        if shared.queue.is_empty() {
            return;
        }
        let new = shared.queue.len() > shared.idle && shared.threads < pool.max_threads;
        shared.threads += usize::from(new);
        drop(shared);
        pool.wake.notify_one();
        if !new {
            return;
        }
        let own = Arc::clone(pool);
        let spawned = std::thread::Builder::new()
            .name("swb-background".to_owned())
            .stack_size(STACK)
            .spawn(move || own.run());
        if let Err(error) = spawned {
            // The pages take the work out of the queue.
            log::warn!("no thread for background work: {error}");
            pool.lock().threads -= 1;
        }
    }

    /// The loop of a thread. The last one stays while results wait, for the end of their time.
    fn run(&self) {
        let mut shared = self.lock();
        let mut waited = false;
        loop {
            let old = self.expired(&mut shared);
            if !old.is_empty() {
                // Without the lock: the results give their bytes back.
                drop(shared);
                for work in old {
                    work.expire();
                }
                shared = self.lock();
            }
            if let Some(work) = self.next(&mut shared) {
                drop(shared);
                work.run();
                let end = (Instant::now(), Arc::downgrade(&work));
                drop(work);
                shared = self.lock();
                shared.finished.push_back(end);
                waited = false;
            } else if waited && !(shared.idle == 0 && shared.has_results()) {
                shared.threads -= 1;
                return;
            } else {
                shared.idle += 1;
                let (guard, result) = self
                    .wake
                    .wait_timeout(shared, IDLE_TIME.min(self.result_time))
                    .unwrap_or_else(PoisonError::into_inner);
                shared = guard;
                shared.idle -= 1;
                waited = result.timed_out();
            }
        }
    }

    /// The finished work whose result waited for too long.
    fn expired(&self, shared: &mut PoolState) -> Vec<Arc<dyn Work>> {
        let now = Instant::now();
        let mut old = Vec::new();
        while let Some((end, work)) = shared.finished.front() {
            let work = work.upgrade();
            if work.is_some() && now.duration_since(*end) < self.result_time {
                break;
            }
            old.extend(work);
            shared.finished.pop_front();
        }
        old
    }

    /// The next work that has room, with its estimate counted.
    fn next(&self, shared: &mut PoolState) -> Option<Arc<dyn Work>> {
        loop {
            let Some(estimate) = shared.queue.front()?.estimate() else {
                shared.queue.pop_front();
                continue;
            };
            // One work always has room.
            if shared.bytes > 0 && shared.bytes.saturating_add(estimate) > self.max_bytes {
                return None;
            }
            shared.bytes = shared.bytes.saturating_add(estimate);
            return shared.queue.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// A pool of one thread for `max_bytes`, and the pool itself.
    fn one_thread(max_bytes: usize) -> (Background, Arc<Pool>) {
        with_result_time(max_bytes, RESULT_TIME)
    }

    fn with_result_time(max_bytes: usize, result_time: Duration) -> (Background, Arc<Pool>) {
        let pool = Arc::new(Pool::new(1, max_bytes, result_time));
        let mode = Mode::Pool(Arc::clone(&pool));
        (Background { mode }, pool)
    }

    fn start(
        background: &Background,
        bytes: usize,
        work: impl FnOnce() -> u32 + Send + 'static,
    ) -> BackgroundResult<u32> {
        background.start(bytes, |_| 10, work).expect("a pending")
    }

    /// A work that says when it starts and waits for a message; the handle and the channels.
    fn blocked(
        background: &Background,
        bytes: usize,
    ) -> (BackgroundResult<u32>, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started, starts) = mpsc::channel();
        let (go, goes) = mpsc::channel();
        let pending = start(background, bytes, move || {
            started.send(()).expect("the test listens");
            goes.recv().expect("the test sends");
            1
        });
        (pending, starts, go)
    }

    /// Waits until `done` holds for the pool.
    fn wait_for(pool: &Pool, done: impl Fn(&PoolState) -> bool) {
        for _ in 0..10_000 {
            if done(&pool.lock()) {
                return;
            }
            std::thread::yield_now();
            std::thread::park_timeout(Duration::from_millis(1));
        }
        panic!("the pool did not get there");
    }

    #[test]
    fn the_page_gets_a_finished_result_waits_for_a_running_one_and_takes_work_back() {
        let (background, pool) = one_thread(1000);
        let (running, starts, go) = blocked(&background, 100);
        starts.recv().expect("the work starts");
        // The only thread is busy.
        let queued = start(&background, 100, || 2);
        let later = start(&background, 100, || 3);
        assert_eq!(queued.take(), Taken::NotStarted);
        let waits = std::thread::spawn(move || running.take());
        go.send(()).expect("the work waits");
        assert_eq!(waits.join().expect("no panic"), Taken::Ready(1));
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 10);
        assert_eq!(later.take(), Taken::Ready(3));
        assert_eq!(pool.lock().bytes, 0);
    }

    #[test]
    fn dropped_handles_cancel_their_work_and_give_back_the_bytes() {
        let (background, pool) = one_thread(1000);
        let (running, starts, go) = blocked(&background, 100);
        starts.recv().expect("the work starts");
        let queued: Vec<_> = (0..1000)
            .map(|_| start(&background, 1, || unreachable!("it was cancelled")))
            .collect();
        drop(queued);
        drop(running);
        go.send(()).expect("the work waits");
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 0);
        let finished = start(&background, 100, || 4);
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 10);
        drop(finished);
        assert_eq!(pool.lock().bytes, 0);
    }

    #[test]
    fn waiting_results_hold_back_new_work() {
        let (background, pool) = one_thread(100);
        // One work always has room, also above the limit.
        let first = start(&background, 500, || 1);
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 10);
        let second = start(&background, 91, || 2);
        let third = start(&background, 91, || 3);
        wait_for(&pool, |p| p.idle == 1);
        assert_eq!(pool.lock().queue.len(), 2);
        assert_eq!(second.take(), Taken::NotStarted);
        // The room wakes the thread.
        assert_eq!(first.take(), Taken::Ready(1));
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 10);
        assert_eq!(third.take(), Taken::Ready(3));
    }

    #[test]
    fn a_panic_is_a_result_and_the_thread_goes_on() {
        let (background, pool) = one_thread(1000);
        let failed = start(&background, 100, || panic!("expected by the test"));
        let next = start(&background, 100, || 2);
        wait_for(&pool, |p| p.queue.is_empty() && p.bytes == 10);
        assert_eq!(failed.take(), Taken::Failed);
        assert_eq!(next.take(), Taken::Ready(2));
    }

    #[test]
    fn a_result_that_no_page_takes_gives_its_bytes_back() {
        let (background, pool) = with_result_time(100, Duration::from_millis(50));
        let never_taken = start(&background, 100, || 1);
        let next = start(&background, 100, || 2);
        // The second one has no room before the first one goes.
        wait_for(&pool, |p| p.queue.is_empty());
        wait_for(&pool, |p| p.bytes == 0);
        assert_eq!(never_taken.take(), Taken::NotStarted);
        assert_eq!(next.take(), Taken::NotStarted);
        wait_for(&pool, |p| p.threads == 0);
    }

    #[test]
    fn idle_threads_end_and_new_work_starts_one() {
        let (background, pool) = one_thread(1000);
        let one = start(&background, 100, || 1);
        wait_for(&pool, |p| p.bytes == 10);
        assert_eq!(one.take(), Taken::Ready(1));
        wait_for(&pool, |p| p.threads == 0);
        let two = start(&background, 100, || 2);
        wait_for(&pool, |p| p.bytes == 10);
        assert_eq!(two.take(), Taken::Ready(2));
    }

    #[test]
    fn a_fixed_background_has_its_work_at_the_stage() {
        for (stage, expected) in [
            (Stage::Finished, Taken::Ready(7)),
            (Stage::Running, Taken::Ready(7)),
            (Stage::NotStarted, Taken::NotStarted),
            (Stage::Panicked, Taken::Failed),
        ] {
            let pending = start(&Background::fixed(stage), 1, || 7);
            assert_eq!(pending.take(), expected, "{stage:?}");
            drop(start(&Background::fixed(stage), 1, || 7));
        }
        assert!(Background::off().start(1, |_| 1, || 7).is_none());
    }
}
