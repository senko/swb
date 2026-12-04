//! The time values of SMIL attributes: clock values, offset lists (`begin`,
//! `end`), `dur`, `repeatCount`, `repeatDur`
//! (SMIL 3.0 Timing §5.4.1, "Clock values",
//! <https://www.w3.org/TR/SMIL3/smil-timing.html#q22>; SVG Animations 2
//! §2.3, <https://svgwg.org/specs/animations/#TimingAttributes>).
//!
//! Every time is in seconds as an `f64`. A value that does not parse, is
//! not finite or is out of range gives `None`; the callers apply the rules
//! for missing values (ADR 0049 section 3).

use swb_dom::is_html_whitespace;

/// A clock value (SMIL 3.0 §5.4.1): `hh:mm:ss(.f)`, `mm:ss(.f)`, or a
/// timecount (`2.5`, `2.5s`, `300ms`, `0.01min`, `0.001h`). White space
/// around it is ignored. `None` if it is not one or not finite.
pub(crate) fn clock_value(text: &str) -> Option<f64> {
    let text = text.trim_matches(is_html_whitespace);
    let seconds = if text.contains(':') {
        full_or_partial(text)?
    } else {
        timecount(text)?
    };
    seconds.is_finite().then_some(seconds)
}

/// `hh:mm:ss(.f)` or `mm:ss(.f)`: minutes and seconds have two digits and
/// are below 60.
fn full_or_partial(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (digits(h)?, *m, *s),
        [m, s] => (0.0, *m, *s),
        _ => return None,
    };
    let minutes = two_digits(minutes)?;
    let (whole, fraction) = match seconds.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (seconds, None),
    };
    let whole = two_digits(whole)?;
    let fraction = match fraction {
        Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("0.{f}").parse::<f64>().ok()?
        }
        Some(_) => return None,
        None => 0.0,
    };
    Some(hours * 3600.0 + minutes * 60.0 + whole + fraction)
}

/// One or more ASCII digits as a number.
fn digits(text: &str) -> Option<f64> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse::<f64>().ok())
        .flatten()
}

/// Exactly two ASCII digits, 00 to 59.
fn two_digits(text: &str) -> Option<f64> {
    (text.len() == 2)
        .then(|| digits(text))
        .flatten()
        .filter(|v| *v < 60.0)
}

/// A timecount: a decimal number (digits with an optional fraction; a
/// fraction alone, `.5`, is accepted too) and an optional metric (`h`,
/// `min`, `s`, `ms`; none means seconds).
fn timecount(text: &str) -> Option<f64> {
    let end = text
        .bytes()
        .position(|b| !(b.is_ascii_digit() || b == b'.'))
        .unwrap_or(text.len());
    let (number, metric) = text.split_at(end);
    if number.is_empty() || number == "." || number.matches('.').count() > 1 {
        return None;
    }
    let value: f64 = number.parse().ok()?;
    let scale = match metric {
        "" | "s" => 1.0,
        "ms" => 0.001,
        "min" => 60.0,
        "h" => 3600.0,
        _ => return None,
    };
    Some(value * scale)
}

/// An offset value: an optional sign and a clock value (`-2.5s`, `+2s`).
pub(crate) fn offset(text: &str) -> Option<f64> {
    let text = text.trim_matches(is_html_whitespace);
    let (sign, rest) = match text.as_bytes().first() {
        Some(b'-') => (-1.0, &text[1..]),
        Some(b'+') => (1.0, &text[1..]),
        _ => (1.0, text),
    };
    Some(sign * clock_value(rest)?)
}

/// The offsets of a `begin` or `end` list (entries separated by `;`), in
/// increasing order without duplicates. Entries of other kinds (events,
/// syncbases, `indefinite`, `wallclock(...)`, access keys) and invalid
/// entries resolve to no time in swb and are left out (ADR 0049 section
/// 3).
pub(crate) fn offset_list(text: &str) -> Vec<f64> {
    let mut times: Vec<f64> = text.split(';').filter_map(offset).collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

/// The simple duration of `dur`: `None` (indefinite) when the attribute is
/// missing, `indefinite`, `media`, invalid, zero or negative (SVG Animations
/// 2 §2.3: such values are errors and the attribute is ignored; measured in
/// Chromium 148, cases `dur-*` of `tools/probes/smil.json`).
pub(crate) fn simple_duration(attr: Option<&str>) -> Option<f64> {
    clock_value(attr?).filter(|d| *d > 0.0)
}

/// `repeatCount`: `Some(f64::INFINITY)` for `indefinite`, a positive
/// finite number, or `None` (unspecified) when missing, zero, negative or
/// invalid (measured: `repeat-count-zero`, `-negative`, `-bogus`). A number
/// may have an exponent (`1e9`, measured: `repeat-count-huge`).
pub(crate) fn repeat_count(attr: Option<&str>) -> Option<f64> {
    let text = attr?.trim_matches(is_html_whitespace);
    if text == "indefinite" {
        return Some(f64::INFINITY);
    }
    plain_number(text).filter(|n| *n > 0.0 && n.is_finite())
}

/// `repeatDur`: `Some(f64::INFINITY)` for `indefinite`, a positive clock
/// value, or `None` (unspecified).
pub(crate) fn repeat_duration(attr: Option<&str>) -> Option<f64> {
    let text = attr?.trim_matches(is_html_whitespace);
    if text == "indefinite" {
        return Some(f64::INFINITY);
    }
    clock_value(text).filter(|d| *d > 0.0)
}

/// A decimal number with an optional sign, fraction and exponent; not
/// `inf` or `NaN` (which Rust's parser would accept).
pub(crate) fn plain_number(text: &str) -> Option<f64> {
    let valid = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
    valid
        .then(|| text.parse::<f64>().ok())
        .flatten()
        .filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_values() {
        assert_eq!(clock_value("5"), Some(5.0));
        assert_eq!(clock_value("5s"), Some(5.0));
        assert_eq!(clock_value(" 2s "), Some(2.0));
        assert_eq!(clock_value("5000ms"), Some(5.0));
        assert_eq!(clock_value("0.01min"), Some(0.6));
        assert_eq!(clock_value("0.001h"), Some(3.6));
        assert_eq!(clock_value("00:00:05"), Some(5.0));
        assert_eq!(clock_value("00:05"), Some(5.0));
        assert_eq!(clock_value("01:02:03.5"), Some(3723.5));
        assert_eq!(clock_value(".5s"), Some(0.5));
        assert_eq!(clock_value("00:60"), None);
        assert_eq!(clock_value("0:05"), None);
        assert_eq!(clock_value("fast"), None);
        assert_eq!(clock_value("media"), None);
        assert_eq!(clock_value("5 s"), None);
        assert_eq!(clock_value("1e3s"), None);
        assert_eq!(clock_value(""), None);
        assert_eq!(clock_value("."), None);
        assert_eq!(clock_value("1.2.3s"), None);
        // Too large to be finite: no value.
        assert_eq!(clock_value(&"9".repeat(400)), None);
    }

    #[test]
    fn offsets_and_lists() {
        assert_eq!(offset("-2.5s"), Some(-2.5));
        assert_eq!(offset("+2s"), Some(2.0));
        assert_eq!(offset("-46770.250s"), Some(-46770.25));
        assert_eq!(offset("click"), None);
        assert_eq!(offset_list("6s;2s"), vec![2.0, 6.0]);
        assert_eq!(offset_list("-1s; 4s"), vec![-1.0, 4.0]);
        assert_eq!(offset_list("1s;1s"), vec![1.0]);
        assert_eq!(offset_list("a.end"), Vec::<f64>::new());
        assert_eq!(offset_list(""), Vec::<f64>::new());
        assert_eq!(offset_list("indefinite"), Vec::<f64>::new());
    }

    #[test]
    fn durations_and_repeats() {
        assert_eq!(simple_duration(Some("0s")), None);
        assert_eq!(simple_duration(Some("-5s")), None);
        assert_eq!(simple_duration(Some("indefinite")), None);
        assert_eq!(simple_duration(None), None);
        assert_eq!(simple_duration(Some("0.001s")), Some(0.001));
        assert_eq!(repeat_count(Some("indefinite")), Some(f64::INFINITY));
        assert_eq!(repeat_count(Some("2.5")), Some(2.5));
        assert_eq!(repeat_count(Some("1e9")), Some(1e9));
        assert_eq!(repeat_count(Some("1e308")), Some(1e308));
        assert_eq!(repeat_count(Some("1e309")), None);
        assert_eq!(repeat_count(Some("0")), None);
        assert_eq!(repeat_count(Some("-2")), None);
        assert_eq!(repeat_count(Some("many")), None);
        assert_eq!(repeat_count(Some("NaN")), None);
        assert_eq!(repeat_count(Some("inf")), None);
        assert_eq!(repeat_duration(Some("10s")), Some(10.0));
        assert_eq!(repeat_duration(Some("indefinite")), Some(f64::INFINITY));
    }
}
