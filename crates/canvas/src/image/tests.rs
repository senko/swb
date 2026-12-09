//! Unit tests of `drawImage`: the values are Chromium's (the cases
//! `drawimage-*` of `tools/probes/canvas-2d.json`, the answers in
//! `crates/engine/tests/data/canvas-2d.json`), for the 4 x 4 image of the
//! probe. The pixel lists are in the form of the probe's `D()`.

use std::f64::consts::FRAC_PI_2;

use crate::tests::d;
use crate::{Canvas, Composite, DocumentCanvasState, ImageSource, Matrix, Quality};

/// The probe's source image: straight RGBA.
const PIXELS: [[u8; 4]; 16] = [
    [255, 0, 0, 255],
    [0, 255, 0, 255],
    [0, 0, 255, 255],
    [255, 255, 255, 255],
    [255, 255, 0, 128],
    [0, 255, 255, 128],
    [255, 0, 255, 64],
    [0, 0, 0, 0],
    [10, 20, 30, 255],
    [100, 110, 120, 255],
    [200, 210, 220, 255],
    [250, 100, 50, 200],
    [0, 0, 0, 255],
    [128, 128, 128, 255],
    [255, 128, 0, 255],
    [17, 34, 51, 255],
];

/// A 4 x 4 canvas with the image of the probe.
fn source(memory: &DocumentCanvasState) -> Canvas {
    let mut c = Canvas::new(4, 4, false, memory);
    let data: Vec<u8> = PIXELS.iter().flatten().copied().collect();
    c.write_pixels(&data, (4, 4), (0, 0), (0, 0, 4, 4));
    c
}

/// Draws `rects` (3, 5 or 9 numbers of the call) of the source into `dest`.
fn draw(dest: &mut Canvas, src: &Canvas, args: &[f64]) {
    let bitmap = src.snapshot().expect("the source has a bitmap");
    let image = ImageSource {
        width: src.width(),
        height: src.height(),
        data: bitmap.data(),
        origin_clean: src.origin_clean(),
    };
    let (w, h) = (f64::from(src.width()), f64::from(src.height()));
    let (s, t) = match args.len() {
        2 => ([0.0, 0.0, w, h], [args[0], args[1], w, h]),
        4 => ([0.0, 0.0, w, h], [args[0], args[1], args[2], args[3]]),
        _ => (
            [args[0], args[1], args[2], args[3]],
            [args[4], args[5], args[6], args[7]],
        ),
    };
    dest.draw_image(&image, s, t);
}

fn canvas(size: u32, memory: &DocumentCanvasState) -> Canvas {
    Canvas::new(size, size, false, memory)
}

#[test]
fn nearest_scaling_takes_the_pixel_under_the_center_with_the_edge_nudge() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(32, &memory);
    c.state_mut().smoothing = false;
    draw(&mut c, &src, &[0.0, 0.0, 6.0, 6.0]);
    // Scale 1.5: the 2, 1, 2, 1 pattern.
    assert_eq!(
        d(&c, 0, 0, 7, 1),
        "ff0000ff*2 00ff00ff 0000ffff*2 ffffffff 00000000"
    );
    c.clear_rect(0.0, 0.0, 32.0, 32.0);
    draw(&mut c, &src, &[0.0, 0.0, 2.0, 2.0]);
    // Scale 0.5: the sample on the edge between two pixels takes the
    // earlier one (columns 0 and 2).
    assert_eq!(d(&c, 0, 0, 3, 1), "ff0000ff 0000ffff 00000000");
    c.clear_rect(0.0, 0.0, 32.0, 32.0);
    draw(&mut c, &src, &[0.0, 0.0, 1.0, 1.0]);
    assert_eq!(d(&c, 0, 0, 2, 1), "00ffff80 00000000");
}

#[test]
fn bilinear_weights_are_truncated_to_sixteenths() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(32, &memory);
    draw(&mut c, &src, &[0.0, 0.0, 8.0, 8.0]);
    assert_eq!(
        d(&c, 0, 0, 9, 1),
        "ff0000ff bf3f00ff 3fbf00ff 00bf3fff 003fbfff 3f3fffff bfbfffff ffffffff 00000000"
    );
    // Scale 0.5 averages 2 x 2, the edge pixels clamped.
    c.clear_rect(0.0, 0.0, 32.0, 32.0);
    draw(&mut c, &src, &[0.0, 0.0, 2.0, 2.0]);
    assert_eq!(d(&c, 0, 0, 2, 1), "7faa2bbf 8d70ff8f");
}

#[test]
fn medium_and_high_filter_when_scaling_up_and_equal_low_when_scaling_down() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(32, &memory);
    c.state_mut().smoothing_quality = Quality::Medium;
    draw(&mut c, &src, &[0.0, 0.0, 8.0, 8.0]);
    assert_eq!(
        d(&c, 0, 0, 8, 1),
        "ff0000ff bf4000ff 40bf00ff 00bf40ff 0040bfff 4040ffff bfbfffff ffffffff"
    );
    c.clear_rect(0.0, 0.0, 32.0, 32.0);
    c.state_mut().smoothing_quality = Quality::High;
    draw(&mut c, &src, &[0.0, 0.0, 8.0, 8.0]);
    assert_eq!(
        d(&c, 0, 0, 8, 1),
        "ff0000ff c44000ff 3ec900ff 00c63cff 003cc4ff 3e39ffff c6c2ffff ffffffff"
    );
    c.clear_rect(0.0, 0.0, 32.0, 32.0);
    draw(&mut c, &src, &[0.0, 0.0, 2.0, 2.0]);
    assert_eq!(d(&c, 0, 0, 2, 1), "7faa2bbf 8d70ff8f");
}

#[test]
fn a_fractional_destination_rounds_half_up_without_smoothing_and_blends_with_it() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(16, &memory);
    c.state_mut().smoothing = false;
    for (x, y, at) in [
        (0.5, 0.5, (1, 1)),
        (0.25, 0.25, (0, 0)),
        (2.4, 2.6, (2, 3)),
        (-0.5, -0.5, (0, 0)),
        (3.5, 3.5, (4, 4)),
    ] {
        c.clear_rect(0.0, 0.0, 16.0, 16.0);
        draw(&mut c, &src, &[x, y]);
        assert_eq!(d(&c, at.0, at.1, 1, 1), "ff0000ff", "at {x}, {y}");
        assert_eq!(d(&c, at.0 - 1, at.1, 1, 1), "00000000", "left of {x}, {y}");
    }
    c.state_mut().smoothing = true;
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    draw(&mut c, &src, &[0.5, 0.5]);
    assert_eq!(d(&c, 0, 1, 3, 1), "00000000 7faa2bbf 178aa2af");
    // An offset within 0.001 of a whole number is a copy.
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    draw(&mut c, &src, &[1.001, 1.001]);
    assert_eq!(d(&c, 1, 1, 4, 1), "ff0000ff 00ff00ff 0000ffff ffffffff");
}

#[test]
fn rectangles_are_normalized_clipped_and_checked() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(16, &memory);
    // A negative size does not mirror.
    draw(&mut c, &src, &[5.0, 1.0, -4.0, 4.0]);
    assert_eq!(
        d(&c, 0, 1, 6, 1),
        "00000000 ff0000ff 00ff00ff 0000ffff ffffffff 00000000"
    );
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    // A source rectangle that leaves the image is clipped, the destination
    // follows in proportion: (2, 2, 4, 4) into (0, 0, 8, 8) draws 4 x 4.
    draw(&mut c, &src, &[2.0, 2.0, 4.0, 4.0, 0.0, 0.0, 8.0, 8.0]);
    assert_eq!(
        d(&c, 0, 0, 5, 1),
        "adb0c9d3 d6afbec0 eb8168a4 fa633196 00000000"
    );
    // Nothing: empty, outside, not finite.
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    for args in [
        [1.0, 1.0, 0.0, 2.0, 0.0, 0.0, 4.0, 4.0],
        [10.0, 10.0, 4.0, 4.0, 0.0, 0.0, 4.0, 4.0],
        [0.0, 0.0, 4.0, 4.0, 0.0, 0.0, 0.0, 4.0],
        [f64::NAN, 0.0, 4.0, 4.0, 0.0, 0.0, 4.0, 4.0],
        [0.0, 0.0, f64::INFINITY, 4.0, 0.0, 0.0, 4.0, 4.0],
        [0.0, 0.0, 4.0, 4.0, 0.0, 0.0, f64::NEG_INFINITY, 4.0],
        [-1.7e308, 0.0, 1.7e308, 4.0, 0.0, 0.0, 4.0, 4.0],
        [0.0, 0.0, 1e-320, 4.0, 0.0, 0.0, 4.0, 4.0],
    ] {
        draw(&mut c, &src, &args);
    }
    assert_eq!(d(&c, 0, 0, 16, 16), "00000000*256");
}

#[test]
fn a_destination_smaller_than_a_pixel_is_anti_aliased() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(16, &memory);
    c.state_mut().smoothing = false;
    draw(&mut c, &src, &[1.0, 1.0, 0.5, 0.5]);
    assert_eq!(d(&c, 1, 1, 2, 1), "1020313f 00000000");
}

#[test]
fn right_angles_are_exact_and_other_angles_blend_the_edges() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(16, &memory);
    c.state_mut().smoothing = false;
    c.translate(8.0, 0.0);
    c.rotate(FRAC_PI_2);
    draw(&mut c, &src, &[0.0, 0.0]);
    assert_eq!(d(&c, 4, 0, 4, 1), "000000ff 0a141eff ffff0080 ff0000ff");
    c.set_transform(&Matrix::IDENTITY);
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    c.translate(8.0, 8.0);
    c.scale(-1.0, 1.0);
    draw(&mut c, &src, &[0.0, 0.0]);
    assert_eq!(d(&c, 4, 8, 4, 1), "ffffffff 0000ffff 00ff00ff ff0000ff");
    c.set_transform(&Matrix::IDENTITY);
    c.clear_rect(0.0, 0.0, 16.0, 16.0);
    c.translate(8.0, 2.0);
    c.rotate(std::f64::consts::FRAC_PI_4);
    draw(&mut c, &src, &[0.0, 0.0]);
    // The corner pixels have partial coverage.
    let corner = d(&c, 7, 2, 2, 1);
    assert_ne!(corner, "00000000*2");
    assert!(corner.contains("ff0000"), "{corner}");
}

#[test]
fn the_destination_canvas_as_source_is_copied_first() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(16, &memory);
    draw(&mut c, &src, &[0.0, 0.0]);
    let before = memory.used();
    let own = c.snapshot().expect("a bitmap");
    let image = ImageSource {
        width: 16,
        height: 16,
        data: own.data(),
        origin_clean: true,
    };
    c.draw_image(&image, [0.0, 0.0, 16.0, 16.0], [1.0, 1.0, 16.0, 16.0]);
    assert_eq!(
        d(&c, 0, 1, 6, 1),
        "ffff0080 ff0000ff 00ff00ff 0000ffff ffffffff 00000000"
    );
    assert_eq!(memory.used(), before);
}

#[test]
fn unbounded_operations_clear_outside_the_drawn_rectangle() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(8, &memory);
    c.state_mut().fill = crate::tests::red();
    c.fill_rect(0.0, 0.0, 8.0, 8.0);
    c.state_mut().composite = Composite::SourceIn;
    draw(&mut c, &src, &[2.0, 2.0]);
    assert_eq!(d(&c, 0, 0, 8, 1), "00000000*8");
    assert_eq!(
        d(&c, 1, 2, 6, 1),
        "00000000 ff0000ff 00ff00ff 0000ffff ffffffff 00000000"
    );
    assert_eq!(d(&c, 2, 3, 4, 1), "ffff0080 00ffff80 ff00ff40 00000000");
    // A source-over of the same image is the image over red.
    c.clear_rect(0.0, 0.0, 8.0, 8.0);
    c.state_mut().composite = Composite::SourceOver;
    c.fill_rect(0.0, 0.0, 8.0, 8.0);
    draw(&mut c, &src, &[0.0, 0.0]);
    assert_eq!(
        d(&c, 0, 0, 5, 1),
        "ff0000ff 00ff00ff 0000ffff ffffffff ff0000ff"
    );
}

#[test]
fn global_alpha_scales_the_image() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let mut c = canvas(8, &memory);
    c.state_mut().composite = Composite::Lighter;
    c.set_global_alpha(0.5);
    draw(&mut c, &src, &[0.0, 0.0]);
    // Opaque red at half alpha: 128 premultiplied, alpha 128.
    assert_eq!(d(&c, 0, 0, 2, 1), "ff000080 00ff0080");
    c.set_global_alpha(0.0);
    c.clear_rect(0.0, 0.0, 8.0, 8.0);
    draw(&mut c, &src, &[0.0, 0.0]);
    assert_eq!(d(&c, 0, 0, 2, 1), "00000000*2");
}

#[test]
fn the_unscaled_copy_equals_the_sampled_draw() {
    // The path of the sprites (whole offset, no scale) and the general
    // path (the same offset plus a negligible rotation-free scale of 1)
    // draw the same pixels: compare a whole-offset draw with a draw that
    // the general path takes (a fractional source origin that is still a
    // whole copy).
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    for smoothing in [false, true] {
        let mut a = canvas(16, &memory);
        let mut b = canvas(16, &memory);
        for c in [&mut a, &mut b] {
            c.state_mut().smoothing = smoothing;
            c.state_mut().fill = crate::tests::red();
            c.fill_rect(0.0, 0.0, 16.0, 16.0);
        }
        draw(&mut a, &src, &[3.0, 2.0]);
        // 0.0004 is within the snap.
        draw(&mut b, &src, &[3.0004, 2.0004]);
        assert_eq!(
            d(&a, 0, 0, 16, 16),
            d(&b, 0, 0, 16, 16),
            "smoothing {smoothing}"
        );
    }
}

/// M19 step 4b: the fast path of `source-over` with the nearest and `low` filters equals the
/// general path byte for byte: scales up and down, flips, fractional and negative positions,
/// partial edges, global alpha, whole-pixel clips, a translucent backdrop.
#[test]
fn the_fast_path_equals_the_general_path() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let transforms = [
        Matrix::default(),
        Matrix {
            a: 2.0,
            d: 2.0,
            ..Matrix::default()
        },
        Matrix {
            a: -1.0,
            d: 1.0,
            e: 40.0,
            ..Matrix::default()
        },
        Matrix {
            a: 0.5,
            d: 0.5,
            e: 3.25,
            f: -1.5,
            ..Matrix::default()
        },
        Matrix {
            a: 1.0,
            d: -1.0,
            f: 40.0,
            ..Matrix::default()
        },
    ];
    let draws: [&[f64]; 9] = [
        &[0.0, 0.0],
        &[3.3, 2.7],
        &[-2.5, 5.0, 11.0, 7.0],
        &[5.0, 5.0, 23.7, 9.1],
        &[1.0, 1.0, 40.0, 40.0],
        &[0.0, 0.0, 0.4, 0.4],
        &[1.0, 1.0, 2.0, 2.0, 4.5, 4.5, 20.0, 13.0],
        &[0.5, 0.5, 3.0, 3.0, 2.0, 2.0, 7.0, 7.0],
        &[-3.0, -3.0, 9.0, 9.0, 30.0, 30.0, 17.0, 17.0],
    ];
    // The target: (a clip rectangle or none, the quality, an `{alpha: false}` canvas). A clip of
    // whole pixels takes the fast path; one of fractional edges does not; `medium` and `high`
    // on a downscale pick the general path, whatever the table says.
    let variants: [(Option<[f64; 4]>, Quality, bool); 6] = [
        (None, Quality::Low, false),
        (Some([5.0, 6.0, 30.0, 25.0]), Quality::Low, false),
        (Some([5.5, 6.25, 30.0, 25.0]), Quality::Low, false),
        (None, Quality::Medium, false),
        (None, Quality::High, false),
        (None, Quality::Low, true),
    ];
    let render = |general: bool| {
        super::GENERAL_ONLY.with(|g| g.set(general));
        let mut out = Vec::new();
        for (v, &(clip, quality, opaque)) in variants.iter().enumerate() {
            for (t, m) in transforms.iter().enumerate() {
                for (k, args) in draws.iter().enumerate() {
                    for smoothing in [false, true] {
                        for alpha in [1.0, 0.4] {
                            let mut c = Canvas::new(48, 48, opaque, &memory);
                            c.state_mut().fill = crate::tests::red();
                            c.fill_rect(0.0, 0.0, 24.0, 48.0);
                            if let Some([x, y, w, h]) = clip {
                                c.begin_path();
                                c.rect(x, y, w, h);
                                c.clip(crate::FillRule::NonZero);
                            }
                            c.state_mut().smoothing = smoothing;
                            c.state_mut().smoothing_quality = quality;
                            c.state_mut().global_alpha = alpha;
                            c.state_mut().transform = *m;
                            draw(&mut c, &src, args);
                            out.push((v, t, k, smoothing, alpha, d(&c, 0, 0, 48, 48)));
                        }
                    }
                }
            }
        }
        super::GENERAL_ONLY.with(|g| g.set(false));
        out
    };
    assert_eq!(render(false), render(true));
}

#[test]
fn an_image_that_is_not_origin_clean_taints_a_draw_with_a_rectangle() {
    let memory = DocumentCanvasState::default();
    let src = source(&memory);
    let bitmap = src.snapshot().expect("a bitmap");
    let foreign = ImageSource {
        width: 4,
        height: 4,
        data: bitmap.data(),
        origin_clean: false,
    };
    let mut c = canvas(8, &memory);
    // An empty source rectangle and one outside do not taint.
    c.draw_image(&foreign, [0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 4.0, 4.0]);
    c.draw_image(&foreign, [100.0, 100.0, 2.0, 2.0], [0.0, 0.0, 4.0, 4.0]);
    assert!(c.origin_clean());
    c.draw_image(&foreign, [0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 4.0, 4.0]);
    assert!(!c.origin_clean());
    // A tainted canvas taints the canvas that it is drawn into.
    let mut other = canvas(8, &memory);
    draw(&mut other, &c, &[0.0, 0.0]);
    assert!(!other.origin_clean());
    // `reset()` keeps the flag, a new size sets it.
    c.reset();
    assert!(!c.origin_clean());
    c.set_size(8, 8);
    assert!(c.origin_clean());
}

#[test]
fn draws_count_their_work_and_stop_at_the_budget() {
    // A 16 x 16 bilinear draw costs 3 units a pixel: 768. The third draw
    // finds 464 left, which not even nearest (512) fits: it is skipped,
    // as is the fourth.
    let memory = DocumentCanvasState::with_limits(1 << 30, 2_000);
    let src = source(&memory);
    let mut c = canvas(64, &memory);
    for i in 0..4 {
        draw(&mut c, &src, &[f64::from(i * 16), 0.0, 16.0, 16.0]);
    }
    memory.begin_task();
    for i in 0..2 {
        assert_ne!(d(&c, i * 16, 0, 1, 1), "00000000", "draw {i}");
    }
    assert_eq!(d(&c, 32, 0, 1, 1), "00000000");
    assert_eq!(d(&c, 48, 0, 1, 1), "00000000");
}

#[test]
fn a_draw_that_costs_more_than_the_budget_left_takes_a_cheaper_filter() {
    // A 16 x 16 `high` draw costs 12 units a pixel: 3,072. With 1,000 left
    // it falls to `low` (768), the same pixels as a `low` draw.
    let memory = DocumentCanvasState::with_limits(1 << 30, 1_000);
    let src = source(&memory);
    let mut high = canvas(16, &memory);
    high.state_mut().smoothing_quality = Quality::High;
    draw(&mut high, &src, &[0.0, 0.0, 16.0, 16.0]);
    let free = DocumentCanvasState::default();
    let src = source(&free);
    let mut low = canvas(16, &free);
    draw(&mut low, &src, &[0.0, 0.0, 16.0, 16.0]);
    assert_eq!(d(&high, 0, 0, 16, 16), d(&low, 0, 0, 16, 16));
    // With 600 left (nearest costs 512) it is nearest.
    let tight = DocumentCanvasState::with_limits(1 << 30, 600);
    let src = source(&tight);
    let mut near = canvas(16, &tight);
    near.state_mut().smoothing_quality = Quality::High;
    draw(&mut near, &src, &[0.0, 0.0, 16.0, 16.0]);
    let mut reference = canvas(16, &free);
    reference.state_mut().smoothing = false;
    let src = source(&free);
    draw(&mut reference, &src, &[0.0, 0.0, 16.0, 16.0]);
    assert_eq!(d(&near, 0, 0, 16, 16), d(&reference, 0, 0, 16, 16));
}

#[test]
fn a_one_pixel_source_scaled_to_a_huge_destination_is_bounded_by_the_bitmap() {
    let memory = DocumentCanvasState::default();
    let mut one = Canvas::new(1, 1, false, &memory);
    one.write_pixels(&[10, 20, 30, 255], (1, 1), (0, 0), (0, 0, 1, 1));
    let mut c = canvas(64, &memory);
    draw(&mut c, &one, &[-1e12, -1e12, 2e12, 2e12]);
    assert_eq!(d(&c, 0, 0, 2, 1), "0a141eff*2");
    assert_eq!(d(&c, 63, 63, 1, 1), "0a141eff");
    draw(&mut c, &one, &[0.0, 0.0, 1e300, 1e300]);
    draw(&mut c, &one, &[f64::MAX, f64::MAX, f64::MAX, f64::MAX]);
}
