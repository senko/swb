//! The transformative properties of an AVIF item that Chromium applies:
//! rotation (`irot`) and mirroring (`imir`). Chromium applies the rotation
//! first and the mirror second, whatever the order of the properties, and
//! it ignores the clean aperture (`clap`; measured, ADR 0055 section 6).

use super::Rgba;
use super::container::Property;

/// The transformations of an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Transform {
    /// Quarter turns anticlockwise, 0 to 3.
    rotate: u8,
    /// Mirroring after the rotation: 0 reverses the rows, 1 the columns.
    mirror: Option<u8>,
}

impl Transform {
    /// The transformations among the properties of an item. A second
    /// `irot` or `imir` is ignored.
    pub(super) fn from_properties<'a>(properties: impl Iterator<Item = &'a Property>) -> Transform {
        let mut transform = Transform::default();
        let mut rotated = false;
        for property in properties {
            match property {
                Property::Irot(a) if !rotated => {
                    transform.rotate = *a;
                    rotated = true;
                }
                Property::Imir(a) if transform.mirror.is_none() => transform.mirror = Some(*a),
                _ => {}
            }
        }
        transform
    }

    /// The size after the transformations.
    pub(super) fn output_size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.rotate % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Applies the transformations to an image.
    pub(super) fn apply(self, image: Rgba) -> Rgba {
        let image = rotate(image, self.rotate);
        match self.mirror {
            Some(axis) => mirror(image, axis),
            None => image,
        }
    }
}

/// Mirrors an image: for `axis` 0 the rows reverse (top and bottom swap),
/// for 1 the columns reverse (left and right swap). This is Chromium's
/// reading of `imir` (measured, ADR 0055 section 6).
fn mirror(mut image: Rgba, axis: u8) -> Rgba {
    let stride = image.width as usize * 4;
    if stride == 0 {
        return image;
    }
    if axis != 0 {
        for row in image.data.chunks_exact_mut(stride) {
            let n = row.len() / 4;
            for x in 0..n / 2 {
                for c in 0..4 {
                    row.swap(x * 4 + c, (n - 1 - x) * 4 + c);
                }
            }
        }
    } else {
        let rows = image.data.len() / stride;
        for y in 0..rows / 2 {
            let (top, bottom) = image.data.split_at_mut((rows - 1 - y) * stride);
            if let Some(row) = top.get_mut(y * stride..(y + 1) * stride)
                && let Some(other) = bottom.get_mut(..stride)
            {
                row.swap_with_slice(other);
            }
        }
    }
    image
}

/// Rotates anticlockwise by `quarters` quarter turns.
fn rotate(image: Rgba, quarters: u8) -> Rgba {
    if quarters.is_multiple_of(4) {
        return image;
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let (nw, nh) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
    let mut data = vec![0u8; image.data.len()];
    for y in 0..h {
        for x in 0..w {
            // Where the pixel (x, y) goes.
            let (nx, ny) = match quarters % 4 {
                1 => (y, w - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (h - 1 - y, x),
            };
            let (from, to) = ((y * w + x) * 4, (ny * nw + nx) * 4);
            if let (Some(src), Some(dst)) =
                (image.data.get(from..from + 4), data.get_mut(to..to + 4))
            {
                dst.copy_from_slice(src);
            }
        }
    }
    Rgba {
        width: nw as u32,
        height: nh as u32,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image whose pixel (x, y) has the red value `y * w + x`.
    fn numbered(w: u32, h: u32) -> Rgba {
        let data = (0..w * h).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        Rgba {
            width: w,
            height: h,
            data,
        }
    }

    fn reds(image: &Rgba) -> Vec<u8> {
        image.data.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }

    #[test]
    fn rotates_anticlockwise() {
        // 0 1 2
        // 3 4 5
        let image = rotate(numbered(3, 2), 1);
        assert_eq!((image.width, image.height), (2, 3));
        // The top right corner goes to the top left.
        assert_eq!(reds(&image), [2, 5, 1, 4, 0, 3]);
        let image = rotate(numbered(3, 2), 2);
        assert_eq!(reds(&image), [5, 4, 3, 2, 1, 0]);
        let image = rotate(numbered(3, 2), 3);
        assert_eq!(reds(&image), [3, 0, 4, 1, 5, 2]);
        assert_eq!(reds(&rotate(numbered(3, 2), 0)), reds(&numbered(3, 2)));
    }

    #[test]
    fn mirrors() {
        assert_eq!(reds(&mirror(numbered(3, 2), 0)), [3, 4, 5, 0, 1, 2]);
        assert_eq!(reds(&mirror(numbered(3, 2), 1)), [2, 1, 0, 5, 4, 3]);
        assert_eq!(reds(&mirror(numbered(1, 1), 0)), [0]);
        assert_eq!(
            reds(&mirror(numbered(3, 3), 0)),
            [6, 7, 8, 3, 4, 5, 0, 1, 2]
        );
    }

    #[test]
    fn rotation_comes_before_the_mirror_whatever_the_order() {
        let props = [Property::Imir(1), Property::Irot(1)];
        let transform = Transform::from_properties(props.iter());
        assert_eq!(transform.output_size((3, 2)), (2, 3));
        let image = transform.apply(numbered(3, 2));
        // Rotated: 2 5 / 1 4 / 0 3, then the columns reverse.
        assert_eq!(reds(&image), [5, 2, 4, 1, 3, 0]);
    }

    #[test]
    fn a_second_irot_or_imir_is_ignored() {
        let props = [
            Property::Irot(1),
            Property::Irot(2),
            Property::Imir(0),
            Property::Imir(1),
        ];
        let transform = Transform::from_properties(props.iter());
        assert_eq!(
            transform,
            Transform {
                rotate: 1,
                mirror: Some(0)
            }
        );
    }

    #[test]
    fn no_transformation_keeps_the_image() {
        let transform = Transform::from_properties([Property::Other].iter());
        assert_eq!(transform.output_size((3, 2)), (3, 2));
        assert_eq!(reds(&transform.apply(numbered(3, 2))), [0, 1, 2, 3, 4, 5]);
    }
}
