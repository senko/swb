//! `CanvasRenderingContext2D` (HTML "the 2D rendering context",
//! <https://html.spec.whatwg.org/multipage/canvas.html#2dcontext>): the
//! bindings over `swb_canvas::Canvas` (ADR 0051).
//!
//! The engine makes the canvas of an element (`EngineHost::new_canvas`) and
//! keeps it to paint the element; the context object holds it too, so a
//! draw goes from the generated glue to the canvas without a look-up. The
//! context of an element is in the element's side table
//! ([`Slot::Canvas2d`]): `getContext('2d')` returns the same object on each
//! call. Setting `width` or `height` (also to the old value, also with
//! `setAttribute`) resets the canvas ([`size_attribute_changed`]).
//!
//! The checks and results are Chromium's (measured, `tools/probes/canvas-2d.json`):
//! invalid values of the attributes keep the old value without an
//! exception, non-finite numbers of the drawing calls draw nothing, and the
//! errors of the pixel transfers are those of the probe cases. Departures:
//! `getImageData` with `{colorSpace: 'display-p3'}` labels the sRGB pixels
//! `display-p3` (no conversion), and a context whose canvas belongs to
//! another document draws there as usual but resolves `currentcolor` with
//! the current document's styles.

// The names of the standard: a to f of a matrix, x, y, w, h.
#![allow(clippy::many_single_char_names)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use swb_canvas::{Canvas, Composite, FillStyle, Matrix, Quality};
use swb_dom::{NodeId, QualName, ns};
use swb_js::{Gc, GenericData, NativeCall, NativeReturn, Object, Runtime, Tracer, Value, VmResult};
use swb_js_text::Str16;
use swb_style::Color;

use crate::bindings::{self as b, Context, Cx, Exception, Platform};
use crate::generated as g;
use crate::generated::types::{
    CanvasColorType, CanvasRenderingContext2DSettings, CanvasToneMapping, CanvasToneMappingMode,
    DOMMatrix2DInit, ImageDataSettings, ImageSmoothingQuality, PredefinedColorSpace,
};
use crate::state::{Slot, WebState, dom, engine_mut, set_side_object, side_object};

/// The most entries of the cache of parsed `fillStyle` strings of a
/// context; a full cache starts over.
const COLOR_CACHE_ENTRIES: usize = 256;

/// The longest `fillStyle` string that the setter reads without a copy on
/// the heap (a color the game sets is 7 code units).
const SHORT_STRING: usize = 64;

/// The data of a context object.
pub(crate) struct ContextData {
    canvas: Rc<RefCell<Canvas>>,
    /// The canvas element.
    element: NodeId,
    /// The settings of `getContext` that `getContextAttributes()` returns.
    settings: Settings,
    /// The parsed `fillStyle` strings (Latin-1 bytes; `None`: invalid).
    colors: HashMap<Vec<u8>, Option<Color>>,
}

#[derive(Clone, Copy, Debug)]
struct Settings {
    alpha: bool,
    desynchronized: bool,
    will_read_frequently: bool,
    display_p3: bool,
}

impl GenericData for ContextData {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    /// The bitmap's memory counts against the document's canvas budget, not
    /// the script heap.
    fn heap_size(&self) -> usize {
        self.colors.len() * 32
    }
}

/// The data of `this`.
fn data_of(rt: &Runtime, this: Platform) -> b::Result<&ContextData> {
    b::glue::generic_data::<ContextData>(rt, this)
}

/// Runs `f` on the canvas of `this`.
fn with_canvas<R>(rt: &Runtime, this: Platform, f: impl FnOnce(&mut Canvas) -> R) -> b::Result<R> {
    let data = data_of(rt, this)?;
    let mut canvas = data
        .canvas
        .try_borrow_mut()
        .map_err(|_| Exception::type_error("the canvas is in use"))?;
    Ok(f(&mut canvas))
}

/// `getContext('2d', options)` of the canvas element `node`: its context,
/// made at the first call; `None` if the engine has no canvases.
pub(crate) fn get_context(
    cx: &mut Cx<'_>,
    node: NodeId,
    options: Value,
) -> b::Result<Option<Gc<Object>>> {
    if let Some(context) = side_object(cx.rt, node, Slot::Canvas2d)? {
        return Ok(Some(context));
    }
    let realm = cx.realm();
    let options = match options {
        Value::Undefined | Value::Null | Value::Object(_) => options,
        // Chromium ignores options that are no dictionary (`'x'`, `5`).
        _ => Value::Undefined,
    };
    let settings = CanvasRenderingContext2DSettings::from_js(cx.rt, realm, options)?;
    let size = dom(cx.rt)?
        .element(node)
        .map_or((300, 150), swb_dom::canvas_size);
    let Some(canvas) = engine_mut(cx.rt)?.new_canvas(node, size, !settings.alpha) else {
        return Ok(None);
    };
    let data = ContextData {
        canvas,
        element: node,
        settings: Settings {
            alpha: settings.alpha,
            desynchronized: settings.desynchronized,
            will_read_frequently: settings.will_read_frequently,
            display_p3: settings.color_space == PredefinedColorSpace::DisplayP3,
        },
        colors: HashMap::new(),
    };
    let data = cx.rt.alloc_host_data(data)?;
    let context = cx
        .rt
        .new_host_object(realm, g::CANVAS_RENDERING_CONTEXT2_D, data)?;
    set_side_object(cx.rt, node, Slot::Canvas2d, context)?;
    Ok(Some(context))
}

/// The attribute change steps of `width` and `height` of a canvas element
/// (HTML: "whenever the width and height content attributes are set,
/// removed, changed, or redundantly set to the value they already have"):
/// the bitmap and the context state are reset to the new size.
pub(crate) fn size_attribute_changed(
    rt: &mut Runtime,
    element: NodeId,
    name: &QualName,
) -> VmResult<()> {
    if name.ns != ns!() || !matches!(&*name.local, "width" | "height") {
        return Ok(());
    }
    let Some(context) = side_object(rt, element, Slot::Canvas2d)? else {
        return Ok(());
    };
    let Some(size) = dom(rt)?.element(element).map(swb_dom::canvas_size) else {
        return Ok(());
    };
    let Some((_, swb_js::HostData::Generic(handle))) = rt.host_object(context.into()) else {
        return Ok(());
    };
    if let Ok(data) = rt.heap().generic::<ContextData>(handle)
        && let Ok(mut canvas) = data.canvas.try_borrow_mut()
    {
        canvas.set_size(size.0, size.1);
    }
    Ok(())
}

// ----- fillStyle -----

/// `#rgb`, `#rgba`, `#rrggbb` and `#rrggbbaa` (any case, no spaces): the
/// strings that the setter parses without the CSS parser.
fn hex_color(bytes: &[u8]) -> Option<[u8; 4]> {
    let digits = bytes.strip_prefix(b"#")?;
    let nibble = |i: usize| -> Option<u8> {
        let c = *digits.get(i)?;
        (c as char).to_digit(16).and_then(|d| u8::try_from(d).ok())
    };
    let short = |i: usize| nibble(i).map(|d| d * 17);
    let long = |i: usize| Some(nibble(i)? * 16 + nibble(i + 1)?);
    match digits.len() {
        3 => Some([short(0)?, short(1)?, short(2)?, 255]),
        4 => Some([short(0)?, short(1)?, short(2)?, short(3)?]),
        6 => Some([long(0)?, long(2)?, long(4)?, 255]),
        8 => Some([long(0)?, long(2)?, long(4)?, long(6)?]),
        _ => None,
    }
}

/// The fill style of a parsed color: `currentcolor` (alone or in a mix) is
/// the canvas element's `color` now (black if it has no style).
fn fill_of(rt: &mut Runtime, element: NodeId, color: Color) -> VmResult<FillStyle> {
    let current = match color {
        Color::Rgba(_) => swb_style::Rgba::BLACK,
        _ => engine_mut(rt)?
            .computed_style(element, None)
            .map_or(swb_style::Rgba::BLACK, |s| s.color),
    };
    let (rgba, text) = swb_style::canvas_color_parts(color, current);
    Ok(FillStyle {
        color: [rgba.r, rgba.g, rgba.b, rgba.a],
        text: text.map(Rc::from),
    })
}

/// The color of the string `units`: from the cache of the context, else
/// parsed and cached. `None` for an invalid color.
fn cached_color(rt: &mut Runtime, this: Platform, key: &[u8]) -> b::Result<Option<Color>> {
    if let Some(found) = data_of(rt, this)?.colors.get(key) {
        return Ok(*found);
    }
    let text: String = key.iter().map(|&b| char::from(b)).collect();
    let color = swb_style::parse_canvas_color(&text);
    let data = b::glue::generic_data_mut::<ContextData>(rt, this)?;
    if data.colors.len() >= COLOR_CACHE_ENTRIES {
        data.colors.clear();
    }
    data.colors.insert(key.to_vec(), color);
    Ok(color)
}

/// What the setter of `fillStyle` reads of its value.
enum StyleValue {
    /// A Latin-1 string of at most [`SHORT_STRING`] bytes, copied to the
    /// stack.
    Short([u8; SHORT_STRING], usize),
    /// Another value: converted with `ToString`.
    Other(Value),
}

/// The bytes of `value` if it is a short Latin-1 string.
fn style_value(rt: &Runtime, value: Value) -> StyleValue {
    if let Value::String(s) = value
        && let Ok(string) = rt.heap().string(s)
        && let Some(Str16::Latin1(bytes)) = string.as_flat()
        && bytes.len() <= SHORT_STRING
    {
        let mut buffer = [0u8; SHORT_STRING];
        buffer[..bytes.len()].copy_from_slice(bytes);
        return StyleValue::Short(buffer, bytes.len());
    }
    StyleValue::Other(value)
}

/// The setter of `fillStyle` (HTML: a string that parses as a color sets
/// it; anything else is ignored). The common case allocates nothing: a hex
/// color is read from the string's bytes, another short string from the
/// context's cache.
fn set_fill_style(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
    b::glue::run(
        rt,
        call,
        Context::Setter("CanvasRenderingContext2D", "fillStyle"),
        g::DOM_EXCEPTION,
        |rt| {
            let this = b::glue::this_platform(rt, call, g::CANVAS_RENDERING_CONTEXT2_D)?;
            let value = rt.arg(call, 0);
            let color = match style_value(rt, value) {
                StyleValue::Short(buffer, len) => {
                    let key = &buffer[..len];
                    match hex_color(key) {
                        Some(rgba) => Some(Color::Rgba(swb_style::Rgba::new(
                            rgba[0], rgba[1], rgba[2], rgba[3],
                        ))),
                        None => cached_color(rt, this, key)?,
                    }
                }
                StyleValue::Other(value) => {
                    let text = b::convert::dom_string(rt, value)?;
                    swb_style::parse_canvas_color(&text)
                }
            };
            let Some(color) = color else {
                return Ok(Value::Undefined);
            };
            let element = data_of(rt, this)?.element;
            let fill = fill_of(rt, element, color)?;
            with_canvas(rt, this, |canvas| canvas.state_mut().fill = fill)?;
            Ok(Value::Undefined)
        },
    )
}

/// The getter of `fillStyle`: `#rrggbb` for an opaque color, else
/// `rgba(...)`, or the CSS form of a wide color.
fn fill_style(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
    b::glue::run(
        rt,
        call,
        Context::Getter("CanvasRenderingContext2D", "fillStyle"),
        g::DOM_EXCEPTION,
        |rt| {
            let this = b::glue::this_platform(rt, call, g::CANVAS_RENDERING_CONTEXT2_D)?;
            let fill = with_canvas(rt, this, |canvas| canvas.state().fill.clone())?;
            let [r, g, b, a] = fill.color;
            let text = fill.text.as_deref().map_or_else(
                || swb_style::canvas_color_text(swb_style::Rgba::new(r, g, b, a)),
                str::to_owned,
            );
            Ok(b::to_js::string(rt, &text)?)
        },
    )
}

// ----- drawImage (step 2b) -----

/// `drawImage()`: the argument counts of the three forms are checked
/// (Chromium: 3, 5 and 9 or more); the image is drawn in step 2b.
fn draw_image(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
    b::glue::run(
        rt,
        call,
        Context::Operation("CanvasRenderingContext2D", "drawImage"),
        g::DOM_EXCEPTION,
        |rt| {
            let _this = b::glue::this_platform(rt, call, g::CANVAS_RENDERING_CONTEXT2_D)?;
            let count = call.argc();
            if count < 3 {
                return Err(Exception::type_error(format!(
                    "3 arguments required, but only {count} present."
                )));
            }
            if matches!(count, 4 | 6 | 7 | 8) {
                return Err(Exception::type_error(format!(
                    "Valid arities are: [3, 5, 9], but {count} arguments provided."
                )));
            }
            log::debug!("drawImage: images are drawn from M18 step 2b");
            Ok(Value::Undefined)
        },
    )
}

// ----- ImageData -----

/// The bytes of an image of `w` by `h` pixels, or the `RangeError` of
/// Chromium when the script heap cannot hold them.
fn image_bytes(rt: &mut Runtime, w: u32, h: u32) -> b::Result<usize> {
    let out_of_memory = || Exception::range_error("Out of memory at ImageData creation");
    let bytes = u64::from(w) * u64::from(h) * 4;
    let bytes = usize::try_from(bytes).map_err(|_| out_of_memory())?;
    if !rt.array_buffer_fits(bytes) {
        return Err(out_of_memory());
    }
    Ok(bytes)
}

/// The absolute size of a `createImageData` or `getImageData` argument,
/// or the `IndexSizeError` for 0.
fn side(value: i32, what: &str) -> b::Result<u32> {
    if value == 0 {
        return Err(Exception::dom(
            "IndexSizeError",
            format!("The source {what} is 0."),
        ));
    }
    Ok(value.unsigned_abs())
}

/// A new `ImageData` of `w` by `h` transparent pixels.
fn new_image_data(cx: &mut Cx<'_>, w: u32, h: u32, display_p3: bool) -> b::Result<Gc<Object>> {
    let bytes = image_bytes(cx.rt, w, h)?;
    let mut zeros = Vec::new();
    zeros
        .try_reserve_exact(bytes)
        .map_err(|_| Exception::range_error("Out of memory at ImageData creation"))?;
    zeros.resize(bytes, 0u8);
    let realm = cx.realm();
    crate::image_data::create(cx.rt, realm, w, h, display_p3, zeros)
}

impl g::canvas_rendering_context2_d::CanvasRenderingContext2DImpl for WebState {
    fn canvas(cx: &mut Cx<'_>, this: Platform) -> b::Result<NodeId> {
        Ok(data_of(cx.rt, this)?.element)
    }

    fn global_alpha(cx: &mut Cx<'_>, this: Platform) -> b::Result<f64> {
        with_canvas(cx.rt, this, |c| c.state().global_alpha)
    }

    fn set_global_alpha(cx: &mut Cx<'_>, this: Platform, value: f64) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.set_global_alpha(value))
    }

    fn global_composite_operation(cx: &mut Cx<'_>, this: Platform) -> b::Result<String> {
        with_canvas(cx.rt, this, |c| c.state().composite.name().to_owned())
    }

    fn set_global_composite_operation(
        cx: &mut Cx<'_>,
        this: Platform,
        value: String,
    ) -> b::Result<()> {
        if let Some(op) = Composite::from_name(&value) {
            with_canvas(cx.rt, this, |c| c.state_mut().composite = op)?;
        }
        Ok(())
    }

    fn image_smoothing_enabled(cx: &mut Cx<'_>, this: Platform) -> b::Result<bool> {
        with_canvas(cx.rt, this, |c| c.state().smoothing)
    }

    fn set_image_smoothing_enabled(cx: &mut Cx<'_>, this: Platform, value: bool) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.state_mut().smoothing = value)
    }

    fn image_smoothing_quality(
        cx: &mut Cx<'_>,
        this: Platform,
    ) -> b::Result<ImageSmoothingQuality> {
        with_canvas(cx.rt, this, |c| match c.state().smoothing_quality {
            Quality::Low => ImageSmoothingQuality::Low,
            Quality::Medium => ImageSmoothingQuality::Medium,
            Quality::High => ImageSmoothingQuality::High,
        })
    }

    fn set_image_smoothing_quality(
        cx: &mut Cx<'_>,
        this: Platform,
        value: ImageSmoothingQuality,
    ) -> b::Result<()> {
        let quality = match value {
            ImageSmoothingQuality::Low => Quality::Low,
            ImageSmoothingQuality::Medium => Quality::Medium,
            ImageSmoothingQuality::High => Quality::High,
        };
        with_canvas(cx.rt, this, |c| c.state_mut().smoothing_quality = quality)
    }

    fn fill_style(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
        fill_style(rt, call)
    }

    fn set_fill_style(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
        set_fill_style(rt, call)
    }

    fn get_context_attributes(
        cx: &mut Cx<'_>,
        this: Platform,
    ) -> b::Result<CanvasRenderingContext2DSettings> {
        let s = data_of(cx.rt, this)?.settings;
        Ok(CanvasRenderingContext2DSettings {
            alpha: s.alpha,
            color_space: if s.display_p3 {
                PredefinedColorSpace::DisplayP3
            } else {
                PredefinedColorSpace::Srgb
            },
            color_type: CanvasColorType::Unorm8,
            desynchronized: s.desynchronized,
            tone_mapping: CanvasToneMapping {
                mode: CanvasToneMappingMode::Standard,
            },
            will_read_frequently: s.will_read_frequently,
        })
    }

    fn save(cx: &mut Cx<'_>, this: Platform) -> b::Result<()> {
        with_canvas(cx.rt, this, Canvas::save)
    }

    fn restore(cx: &mut Cx<'_>, this: Platform) -> b::Result<()> {
        with_canvas(cx.rt, this, Canvas::restore)
    }

    fn reset(cx: &mut Cx<'_>, this: Platform) -> b::Result<()> {
        with_canvas(cx.rt, this, Canvas::reset)
    }

    fn is_context_lost(_cx: &mut Cx<'_>, _this: Platform) -> b::Result<bool> {
        Ok(false)
    }

    fn scale(cx: &mut Cx<'_>, this: Platform, x: f64, y: f64) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.scale(x, y))
    }

    fn rotate(cx: &mut Cx<'_>, this: Platform, angle: f64) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.rotate(angle))
    }

    fn translate(cx: &mut Cx<'_>, this: Platform, x: f64, y: f64) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.translate(x, y))
    }

    fn transform(
        cx: &mut Cx<'_>,
        this: Platform,
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        e: f64,
        f: f64,
    ) -> b::Result<()> {
        with_canvas(cx.rt, this, |canvas| {
            canvas.transform(&Matrix::new(a, b, c, d, e, f));
        })
    }

    fn get_transform(cx: &mut Cx<'_>, this: Platform) -> b::Result<Gc<Object>> {
        let values = with_canvas(cx.rt, this, |c| c.state().transform.values())?;
        let realm = cx.realm();
        Ok(crate::dom_matrix::new_matrix_2d(cx.rt, realm, values)?)
    }

    fn set_transform_1(
        cx: &mut Cx<'_>,
        this: Platform,
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        e: f64,
        f: f64,
    ) -> b::Result<()> {
        with_canvas(cx.rt, this, |canvas| {
            canvas.set_transform(&Matrix::new(a, b, c, d, e, f));
        })
    }

    fn set_transform_2(
        cx: &mut Cx<'_>,
        this: Platform,
        transform: DOMMatrix2DInit,
    ) -> b::Result<()> {
        let [a, b, c, d, e, f] = crate::dom_matrix::values_of_2d_init(&transform)?;
        with_canvas(cx.rt, this, |canvas| {
            canvas.set_transform(&Matrix::new(a, b, c, d, e, f));
        })
    }

    fn reset_transform(cx: &mut Cx<'_>, this: Platform) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.set_transform(&Matrix::IDENTITY))
    }

    fn clear_rect(
        cx: &mut Cx<'_>,
        this: Platform,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    ) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.clear_rect(x, y, w, h))
    }

    fn fill_rect(cx: &mut Cx<'_>, this: Platform, x: f64, y: f64, w: f64, h: f64) -> b::Result<()> {
        with_canvas(cx.rt, this, |c| c.fill_rect(x, y, w, h))
    }

    fn draw_image(rt: &mut Runtime, call: &NativeCall) -> VmResult<NativeReturn> {
        draw_image(rt, call)
    }

    /// `createImageData(sw, sh)`: negative sizes count by their absolute
    /// value.
    fn create_image_data_1(
        cx: &mut Cx<'_>,
        this: Platform,
        sw: i32,
        sh: i32,
        settings: ImageDataSettings,
    ) -> b::Result<Gc<Object>> {
        let _ = data_of(cx.rt, this)?;
        let (w, h) = (side(sw, "width")?, side(sh, "height")?);
        let p3 = settings.color_space == Some(PredefinedColorSpace::DisplayP3);
        new_image_data(cx, w, h, p3)
    }

    fn create_image_data_2(
        cx: &mut Cx<'_>,
        this: Platform,
        image_data: Platform,
    ) -> b::Result<Gc<Object>> {
        let _ = data_of(cx.rt, this)?;
        let Some(pixels) = crate::image_data::pixels_of(cx.rt, image_data.object)? else {
            return Err(Exception::NotOfType("ImageData".into()));
        };
        new_image_data(cx, pixels.width, pixels.height, pixels.display_p3)
    }

    /// `getImageData(sx, sy, sw, sh)`: a negative size flips the rectangle.
    fn get_image_data(
        cx: &mut Cx<'_>,
        this: Platform,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        settings: ImageDataSettings,
    ) -> b::Result<Gc<Object>> {
        let (w, h) = (side(sw, "width")?, side(sh, "height")?);
        let x = if sw < 0 {
            i64::from(sx) + i64::from(sw)
        } else {
            i64::from(sx)
        };
        let y = if sh < 0 {
            i64::from(sy) + i64::from(sh)
        } else {
            i64::from(sy)
        };
        let bytes = image_bytes(cx.rt, w, h)?;
        let mut out = Vec::new();
        out.try_reserve_exact(bytes)
            .map_err(|_| Exception::range_error("Out of memory at ImageData creation"))?;
        out.resize(bytes, 0u8);
        with_canvas(cx.rt, this, |c| c.read_pixels(x, y, w, h, &mut out))?;
        let p3 = settings.color_space == Some(PredefinedColorSpace::DisplayP3);
        let realm = cx.realm();
        crate::image_data::create(cx.rt, realm, w, h, p3, out)
    }

    fn put_image_data_1(
        cx: &mut Cx<'_>,
        this: Platform,
        image_data: Platform,
        dx: i32,
        dy: i32,
    ) -> b::Result<()> {
        put(cx, this, image_data, (dx, dy), None)
    }

    fn put_image_data_2(
        cx: &mut Cx<'_>,
        this: Platform,
        image_data: Platform,
        dx: i32,
        dy: i32,
        dirty_x: i32,
        dirty_y: i32,
        dirty_width: i32,
        dirty_height: i32,
    ) -> b::Result<()> {
        put(
            cx,
            this,
            image_data,
            (dx, dy),
            Some((dirty_x, dirty_y, dirty_width, dirty_height)),
        )
    }
}

/// `putImageData()` with the dirty rectangle `dirty` (the whole image
/// without one).
fn put(
    cx: &mut Cx<'_>,
    this: Platform,
    image_data: Platform,
    (dx, dy): (i32, i32),
    dirty: Option<(i32, i32, i32, i32)>,
) -> b::Result<()> {
    let _ = data_of(cx.rt, this)?;
    let Some(pixels) = crate::image_data::pixels_of(cx.rt, image_data.object)? else {
        return Err(Exception::NotOfType("ImageData".into()));
    };
    // A detached buffer puts nothing (HTML: "If data's buffer is detached,
    // throw an InvalidStateError"; Chromium draws nothing).
    if pixels.bytes.is_empty() {
        return Err(Exception::dom(
            "InvalidStateError",
            "The source data has been detached.",
        ));
    }
    let size = (pixels.width, pixels.height);
    let dirty = dirty.map_or(
        (0, 0, i64::from(pixels.width), i64::from(pixels.height)),
        |(x, y, w, h)| (i64::from(x), i64::from(y), i64::from(w), i64::from(h)),
    );
    with_canvas(cx.rt, this, |c| {
        c.write_pixels(&pixels.bytes, size, (i64::from(dx), i64::from(dy)), dirty);
    })
}

#[cfg(test)]
mod tests {
    use super::hex_color;

    #[test]
    fn hex_colors_parse_without_the_css_parser() {
        assert_eq!(hex_color(b"#f00"), Some([255, 0, 0, 255]));
        assert_eq!(hex_color(b"#F008"), Some([255, 0, 0, 136]));
        assert_eq!(hex_color(b"#12aBcD"), Some([0x12, 0xab, 0xcd, 255]));
        assert_eq!(hex_color(b"#aabbccdd"), Some([0xaa, 0xbb, 0xcc, 0xdd]));
        for bad in [&b"#ff"[..], b"#fffff", b"#gggggg", b" #f00", b"red", b"#"] {
            assert_eq!(hex_color(bad), None);
        }
    }
}
