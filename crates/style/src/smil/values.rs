//! The animation function of an animation element: the values of
//! `from`, `to`, `by` and `values` over the simple duration, with
//! `keyTimes` and `calcMode` (SVG Animations 2 §3.2,
//! <https://svgwg.org/specs/animations/#ValueAttributes>; SMIL 3.0
//! Animation §3.2.2, "Animation function values",
//! <https://www.w3.org/TR/SMIL3/smil-animation.html#animationNS-FromToBy>).
//!
//! A value is a number with an optional unit ([`Num`]), a string (shown as
//! it is, one after the other), or for `animateTransform` the numbers of
//! one transform function. The result at a progress is the text of an
//! attribute value: the caller parses it as the attribute or property
//! would be parsed (ADR 0049 section 4).

use swb_dom::is_html_whitespace;

use super::clock::plain_number;

/// The most entries of a `values` or `keyTimes` list; a longer list
/// makes the animation have no effect.
pub(crate) const MAX_VALUES: usize = 100_000;

/// A number with its unit as written (`""` for none; `%` and the CSS
/// length units, lower case).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Num {
    pub(crate) value: f64,
    pub(crate) unit: Box<str>,
}

impl Num {
    /// `text` as a number and a unit (`20`, `20px`, `-1.5em`, `50%`).
    pub(crate) fn parse(text: &str) -> Option<Num> {
        let text = text.trim_matches(is_html_whitespace);
        let (number, unit) = text.split_at(number_length(text));
        let value = plain_number(number)?;
        let unit = unit.to_ascii_lowercase();
        let known = matches!(
            unit.as_str(),
            "" | "px" | "%" | "em" | "ex" | "rem" | "in" | "cm" | "mm" | "pt" | "pc" | "q"
        );
        known.then(|| Num {
            value,
            unit: unit.into_boxed_str(),
        })
    }

    /// The value in px for a unit that has a fixed size (none counts as
    /// px), else `None`.
    fn absolute_px(&self) -> Option<f64> {
        let scale = match &*self.unit {
            "" | "px" => 1.0,
            "in" => 96.0,
            "cm" => 96.0 / 2.54,
            "mm" => 96.0 / 25.4,
            "q" => 96.0 / 101.6,
            "pt" => 96.0 / 72.0,
            "pc" => 16.0,
            _ => return None,
        };
        Some(self.value * scale)
    }

    /// The text of the number.
    fn text(&self) -> String {
        format!("{}{}", number_text(self.value), self.unit)
    }
}

/// The length of the number at the start of `text`: a sign, digits and
/// dots, and an exponent (`e` with an optional sign and digits; an `e`
/// without digits, as in `em`, starts the unit).
fn number_length(text: &str) -> usize {
    let b = text.as_bytes();
    let at = |i: usize| b.get(i).copied();
    let mut i = usize::from(matches!(at(0), Some(b'+' | b'-')));
    while at(i).is_some_and(|c| c.is_ascii_digit() || c == b'.') {
        i += 1;
    }
    if matches!(at(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(at(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if at(j).is_some_and(|c| c.is_ascii_digit()) {
            while at(j).is_some_and(|c| c.is_ascii_digit()) {
                j += 1;
            }
            i = j;
        }
    }
    i
}

/// The shortest text of a finite number (`0` for one that is not finite).
fn number_text(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "0".to_owned()
    }
}

/// How the values follow each other (`calcMode`). `paced` and `spline`
/// are linear in swb (ADR 0049 section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalcMode {
    Linear,
    Discrete,
}

/// The `type` of an `animateTransform` (SVG Animations 2 §3.6.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransformType {
    Translate,
    Scale,
    Rotate,
    SkewX,
    SkewY,
}

impl TransformType {
    /// The `type` attribute: `translate` when missing; `None` for an
    /// unknown type and for `matrix` (measured: `transform-type-bogus`,
    /// `-matrix`).
    pub(crate) fn parse(attr: Option<&str>) -> Option<TransformType> {
        Some(match attr.map(|a| a.trim_matches(is_html_whitespace)) {
            None | Some("translate") => TransformType::Translate,
            Some("scale") => TransformType::Scale,
            Some("rotate") => TransformType::Rotate,
            Some("skewX") => TransformType::SkewX,
            Some("skewY") => TransformType::SkewY,
            Some(_) => return None,
        })
    }

    /// The numbers of one value of this type, normalized to three: a
    /// `rotate` has one or three (angle, centre), `translate` and `scale`
    /// one or two (a missing `ty` is 0, a missing `sy` is `sx`), a skew
    /// one. `None` for another count (measured: `transform-rotate-two-numbers`,
    /// `-too-many-numbers`).
    fn components(self, text: &str) -> Option<[f64; 3]> {
        let numbers: Vec<f64> = text
            .split(|c: char| c == ',' || is_html_whitespace(c))
            .filter(|s| !s.is_empty())
            .map(plain_number)
            .collect::<Option<_>>()?;
        Some(match (self, numbers.as_slice()) {
            (
                TransformType::Rotate
                | TransformType::Translate
                | TransformType::SkewX
                | TransformType::SkewY,
                [first],
            ) => [*first, 0.0, 0.0],
            (TransformType::Rotate, [angle, cx, cy]) => [*angle, *cx, *cy],
            (TransformType::Translate | TransformType::Scale, [x, y]) => [*x, *y, 0.0],
            (TransformType::Scale, [both]) => [*both, *both, 0.0],
            _ => return None,
        })
    }

    /// The matrix `[a, b, c, d, e, f]` of the function with components
    /// `v` (SVG 2 §8.5, "The `transform` attribute"; `rotate(a cx cy)` is
    /// a rotation about the centre).
    fn matrix(self, v: [f64; 3]) -> [f64; 6] {
        match self {
            TransformType::Translate => [1.0, 0.0, 0.0, 1.0, v[0], v[1]],
            TransformType::Scale => [v[0], 0.0, 0.0, v[1], 0.0, 0.0],
            TransformType::Rotate => {
                let (sin, cos) = v[0].to_radians().sin_cos();
                let (cx, cy) = (v[1], v[2]);
                [
                    cos,
                    sin,
                    -sin,
                    cos,
                    cx - cos * cx + sin * cy,
                    cy - sin * cx - cos * cy,
                ]
            }
            TransformType::SkewX => [1.0, 0.0, v[0].to_radians().tan(), 1.0, 0.0, 0.0],
            TransformType::SkewY => [1.0, v[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
        }
    }
}

/// The values of an animation over its simple duration.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Values {
    /// Numbers, interpolated.
    Numbers(Vec<Num>),
    /// Strings, one after the other.
    Strings(Vec<String>),
    /// The components of one transform function, interpolated one by one
    /// (measured: a rotation about a moving centre interpolates the angle
    /// and the centre, `transform-rotate-different-centers`).
    Transforms(TransformType, Vec<[f64; 3]>),
}

/// An animation function: the values, the times of the values and the
/// mode.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Function {
    values: Values,
    key_times: Option<Vec<f64>>,
    mode: CalcMode,
}

/// The value attributes of an animation element, as read.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ValueAttributes<'a> {
    pub(crate) from: Option<&'a str>,
    pub(crate) to: Option<&'a str>,
    pub(crate) by: Option<&'a str>,
    pub(crate) values: Option<&'a str>,
    pub(crate) key_times: Option<&'a str>,
    pub(crate) calc_mode: Option<&'a str>,
}

/// The items of a `;` list (white space around each trimmed; a last
/// empty item, from a trailing `;`, dropped).
fn list(text: &str) -> Vec<&str> {
    let mut items: Vec<&str> = text
        .split(';')
        .map(|s| s.trim_matches(is_html_whitespace))
        .collect();
    if items.last().is_some_and(|s| s.is_empty()) {
        items.pop();
    }
    items
}

/// What the function animates and how its values parse.
#[derive(Clone, Copy)]
pub(crate) enum ValueKind<'v> {
    /// A `set`: one value, kept as text.
    Set,
    /// An `animate`: numbers where all values are numbers, else strings;
    /// `valid` tells if a text is a valid value of the attribute.
    Animate {
        valid: &'v dyn Fn(&str) -> bool,
        /// The value under the animation, for `to` and `by` animations.
        underlying: Option<&'v str>,
    },
    /// An `animateTransform` of this type.
    Transform(TransformType),
}

impl Function {
    /// The function of the attributes `a` (SMIL 3.0 §3.2.2: `values`
    /// first, then `from`-`to`, `from`-`by`, `by`, `to`). `None` if the
    /// animation has no effect: no usable values, an invalid value, or
    /// invalid `keyTimes`.
    pub(crate) fn new(a: &ValueAttributes<'_>, kind: ValueKind<'_>) -> Option<Function> {
        let mode = match a.calc_mode.map(|m| m.trim_matches(is_html_whitespace)) {
            Some("discrete") => CalcMode::Discrete,
            _ => CalcMode::Linear,
        };
        let (texts, additive_by) = match kind {
            ValueKind::Set => (vec![a.to?.to_owned()], false),
            _ => value_texts(a, kind)?,
        };
        if texts.is_empty() || texts.len() > MAX_VALUES {
            return None;
        }
        let values = match kind {
            ValueKind::Set => Values::Strings(texts),
            ValueKind::Transform(t) => {
                let parsed: Vec<[f64; 3]> = texts
                    .iter()
                    .map(|v| t.components(v))
                    .collect::<Option<_>>()?;
                Values::Transforms(t, accumulate_by(parsed, additive_by))
            }
            ValueKind::Animate { valid, .. } => {
                if !texts.iter().all(|v| valid(v)) {
                    return None;
                }
                match texts
                    .iter()
                    .map(|v| Num::parse(v))
                    .collect::<Option<Vec<Num>>>()
                {
                    Some(nums) => Values::Numbers(nums),
                    None => Values::Strings(texts),
                }
            }
        };
        let count = values.len();
        let key_times = match a.key_times {
            Some(text) if !matches!(kind, ValueKind::Set) && a.values.is_some() => {
                Some(key_times(text, count, mode)?)
            }
            _ => None,
        };
        // A `set` never interpolates (SVG Animations 2 §3.6.5).
        let mode = if matches!(kind, ValueKind::Set) {
            CalcMode::Discrete
        } else {
            mode
        };
        Some(Function {
            values,
            key_times,
            mode,
        })
    }

    /// The value at the progress `progress` (0 to 1) as attribute text.
    pub(crate) fn value_at(&self, progress: f64) -> String {
        let count = self.values.len();
        let (index, local) = self.locate(progress, count);
        let next = (index + 1).min(count.saturating_sub(1));
        match &self.values {
            Values::Strings(list) => list.get(index).cloned().unwrap_or_default(),
            Values::Numbers(list) => match (list.get(index), list.get(next)) {
                (Some(from), Some(to)) => interpolate(from, to, local),
                _ => String::new(),
            },
            Values::Transforms(kind, list) => match (list.get(index), list.get(next)) {
                (Some(from), Some(to)) => {
                    let at: [f64; 3] = std::array::from_fn(|k| from[k] + (to[k] - from[k]) * local);
                    let m = kind.matrix(at);
                    format!(
                        "matrix({} {} {} {} {} {})",
                        m[0], m[1], m[2], m[3], m[4], m[5]
                    )
                }
                _ => String::new(),
            },
        }
    }

    /// The value index and the place between it and the next one at the
    /// progress `p`, for `n` values.
    fn locate(&self, p: f64, n: usize) -> (usize, f64) {
        if n <= 1 {
            return (0, 0.0);
        }
        let p = p.clamp(0.0, 1.0);
        match (self.mode, &self.key_times) {
            (CalcMode::Discrete, Some(times)) => {
                (times.partition_point(|&t| t <= p).saturating_sub(1), 0.0)
            }
            (CalcMode::Discrete, None) => (index_of(p * n as f64, n - 1), 0.0),
            (CalcMode::Linear, Some(times)) => {
                let i = times
                    .partition_point(|&t| t <= p)
                    .saturating_sub(1)
                    .min(n - 2);
                let (start, end) = (times[i], times[i + 1]);
                let local = if end > start {
                    (p - start) / (end - start)
                } else {
                    0.0
                };
                (i, local.clamp(0.0, 1.0))
            }
            (CalcMode::Linear, None) => {
                let s = p * (n - 1) as f64;
                let i = index_of(s, n - 2);
                (i, (s - i as f64).clamp(0.0, 1.0))
            }
        }
    }
}

/// `floor(s)` as an index, at most `max`.
fn index_of(s: f64, max: usize) -> usize {
    // `as` saturates; `s` is at least 0.
    (s.floor() as usize).min(max)
}

impl Values {
    fn len(&self) -> usize {
        match self {
            Values::Numbers(v) => v.len(),
            Values::Strings(v) => v.len(),
            Values::Transforms(_, v) => v.len(),
        }
    }
}

/// The texts of the values of a non-`set` animation (SMIL 3.0 §3.2.2),
/// and true for a `by` animation of a transform (its `by` adds to the
/// start).
fn value_texts(a: &ValueAttributes<'_>, kind: ValueKind<'_>) -> Option<(Vec<String>, bool)> {
    if let Some(values) = a.values {
        let items = list(values);
        if !items.is_empty() {
            return Some((items.into_iter().map(str::to_owned).collect(), false));
        }
    }
    let zero = match kind {
        ValueKind::Transform(TransformType::Scale) => "1",
        _ => "0",
    };
    let underlying = match kind {
        ValueKind::Animate { underlying, .. } => underlying.unwrap_or(zero),
        _ => zero,
    };
    Some(match (a.from, a.to, a.by) {
        (Some(from), Some(to), _) => (vec![from.to_owned(), to.to_owned()], false),
        (from, None, Some(by)) => {
            let start = from.unwrap_or(underlying);
            match kind {
                ValueKind::Transform(_) => (vec![start.to_owned(), by.to_owned()], true),
                _ => (vec![start.to_owned(), add(start, by)?], false),
            }
        }
        (None, Some(to), None) => (vec![underlying.to_owned(), to.to_owned()], false),
        _ => return None,
    })
}

/// `start` plus `by` as text, for two numbers (`None` otherwise).
fn add(start: &str, by: &str) -> Option<String> {
    let (a, b) = (Num::parse(start)?, Num::parse(by)?);
    if a.unit == b.unit || (a.unit.is_empty() && &*b.unit == "px") {
        return Some(
            Num {
                value: a.value + b.value,
                unit: b.unit,
            }
            .text(),
        );
    }
    match (a.absolute_px(), b.absolute_px()) {
        (Some(x), Some(y)) => Some(format!("{}px", number_text(x + y))),
        _ => None,
    }
}

/// For a `by` animation of a transform, the end is the start plus `by`.
fn accumulate_by(mut values: Vec<[f64; 3]>, additive_by: bool) -> Vec<[f64; 3]> {
    if additive_by && let [start, end] = values.as_mut_slice() {
        for k in 0..3 {
            end[k] += start[k];
        }
    }
    values
}

/// The value between `a` and `b` at `t`: in the unit of both when they
/// agree (a number without a unit counts as px next to px), in px when
/// both units have a fixed size, else a `calc()` of the two.
fn interpolate(a: &Num, b: &Num, t: f64) -> String {
    let lerp = |x: f64, y: f64| x + (y - x) * t;
    if a.unit == b.unit {
        return Num {
            value: lerp(a.value, b.value),
            unit: a.unit.clone(),
        }
        .text();
    }
    if let (Some(x), Some(y)) = (a.absolute_px(), b.absolute_px()) {
        return format!("{}px", number_text(lerp(x, y)));
    }
    let unit = |n: &Num| -> String {
        if n.unit.is_empty() {
            format!("{}px", number_text(n.value))
        } else {
            n.text()
        }
    };
    format!(
        "calc({} * {} + {} * {})",
        unit(a),
        number_text(1.0 - t),
        unit(b),
        number_text(t)
    )
}

/// `keyTimes` for `count` values: as many times, the first 0, not
/// decreasing, all in 0 to 1, and for `linear` the last 1 (measured:
/// `animate-keytimes-*`). `None` if invalid (the animation has no effect).
fn key_times(text: &str, count: usize, mode: CalcMode) -> Option<Vec<f64>> {
    let times: Vec<f64> = list(text)
        .into_iter()
        .map(plain_number)
        .collect::<Option<_>>()?;
    let valid = times.len() == count
        && times.first() == Some(&0.0)
        && times.windows(2).all(|w| w[0] <= w[1])
        && times.iter().all(|t| (0.0..=1.0).contains(t))
        && (mode == CalcMode::Discrete || times.last() == Some(&1.0));
    valid.then_some(times)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn any(_: &str) -> bool {
        true
    }

    fn animate(attrs: ValueAttributes<'_>) -> Option<Function> {
        Function::new(
            &attrs,
            ValueKind::Animate {
                valid: &any,
                underlying: Some("20"),
            },
        )
    }

    #[test]
    fn numbers_and_units() {
        assert_eq!(
            Num::parse(" 20px "),
            Some(Num {
                value: 20.0,
                unit: "px".into()
            })
        );
        assert_eq!(Num::parse("-1.5e2").map(|n| n.value), Some(-150.0));
        assert_eq!(Num::parse("1e"), None);
        assert_eq!(Num::parse("50%").map(|n| n.unit), Some("%".into()));
        assert_eq!(Num::parse("10 px"), None);
        assert_eq!(Num::parse("red"), None);
        assert_eq!(Num::parse("NaN"), None);
    }

    #[test]
    fn from_to_and_values() {
        let f = animate(ValueAttributes {
            from: Some("691.15"),
            to: Some("0"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.0), "691.15");
        assert_eq!(f.value_at(1.0), "0");
        let f = animate(ValueAttributes {
            values: Some(" 20 ; 120 ; 40; "),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.5), "120");
        assert_eq!(f.value_at(0.9), "56");
        let f = animate(ValueAttributes {
            from: Some("20px"),
            to: Some("120"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.5), "70px");
        let f = animate(ValueAttributes {
            from: Some("20"),
            to: Some("10mm"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert!(f.value_at(0.5).starts_with("28.897"));
        let f = animate(ValueAttributes {
            from: Some("1em"),
            to: Some("10px"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.25), "calc(1em * 0.75 + 10px * 0.25)");
    }

    #[test]
    fn to_and_by_animations() {
        let by = animate(ValueAttributes {
            by: Some("100"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(by.value_at(0.5), "70");
        let to = animate(ValueAttributes {
            to: Some("120"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(to.value_at(0.5), "70");
        let both = animate(ValueAttributes {
            from: Some("20"),
            to: Some("120"),
            by: Some("500"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(both.value_at(1.0), "120");
        assert!(animate(ValueAttributes::default()).is_none());
    }

    #[test]
    fn key_times_and_discrete() {
        let f = animate(ValueAttributes {
            values: Some("20;120;40"),
            key_times: Some("0;0.2;1"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.1), "70");
        assert_eq!(f.value_at(0.5), "90");
        for bad in ["0;1", "0.1;0.5;1", "0;0.5;0.9", "0;0.8;0.5"] {
            assert!(
                animate(ValueAttributes {
                    values: Some("20;120;40"),
                    key_times: Some(bad),
                    ..ValueAttributes::default()
                })
                .is_none()
            );
        }
        let f = animate(ValueAttributes {
            values: Some("20;120;40"),
            calc_mode: Some("discrete"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.32), "20");
        assert_eq!(f.value_at(0.34), "120");
        assert_eq!(f.value_at(1.0), "40");
        let f = animate(ValueAttributes {
            from: Some("20"),
            to: Some("120"),
            calc_mode: Some("discrete"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.49), "20");
        assert_eq!(f.value_at(0.5), "120");
    }

    #[test]
    fn invalid_values_have_no_effect() {
        let numbers_only = |v: &str| Num::parse(v).is_some();
        let f = Function::new(
            &ValueAttributes {
                from: Some("20"),
                to: Some("abc"),
                ..ValueAttributes::default()
            },
            ValueKind::Animate {
                valid: &numbers_only,
                underlying: None,
            },
        );
        assert!(f.is_none());
    }

    #[test]
    fn transforms() {
        let rotate = |from: &str, to: &str| {
            Function::new(
                &ValueAttributes {
                    from: Some(from),
                    to: Some(to),
                    ..ValueAttributes::default()
                },
                ValueKind::Transform(TransformType::Rotate),
            )
        };
        let f = rotate("0 50 50", "90 50 50").unwrap();
        assert_eq!(f.value_at(0.0), "matrix(1 0 -0 1 0 0)");
        let f = rotate("0,50,50", "90,50,50").unwrap();
        let mid = f.value_at(0.5);
        assert!(
            mid.starts_with("matrix(0.7071067811865476 0.7071067811865475"),
            "{mid}"
        );
        assert!(rotate("0 50", "90 50").is_none());
        assert!(rotate("0 50 50 7", "90 50 50 7").is_none());
        assert!(rotate("abc", "90").is_none());
        // The angle goes past 360 without a wrap.
        let f = rotate("180 250 250", "540 250 250").unwrap();
        let end = f.value_at(1.0);
        assert!(end.starts_with("matrix(-1 "), "{end}");
        let scale = Function::new(
            &ValueAttributes {
                from: Some("1"),
                to: Some("3 0.5"),
                ..ValueAttributes::default()
            },
            ValueKind::Transform(TransformType::Scale),
        )
        .unwrap();
        assert_eq!(scale.value_at(0.5), "matrix(2 0 0 0.75 0 0)");
        let by = Function::new(
            &ValueAttributes {
                by: Some("40 10"),
                ..ValueAttributes::default()
            },
            ValueKind::Transform(TransformType::Translate),
        )
        .unwrap();
        assert_eq!(by.value_at(0.5), "matrix(1 0 0 1 20 5)");
        assert_eq!(TransformType::parse(Some("matrix")), None);
        assert_eq!(TransformType::parse(None), Some(TransformType::Translate));
    }

    #[test]
    fn hostile_values() {
        let f = Function::new(
            &ValueAttributes {
                from: Some("0"),
                to: Some("1e300"),
                ..ValueAttributes::default()
            },
            ValueKind::Transform(TransformType::Rotate),
        )
        .unwrap();
        assert!(f.value_at(0.5).starts_with("matrix("));
        let f = animate(ValueAttributes {
            from: Some("0"),
            to: Some("1e308"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert!(!f.value_at(0.7).contains("inf"));
        let long = vec!["1"; MAX_VALUES + 1].join(";");
        assert!(
            animate(ValueAttributes {
                values: Some(&long),
                ..ValueAttributes::default()
            })
            .is_none()
        );
    }
}
