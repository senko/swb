//! The watchdog's side of the shared state (ADR 0047 section 11): the counters
//! for tests, the progress of the pipeline's threads and their waits in the
//! byte source ([`Progress`]), and the checks that use them
//! ([`Shared::check_progress`], and the byte source's place that a silent
//! wait gives up, [`Reclaim`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::shared::{Shared, ThreadEvent};
use super::slots::Reclaim;
use crate::MediaError;

/// Counters for tests and measurements.
#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) demux_wakeups: AtomicU64,
    pub(crate) video_wakeups: AtomicU64,
    pub(crate) frames_decoded: AtomicU64,
    pub(crate) frames_converted: AtomicU64,
    pub(crate) late_frames: AtomicU64,
    /// Frames that were not converted because the run held its share of
    /// the frame budget.
    pub(crate) frames_over_budget: AtomicU64,
    /// Decoders opened for a new configuration of a media source (video
    /// and audio; not the decoders of the open).
    pub(crate) decoder_switches: AtomicU64,
    /// Packet reads of the demuxer (M16 step 2e).
    pub(crate) packet_reads: AtomicU64,
}

impl Counters {
    pub(crate) fn add(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// When the pipeline's threads last made progress (read bytes or a
/// packet, decoded a frame or samples); shared with the byte source.
///
/// It also tells whether the demux thread waits for input: a read of the
/// byte source that has not returned (M16 step 2b, ADR 0047 section 11). A
/// thread that waits there is not a hung thread: the data has not come.
pub(crate) struct Progress {
    born: Instant,
    /// Nanoseconds from `born` to the last progress.
    last_ns: AtomicU64,
    /// The reads of the byte source that have begun and not returned.
    readers: AtomicU32,
    /// Nanoseconds from `born` to the start of the oldest of them.
    read_start_ns: AtomicU64,
    /// The number of the current wait: it counts up each time a read begins
    /// while none is in progress. A mark that belongs to an older wait
    /// never applies to a newer one.
    episode: AtomicU64,
    /// The wait (its `episode`) that waited for the limit with no byte: the
    /// owner has no pending work (set by the watchdog, cleared when the read
    /// returns); 0 for none.
    starved_episode: AtomicU64,
    /// The next packet read of the demuxer began when the byte source was
    /// ready ([`Progress::packet_read_begins`]).
    ready_at_start: AtomicBool,
    /// Reads of the byte source that began while it was not ready, in a
    /// packet read that began when it was: the demuxer needed more bytes
    /// than were there for one packet (M16 step 2e).
    mid_packet_blocks: AtomicU64,
}

/// A wait in the byte source: when it began, and its number.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Wait {
    pub(crate) since: Instant,
    pub(crate) episode: u64,
}

impl Progress {
    pub(super) fn new() -> Progress {
        Progress {
            born: Instant::now(),
            last_ns: AtomicU64::new(0),
            readers: AtomicU32::new(0),
            read_start_ns: AtomicU64::new(0),
            episode: AtomicU64::new(0),
            starved_episode: AtomicU64::new(0),
            ready_at_start: AtomicBool::new(false),
            mid_packet_blocks: AtomicU64::new(0),
        }
    }

    fn now_ns(&self) -> u64 {
        u64::try_from(self.born.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Records progress now.
    pub(crate) fn mark(&self) {
        self.last_ns.fetch_max(self.now_ns(), Ordering::Relaxed);
    }

    /// The time of the last progress.
    pub(crate) fn last(&self) -> Instant {
        self.born + Duration::from_nanos(self.last_ns.load(Ordering::Relaxed))
    }

    /// A read of the byte source begins. The start and the number of the
    /// wait are stored before the count goes up, so that a check that sees
    /// the read (`readers` above 0) sees its start.
    ///
    /// One reader at a time is assumed (the demux thread of the run): the
    /// test of `readers` and the count are not one atomic step. A detached
    /// thread of an old run that still reads while the new run begins its
    /// read can make both see 0; the start is then the later one, which
    /// only delays a check.
    pub(crate) fn begin_read(&self) {
        if self.readers.load(Ordering::Acquire) == 0 {
            self.read_start_ns.store(self.now_ns(), Ordering::Release);
            self.episode.fetch_add(1, Ordering::AcqRel);
        }
        self.readers.fetch_add(1, Ordering::AcqRel);
    }

    /// A read of the byte source returned (`got` bytes or not). True when
    /// the pipeline was starved (the owner must look again).
    pub(crate) fn end_read(&self, got: bool) -> bool {
        if got {
            self.mark();
        }
        let last = self.readers.fetch_sub(1, Ordering::AcqRel) == 1;
        if got || last {
            self.starved_episode.swap(0, Ordering::AcqRel) != 0
        } else {
            false
        }
    }

    /// The oldest read that waits; `None` when none waits.
    pub(crate) fn waiting(&self) -> Option<Wait> {
        // A new wait may begin between the loads: look again then.
        for _ in 0..4 {
            let episode = self.episode.load(Ordering::Acquire);
            if self.readers.load(Ordering::Acquire) == 0 {
                return None;
            }
            let start = self.read_start_ns.load(Ordering::Acquire);
            if self.episode.load(Ordering::Acquire) == episode {
                return Some(Wait {
                    since: self.born + Duration::from_nanos(start),
                    episode,
                });
            }
        }
        None
    }

    /// When the oldest read that waits began; `None` when none waits.
    pub(crate) fn waiting_since(&self) -> Option<Instant> {
        self.waiting().map(|w| w.since)
    }

    /// Whether the wait that is in progress waited for the limit (see the
    /// field `starved_episode`): a mark of an older wait does not count.
    pub(crate) fn starved(&self) -> bool {
        let marked = self.starved_episode.load(Ordering::Acquire);
        marked != 0
            && self.readers.load(Ordering::Acquire) > 0
            && marked == self.episode.load(Ordering::Acquire)
    }

    /// Marks `wait` as starved. A wait that ended meanwhile, or a newer one,
    /// has another number, so the mark never applies to it.
    fn set_starved(&self, wait: Wait) {
        self.starved_episode.store(wait.episode, Ordering::SeqCst);
    }

    /// The demuxer's next packet read begins; `ready` tells whether the
    /// byte source could answer without waiting then (M16 step 2e).
    pub(crate) fn packet_read_begins(&self, ready: bool) {
        self.ready_at_start.store(ready, Ordering::Relaxed);
    }

    /// A read of the byte source begins, and `ready` says whether it would
    /// return at once: counts a wait inside a packet read that began ready.
    pub(crate) fn note_source_read(&self, ready: bool) {
        if !ready && self.ready_at_start.load(Ordering::Relaxed) {
            self.mid_packet_blocks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The reads that waited inside a packet read that began ready.
    pub(crate) fn mid_packet_blocks(&self) -> u64 {
        self.mid_packet_blocks.load(Ordering::Relaxed)
    }
}

impl Shared {
    /// The watchdog's check at `now` (ADR 0047 section 11): `None` when the
    /// owner no longer needs data, or when the pipeline made no progress
    /// for the limit while it did (then the run fails with a decode error
    /// and its threads are detached); else the time of the next check.
    ///
    /// A demux thread that waits in the byte source for data is not a
    /// stall either (M16 step 2b): the check never fails the run for it.
    /// After the limit of such a wait the owner has no pending work
    /// ([`Progress::starved`]) and the pipeline leaves the watch; the end
    /// of the read (data, the end, a failure or a cancel) clears it.
    ///
    /// Threads that wait for room that only the owner frees (stalled on
    /// the owner) are not a stall: the owner's flag may be older than its
    /// last look. Threads that all wait, but for something that no longer
    /// holds, missed a wake-up: the check wakes them, and fails the run
    /// when the same holds a limit later with no progress meanwhile.
    pub(crate) fn check_progress(&self, now: Instant) -> Option<Instant> {
        let mut st = self.lock();
        // A run that waits for frame bytes waits as for a place: no limit
        // (M14 feature 10a). The limit counts again from the owner's next
        // need after the wait.
        if !st.watch.needs_data || st.frame_wait {
            // The disarmed watchdog is safe with a pending entry because
            // `note_needs` arms it again at the owner's next need.
            st.watch.armed = false;
            st.watch.needs_data = false;
            st.watch.lost = None;
            return None;
        }
        let run = st.run;
        let parked = st.demux_wait.is_some_and(|(r, _)| r == run)
            && (!st.video_on || st.video_wait.is_some_and(|(r, _)| r == run));
        if parked && (st.stalled_on_owner() || st.stalled_on_feed()) {
            let on_owner = st.stalled_on_owner();
            st.watch.lost = None;
            self.progress.mark();
            drop(st);
            if on_owner {
                // The owner may wait for the byte source (virtual time holds
                // for a connection that is open): it looks again, and ends
                // that wait when the source has been quiet for the limit
                // ([`Pipeline::await_input`], M16 step 2b).
                (self.notify)();
            }
            return Some(now + self.stall_limit);
        }
        // A thread that waits in the byte source for data that has not come
        // is not a hung thread (M16 step 2b; Chromium waits for a stream
        // without a limit). The owner keeps its need for data, but after the
        // limit it has no pending work: virtual time goes on.
        if let Some(wait) = self.progress.waiting() {
            st.watch.lost = None;
            let due = wait.since + self.stall_limit;
            if now < due {
                return Some(due);
            }
            st.watch.armed = false;
            st.watch.needs_data = false;
            drop(st);
            self.progress.set_starved(wait);
            (self.notify)();
            // A pipeline that waits for a place while none is free takes
            // the place of the oldest silent one, this one perhaps.
            self.slots.check_silent();
            return None;
        }
        let last = if parked {
            // A lost wake-up: the threads check their conditions again.
            self.demux_cv.notify_all();
            self.video_cv.notify_all();
            let since = st
                .watch
                .lost
                .filter(|t| self.progress.last() <= *t)
                .unwrap_or(now);
            st.watch.lost = Some(since);
            since
        } else {
            st.watch.lost = None;
            self.progress.last().max(st.watch.since)
        };
        let due = last + self.stall_limit;
        if now < due {
            return Some(due);
        }
        st.watch.armed = false;
        st.watch.needs_data = false;
        st.watch.lost = None;
        let place = match st.place.take() {
            Some((r, place)) if r == run => {
                // In transit until the detach below hands it on.
                place.end_before_detach();
                Some(place)
            }
            other => {
                st.place = other;
                None
            }
        };
        let error = MediaError::Decode(format!(
            "no progress for {} ms",
            self.stall_limit.as_millis()
        ));
        log::warn!("media pipeline: {error}");
        st.events.push_back(ThreadEvent::Failed(error));
        st.run += 1;
        drop(st);
        // The threads stop at their next check; a read that blocks in the
        // source returns at the cancel; a thread that stays blocked holds
        // no place.
        if let Some(place) = place {
            place.detach();
        }
        if let Some(cancel) = &self.cancel {
            cancel();
        }
        self.demux_cv.notify_all();
        self.video_cv.notify_all();
        (self.notify)();
        None
    }

    /// The slots ask a pipeline that waits in its byte source for the limit
    /// to give its place up ([`Reclaim`]).
    fn silent_wait(&self) -> Option<(u64, Wait)> {
        let wait = self.progress.waiting()?;
        let st = self.lock();
        match &st.place {
            Some((run, _)) if *run == st.run => Some((*run, wait)),
            _ => None,
        }
    }
}

impl Reclaim for Shared {
    fn silent_due(&self) -> Option<Instant> {
        self.silent_wait()
            .map(|(_, wait)| wait.since + self.stall_limit)
    }

    fn silent_limit(&self) -> Duration {
        self.stall_limit
    }

    fn fail_silent(&self, now: Instant) -> bool {
        let Some((run, wait)) = self.silent_wait() else {
            return false;
        };
        if now < wait.since + self.stall_limit {
            return false;
        }
        // The run ends only when it is still the one that was checked and
        // the wait is still the same one (checked under the lock that ends
        // the run): a read that returned or a new run keeps its source.
        let ended = self.fail_if(
            run,
            MediaError::Source("the server sent no data and its place is needed".to_owned()),
            None,
            || {
                self.progress
                    .waiting()
                    .is_some_and(|w| w.episode == wait.episode)
            },
        );
        if !ended {
            return false;
        }
        log::warn!(
            "media pipeline: the byte source sent nothing for {} ms and another pipeline waits for the place",
            now.saturating_duration_since(wait.since).as_millis()
        );
        // The wait in the source ends: the thread goes on and ends, and its
        // place goes to the next pipeline.
        if let Some(cancel) = &self.cancel {
            cancel();
        }
        true
    }
}
