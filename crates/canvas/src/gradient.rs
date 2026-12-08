//! Gradients (HTML "`CanvasGradient`",
//! <https://html.spec.whatwg.org/multipage/canvas.html#canvasgradient>): the
//! linear, radial (two-circle) and conic gradients that `fillStyle` can hold,
//! and the color of a point.
//!
//! The coordinates of a gradient are in the transform at the time of the fill
//! (measured: `gradient-linear-directions-and-transform`), so a draw maps the
//! center of each device pixel back by the inverse of the current matrix.
//! The colors are interpolated in non-premultiplied sRGB, 8 bit per channel
//! (measured: `transparent_black_end`: a red-to-transparent gradient keeps
//! the color's red while its alpha falls); outside the first and last stop
//! the color of that stop continues. A gradient without stops, a degenerate
//! linear one (a point), and the two equal circles of a radial one paint
//! nothing; one stop paints its color everywhere.
//!
//! Chromium dithers gradients (the values of a row jump by up to 2 per
//! channel); swb does not, so its bytes differ by up to 4 per channel (6 with
//! alpha) from Chromium's (ADR 0051 section 10).

use std::cell::{Cell, Ref, RefCell};
use std::f64::consts::TAU;
use std::rc::Rc;

use crate::Matrix;
use crate::composite::Source;

/// The most color stops of one gradient; further stops are ignored.
pub const MAX_STOPS: usize = 1 << 18;

/// The shape of a gradient, in the coordinates of its creation.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    },
    Conic {
        x: f64,
        y: f64,
        start: f64,
    },
}

/// A color stop: the offset and the straight RGBA color (0..255 per channel).
#[derive(Clone, Copy, Debug)]
struct Stop {
    offset: f64,
    color: [f32; 4],
}

/// A `CanvasGradient`: the shape and the stops, shared by the script's
/// object and the fill styles that hold it.
#[derive(Debug)]
pub struct Gradient {
    kind: Kind,
    /// The stops in the order of the calls; sorted by offset (a stable sort:
    /// equal offsets keep their order) before a draw reads them.
    stops: RefCell<Vec<Stop>>,
    /// False once a stop was added with an offset below the last one.
    sorted: Cell<bool>,
}

/// A gradient held as a fill style; two are equal if they are the same
/// gradient.
#[derive(Clone, Debug)]
pub struct GradientRef(pub Rc<Gradient>);

impl PartialEq for GradientRef {
    fn eq(&self, other: &GradientRef) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl GradientRef {
    /// A number that tells this gradient from the others that are alive (its
    /// address).
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0).addr()
    }
}

impl Gradient {
    fn new(kind: Kind) -> Rc<Gradient> {
        Rc::new(Gradient {
            kind,
            stops: RefCell::new(Vec::new()),
            sorted: Cell::new(true),
        })
    }

    /// The bytes that the stops hold (up to [`MAX_STOPS`] stops of 24
    /// bytes): the script heap counts them with the object of the gradient.
    pub fn heap_bytes(&self) -> usize {
        self.stops.borrow().capacity() * size_of::<Stop>()
    }

    /// `createLinearGradient(x0, y0, x1, y1)`.
    pub fn linear(x0: f64, y0: f64, x1: f64, y1: f64) -> Rc<Gradient> {
        Gradient::new(Kind::Linear { x0, y0, x1, y1 })
    }

    /// `createRadialGradient(x0, y0, r0, x1, y1, r1)`; the caller has
    /// checked that the radii are not negative.
    pub fn radial(x0: f64, y0: f64, r0: f64, x1: f64, y1: f64, r1: f64) -> Rc<Gradient> {
        Gradient::new(Kind::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
        })
    }

    /// `createConicGradient(startAngle, x, y)`.
    pub fn conic(start: f64, x: f64, y: f64) -> Rc<Gradient> {
        Gradient::new(Kind::Conic { x, y, start })
    }

    /// `addColorStop(offset, color)` with the straight RGBA color; the
    /// caller has checked that `offset` is in 0..=1. A stop goes after the
    /// stops with the same or a smaller offset (so equal offsets keep their
    /// order: a hard edge). False if the gradient has [`MAX_STOPS`] already.
    /// Adding is constant time: the stops are sorted when a draw needs them.
    pub fn add_color_stop(&self, offset: f64, rgba: [u8; 4]) -> bool {
        let mut stops = self.stops.borrow_mut();
        if stops.len() >= MAX_STOPS {
            return false;
        }
        if stops.last().is_some_and(|last| last.offset > offset) {
            self.sorted.set(false);
        }
        stops.push(Stop {
            offset,
            color: rgba.map(f32::from),
        });
        true
    }

    /// The gradient for a draw under the matrix `inverse` of the current
    /// transform (device to user space).
    pub(crate) fn paint(&self, inverse: Matrix) -> Paint<'_> {
        // The offset along a linear gradient is affine in the device point:
        // `t = a * x + b * y + c`.
        let linear = match self.kind {
            Kind::Linear { x0, y0, x1, y1 } => {
                let (dx, dy) = (x1 - x0, y1 - y0);
                let length = dx * dx + dy * dy;
                (length != 0.0).then(|| {
                    (
                        (inverse.a * dx + inverse.b * dy) / length,
                        (inverse.c * dx + inverse.d * dy) / length,
                        ((inverse.e - x0) * dx + (inverse.f - y0) * dy) / length,
                    )
                })
            }
            _ => None,
        };
        if !self.sorted.replace(true) {
            self.stops
                .borrow_mut()
                .sort_by(|a, b| a.offset.total_cmp(&b.offset));
        }
        Paint {
            kind: self.kind,
            inverse,
            linear,
            stops: self.stops.borrow(),
        }
    }
}

/// A gradient prepared for a draw.
pub(crate) struct Paint<'a> {
    kind: Kind,
    inverse: Matrix,
    linear: Option<(f64, f64, f64)>,
    stops: Ref<'a, Vec<Stop>>,
}

/// The colors in the table of a fill: the offsets 0 to 1 in this many steps
/// (the color changes by at most 1/4 level per step for a black to white
/// gradient).
const TABLE: usize = 1024;

/// A fill that has at least this many pixels reads its colors from a table
/// (making the table costs about 2,000 pixels' worth).
const TABLE_PIXELS: u64 = 4096;

impl Paint<'_> {
    /// True if the gradient paints nothing (no stops, or a degenerate
    /// shape).
    pub(crate) fn is_empty(&self) -> bool {
        if self.stops.is_empty() {
            return true;
        }
        match self.kind {
            Kind::Linear { x0, y0, x1, y1 } => x0 == x1 && y0 == y1,
            Kind::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            } => x0 == x1 && y0 == y1 && r0 == r1,
            Kind::Conic { .. } => false,
        }
    }

    /// The work of one pixel in units of a solid fill's pixel (measured in a
    /// release build with the table of colors: 12, 26 and 36 ns a pixel
    /// against about 3 ns for a solid fill; ADR 0051 section 10).
    pub(crate) fn weight(&self) -> u64 {
        match self.kind {
            Kind::Linear { .. } => 4,
            Kind::Radial { .. } => 9,
            Kind::Conic { .. } => 12,
        }
    }

    /// The straight RGBA color of the center of device pixel `(x, y)`;
    /// `None` where the gradient paints nothing.
    #[cfg(test)]
    pub(crate) fn at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        self.color_at(self.offset_at(x, y)?)
    }

    /// The sources of the pixels of a fill of `pixels` pixels with the global
    /// alpha `ga`; `float` if the composite operation reads the float
    /// form of a source. A large fill reads the sources from a table.
    pub(crate) fn sources(&self, ga: f64, float: bool, pixels: u64) -> Sources<'_, '_> {
        let table = (pixels >= TABLE_PIXELS).then(|| {
            (0..TABLE)
                .map(|i| self.source_at_offset(i as f64 / (TABLE - 1) as f64, ga, float))
                .collect()
        });
        Sources {
            paint: self,
            ga,
            float,
            table,
        }
    }

    /// The source of a color at offset `t`.
    fn source_at_offset(&self, t: f64, ga: f64, float: bool) -> Source {
        self.color_at(t).map_or(Source::TRANSPARENT, |rgba| {
            Source::with_float(rgba, ga, float)
        })
    }

    /// The position along the gradient (not yet clamped to 0..=1) of the
    /// center of device pixel `(x, y)`.
    #[inline]
    fn offset_at(&self, x: u32, y: u32) -> Option<f64> {
        let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        match self.kind {
            Kind::Linear { .. } => self.linear.map(|(a, b, c)| a * fx + b * fy + c),
            Kind::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            } => {
                let (ux, uy) = self.inverse.apply(fx, fy);
                radial_offset((x0, y0, r0), (x1, y1, r1), (ux, uy))
            }
            Kind::Conic { x, y, start } => {
                let (ux, uy) = self.inverse.apply(fx, fy);
                let angle = (uy - y).atan2(ux - x) - start;
                Some((angle / TAU).rem_euclid(1.0))
            }
        }
    }

    /// The color at offset `t`, clamped to the first and last stop.
    fn color_at(&self, t: f64) -> Option<[u8; 4]> {
        let stops: &[Stop] = &self.stops;
        let first = stops.first()?;
        let last = stops.last()?;
        if !t.is_finite() {
            return None;
        }
        let i = stops.partition_point(|s| s.offset <= t);
        let color = if i == 0 {
            first.color
        } else if i == stops.len() {
            last.color
        } else {
            let (a, b) = (stops.get(i - 1)?, stops.get(i)?);
            let f = ((t - a.offset) / (b.offset - a.offset)) as f32;
            let mut c = [0f32; 4];
            for (k, out) in c.iter_mut().enumerate() {
                *out = a.color[k] + (b.color[k] - a.color[k]) * f;
            }
            c
        };
        Some(color.map(|v| (v + 0.5).floor().clamp(0.0, 255.0) as u8))
    }
}

/// The sources that a gradient gives the pixels of one fill.
pub(crate) struct Sources<'p, 'a> {
    paint: &'p Paint<'a>,
    ga: f64,
    float: bool,
    /// The sources at `TABLE` offsets from 0 to 1, for a large fill.
    table: Option<Vec<Source>>,
}

impl Sources<'_, '_> {
    /// The source of device pixel `(x, y)`: transparent where the gradient
    /// paints nothing.
    #[inline]
    pub(crate) fn at(&self, x: u32, y: u32) -> Source {
        let Some(t) = self.paint.offset_at(x, y) else {
            return Source::TRANSPARENT;
        };
        match &self.table {
            Some(table) if t.is_finite() => {
                let i = (t.clamp(0.0, 1.0) * (TABLE - 1) as f64 + 0.5) as usize;
                table.get(i).copied().unwrap_or(Source::TRANSPARENT)
            }
            _ => self.paint.source_at_offset(t, self.ga, self.float),
        }
    }
}

/// The offset of the point on the two-circle gradient (HTML "createRadial
/// Gradient": the largest `w` for which the circle at `w` contains the point
/// and has a radius of at least 0); `None` if there is none or the circles
/// are the same.
fn radial_offset(
    (x0, y0, r0): (f64, f64, f64),
    (x1, y1, r1): (f64, f64, f64),
    (ux, uy): (f64, f64),
) -> Option<f64> {
    let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
    let (px, py) = (ux - x0, uy - y0);
    let a = dx * dx + dy * dy - dr * dr;
    let b = px * dx + py * dy + r0 * dr;
    let c = px * px + py * py - r0 * r0;
    let radius_ok = |w: f64| w.is_finite() && r0 + w * dr >= 0.0;
    if a == 0.0 {
        if b == 0.0 {
            return None;
        }
        let w = c / (2.0 * b);
        return radius_ok(w).then_some(w);
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let root = disc.sqrt();
    let (w1, w2) = ((b + root) / a, (b - root) / a);
    let (high, low) = if w1 >= w2 { (w1, w2) } else { (w2, w1) };
    if radius_ok(high) {
        Some(high)
    } else if radius_ok(low) {
        Some(low)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint(g: &Gradient) -> Paint<'_> {
        g.paint(Matrix::IDENTITY)
    }

    #[test]
    fn a_linear_gradient_interpolates_and_extends() {
        let g = Gradient::linear(0.0, 0.0, 32.0, 0.0);
        g.add_color_stop(0.0, [0, 0, 0, 255]);
        g.add_color_stop(1.0, [255, 255, 255, 255]);
        let p = paint(&g);
        assert_eq!(p.at(0, 0), Some([4, 4, 4, 255]));
        assert_eq!(p.at(31, 5), Some([251, 251, 251, 255]));
        let g = Gradient::linear(8.0, 0.0, 12.0, 0.0);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        g.add_color_stop(1.0, [0, 0, 255, 255]);
        let p = paint(&g);
        assert_eq!(p.at(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(p.at(20, 0), Some([0, 0, 255, 255]));
    }

    #[test]
    fn stops_keep_their_order_and_sort_by_offset() {
        let g = Gradient::linear(0.0, 0.0, 32.0, 0.0);
        g.add_color_stop(1.0, [0, 0, 255, 255]);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        g.add_color_stop(0.5, [0, 255, 0, 255]);
        g.add_color_stop(0.5, [255, 255, 255, 255]);
        let p = paint(&g);
        assert_eq!(p.at(1, 0).map(|c| c[0] > 200), Some(true));
        // Before the hard edge: green; after it: white.
        assert_eq!(p.at(15, 0).map(|c| c[1] > 240 && c[0] < 20), Some(true));
        assert_eq!(p.at(16, 0).map(|c| c[0] > 240 && c[2] > 250), Some(true));
    }

    #[test]
    fn degenerate_gradients_paint_nothing() {
        let g = Gradient::linear(5.0, 5.0, 5.0, 5.0);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        assert!(paint(&g).is_empty());
        let g = Gradient::linear(0.0, 0.0, 5.0, 5.0);
        assert!(paint(&g).is_empty());
        let g = Gradient::radial(8.0, 8.0, 5.0, 8.0, 8.0, 5.0);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        assert!(paint(&g).is_empty());
        let g = Gradient::radial(8.0, 8.0, 0.0, 8.0, 8.0, 0.0);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        assert_eq!(paint(&g).at(8, 8), None);
    }

    #[test]
    fn one_stop_paints_everywhere() {
        let g = Gradient::linear(0.0, 0.0, 32.0, 0.0);
        g.add_color_stop(0.5, [255, 0, 0, 255]);
        let p = paint(&g);
        assert_eq!(p.at(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(p.at(31, 0), Some([255, 0, 0, 255]));
    }

    #[test]
    fn a_radial_gradient_grows_from_the_inner_circle() {
        let g = Gradient::radial(8.0, 8.0, 0.0, 8.0, 8.0, 8.0);
        g.add_color_stop(0.0, [255, 255, 255, 255]);
        g.add_color_stop(1.0, [0, 0, 0, 255]);
        let p = paint(&g);
        let centre = p.at(8, 8).map(|c| c[0]);
        let edge = p.at(15, 8).map(|c| c[0]);
        assert!(centre > Some(225), "{centre:?}");
        assert!(edge < Some(20), "{edge:?}");
        // Outside the outer circle: the last stop continues.
        assert_eq!(p.at(0, 0), Some([0, 0, 0, 255]));
        // With an inner circle, the inside is the first stop.
        let g = Gradient::radial(8.0, 8.0, 3.0, 8.0, 8.0, 8.0);
        g.add_color_stop(0.0, [255, 255, 255, 255]);
        g.add_color_stop(1.0, [0, 0, 0, 255]);
        assert_eq!(paint(&g).at(8, 8), Some([255, 255, 255, 255]));
    }

    #[test]
    fn transparent_stops_interpolate_without_premultiplication() {
        let g = Gradient::linear(0.0, 0.0, 32.0, 0.0);
        g.add_color_stop(0.0, [255, 0, 0, 255]);
        g.add_color_stop(1.0, [0, 0, 0, 0]);
        let c = paint(&g).at(12, 0).unwrap_or_default();
        // The red falls with the alpha: both are about 255 * (1 - 12.5 / 32).
        assert!((i32::from(c[0]) - i32::from(c[3])).abs() <= 1, "{c:?}");
    }

    #[test]
    fn a_conic_gradient_turns_around_its_center() {
        let g = Gradient::conic(0.0, 8.0, 8.0);
        g.add_color_stop(0.0, [0, 0, 0, 255]);
        g.add_color_stop(1.0, [255, 255, 255, 255]);
        let p = paint(&g);
        // Just below the center is a quarter turn (a little less, the pixel
        // center is off the axis): a quarter of the way.
        let c = p.at(8, 12).map_or(0, |c| c[0]);
        assert!((55..=64).contains(&c), "{c}");
    }

    #[test]
    fn the_stops_are_bounded() {
        let g = Gradient::linear(0.0, 0.0, 1.0, 0.0);
        let mut accepted = 0;
        for i in 0..(MAX_STOPS + 10) {
            if g.add_color_stop(i as f64 / (MAX_STOPS as f64 + 10.0), [0, 0, 0, 255]) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, MAX_STOPS);
    }
}
