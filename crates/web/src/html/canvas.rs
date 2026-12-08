//! `HTMLCanvasElement.getContext()` (HTML §4.12.5,
//! <https://html.spec.whatwg.org/multipage/canvas.html#dom-canvas-getcontext>).
//!
//! swb has the 2D context (`2d`, M18 step 2a, ADR 0051: `crate::canvas_2d`)
//! and no WebGL, `bitmaprenderer` or `OffscreenCanvas` (M12 owner decision),
//! so the method answers `null` for every other context id: the standard
//! says `null` when the user agent does not support the context type, and a
//! canvas with a 2D context answers `null` for the others too. A page that
//! feature-detects WebGL (`MapLibre`, Matomo,
//! Leaflet's `L.Browser.canvas` test of `getContext`) then takes its path
//! for a browser without WebGL; this is also what Chromium does when WebGL
//! is off, and the OSM site shows its WebGL message then. The checks of the
//! arguments are Chromium's (measured, probe cases `canvas-2d-context` and
//! `webgl-detection` in `tools/probes/web-osm-gaps.json`): the context id
//! is required and converted to a string; the options are read for `2d`
//! (`alpha`, the settings of `getContextAttributes()`) and ignored for the
//! other ids. `getContext` is the only member of the
//! `HTMLCanvasElement` prototype besides the reflected `width` and `height`.

use swb_dom::NodeId;
use swb_js::{Gc, Object, Value};

use crate::bindings::{self as b, Cx};
use crate::events::{DispatchTarget, TrustedEvent, fire_trusted};
use crate::generated as g;
use crate::state::WebState;

/// The context ids of WebGL (the WebGL specification: `webgl` and `webgl2`;
/// `experimental-webgl` is the legacy alias that Matomo and older pages
/// try).
fn is_webgl(context_id: &str) -> bool {
    matches!(context_id, "webgl" | "webgl2" | "experimental-webgl")
}

impl g::html_canvas_element::HTMLCanvasElementImpl for WebState {
    /// For a WebGL context id the canvas gets a `webglcontextcreationerror`
    /// event first, as the WebGL specification says when the context cannot
    /// be created (§5.2.1, "fire a WebGL context event named
    /// `webglcontextcreationerror`", before the method returns `null`):
    /// `MapLibre` listens to it and puts its `type` in the message of its
    /// error, which OpenStreetMap's code reads (`JSON.parse(error.message).type`).
    /// Departure: the event is an `Event`, not a `WebGLContextEvent` (there
    /// is no `statusMessage`; swb has no such interface).
    fn get_context(
        cx: &mut Cx<'_>,
        this: NodeId,
        context_id: String,
        options: Value,
    ) -> b::Result<Option<Gc<Object>>> {
        if context_id == "2d" {
            return crate::canvas_2d::get_context(cx, this, options);
        }
        log::debug!("canvas.getContext({context_id:?}): swb has no such context; null");
        let has_2d =
            crate::state::side_object(cx.rt, this, crate::state::Slot::Canvas2d)?.is_some();
        if is_webgl(&context_id) && !has_2d {
            let event = TrustedEvent {
                cancelable: true,
                ..TrustedEvent::new("webglcontextcreationerror")
            };
            fire_trusted(cx.rt, DispatchTarget::Node(this), &event)?;
        }
        Ok(None)
    }

    /// `toDataURL(type, quality)`: see [`crate::canvas_2d::to_data_url`].
    fn to_data_url(
        cx: &mut Cx<'_>,
        this: NodeId,
        type_: String,
        quality: Value,
    ) -> b::Result<String> {
        let _ = (type_, quality);
        crate::canvas_2d::to_data_url(cx, this)
    }
}
