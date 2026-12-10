//! Conversion of a decoded AV1 picture (planar Y, U, V of 8 to 12 bits)
//! to 8-bit RGB, and of a monochrome picture to an 8-bit alpha plane.
//!
//! The matrices are the ones that the AV1 specification names by the
//! `matrix_coefficients` code of ITU-T H.273 (section 6.4.5 of the AV1
//! bitstream specification, <https://aomediacodec.github.io/av1-spec/>).
//! Only the matrix and the range apply: the primaries and the transfer
//! characteristics are not converted (the image is taken as sRGB).

use re_rav1d::dav1d::{Picture, PixelLayout, PlanarImageComponent};

use super::AvifError;

/// How the pixels of a plane are stored.
struct PlaneView<'a> {
    data: &'a [u8],
    stride: usize,
    /// True for 16-bit samples (bit depths above 8).
    wide: bool,
    width: usize,
    height: usize,
}

impl<'a> PlaneView<'a> {
    fn new(
        picture: &Picture,
        plane: &'a [u8],
        component: PlanarImageComponent,
        width: usize,
        height: usize,
    ) -> Self {
        PlaneView {
            data: plane,
            stride: picture.stride(component) as usize,
            wide: picture.bit_depth() > 8,
            width,
            height,
        }
    }

    /// The samples of row `y` (clamped to the plane), as integers, or
    /// zeros if the plane is shorter than its geometry says.
    fn row(&self, y: usize, out: &mut Vec<i32>) {
        out.clear();
        let y = y.min(self.height.saturating_sub(1));
        let bytes = if self.wide { 2 } else { 1 };
        let start = y * self.stride;
        let row = self
            .data
            .get(start..start + self.width * bytes)
            .unwrap_or_default();
        if self.wide {
            out.extend(
                row.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&b| i32::from(u16::from_ne_bytes(b))),
            );
        } else {
            out.extend(row.iter().map(|&b| i32::from(b)));
        }
        out.resize(self.width, 0);
    }
}

/// The color matrix of the conversion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Matrix {
    /// `matrix_coefficients` 0: the planes are G, B, R (4:4:4 only).
    Identity,
    /// `YCgCo` (code 8).
    YCgCo,
    /// Y, Cb, Cr with the weights of the red and the blue primaries.
    YCbCr { kr: f64, kb: f64 },
}

impl Matrix {
    /// The matrix for a `matrix_coefficients` code.
    pub(super) fn from_code(code: u16) -> Result<Matrix, AvifError> {
        Ok(match code {
            0 => Matrix::Identity,
            1 => Matrix::YCbCr {
                kr: 0.2126,
                kb: 0.0722,
            },
            4 => Matrix::YCbCr { kr: 0.30, kb: 0.11 },
            // 2 is "unspecified": BT.601 as the common default.
            2 | 5..=7 => Matrix::YCbCr {
                kr: 0.299,
                kb: 0.114,
            },
            8 => Matrix::YCgCo,
            9 | 10 => Matrix::YCbCr {
                kr: 0.2627,
                kb: 0.0593,
            },
            _ => return Err(AvifError::Unsupported("matrix coefficients")),
        })
    }
}

/// The fixed-point scale of the conversion: 16 fractional bits.
const ONE: i64 = 1 << 16;

fn fixed(x: f64) -> i64 {
    (x * ONE as f64).round() as i64
}

/// Offset and scale that map a sample to 0..255 (luma) or -127.5..127.5
/// (chroma), as Q16, for a bit depth and range.
struct Range {
    luma_offset: i64,
    luma_scale: i64,
    chroma_mid: i64,
    chroma_scale: i64,
}

impl Range {
    fn new(depth: u32, full: bool) -> Range {
        let one = i64::from(1u32 << (depth - 8));
        let max = (1i64 << depth) - 1;
        if full {
            Range {
                luma_offset: 0,
                luma_scale: 255 * ONE / max,
                chroma_mid: 1 << (depth - 1),
                chroma_scale: 255 * ONE / max,
            }
        } else {
            Range {
                luma_offset: 16 * one,
                luma_scale: 255 * ONE / (219 * one),
                chroma_mid: 128 * one,
                chroma_scale: 255 * ONE / (224 * one),
            }
        }
    }
}

/// The bit depth of a picture.
fn depth(picture: &Picture) -> u32 {
    picture
        .bits_per_component()
        .map_or(8, |b| u32::try_from(b.0).unwrap_or(8))
}

fn clamp_u8(q16: i64) -> u8 {
    ((q16 + ONE / 2) >> 16).clamp(0, 255) as u8
}

/// The largest bit depth whose 4:2:0 chroma Chromium upsamples with a
/// bilinear filter: its 8-bit and 10-bit pictures are smooth, its 12-bit
/// 4:2:0 pictures repeat the chroma samples; 4:2:2 is smooth at 12 bits
/// too (measured, ADR 0055 section 6).
const MAX_SMOOTH_DEPTH: u32 = 10;

/// The chroma sample for each pixel of row `y`: `sub` says whether the
/// plane is subsampled horizontally and vertically. With `smooth`
/// bilinear, with the chroma samples centered between the luma samples;
/// else each chroma sample repeats.
fn chroma_row(
    plane: &PlaneView<'_>,
    y: usize,
    width: usize,
    sub: (bool, bool),
    smooth: bool,
    scratch: &mut [Vec<i32>; 3],
    out: &mut Vec<i32>,
) {
    let [near, far, mixed] = scratch;
    if !smooth {
        plane.row(if sub.1 { y / 2 } else { y }, near);
        out.clear();
        out.extend((0..width).map(|x| {
            near.get(if sub.0 { x / 2 } else { x })
                .copied()
                .unwrap_or(0)
        }));
        return;
    }
    if sub.1 {
        let cy = y / 2;
        let other = if y.is_multiple_of(2) {
            cy.saturating_sub(1)
        } else {
            cy + 1
        };
        plane.row(cy, near);
        plane.row(other, far);
        mixed.clear();
        // Weights 3:1, in units of 1/4.
        mixed.extend(near.iter().zip(far.iter()).map(|(&a, &b)| 3 * a + b));
    } else {
        plane.row(y, near);
        mixed.clear();
        mixed.extend(near.iter().map(|&a| 4 * a));
    }
    out.clear();
    if sub.0 {
        let n = mixed.len();
        for x in 0..width {
            let cx = x / 2;
            let other = if x % 2 == 0 {
                cx.saturating_sub(1)
            } else {
                (cx + 1).min(n.saturating_sub(1))
            };
            let a = mixed.get(cx).copied().unwrap_or(0);
            // The last column of an odd width has no pair: it takes its
            // chroma sample alone (Chromium; measured, ADR 0055 section 6).
            let lone = x + 1 == width && x % 2 == 0;
            let b = if lone {
                a
            } else {
                mixed.get(other).copied().unwrap_or(0)
            };
            out.push((3 * a + b + 8) >> 4);
        }
    } else {
        out.extend(mixed.iter().take(width).map(|&a| (a + 2) >> 2));
    }
    out.resize(width, 0);
}

/// Converts a picture to 8-bit RGB (3 bytes per pixel).
pub(super) fn to_rgb(
    picture: &Picture,
    matrix: Matrix,
    full_range: bool,
) -> Result<Vec<u8>, AvifError> {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let layout = picture.pixel_layout();
    if matrix == Matrix::Identity && layout != PixelLayout::I444 {
        return Err(AvifError::Unsupported("identity matrix without 4:4:4"));
    }
    let y_plane = picture.plane(PlanarImageComponent::Y);
    let luma = PlaneView::new(picture, &y_plane, PlanarImageComponent::Y, width, height);
    let mut out = Vec::with_capacity(width * height * 3);
    if layout == PixelLayout::I400 {
        // Gray: only luma (the range applies).
        let range = Range::new(depth(picture), full_range);
        let mut row = Vec::new();
        for y in 0..height {
            luma.row(y, &mut row);
            for &v in &row {
                let g = clamp_u8((i64::from(v) - range.luma_offset) * range.luma_scale);
                out.extend_from_slice(&[g, g, g]);
            }
        }
        return Ok(out);
    }
    let (sub_x, sub_y) = match layout {
        PixelLayout::I420 => (true, true),
        PixelLayout::I422 => (true, false),
        _ => (false, false),
    };
    let (cw, ch) = (
        width.div_ceil(1 + usize::from(sub_x)),
        height.div_ceil(1 + usize::from(sub_y)),
    );
    let u_plane = picture.plane(PlanarImageComponent::U);
    let v_plane = picture.plane(PlanarImageComponent::V);
    let u = PlaneView::new(picture, &u_plane, PlanarImageComponent::U, cw, ch);
    let v = PlaneView::new(picture, &v_plane, PlanarImageComponent::V, cw, ch);
    let range = Range::new(depth(picture), full_range);
    let gains = Gains::new(matrix, full_range);
    let smooth = depth(picture) <= MAX_SMOOTH_DEPTH || layout != PixelLayout::I420;
    let (mut yr, mut ur, mut vr) = (Vec::new(), Vec::new(), Vec::new());
    let mut scratch = [Vec::new(), Vec::new(), Vec::new()];
    for row in 0..height {
        luma.row(row, &mut yr);
        chroma_row(
            &u,
            row,
            width,
            (sub_x, sub_y),
            smooth,
            &mut scratch,
            &mut ur,
        );
        chroma_row(
            &v,
            row,
            width,
            (sub_x, sub_y),
            smooth,
            &mut scratch,
            &mut vr,
        );
        for ((&y, &cb), &cr) in yr.iter().zip(&ur).zip(&vr) {
            let (y, cb, cr) = (i64::from(y), i64::from(cb), i64::from(cr));
            out.extend_from_slice(&pixel(matrix, &range, &gains, y, cb, cr));
        }
    }
    Ok(out)
}

/// One pixel from Y, Cb, Cr samples.
fn pixel(matrix: Matrix, range: &Range, gains: &Gains, y: i64, cb: i64, cr: i64) -> [u8; 3] {
    match matrix {
        Matrix::Identity => {
            // The planes are G (as Y), B (as Cb) and R (as Cr), all with
            // the luma range.
            let scale = |s: i64| clamp_u8((s - range.luma_offset) * range.luma_scale);
            [scale(cr), scale(y), scale(cb)]
        }
        Matrix::YCgCo => {
            let yy = (y - range.luma_offset) * range.luma_scale;
            let cg = (cb - range.chroma_mid) * range.chroma_scale;
            let co = (cr - range.chroma_mid) * range.chroma_scale;
            let t = yy - cg;
            [clamp_u8(t + co), clamp_u8(yy + cg), clamp_u8(t - co)]
        }
        Matrix::YCbCr { .. } => {
            let yy = (y - range.luma_offset) * range.luma_scale;
            let cb = (cb - range.chroma_mid) * range.chroma_scale;
            let cr = (cr - range.chroma_mid) * range.chroma_scale;
            let r = yy + cr * gains.r_cr / ONE;
            let b = yy + cb * gains.b_cb / ONE;
            let g = yy - (cr * gains.g_cr + cb * gains.g_cb) / ONE;
            [clamp_u8(r), clamp_u8(g), clamp_u8(b)]
        }
    }
}

/// The factors of the YCbCr to RGB conversion, as Q16, for samples that
/// [`Range`] has scaled.
struct Gains {
    r_cr: i64,
    g_cb: i64,
    g_cr: i64,
    b_cb: i64,
}

/// The largest gain of the blue channel in limited range: Chromium's
/// conversion keeps it at 2.0 (measured, ADR 0055 section 6). BT.709 and
/// BT.2020 need 2.11 and 2.14, so Chromium shows pure blue as (0, 0, 243)
/// and (0, 0, 239).
const MAX_BLUE_GAIN: f64 = 2.0;

impl Gains {
    fn new(matrix: Matrix, full_range: bool) -> Gains {
        let Matrix::YCbCr { kr, kb } = matrix else {
            return Gains {
                r_cr: 0,
                g_cb: 0,
                g_cr: 0,
                b_cb: 0,
            };
        };
        let kg = 1.0 - kr - kb;
        // The gain of the chroma samples after the range scaling.
        let scale = if full_range { 1.0 } else { 255.0 / 224.0 };
        let blue =
            (2.0 * (1.0 - kb) * scale).min(if full_range { f64::MAX } else { MAX_BLUE_GAIN })
                / scale;
        Gains {
            r_cr: fixed(2.0 * (1.0 - kr)),
            g_cb: fixed(2.0 * kb * (1.0 - kb) / kg),
            g_cr: fixed(2.0 * kr * (1.0 - kr) / kg),
            b_cb: fixed(blue),
        }
    }
}

/// Converts the luma plane of a picture to 8-bit alpha values.
pub(super) fn to_alpha(picture: &Picture, full_range: bool) -> Vec<u8> {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let y_plane = picture.plane(PlanarImageComponent::Y);
    let luma = PlaneView::new(picture, &y_plane, PlanarImageComponent::Y, width, height);
    let range = Range::new(depth(picture), full_range);
    let mut out = Vec::with_capacity(width * height);
    let mut row = Vec::new();
    for y in 0..height {
        luma.row(y, &mut row);
        out.extend(
            row.iter()
                .map(|&v| clamp_u8((i64::from(v) - range.luma_offset) * range.luma_scale)),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_codes() {
        assert!(matches!(Matrix::from_code(0), Ok(Matrix::Identity)));
        assert!(matches!(Matrix::from_code(6), Ok(Matrix::YCbCr { .. })));
        assert!(matches!(Matrix::from_code(8), Ok(Matrix::YCgCo)));
        assert!(Matrix::from_code(14).is_err());
        assert!(Matrix::from_code(300).is_err());
    }

    /// One pixel of `code`'s matrix at a depth and range.
    fn px(code: u16, depth: u32, full: bool, y: i64, cb: i64, cr: i64) -> [u8; 3] {
        let m = Matrix::from_code(code).unwrap();
        pixel(m, &Range::new(depth, full), &Gains::new(m, full), y, cb, cr)
    }

    #[test]
    fn limited_range_white_and_black() {
        assert_eq!(px(1, 8, false, 235, 128, 128), [255, 255, 255]);
        assert_eq!(px(1, 8, false, 16, 128, 128), [0, 0, 0]);
        assert_eq!(px(1, 10, false, 940, 512, 512), [255, 255, 255]);
    }

    #[test]
    fn full_range_primaries() {
        // Full-range BT.709 red is (54, 99, 255) in Y, Cb, Cr.
        let [r, g, b] = px(1, 8, true, 54, 99, 255);
        assert!(r >= 253 && g <= 2 && b <= 2, "{r} {g} {b}");
        assert_eq!(px(1, 12, true, 4095, 2048, 2048), [255, 255, 255]);
        // Full-range blue is exact: the gain of 1.86 is under the cap.
        let [r, g, b] = px(1, 8, true, 18, 255, 118);
        assert!(r <= 2 && g <= 2 && b >= 253, "{r} {g} {b}");
    }

    #[test]
    fn the_blue_gain_is_capped_in_limited_range() {
        // Pure blue in limited-range BT.709 is Y 32, Cb 240, Cr 118: the
        // exact result is (0, 0, 255), Chromium's (0, 0, 243).
        assert_eq!(px(1, 8, false, 32, 240, 118)[2], 243);
        // BT.601 needs a gain of 2.017: 253.
        assert_eq!(px(6, 8, false, 41, 240, 110)[2], 253);
    }

    #[test]
    fn the_identity_matrix_reorders_the_planes() {
        let m = Matrix::Identity;
        let pixel = pixel(m, &Range::new(8, true), &Gains::new(m, true), 10, 20, 30);
        assert_eq!(pixel, [30, 10, 20]);
    }

    #[test]
    fn out_of_range_samples_clamp() {
        assert_eq!(px(6, 8, false, 0, 128, 128), [0, 0, 0]);
        assert_eq!(px(6, 8, false, 255, 128, 128), [255, 255, 255]);
        assert_eq!(px(6, 8, false, 128, 255, 0)[0], 0);
    }
}
