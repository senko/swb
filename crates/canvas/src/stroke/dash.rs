//! The pieces of a stroke: the subpaths of the path in pen space without
//! zero-length segments, cut into dashes (HTML "trace a path", steps 2 to 6:
//! <https://html.spec.whatwg.org/multipage/canvas.html#trace-a-path>), and
//! the dots of zero-length subpaths and dashes. The pieces go to a sink one
//! by one, so a stroke of millions of dashes holds one at a time (and the
//! first of a closed subpath, which the last may join).
//!
//! Segments and dashes that cannot reach the visible region are skipped: the
//! part of a segment outside the view advances the dash pattern
//! arithmetically (a binary search in the pattern's running sums), so a long
//! path far outside the bitmap costs one step per segment, not one per dash.

use super::{LineCap, LineJoin, LineStyle, MAX_COORDINATE, MAX_DASHES, PenSpace, scaled, unit};
use crate::path::{Curve, MAX_POINTS, Path, Pt, Subpath};

/// The length in device pixels below which a segment has no length: a
/// subpath of such segments is a dot along the x axis (measured: a segment
/// of 1.4e-7 px at 45 degrees draws an axis-aligned square cap). Chosen
/// below the shortest segments that the probe strokes as lines (0.002 px).
const MIN_LENGTH: f64 = 1e-6;

/// The shortest dash pattern (the sum of its entries) in device pixels that
/// draws: Chromium draws nothing for `[1e-6, 1e-6]` and faint dashes for
/// `[0.001, 0.001]`; 1e-5 lies between.
const MIN_PATTERN: f64 = 1e-5;

/// A piece of a stroke in pen space.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece {
    /// A polyline of two or more points without zero-length segments:
    /// joins at its inner points (at all points if `closed`), caps at its
    /// ends if it is open. `smooth[i]`: the point `i` is an inner point of a
    /// curve ([`crate::path::Subpath::smooth`]).
    Line {
        points: Vec<Pt>,
        smooth: Vec<bool>,
        closed: bool,
    },
    /// A dot: the two caps back to back at `at`, along the unit vector `dir`.
    Dot { at: Pt, dir: Pt },
}

/// A dash or line being drawn: its points and their smooth flags.
#[derive(Clone, Debug, Default)]
struct Run {
    points: Vec<Pt>,
    smooth: Vec<bool>,
    /// For a subpath's points (empty for dashes): for each point, the
    /// length that the dashes measure on the segment that ends there, over
    /// its length ([`Curve::measure_steps`]; 1 on lines).
    scale: Vec<f64>,
    /// The buffer for the measure of one curve ([`fine_curve`]).
    measure: Measure,
}

impl Run {
    fn at(p: Pt, smooth: bool) -> Run {
        Run {
            points: vec![p],
            smooth: vec![smooth],
            ..Run::default()
        }
    }

    /// The scale of the dash length on the segment that ends at point `i`.
    fn scale_at(&self, i: usize) -> f64 {
        self.scale.get(i).copied().unwrap_or(1.0)
    }

    /// Appends `p` unless it repeats the last point.
    fn push(&mut self, p: Pt, smooth: bool) {
        if self.points.last() != Some(&p) {
            self.points.push(p);
            self.smooth.push(smooth);
        }
    }

    /// The smooth flag of point `i`.
    fn smooth_at(&self, i: usize) -> bool {
        self.smooth.get(i).copied().unwrap_or(false)
    }

    /// Appends the device point `p` in pen space with the dash `scale` of
    /// the segment that ends there, unless it is less than [`MIN_LENGTH`]
    /// device pixels from `last` (the last device point appended: a segment
    /// that short has no length) or not finite in pen space; false if it is
    /// past [`MAX_COORDINATE`].
    fn push_device(
        &mut self,
        p: Pt,
        (smooth, scale): (bool, f64),
        pen: &PenSpace,
        last: &mut Option<Pt>,
    ) -> bool {
        if !(p.0.abs() <= MAX_COORDINATE && p.1.abs() <= MAX_COORDINATE) {
            return false;
        }
        if last.is_some_and(|l| (p.0 - l.0).hypot(p.1 - l.1) < MIN_LENGTH) {
            return true;
        }
        let q = pen.pen(p);
        if q.0.is_finite() && q.1.is_finite() && self.points.last() != Some(&q) {
            self.points.push(q);
            self.smooth.push(smooth);
            self.scale.push(scale);
            *last = Some(p);
        }
        true
    }
}

/// The pen of a walk: its width (user units) and how curves are cut.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tracing {
    pub(crate) width: f64,
    pub(crate) fine: Option<Fine>,
}

/// Gives the pieces of `path` (device space) stroked with `style` in `pen`
/// space, with the pen `tracing`, inside the device rectangle `region`, to
/// `sink` (which returns false to stop). False if the stroke draws nothing
/// or stopped: a point past [`MAX_COORDINATE`], a dash pattern shorter than
/// [`MIN_PATTERN`], the work budget (`budget`, called with the work of each
/// subpath: its points) ran out, or the sink stopped.
pub(crate) fn walk(
    path: &Path,
    style: &LineStyle,
    pen: &PenSpace,
    tracing: Tracing,
    region: (f64, f64, f64, f64),
    budget: &mut dyn FnMut(u64) -> bool,
    sink: &mut dyn FnMut(Piece) -> bool,
) -> bool {
    let mut walker = Walker::new(style, pen, tracing.width, region, sink);
    if !walker.check_dashes(path, pen) {
        return false;
    }
    let mut run = Run::default();
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    for sub in path.subpaths() {
        if !budget(count(sub.points.len())) {
            return false;
        }
        let fine = tracing.fine.map(|f| (f, walker.pattern.is_some()));
        if !pen_run(sub, pen, fine, &mut run) {
            return false;
        }
        // The points that cutting the curves again added.
        if !budget(count(run.points.len().saturating_sub(sub.points.len()))) {
            return false;
        }
        let closed = sub.closed || sub.whole_turn;
        if closed && run.points.len() >= 2 && run.points.first() == run.points.last() {
            run.points.pop();
            run.smooth.pop();
            // The segment that ended at the last point ends at the first.
            if let (Some(s), Some(first)) = (run.scale.pop(), run.scale.first_mut()) {
                *first = s;
            }
        }
        if sub.whole_turn
            && let Some(s) = run.smooth.first_mut()
        {
            // The start of a whole circle is a point of the curve too.
            *s = true;
        }
        if run.points.len() == 1 {
            if draws_dot(sub) && style.cap != LineCap::Butt {
                walker.dot(run.points[0], pen.x_axis);
            }
        } else if run.points.len() >= 2 {
            walker.subpath(&run, closed);
        }
        if walker.stopped {
            return false;
        }
    }
    true
}

/// Fills `run` with the points of `sub` in pen space, without segments
/// shorter than [`MIN_LENGTH`] device pixels (they have no length) and
/// without points that are not finite there; false if a point is past
/// [`MAX_COORDINATE`] (the stroke draws nothing). `fine` is how to cut the
/// curves and whether the stroke has a dash pattern (only then the dash
/// scales are measured).
fn pen_run(sub: &Subpath, pen: &PenSpace, fine: Option<(Fine, bool)>, run: &mut Run) -> bool {
    run.points.clear();
    run.smooth.clear();
    run.scale.clear();
    let mut last: Option<Pt> = None;
    let smooth = |i: usize| sub.smooth.get(i).copied().unwrap_or(false);
    let mut curves = sub.curves.iter().peekable();
    let Some(&first) = sub.points.first() else {
        return true;
    };
    if !run.push_device(first, (smooth(0), 1.0), pen, &mut last) {
        return false;
    }
    // Point `i` is in the run.
    let mut i = 0;
    loop {
        while curves.next_if(|c| c.first < i).is_some() {}
        if let (Some(span), Some(fine)) = (curves.next_if(|c| c.first == i), fine)
            && let Some(&end) = sub.points.get(span.last)
            && let Some(ok) = fine_curve(
                &span.curve,
                (end, smooth(span.last)),
                fine,
                pen,
                (run, &mut last),
            )
        {
            if !ok {
                return false;
            }
            i = span.last;
            continue;
        }
        i += 1;
        let Some(&p) = sub.points.get(i) else {
            return true;
        };
        if !run.push_device(p, (smooth(i), 1.0), pen, &mut last) {
            return false;
        }
    }
}

/// Appends the points of `curve` cut again by `fine` after its start (which
/// is in `run`), up to its end `end` (the path's point and its smooth
/// flag), each with the dash scale of the step that ends there: the length
/// of the polygon of [`Curve::measure_steps`] between the step's parameters
/// (a side counted in proportion to the parameter) over the step's length.
/// `None` (nothing appended) if the run would pass [`MAX_POINTS`];
/// `Some(false)` if a point is past [`MAX_COORDINATE`].
fn fine_curve(
    curve: &Curve,
    (end, end_smooth): (Pt, bool),
    (fine, dashed): (Fine, bool),
    pen: &PenSpace,
    (run, last): (&mut Run, &mut Option<Pt>),
) -> Option<bool> {
    let steps = match fine {
        Fine::Outline { tolerance, offset } => curve.steps(tolerance, offset),
        Fine::Hairline => curve.hairline_steps(),
    };
    if run.points.len().saturating_add(steps) > MAX_POINTS {
        return None;
    }
    // Only dashes use the measure; a solid stroke has the scale 1.
    if dashed {
        run.measure.fill(curve, end);
    }
    let mut prev = (curve.at(0.0), 0.0);
    for k in 1..=steps {
        let t = k as f64 / steps as f64;
        let q = if k == steps { end } else { curve.at(t) };
        let scale = if dashed {
            let length = (q.0 - prev.0.0).hypot(q.1 - prev.0.1);
            let measured = run.measure.at(t) - run.measure.at(prev.1);
            if length > 0.0 { measured / length } else { 1.0 }
        } else {
            1.0
        };
        let smooth = k < steps || end_smooth;
        if !run.push_device(q, (smooth, scale), pen, last) {
            return Some(false);
        }
        prev = (q, t);
    }
    Some(true)
}

/// The polygon on which a stroke measures the dashes of a curve
/// ([`Curve::measure_steps`]): its length from the start to a parameter.
#[derive(Clone, Debug, Default)]
struct Measure {
    /// `sums[j]`: the length of the first `j` sides (the buffer is reused
    /// by the curves of a stroke).
    sums: Vec<f64>,
}

impl Measure {
    /// Measures `curve`, which ends at `end`.
    fn fill(&mut self, curve: &Curve, end: Pt) {
        let sides = curve.measure_steps();
        let sums = &mut self.sums;
        sums.clear();
        sums.push(0.0);
        let mut prev = curve.at(0.0);
        for j in 1..=sides {
            let p = if j == sides {
                end
            } else {
                curve.at(j as f64 / sides as f64)
            };
            let total = sums.last().copied().unwrap_or(0.0);
            sums.push(total + (p.0 - prev.0).hypot(p.1 - prev.1));
            prev = p;
        }
    }

    /// The length at the parameter `t` in 0..=1 (a side in proportion).
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn at(&self, t: f64) -> f64 {
        let sides = self.sums.len().saturating_sub(1);
        let x = t.clamp(0.0, 1.0) * sides as f64;
        let j = (x.floor() as usize).min(sides.saturating_sub(1));
        let a = self.sums.get(j).copied().unwrap_or(0.0);
        let b = self.sums.get(j + 1).copied().unwrap_or(a);
        a + (b - a) * (x - j as f64)
    }
}

/// How a stroke cuts the curves of a path again ([`Tracing::fine`]; `None`
/// keeps the polygon of the path, the rule of fills, ADR 0051 section 10).
/// The dashes are measured on the polygon of [`Curve::measure_steps`] in
/// both cases.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fine {
    /// The outline of a stroke: [`Curve::steps`], the offset curve at
    /// `offset` device pixels within `tolerance` device pixels.
    Outline { tolerance: f64, offset: f64 },
    /// A hairline: [`Curve::hairline_steps`].
    Hairline,
}

/// True if `sub`, a subpath without length, strokes as a dot (with round
/// or square caps): a closed one of one point, an open one of two or more.
fn draws_dot(sub: &Subpath) -> bool {
    if sub.closed {
        sub.points.len() == 1
    } else {
        sub.points.len() >= 2
    }
}

/// A dash pattern in pen units with its running sums.
struct Pattern {
    /// The entries.
    lengths: Vec<f64>,
    /// `sums[i]`: the sum of the entries before `i` (one more than the
    /// entries; the last is the pattern's length).
    sums: Vec<f64>,
    /// The offset in the pattern where each subpath starts.
    start: f64,
}

impl Pattern {
    fn new(list: &[f64], offset: f64, pen: &PenSpace) -> Pattern {
        let lengths: Vec<f64> = list.iter().map(|v| pen.length(*v)).collect();
        let mut sums = Vec::with_capacity(lengths.len() + 1);
        let mut total = 0.0;
        sums.push(0.0);
        for v in &lengths {
            total += v;
            sums.push(total);
        }
        let start = if total > 0.0 && total.is_finite() {
            pen.length(offset).rem_euclid(total)
        } else {
            0.0
        };
        Pattern {
            lengths,
            sums,
            start: if start.is_finite() { start } else { 0.0 },
        }
    }

    /// The pattern's length.
    fn total(&self) -> f64 {
        self.sums.last().copied().unwrap_or(0.0)
    }

    /// The entry at the phase `phase` (in `0..total`) and what is left of it:
    /// the first entry that ends after the phase, or a zero-length entry at
    /// the phase before it (a dash of length 0 at the start of a subpath is
    /// a dot: measured, `p0_6_cap_square_w3`).
    fn at(&self, phase: f64) -> (usize, f64) {
        let end = self.sums.partition_point(|s| *s <= phase);
        let index = end
            .saturating_sub(1)
            .min(self.lengths.len().saturating_sub(1));
        let first_at = self.sums.partition_point(|s| *s < phase);
        if first_at < index
            && self.sums.get(first_at) == Some(&phase)
            && self.length(first_at) == 0.0
        {
            return (first_at, 0.0);
        }
        let left = self.sums.get(index + 1).copied().unwrap_or(0.0) - phase;
        (index, left.max(0.0))
    }

    /// The length of entry `i`.
    fn length(&self, i: usize) -> f64 {
        self.lengths.get(i).copied().unwrap_or(0.0)
    }
}

/// The state of the walk along the subpaths.
struct Walker<'a> {
    pattern: Option<Pattern>,
    /// The pen space rectangle outside which nothing is visible.
    view: (f64, f64, f64, f64),
    sink: &'a mut dyn FnMut(Piece) -> bool,
    /// The first piece of a closed subpath that starts at its first point:
    /// the last piece may join it.
    held: Option<Run>,
    /// True while the next piece is such a first piece.
    hold: bool,
    /// The sink stopped the walk.
    stopped: bool,
}

/// The dash state inside a subpath.
struct Dash {
    index: usize,
    left: f64,
}

/// The walk along one subpath.
struct SubpathState {
    /// The dash state (`None`: a solid line).
    dash: Option<Dash>,
    /// The dash or line being drawn.
    current: Option<Run>,
    /// True once the walk left a dash or the view (the subpath is not one
    /// closed piece).
    toggled: bool,
}

/// A segment of a subpath: its ends and whether the end is smooth.
#[derive(Clone, Copy)]
struct Segment {
    a: Pt,
    b: Pt,
    /// `a` and `b` are smooth points of the path (not cuts).
    a_smooth: bool,
    b_smooth: bool,
    /// The unit direction.
    d: Pt,
    /// The step per unit of dash length (`d` over the dash scale).
    along: Pt,
}

impl<'a> Walker<'a> {
    /// The walker of a stroke with `style` in `pen` space for a pen `width`
    /// (user units): its view is the device rectangle `region` widened by
    /// the reach of the pen (the half width times the miter limit, or 1.5
    /// for the other joins and the caps) and two device pixels.
    fn new(
        style: &LineStyle,
        pen: &PenSpace,
        width: f64,
        region: (f64, f64, f64, f64),
        sink: &'a mut dyn FnMut(Piece) -> bool,
    ) -> Walker<'a> {
        let pattern = style
            .pattern()
            .map(|p| Pattern::new(p, style.dash_offset(), pen));
        let half = pen.length(width) / 2.0;
        let factor = if style.join == LineJoin::Miter {
            style.miter_limit().max(1.5)
        } else {
            1.5
        };
        let margin = 2.0 / pen.stretch.1.max(f64::MIN_POSITIVE) * pen.length(1.0);
        let reach = half * factor + margin;
        let (x0, y0, x1, y1) = pen.pen_rect(region);
        Walker {
            pattern,
            view: (x0 - reach, y0 - reach, x1 + reach, y1 + reach),
            sink,
            held: None,
            hold: false,
            stopped: false,
        }
    }

    /// Checks the dash pattern against the path: false (nothing is drawn) if
    /// the pattern is shorter than [`MIN_PATTERN`] device pixels; a solid
    /// line if the visible parts of the path hold more than [`MAX_DASHES`]
    /// dashes.
    fn check_dashes(&mut self, path: &Path, pen: &PenSpace) -> bool {
        let Some(pattern) = &self.pattern else {
            return true;
        };
        let device_total = if pen.to_pen.is_none() {
            pattern.total()
        } else {
            pattern.total() * pen.stretch.0
        };
        if device_total < MIN_PATTERN {
            return false;
        }
        let mut length = 0.0;
        for sub in path.subpaths() {
            let closing = sub.closed.then(|| sub.points.first()).flatten();
            let mut prev: Option<Pt> = None;
            for &p in sub.points.iter().chain(closing) {
                let p = pen.pen(p);
                if let Some(a) = prev
                    && let Some((s, t)) = clip_segment(a, p, self.view)
                {
                    length += (t.0 - s.0).hypot(t.1 - s.1);
                }
                prev = Some(p);
            }
        }
        let dashes = length / pattern.total() * (pattern.lengths.len() / 2) as f64;
        if dashes > MAX_DASHES as f64 {
            log::debug!("a canvas stroke has more than {MAX_DASHES} dashes: it is solid");
            self.pattern = None;
        }
        true
    }

    fn emit(&mut self, piece: Piece) {
        if !self.stopped && !(self.sink)(piece) {
            self.stopped = true;
        }
    }

    fn dot(&mut self, at: Pt, dir: Pt) {
        if clip_segment(at, at, self.view).is_none() {
            return;
        }
        let on = self
            .pattern
            .as_ref()
            .is_none_or(|p| p.at(p.start).0.is_multiple_of(2));
        if on {
            self.emit(Piece::Dot { at, dir });
        }
    }

    /// Ends the dash or line `run`: a piece (held if it is the first of a
    /// closed subpath), or a dot if it has no length.
    fn finish(&mut self, run: Run, dir: Pt) {
        if run.points.len() >= 2 {
            if std::mem::take(&mut self.hold) {
                self.held = Some(run);
            } else {
                self.emit(Piece::Line {
                    points: run.points,
                    smooth: run.smooth,
                    closed: false,
                });
            }
        } else if let Some(&at) = run.points.first() {
            self.hold = false;
            self.emit(Piece::Dot { at, dir });
        }
    }

    /// Gives the pieces of one subpath (two or more points, no repeats).
    fn subpath(&mut self, path: &Run, closed: bool) {
        let points = &path.points;
        let mut state = SubpathState {
            dash: self.pattern.as_ref().map(|p| {
                let (index, left) = p.at(p.start);
                Dash { index, left }
            }),
            current: None,
            toggled: false,
        };
        let on_at_start = state
            .dash
            .as_ref()
            .is_none_or(|d| d.index.is_multiple_of(2));
        self.hold = closed && on_at_start;
        self.held = None;
        let n = points.len();
        let count = if closed { n } else { n - 1 };
        let mut dir = (1.0, 0.0);
        for i in 0..count {
            if self.stopped {
                return;
            }
            if let Some(d) = self.segment(path, i, &mut state) {
                dir = d;
            }
        }
        // A dash that starts at the very end draws nothing, unless it has
        // no length (HTML: the walk ends when the position passes the end).
        if state.current.as_ref().is_some_and(|c| c.points.len() == 1)
            && state.dash.as_ref().is_none_or(|d| d.left > 0.0)
        {
            state.current = None;
        }
        self.close_subpath(state.current, dir, closed && on_at_start, state.toggled);
    }

    /// Walks the segment from point `i` of `path` to the next (cyclically):
    /// its parts before, inside and after the view. Returns its unit
    /// direction (`None` for a segment without one).
    fn segment(&mut self, path: &Run, i: usize, state: &mut SubpathState) -> Option<Pt> {
        let n = path.points.len();
        let (a, b) = (path.points[i], path.points[(i + 1) % n]);
        let d = unit((b.0 - a.0, b.1 - a.1))?;
        let parts = match clip_segment(a, b, self.view) {
            None => [(a, b, false), (b, b, false), (b, b, false)],
            Some((p, q)) => [(a, p, false), (p, q, true), (q, b, false)],
        };
        // The dashes measure the length of the polygon of the curve's
        // measure ([`fine_curve`]), the segment's own on lines.
        let scale = path.scale_at((i + 1) % n);
        for (from, to, visible) in parts {
            let length = (to.0 - from.0).hypot(to.1 - from.1) * scale;
            if length == 0.0 || !length.is_finite() {
                continue;
            }
            // Only the ends of the segment are points of the path.
            let part = Segment {
                a: from,
                b: to,
                a_smooth: path.smooth_at(i) && from == a,
                b_smooth: path.smooth_at((i + 1) % n) && to == b,
                d,
                along: scaled(d, 1.0 / scale),
            };
            if !visible {
                self.skip_part(part, length, &mut state.dash, &mut state.current);
                state.toggled = true;
                continue;
            }
            match &mut state.dash {
                None => state
                    .current
                    .get_or_insert_with(|| Run::at(from, part.a_smooth))
                    .push(to, part.b_smooth),
                Some(dash) => {
                    self.dashes_on(dash, part, length, &mut state.current, &mut state.toggled);
                }
            }
        }
        Some(d)
    }

    /// The dashes of the visible segment `seg`.
    fn dashes_on(
        &mut self,
        state: &mut Dash,
        seg: Segment,
        length: f64,
        current: &mut Option<Run>,
        toggled: &mut bool,
    ) {
        let Segment {
            a,
            b,
            a_smooth,
            b_smooth,
            d,
            along,
        } = seg;
        let mut pos = 0.0;
        while !self.stopped {
            let on = state.index.is_multiple_of(2);
            // A dash that ends exactly at the end of the segment ends in the
            // next one (at its start): on a closed subpath the last dash then
            // joins the first (measured: `dash_4_4_whole` fills the corner).
            if state.left >= length - pos {
                state.left -= length - pos;
                if on {
                    current
                        .get_or_insert_with(|| Run::at(a, a_smooth))
                        .push(b, b_smooth);
                }
                return;
            }
            pos += state.left;
            let q = if pos >= length {
                b
            } else {
                (a.0 + along.0 * pos, a.1 + along.1 * pos)
            };
            if on {
                let mut run = current.take().unwrap_or_else(|| Run::at(a, a_smooth));
                run.push(q, false);
                self.finish(run, d);
            } else {
                *current = Some(Run::at(q, false));
            }
            *toggled = true;
            let Some(pattern) = &self.pattern else {
                return;
            };
            state.index = (state.index + 1) % pattern.lengths.len().max(1);
            state.left = pattern.length(state.index);
        }
    }

    /// Passes over the part `seg` outside the view: ends the piece being
    /// drawn and advances the dash state by `length`.
    fn skip_part(
        &mut self,
        seg: Segment,
        length: f64,
        dash: &mut Option<Dash>,
        current: &mut Option<Run>,
    ) {
        if let Some(mut run) = current.take() {
            run.push(seg.a, false);
            self.finish(run, seg.d);
        }
        self.hold = false;
        if let Some(dash) = dash {
            self.skip(dash, length);
        }
        if dash.as_ref().is_none_or(|d| d.index.is_multiple_of(2)) {
            *current = Some(Run::at(seg.b, false));
        }
    }

    /// Advances the dash state by `length` without pieces.
    fn skip(&self, state: &mut Dash, length: f64) {
        let Some(pattern) = &self.pattern else {
            return;
        };
        let total = pattern.total();
        let phase = pattern.sums.get(state.index + 1).copied().unwrap_or(0.0) - state.left;
        let phase = (phase + length).rem_euclid(total);
        let (index, left) = pattern.at(if phase.is_finite() { phase } else { 0.0 });
        state.index = index;
        state.left = left;
    }

    /// Ends the subpath: the open piece at its end is the last. On a closed
    /// subpath that is "on" at its start (`joins`), the last piece joins the
    /// held first piece if both touch the start, or it is the whole closed
    /// subpath if nothing cut it.
    fn close_subpath(&mut self, current: Option<Run>, dir: Pt, joins: bool, toggled: bool) {
        self.hold = false;
        let held = self.held.take();
        let Some(mut last) = current else {
            if let Some(first) = held {
                self.finish(first, dir);
            }
            return;
        };
        if joins && !toggled {
            if last.points.len() >= 2 && last.points.first() == last.points.last() {
                last.points.pop();
                last.smooth.pop();
            }
            if last.points.len() >= 2 {
                self.emit(Piece::Line {
                    points: last.points,
                    smooth: last.smooth,
                    closed: true,
                });
            }
            return;
        }
        match held {
            Some(first) if first.points.first() == last.points.last() => {
                // The start point joins the two: its flag is the first's.
                if let (Some(s), Some(f)) = (last.smooth.last_mut(), first.smooth.first()) {
                    *s = *f;
                }
                for (i, &p) in first.points.iter().enumerate().skip(1) {
                    last.push(p, first.smooth_at(i));
                }
                self.finish(last, dir);
            }
            Some(first) => {
                self.finish(first, dir);
                self.finish(last, dir);
            }
            None => self.finish(last, dir),
        }
    }
}

/// The part of the segment from `a` to `b` inside the rectangle `(x0, y0,
/// x1, y1)`, or `None`. Each cut point gets the rectangle's coordinate
/// exactly and the other one by interpolation along the edge's axis, so a
/// segment from -1e30 to 1e30 keeps its precision where it crosses the view.
pub(crate) fn clip_segment(
    a: Pt,
    b: Pt,
    (x0, y0, x1, y1): (f64, f64, f64, f64),
) -> Option<(Pt, Pt)> {
    let (mut a, mut b) = (a, b);
    for (axis, value, keep_above) in [(0, x0, true), (0, x1, false), (1, y0, true), (1, y1, false)]
    {
        let coord = |p: Pt| if axis == 0 { p.0 } else { p.1 };
        let inside = |p: Pt| {
            let c = coord(p);
            if keep_above { c >= value } else { c <= value }
        };
        match (inside(a), inside(b)) {
            (true, true) => {}
            (false, false) => return None,
            (was, _) => {
                let (ca, cb) = (coord(a), coord(b));
                let t = (value - ca) / (cb - ca);
                let cut = if axis == 0 {
                    (value, a.1 + (b.1 - a.1) * t)
                } else {
                    (a.0 + (b.0 - a.0) * t, value)
                };
                if !(cut.0.is_finite() && cut.1.is_finite()) {
                    return None;
                }
                if was {
                    b = cut;
                } else {
                    a = cut;
                }
            }
        }
    }
    Some((a, b))
}
