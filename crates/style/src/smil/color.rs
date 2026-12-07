//! Colors for SMIL: the parse of a color value, and the interpolation and
//! sum of two colors (SVG Animations 2 §3.2.2 and SMIL 3.0 Animation
//! §3.2.2; <https://www.w3.org/TR/css-color-4/>).
//!
//! Measured in Chromium 148 (`tools/probes/smil.json` cases `type-color-*`,
//! `smil-3b.json` `color-*`):
//!
//! - the channels interpolate in sRGB, not premultiplied (`transparent` to
//!   `red` at half is `rgba(128, 0, 0, 0.5)`), from the 8-bit values of the
//!   parsed colors, and the result is rounded to 8 bits;
//! - `currentColor` is a color of its own: the value is a mix with the
//!   element's `color` (`color-mix()` here);
//! - a system color (`canvastext`), `none`, a paint server (`url()`) and
//!   `inherit` are no colors here: the animation has no effect.

use swb_css::{ComponentValue, Parser, parse_component_values};

use crate::parse::color::parse_color;
use crate::values::{Color, Rgba, named_color};

/// A color value of an animation: not [`Color`], which the cascade
/// computes, and not `SvgPaint`, the value of `fill` and `stroke`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AnimColor {
    /// Red, green, blue and alpha, each 0 to 255.
    Rgba([f64; 4]),
    /// The element's `color`.
    Current,
    /// A mix of the element's `color` (the share `current`, 0 to 1) and a
    /// color: the value between `currentColor` and a color.
    Mix { current: f64, other: [f64; 4] },
}

impl AnimColor {
    /// `text` as a color; `None` for anything that is not one (see the
    /// module documentation).
    pub(crate) fn parse(text: &str) -> Option<AnimColor> {
        let tokens: Vec<ComponentValue> = parse_component_values(text);
        let mut p = Parser::new(&tokens);
        // A lone identifier must be a named color, `transparent` or
        // `currentColor`; system colors and `inherit` are refused.
        if let Some(ComponentValue::Ident(name)) = p.peek()
            && !name.eq_ignore_ascii_case("currentcolor")
            && named_color(name).is_none()
        {
            return None;
        }
        let color = parse_color(&mut p).ok()?;
        p.expect_exhausted().ok()?;
        Some(match color {
            Color::CurrentColor => AnimColor::Current,
            Color::Rgba(c) => AnimColor::from_rgba(c),
            // A `color()` or `lab()` value or a mix: its painted color.
            other @ Color::Special(_) => AnimColor::from_rgba(other.resolve(Rgba::BLACK)),
        })
    }

    fn from_rgba(c: Rgba) -> AnimColor {
        AnimColor::Rgba([
            f64::from(c.r),
            f64::from(c.g),
            f64::from(c.b),
            f64::from(c.a),
        ])
    }

    /// The color between `self` and `other` at `t`.
    pub(crate) fn lerp(self, other: AnimColor, t: f64) -> AnimColor {
        match (self, other) {
            (AnimColor::Rgba(a), AnimColor::Rgba(b)) => {
                AnimColor::Rgba(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t))
            }
            (AnimColor::Current, AnimColor::Current) => AnimColor::Current,
            // The mix of `currentColor` and a color, resolved by the
            // cascade (a `color-mix()`).
            (AnimColor::Current, AnimColor::Rgba(c)) => AnimColor::Mix {
                current: 1.0 - t,
                other: c,
            },
            (AnimColor::Rgba(c), AnimColor::Current) => AnimColor::Mix {
                current: t,
                other: c,
            },
            (mix @ AnimColor::Mix { .. }, _) | (_, mix @ AnimColor::Mix { .. }) => mix,
        }
    }

    /// `self` plus `other`, each channel clamped to 255 (the sum of the
    /// animation sandwich); `None` if one is not a plain color.
    pub(crate) fn sum(self, other: AnimColor) -> Option<AnimColor> {
        match (self, other) {
            (AnimColor::Rgba(a), AnimColor::Rgba(b)) => {
                Some(AnimColor::Rgba(std::array::from_fn(|k| {
                    (a[k] + b[k]).clamp(0.0, 255.0)
                })))
            }
            _ => None,
        }
    }

    /// The color times `k` (for `accumulate`); `None` if it is not a plain
    /// color.
    pub(crate) fn scaled(self, k: f64) -> Option<AnimColor> {
        match self {
            AnimColor::Rgba(a) => Some(AnimColor::Rgba(a.map(|v| v * k))),
            _ => None,
        }
    }

    /// The text of the color for a declaration.
    pub(crate) fn text(self) -> String {
        match self {
            AnimColor::Current => "currentcolor".to_owned(),
            AnimColor::Rgba(c) => rgba_text(c),
            AnimColor::Mix { current, other } => {
                let share = (current.clamp(0.0, 1.0) * 1e4).round() / 1e2;
                format!(
                    "color-mix(in srgb, currentcolor {share}%, {})",
                    rgba_text(other)
                )
            }
        }
    }
}

/// `rgba(r, g, b, a)` of channels 0 to 255 (rounded to 8 bits).
fn rgba_text(c: [f64; 4]) -> String {
    let byte = |v: f64| {
        if v.is_finite() {
            v.clamp(0.0, 255.0).round()
        } else {
            0.0
        }
    };
    format!(
        "rgba({}, {}, {}, {})",
        byte(c[0]),
        byte(c[1]),
        byte(c[2]),
        byte(c[3]) / 255.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_mix() {
        let red = AnimColor::parse("red").unwrap();
        let blue = AnimColor::parse("#00f").unwrap();
        assert_eq!(red.lerp(blue, 0.5).text(), "rgba(128, 0, 128, 1)");
        let transparent = AnimColor::parse("transparent").unwrap();
        assert_eq!(
            transparent.lerp(red, 0.5).text(),
            "rgba(128, 0, 0, 0.5019607843137255)"
        );
        assert_eq!(AnimColor::parse("canvastext"), None);
        assert_eq!(AnimColor::parse("none"), None);
        assert_eq!(AnimColor::parse("url(#a) red"), None);
        assert_eq!(AnimColor::parse("red blue"), None);
        assert_eq!(AnimColor::parse("currentColor"), Some(AnimColor::Current));
        assert_eq!(
            AnimColor::Current.lerp(red, 0.25).text(),
            "color-mix(in srgb, currentcolor 75%, rgba(255, 0, 0, 1))"
        );
        assert_eq!(
            red.sum(red).map(AnimColor::text).as_deref(),
            Some("rgba(255, 0, 0, 1)")
        );
    }
}
