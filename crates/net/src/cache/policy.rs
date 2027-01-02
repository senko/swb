//! The rules of RFC 9111 for one response: whether it may be stored, how long it is fresh, how
//! old it is, what a 304 changes in it, and whether its `Vary` fits a request.
//!
//! <https://httpwg.org/specs/rfc9111.html>
//!
//! The cache is private, so `private` and `s-maxage` have no effect. Times are in seconds since
//! the Unix epoch. Where the RFC leaves a choice, and for values that are not valid, the rules are
//! those of Chromium 148 (measured: `tools/probes/http-cache.json`).

use crate::cookies::parse_date;
use crate::headers::Headers;

/// The part of the age at the last change for which a response without a lifetime of its own is
/// fresh (RFC 9111 §4.2.2 suggests a tenth).
const HEURISTIC_PART: u64 = 10;

/// A lifetime that never ends, also for a `max-age` that does not fit (RFC 9111 §1.2.2).
const FOREVER: u64 = 1 << 31;

/// The headers of the connection, which are not stored (RFC 9111 §3.1), `Set-Cookie`, which
/// counts once, when the response arrives, and `WWW-Authenticate` (as Chromium).
const NOT_STORED: [&str; 11] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "www-authenticate",
];

/// The other headers that a 304 does not change: those of the stored body, and the ones that
/// Chromium keeps (measured, case `validate-headers`).
const NOT_UPDATED: [&str; 10] = [
    "content-encoding",
    "content-length",
    "content-location",
    "content-md5",
    "content-range",
    "content-type",
    "etag",
    "x-content-type-options",
    "x-frame-options",
    "x-xss-protection",
];

/// The directives of `Cache-Control` that the cache follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CacheControl {
    pub(crate) no_store: bool,
    pub(crate) no_cache: bool,
    pub(crate) must_revalidate: bool,
    pub(crate) max_age: Option<u64>,
}

impl CacheControl {
    /// Reads the `Cache-Control` fields of `headers`. `Pragma: no-cache` counts as `no-cache`,
    /// in a response too, and also beside `max-age` (measured).
    pub(crate) fn of(headers: &Headers) -> CacheControl {
        let mut control = CacheControl::default();
        for value in headers.get_all("cache-control") {
            for directive in split_list(value) {
                control.add(directive);
            }
        }
        let mut pragma = headers.get_all("pragma").flat_map(|v| v.split(','));
        control.no_cache |= pragma.any(|v| v.trim().eq_ignore_ascii_case("no-cache"));
        control
    }

    /// A directive in another form than the one here has no effect (measured): one with a value
    /// (`no-cache="x"`, which is about one field), and a `max-age` that is not a number in plain
    /// digits. The first `max-age` counts.
    fn add(&mut self, directive: &str) {
        if directive.eq_ignore_ascii_case("no-store") {
            self.no_store = true;
        } else if directive.eq_ignore_ascii_case("no-cache") {
            self.no_cache = true;
        } else if directive.eq_ignore_ascii_case("must-revalidate") {
            self.must_revalidate = true;
        } else if let Some((name, value)) = directive.split_once('=')
            && name.eq_ignore_ascii_case("max-age")
            && let Some(seconds) = digits(value)
        {
            self.max_age.get_or_insert(seconds.min(FOREVER));
        }
    }
}

/// The number that `text` is, if it has only digits; the largest one if it does not fit.
fn digits(text: &str) -> Option<u64> {
    let valid = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    valid.then(|| text.parse().unwrap_or(u64::MAX))
}

/// The items of a list; a comma in a quoted string does not separate.
fn split_list(value: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    value
        .split(move |c: char| {
            if c == '"' {
                quoted = !quoted;
            }
            c == ',' && !quoted
        })
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// True if a response with this head may be stored. (It is not fresh for that: one without a
/// lifetime answers only the requests that take stale responses.) The statuses that are never
/// stored: 206, which is a part; 304, which is no response of its own; 205, 401, 407 and 416 as
/// Chromium.
///
/// <https://httpwg.org/specs/rfc9111.html#response.cacheability>
pub(crate) fn may_store(status: u16, headers: &Headers) -> bool {
    (200..600).contains(&status)
        && !matches!(status, 205 | 206 | 304 | 401 | 407 | 416)
        && !CacheControl::of(headers).no_store
}

/// How long a response is fresh after it was made, in seconds.
///
/// <https://httpwg.org/specs/rfc9111.html#calculating.freshness.lifetime>
pub(crate) fn lifetime(status: u16, headers: &Headers, response_time: u64) -> u64 {
    let control = CacheControl::of(headers);
    if control.no_cache {
        return 0;
    }
    if let Some(max_age) = control.max_age {
        return max_age;
    }
    let date = date_of(headers, "date").unwrap_or(response_time);
    if headers.contains("expires") {
        // Also a value that is no date, such as `0`, means "expired".
        return date_of(headers, "expires").map_or(0, |expires| expires.saturating_sub(date));
    }
    if control.must_revalidate {
        return 0;
    }
    match status {
        300 | 301 | 308 | 410 => FOREVER,
        200 | 203 => date_of(headers, "last-modified")
            .map_or(0, |changed| date.saturating_sub(changed) / HEURISTIC_PART),
        _ => 0,
    }
}

/// The age of a response at `now`. Of several values of `Age` the first counts, if it is a
/// number (measured).
///
/// <https://httpwg.org/specs/rfc9111.html#age.calculations>
pub(crate) fn age(headers: &Headers, request_time: u64, response_time: u64, now: u64) -> u64 {
    let apparent = date_of(headers, "date").map_or(0, |date| response_time.saturating_sub(date));
    let given = headers
        .get("age")
        .and_then(|value| digits(value.split(',').next()?.trim()))
        .unwrap_or(0);
    let delay = response_time.saturating_sub(request_time);
    apparent
        .max(given.saturating_add(delay))
        .saturating_add(now.saturating_sub(response_time))
}

/// A date field; `None` if it is missing or no date. A date before 1970 counts as its first
/// second.
fn date_of(headers: &Headers, name: &str) -> Option<u64> {
    parse_date(headers.get(name)?).map(|time| u64::try_from(time).unwrap_or(0))
}

/// The headers of a response as the cache keeps them.
///
/// <https://httpwg.org/specs/rfc9111.html#storing.fields>
pub(crate) fn stored_headers(headers: &Headers) -> Headers {
    headers
        .iter()
        .filter(|(name, _)| !NOT_STORED.contains(name))
        .collect()
}

/// Puts the headers of a 304 into those of the stored response.
///
/// <https://httpwg.org/specs/rfc9111.html#update>
pub(crate) fn update(stored: &mut Headers, validated: &Headers) {
    let is_kept = |name: &str| {
        NOT_STORED.contains(&name)
            || NOT_UPDATED.contains(&name)
            || name.starts_with("x-content-")
            || name.starts_with("x-webkit-")
    };
    let fresh: Vec<(&str, &str)> = validated
        .iter()
        .filter(|(name, _)| !is_kept(name))
        .collect();
    for (name, _) in &fresh {
        stored.remove(name);
    }
    for (name, value) in fresh {
        stored.append(name, value);
    }
}

fn vary_names(headers: &Headers) -> impl Iterator<Item = &str> {
    headers
        .get_all("vary")
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// The headers of a request, which sent `sent`, that the `Vary` of the response `headers` names.
/// An empty value is the same as none (measured).
///
/// <https://httpwg.org/specs/rfc9111.html#caching.negotiated.responses>
pub(crate) fn varied(headers: &Headers, sent: &Headers) -> Headers {
    if !headers.contains("vary") {
        return Headers::new();
    }
    let mut named: Vec<(&str, &str)> = sent
        .iter()
        .map(|(name, value)| (name, value.trim()))
        .filter(|(name, value)| {
            !value.is_empty() && vary_names(headers).any(|n| n.eq_ignore_ascii_case(name))
        })
        .collect();
    // The order of the names does not count, that of the values of a name does.
    named.sort_by_key(|(name, _)| *name);
    named.into_iter().collect()
}

/// True if the response with `headers`, whose request had the headers `varied` ([`varied`]), is
/// the one for a request that sends `sent`. `Vary: *` fits nothing.
pub(crate) fn fits(headers: &Headers, varied: &Headers, sent: &Headers) -> bool {
    vary_names(headers).all(|name| name != "*") && *varied == self::varied(headers, sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sun, 06 Nov 1994 08:49:37 GMT.
    const DATE: u64 = 784_111_777;
    const DATE_TEXT: &str = "Sun, 06 Nov 1994 08:49:37 GMT";

    fn headers(list: &[(&str, &str)]) -> Headers {
        list.iter().copied().collect()
    }

    fn life(status: u16, list: &[(&str, &str)]) -> u64 {
        lifetime(status, &headers(list), DATE)
    }

    #[test]
    fn directives_count_in_their_plain_form() {
        let control = |value| CacheControl::of(&headers(&[("cache-control", value)]));
        let read = control("Public, MAX-AGE=60 , must-revalidate, x=5");
        assert_eq!(read.max_age, Some(60));
        assert!(read.must_revalidate && !read.no_cache && !read.no_store);
        assert!(!control("private=\"a, no-store\", no-cache=\"x\"").no_cache);
        assert!(!control("private=\"a, no-store\"").no_store);
        assert!(control("x, No-Store").no_store && control("no-cache").no_cache);
        for (value, max_age) in [
            ("max-age=1, max-age=9", Some(1)),
            ("max-age=x, max-age=9", Some(9)),
            ("max-age=-1", None),
            ("max-age=+1", None),
            ("max-age=\"1\"", None),
            ("max-age = 1", None),
            ("max-age=1.5", None),
            ("max-age=1;2", None),
            ("max-age=", None),
            ("max-age", None),
            ("max-age=99999999999999999999999", Some(FOREVER)),
            ("max-age=18446744073709551616", Some(FOREVER)),
        ] {
            assert_eq!(control(value).max_age, max_age, "{value}");
        }
        assert!(CacheControl::of(&headers(&[("pragma", "x, No-Cache")])).no_cache);
        let both = [("pragma", "no-cache"), ("cache-control", "max-age=5")];
        assert!(CacheControl::of(&headers(&both)).no_cache);
    }

    #[test]
    fn what_may_be_stored() {
        let plain = headers(&[]);
        for status in [200, 201, 204, 301, 302, 403, 404, 500, 599] {
            assert!(may_store(status, &plain), "{status}");
        }
        let max_age = headers(&[("cache-control", "max-age=5")]);
        for status in [100, 205, 206, 304, 401, 407, 416, 600] {
            assert!(!may_store(status, &max_age), "{status}");
        }
        let no_store = headers(&[("cache-control", "max-age=5, no-store")]);
        assert!(!may_store(200, &no_store));
    }

    #[test]
    fn lifetimes() {
        let life_of = |list: &[(&str, &str)]| life(200, list);
        assert_eq!(
            life_of(&[("cache-control", "max-age=5"), ("expires", "0")]),
            5
        );
        let expires = ("expires", "Sunday, 06-Nov-94 08:50:37 GMT");
        assert_eq!(life_of(&[("date", DATE_TEXT), expires]), 60);
        assert_eq!(life_of(&[("cache-control", "max-age=x"), expires]), 60);
        assert_eq!(life_of(&[("expires", "Sun Nov  6 08:49:47 1994")]), 10);
        let changed = ("last-modified", "1 Jan 1990 00:00:00");
        assert_eq!(life_of(&[("expires", "0"), changed]), 0);
        assert_eq!(life_of(&[]), 0);
        // Ten days old: fresh for one.
        let changed = ("last-modified", "Thu, 27 Oct 1994 08:49:37 GMT");
        assert_eq!(life_of(&[changed]), 86_400);
        assert_eq!(life(404, &[changed]), 0);
        assert_eq!(life_of(&[changed, ("cache-control", "must-revalidate")]), 0);
        assert_eq!(life_of(&[changed, ("pragma", "no-cache")]), 0);
        assert_eq!(life(301, &[]), FOREVER);
        assert_eq!(life(302, &[]), 0);
        // A change in the future is no age.
        assert_eq!(life_of(&[("last-modified", "1 Jan 2050 00:00:00")]), 0);
    }

    #[test]
    fn ages() {
        assert_eq!(age(&headers(&[]), 100, 103, 110), 10);
        let given = |value| age(&headers(&[("age", value)]), 100, 103, 110);
        assert_eq!(given("50"), 60);
        assert_eq!(given(" 50, 1"), 60);
        for value in ["x", "-5", "+50", "50x", "1e9", "50.5", "\"50\"", ""] {
            assert_eq!(given(value), 10, "{value}");
        }
        assert_eq!(given("18446744073709551616"), u64::MAX);
        let first = headers(&[("age", "1"), ("age", "50")]);
        assert_eq!(age(&first, 100, 103, 110), 11);
        // The `Date` of the server counts if the response is older than its arrival.
        let late = headers(&[("date", DATE_TEXT)]);
        assert_eq!(age(&late, DATE + 20, DATE + 20, DATE + 25), 25);
        assert_eq!(age(&late, DATE - 9, DATE - 9, DATE), 9);
        let old = headers(&[("date", "Thu, 01 Jan 1601 00:00:00 GMT")]);
        assert_eq!(age(&old, 50, 50, 60), 60);
        // The clock went back.
        assert_eq!(age(&headers(&[]), 100, 100, 50), 0);
        let forever = headers(&[("age", "18446744073709551615")]);
        assert_eq!(age(&forever, 1, 5, u64::MAX), u64::MAX);
    }

    #[test]
    fn a_304_updates_the_headers_but_not_those_of_the_body() {
        let mut stored = headers(&[
            ("content-length", "9"),
            ("content-type", "text/a"),
            ("cache-control", "max-age=1"),
            ("x-a", "1"),
            ("x-a", "2"),
            ("etag", "\"a\""),
            ("age", "9"),
        ]);
        let answer = headers(&[
            ("content-length", "0"),
            ("content-type", "text/b"),
            ("cache-control", "max-age=7"),
            ("x-a", "3"),
            ("x-content-b", "1"),
            ("etag", "\"b\""),
            ("set-cookie", "a=1"),
        ]);
        update(&mut stored, &answer);
        let expected = headers(&[
            ("content-length", "9"),
            ("content-type", "text/a"),
            ("etag", "\"a\""),
            ("age", "9"),
            ("cache-control", "max-age=7"),
            ("x-a", "3"),
        ]);
        assert_eq!(stored, expected);
    }

    #[test]
    fn vary_compares_the_named_headers() {
        let varies = headers(&[("vary", "Cookie, X-V"), ("vary", "x-w")]);
        let same = |a: &[(&str, &str)], b: &[(&str, &str)]| {
            fits(&varies, &varied(&varies, &headers(a)), &headers(b))
        };
        assert!(same(
            &[("x-v", "1"), ("a", "1")],
            &[("a", "2"), ("X-V", " 1")]
        ));
        assert!(same(
            &[("x-v", "1"), ("x-w", "1")],
            &[("x-w", "1"), ("x-v", "1")]
        ));
        assert!(same(&[], &[("x-v", "")]));
        assert!(!same(&[("x-v", "1")], &[("x-v", "2")]));
        assert!(!same(&[("x-v", "1")], &[("cookie", "1")]));
        assert!(!same(
            &[("x-v", "1"), ("x-v", "2")],
            &[("x-v", "2"), ("x-v", "1")]
        ));
        assert!(!same(&[], &[("x-w", "1")]));
        assert!(fits(
            &headers(&[]),
            &headers(&[]),
            &headers(&[("x-v", "1")])
        ));
        let everything = headers(&[("vary", "a, *")]);
        assert!(!fits(&everything, &headers(&[]), &headers(&[])));
    }

    /// A `Vary` with thousands of names keeps only the headers that the request had.
    #[test]
    fn a_long_vary_costs_little() {
        let names: Vec<String> = (0..20_000).map(|n| format!("x-{n}")).collect();
        let varies = headers(&[("vary", &names.join(","))]);
        let sent = headers(&[("x-19999", "1"), ("accept", "a")]);
        assert_eq!(varied(&varies, &sent), headers(&[("x-19999", "1")]));
    }
}
