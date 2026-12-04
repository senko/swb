//! What the page's pump does with the media elements: one *unit* of work
//! for each element per step (the stable-state part of a selection, or one
//! note of a fetch, or a step of the playback that counts its own time, or
//! the suspend of an idle pipeline). The page delivers the events that a
//! unit queued before it asks for the next one, so the state that listeners
//! read is the same on every run (see the module comment of `mod.rs`,
//! "Lockstep").

use swb_dom::NodeId;

use super::backend::{Fetch, Meta, Note};
use super::select::Cx;
use super::{
    Element, Entry, HAVE_ENOUGH_DATA, HAVE_FUTURE_DATA, HAVE_METADATA, Media, NETWORK_IDLE,
    NETWORK_LOADING, Phase, SUSPEND_AFTER_US,
};

/// The start time of a media fragment (`#t=10`, `#t=npt:1:30.5,2:00`; Media
/// Fragments URI 1.0, "temporal dimension", normal play time): seconds.
/// <https://www.w3.org/TR/media-frags/#naming-time>
pub(super) fn fragment_start(url: &str) -> Option<f64> {
    let (_, fragment) = url.split_once('#')?;
    let value = fragment
        .split('&')
        .find_map(|pair| pair.strip_prefix("t="))?;
    let value = value.strip_prefix("npt:").unwrap_or(value);
    let start = value.split(',').next()?;
    if start.is_empty() {
        return None;
    }
    let mut seconds = 0.0;
    for part in start.split(':') {
        let number: f64 = part
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite() && *n >= 0.0)?;
        seconds = seconds * 60.0 + number;
    }
    Some(seconds)
}

impl Media {
    /// One unit of work for each element, at page time `cx.now_ms`.
    /// Returns true if any element did something (the page then delivers
    /// the events and steps again).
    ///
    /// With `strict` (virtual time) only one unit of work is done at a time,
    /// by the first element (in the order of the nodes) that can do one; an
    /// element that waits for its threads holds the later ones back. So the
    /// events of different elements come in the same order on every run,
    /// whichever thread was faster. In real time every element goes on as
    /// soon as it can.
    pub(crate) fn step(&mut self, cx: &Cx<'_>, strict: bool) -> bool {
        self.now_us = super::ms_to_us(cx.now_ms);
        // The stable-state steps of the selections whose marker is at the
        // front of the queue: the tasks before it were delivered. A marker
        // of an older epoch (a later load replaced it) is dropped.
        let mut progressed = false;
        loop {
            match self.events.front() {
                Some(&Entry::Select { node, epoch }) => {
                    self.events.pop_front();
                    // A stale marker counts as progress too: the tasks
                    // behind it wait for the next round of the page.
                    progressed = true;
                    if self
                        .elements
                        .get(&node)
                        .is_some_and(|e| e.epoch == epoch && e.phase == Phase::Selecting)
                    {
                        self.selection_step(cx, node);
                        if strict {
                            return true;
                        }
                    }
                }
                // An append, a removal or the metadata of Media Source
                // Extensions: a task of its own, after the events before it.
                Some(&Entry::Mse(op)) => {
                    self.events.pop_front();
                    self.mse_step(cx, op);
                    return true;
                }
                _ => break,
            }
        }
        // The unit after a failed source: its events were delivered.
        while let Some(node) = self.failed.pop_first() {
            if self.step_failed(node) {
                progressed = true;
                if strict {
                    return true;
                }
            }
        }
        // The elements with a fetch: of a resource, or of a `MediaSource`
        // (its packet feed).
        let nodes: Vec<NodeId> = self
            .elements
            .iter()
            .filter(|(_, e)| {
                e.phase == Phase::Fetching || (e.phase == Phase::Source && e.fetch.is_some())
            })
            .map(|(&node, _)| node)
            .collect();
        for node in nodes {
            if self.step_element(cx, node, strict) {
                progressed = true;
                if strict {
                    break;
                }
            } else if strict && self.elements.get(&node).is_some_and(Element::pending) {
                break;
            }
        }
        progressed
    }

    fn step_element(&mut self, cx: &Cx<'_>, node: NodeId, strict: bool) -> bool {
        self.touched.insert(node);
        let now_us = self.now_us;
        let others_wait = self.ctx.others_wait();
        if self.step_loop(node)
            || self.step_autoplay(cx, node)
            || self.step_emulation(node)
            || self.step_cues(node)
        {
            return true;
        }
        let Some(element) = self.elements.get_mut(&node) else {
            return false;
        };
        let Some(fetch) = element.fetch.as_mut() else {
            return false;
        };
        if fetch.is_suspended() {
            return false;
        }
        fetch.poll(now_us);
        // The look at the network (`net_quiet` and `Element::pending` only
        // read what it recorded).
        fetch.observe_net();
        let has_notes = fetch.has_notes();
        self.adopt_damage(node);
        // `progress` and `stalled` come before the notes of the data that
        // the poll took (Chromium: `progress`, then `canplay`).
        if self.step_net(node, now_us) {
            return true;
        }
        if has_notes {
            return self.step_note(cx, node, strict);
        }
        if self.step_live_edge(node) {
            return true;
        }
        let Some(element) = self.elements.get_mut(&node) else {
            return false;
        };
        let live = element.is_live();
        let Some(fetch) = element.fetch.as_mut() else {
            return false;
        };
        // A `progress` that waited for the data at the position: the
        // pipeline settled without it (the append did not bring it).
        if element.mse_progress_held && !fetch.pending() {
            element.mse_progress_held = false;
            self.queue(node, "progress");
            return true;
        }
        // The idle pipeline of a `MediaSource` (paused with its data, its
        // decoders done) gives its place to a pipeline that waits for one
        // (pages that make many players: the probe rows of M15 make up to
        // 17); `play()` or a seek opens it again at its position.
        if element.phase == Phase::Source
            && others_wait
            && element.ready_state == HAVE_ENOUGH_DATA
            && element.paused
            && !element.seeking
            && element.emulation.is_none()
            && fetch.can_suspend()
            && !fetch.pending()
        {
            fetch.suspend(now_us);
            element.idle_since = None;
            return true;
        }
        // The network went idle (the cache holds what the read-ahead asks
        // for): `suspend`. A `MediaSource` has no network.
        if element.phase == Phase::Fetching
            && element.meta.is_some()
            && !element.suspend_sent
            && element.network_state == NETWORK_LOADING
            && !live
            && fetch.net_idle()
        {
            self.send_suspend(node);
            return true;
        }
        // An idle pipeline with all its data suspends after 15 s (not while
        // the element plays, seeks or counts its own time).
        let idle = element.ready_state == HAVE_ENOUGH_DATA
            && element.paused
            && !element.seeking
            && element.emulation.is_none()
            && fetch.can_suspend();
        match (idle, element.idle_since) {
            (true, None) => {
                element.idle_since = Some(now_us);
                false
            }
            // Whole microseconds on both sides: the due time (`since` + 15 s)
            // goes through the page clock in milliseconds and comes back as
            // the same microsecond (`ms_to_us` rounds), so it needs no margin.
            (true, Some(since)) if now_us.saturating_sub(since) >= SUSPEND_AFTER_US => {
                fetch.suspend(now_us);
                element.idle_since = None;
                true
            }
            (false, Some(_)) => {
                element.idle_since = None;
                false
            }
            _ => false,
        }
    }

    /// The network of `node` suspends: `networkState` idle and `suspend`
    /// (once; the caller checks `suspend_sent`).
    pub(super) fn send_suspend(&mut self, node: NodeId) {
        if let Some(element) = self.elements.get_mut(&node) {
            element.suspend_sent = true;
            element.network_state = NETWORK_IDLE;
        }
        self.queue(node, "suspend");
    }

    /// The byte source of a live stream stopped reading ahead (its window is
    /// full): `readyState` 4, `progress` (the first time), `suspend` and
    /// `canplaythrough`, with `networkState` idle (Chromium, M16 step 3a). It
    /// happens at the first data, and again when the stream waited and fills
    /// the window anew (a wait that ended at 3 and a stream that is slower
    /// than the media never get here). True when it queued events.
    fn step_live_edge(&mut self, node: NodeId) -> bool {
        let Some(element) = self.elements.get_mut(&node) else {
            return false;
        };
        if element.phase != Phase::Fetching
            || !element.first_data
            || element.network_state != NETWORK_LOADING
            || element.ready_state < HAVE_FUTURE_DATA
            || !element.is_live()
            || !element.fetch.as_ref().is_some_and(Fetch::net_idle)
        {
            return false;
        }
        let progress = !std::mem::replace(&mut element.progress_sent, true);
        let through = element.ready_state == HAVE_FUTURE_DATA && !element.seeking;
        if through {
            element.ready_state = HAVE_ENOUGH_DATA;
        }
        if progress {
            self.queue(node, "progress");
        }
        self.send_suspend(node);
        if through {
            self.queue(node, "canplaythrough");
        }
        true
    }

    /// The network watch of `node` (M16 step 2b): data that came after a
    /// `stalled` is a `progress` (Chromium: `stalled`, then `progress` and
    /// `canplay` when the data comes); an element that waits for data and
    /// whose reader waits for the network gets `stalled` once at
    /// [`Element::stalled_due`], with `networkState` `NETWORK_LOADING` (the
    /// user agent fetches again). True when it queued an event.
    fn step_net(&mut self, node: NodeId, now_us: i64) -> bool {
        let Some(element) = self.elements.get_mut(&node) else {
            return false;
        };
        let Some(fetch) = element.fetch.as_ref() else {
            return false;
        };
        let received = fetch.net_received();
        let mut event = None;
        if received != element.net.received {
            element.net.received = received;
            element.net.data_us = now_us;
            if std::mem::take(&mut element.net.stalled) {
                event = Some("progress");
            }
        }
        if event.is_none()
            && let Some(due) = element.stalled_due()
            && now_us >= due
        {
            element.net.stalled = true;
            element.network_state = NETWORK_LOADING;
            event = Some("stalled");
        }
        let Some(name) = event else {
            return false;
        };
        self.queue(node, name);
        true
    }

    /// Handles the first note of the fetch of `node`, if it can be handled
    /// now. With `strict` (virtual time) the metadata waits for the byte
    /// source to settle, and the first data and the end of a seek for enough
    /// data, so that the state that the events show does not depend on the
    /// speed of the threads and the network. In real time each note is
    /// handled when it comes, as Chromium fires `loadedmetadata` at the parse
    /// and `loadeddata` at the first frame, also on a slow link.
    fn step_note(&mut self, cx: &Cx<'_>, node: NodeId, strict: bool) -> bool {
        let Some(element) = self.elements.get_mut(&node) else {
            return false;
        };
        let first_data = element.first_data;
        let Some(fetch) = element.fetch.as_mut() else {
            return false;
        };
        if strict && fetch.net_unsettled() {
            return false;
        }
        // Chromium goes from `HAVE_METADATA` to `HAVE_ENOUGH_DATA` in one
        // step: `loadeddata` comes with `canplay` and `canplaythrough`.
        if strict && fetch.front_is_first_data() && !fetch.enough() {
            return false;
        }
        // The end of a seek waits for enough data too; a seek that ends
        // before the first data brings the note of the first data with it.
        if strict
            && fetch.front_is_seek_done()
            && (!fetch.enough() || (!first_data && !fetch.second_is_first_data()))
        {
            return false;
        }
        let Some(note) = fetch.next_note() else {
            return false;
        };
        match note {
            Note::Metadata(meta) => self.metadata(node, meta),
            Note::FirstData => self.first_data(cx, node),
            Note::Failed(failure) if self.mse_of(node).is_some() => {
                self.mse_pipeline_failed(node, &failure);
            }
            Note::Failed(failure) => self.load_failed(cx, node, &failure),
            Note::SeekDone(position) => self.note_seek_done(cx, node, position),
            Note::TimeUpdate => self.note_time_update(node),
            Note::Underrun => self.note_underrun(node),
            Note::Resumed => self.note_resumed(node),
            Note::Ended => self.note_ended(cx, node),
            Note::Duration(duration) => self.note_duration(node, duration),
            Note::Resize(size) => self.mse_resize(node, size),
        }
        true
    }

    /// The metadata arrived: `progress` and `suspend` (when the network is
    /// idle) come first, as the bytes arrived before the demuxer opened
    /// them; then `durationchange`, `resize` (a video with a size) and
    /// `loadedmetadata`. Then the playback goes to its start position, if it
    /// has one (HTML "media element load algorithm", "once the metadata has
    /// been loaded"): the position that a script set before, or the start of
    /// a media fragment.
    fn metadata(&mut self, node: NodeId, meta: Meta) {
        let Some(element) = self.elements.get_mut(&node) else {
            return;
        };
        let size = meta.size.filter(|_| element.video);
        // A live stream has no `progress` and `suspend` here: they come with
        // the first data, when its byte source goes idle (`step_element`;
        // Chromium, M16 step 3a).
        let live = element.is_live_with(&meta);
        let progress = !live && !std::mem::replace(&mut element.progress_sent, true);
        let net_idle = element.fetch.as_ref().is_some_and(Fetch::net_idle);
        let suspend = net_idle && !live && !std::mem::replace(&mut element.suspend_sent, true);
        if suspend {
            element.network_state = NETWORK_IDLE;
        }
        element.meta = Some(meta);
        element.ready_state = HAVE_METADATA;
        let start = element
            .default_start
            .take()
            .filter(|&t| t > 0.0)
            .or_else(|| fragment_start(&element.current_src).filter(|&t| t > 0.0));
        if progress {
            self.queue(node, "progress");
        }
        if suspend {
            self.queue(node, "suspend");
        }
        self.queue(node, "durationchange");
        if size.is_some() {
            self.queue(node, "resize");
        }
        self.queue(node, "loadedmetadata");
        if let Some(start) = start {
            self.do_seek(node, start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fragment_start;

    #[test]
    fn a_media_fragment_gives_its_start_time() {
        assert_eq!(fragment_start("a.mp4#t=1.0"), Some(1.0));
        assert_eq!(fragment_start("a.mp4#t=10"), Some(10.0));
        assert_eq!(fragment_start("a.mp4#t=npt:1:30.5,2:00"), Some(90.5));
        assert_eq!(fragment_start("a.mp4#t=0:01:00"), Some(60.0));
        assert_eq!(fragment_start("a.mp4#x=1&t=3"), Some(3.0));
        assert_eq!(fragment_start("a.mp4#t=,20"), None);
        assert_eq!(fragment_start("a.mp4#t=x"), None);
        assert_eq!(fragment_start("a.mp4#t=-1"), None);
        assert_eq!(fragment_start("a.mp4"), None);
    }
}
