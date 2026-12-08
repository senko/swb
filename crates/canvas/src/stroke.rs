//! The line styles of a 2D context and the geometry of a stroke (HTML "line
//! styles" and "trace a path",
//! <https://html.spec.whatwg.org/multipage/canvas.html#line-styles>,
//! <https://html.spec.whatwg.org/multipage/canvas.html#trace-a-path>;
//! ADR 0052).
//!
//! The standard traces the path in the space of the transform at `stroke()`
//! time: the path (kept in device space, [`crate::path`]) is mapped back by
//! the inverse of the transform, swept by a line of `lineWidth` with the caps
//! and joins, and the result mapped forward. Here that space is the "pen
//! space": device space itself when the transform is a similarity (a rotation,
//! a uniform scale, a mirror; the pen is a circle there too, so the width and
//! the dash lengths are scaled by the factor), user space otherwise.
//!
//! The stroke is the union of convex polygons, one per segment, join, cap and
//! dot, each with a positive area, so that one non-zero fill of all of them
//! is the union (one `stroke()` is one fill: measured, no double alpha where
//! the stroke overlaps itself). Each polygon is clipped to the visible part
//! of the bitmap before it is added (a line from -1e30 to 1e30 keeps its
//! precision, a stroke a million pixels wide stays small); segments and dashes
//! that are far outside are skipped without polygons.
//!
//! Rules measured in Chromium 148 (`tools/probes/canvas-strokes.json`; the
//! keys are named in ADR 0052):
//!
//! - A miter join is drawn when `1 / sin(theta / 2) <= miterLimit`, `theta`
//!   the angle between the two segments; otherwise a bevel.
//! - A subpath without length draws a dot (the two caps back to back,
//!   oriented along the user space's x axis) with round and square caps,
//!   unless it is closed with two or more points; a lone `moveTo` draws
//!   nothing, `moveTo` with `closePath` draws the dot.
//! - Dashes restart at the start of each subpath; on a closed subpath the
//!   last dash joins the first when both touch the start; a dash of length
//!   0 is a dot oriented along the line. A pattern whose entries are all 0
//!   draws a solid line, and so does one with more than [`MAX_DASHES`]
//!   dashes on the visible part; a pattern shorter than 1e-5 device pixels
//!   draws nothing (`dash.rs`).
//! - A device coordinate of the path beyond [`MAX_COORDINATE`] draws
//!   nothing (Chromium: a stroke of width 1e30 draws, one of width 3.4e38
//!   does not, nor do lines at 1e300); so does a miter limit above
//!   [`MAX_MITER_LIMIT`] with miter joins.
//! - Strokes of device width up to one pixel are hairlines
//!   ([`crate::hairline`]); `strokeRect` of width exactly 1 is not.
//! - Curves are cut again from the curves that the path keeps
//!   ([`crate::path::Curve`]): finer for the outline, into Chromium's
//!   polygons for hairlines, and the dashes on them are measured on the
//!   polygon of [`crate::path::Curve::measure_steps`] (`dash.rs`).

#![allow(
    clippy::many_single_char_names,
    reason = "the names of geometry: points p, q, vectors d, n"
)]

mod dash;
mod outline;
#[cfg(test)]
mod tests;

use std::f64::consts::PI;
use std::rc::Rc;

use crate::path::Pt;
use crate::{DocumentCanvasState, Matrix};

pub(crate) use dash::{Fine, Piece, Tracing, clip_segment, walk};
pub(crate) use outline::outline;

/// The most dashes that one stroke has on the visible part of the bitmap; a
/// stroke with more is solid. Chromium draws `[3, 3]` on a path of 100,000
/// segments across a canvas of 200 x 200 (about 1.7 million dashes) as the
/// solid path (the same bytes), and draws the 32,000 dashes of `[0.001,
/// 0.001]` on 64 px; one million lies between.
pub(crate) const MAX_DASHES: usize = 1_000_000;

/// The largest device coordinate of a stroke's outline: past it the stroke
/// draws nothing. Chromium draws a stroke of width 1e30 and lines at 1e30,
/// and nothing for a width of 3.4e38 (the float32 maximum that the setter
/// stores for 1e100) or lines at 1e300; 1e36 lies between.
pub(crate) const MAX_COORDINATE: f64 = 1e36;

/// The largest distance in device pixels between the arc of a round cap,
/// join or dot and its polygon.
const ROUND_TOLERANCE: f64 = 0.05;

/// The largest `miterLimit` of a stroke with miter joins that draws:
/// Chromium draws the spike of a 5 degree join with the limit 1e9 and draws
/// nothing with 1e300 (stored as the float32 maximum); the square root of the
/// float32 maximum (1.8e19, where the limit's square overflows float32) lies
/// between.
pub(crate) const MAX_MITER_LIMIT: f64 = 1.8e19;

/// The largest dash list, after an odd list is doubled: longer lists are
/// ignored. Chromium keeps every list of the probe, up to 1,000,000 entries
/// (`stroke-close-degenerate` `dash_list_length`); 2^20 is the next power of
/// two. Each list also takes 8 bytes per entry from the memory of the
/// document's canvases ([`DocumentCanvasState`]) while a state holds it.
pub const MAX_DASH_ENTRIES: usize = 1 << 20;

/// A dash list and the memory that it takes from the document's budget.
#[derive(Debug, Default)]
struct DashList {
    entries: Box<[f64]>,
    /// The budget that holds the memory of `entries` (`None`: nothing taken).
    budget: Option<DocumentCanvasState>,
}

impl DashList {
    /// The bytes of `n` entries.
    fn bytes(n: usize) -> u64 {
        u64::try_from(n.saturating_mul(size_of::<f64>())).unwrap_or(u64::MAX)
    }
}

impl Drop for DashList {
    fn drop(&mut self) {
        if let Some(budget) = &self.budget {
            budget.release_bytes(DashList::bytes(self.entries.len()));
        }
    }
}

impl PartialEq for DashList {
    fn eq(&self, other: &DashList) -> bool {
        self.entries == other.entries
    }
}

/// `lineCap`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineCap {
    /// `butt` (the default).
    #[default]
    Butt,
    /// `round`.
    Round,
    /// `square`.
    Square,
}

impl LineCap {
    /// The value of a name; `None` for another string (case matters).
    pub fn from_name(name: &str) -> Option<LineCap> {
        match name {
            "butt" => Some(LineCap::Butt),
            "round" => Some(LineCap::Round),
            "square" => Some(LineCap::Square),
            _ => None,
        }
    }

    /// The name.
    pub fn name(self) -> &'static str {
        match self {
            LineCap::Butt => "butt",
            LineCap::Round => "round",
            LineCap::Square => "square",
        }
    }
}

/// `lineJoin`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineJoin {
    /// `miter` (the default).
    #[default]
    Miter,
    /// `round`.
    Round,
    /// `bevel`.
    Bevel,
}

impl LineJoin {
    /// The value of a name; `None` for another string (case matters).
    pub fn from_name(name: &str) -> Option<LineJoin> {
        match name {
            "miter" => Some(LineJoin::Miter),
            "round" => Some(LineJoin::Round),
            "bevel" => Some(LineJoin::Bevel),
            _ => None,
        }
    }

    /// The name.
    pub fn name(self) -> &'static str {
        match self {
            LineJoin::Miter => "miter",
            LineJoin::Round => "round",
            LineJoin::Bevel => "bevel",
        }
    }
}

/// The line styles of the drawing state (HTML `CanvasPathDrawingStyles`).
/// The numbers are kept as float32 values, as Chromium keeps them
/// (measured: `lineWidth = 1e-9` reads back `9.999999717180685e-10`, `1e300`
/// reads back the float32 maximum).
#[derive(Clone, Debug, PartialEq)]
pub struct LineStyle {
    width: f64,
    /// `lineCap`.
    pub cap: LineCap,
    /// `lineJoin`.
    pub join: LineJoin,
    miter_limit: f64,
    /// The dash list, already doubled if its length was odd (shared by the
    /// saved states).
    dash: Rc<DashList>,
    dash_offset: f64,
}

impl Default for LineStyle {
    fn default() -> LineStyle {
        LineStyle {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: Rc::default(),
            dash_offset: 0.0,
        }
    }
}

/// `v` as a float32 value (a finite value past the float32 range becomes
/// its largest value, as Chromium stores it).
fn float32(v: f64) -> f64 {
    let max = f64::from(f32::MAX);
    #[allow(clippy::cast_possible_truncation)]
    f64::from(v.clamp(-max, max) as f32)
}

impl LineStyle {
    /// `lineWidth`.
    pub fn width(&self) -> f64 {
        self.width
    }

    /// Sets `lineWidth`; zero, negative and non-finite values are ignored.
    pub fn set_width(&mut self, v: f64) {
        if v.is_finite() && v > 0.0 {
            self.width = float32(v);
        }
    }

    /// `miterLimit`.
    pub fn miter_limit(&self) -> f64 {
        self.miter_limit
    }

    /// Sets `miterLimit`; zero, negative and non-finite values are ignored.
    pub fn set_miter_limit(&mut self, v: f64) {
        if v.is_finite() && v > 0.0 {
            self.miter_limit = float32(v);
        }
    }

    /// `lineDashOffset`.
    pub fn dash_offset(&self) -> f64 {
        self.dash_offset
    }

    /// Sets `lineDashOffset`; non-finite values are ignored.
    pub fn set_dash_offset(&mut self, v: f64) {
        if v.is_finite() {
            self.dash_offset = float32(v);
        }
    }

    /// `getLineDash()`.
    pub fn dash(&self) -> &[f64] {
        &self.dash.entries
    }

    /// `setLineDash(segments)`: a list with a negative or non-finite entry
    /// is ignored (the old list stays); an odd list is repeated once. A list
    /// longer than [`MAX_DASH_ENTRIES`], or whose memory does not fit in
    /// `budget`, is ignored too (one warning for the document).
    pub(crate) fn set_dash(&mut self, segments: &[f64], budget: &DocumentCanvasState) {
        if !segments.iter().all(|v| v.is_finite() && *v >= 0.0) {
            return;
        }
        let doubled = if segments.len() % 2 == 1 { 2 } else { 1 };
        let len = segments.len().saturating_mul(doubled);
        if len > MAX_DASH_ENTRIES || !budget.reserve_bytes(DashList::bytes(len)) {
            budget.note_dash_ignored(segments.len());
            return;
        }
        let one = segments.iter().map(|v| float32(*v));
        let entries: Box<[f64]> = if doubled == 2 {
            one.clone().chain(one).collect()
        } else {
            one.collect()
        };
        self.dash = Rc::new(DashList {
            entries,
            budget: Some(budget.clone()),
        });
    }

    /// The dash pattern that a stroke uses: `None` for a solid line (no list,
    /// or a list whose entries are all 0).
    fn pattern(&self) -> Option<&[f64]> {
        let sum: f64 = self.dash.entries.iter().sum();
        (sum > 0.0 && sum.is_finite()).then_some(&self.dash.entries[..])
    }
}

/// The space in which a stroke is traced (see the module comment).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PenSpace {
    /// Device to pen space (`None`: the same).
    pub(crate) to_pen: Option<Matrix>,
    /// Pen to device space (`None`: the same).
    to_device: Option<Matrix>,
    /// The scale of pen lengths in device pixels: the factor of a
    /// similarity, 1 in user space.
    scale: f64,
    /// The largest and smallest stretch of a user space length in device
    /// pixels (the singular values of the transform's linear part).
    pub(crate) stretch: (f64, f64),
    /// The direction of the user space's x axis in pen space (the dots of
    /// zero-length subpaths are oriented along it).
    pub(crate) x_axis: Pt,
}

impl PenSpace {
    /// The pen space of the transform `m`, or `None` for a singular one.
    pub(crate) fn new(m: &Matrix) -> Option<PenSpace> {
        let inverse = m.inverse()?;
        let stretch = singular_values(m);
        let similar = (m.a == m.d && m.b == -m.c) || (m.a == -m.d && m.b == m.c);
        if similar {
            let scale = m.a.hypot(m.b);
            let x_axis = (m.a / scale, m.b / scale);
            return Some(PenSpace {
                to_pen: None,
                to_device: None,
                scale,
                stretch,
                x_axis,
            });
        }
        Some(PenSpace {
            to_pen: Some(inverse),
            to_device: Some(*m),
            scale: 1.0,
            stretch,
            x_axis: (1.0, 0.0),
        })
    }

    /// A device point in pen space.
    pub(crate) fn pen(&self, p: Pt) -> Pt {
        self.to_pen.map_or(p, |m| m.apply(p.0, p.1))
    }

    /// A pen point in device space.
    pub(crate) fn device(&self, p: Pt) -> Pt {
        self.to_device.map_or(p, |m| m.apply(p.0, p.1))
    }

    /// A user space length in pen space.
    pub(crate) fn length(&self, v: f64) -> f64 {
        v * self.scale
    }

    /// The device rectangle `(x0, y0, x1, y1)` in pen space: the bounds of
    /// its mapped corners.
    pub(crate) fn pen_rect(&self, r: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let corners = [(r.0, r.1), (r.2, r.1), (r.2, r.3), (r.0, r.3)].map(|p| self.pen(p));
        corners.iter().fold(
            (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ),
            |b, p| (b.0.min(p.0), b.1.min(p.1), b.2.max(p.0), b.3.max(p.1)),
        )
    }

    /// The steps of an arc of a round cap, join or dot of `radius` (pen
    /// units) through `sweep` radians: the rule of the path's arcs
    /// ([`crate::path::arc_steps_for`]) at the radius in device pixels, and
    /// at least the steps whose sagitta is [`ROUND_TOLERANCE`].
    pub(crate) fn arc_steps(&self, radius: f64, sweep: f64) -> usize {
        // Pen units are device pixels for a similarity, user units else.
        let device = if self.to_pen.is_none() {
            radius
        } else {
            radius * self.stretch.0
        };
        let path_rule = crate::path::arc_steps_for(device, sweep);
        if !(device > ROUND_TOLERANCE / 2.0 && device.is_finite() && sweep.is_finite()) {
            return path_rule;
        }
        let step = 2.0 * (1.0 - ROUND_TOLERANCE / device).acos();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fine = (sweep.abs() / step).ceil().clamp(1.0, 4096.0) as usize;
        path_rule.max(fine)
    }
}

/// The singular values `(largest, smallest)` of the linear part of `m`: the
/// semi-axes of the image of the unit circle.
fn singular_values(m: &Matrix) -> (f64, f64) {
    let t = m.a * m.a + m.b * m.b + m.c * m.c + m.d * m.d;
    let det = (m.a * m.d - m.b * m.c).abs();
    let root = (t * t - 4.0 * det * det).max(0.0).sqrt();
    let largest = f64::midpoint(t, root).sqrt();
    let smallest = if largest > 0.0 { det / largest } else { 0.0 };
    (largest, smallest)
}

/// How a stroke draws.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Mode {
    /// Nothing (a singular transform, past the limits).
    Nothing,
    /// The outline: closed polygons to fill with the non-zero rule
    /// ([`outline`]).
    Outline(PenSpace),
    /// A hairline (device width at most 1, [`crate::hairline`]) and the
    /// scale of the color's alpha (out of 256).
    Hairline(PenSpace, u32),
}

/// How a stroke with `style` under `m` draws. `hairline_below_one`: a
/// device width of exactly 1 is not a hairline (`strokeRect`, measured).
pub(crate) fn mode(style: &LineStyle, m: &Matrix, hairline_below_one: bool) -> Mode {
    let Some(pen) = PenSpace::new(m) else {
        return Mode::Nothing;
    };
    if style.join == LineJoin::Miter && style.miter_limit > MAX_MITER_LIMIT {
        return Mode::Nothing;
    }
    let device_width = style.width * pen.stretch.0;
    let hairline = if hairline_below_one {
        device_width < 1.0
    } else {
        device_width <= 1.0
    };
    if !hairline {
        return Mode::Outline(pen);
    }
    // A width that is 0 as a float32 (5e-324) is a hairline of full alpha
    // (measured: an opaque line); otherwise the mean device width scales the
    // alpha.
    let mean = style.width * (pen.stretch.0 + pen.stretch.1) / 2.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scale = if style.width == 0.0 {
        256
    } else {
        (mean.min(1.0) * 256.0).floor().clamp(0.0, 256.0) as u32
    };
    if scale == 0 {
        return Mode::Nothing;
    }
    Mode::Hairline(pen, scale)
}

/// The pen width (user units) of a hairline: one device pixel along the
/// transform's largest stretch (the caps extend half of it).
pub(crate) fn hairline_width(pen: &PenSpace) -> f64 {
    1.0 / pen.stretch.0.max(f64::MIN_POSITIVE)
}

/// The unit vector of `d`, or `None` for a zero or non-finite vector.
pub(crate) fn unit(d: Pt) -> Option<Pt> {
    let len = d.0.hypot(d.1);
    (len > 0.0 && len.is_finite()).then(|| (d.0 / len, d.1 / len))
}

/// `d` turned by +90 degrees (`(-y, x)`).
pub(crate) fn perp(d: Pt) -> Pt {
    (-d.1, d.0)
}

/// `a + b`.
pub(crate) fn add(a: Pt, b: Pt) -> Pt {
    (a.0 + b.0, a.1 + b.1)
}

/// `a - b`.
pub(crate) fn sub(a: Pt, b: Pt) -> Pt {
    (a.0 - b.0, a.1 - b.1)
}

/// `a` times `k`.
pub(crate) fn scaled(a: Pt, k: f64) -> Pt {
    (a.0 * k, a.1 * k)
}

/// The dot product of `a` and `b`.
pub(crate) fn dot_product(a: Pt, b: Pt) -> f64 {
    a.0 * b.0 + a.1 * b.1
}

/// The angle of the vector `d`.
pub(crate) fn angle(d: Pt) -> f64 {
    d.1.atan2(d.0)
}

/// Half a turn.
pub(crate) const HALF_TURN: f64 = PI;
