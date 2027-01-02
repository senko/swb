//! The cues of a text track on the media timeline (M15 step 4b, ADR 0048
//! section 9 and its implementation notes for step 4b; HTML "time marches
//! on", <https://html.spec.whatwg.org/multipage/media.html#time-marches-on>,
//! and "text track cue order",
//! <https://html.spec.whatwg.org/multipage/media.html#text-track-cue-order>).
//! No DOM and no script objects: [`TrackCues`] holds the cues of one track
//! with a payload that the owner chooses, and answers four questions in time
//! that does not grow with the number of cues.
//!
//! **Times.** A cue is active while `start <= position <= end`, both
//! inclusive (measured in Chromium: at 1.5 s a cue from 1.0 to 1.5 is still
//! active). All times are whole microseconds ([`Span`]): a start rounds up,
//! an end rounds down, so the cue is active at the microseconds that the
//! comparison on the seconds gives. A cue whose end is before its start is
//! never active.
//!
//! **Structures** (n cues, k the cues that a question touches):
//!
//! - `order`: all the cues in cue order (start ascending, end descending,
//!   creation order; measured: `cues` and `activeCues` have this order), a
//!   chunked sorted sequence, so `cues[i]` reads in O(n / 256) and an insert
//!   or a removal costs O(log n + 256);
//! - `starts` and `ends`: B-tree sets of `(time, id)` over all cues;
//! - `active`, `active_ends`: the cues that have the active flag, in cue
//!   order and by end.
//!
//! **Questions.**
//!
//! - [`TrackCues::next_boundary`]: the smallest start ahead or end of an
//!   active cue: O(log n).
//! - [`TrackCues::catch_up`] (time marches on): the cues with a start or an
//!   end between the last position and the new one are the only ones whose
//!   state can differ: O(log n + k log k). A seek and a step of playback are
//!   the same question; only the cues that began and ended in between
//!   ("missed" cues, HTML step 6) follow the rule of playback.
//! - [`TrackCues::insert`], [`TrackCues::remove`], [`TrackCues::retime`]: one
//!   cue, O(log n + 256).
//! - [`TrackCues::enable`], [`TrackCues::load`]: a scan of the cues, O(n);
//!   a load also builds the sets from sorted vectors.
//!
//! **Active flags and events.** The flags correspond to the position `at`.
//! [`TrackCues::catch_up`] moves `at` and returns the `enter` and `exit`
//! changes. A cue that is inserted or whose times change (measured in
//! Chromium: it leaves the timeline silently and joins it again) gets its
//! flag at `at` at once, and the call says whether it entered: the caller
//! fires `enter` and `cuechange` later. An enabled track has flags only once
//! it is *primed*: Chromium computes no active cues for a media element that
//! has not played or seeked (measured), so [`TrackCues::enable_unprimed`]
//! leaves them off, and the first [`TrackCues::catch_up`] sets them.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use swb_hash::{HashMap, HashSet};

/// The id of a cue: its creation number, the last key of the cue order.
pub(crate) type CueId = u64;

/// The cue order: start ascending, end descending, creation order.
pub(crate) type Order = (i64, Reverse<i64>, CueId);

/// The largest time that a cue has (microseconds); larger and smaller
/// values of a script are cut to it.
const LIMIT: i64 = 1 << 62;

/// Chunks of [`Seq`] split above twice this many entries.
const CHUNK: usize = 256;

/// More changes than this make [`TrackCues`] rebuild the active sequence
/// instead of changing it entry by entry.
const BULK: usize = 32;

/// Seconds as whole microseconds, cut to `LIMIT`; `round` is `ceil` for
/// a start and `floor` for an end.
fn micros(seconds: f64, round: fn(f64) -> f64) -> i64 {
    let x = round(seconds * 1e6);
    if x.is_nan() {
        0
    } else {
        // `as` saturates for numbers out of range.
        (x as i64).clamp(-LIMIT, LIMIT)
    }
}

/// The times of a cue, whole microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    /// The first microsecond at which the cue is active.
    pub(crate) start: i64,
    /// The last one.
    pub(crate) end: i64,
}

impl Span {
    /// The span of a cue from `start` to `end` seconds.
    pub(crate) fn from_seconds(start: f64, end: f64) -> Span {
        Span {
            start: micros(start, f64::ceil),
            end: micros(end, f64::floor),
        }
    }

    /// Whether a cue with this span is active at `position`.
    pub(crate) fn contains(self, position: i64) -> bool {
        self.start <= position && position <= self.end
    }

    /// The key of the cue `id` in the cue order.
    fn order(self, id: CueId) -> Order {
        (self.start, Reverse(self.end), id)
    }

    /// The time of the `exit` event: the later of the end and the start
    /// (HTML "time marches on" step 12).
    fn exit_time(self) -> i64 {
        self.end.max(self.start)
    }
}

/// A sorted sequence in chunks: reads by index, inserts and removals by key.
#[derive(Debug)]
struct Seq<K, V> {
    chunks: Vec<Vec<(K, V)>>,
    len: usize,
}

impl<K: Ord + Copy, V: Copy> Seq<K, V> {
    fn new() -> Seq<K, V> {
        Seq {
            chunks: Vec::new(),
            len: 0,
        }
    }

    /// A sequence of the entries, sorted by key without duplicates.
    fn from_sorted(items: &[(K, V)]) -> Seq<K, V> {
        let len = items.len();
        let mut chunks = Vec::with_capacity(len / CHUNK + 1);
        let mut rest = items;
        while !rest.is_empty() {
            let (head, tail) = rest.split_at(rest.len().min(CHUNK));
            chunks.push(head.to_vec());
            rest = tail;
        }
        Seq { chunks, len }
    }

    fn len(&self) -> usize {
        self.len
    }

    /// The chunk that holds `key` or would receive it.
    fn chunk_of(&self, key: &K) -> usize {
        self.chunks
            .partition_point(|c| c.last().is_some_and(|last| last.0 < *key))
    }

    fn insert(&mut self, key: K, value: V) {
        if self.chunks.is_empty() {
            self.chunks.push(vec![(key, value)]);
            self.len = 1;
            return;
        }
        let at = self.chunk_of(&key).min(self.chunks.len() - 1);
        let chunk = &mut self.chunks[at];
        let place = chunk.partition_point(|e| e.0 < key);
        chunk.insert(place, (key, value));
        if chunk.len() > 2 * CHUNK {
            let tail = chunk.split_off(CHUNK);
            self.chunks.insert(at + 1, tail);
        }
        self.len += 1;
    }

    fn remove(&mut self, key: &K) -> bool {
        let at = self.chunk_of(key);
        let Some(chunk) = self.chunks.get_mut(at) else {
            return false;
        };
        let Ok(place) = chunk.binary_search_by(|e| e.0.cmp(key)) else {
            return false;
        };
        chunk.remove(place);
        if chunk.is_empty() {
            self.chunks.remove(at);
        }
        self.len -= 1;
        true
    }

    /// The entry at `index`.
    fn nth(&self, index: usize) -> Option<&(K, V)> {
        let mut index = index;
        for chunk in &self.chunks {
            if index < chunk.len() {
                return chunk.get(index);
            }
            index -= chunk.len();
        }
        None
    }

    fn iter(&self) -> impl Iterator<Item = &(K, V)> {
        self.chunks.iter().flatten()
    }
}

/// One cue of the track.
#[derive(Debug)]
struct Entry<T> {
    span: Span,
    active: bool,
    payload: T,
}

/// A change of the active cues that [`TrackCues::catch_up`] found, with the
/// data that the owner needs to sort and fire it (HTML "time marches on"
/// steps 10 to 13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change<T> {
    /// The time of the event: the start for `enter`, the later of the end
    /// and the start for `exit`.
    pub(crate) time: i64,
    /// The cue's key in the cue order.
    pub(crate) order: Order,
    /// `enter`, else `exit`.
    pub(crate) enter: bool,
    /// The cue's payload.
    pub(crate) payload: T,
}

/// The cues of one text track.
#[derive(Debug)]
pub(crate) struct TrackCues<T> {
    entries: HashMap<CueId, Entry<T>>,
    order: Seq<Order, CueId>,
    starts: BTreeSet<(i64, CueId)>,
    ends: BTreeSet<(i64, CueId)>,
    active: Seq<Order, CueId>,
    active_ends: BTreeSet<(i64, CueId)>,
    /// The track is enabled (`hidden` or `showing`) in a media element.
    enabled: bool,
    /// The cues have active flags, for the position `at`. An enabled track
    /// that is not primed has none: Chromium computes no active cues until
    /// the media element's first seek or start of playback (measured: a
    /// track that loads or is enabled while the media is paused at its
    /// start has none), and the first [`TrackCues::catch_up`] primes it.
    primed: bool,
    /// The position of the flags.
    at: i64,
    /// The last [`TrackCues::catch_up`] was a step of playback that ended at
    /// `at`: the missed cues that start at `at` were counted by it, and the
    /// next step does not count them again. False after a seek, a prime and
    /// an enable (HTML step 6 counts the cues that start at the last
    /// position).
    settled: bool,
}

impl<T: Clone> Default for TrackCues<T> {
    fn default() -> TrackCues<T> {
        TrackCues::new()
    }
}

impl<T: Clone> TrackCues<T> {
    /// No cues, not enabled.
    pub(crate) fn new() -> TrackCues<T> {
        TrackCues {
            entries: HashMap::default(),
            order: Seq::new(),
            starts: BTreeSet::new(),
            ends: BTreeSet::new(),
            active: Seq::new(),
            active_ends: BTreeSet::new(),
            enabled: false,
            primed: false,
            at: 0,
            settled: false,
        }
    }

    /// The number of cues.
    pub(crate) fn len(&self) -> usize {
        self.order.len()
    }

    /// The number of active cues.
    pub(crate) fn active_len(&self) -> usize {
        self.active.len()
    }

    /// Whether the cues have active flags.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// The payload of the cue at `index` of the cue order.
    pub(crate) fn nth(&self, index: usize) -> Option<T> {
        let &(_, id) = self.order.nth(index)?;
        self.entries.get(&id).map(|e| e.payload.clone())
    }

    /// The payload of the active cue at `index` of the cue order.
    pub(crate) fn active_nth(&self, index: usize) -> Option<T> {
        let &(_, id) = self.active.nth(index)?;
        self.entries.get(&id).map(|e| e.payload.clone())
    }

    /// The payloads of all cues, in cue order.
    pub(crate) fn payloads(&self) -> impl Iterator<Item = &T> {
        self.order
            .iter()
            .filter_map(|(_, id)| self.entries.get(id).map(|e| &e.payload))
    }

    /// The payloads of the active cues, in cue order.
    pub(crate) fn active_payloads(&self) -> impl Iterator<Item = &T> {
        self.active
            .iter()
            .filter_map(|(_, id)| self.entries.get(id).map(|e| &e.payload))
    }

    /// The payloads in no order (for the collector).
    pub(crate) fn unordered_payloads(&self) -> impl Iterator<Item = &T> {
        self.entries.values().map(|e| &e.payload)
    }

    /// Whether the cue `id` has its active flag.
    #[cfg(test)]
    pub(crate) fn is_active(&self, id: CueId) -> bool {
        self.entries.get(&id).is_some_and(|e| e.active)
    }

    /// The event of the cue `id` entering, if it is in the track.
    pub(crate) fn enter_change(&self, id: CueId) -> Option<Change<T>> {
        let e = self.entries.get(&id)?;
        Some(Change {
            time: e.span.start,
            order: e.span.order(id),
            enter: true,
            payload: e.payload.clone(),
        })
    }

    /// Adds the cue `id` (a cue of that id leaves first). True if it has
    /// its active flag at once: it contains the position of the flags.
    pub(crate) fn insert(&mut self, id: CueId, span: Span, payload: T) -> bool {
        self.remove(id);
        let active = self.primed && span.contains(self.at);
        self.entries.insert(
            id,
            Entry {
                span,
                active,
                payload,
            },
        );
        self.order.insert(span.order(id), id);
        self.starts.insert((span.start, id));
        self.ends.insert((span.end, id));
        if active {
            self.active.insert(span.order(id), id);
            self.active_ends.insert((span.end, id));
        }
        active
    }

    /// Removes the cue `id`; its payload. No event: a cue that leaves the
    /// track leaves the active cues silently (measured).
    pub(crate) fn remove(&mut self, id: CueId) -> Option<T> {
        let entry = self.entries.remove(&id)?;
        let key = entry.span.order(id);
        self.order.remove(&key);
        self.starts.remove(&(entry.span.start, id));
        self.ends.remove(&(entry.span.end, id));
        if entry.active {
            self.active.remove(&key);
            self.active_ends.remove(&(entry.span.end, id));
        }
        Some(entry.payload)
    }

    /// Gives the cue `id` new times: it leaves and joins again (measured: a
    /// cue that stays active fires `enter` again). True if it is active
    /// after it.
    pub(crate) fn retime(&mut self, id: CueId, span: Span) -> bool {
        match self.remove(id) {
            Some(payload) => self.insert(id, span, payload),
            None => false,
        }
    }

    /// Replaces all cues by `items` (a load); the ids of the cues that are
    /// active at once, in cue order.
    pub(crate) fn load(&mut self, items: Vec<(CueId, Span, T)>) -> Vec<CueId> {
        let (enabled, primed, at, settled) = (self.enabled, self.primed, self.at, self.settled);
        *self = TrackCues::new();
        self.enabled = enabled;
        self.primed = primed;
        self.at = at;
        self.settled = settled;
        let mut order: Vec<(Order, CueId)> = Vec::with_capacity(items.len());
        let mut starts = Vec::with_capacity(items.len());
        let mut ends = Vec::with_capacity(items.len());
        for (id, span, payload) in items {
            order.push((span.order(id), id));
            starts.push((span.start, id));
            ends.push((span.end, id));
            self.entries.insert(
                id,
                Entry {
                    span,
                    active: false,
                    payload,
                },
            );
        }
        order.sort_unstable();
        order.dedup_by_key(|e| e.1);
        self.order = Seq::from_sorted(&order);
        self.starts = starts.into_iter().collect();
        self.ends = ends.into_iter().collect();
        if primed {
            self.activate_all()
        } else {
            Vec::new()
        }
    }

    /// The track is enabled at position `at`: the ids of the cues that
    /// contain it, in cue order. Nothing if it was enabled already.
    pub(crate) fn enable(&mut self, at: i64) -> Vec<CueId> {
        if self.enabled {
            return Vec::new();
        }
        self.enabled = true;
        self.primed = true;
        self.at = at;
        self.settled = false;
        self.activate_all()
    }

    /// The track is enabled, and the cues get no flags until the first
    /// [`TrackCues::catch_up`].
    pub(crate) fn enable_unprimed(&mut self) {
        if !self.enabled {
            self.enabled = true;
            self.primed = false;
        }
    }

    /// The cues lose their flags, with no event, and get them again at the
    /// next [`TrackCues::catch_up`] (a new load of the media element).
    pub(crate) fn unprime(&mut self) {
        self.clear_flags();
        self.primed = false;
    }

    /// Flags the cues that contain `at`: O(n).
    fn activate_all(&mut self) -> Vec<CueId> {
        let at = self.at;
        let mut keys: Vec<(Order, CueId)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.span.contains(at))
            .map(|(&id, e)| (e.span.order(id), id))
            .collect();
        keys.sort_unstable();
        for (_, id) in &keys {
            if let Some(e) = self.entries.get_mut(id) {
                e.active = true;
                self.active_ends.insert((e.span.end, *id));
            }
        }
        let ids = keys.iter().map(|&(_, id)| id).collect();
        self.active = Seq::from_sorted(&keys);
        ids
    }

    /// The track is not enabled any more: the cues lose their flags, with
    /// no event.
    pub(crate) fn disable(&mut self) {
        if !self.enabled {
            return;
        }
        self.enabled = false;
        self.primed = false;
        self.clear_flags();
    }

    fn clear_flags(&mut self) {
        for (_, id) in self.active.iter() {
            if let Some(e) = self.entries.get_mut(id) {
                e.active = false;
            }
        }
        self.active = Seq::new();
        self.active_ends.clear();
    }

    /// The media time that the position must pass for the active cues to
    /// change: the smallest start after the position of the flags, or the
    /// smallest end of an active cue. `None` if nothing changes ahead (or
    /// the track is not enabled).
    pub(crate) fn next_boundary(&self) -> Option<i64> {
        if !self.primed {
            return None;
        }
        let start = self
            .starts
            .range((self.at.saturating_add(1), 0)..)
            .next()
            .map(|&(s, _)| s);
        let end = self.active_ends.first().map(|&(e, _)| e);
        start.into_iter().chain(end).min()
    }

    /// HTML "time marches on" for the position `now`: moves the flags from
    /// the last position to `now` and returns the changes, unsorted. With
    /// `jump` (a seek, or a position that went back) no cue is "missed";
    /// else the cues that began and ended since the last position enter and
    /// exit (steps 6, 11 and 12). A missed cue fires once: a step that does
    /// not move the position changes nothing (the flags of an edit are set
    /// by the edit), and a cue that starts at the last position counts only
    /// if no step of playback ended there.
    pub(crate) fn catch_up(&mut self, now: i64, jump: bool) -> Vec<Change<T>> {
        if !self.enabled {
            return Vec::new();
        }
        if !self.primed {
            // The first update: the cues at the position enter.
            self.primed = true;
            self.at = now;
            self.settled = false;
            let ids = self.activate_all();
            return ids
                .into_iter()
                .filter_map(|id| self.enter_change(id))
                .collect();
        }
        let last = self.at;
        let jump = jump || now < last;
        if now == last && !jump {
            // Each edit of a cue and each mode change calls this at the same
            // position: without this, the missed cues at the position would
            // fire again at each call (the M15 step 4b review).
            return Vec::new();
        }
        let counted = self.settled;
        self.at = now;
        self.settled = !jump;
        let (lo, hi) = (last.min(now), last.max(now));
        let mut candidates: Vec<CueId> = Vec::new();
        for set in [&self.starts, &self.ends] {
            candidates.extend(set.range((lo, 0)..=(hi, CueId::MAX)).map(|&(_, id)| id));
        }
        candidates.sort_unstable();
        candidates.dedup();
        let mut changes = Vec::new();
        let (mut enters, mut exits) = (Vec::new(), Vec::new());
        for id in candidates {
            let Some(e) = self.entries.get(&id) else {
                continue;
            };
            let span = e.span;
            let is = span.contains(now);
            let missed = !e.active
                && !is
                && !jump
                && (span.start > last || (span.start == last && !counted))
                && span.start <= now
                && span.end <= now;
            let change = |enter: bool| Change {
                time: if enter { span.start } else { span.exit_time() },
                order: span.order(id),
                enter,
                payload: e.payload.clone(),
            };
            if !e.active && is {
                changes.push(change(true));
                enters.push(id);
            } else if e.active && !is {
                changes.push(change(false));
                exits.push(id);
            } else if missed {
                changes.push(change(true));
                changes.push(change(false));
            }
        }
        self.apply(&enters, &exits);
        changes
    }

    /// Sets the flags of `enters` and clears those of `exits`.
    fn apply(&mut self, enters: &[CueId], exits: &[CueId]) {
        if enters.len() + exits.len() > BULK {
            let gone: HashSet<CueId> = exits.iter().copied().collect();
            let mut keys: Vec<(Order, CueId)> = self
                .active
                .iter()
                .filter(|(_, id)| !gone.contains(id))
                .copied()
                .collect();
            for &id in enters {
                if let Some(e) = self.entries.get(&id) {
                    keys.push((e.span.order(id), id));
                }
            }
            keys.sort_unstable();
            self.active = Seq::from_sorted(&keys);
            for &id in exits {
                if let Some(e) = self.entries.get_mut(&id) {
                    e.active = false;
                    self.active_ends.remove(&(e.span.end, id));
                }
            }
            for &id in enters {
                if let Some(e) = self.entries.get_mut(&id) {
                    e.active = true;
                    self.active_ends.insert((e.span.end, id));
                }
            }
            return;
        }
        for &id in exits {
            if let Some(e) = self.entries.get_mut(&id) {
                e.active = false;
                self.active.remove(&e.span.order(id));
                self.active_ends.remove(&(e.span.end, id));
            }
        }
        for &id in enters {
            if let Some(e) = self.entries.get_mut(&id) {
                e.active = true;
                self.active.insert(e.span.order(id), id);
                self.active_ends.insert((e.span.end, id));
            }
        }
    }
}

#[cfg(test)]
mod tests;
