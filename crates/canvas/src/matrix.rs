//! The current transformation matrix of a context (HTML "transformations",
//! <https://html.spec.whatwg.org/multipage/canvas.html#transformations>): a
//! 2D affine matrix in `f64`, as `DOMMatrix` keeps it.

#![allow(
    clippy::many_single_char_names,
    reason = "the names of the standard: a, b, c, d, e, f"
)]

/// The matrix `[a c e; b d f; 0 0 1]`: a point `(x, y)` maps to
/// `(a x + c y + e, b x + d y + f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    /// m11.
    pub a: f64,
    /// m12.
    pub b: f64,
    /// m21.
    pub c: f64,
    /// m22.
    pub d: f64,
    /// m41.
    pub e: f64,
    /// m42.
    pub f: f64,
}

impl Default for Matrix {
    fn default() -> Matrix {
        Matrix::IDENTITY
    }
}

impl Matrix {
    /// The identity.
    pub const IDENTITY: Matrix = Matrix {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// The matrix of six numbers in the order of `setTransform`.
    pub fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Matrix {
        Matrix { a, b, c, d, e, f }
    }

    /// The six numbers.
    pub fn values(&self) -> [f64; 6] {
        [self.a, self.b, self.c, self.d, self.e, self.f]
    }

    /// True if every number is finite.
    pub fn is_finite(&self) -> bool {
        self.values().iter().all(|v| v.is_finite())
    }

    /// `self * other`: `other` applies first (the order of `transform()`:
    /// the new matrix multiplies the current one on the right).
    #[must_use]
    pub fn then_before(&self, o: &Matrix) -> Matrix {
        Matrix {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    /// The point `(x, y)` mapped.
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// True if the matrix maps no area to an area (a number is not finite,
    /// or its determinant is 0 or not finite): a fill under it draws
    /// nothing.
    pub fn is_singular(&self) -> bool {
        if !self.is_finite() {
            return true;
        }
        let det = self.a * self.d - self.b * self.c;
        det == 0.0 || !det.is_finite()
    }

    /// The inverse, or `None` for a singular matrix (see
    /// [`Matrix::is_singular`]) or one whose inverse is not finite.
    #[must_use]
    pub fn inverse(&self) -> Option<Matrix> {
        if self.is_singular() {
            return None;
        }
        let det = self.a * self.d - self.b * self.c;
        let inverse = Matrix {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        };
        inverse.is_finite().then_some(inverse)
    }

    /// True if axis-aligned rectangles stay axis-aligned (no rotation other
    /// than by multiples of 90 degrees, no shear).
    pub fn keeps_axes(&self) -> bool {
        (self.b == 0.0 && self.c == 0.0) || (self.a == 0.0 && self.d == 0.0)
    }

    /// The rotation by `angle` radians, with exact values at multiples of a
    /// quarter turn as Chromium gives them (`rotate(Math.PI / 2)` is
    /// `[0, 1, -1, 0]` in `getTransform()`).
    pub fn rotation(angle: f64) -> Matrix {
        let (mut sin, mut cos) = angle.sin_cos();
        // `sin(PI)` is 1.2e-16 and `cos(PI / 2)` is 6e-17 in `f64`: snap the
        // values that are within rounding of 0 (Chromium's matrix has exact
        // zeros there).
        let tiny = 1e-15;
        if sin.abs() < tiny {
            sin = 0.0;
        }
        if cos.abs() < tiny {
            cos = 0.0;
        }
        Matrix {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_compose_in_the_order_of_the_calls() {
        let m = Matrix::IDENTITY
            .then_before(&Matrix::new(1.0, 0.0, 0.0, 1.0, 3.0, 4.0))
            .then_before(&Matrix::rotation(std::f64::consts::FRAC_PI_2))
            .then_before(&Matrix::new(2.0, 0.0, 0.0, 3.0, 0.0, 0.0));
        assert_eq!(m.values(), [0.0, 2.0, -3.0, 0.0, 3.0, 4.0]);
        assert!(m.keeps_axes());
        assert!(!Matrix::rotation(0.5).keeps_axes());
        assert!(Matrix::new(1.0, 1.0, 1.0, 1.0, 0.0, 0.0).is_singular());
    }
}
