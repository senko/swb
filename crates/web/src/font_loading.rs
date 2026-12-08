//! `document.fonts` (CSS Font Loading Module Level 3,
//! <https://drafts.csswg.org/css-font-loading/>; ADR 0051 section 13):
//! `FontFaceSet` (`load`, `check`, `ready`, `status`, `size`, iteration) and
//! the `FontFace` objects of the document's `@font-face` rules.
//!
//! The faces and their loading are the engine's ([`EngineHost::font_faces`]
//! and the calls next to it): a face loads when text needs it (HTML text, a
//! canvas) or when a script asks. A `load()` call keeps its promise here
//! until the faces that it found are loaded or failed; the engine tells the
//! runtime when a font file arrived ([`ScriptRuntime::fonts_settled`]), and
//! the runtime polls the faces of its calls.
//!
//! `status` is `loading` from the start of a load until the task after the
//! one that settled the promises (Chromium, measured: the `then` callback of
//! a `load()` promise still sees `loading`; [`ScriptRuntime::fonts_done`]
//! ends it and resolves `ready`). Departures: no events (`loading`,
//! `loadingdone`, `loadingerror`), no `FontFace` constructor and no
//! `loaded`, and `add`, `delete` and `clear` change nothing.

use swb_canvas::FontSpec;
use swb_dom::NodeId;
use swb_js::{Gc, Object, Runtime, Tracer, Value, VmResult};

use crate::bindings::{self as b, Cx, Exception, Platform};
use crate::generated as g;
use crate::generated::types::{FontFaceLoadStatus, FontFaceSetLoadStatus};
use crate::host::{FontFaceInfo, FontFaceStatus};
use crate::runtime::ScriptRuntime;
use crate::state::{Slot, WebState, engine_mut, no_data, same_object, state_mut};

/// The most `load()` calls that wait at the same time; further calls fail
/// with a `QuotaExceededError`.
const MAX_PENDING_LOADS: usize = 4096;

/// A `load()` call that waits for its faces.
struct PendingLoad {
    promise: Gc<Object>,
    /// The numbers of the faces that it found.
    faces: Vec<u32>,
    realm: u32,
}

/// The font loading state of a document.
#[derive(Default)]
pub(crate) struct FontsState {
    loads: Vec<PendingLoad>,
    /// The `ready` promise of the current load cycle.
    ready: Option<Ready>,
}

/// The `ready` promise of one load cycle.
#[derive(Clone, Copy)]
struct Ready {
    promise: Gc<Object>,
    realm: u32,
    /// False while it waits for the end of the load.
    resolved: bool,
}

impl FontsState {
    pub(crate) fn trace(&self, tracer: &mut Tracer<'_>) {
        for load in &self.loads {
            tracer.object(load.promise);
        }
        if let Some(ready) = &self.ready {
            tracer.object(ready.promise);
        }
    }
}

/// The data of a `FontFace` object.
struct FaceData {
    id: u32,
}

impl swb_js::GenericData for FaceData {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn heap_size(&self) -> usize {
        size_of::<FaceData>()
    }
}

impl ScriptRuntime {
    /// A font file arrived or failed (one task): settles the `load()`
    /// promises whose faces are done. True if no call waits any more: the
    /// page then runs [`ScriptRuntime::fonts_done`].
    pub fn fonts_settled(&mut self) -> bool {
        let mut waiting = false;
        let _ = self.task("a font load", |rt| {
            waiting = settle(rt).map_err(crate::runtime::task_error)?;
            Ok(())
        });
        !waiting
    }

    /// The task after the one that settled the promises: `document.fonts`
    /// stops `loading` (the engine's flag) and `ready` resolves.
    pub fn fonts_done(&mut self) {
        let _ = self.task("document.fonts.ready", |rt| {
            done(rt).map_err(crate::runtime::task_error)
        });
    }
}

/// The `FontFace` object of face `id`.
fn face_object(rt: &mut Runtime, realm: u32, id: u32) -> VmResult<Gc<Object>> {
    same_object(rt, NodeId::DOCUMENT, Slot::FontFace(id), |rt| {
        let data = rt.alloc_host_data(FaceData { id })?;
        rt.new_host_object(realm, g::FONT_FACE, data)
    })
}

/// The array of the `FontFace` objects of `ids`.
fn face_array(rt: &mut Runtime, realm: u32, ids: &[u32]) -> VmResult<Value> {
    let mut faces = Vec::with_capacity(ids.len());
    for &id in ids {
        faces.push(Value::Object(face_object(rt, realm, id)?));
    }
    Ok(Value::Object(rt.new_array_of(realm, &faces)?))
}

/// The error of a face that failed to load.
fn network_error(rt: &mut Runtime) -> VmResult<Value> {
    Ok(b::dom_exception::create(
        rt,
        0,
        g::DOM_EXCEPTION,
        "NetworkError",
        "A network error occurred.",
    )?
    .into())
}

/// Settles the `load()` promises whose faces are loaded (resolved with the
/// faces) or failed (rejected). True if some still wait.
fn settle(rt: &mut Runtime) -> VmResult<bool> {
    let loads = std::mem::take(&mut state_mut(rt)?.doc.fonts.loads);
    let mut keep = Vec::new();
    for load in loads {
        let statuses = engine_mut(rt)?.font_face_statuses(&load.faces);
        let failed = statuses
            .iter()
            .any(|s| matches!(s, None | Some(FontFaceStatus::Error)));
        let done = statuses.iter().all(|s| {
            matches!(
                s,
                None | Some(FontFaceStatus::Loaded | FontFaceStatus::Error)
            )
        });
        if failed {
            let error = network_error(rt)?;
            rt.reject_pending_promise(load.promise, error)?;
        } else if done {
            let faces = face_array(rt, load.realm, &load.faces)?;
            rt.resolve_pending_promise(load.promise, faces)?;
        } else {
            keep.push(load);
        }
    }
    let waiting = !keep.is_empty();
    // A call made while the promises were settled stays after the others.
    keep.append(&mut state_mut(rt)?.doc.fonts.loads);
    state_mut(rt)?.doc.fonts.loads = keep;
    Ok(waiting)
}

fn done(rt: &mut Runtime) -> VmResult<()> {
    let Some(ready) = state_mut(rt)?.doc.fonts.ready else {
        return Ok(());
    };
    if ready.resolved {
        return Ok(());
    }
    state_mut(rt)?.doc.fonts.ready = Some(Ready {
        resolved: true,
        ..ready
    });
    let set = fonts_object(rt, ready.realm)?;
    rt.resolve_pending_promise(ready.promise, Value::Object(set))
}

/// The `FontFaceSet` of the document.
fn fonts_object(rt: &mut Runtime, realm: u32) -> VmResult<Gc<Object>> {
    same_object(rt, NodeId::DOCUMENT, Slot::Fonts, |rt| {
        let data = no_data(rt)?;
        rt.new_host_object(realm, g::FONT_FACE_SET, data)
    })
}

/// The font of a string of `load()` or `check()`: the `font` shorthand, a
/// `SyntaxError` for another string.
fn parse(rt: &mut Runtime, method: &str, value: &str) -> b::Result<FontSpec> {
    crate::canvas_2d::parse_font(rt, None, value)?.ok_or_else(|| {
        Exception::dom(
            "SyntaxError",
            format!("Failed to execute '{method}' on 'FontFaceSet': Could not resolve '{value}' as a font."),
        )
    })
}

/// A pending promise for the faces `ids`, after asking the engine to start
/// them; it settles at once if they are done.
fn load_faces(cx: &mut Cx<'_>, ids: Vec<u32>) -> b::Result<Gc<Object>> {
    let realm = cx.realm();
    let promise = cx.rt.new_pending_promise(realm)?;
    if state_mut(cx.rt)?.doc.fonts.loads.len() >= MAX_PENDING_LOADS {
        let error = b::dom_exception::create(
            cx.rt,
            0,
            g::DOM_EXCEPTION,
            "QuotaExceededError",
            "Too many font loads are waiting.",
        )?;
        cx.rt.reject_pending_promise(promise, error.into())?;
        return Ok(promise);
    }
    engine_mut(cx.rt)?.font_faces_load(&ids);
    state_mut(cx.rt)?.doc.fonts.loads.push(PendingLoad {
        promise,
        faces: ids,
        realm,
    });
    settle(cx.rt)?;
    Ok(promise)
}

fn id_of(this: Platform, rt: &Runtime) -> b::Result<u32> {
    Ok(b::glue::generic_data::<FaceData>(rt, this)?.id)
}

/// The facts of the face `id`, or empty ones for a face that is gone.
fn info(cx: &mut Cx<'_>, this: Platform) -> b::Result<Option<FontFaceInfo>> {
    let id = id_of(this, cx.rt)?;
    Ok(engine_mut(cx.rt)?.font_face_info(id))
}

impl g::font_face::FontFaceImpl for WebState {
    fn family(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map(|f| f.family).unwrap_or_default())
    }

    fn style(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map(|f| f.style).unwrap_or_default())
    }

    fn weight(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map(|f| f.weight).unwrap_or_default())
    }

    fn stretch(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map(|f| f.stretch).unwrap_or_default())
    }

    fn unicode_range(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map(|f| f.unicode_range).unwrap_or_default())
    }

    fn variant(_cx: &mut Cx<'_>, _this: Platform) -> b::Result<String> {
        Ok("normal".to_owned())
    }

    fn feature_settings(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?
            .map(|f| f.feature_settings)
            .unwrap_or_default())
    }

    fn display(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        Ok(info(cx, this)?.map_or("auto", |f| f.display).to_owned())
    }

    fn status(cx: &mut Cx<'_>, this: Platform) -> b::Result<FontFaceLoadStatus> {
        Ok(match info(cx, this)?.map(|f| f.status) {
            Some(FontFaceStatus::Unloaded) => FontFaceLoadStatus::Unloaded,
            Some(FontFaceStatus::Loading) => FontFaceLoadStatus::Loading,
            Some(FontFaceStatus::Loaded) => FontFaceLoadStatus::Loaded,
            Some(FontFaceStatus::Error) | None => FontFaceLoadStatus::Error,
        })
    }

    fn load(cx: &mut Cx<'_>, this: Platform) -> b::Result<Gc<Object>> {
        let id = id_of(this, cx.rt)?;
        load_faces(cx, vec![id])
    }
}

impl g::font_face_set::FontFaceSetImpl for WebState {
    fn length(cx: &mut Cx<'_>, _this: Platform) -> b::Result<u32> {
        Ok(u32::try_from(engine_mut(cx.rt)?.font_face_count()).unwrap_or(u32::MAX))
    }

    fn size(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        Self::length(cx, this)
    }

    fn index_count(cx: &mut Cx<'_>, this: Platform) -> b::Result<u32> {
        Self::length(cx, this)
    }

    fn item(cx: &mut Cx<'_>, _this: Platform, index: u32) -> b::Result<Option<Gc<Object>>> {
        let Some(id) = engine_mut(cx.rt)?.font_face_id_at(index as usize) else {
            return Ok(None);
        };
        let realm = cx.realm();
        Ok(Some(face_object(cx.rt, realm, id)?))
    }

    /// Only the document's own faces: the standard's `add` of a face that is
    /// in the set does nothing, and a script cannot make another face.
    fn add(cx: &mut Cx<'_>, this: Platform, font: Value) -> b::Result<Gc<Object>> {
        if !cx.rt.implements(font, g::FONT_FACE) {
            return Err(Exception::type_error(
                "Failed to execute 'add' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.",
            ));
        }
        Ok(this.object)
    }

    fn delete(cx: &mut Cx<'_>, _this: Platform, font: Value) -> b::Result<bool> {
        if !cx.rt.implements(font, g::FONT_FACE) {
            return Err(Exception::type_error(
                "Failed to execute 'delete' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.",
            ));
        }
        Ok(false)
    }

    fn clear(_cx: &mut Cx<'_>, _this: Platform) -> b::Result<()> {
        Ok(())
    }

    /// CSS Font Loading §4.1.3 "load": the faces that match the font and
    /// text start to load; the promise resolves with them when they are
    /// loaded, and rejects with a `NetworkError` if one failed. A string
    /// that is no font rejects with a `SyntaxError`.
    fn load(cx: &mut Cx<'_>, _this: Platform, font: String, text: String) -> b::Result<Gc<Object>> {
        let spec = parse(cx.rt, "load", &font)?;
        let ids = engine_mut(cx.rt)?.font_faces_for(&spec, &text);
        load_faces(cx, ids)
    }

    /// CSS Font Loading §4.1.3 "check": false if a face that the font and
    /// text find is not loaded; true for no face (a system family, or text
    /// that no face covers).
    fn check(cx: &mut Cx<'_>, _this: Platform, font: String, text: String) -> b::Result<bool> {
        let spec = parse(cx.rt, "check", &font)?;
        let ids = engine_mut(cx.rt)?.font_faces_for(&spec, &text);
        let statuses = engine_mut(cx.rt)?.font_face_statuses(&ids);
        Ok(statuses
            .iter()
            .all(|s| matches!(s, Some(FontFaceStatus::Loaded) | None)))
    }

    fn ready(cx: &mut Cx<'_>, this: Platform) -> b::Result<Gc<Object>> {
        // One promise per load cycle (CSS Font Loading §4.1.2 "ready
        // promise"): the same object while the set is idle, a new pending
        // one when a load starts, resolved when the set is idle again.
        let realm = cx.realm();
        let loading = engine_mut(cx.rt)?.font_set_loading();
        match state_mut(cx.rt)?.doc.fonts.ready {
            Some(ready) if !ready.resolved && loading => return Ok(ready.promise),
            Some(ready) if !ready.resolved => {
                // The set is idle but the task that resolves the promise has
                // not run: resolve it now.
                cx.rt
                    .resolve_pending_promise(ready.promise, Value::Object(this.object))?;
                state_mut(cx.rt)?.doc.fonts.ready = Some(Ready {
                    resolved: true,
                    ..ready
                });
                return Ok(ready.promise);
            }
            Some(ready) if !loading => return Ok(ready.promise),
            _ => {}
        }
        let promise = cx.rt.new_pending_promise(realm)?;
        if !loading {
            cx.rt
                .resolve_pending_promise(promise, Value::Object(this.object))?;
        }
        state_mut(cx.rt)?.doc.fonts.ready = Some(Ready {
            promise,
            realm,
            resolved: !loading,
        });
        Ok(promise)
    }

    fn status(cx: &mut Cx<'_>, _this: Platform) -> b::Result<FontFaceSetLoadStatus> {
        Ok(if engine_mut(cx.rt)?.font_set_loading() {
            FontFaceSetLoadStatus::Loading
        } else {
            FontFaceSetLoadStatus::Loaded
        })
    }
}

/// `Document.fonts`: the one `FontFaceSet` of the document.
pub(crate) fn fonts(cx: &mut Cx<'_>) -> b::Result<Gc<Object>> {
    let realm = cx.realm();
    Ok(fonts_object(cx.rt, realm)?)
}
