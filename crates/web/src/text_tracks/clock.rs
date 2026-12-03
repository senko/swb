//! The cues of text tracks on the media clock (M15 step 4b): HTML "time
//! marches on" (<https://html.spec.whatwg.org/multipage/media.html#time-marches-on>)
//! for the tracks of one media element. It moves the active flags of the
//! cues to the playback position, queues the `enter`, `exit` and `cuechange`
//! events, fires them in the order that Chromium uses, and tells the engine
//! the next boundary (`media_set_cues`). The records and the tasks that
//! start these functions are in the parent module; the pure structure of the
//! cues of a track is `cue_timeline.rs`.

use std::collections::{HashMap, HashSet};

use swb_dom::NodeId;
use swb_js::{Runtime, VmResult};

use super::{
    CueRef, Pending, TrackRef, TrackTask, list_tracks, pending_limit, queue, store, store_mut,
};
use crate::cue_timeline::{Change, CueId, Span};
use crate::events::Extra;
use crate::generated as g;
use crate::generated::types::TextTrackMode;
use crate::host::{CueCause, MediaCommand};
use crate::state::engine_mut;

/// HTML "time marches on" for the media element `media`: moves the active
/// flags of its enabled tracks to the playback position now and notes the
/// events of the changes (`seeked`: the position changed by a seek or a
/// load, `jump` in [`TrackCues::catch_up`](crate::cue_timeline::TrackCues::catch_up)).
/// A cue with `pauseOnExit` that
/// exits pauses the element (measured: also when a seek makes it exit). The
/// events wait in the element's list until [`flush`]. Returns the clock that
/// it read.
pub(super) fn advance(
    rt: &mut Runtime,
    media: NodeId,
    seeked: bool,
) -> VmResult<crate::host::CueClock> {
    let clock = engine_mut(rt)?.media_cue_clock(media);
    if !clock.started {
        return Ok(clock);
    }
    let jump = seeked || clock.seeking;
    let mut found = Vec::new();
    let mut pause = false;
    let tracks = list_tracks(rt, media)?;
    let limit = pending_limit(&tracks);
    for track in &tracks {
        let mut rec = track.borrow_mut();
        if !rec.cues.enabled() {
            continue;
        }
        let id = rec.id;
        for change in rec.cues.catch_up(clock.position_us, jump) {
            pause |= !change.enter && change.payload.borrow().cue.pause_on_exit;
            found.push(Pending { track: id, change });
        }
    }
    if !found.is_empty() {
        store_mut(rt)?
            .medias
            .entry(media)
            .or_default()
            .push_pending(found, limit);
    }
    if pause {
        // The `pause` event is queued in the engine: the events of the cues
        // come after it, in the engine's `CueCause::Fire` task (measured:
        // `pause`, `exit`, `cuechange`). Every flush waits for that task, from
        // any caller of this function (the M15 step 4b review).
        engine_mut(rt)?.media_command(media, MediaCommand::Pause);
        store_mut(rt)?.medias.entry(media).or_default().held = true;
        engine_mut(rt)?.media_queue_cue_events(media);
    }
    Ok(clock)
}

/// Makes the flags of the tracks of `media` match their modes (a track is
/// enabled while its mode is `hidden` or `showing`): a track that is not
/// enabled any more loses its flags and its waiting events, silently; one
/// that is gets the flags at the position and an `enter` for each cue that
/// contains it (measured: `disabled` to `hidden` fires `enter` and
/// `cuechange`).
pub(super) fn reconcile(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    let tracks = list_tracks(rt, media)?;
    let told = store(rt)?
        .medias
        .get(&media)
        .and_then(|m| m.sent)
        .is_some_and(|(watching, _)| watching);
    if !told
        && tracks
            .iter()
            .all(|t| t.borrow().mode == TextTrackMode::Disabled)
    {
        return Ok(());
    }
    let mut dropped = Vec::new();
    for track in &tracks {
        let mut rec = track.borrow_mut();
        if rec.mode == TextTrackMode::Disabled && rec.cues.enabled() {
            rec.cues.disable();
            dropped.push(rec.id);
        }
    }
    if !dropped.is_empty() {
        let m = store_mut(rt)?.medias.entry(media).or_default();
        m.pending.retain(|p| !dropped.contains(&p.track));
        m.overflow.retain(|t| !dropped.contains(t));
    }
    let clock = advance(rt, media, false)?;
    let started = clock.started;
    for track in &tracks {
        let entered = {
            let mut rec = track.borrow_mut();
            if rec.mode == TextTrackMode::Disabled || rec.cues.enabled() || rec.media != Some(media)
            {
                continue;
            }
            if started {
                rec.cues.enable(clock.position_us)
            } else {
                rec.cues.enable_unprimed();
                Vec::new()
            }
        };
        note_enters(rt, media, track, &entered)?;
    }
    finish(rt, media)
}

/// Before a change of a cue of `track`: the flags of its media element come
/// to the position now (HTML "time marches on" does not wait for the
/// change). The media element, if the track is in the list of one.
pub(super) fn prepare(rt: &mut Runtime, track: &TrackRef) -> VmResult<Option<NodeId>> {
    let media = track.borrow().media;
    if let Some(media) = media {
        advance(rt, media, false)?;
    }
    Ok(media)
}

/// Notes the `enter` events of the cues `ids` of `track` for `media`.
pub(super) fn note_enters(
    rt: &mut Runtime,
    media: NodeId,
    track: &TrackRef,
    ids: &[CueId],
) -> VmResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let (id, changes) = {
        let rec = track.borrow();
        let changes: Vec<Change<CueRef>> = ids
            .iter()
            .filter_map(|&c| rec.cues.enter_change(c))
            .collect();
        (rec.id, changes)
    };
    let limit = pending_limit(&list_tracks(rt, media)?);
    store_mut(rt)?
        .medias
        .entry(media)
        .or_default()
        .push_pending(
            changes
                .into_iter()
                .map(|change| Pending { track: id, change }),
            limit,
        );
    Ok(())
}

/// After a change of the cues of `media`: queues the task that fires the
/// waiting events, and tells the engine the next boundary.
pub(super) fn finish(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    let m = store_mut(rt)?.medias.entry(media).or_default();
    let queue_fire = !m.pending.is_empty() && !std::mem::replace(&mut m.fire_queued, true);
    if queue_fire {
        queue(rt, TrackTask::Fire(media))?;
    }
    publish(rt, media, false)
}

/// Tells the engine whether a track of `media` is enabled and the smallest
/// boundary of the enabled tracks (`force`: also when it is what the engine
/// was told last: a task of the engine asks for an answer).
fn publish(rt: &mut Runtime, media: NodeId, force: bool) -> VmResult<()> {
    let mut watching = false;
    let mut boundary: Option<i64> = None;
    for track in list_tracks(rt, media)? {
        let rec = track.borrow();
        if rec.cues.enabled() {
            watching = true;
            boundary = boundary.into_iter().chain(rec.cues.next_boundary()).min();
        }
    }
    let state = (watching, boundary);
    let m = store_mut(rt)?.medias.entry(media).or_default();
    if !force && m.sent == Some(state) {
        return Ok(());
    }
    m.sent = Some(state);
    engine_mut(rt)?.media_set_cues(media, watching, boundary);
    Ok(())
}

/// A cue of a track got new times: it leaves the timeline and joins it
/// again (measured: it fires `enter` again if it is active after the
/// change, and leaves silently), and the cue order follows.
pub(super) fn retime(rt: &mut Runtime, cue: &CueRef) -> VmResult<()> {
    let Some(track) = cue.borrow().track.upgrade() else {
        return Ok(());
    };
    let media = prepare(rt, &track)?;
    let (serial, span) = {
        let c = cue.borrow();
        (c.serial, Span::from_seconds(c.cue.start, c.cue.end))
    };
    let entered = track.borrow_mut().cues.retime(serial, span);
    if let Some(media) = media {
        if entered {
            note_enters(rt, media, &track, &[serial])?;
        }
        finish(rt, media)?;
    }
    Ok(())
}

/// The task of the engine (`MediaTask::Cues`): the position passed a
/// boundary, a seek ended or playback started (the cues are live from the
/// first of these on, `CueClock::started`), or the element loaded again (the
/// flags are forgotten). Moves the flags, fires the events and answers with
/// the next boundary.
pub(crate) fn cues_task(rt: &mut Runtime, media: NodeId, cause: CueCause) -> VmResult<()> {
    let result = match cause {
        CueCause::Load => {
            let m = store_mut(rt)?.medias.entry(media).or_default();
            m.pending.clear();
            m.overflow.clear();
            for track in list_tracks(rt, media)? {
                track.borrow_mut().cues.unprime();
            }
            Ok(())
        }
        // A seek is a jump: no cue is missed. The start of playback is not:
        // the position moves by playback from the position of the flags.
        CueCause::Boundary | CueCause::Jump | CueCause::Play => {
            advance(rt, media, cause == CueCause::Jump).and_then(|_| flush_unless_held(rt, media))
        }
        // The events that the engine queued before this task are delivered.
        CueCause::Fire => {
            if let Some(m) = store_mut(rt)?.medias.get_mut(&media) {
                m.held = false;
            }
            return flush(rt, media);
        }
    };
    // The engine waits for the answer, also after an error.
    publish(rt, media, true)?;
    result
}

/// The task that fires the events that a change left ([`finish`]).
pub(super) fn fire_task(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    if let Some(m) = store_mut(rt)?.medias.get_mut(&media) {
        m.fire_queued = false;
    }
    flush_unless_held(rt, media)
}

/// [`flush`], unless the events wait for the engine's task that comes after
/// the `pause` of a `pauseOnExit` cue ([`advance`]).
fn flush_unless_held(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    if store(rt)?.medias.get(&media).is_some_and(|m| m.held) {
        return Ok(());
    }
    flush(rt, media)
}

/// Fires the waiting events of `media`: the `enter` and `exit` events of
/// the cues sorted by time (the start for `enter`, the later of the end and
/// the start for `exit`), then by the cue order of the media element's
/// tracks (HTML "time marches on" steps 15 and 16; measured with two
/// tracks: `enter` and `exit` events are merged by time across tracks), and
/// then `cuechange` at each track with an event, in the order of the list,
/// at the track and at its `track` element. A cue without a wrapper has no
/// listener and costs no dispatch.
fn flush(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    let (mut events, lost) = match store_mut(rt)?.medias.get_mut(&media) {
        Some(m) => (
            std::mem::take(&mut m.pending),
            std::mem::take(&mut m.overflow),
        ),
        None => return Ok(()),
    };
    if events.is_empty() {
        return Ok(());
    }
    let tracks = list_tracks(rt, media)?;
    let index: HashMap<u64, usize> = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.borrow().id, i))
        .collect();
    events.sort_by_cached_key(|p| {
        (
            p.change.time,
            index.get(&p.track).copied().unwrap_or(usize::MAX),
            p.change.order,
            !p.change.enter,
        )
    });
    for event in &events {
        let wrapper = event.change.payload.borrow().wrapper;
        if let Some(object) = wrapper {
            let kind = if event.change.enter { "enter" } else { "exit" };
            crate::events::fire_at_object(rt, object, g::EVENT, kind, false, Extra::None)?;
        }
    }
    let mut affected: HashSet<u64> = events.iter().map(|p| p.track).collect();
    affected.extend(lost);
    for track in &tracks {
        let (id, wrapper, element) = {
            let rec = track.borrow();
            (rec.id, rec.wrapper, rec.element)
        };
        if !affected.remove(&id) {
            continue;
        }
        if let Some(object) = wrapper {
            crate::events::fire_at_object(rt, object, g::EVENT, "cuechange", false, Extra::None)?;
        }
        if let Some(element) = element {
            crate::scripts::fire_at_element(rt, element, "cuechange")?;
        }
    }
    Ok(())
}
