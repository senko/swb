//! The animation function of an animation element: the values of
//! `from`, `to`, `by` and `values` over the simple duration, with
//! `keyTimes`, `calcMode`, `additive` and `accumulate` (SVG Animations 2
//! §3.2, <https://svgwg.org/specs/animations/#ValueAttributes>; SMIL 3.0
//! Animation §3.2.2, "Animation function values",
//! <https://www.w3.org/TR/SMIL3/smil-animation.html#animationNS-FromToBy>).
//!
//! A value is a [`Sampled`]: a number with an optional unit ([`Num`]), a
//! color, a list of numbers (`stroke-dasharray`, `points`), path data, the
//! numbers of one transform function, or a string (shown as it is, one
//! after the other). The result at a progress is the text of an attribute
//! value: the caller parses it as the attribute or property would be
//! parsed (ADR 0049 section 4). The sum of the animation sandwich
//! ([`Sampled::sum`]) works on the typed values.

use swb_dom::is_html_whitespace;

use super::clock::plain_number;
use super::color::AnimColor;
use super::path::{self, Path};
use crate::animation::interpolate::transform::{IDENTITY, multiply};

/// The most entries of a `values` or `keyTimes` list; a longer list
/// makes the animation have no effect.
pub(crate) const MAX_VALUES: usize = 100_000;

/// The most numbers in all values of a function (`values` with long lists
/// or paths); more makes the animation have no effect.
const MAX_NUMBERS: usize = 1_000_000;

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

    /// The number with the value `value` and the unit of `self`.
    fn with_value(&self, value: f64) -> Num {
        Num {
            value,
            unit: self.unit.clone(),
        }
    }

    /// The (px, percent) parts of the length, if it is a fixed length or
    /// a percentage.
    fn parts(&self) -> Option<(f64, f64)> {
        match self.absolute_px() {
            Some(px) => Some((px, 0.0)),
            None => (&*self.unit == "%").then_some((0.0, self.value)),
        }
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
pub(super) fn number_text(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "0".to_owned()
    }
}

/// The text of a length that is a fixed part and a percentage:
/// `calc(Apx + B%)` (ADR 0049 section 4). [`parse_mixed`] reads it.
pub fn mixed_text(px: f64, pct: f64) -> String {
    format!("calc({}px + {}%)", number_text(px), number_text(pct))
}

/// The `(px, percent)` parts of the text that [`mixed_text`] writes; `None`
/// for any other text or a part that is not finite.
pub fn parse_mixed(text: &str) -> Option<(f64, f64)> {
    let inner = text.trim().strip_prefix("calc(")?.strip_suffix(')')?;
    let (px, pct) = inner.split_once(" + ")?;
    let px: f64 = px.strip_suffix("px")?.parse().ok()?;
    let pct: f64 = pct.strip_suffix('%')?.parse().ok()?;
    (px.is_finite() && pct.is_finite()).then_some((px, pct))
}

/// The numbers of a list of lengths (`stroke-dasharray`, `points`): commas
/// or white space between them. `None` if it is empty, has an entry that is
/// not a number, or is too long.
fn number_list(text: &str) -> Option<Vec<Num>> {
    let list: Vec<Num> = text
        .split(|c: char| c == ',' || is_html_whitespace(c))
        .filter(|s| !s.is_empty())
        .take(MAX_NUMBERS)
        .map(Num::parse)
        .collect::<Option<_>>()?;
    (!list.is_empty() && list.len() < MAX_NUMBERS).then_some(list)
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

/// One value of an animation, or the result at a progress.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sampled {
    /// A number with a unit.
    Num(Num),
    /// A length of a fixed part and a percentage (`calc(Apx + B%)`).
    Mixed { px: f64, pct: f64 },
    /// A color.
    Color(AnimColor),
    /// A list of numbers.
    List(Vec<Num>),
    /// Path data.
    Path(Path),
    /// The components of one transform function, interpolated one by one
    /// (measured: a rotation about a moving centre interpolates the angle
    /// and the centre, `transform-rotate-different-centers`).
    Components(TransformType, [f64; 3]),
    /// A transform as a matrix.
    Matrix([f64; 6]),
    /// A string.
    Text(String),
}

impl Sampled {
    /// The text of the value, as an attribute value.
    pub(crate) fn text(&self) -> String {
        match self {
            Sampled::Num(n) => n.text(),
            Sampled::Mixed { px, pct } => mixed_text(*px, *pct),
            Sampled::Color(c) => c.text(),
            Sampled::List(list) => list.iter().map(Num::text).collect::<Vec<_>>().join(", "),
            Sampled::Path(p) => path::serialize(p),
            Sampled::Components(kind, v) => matrix_text(kind.matrix(*v)),
            Sampled::Matrix(m) => matrix_text(*m),
            Sampled::Text(t) => t.clone(),
        }
    }

    /// The (px, percent) parts of a length value.
    fn parts(&self) -> Option<(f64, f64)> {
        match self {
            Sampled::Num(n) => n.parts(),
            Sampled::Mixed { px, pct } => Some((*px, *pct)),
            _ => None,
        }
    }

    /// `self` (the value under an animation) plus `over` (the value of the
    /// animation): SMIL 3.0 §3.3.2 "additive animation". Lengths add in
    /// their unit, in px, or as a px and percent mix; colors add by
    /// channel up to 255; lists add by entry; transforms multiply as a
    /// transform list. `None` if the two cannot be added (the animation
    /// then replaces the value).
    pub(crate) fn sum(&self, over: &Sampled) -> Option<Sampled> {
        match (self, over) {
            (Sampled::Num(a), Sampled::Num(b)) if a.unit == b.unit => {
                Some(Sampled::Num(a.with_value(a.value + b.value)))
            }
            (Sampled::Num(_) | Sampled::Mixed { .. }, Sampled::Num(_) | Sampled::Mixed { .. }) => {
                let ((ax, ap), (bx, bp)) = (self.parts()?, over.parts()?);
                Some(mixed(ax + bx, ap + bp))
            }
            (Sampled::Color(a), Sampled::Color(b)) => a.sum(*b).map(Sampled::Color),
            (Sampled::List(a), Sampled::List(b)) if a.len() == b.len() => a
                .iter()
                .zip(b)
                .map(
                    |(x, y)| match Sampled::Num(x.clone()).sum(&Sampled::Num(y.clone()))? {
                        Sampled::Num(n) => Some(n),
                        _ => None,
                    },
                )
                .collect::<Option<Vec<Num>>>()
                .map(Sampled::List),
            (Sampled::Matrix(a), Sampled::Matrix(b)) => Some(Sampled::Matrix(multiply(a, b))),
            (Sampled::Components(t, a), Sampled::Components(u, b)) if t == u => Some(
                Sampled::Components(*t, std::array::from_fn(|k| a[k] + b[k])),
            ),
            _ => None,
        }
    }

    /// The value times `k` (for `accumulate`); `None` for a value that
    /// cannot be scaled.
    fn scaled(&self, k: f64) -> Option<Sampled> {
        match self {
            Sampled::Num(n) => Some(Sampled::Num(n.with_value(n.value * k))),
            Sampled::Mixed { px, pct } => Some(Sampled::Mixed {
                px: px * k,
                pct: pct * k,
            }),
            Sampled::Color(c) => c.scaled(k).map(Sampled::Color),
            Sampled::List(l) => Some(Sampled::List(
                l.iter().map(|n| n.with_value(n.value * k)).collect(),
            )),
            Sampled::Components(t, v) => Some(Sampled::Components(*t, v.map(|x| x * k))),
            _ => None,
        }
    }

    /// The value with the same type and no size (for the start of a `by`
    /// animation): zero in the unit of a number, transparent, zeros.
    fn zero_like(&self) -> Option<Sampled> {
        match self {
            Sampled::Num(n) => Some(Sampled::Num(n.with_value(0.0))),
            Sampled::Color(AnimColor::Rgba(_)) => Some(Sampled::Color(AnimColor::Rgba([0.0; 4]))),
            Sampled::List(l) => Some(Sampled::List(l.iter().map(|n| n.with_value(0.0)).collect())),
            _ => None,
        }
    }

    /// The number of numbers in the value (for the size limit).
    fn weight(&self) -> usize {
        match self {
            Sampled::List(l) => l.len(),
            Sampled::Path(p) => 4 * p.len(),
            _ => 1,
        }
    }
}

/// A length of `px` and `pct`: a px number when there is no percentage.
fn mixed(px: f64, pct: f64) -> Sampled {
    if pct == 0.0 {
        Sampled::Num(Num {
            value: px,
            unit: "px".into(),
        })
    } else {
        Sampled::Mixed { px, pct }
    }
}

fn matrix_text(m: [f64; 6]) -> String {
    format!(
        "matrix({} {} {} {} {} {})",
        number_text(m[0]),
        number_text(m[1]),
        number_text(m[2]),
        number_text(m[3]),
        number_text(m[4]),
        number_text(m[5])
    )
}

/// The value between `a` and `b` at `t`; `None` if the two do not
/// interpolate (the function then switches at half the duration).
fn lerp(start: &Sampled, end: &Sampled, t: f64) -> Option<Sampled> {
    match (start, end) {
        (Sampled::Num(from), Sampled::Num(to)) => Some(lerp_num(from, to, t)),
        (Sampled::Color(from), Sampled::Color(to)) => Some(Sampled::Color(from.lerp(*to, t))),
        (Sampled::List(from), Sampled::List(to)) if from.len() == to.len() => from
            .iter()
            .zip(to)
            .map(|(p, q)| match lerp_num(p, q, t) {
                Sampled::Num(n) => Some(n),
                _ => None,
            })
            .collect::<Option<Vec<Num>>>()
            .map(Sampled::List),
        (Sampled::Path(from), Sampled::Path(to)) if path::compatible(from, to) => {
            Some(Sampled::Path(path::lerp(from, to, t)))
        }
        (Sampled::Components(kind, from), Sampled::Components(other, to)) if kind == other => {
            let comps = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t);
            Some(Sampled::Components(*kind, comps))
        }
        _ => None,
    }
}

/// The number between `a` and `b`: in the unit of both when they agree (a
/// number without a unit counts as px next to px), in px when both units
/// have a fixed size, a px and percent mix for a percentage, else a
/// `calc()` text of the two.
fn lerp_num(a: &Num, b: &Num, t: f64) -> Sampled {
    let lerp = |x: f64, y: f64| x + (y - x) * t;
    if a.unit == b.unit {
        return Sampled::Num(a.with_value(lerp(a.value, b.value)));
    }
    if let (Some((ax, ap)), Some((bx, bp))) = (a.parts(), b.parts()) {
        return mixed(lerp(ax, bx), lerp(ap, bp));
    }
    let unit = |n: &Num| -> String {
        if n.unit.is_empty() {
            format!("{}px", number_text(n.value))
        } else {
            n.text()
        }
    };
    Sampled::Text(format!(
        "calc({} * {} + {} * {})",
        unit(a),
        number_text(1.0 - t),
        unit(b),
        number_text(t)
    ))
}

/// An animation function: the values, the times of the values and the
/// mode.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Function {
    items: Vec<Sampled>,
    key_times: Option<Vec<f64>>,
    /// How the values are walked (`calcMode`, and discrete for a list of
    /// strings).
    mode: CalcMode,
    /// The value adds to the value under it (`additive="sum"`, and a `by`
    /// animation without `from`).
    additive: bool,
    /// Each repeat adds the last value once more (`accumulate="sum"`).
    accumulate: bool,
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
    pub(crate) additive: Option<&'a str>,
    pub(crate) accumulate: Option<&'a str>,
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

/// The kind of value that an animated attribute takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// A number with a unit, or a keyword.
    Scalar,
    /// A color (`fill`, `stroke`, `color`, ...).
    Color,
    /// A list of numbers (`stroke-dasharray`, `points`).
    NumberList,
    /// Path data (`d`).
    Path,
}

/// What the function animates and how its values parse.
#[derive(Clone, Copy)]
pub(crate) enum ValueKind<'v> {
    /// A `set`: one value, kept as text; `valid` tells if a text is a
    /// valid value of the attribute.
    Set {
        valid: &'v dyn Fn(&str) -> bool,
        shape: Shape,
    },
    /// An `animate`: `valid` tells if a text is a valid value of the
    /// attribute.
    Animate {
        valid: &'v dyn Fn(&str) -> bool,
        /// The value under the animation, for `to` animations.
        underlying: Option<&'v str>,
        shape: Shape,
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
        if let ValueKind::Set { valid, shape } = kind {
            // A `set` without `to` sets 0 (measured: `set-no-to`); it never
            // adds or accumulates.
            let item = parse_valued(a.to.unwrap_or("0"), valid, shape)?;
            return Some(Function {
                items: vec![item],
                key_times: None,
                mode: CalcMode::Discrete,
                additive: false,
                accumulate: false,
            });
        }
        let (items, by_only) = items_of(a, kind)?;
        let weight: usize = items.iter().map(Sampled::weight).sum();
        if items.is_empty() || items.len() > MAX_VALUES || weight > MAX_NUMBERS {
            return None;
        }
        let key_times = match a.key_times {
            Some(text) if a.values.is_some() => Some(key_times(text, items.len(), mode)?),
            _ => None,
        };
        // A list of strings changes from one to the next at equal parts
        // (measured: `fill-rule-three`, `vis-three`).
        let strings = items.iter().all(|i| matches!(i, Sampled::Text(_)));
        let eval_mode = if strings && a.values.is_some() {
            CalcMode::Discrete
        } else {
            mode
        };
        let sum =
            |attr: Option<&str>| attr.map(|v| v.trim_matches(is_html_whitespace)) == Some("sum");
        Some(Function {
            items,
            key_times,
            mode: eval_mode,
            additive: by_only || sum(a.additive),
            accumulate: sum(a.accumulate),
        })
    }

    /// A function with no value (a placeholder).
    pub(crate) fn inert() -> Function {
        Function {
            items: Vec::new(),
            key_times: None,
            mode: CalcMode::Discrete,
            additive: false,
            accumulate: false,
        }
    }

    /// True if the animation adds to the value under it.
    pub(crate) fn is_additive(&self) -> bool {
        self.additive
    }

    /// The value of the attribute text `text` as the type of this function,
    /// for the value under an additive animation. A transform that does not
    /// parse is the identity.
    pub(crate) fn base_of(
        &self,
        text: Option<&str>,
        parse_transform: &dyn Fn(&str) -> Option<[f64; 6]>,
    ) -> Option<Sampled> {
        match self.items.first()? {
            Sampled::Num(_) => Num::parse(text?).map(Sampled::Num),
            Sampled::Color(_) => AnimColor::parse(text?).map(Sampled::Color),
            Sampled::List(_) => number_list(text?).map(Sampled::List),
            Sampled::Components(..) => Some(Sampled::Matrix(
                text.and_then(parse_transform).unwrap_or(IDENTITY),
            )),
            _ => None,
        }
    }

    /// The value at the progress `progress` (0 to 1) in the repeat number
    /// `iteration` (0 for the first), `accumulate` applied.
    pub(crate) fn sample(&self, progress: f64, iteration: f64) -> Sampled {
        let count = self.items.len();
        let (index, local) = self.locate(progress, count);
        let next = (index + 1).min(count.saturating_sub(1));
        let (Some(from), Some(to)) = (self.items.get(index), self.items.get(next)) else {
            return Sampled::Text(String::new());
        };
        let mut value = if local <= 0.0 || index == next {
            from.clone()
        } else {
            lerp(from, to, local).unwrap_or_else(|| {
                // No interpolation: the strings switch after half, the
                // lists and paths at half (measured: `vis-hidden-visible`,
                // `dash-diff-length`, `d-different-commands`).
                let half = if matches!(from, Sampled::Text(_)) {
                    local > 0.5
                } else {
                    local >= 0.5
                };
                if half { to.clone() } else { from.clone() }
            })
        };
        if self.accumulate
            && iteration > 0.0
            && let Some(extra) = self.items.last().and_then(|l| l.scaled(iteration))
            && let Some(sum) = value.sum(&extra)
        {
            value = sum;
        }
        match value {
            Sampled::Components(kind, v) => Sampled::Matrix(kind.matrix(v)),
            other => other,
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

/// The value `text` of the attribute as a [`Sampled`]; `None` if invalid.
fn parse_item(text: &str, kind: ValueKind<'_>) -> Option<Sampled> {
    match kind {
        ValueKind::Transform(t) => t.components(text).map(|v| Sampled::Components(t, v)),
        ValueKind::Set { valid, shape } | ValueKind::Animate { valid, shape, .. } => {
            parse_valued(text, valid, shape)
        }
    }
}

/// `text` as a value of `shape`, if `valid` accepts it.
fn parse_valued(text: &str, valid: &dyn Fn(&str) -> bool, shape: Shape) -> Option<Sampled> {
    if !valid(text) {
        return None;
    }
    match shape {
        Shape::Color => AnimColor::parse(text).map(Sampled::Color),
        Shape::NumberList => number_list(text).map(Sampled::List),
        Shape::Path => path::parse(text).map(|p| Sampled::Path(path::absolute(&p))),
        Shape::Scalar => {
            Some(Num::parse(text).map_or_else(|| Sampled::Text(text.to_owned()), Sampled::Num))
        }
    }
}

/// The values of a non-`set` animation (SMIL 3.0 §3.2.2) and true for an
/// animation that adds to the value under it (`by` without `from`). `None`
/// if there is no usable value.
fn items_of(a: &ValueAttributes<'_>, kind: ValueKind<'_>) -> Option<(Vec<Sampled>, bool)> {
    let parse = |t: &str| parse_item(t, kind);
    if let Some(values) = a.values {
        let texts = list(values);
        if !texts.is_empty() {
            return finish(texts.into_iter().map(parse).collect(), false);
        }
    }
    let items = match (a.from, a.to, a.by) {
        (Some(from), Some(to), _) => vec![parse(from)?, parse(to)?],
        (Some(from), None, Some(by)) => {
            let start = parse(from)?;
            let end = start.sum(&parse(by)?)?;
            vec![start, end]
        }
        (None, None, Some(by)) => {
            let by = parse(by)?;
            let zero = match kind {
                // The identity of the function: 0, and 1 for a scale.
                ValueKind::Transform(TransformType::Scale) => {
                    Sampled::Components(TransformType::Scale, [1.0, 1.0, 0.0])
                }
                ValueKind::Transform(t) => Sampled::Components(t, [0.0; 3]),
                _ => by.zero_like()?,
            };
            return finish(Some(vec![zero, by]), true);
        }
        (None, Some(to), None) => {
            let to = parse(to)?;
            let start = match kind {
                ValueKind::Animate { underlying, .. } => match underlying.and_then(parse) {
                    Some(start) => start,
                    None if matches!(to, Sampled::Color(_)) => {
                        Sampled::Color(AnimColor::Rgba([0.0, 0.0, 0.0, 255.0]))
                    }
                    None => to.zero_like()?,
                },
                ValueKind::Transform(TransformType::Scale) => {
                    Sampled::Components(TransformType::Scale, [1.0, 1.0, 0.0])
                }
                ValueKind::Transform(t) => Sampled::Components(t, [0.0; 3]),
                ValueKind::Set { .. } => return None,
            };
            vec![start, to]
        }
        _ => return None,
    };
    finish(Some(items), false)
}

/// Checks the items: the types of all agree.
fn finish(items: Option<Vec<Sampled>>, by_only: bool) -> Option<(Vec<Sampled>, bool)> {
    let items = items?;
    let first = items.first()?;
    let same = items
        .iter()
        .all(|i| std::mem::discriminant(i) == std::mem::discriminant(first));
    if same {
        return Some((items, by_only));
    }
    // A mix of numbers and keywords: all are strings.
    let texts: Vec<Sampled> = items.iter().map(|i| Sampled::Text(i.text())).collect();
    let numbers_or_text = items
        .iter()
        .all(|i| matches!(i, Sampled::Num(_) | Sampled::Text(_)));
    numbers_or_text.then_some((texts, by_only))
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

    impl Function {
        /// The text of the value at `progress` in the first repeat.
        pub(crate) fn value_at(&self, progress: f64) -> String {
            self.sample(progress, 0.0).text()
        }
    }

    fn any(_: &str) -> bool {
        true
    }

    fn animate_shape(attrs: ValueAttributes<'_>, shape: Shape) -> Option<Function> {
        Function::new(
            &attrs,
            ValueKind::Animate {
                valid: &any,
                underlying: Some("20"),
                shape,
            },
        )
    }

    fn animate(attrs: ValueAttributes<'_>) -> Option<Function> {
        animate_shape(attrs, Shape::Scalar)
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
    fn mixed_lengths_round_trip() {
        assert_eq!(mixed_text(12.5, 40.0), "calc(12.5px + 40%)");
        assert_eq!(parse_mixed("calc(12.5px + 40%)"), Some((12.5, 40.0)));
        assert_eq!(parse_mixed(" calc(-3px + 0.5%) "), Some((-3.0, 0.5)));
        let (px, pct) = (1.0 / 3.0, 66.0 + 2.0 / 3.0);
        assert_eq!(parse_mixed(&mixed_text(px, pct)), Some((px, pct)));
        assert_eq!(parse_mixed("calc(5px+10%)"), None);
        assert_eq!(parse_mixed("calc(5em + 10%)"), None);
        assert_eq!(parse_mixed("calc(infpx + 10%)"), None);
        assert_eq!(parse_mixed("10%"), None);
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
        let f = animate(ValueAttributes {
            from: Some("10px"),
            to: Some("50%"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.value_at(0.5), "calc(5px + 25%)");
    }

    #[test]
    fn to_and_by_animations() {
        let by = animate(ValueAttributes {
            by: Some("100"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert!(by.is_additive());
        assert_eq!(by.value_at(0.5), "50");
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
        let from_by = animate(ValueAttributes {
            from: Some("5"),
            by: Some("10"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert!(!from_by.is_additive());
        assert_eq!(from_by.value_at(1.0), "15");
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
    fn strings_switch() {
        let from_to = animate(ValueAttributes {
            from: Some("hidden"),
            to: Some("visible"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(from_to.value_at(0.5), "hidden");
        assert_eq!(from_to.value_at(0.51), "visible");
        let values = animate(ValueAttributes {
            values: Some("a;b;c"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(values.value_at(0.3), "a");
        assert_eq!(values.value_at(0.4), "b");
        assert_eq!(values.value_at(0.7), "c");
    }

    #[test]
    fn colors_lists_and_paths() {
        let colors = animate_shape(
            ValueAttributes {
                from: Some("red"),
                to: Some("rgba(0,0,255,0.2)"),
                ..ValueAttributes::default()
            },
            Shape::Color,
        )
        .unwrap();
        assert!(colors.value_at(0.25).starts_with("rgba(191, 0, 64, 0.8"));
        let none = animate_shape(
            ValueAttributes {
                from: Some("none"),
                to: Some("red"),
                ..ValueAttributes::default()
            },
            Shape::Color,
        );
        assert!(none.is_none());
        let lists = animate_shape(
            ValueAttributes {
                from: Some("5 5 5"),
                to: Some("10,20,30"),
                ..ValueAttributes::default()
            },
            Shape::NumberList,
        )
        .unwrap();
        assert_eq!(lists.value_at(0.25), "6.25, 8.75, 11.25");
        let diff = animate_shape(
            ValueAttributes {
                from: Some("10"),
                to: Some("20 5"),
                ..ValueAttributes::default()
            },
            Shape::NumberList,
        )
        .unwrap();
        assert_eq!(diff.value_at(0.49), "10");
        assert_eq!(diff.value_at(0.5), "20, 5");
        let paths = animate_shape(
            ValueAttributes {
                from: Some("M10 10 L50 10"),
                to: Some("m10 10 l80 0"),
                ..ValueAttributes::default()
            },
            Shape::Path,
        )
        .unwrap();
        assert_eq!(paths.value_at(0.5), "M 10 10 L 70 10");
    }

    #[test]
    fn sums_and_accumulation() {
        let f = animate(ValueAttributes {
            from: Some("20"),
            to: Some("60"),
            accumulate: Some("sum"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert_eq!(f.sample(0.0, 1.0).text(), "80");
        assert_eq!(f.sample(1.0, 2.0).text(), "180");
        let base = Sampled::Num(Num::parse("20").unwrap());
        let over = Sampled::Num(Num::parse("5px").unwrap());
        assert_eq!(base.sum(&over).map(|s| s.text()).as_deref(), Some("25px"));
        let pct = Sampled::Num(Num::parse("25%").unwrap());
        assert_eq!(
            base.sum(&pct).map(|s| s.text()).as_deref(),
            Some("calc(20px + 25%)")
        );
        let m = Sampled::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 30.0]);
        let t = Sampled::Matrix([1.0, 0.0, 0.0, 1.0, 50.0, 0.0]);
        assert_eq!(
            m.sum(&t).map(|s| s.text()).as_deref(),
            Some("matrix(1 0 0 1 50 30)")
        );
        assert_eq!(
            Sampled::Text("a".into()).sum(&Sampled::Text("b".into())),
            None
        );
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
                shape: Shape::Scalar,
            },
        );
        assert!(f.is_none());
    }

    #[test]
    fn set_values() {
        let valid = |v: &str| Num::parse(v).is_some();
        let set = |to: Option<&str>| {
            Function::new(
                &ValueAttributes {
                    to,
                    ..ValueAttributes::default()
                },
                ValueKind::Set {
                    valid: &valid,
                    shape: Shape::Scalar,
                },
            )
        };
        assert_eq!(set(Some("90")).unwrap().value_at(0.5), "90");
        assert_eq!(set(None).unwrap().value_at(0.5), "0");
        assert!(set(Some("")).is_none());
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
        assert!(by.is_additive());
        assert_eq!(by.value_at(0.5), "matrix(1 0 0 1 20 5)");
        assert_eq!(TransformType::parse(Some("matrix")), None);
        assert_eq!(TransformType::parse(None), Some(TransformType::Translate));
        // `rotate` accumulates by component.
        let acc = Function::new(
            &ValueAttributes {
                from: Some("0 20 20"),
                to: Some("90 20 20"),
                accumulate: Some("sum"),
                ..ValueAttributes::default()
            },
            ValueKind::Transform(TransformType::Rotate),
        )
        .unwrap();
        assert!(acc.sample(0.0, 1.0).text().contains(" 80 "));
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
        let f = animate(ValueAttributes {
            from: Some("1e308"),
            to: Some("1e308"),
            accumulate: Some("sum"),
            ..ValueAttributes::default()
        })
        .unwrap();
        assert!(!f.sample(0.5, 1e300).text().contains("inf"));
    }
}
