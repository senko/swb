//! Text tracks for scripts (M15 step 4a, ADR 0048 section 9 and its
//! implementation notes; HTML "timed text tracks",
//! <https://html.spec.whatwg.org/multipage/media.html#timed-text-tracks>, and
//! WebVTT's API, <https://w3c.github.io/webvtt/#api>): `TextTrackList`,
//! `TextTrack`, `TextTrackCueList`, `TextTrackCue`, `VTTCue`, `TrackEvent`,
//! `HTMLTrackElement`'s members and `HTMLMediaElement.addTextTrack()`, with
//! the loading of `track` elements.
//!
//! **State.** The records live in the document's state ([`TextTracks`]), in
//! `Rc` cells that the wrappers hold too: a `TextTrack` wrapper holds its
//! [`TrackRec`], a `VTTCue` wrapper its [`CueRec`] (a cue that is in no track
//! keeps its data there), so a cue moves between tracks without copying. The
//! cues of a loaded file get a wrapper the first time a script reads them.
//! ADR 0048 section 9 put the records in the engine; they are here because
//! the Blob URLs, the cue objects and the events are all in the bindings, and
//! because step 4b gives the engine only the cue times (a call that it makes
//! from here). The decision is in the ADR's implementation notes.
//!
//! **Which tracks a media element has.** The list is the `track` children
//! of the media element in tree order, then the tracks of `addTextTrack()`.
//! [`sync`] makes the list match the DOM: a script's read of the list, of
//! `HTMLTrackElement.track`, and the engine's note that a `track` child
//! changed (`MediaTask::SyncTracks`, `media_element.rs`) run it. It queues the
//! `addtrack` and `removetrack` events as tasks, and one task for the
//! `default` attribute.
//!
//! **Lifetime.** A wrapper holds its record; a record holds its wrapper as a
//! handle that the wrapper's drop clears, and the cue wrappers of a track are
//! traced from the track. A record is never borrowed across a call that can
//! make an object (the collector traces records with `try_borrow`).
//!
//! **Cost on the page thread.** The parse of a file runs in the task of the
//! fetch (`webvtt.rs`: linear in the file, at most 4 MiB and 100,000 cues).
//! [`sync`] visits the children of the media element once per change of the
//! tree.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use swb_dom::{Attribute, ElementData, LocalName, NodeData, NodeId, QualName, ns};
use swb_js::{Gc, Object, Runtime, Tracer, Value, VmResult};

use crate::bindings::{self as b, Cx, Exception, Platform};
use crate::event_loop::{Task, queue_task};
use crate::events::{Extra, TargetData};
use crate::generated as g;
use crate::generated::types::{TextTrackKind, TextTrackMode};
use crate::state::{
    Slot, WebState, dom, dom_mut, engine_mut, set_side_object, side_object, state_mut,
};
use crate::webvtt::{self, Cue, CueNode, Line, Tag};

/// The most text tracks that one media element has.
pub(crate) const MAX_TRACKS: usize = 256;

/// A track record.
pub(crate) type TrackRef = Rc<RefCell<TrackRec>>;
/// A cue record.
pub(crate) type CueRef = Rc<RefCell<CueRec>>;

/// The data of a cue and where it is.
#[derive(Debug)]
pub(crate) struct CueRec {
    /// The cue's values.
    pub(crate) cue: Cue,
    /// The track whose list has the cue.
    track: Weak<RefCell<TrackRec>>,
    /// The cue's wrapper, if it has one (the wrapper's drop clears it).
    wrapper: Option<Gc<Object>>,
}

/// A text track.
#[derive(Debug)]
pub(crate) struct TrackRec {
    /// The key in [`TextTracks::ids`] and in the tasks.
    id: u64,
    /// The media element whose list has the track.
    media: Option<NodeId>,
    /// The `track` element of the track, if it has one.
    element: Option<NodeId>,
    /// `kind`, `label`, `language` and `id` of a track without element
    /// (`addTextTrack()`); an element's track reads its attributes.
    kind: TextTrackKind,
    label: String,
    language: String,
    mode: TextTrackMode,
    /// `readyState` of the `track` element: 0 none, 1 loading, 2 loaded, 3
    /// error.
    ready_state: u16,
    /// True once a load was queued (a track loads once).
    load_queued: bool,
    /// The cues, sorted by start time.
    cues: Vec<CueRef>,
    /// The wrapper objects that were made.
    wrapper: Option<Gc<Object>>,
    cue_list: Option<Gc<Object>>,
    active_list: Option<Gc<Object>>,
}

/// The tracks of one media element.
#[derive(Debug, Default)]
struct MediaTracks {
    /// The tracks of the `track` children, in tree order.
    element_tracks: Vec<TrackRef>,
    /// The tracks that `addTextTrack()` made.
    added: Vec<TrackRef>,
    /// The structure generation of the DOM at the last [`sync`].
    synced_at: Option<u64>,
    /// The task of the `default` attributes waits.
    defaults_pending: bool,
}

/// The text tracks of a document.
#[derive(Debug, Default)]
pub(crate) struct TextTracks {
    medias: HashMap<NodeId, MediaTracks>,
    /// The record of each `track` element that has one.
    elements: HashMap<NodeId, TrackRef>,
    /// The tracks that are in a list, or left it and wait for `removetrack`.
    ids: HashMap<u64, TrackRef>,
    /// The loader's requests of tracks: its id, the track's.
    fetches: HashMap<u64, u64>,
    next_id: u64,
}

impl TextTracks {
    /// Reports the wrappers to the collector.
    pub(crate) fn trace(&self, tracer: &mut Tracer<'_>) {
        for track in self.ids.values().chain(self.elements.values()) {
            trace_track(track, tracer);
        }
    }

    /// The track of the loader's request `fetch`, once.
    pub(crate) fn take_fetch(&mut self, fetch: u64) -> Option<u64> {
        self.fetches.remove(&fetch)
    }
}

/// Reports the wrappers of a track and of its cues.
fn trace_track(track: &TrackRef, tracer: &mut Tracer<'_>) {
    let Ok(rec) = track.try_borrow() else {
        return;
    };
    for object in [rec.wrapper, rec.cue_list, rec.active_list]
        .into_iter()
        .flatten()
    {
        tracer.object(object);
    }
    for cue in &rec.cues {
        if let Ok(cue) = cue.try_borrow()
            && let Some(object) = cue.wrapper
        {
            tracer.object(object);
        }
    }
}

/// What a wrapper of this module is.
#[derive(Debug)]
pub(crate) enum TrackData {
    /// `textTracks` of a media element.
    List(NodeId),
    /// A `TextTrack`.
    Track(TrackRef),
    /// `cues` (or `activeCues` with `active`) of a track.
    CueList { track: TrackRef, active: bool },
    /// A `VTTCue`.
    Cue(CueRef),
}

impl TrackData {
    /// Reports the objects that the wrapper keeps alive.
    pub(crate) fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            TrackData::Track(track) | TrackData::CueList { track, .. } => {
                trace_track(track, tracer);
            }
            TrackData::List(_) | TrackData::Cue(_) => {}
        }
    }
}

impl Drop for TrackData {
    /// The record forgets the wrapper that the collector frees.
    fn drop(&mut self) {
        match self {
            TrackData::Track(track) => {
                if let Ok(mut rec) = track.try_borrow_mut() {
                    rec.wrapper = None;
                }
            }
            TrackData::CueList { track, active } => {
                if let Ok(mut rec) = track.try_borrow_mut() {
                    if *active {
                        rec.active_list = None;
                    } else {
                        rec.cue_list = None;
                    }
                }
            }
            TrackData::Cue(cue) => {
                if let Ok(mut rec) = cue.try_borrow_mut() {
                    rec.wrapper = None;
                }
            }
            TrackData::List(_) => {}
        }
    }
}

/// The tasks of this module (`event_loop::Task::TextTrack`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackTask {
    /// `addtrack` or `removetrack` at the list of `media`, for the track.
    ListEvent {
        media: NodeId,
        kind: &'static str,
        track: u64,
    },
    /// `change` at the list of the media element.
    Change(NodeId),
    /// `load` or `error` at a `track` element.
    ElementEvent { node: NodeId, kind: &'static str },
    /// Start the fetch of a track.
    StartLoad(u64),
    /// Apply the `default` attribute of the tracks of a media element.
    Defaults(NodeId),
}

/// Runs a task of this module.
pub(crate) fn run_task(rt: &mut Runtime, task: TrackTask) -> VmResult<()> {
    match task {
        TrackTask::ListEvent { media, kind, track } => list_event_task(rt, media, kind, track),
        TrackTask::Change(media) => fire_list_event(rt, media, "change", None),
        TrackTask::ElementEvent { node, kind } => crate::scripts::fire_at_element(rt, node, kind),
        TrackTask::StartLoad(track) => start_load(rt, track),
        TrackTask::Defaults(media) => run_defaults(rt, media),
    }
}

fn queue(rt: &mut Runtime, task: TrackTask) -> VmResult<()> {
    queue_task(rt, Task::TextTrack(task))
}

// ----- Records -----

fn store(rt: &Runtime) -> VmResult<&TextTracks> {
    Ok(&crate::state::state(rt)?.doc.text_tracks)
}

fn store_mut(rt: &mut Runtime) -> VmResult<&mut TextTracks> {
    Ok(&mut state_mut(rt)?.doc.text_tracks)
}

fn new_rec(store: &mut TextTracks, element: Option<NodeId>, kind: TextTrackKind) -> TrackRef {
    store.next_id += 1;
    Rc::new(RefCell::new(TrackRec {
        id: store.next_id,
        media: None,
        element,
        kind,
        label: String::new(),
        language: String::new(),
        mode: TextTrackMode::Disabled,
        ready_state: 0,
        load_queued: false,
        cues: Vec::new(),
        wrapper: None,
        cue_list: None,
        active_list: None,
    }))
}

/// The attribute `name` of the element `node`.
fn attribute(rt: &Runtime, node: NodeId, name: &str) -> VmResult<Option<String>> {
    Ok(dom(rt)?
        .element(node)
        .and_then(|e| e.attr(name))
        .map(str::to_owned))
}

/// The `kind` of a `track` element: missing `subtitles`, an unknown value
/// `metadata` (HTML "kind" attribute; Chromium, measured).
fn element_kind(value: Option<&str>) -> TextTrackKind {
    match value.map(str::to_ascii_lowercase).as_deref() {
        None | Some("" | "subtitles") => TextTrackKind::Subtitles,
        Some("captions") => TextTrackKind::Captions,
        Some("descriptions") => TextTrackKind::Descriptions,
        Some("chapters") => TextTrackKind::Chapters,
        Some(_) => TextTrackKind::Metadata,
    }
}

/// The record of the `track` element `element`, made at its first use.
fn element_rec(rt: &mut Runtime, element: NodeId) -> VmResult<TrackRef> {
    if let Some(rec) = store(rt)?.elements.get(&element) {
        return Ok(Rc::clone(rec));
    }
    let kind = element_kind(attribute(rt, element, "kind")?.as_deref());
    let store = store_mut(rt)?;
    let rec = new_rec(store, Some(element), kind);
    store.elements.insert(element, Rc::clone(&rec));
    Ok(rec)
}

/// The `track` children of `media`, in tree order; at most [`MAX_TRACKS`] + 1.
fn track_children(rt: &Runtime, media: NodeId) -> VmResult<Vec<NodeId>> {
    let dom = dom(rt)?;
    Ok(std::iter::successors(dom.first_element_child(media), |&c| {
        dom.next_sibling_element(c)
    })
    .filter(|&c| dom.is_html_element(c, &swb_dom::local_name!("track")))
    .take(MAX_TRACKS + 1)
    .collect())
}

/// The tracks of the list of `media`, in order. The caller synchronized.
fn list_tracks(rt: &Runtime, media: NodeId) -> VmResult<Vec<TrackRef>> {
    Ok(store(rt)?.medias.get(&media).map_or_else(Vec::new, |m| {
        m.element_tracks.iter().chain(&m.added).cloned().collect()
    }))
}

/// Makes the list of `media` match its `track` children (HTML "the list of
/// text tracks": the elements' tracks in tree order, then the added ones).
/// New tracks queue `addtrack`, removed ones `removetrack`; a new track with
/// a mode starts its load, and one `default` task follows.
pub(crate) fn sync(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    let generation = dom(rt)?.structure_generation();
    if store(rt)?
        .medias
        .get(&media)
        .is_some_and(|m| m.synced_at == Some(generation))
    {
        return Ok(());
    }
    let children = track_children(rt, media)?;
    let added_count = store(rt)?.medias.get(&media).map_or(0, |m| m.added.len());
    let room = MAX_TRACKS.saturating_sub(added_count);
    if children.len() > room {
        log::warn!(
            "a media element has more than {MAX_TRACKS} text tracks: the others are ignored"
        );
    }
    let children = &children[..children.len().min(room)];
    let mut recs = Vec::with_capacity(children.len());
    for &child in children {
        recs.push(element_rec(rt, child)?);
    }
    let old: Vec<TrackRef> = {
        let m = store_mut(rt)?.medias.entry(media).or_default();
        m.synced_at = Some(generation);
        std::mem::replace(&mut m.element_tracks, recs.clone())
    };
    let mut events = Vec::new();
    for track in &old {
        if !recs.iter().any(|r| Rc::ptr_eq(r, track)) {
            let mut rec = track.borrow_mut();
            // A track in another list already (`join_list`) stays there.
            if rec.media == Some(media) {
                rec.media = None;
            }
            events.push((media, "removetrack", rec.id));
        }
    }
    let mut started = Vec::new();
    let mut any_added = false;
    for track in &recs {
        if !old.iter().any(|o| Rc::ptr_eq(o, track)) {
            join_list(rt, media, track, &mut events, &mut started)?;
            any_added = true;
        }
    }
    for (list, kind, track) in events {
        queue(
            rt,
            TrackTask::ListEvent {
                media: list,
                kind,
                track,
            },
        )?;
    }
    for track in started {
        queue(rt, TrackTask::StartLoad(track))?;
    }
    if any_added {
        let m = store_mut(rt)?.medias.entry(media).or_default();
        if !std::mem::replace(&mut m.defaults_pending, true) {
            queue(rt, TrackTask::Defaults(media))?;
        }
    }
    Ok(())
}

/// A list event to queue: the media element, `addtrack` or `removetrack`,
/// the track.
type ListEvent = (NodeId, &'static str, u64);

/// Puts the new `track` in the list of `media`, and queues its load if it
/// has a mode. A track that is still in the list of another media element
/// (it moved there, and that list was not synchronized since) leaves that
/// list first: `removetrack` there comes before `addtrack` here, as in
/// Chromium (measured: also when a script reads the new list first).
fn join_list(
    rt: &mut Runtime,
    media: NodeId,
    track: &TrackRef,
    events: &mut Vec<ListEvent>,
    started: &mut Vec<u64>,
) -> VmResult<()> {
    let (id, previous) = {
        let mut rec = track.borrow_mut();
        let previous = rec.media.filter(|&m| m != media);
        rec.media = Some(media);
        if rec.mode != TextTrackMode::Disabled && !rec.load_queued {
            rec.load_queued = true;
            started.push(rec.id);
        }
        (rec.id, previous)
    };
    let store = store_mut(rt)?;
    if let Some(other) = previous {
        if let Some(m) = store.medias.get_mut(&other) {
            m.element_tracks.retain(|r| !Rc::ptr_eq(r, track));
        }
        events.push((other, "removetrack", id));
    }
    events.push((media, "addtrack", id));
    store.ids.insert(id, Rc::clone(track));
    Ok(())
}

/// The task of a list event: fires it, and forgets a removed track that is
/// in no list (not one that moved to another media element's list).
fn list_event_task(
    rt: &mut Runtime,
    media: NodeId,
    kind: &'static str,
    track: u64,
) -> VmResult<()> {
    let Some(rec) = store(rt)?.ids.get(&track).cloned() else {
        return Ok(());
    };
    fire_list_event(rt, media, kind, Some(&rec))?;
    if kind == "removetrack" {
        let (in_list, element, has_wrapper) = {
            let r = rec.borrow();
            (r.media.is_some(), r.element, r.wrapper.is_some())
        };
        if !in_list {
            let store = store_mut(rt)?;
            store.ids.remove(&track);
            if let Some(element) = element
                && !has_wrapper
            {
                store.elements.remove(&element);
            }
        }
    }
    Ok(())
}

/// Fires `kind` at the list of `media`: a `TrackEvent` for `addtrack` and
/// `removetrack`. A list that no script read has no listener.
fn fire_list_event(
    rt: &mut Runtime,
    media: NodeId,
    kind: &str,
    track: Option<&TrackRef>,
) -> VmResult<()> {
    let Some(list) = side_object(rt, media, Slot::TextTracks)? else {
        return Ok(());
    };
    match track {
        Some(track) => {
            let realm = crate::state::doc_realm(rt)?;
            let wrapper = track_wrapper(rt, realm, track)?;
            let extra = Extra::Other(Box::new(crate::events::misc::Other::Track {
                track: Some(wrapper),
            }));
            crate::events::fire_at_object(rt, list, g::TRACK_EVENT, kind, false, extra)?;
        }
        None => {
            crate::events::fire_at_object(rt, list, g::EVENT, kind, false, Extra::None)?;
        }
    }
    Ok(())
}

/// Queues a `change` event of the list of `media`. Each change of a mode
/// queues one (measured: two changes in one task gave two events; the
/// specification joins them).
fn queue_change(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    queue(rt, TrackTask::Change(media))
}

/// The task of the `default` attribute: the first track with it becomes
/// `hidden` (kind `metadata`) or `showing`, if no track of the element is
/// enabled (measured: of three tracks, two with `default`, only the first
/// became `showing`).
fn run_defaults(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    if let Some(m) = store_mut(rt)?.medias.get_mut(&media) {
        m.defaults_pending = false;
    }
    let tracks = list_tracks(rt, media)?;
    if tracks
        .iter()
        .any(|t| t.borrow().mode != TextTrackMode::Disabled)
    {
        return Ok(());
    }
    for track in &tracks {
        let Some(element) = track.borrow().element else {
            continue;
        };
        if attribute(rt, element, "default")?.is_none() {
            continue;
        }
        let kind = element_kind(attribute(rt, element, "kind")?.as_deref());
        let mode = if kind == TextTrackKind::Metadata {
            TextTrackMode::Hidden
        } else {
            TextTrackMode::Showing
        };
        return set_mode(rt, track, mode);
    }
    Ok(())
}

/// Sets the mode of a track: a change queues the `change` event, and a mode
/// other than `disabled` starts the load of a `track` element once.
fn set_mode(rt: &mut Runtime, track: &TrackRef, mode: TextTrackMode) -> VmResult<()> {
    let (media, start) = {
        let mut rec = track.borrow_mut();
        if rec.mode == mode {
            return Ok(());
        }
        rec.mode = mode;
        let start = mode != TextTrackMode::Disabled
            && rec.element.is_some()
            && rec.media.is_some()
            && !rec.load_queued;
        rec.load_queued |= start;
        (rec.media, start.then_some(rec.id))
    };
    if let Some(media) = media {
        queue_change(rt, media)?;
    }
    if let Some(id) = start {
        queue(rt, TrackTask::StartLoad(id))?;
    }
    Ok(())
}

// ----- Loading -----

/// The task that starts the fetch of a track's file (HTML "start the track
/// processing model": the fetch has the CORS mode of the media element's
/// `crossorigin` attribute; without one a request to another origin fails).
fn start_load(rt: &mut Runtime, id: u64) -> VmResult<()> {
    let Some(track) = store(rt)?.ids.get(&id).cloned() else {
        return Ok(());
    };
    let (element, media) = {
        let rec = track.borrow();
        if rec.mode == TextTrackMode::Disabled || rec.ready_state != 0 {
            return Ok(());
        }
        (rec.element, rec.media)
    };
    let (Some(element), Some(media)) = (element, media) else {
        return Ok(());
    };
    let src = attribute(rt, element, "src")?.unwrap_or_default();
    let crossorigin = attribute(rt, media, "crossorigin")?;
    let url = if src.is_empty() {
        None
    } else {
        engine_mut(rt)?
            .parse_url(&src)
            .and_then(|u| swb_net::Url::parse(&u).ok())
    };
    let started = match url {
        Some(url) => {
            let mut request = swb_net::Request::get(url, swb_net::Destination::Track);
            match crossorigin {
                None => request.mode = swb_net::RequestMode::SameOrigin,
                Some(value) => {
                    request.mode = swb_net::RequestMode::Cors;
                    request.credentials = if value.eq_ignore_ascii_case("use-credentials") {
                        swb_net::CredentialsMode::Include
                    } else {
                        swb_net::CredentialsMode::SameOrigin
                    };
                }
            }
            request.exposed_to_script = true;
            crate::fetch::start_request(rt, request)?
        }
        None => None,
    };
    match started {
        Some(fetch) => {
            track.borrow_mut().ready_state = 1;
            store_mut(rt)?.fetches.insert(fetch, id);
            Ok(())
        }
        None => finish_load(rt, &track, None),
    }
}

/// The loader's answer for a track's request (`fetch/mod.rs`).
pub(crate) fn fetch_completed(
    rt: &mut Runtime,
    track: u64,
    result: Result<swb_net::Response, swb_net::NetError>,
) -> VmResult<()> {
    let Some(rec) = store(rt)?.ids.get(&track).cloned() else {
        return Ok(());
    };
    let parsed = match result {
        Ok(response) if response.is_success() => match webvtt::parse_bytes(&response.body) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                log::warn!("{}: not a WebVTT file ({error:?})", response.url);
                None
            }
        },
        Ok(response) => {
            log::warn!(
                "{}: the text track failed: HTTP {}",
                response.url,
                response.status
            );
            None
        }
        Err(error) => {
            log::debug!("a text track failed: {error}");
            None
        }
    };
    finish_load(rt, &rec, parsed)
}

/// The end of a load: the cues and `load`, or `error`.
fn finish_load(rt: &mut Runtime, track: &TrackRef, parsed: Option<webvtt::Parsed>) -> VmResult<()> {
    let weak = Rc::downgrade(track);
    let ok = parsed.is_some();
    let cues: Vec<CueRef> = parsed
        .map(|parsed| {
            if parsed.dropped > 0 {
                log::warn!(
                    "a text track has more than {} cues: {} were dropped",
                    webvtt::MAX_CUES,
                    parsed.dropped
                );
            }
            parsed
                .cues
                .into_iter()
                .map(|cue| {
                    Rc::new(RefCell::new(CueRec {
                        cue,
                        track: weak.clone(),
                        wrapper: None,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let (element, in_list) = {
        let mut rec = track.borrow_mut();
        rec.ready_state = if ok { 2 } else { 3 };
        if ok {
            for old in std::mem::replace(&mut rec.cues, cues) {
                old.borrow_mut().track = Weak::new();
            }
        }
        (rec.element, rec.media.is_some())
    };
    if let (Some(element), true) = (element, in_list) {
        let kind = if ok { "load" } else { "error" };
        queue(
            rt,
            TrackTask::ElementEvent {
                node: element,
                kind,
            },
        )?;
    }
    Ok(())
}

// ----- Wrappers -----

/// A new event target of `class` with `data`.
fn new_object(
    rt: &mut Runtime,
    realm: u32,
    class: swb_js::ClassId,
    data: TrackData,
) -> VmResult<Gc<Object>> {
    let mut target = TargetData::default();
    target.text_track = Some(Box::new(data));
    let handle = rt.alloc_host_data(target)?;
    rt.new_host_object(realm, class, handle)
}

/// The `TextTrack` of a record, the same object every time.
fn track_wrapper(rt: &mut Runtime, realm: u32, track: &TrackRef) -> VmResult<Gc<Object>> {
    if let Some(object) = track.borrow().wrapper {
        return Ok(object);
    }
    let object = new_object(rt, realm, g::TEXT_TRACK, TrackData::Track(Rc::clone(track)))?;
    track.borrow_mut().wrapper = Some(object);
    Ok(object)
}

/// The `VTTCue` of a record, the same object every time.
fn cue_wrapper(rt: &mut Runtime, realm: u32, cue: &CueRef) -> VmResult<Gc<Object>> {
    if let Some(object) = cue.borrow().wrapper {
        return Ok(object);
    }
    let object = new_object(rt, realm, g::VTT_CUE, TrackData::Cue(Rc::clone(cue)))?;
    cue.borrow_mut().wrapper = Some(object);
    Ok(object)
}

/// The data of the wrapper `this`.
fn data_of(rt: &Runtime, this: Platform) -> b::Result<&TrackData> {
    b::glue::generic_data::<TargetData>(rt, this)?
        .text_track
        .as_deref()
        .ok_or_else(|| Exception::type_error("Illegal invocation"))
}

fn track_of(rt: &Runtime, this: Platform) -> b::Result<TrackRef> {
    match data_of(rt, this)? {
        TrackData::Track(track) => Ok(Rc::clone(track)),
        _ => Err(Exception::type_error("Illegal invocation")),
    }
}

fn cue_of(rt: &Runtime, this: Platform) -> b::Result<CueRef> {
    match data_of(rt, this)? {
        TrackData::Cue(cue) => Ok(Rc::clone(cue)),
        _ => Err(Exception::type_error("Illegal invocation")),
    }
}

fn list_media(rt: &Runtime, this: Platform) -> b::Result<NodeId> {
    match data_of(rt, this)? {
        TrackData::List(media) => Ok(*media),
        _ => Err(Exception::type_error("Illegal invocation")),
    }
}

/// `textTracks` of the media element `media`: the same object every time.
pub(crate) fn text_tracks(cx: &mut Cx<'_>, media: NodeId) -> b::Result<Gc<Object>> {
    sync(cx.rt, media)?;
    if let Some(list) = side_object(cx.rt, media, Slot::TextTracks)? {
        return Ok(list);
    }
    let realm = cx.realm();
    let list = new_object(cx.rt, realm, g::TEXT_TRACK_LIST, TrackData::List(media))?;
    set_side_object(cx.rt, media, Slot::TextTracks, list)?;
    Ok(list)
}

/// The media element that the `track` element `element` is a child of.
fn media_parent(rt: &Runtime, element: NodeId) -> VmResult<Option<NodeId>> {
    let dom = dom(rt)?;
    Ok(dom.parent(element).filter(|&p| {
        dom.is_html_element(p, &swb_dom::local_name!("video"))
            || dom.is_html_element(p, &swb_dom::local_name!("audio"))
    }))
}

/// The engine's note that the `track` children of `media` changed.
pub(crate) fn sync_task(rt: &mut Runtime, media: NodeId) -> VmResult<()> {
    sync(rt, media)
}

impl g::text_track_list::TextTrackListImpl for WebState {
    fn length(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        let media = list_media(cx.rt, this)?;
        sync(cx.rt, media)?;
        Ok(u32::try_from(list_tracks(cx.rt, media)?.len()).unwrap_or(u32::MAX))
    }

    fn get_track_by_id(
        cx: &mut Cx<'_>,
        this: Platform,
        id: String,
    ) -> b::Result<Option<Gc<Object>>> {
        let media = list_media(cx.rt, this)?;
        sync(cx.rt, media)?;
        let mut found = None;
        for track in list_tracks(cx.rt, media)? {
            if track_id_attr(cx.rt, &track)? == id {
                found = Some(track);
                break;
            }
        }
        let realm = cx.realm();
        Ok(found.map(|t| track_wrapper(cx.rt, realm, &t)).transpose()?)
    }

    fn index_count(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        Self::length(cx, this)
    }

    fn indexed_getter(cx: &mut Cx<'_>, this: Platform, index: u32) -> b::Result<Gc<Object>> {
        let media = list_media(cx.rt, this)?;
        sync(cx.rt, media)?;
        let track = usize::try_from(index)
            .ok()
            .and_then(|i| list_tracks(cx.rt, media).ok()?.get(i).cloned())
            .ok_or_else(|| Exception::type_error("index out of range"))?;
        let realm = cx.realm();
        Ok(track_wrapper(cx.rt, realm, &track)?)
    }
}

/// The `id` of a track: its element's `id` attribute.
fn track_id_attr(rt: &Runtime, track: &TrackRef) -> VmResult<String> {
    let element = track.borrow().element;
    match element {
        Some(element) => Ok(attribute(rt, element, "id")?.unwrap_or_default()),
        None => Ok(String::new()),
    }
}

impl g::text_track::TextTrackImpl for WebState {
    fn kind(cx: &mut Cx<'_>, this: Platform) -> b::Result<TextTrackKind> {
        let track = track_of(cx.rt, this)?;
        let (element, kind) = {
            let rec = track.borrow();
            (rec.element, rec.kind)
        };
        Ok(match element {
            Some(element) => element_kind(attribute(cx.rt, element, "kind")?.as_deref()),
            None => kind,
        })
    }

    fn label(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        let track = track_of(cx.rt, this)?;
        let element = track.borrow().element;
        match element {
            Some(element) => Ok(attribute(cx.rt, element, "label")?.unwrap_or_default()),
            None => Ok(track.borrow().label.clone()),
        }
    }

    fn language(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        let track = track_of(cx.rt, this)?;
        let element = track.borrow().element;
        match element {
            Some(element) => Ok(attribute(cx.rt, element, "srclang")?.unwrap_or_default()),
            None => Ok(track.borrow().language.clone()),
        }
    }

    fn id(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        let track = track_of(cx.rt, this)?;
        Ok(track_id_attr(cx.rt, &track)?)
    }

    fn mode(cx: &mut Cx<'_>, this: Platform) -> b::Result<TextTrackMode> {
        Ok(track_of(cx.rt, this)?.borrow().mode)
    }

    fn set_mode(cx: &mut Cx<'_>, this: Platform, value: TextTrackMode) -> b::Result<()> {
        let track = track_of(cx.rt, this)?;
        let media = track.borrow().media;
        if let Some(media) = media {
            sync(cx.rt, media)?;
        }
        Ok(set_mode(cx.rt, &track, value)?)
    }

    /// `null` when the mode is `disabled`.
    fn cues(cx: &mut Cx<'_>, this: Platform) -> b::Result<Option<Gc<Object>>> {
        cue_list(cx, this, false)
    }

    /// `null` when the mode is `disabled`; empty until step 4b.
    fn active_cues(cx: &mut Cx<'_>, this: Platform) -> b::Result<Option<Gc<Object>>> {
        cue_list(cx, this, true)
    }

    fn add_cue(cx: &mut Cx<'_>, this: Platform, cue: Platform) -> b::Result<()> {
        let track = track_of(cx.rt, this)?;
        let cue = cue_of(cx.rt, cue)?;
        let old = cue.borrow().track.upgrade();
        if let Some(old) = &old
            && Rc::ptr_eq(old, &track)
        {
            return Ok(());
        }
        if track.borrow().cues.len() >= webvtt::MAX_CUES {
            return Err(Exception::dom(
                "QuotaExceededError",
                "A text track has too many cues.",
            ));
        }
        if let Some(old) = old {
            old.borrow_mut().cues.retain(|c| !Rc::ptr_eq(c, &cue));
        }
        let start = cue.borrow().cue.start;
        let mut rec = track.borrow_mut();
        let at = rec.cues.partition_point(|c| c.borrow().cue.start <= start);
        rec.cues.insert(at, Rc::clone(&cue));
        drop(rec);
        cue.borrow_mut().track = Rc::downgrade(&track);
        Ok(())
    }

    fn remove_cue(cx: &mut Cx<'_>, this: Platform, cue: Platform) -> b::Result<()> {
        let track = track_of(cx.rt, this)?;
        let cue = cue_of(cx.rt, cue)?;
        let mine = cue
            .borrow()
            .track
            .upgrade()
            .is_some_and(|t| Rc::ptr_eq(&t, &track));
        if !mine {
            return Err(Exception::dom(
                "NotFoundError",
                "The specified cue is not listed in the TextTrack's list of cues.",
            ));
        }
        track.borrow_mut().cues.retain(|c| !Rc::ptr_eq(c, &cue));
        cue.borrow_mut().track = Weak::new();
        Ok(())
    }
}

/// `cues` or `activeCues` of the track `this`: the same list object every
/// time, `null` while the mode is `disabled`.
fn cue_list(cx: &mut Cx<'_>, this: Platform, active: bool) -> b::Result<Option<Gc<Object>>> {
    let track = track_of(cx.rt, this)?;
    let existing = {
        let rec = track.borrow();
        if rec.mode == TextTrackMode::Disabled {
            return Ok(None);
        }
        if active {
            rec.active_list
        } else {
            rec.cue_list
        }
    };
    if let Some(list) = existing {
        return Ok(Some(list));
    }
    let realm = cx.realm();
    let list = new_object(
        cx.rt,
        realm,
        g::TEXT_TRACK_CUE_LIST,
        TrackData::CueList {
            track: Rc::clone(&track),
            active,
        },
    )?;
    let mut rec = track.borrow_mut();
    if active {
        rec.active_list = Some(list);
    } else {
        rec.cue_list = Some(list);
    }
    Ok(Some(list))
}

/// The cues that a list object shows: the track's cues, or its active
/// cues (none until step 4b).
fn list_cues(rt: &Runtime, this: Platform) -> b::Result<Vec<CueRef>> {
    match data_of(rt, this)? {
        TrackData::CueList { track, active } => Ok(if *active {
            Vec::new()
        } else {
            track.borrow().cues.clone()
        }),
        _ => Err(Exception::type_error("Illegal invocation")),
    }
}

impl g::text_track_cue_list::TextTrackCueListImpl for WebState {
    fn length(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        let n = match data_of(cx.rt, this)? {
            TrackData::CueList { track, active } => {
                if *active {
                    0
                } else {
                    track.borrow().cues.len()
                }
            }
            _ => return Err(Exception::type_error("Illegal invocation")),
        };
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    fn get_cue_by_id(cx: &mut Cx<'_>, this: Platform, id: String) -> b::Result<Option<Gc<Object>>> {
        let found = if id.is_empty() {
            None
        } else {
            list_cues(cx.rt, this)?
                .into_iter()
                .find(|c| c.borrow().cue.id == id)
        };
        let realm = cx.realm();
        Ok(found.map(|c| cue_wrapper(cx.rt, realm, &c)).transpose()?)
    }

    fn index_count(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        Self::length(cx, this)
    }

    fn indexed_getter(cx: &mut Cx<'_>, this: Platform, index: u32) -> b::Result<Gc<Object>> {
        let cue = match data_of(cx.rt, this)? {
            TrackData::CueList {
                track,
                active: false,
            } => usize::try_from(index)
                .ok()
                .and_then(|i| track.borrow().cues.get(i).cloned()),
            _ => None,
        }
        .ok_or_else(|| Exception::type_error("index out of range"))?;
        let realm = cx.realm();
        Ok(cue_wrapper(cx.rt, realm, &cue)?)
    }
}

impl g::text_track_cue::TextTrackCueImpl for WebState {
    fn track(cx: &mut Cx<'_>, this: Platform) -> b::Result<Option<Gc<Object>>> {
        let cue = cue_of(cx.rt, this)?;
        let track = cue.borrow().track.upgrade();
        let realm = cx.realm();
        Ok(track.map(|t| track_wrapper(cx.rt, realm, &t)).transpose()?)
    }

    fn id(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.id.clone())
    }

    fn set_id(cx: &mut Cx<'_>, this: Platform, value: String) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.id = value;
        Ok(())
    }

    fn start_time(cx: &mut Cx<'_>, this: Platform) -> b::Result<f64> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.start)
    }

    fn set_start_time(cx: &mut Cx<'_>, this: Platform, value: f64) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.start = value;
        Ok(())
    }

    fn end_time(cx: &mut Cx<'_>, this: Platform) -> b::Result<f64> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.end)
    }

    fn set_end_time(cx: &mut Cx<'_>, this: Platform, value: f64) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.end = value;
        Ok(())
    }

    fn pause_on_exit(cx: &mut Cx<'_>, this: Platform) -> b::Result<bool> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.pause_on_exit)
    }

    fn set_pause_on_exit(cx: &mut Cx<'_>, this: Platform, value: bool) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.pause_on_exit = value;
        Ok(())
    }
}

/// `auto`, or the number of a `(double or AutoKeyword)` value.
fn auto_or_number(cx: &mut Cx<'_>, value: Value) -> b::Result<Option<f64>> {
    if let Value::String(_) = value
        && cx.rt.to_rust_string(value)? == "auto"
    {
        return Ok(None);
    }
    Ok(Some(b::convert::double(cx.rt, value)?))
}

/// A percentage `value` from 0 to 100, else `IndexSizeError`.
fn percentage(value: f64, what: &str) -> b::Result<f64> {
    if (0.0..=100.0).contains(&value) {
        Ok(value)
    } else {
        Err(Exception::dom(
            "IndexSizeError",
            format!("The {what} provided ({value}) is outside the range (0 to 100)."),
        ))
    }
}

impl g::vtt_cue::VTTCueImpl for WebState {
    fn vertical(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(cue_of(cx.rt, this)?
            .borrow()
            .cue
            .vertical
            .as_str()
            .to_owned())
    }

    /// A value other than `""`, `rl` and `lr` is ignored.
    fn set_vertical(cx: &mut Cx<'_>, this: Platform, value: String) -> b::Result<()> {
        if let Some(vertical) = webvtt::Vertical::from_str(&value) {
            cue_of(cx.rt, this)?.borrow_mut().cue.vertical = vertical;
        }
        Ok(())
    }

    fn snap_to_lines(cx: &mut Cx<'_>, this: Platform) -> b::Result<bool> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.snap_to_lines)
    }

    fn set_snap_to_lines(cx: &mut Cx<'_>, this: Platform, value: bool) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.snap_to_lines = value;
        Ok(())
    }

    fn line(cx: &mut Cx<'_>, this: Platform) -> b::Result<Value> {
        let line = cue_of(cx.rt, this)?.borrow().cue.line;
        match line {
            Line::Number(n) => Ok(Value::number(n)),
            Line::Auto => Ok(cx.rt.string_value("auto")?),
        }
    }

    fn set_line(cx: &mut Cx<'_>, this: Platform, value: Value) -> b::Result<()> {
        let cue = cue_of(cx.rt, this)?;
        let line = auto_or_number(cx, value)?;
        cue.borrow_mut().cue.line = line.map_or(Line::Auto, Line::Number);
        Ok(())
    }

    fn position(cx: &mut Cx<'_>, this: Platform) -> b::Result<Value> {
        let position = cue_of(cx.rt, this)?.borrow().cue.position;
        match position {
            Some(n) => Ok(Value::number(n)),
            None => Ok(cx.rt.string_value("auto")?),
        }
    }

    fn set_position(cx: &mut Cx<'_>, this: Platform, value: Value) -> b::Result<()> {
        let cue = cue_of(cx.rt, this)?;
        let position = auto_or_number(cx, value)?
            .map(|n| percentage(n, "value"))
            .transpose()?;
        cue.borrow_mut().cue.position = position;
        Ok(())
    }

    fn size(cx: &mut Cx<'_>, this: Platform) -> b::Result<f64> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.size)
    }

    fn set_size(cx: &mut Cx<'_>, this: Platform, value: f64) -> b::Result<()> {
        let size = percentage(value, "value")?;
        cue_of(cx.rt, this)?.borrow_mut().cue.size = size;
        Ok(())
    }

    fn align(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.align.as_str().to_owned())
    }

    /// `middle` is `center` (Chromium); other values are ignored.
    fn set_align(cx: &mut Cx<'_>, this: Platform, value: String) -> b::Result<()> {
        if let Some(align) = webvtt::Align::from_str(&value) {
            cue_of(cx.rt, this)?.borrow_mut().cue.align = align;
        }
        Ok(())
    }

    fn text(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(cue_of(cx.rt, this)?.borrow().cue.text.clone())
    }

    fn set_text(cx: &mut Cx<'_>, this: Platform, value: String) -> b::Result<()> {
        cue_of(cx.rt, this)?.borrow_mut().cue.text = value;
        Ok(())
    }

    /// `new VTTCue(start, end, text)`: the numbers are finite (`double`).
    fn constructor(
        cx: &mut Cx<'_>,
        start_time: f64,
        end_time: f64,
        text: String,
    ) -> b::Result<Gc<Object>> {
        let rec = Rc::new(RefCell::new(CueRec {
            cue: Cue::new(start_time, end_time, text),
            track: Weak::new(),
            wrapper: None,
        }));
        let mut target = TargetData::default();
        target.text_track = Some(Box::new(TrackData::Cue(Rc::clone(&rec))));
        let handle = cx.rt.alloc_host_data(target)?;
        let object = cx.new_instance::<WebState>(handle)?;
        rec.borrow_mut().wrapper = Some(object);
        Ok(object)
    }

    /// WebVTT "WebVTT cue text parsing rules" and "DOM construction rules":
    /// a fragment of the current document.
    fn get_cue_as_html(cx: &mut Cx<'_>, this: Platform) -> b::Result<NodeId> {
        let text = cue_of(cx.rt, this)?.borrow().cue.text.clone();
        let nodes = webvtt::parse_cue_text(&text);
        let fragment = create(cx.rt, NodeData::DocumentFragment)?;
        for node in &nodes {
            append_cue_node(cx, fragment, node)?;
        }
        Ok(fragment)
    }
}

/// A new node in the current document.
fn create(rt: &mut Runtime, data: NodeData) -> b::Result<NodeId> {
    let result = dom_mut(rt)?.create_node_in(NodeId::DOCUMENT, data);
    crate::dom::dom_result(rt, result)
}

/// Appends the DOM of a cue text node to `parent`.
fn append_cue_node(cx: &mut Cx<'_>, parent: NodeId, node: &CueNode) -> b::Result<()> {
    let child = match node {
        CueNode::Text(text) => create(cx.rt, NodeData::Text(text.clone()))?,
        CueNode::Timestamp(seconds) => create(
            cx.rt,
            NodeData::ProcessingInstruction {
                target: "timestamp".to_owned(),
                data: webvtt::format_timestamp(*seconds),
            },
        )?,
        CueNode::Element {
            tag,
            classes,
            annotation,
            children,
        } => {
            let (name, annotation_attr) = match tag {
                Tag::C => ("span", None),
                Tag::V => ("span", Some("title")),
                Tag::Lang => ("span", Some("lang")),
                Tag::I => ("i", None),
                Tag::B => ("b", None),
                Tag::U => ("u", None),
                Tag::Ruby => ("ruby", None),
                Tag::Rt => ("rt", None),
            };
            let attr = |name: &str, value: String| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(name)),
                value,
            };
            let mut attrs = Vec::new();
            if let (Some(name), Some(value)) = (annotation_attr, annotation) {
                attrs.push(attr(name, value.clone()));
            }
            if !classes.is_empty() {
                attrs.push(attr("class", classes.join(" ")));
            }
            let qual = QualName::new(None, ns!(html), LocalName::from(name));
            let element = create(cx.rt, NodeData::Element(ElementData::new(qual, attrs)))?;
            for child in children {
                append_cue_node(cx, element, child)?;
            }
            element
        }
    };
    let result = dom_mut(cx.rt)?.append_child(parent, child);
    crate::dom::dom_result(cx.rt, result)
}

impl g::html_track_element::HTMLTrackElementImpl for WebState {
    fn ready_state(cx: &mut Cx<'_>, this: NodeId) -> b::Result<u16> {
        if let Some(media) = media_parent(cx.rt, this)? {
            sync(cx.rt, media)?;
        }
        Ok(store(cx.rt)?
            .elements
            .get(&this)
            .map_or(0, |t| t.borrow().ready_state))
    }

    /// `track`: the element's `TextTrack`, the same object on every read.
    fn track(cx: &mut Cx<'_>, this: NodeId) -> b::Result<Gc<Object>> {
        if let Some(media) = media_parent(cx.rt, this)? {
            sync(cx.rt, media)?;
        }
        let rec = element_rec(cx.rt, this)?;
        let realm = cx.realm();
        Ok(track_wrapper(cx.rt, realm, &rec)?)
    }
}

/// `addTextTrack(kind, label, language)` of the media element `media`: a
/// `hidden` track without element; `addtrack` follows as a task.
pub(crate) fn add_text_track(
    cx: &mut Cx<'_>,
    media: NodeId,
    kind: TextTrackKind,
    label: String,
    language: String,
) -> b::Result<Gc<Object>> {
    sync(cx.rt, media)?;
    if list_tracks(cx.rt, media)?.len() >= MAX_TRACKS {
        return Err(Exception::dom(
            "QuotaExceededError",
            "The media element has too many text tracks.",
        ));
    }
    let store = store_mut(cx.rt)?;
    let rec = new_rec(store, None, kind);
    let id = {
        let mut r = rec.borrow_mut();
        r.label = label;
        r.language = language;
        r.mode = TextTrackMode::Hidden;
        r.media = Some(media);
        r.id
    };
    store.ids.insert(id, Rc::clone(&rec));
    store
        .medias
        .entry(media)
        .or_default()
        .added
        .push(Rc::clone(&rec));
    queue(
        cx.rt,
        TrackTask::ListEvent {
            media,
            kind: "addtrack",
            track: id,
        },
    )?;
    let realm = cx.realm();
    Ok(track_wrapper(cx.rt, realm, &rec)?)
}
