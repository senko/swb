//! Unit tests of the stroker's geometry.

use std::f64::consts::PI;

use super::*;
use crate::path::Path;

fn line_path(points: &[Pt], closed: bool) -> Path {
    let mut path = Path::default();
    path.move_to(points[0]);
    for &p in &points[1..] {
        path.line_to(p);
    }
    if closed {
        path.close();
    }
    path
}

fn style(width: f64) -> LineStyle {
    let mut s = LineStyle::default();
    s.set_width(width);
    s
}

/// `setLineDash` with a budget of its own.
trait SetDash {
    fn dash_list(&mut self, list: &[f64]);
}

impl SetDash for LineStyle {
    fn dash_list(&mut self, list: &[f64]) {
        self.set_dash(list, &DocumentCanvasState::default());
    }
}

const REGION: (f64, f64, f64, f64) = (0.0, 0.0, 64.0, 64.0);

/// What a stroke draws.
enum Plan {
    Nothing,
    Outline(Path),
    Hairline(
        #[allow(dead_code, reason = "matched in patterns")] PenSpace,
        u32,
    ),
}

fn plan(
    path: &Path,
    s: &LineStyle,
    m: &Matrix,
    region: (f64, f64, f64, f64),
    rect: bool,
    budget: &mut dyn FnMut(u64) -> bool,
) -> Plan {
    match mode(s, m, rect) {
        Mode::Nothing => Plan::Nothing,
        Mode::Hairline(pen, scale) => Plan::Hairline(pen, scale),
        Mode::Outline(pen) => {
            outline(path, s, &pen, region, u64::MAX, budget).map_or(Plan::Nothing, Plan::Outline)
        }
    }
}

/// The pieces of a stroke.
fn pieces(
    path: &Path,
    s: &LineStyle,
    pen: &PenSpace,
    width: f64,
    region: (f64, f64, f64, f64),
    budget: &mut dyn FnMut(u64) -> bool,
) -> Option<Vec<Piece>> {
    let mut out = Vec::new();
    let tracing = Tracing { width, fine: None };
    walk(path, s, pen, tracing, region, budget, &mut |p| {
        out.push(p);
        true
    })
    .then_some(out)
}

fn outline_of(path: &Path, s: &LineStyle, m: &Matrix) -> Path {
    match plan(path, s, m, REGION, false, &mut |_| true) {
        Plan::Outline(p) => p,
        Plan::Nothing => Path::default(),
        Plan::Hairline(..) => panic!("a hairline"),
    }
}

/// The area of the union of the outline's polygons, by sampling a fine
/// grid (non-zero rule).
fn area(path: &Path) -> f64 {
    let step = 1.0 / 32.0;
    let mut covered = 0usize;
    for iy in 0..(64 * 32) {
        for ix in 0..(64 * 32) {
            let p = ((f64::from(ix) + 0.5) * step, (f64::from(iy) + 0.5) * step);
            if crate::raster::contains(path, p, crate::raster::FillRule::NonZero) {
                covered += 1;
            }
        }
    }
    covered as f64 * step * step
}

#[test]
fn a_butt_line_is_its_rectangle() {
    let path = line_path(&[(4.0, 16.0), (28.0, 16.0)], false);
    let out = outline_of(&path, &style(4.0), &Matrix::IDENTITY);
    assert!((area(&out) - 96.0).abs() < 0.2, "{}", area(&out));
}

#[test]
fn caps_add_their_area() {
    let path = line_path(&[(10.0, 16.0), (22.0, 16.0)], false);
    let mut s = style(6.0);
    s.cap = LineCap::Square;
    assert!((area(&outline_of(&path, &s, &Matrix::IDENTITY)) - 18.0 * 6.0).abs() < 0.2);
    s.cap = LineCap::Round;
    // The caps are inscribed polygons of the arc rule (16 sides a circle at
    // this radius): 0.72 px^2 less than the discs.
    let round = 12.0 * 6.0 + PI * 9.0;
    assert!((area(&outline_of(&path, &s, &Matrix::IDENTITY)) - round).abs() < 1.0);
}

#[test]
fn the_miter_cutoff_is_one_over_sin_half_theta() {
    // Two segments meeting at an angle theta: the miter is drawn when
    // 1 / sin(theta / 2) <= limit. Limit 2: theta 60 degrees is the cutoff.
    let corner = |theta_deg: f64| {
        let t = theta_deg.to_radians();
        let v = (32.0, 32.0);
        let a = (v.0 - 20.0, v.1);
        let b = (v.0 - 20.0 * t.cos(), v.1 - 20.0 * t.sin());
        line_path(&[a, v, b], false)
    };
    let mut s = style(4.0);
    s.set_miter_limit(2.0);
    let miter = area(&outline_of(&corner(61.0), &s, &Matrix::IDENTITY));
    s.join = LineJoin::Bevel;
    let bevel = area(&outline_of(&corner(61.0), &s, &Matrix::IDENTITY));
    assert!(miter > bevel + 1.0, "{miter} {bevel}");
    s.join = LineJoin::Miter;
    let cut = area(&outline_of(&corner(59.0), &s, &Matrix::IDENTITY));
    s.join = LineJoin::Bevel;
    let bevel = area(&outline_of(&corner(59.0), &s, &Matrix::IDENTITY));
    assert!((cut - bevel).abs() < 1e-9, "{cut} {bevel}");
}

#[test]
fn zero_length_subpaths_draw_dots_with_round_and_square_caps() {
    let dot = |build: &dyn Fn(&mut Path), cap: LineCap| {
        let mut path = Path::default();
        build(&mut path);
        let mut s = style(4.0);
        s.cap = cap;
        area(&outline_of(&path, &s, &Matrix::IDENTITY))
    };
    let p = (12.0, 12.0);
    let move_line = |path: &mut Path| {
        path.move_to(p);
        path.line_to(p);
    };
    let move_close = |path: &mut Path| {
        path.move_to(p);
        path.close();
    };
    let move_line_close = |path: &mut Path| {
        path.move_to(p);
        path.line_to(p);
        path.close();
    };
    let move_only = |path: &mut Path| path.move_to(p);
    let line_only = |path: &mut Path| path.line_to(p);
    assert!((dot(&move_line, LineCap::Square) - 16.0).abs() < 0.1);
    assert!((dot(&move_line, LineCap::Round) - 12.5).abs() < 0.5);
    assert_eq!(dot(&move_line, LineCap::Butt), 0.0);
    assert!((dot(&move_close, LineCap::Square) - 16.0).abs() < 0.1);
    assert!((dot(&line_only, LineCap::Square) - 16.0).abs() < 0.1);
    assert_eq!(dot(&move_line_close, LineCap::Square), 0.0);
    assert_eq!(dot(&move_only, LineCap::Square), 0.0);
}

#[test]
fn dashes_cut_the_line_and_restart_per_subpath() {
    let mut s = style(2.0);
    s.dash_list(&[4.0]);
    let path = line_path(&[(2.0, 8.0), (34.0, 8.0)], false);
    // [4] is [4, 4]: 4 dashes of 4 on 32.
    let p = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let dashes = pieces(&path, &s, &p, 2.0, REGION, &mut |_| true).expect("pieces");
    assert_eq!(dashes.len(), 4);
    assert!((area(&outline_of(&path, &s, &Matrix::IDENTITY)) - 32.0).abs() < 0.2);
    // The offset shifts the pattern left: the first dash is 3 long.
    s.set_dash_offset(1.0);
    let dashes = pieces(&path, &s, &p, 2.0, REGION, &mut |_| true).expect("pieces");
    let Piece::Line { points, .. } = &dashes[0] else {
        panic!("a line");
    };
    assert_eq!(points.as_slice(), [(2.0, 8.0), (5.0, 8.0)]);
}

#[test]
fn a_closed_dashed_rectangle_joins_the_last_dash_to_the_first() {
    let mut s = style(2.0);
    s.dash_list(&[4.0, 4.0]);
    let mut path = Path::default();
    path.rect([(4.0, 4.0), (34.0, 4.0), (34.0, 24.0), (4.0, 24.0)]);
    let p = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let pieces = pieces(&path, &s, &p, 2.0, REGION, &mut |_| true).expect("pieces");
    // The perimeter 100 = 12.5 patterns: the last dash ends at the start and
    // joins the first.
    let first = &pieces[pieces.len() - 1];
    let Piece::Line { points, .. } = first else {
        panic!("a line");
    };
    assert!(points.contains(&(4.0, 4.0)));
    assert_eq!(points.first(), Some(&(4.0, 8.0)));
}

#[test]
fn tiny_patterns_draw_nothing_and_too_many_dashes_are_solid() {
    let mut s = style(2.0);
    s.dash_list(&[1e-6, 1e-6]);
    let path = line_path(&[(2.0, 8.0), (38.0, 8.0)], false);
    assert!(matches!(
        plan(&path, &s, &Matrix::IDENTITY, REGION, false, &mut |_| true),
        Plan::Nothing
    ));
    s.dash_list(&[0.001, 0.001]);
    assert!(matches!(
        plan(&path, &s, &Matrix::IDENTITY, REGION, false, &mut |_| true),
        Plan::Outline(_)
    ));
    // 3.6 million dashes on the view: one solid piece.
    s.dash_list(&[1e-5, 1e-5]);
    let long = line_path(&[(-200.0, 8.0), (200.0, 8.0)], false);
    let p = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let solid = pieces(&long, &s, &p, 2.0, REGION, &mut |_| true).expect("pieces");
    assert_eq!(solid.len(), 1);
}

#[test]
fn far_segments_and_dashes_are_skipped() {
    let mut s = style(2.0);
    s.dash_list(&[1.0, 1.0]);
    let path = line_path(&[(-499_999.0, 8.0), (500_001.0, 8.0)], false);
    let p = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let pieces = pieces(&path, &s, &p, 2.0, REGION, &mut |_| true).expect("pieces");
    // Only the dashes near the region: about 70 px of 1e6.
    assert!(pieces.len() < 60, "{}", pieces.len());
}

#[test]
fn the_pen_is_mapped_by_the_transform_at_stroke_time() {
    // scale(2, 1): a vertical line of width 1 is 2 px wide, a horizontal one
    // 1 px high (device width of the horizontal: 1, a hairline at 2 > 1).
    let path = line_path(&[(8.0, 4.0), (8.0, 28.0)], false);
    let m = Matrix::new(2.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    let s = style(2.0);
    let out = outline_of(&path, &s, &m);
    // The device path is the vertical line at x 8 (already mapped): the pen
    // is 4 px wide in x.
    assert!((area(&out) - 24.0 * 4.0).abs() < 0.2, "{}", area(&out));
    // A singular transform draws nothing.
    let singular = Matrix::new(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    assert!(matches!(
        plan(&path, &s, &singular, REGION, false, &mut |_| true),
        Plan::Nothing
    ));
}

#[test]
fn hairlines_are_strokes_of_device_width_up_to_one() {
    let path = line_path(&[(4.0, 8.5), (28.0, 8.5)], false);
    let run =
        |w: f64, m: Matrix, rect: bool| plan(&path, &style(w), &m, REGION, rect, &mut |_| true);
    assert!(matches!(
        run(1.0, Matrix::IDENTITY, false),
        Plan::Hairline(_, 256)
    ));
    assert!(matches!(run(1.0, Matrix::IDENTITY, true), Plan::Outline(_)));
    assert!(matches!(
        run(0.5, Matrix::IDENTITY, false),
        Plan::Hairline(_, 128)
    ));
    assert!(matches!(
        run(1.001, Matrix::IDENTITY, false),
        Plan::Outline(_)
    ));
    // scale(2, 1) and 0.3: the widths 0.6 and 0.3, the mean 0.45.
    let m = Matrix::new(2.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    assert!(matches!(run(0.3, m, false), Plan::Hairline(_, 115)));
    assert!(matches!(run(0.55, m, false), Plan::Outline(_)));
}

#[test]
fn huge_values_draw_nothing_or_stay_bounded() {
    let path = line_path(&[(4.0, 16.0), (28.0, 16.0)], false);
    let mut s = style(1e100);
    assert!(matches!(
        plan(&path, &s, &Matrix::IDENTITY, REGION, false, &mut |_| true),
        Plan::Nothing
    ));
    s.set_width(1e30);
    let Plan::Outline(out) = plan(&path, &s, &Matrix::IDENTITY, REGION, false, &mut |_| true)
    else {
        panic!("an outline");
    };
    // Clipped to the region: few points.
    assert!(out.len() < 32, "{}", out.len());
    let far = line_path(&[(-1e300, 32.0), (1e300, 32.5)], false);
    assert!(matches!(
        plan(
            &far,
            &style(2.0),
            &Matrix::IDENTITY,
            REGION,
            false,
            &mut |_| true
        ),
        Plan::Nothing
    ));
    s.set_width(4.0);
    s.set_miter_limit(1e300);
    let corner = line_path(&[(4.0, 4.0), (28.0, 8.0), (4.0, 12.0)], false);
    assert!(matches!(
        plan(&corner, &s, &Matrix::IDENTITY, REGION, false, &mut |_| true),
        Plan::Nothing
    ));
}

#[test]
fn the_line_values_are_float32() {
    let mut s = LineStyle::default();
    s.set_width(1e-9);
    assert_eq!(s.width(), f64::from(1e-9f32));
    s.set_width(1e300);
    assert_eq!(s.width(), f64::from(f32::MAX));
    s.set_width(0.0);
    s.set_width(-1.0);
    s.set_width(f64::NAN);
    assert_eq!(s.width(), f64::from(f32::MAX));
    s.dash_list(&[1.0, 2.0, 3.0]);
    assert_eq!(s.dash(), [1.0, 2.0, 3.0, 1.0, 2.0, 3.0]);
    s.dash_list(&[1.0, -2.0]);
    assert_eq!(s.dash().len(), 6);
    s.dash_list(&[f64::INFINITY]);
    assert_eq!(s.dash().len(), 6);
}

/// A circle of radius `r` around (32, 32).
fn circle(r: f64) -> Path {
    let mut path = Path::default();
    path.arc(&Matrix::IDENTITY, (32.0, 32.0), (r, r), 0.0, 0.0, 2.0 * PI);
    path
}

#[test]
fn strokes_cut_curves_finer_and_measure_dashes_on_their_own_polygon() {
    let pen = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let outline = Tracing {
        width: 3.0,
        fine: Some(Fine::Outline {
            tolerance: 0.05,
            offset: 1.5,
        }),
    };
    let solid = style(3.0);
    let mut lines = Vec::new();
    let mut sink = |p: Piece| {
        lines.push(p);
        true
    };
    assert!(walk(
        &circle(20.0),
        &solid,
        &pen,
        outline,
        REGION,
        &mut |_| true,
        &mut sink
    ));
    let Some(Piece::Line { points, closed, .. }) = lines.first() else {
        panic!("a line");
    };
    // The path has 23 sides; the outline's polygon keeps the offset circle
    // of radius 21.5 within 0.05 px: 47 sides.
    assert!(*closed && points.len() == 47, "{}", points.len());
    // A dash of 30 on a circle of radius 20 ends where the polygon of 16
    // sides is 30 long: further along the circle than 30.
    let mut dashed = style(2.0);
    dashed.dash_list(&[30.0, 1000.0]);
    let pieces = pieces_with(&circle(20.0), &dashed, outline);
    let Some(Piece::Line { points, .. }) = pieces.first() else {
        panic!("a dash");
    };
    let end = points[points.len() - 1];
    let angle = (end.1 - 32.0).atan2(end.0 - 32.0);
    let side = 2.0 * 20.0 * (PI / 16.0).sin();
    let expected = 30.0 / side * (2.0 * PI / 16.0);
    assert!((angle - expected).abs() < 1e-3, "{angle} {expected}");
    assert!(angle * 20.0 > 30.1);
}

/// The pieces of a stroke with the identity transform.
fn pieces_with(path: &Path, s: &LineStyle, tracing: Tracing) -> Vec<Piece> {
    let pen = PenSpace::new(&Matrix::IDENTITY).expect("not singular");
    let mut out = Vec::new();
    walk(path, s, &pen, tracing, REGION, &mut |_| true, &mut |p| {
        out.push(p);
        true
    });
    out
}

#[test]
fn dash_lists_take_memory_from_the_document_until_the_last_state_drops_them() {
    let budget = DocumentCanvasState::new(1000);
    let mut s = LineStyle::default();
    // 100 entries: 800 bytes.
    s.set_dash(&[1.0; 100], &budget);
    assert_eq!(budget.used(), 800);
    // A saved copy shares the list.
    let saved = s.clone();
    // 50 more entries do not fit: the old list stays.
    s.set_dash(&[2.0; 50], &budget);
    assert_eq!(s.dash().len(), 100);
    s.set_dash(&[], &budget);
    assert_eq!(budget.used(), 800);
    drop(saved);
    assert_eq!(budget.used(), 0);
    s.set_dash(&[2.0; 25], &budget);
    assert_eq!(budget.used(), 400);
    // Too long for any budget.
    s.set_dash(
        &vec![1.0; MAX_DASH_ENTRIES + 1],
        &DocumentCanvasState::default(),
    );
    assert_eq!(s.dash().len(), 50);
}
