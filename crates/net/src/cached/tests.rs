//! Tests of the requests through the HTTP cache. The expected numbers of requests and their headers
//! are those of Chromium 148 (`tools/probes/http-cache.json`); the whole file of cases runs in
//! `crates/automation/tests/http_cache_probe.rs`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use url::{Origin, Url};

use super::*;
use crate::cache::{CacheLimits, CachePartition};
use crate::request::{CredentialsMode, RequestMode};
use crate::test_server::{Route, TestServer};
use crate::{HeadSeen, NetworkFetcher, OnArrival};

/// 2026-01-01 00:00:00 UTC.
const START: i64 = 1_767_225_600;

/// A server: from a request and the number of the requests before it to a response.
type Answer = Box<dyn Fn(&Request, usize) -> Response + Send + Sync>;

struct Server {
    answer: Answer,
    seen: Mutex<Vec<Request>>,
    count: AtomicUsize,
    jar: CookieJar,
}

impl Fetcher for Server {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        self.seen.lock().unwrap().push(request.clone());
        let before = self.count.fetch_add(1, Ordering::SeqCst);
        let response = (self.answer)(request, before);
        if request.sends_credentials() {
            self.jar.store_response_cookies(request, &response.headers);
        }
        Ok(response)
    }

    fn cookie_jar(&self) -> Option<&CookieJar> {
        Some(&self.jar)
    }
}

struct Site {
    fetcher: CachingFetcher<Server>,
    /// Seconds since the start.
    clock: Arc<AtomicI64>,
}

fn respond(status: u16, headers: &[(&str, &str)], body: &str) -> Response {
    Response {
        url: Url::parse("http://x/").unwrap(),
        status,
        headers: headers.iter().copied().collect(),
        body: body.as_bytes().to_vec().into(),
        redirected: false,
    }
}

fn site(answer: impl Fn(&Request, usize) -> Response + Send + Sync + 'static) -> Site {
    let clock = Arc::new(AtomicI64::new(0));
    let time = Arc::clone(&clock);
    let time: crate::TimeSource = Arc::new(move || START + time.load(Ordering::SeqCst));
    let cache = HttpCache::new(CacheLimits::default()).with_time_source(time);
    let server = Server {
        answer: Box::new(answer),
        seen: Mutex::default(),
        count: AtomicUsize::new(0),
        jar: CookieJar::new(),
    };
    Site {
        fetcher: CachingFetcher::new(server, Arc::new(cache)),
        clock,
    }
}

/// A site that answers with status 200, `headers` and the number of the request, or with a 304
/// (that has `X-New` and `Set-Cookie`) if the request has the tag `"t"`.
fn plain(headers: List) -> Site {
    site(move |request, before| {
        if request.headers.get("if-none-match") == Some("\"t\"") {
            return respond(304, &[("X-New", "1"), ("Set-Cookie", "v=1")], "");
        }
        respond(200, headers, &format!("{}", before + 1))
    })
}

/// Response headers.
type List = &'static [(&'static str, &'static str)];

const FRESH: (&str, &str) = ("Cache-Control", "max-age=100");
const TAG: (&str, &str) = ("ETag", "\"t\"");

fn origin(text: &str) -> Origin {
    Url::parse(text).unwrap().origin()
}

fn request_for(path: &str) -> Request {
    let url = Url::parse(&format!("http://a.test{path}")).unwrap();
    let mut request =
        Request::get(url, Destination::Other).with_initiator(Some(origin("http://a.test/")));
    request.mode = RequestMode::Cors;
    request.partition = Some(CachePartition::new("http://a.test", "http://a.test"));
    request
}

impl Site {
    fn with(&self, change: impl FnOnce(&mut Request)) -> Result<Response, NetError> {
        let mut request = request_for("/x");
        change(&mut request);
        self.fetcher.fetch(&request)
    }

    /// The body, and the number of requests to the server.
    fn get(&self, change: impl FnOnce(&mut Request)) -> (String, usize) {
        self.heads();
        let body = match self.with(change) {
            Ok(response) => String::from_utf8(response.body.to_vec()).unwrap(),
            Err(error) => format!("{error:?}"),
        };
        (body, self.heads().len())
    }

    fn plain(&self) -> (String, usize) {
        self.get(|_| {})
    }

    fn mode(&self, mode: CacheMode) -> (String, usize) {
        self.get(|request| request.cache = mode)
    }

    /// The headers of the requests since the last call.
    fn heads(&self) -> Vec<Headers> {
        let seen = std::mem::take(&mut *self.fetcher.inner.seen.lock().unwrap());
        seen.into_iter().map(|request| request.headers).collect()
    }

    fn wait(&self, seconds: i64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
    }

    fn stored(&self) -> usize {
        self.fetcher.cache.usage().0
    }
}

fn is(body: &str, requests: usize) -> (String, usize) {
    (body.to_owned(), requests)
}

#[test]
fn a_fresh_response_answers_until_it_is_stale() {
    let site = plain(&[FRESH, TAG, ("X-Old", "1")]);
    assert_eq!(site.plain(), is("1", 1));
    site.wait(99);
    assert_eq!(site.plain(), is("1", 0));
    site.wait(1);
    // A 304 brings new headers and a new time.
    let confirmed = site.with(|_| {}).unwrap();
    assert_eq!((confirmed.status, &*confirmed.body), (200, &b"1"[..]));
    let value = |name| confirmed.headers.get(name);
    assert_eq!((value("x-new"), value("x-old")), (Some("1"), Some("1")));
    assert!(!confirmed.headers.contains("set-cookie"));
    let heads = site.heads();
    let sent: Vec<_> = heads[0].iter().collect();
    assert_eq!(sent, [("if-none-match", "\"t\"")]);
    site.wait(99);
    assert_eq!(site.plain(), is("1", 0));
}

/// The bodies of the answers are one.
#[test]
fn a_hit_does_not_copy_the_body() {
    let site = plain(&[FRESH]);
    let first = site.with(|_| {}).unwrap().body;
    let second = site.with(|_| {}).unwrap().body;
    assert_eq!(first.as_ptr(), second.as_ptr());
}

/// What the server says is taken literally, also if it is absurd.
#[test]
fn absurd_times() {
    const CASES: [(List, bool); 5] = [
        (&[FRESH, ("Age", "18446744073709551616")], false),
        (&[FRESH, ("Age", "-1")], true),
        (&[FRESH, ("Date", "Thu, 01 Jan 1601 00:00:00 GMT")], false),
        (&[FRESH, ("Date", "Fri, 31 Dec 9999 23:59:59 GMT")], true),
        (
            &[
                ("Cache-Control", "max-age=99999999999999999999"),
                ("Age", "9"),
            ],
            true,
        ),
    ];
    for (headers, hit) in CASES {
        let site = plain(headers);
        site.plain();
        assert_eq!(site.plain().1, usize::from(!hit), "{headers:?}");
    }
    // The clock of the machine goes back: nothing is older than it was.
    let site = plain(&[FRESH]);
    site.plain();
    site.wait(-5000);
    assert_eq!(site.plain(), is("1", 0));
}

#[test]
fn the_cache_modes() {
    let site = plain(&[FRESH, TAG]);
    let (error, requests) = site.mode(CacheMode::OnlyIfCached);
    assert!(error.starts_with("NotCached") && requests == 0, "{error}");
    // `no-store` neither reads nor writes.
    assert_eq!(site.mode(CacheMode::NoStore).1, 1);
    assert_eq!((site.stored(), site.plain().1), (0, 1));
    assert_eq!(site.mode(CacheMode::NoStore).1, 1);
    let sent = |mode| {
        site.with(|request| request.cache = mode).unwrap();
        let headers = site.heads().remove(0);
        let sent: Vec<String> = headers.iter().map(|(n, v)| format!("{n}: {v}")).collect();
        sent.join(", ")
    };
    // `reload` asks without a condition, `no-cache` with one.
    assert_eq!(
        sent(CacheMode::Reload),
        "pragma: no-cache, cache-control: no-cache"
    );
    assert_eq!(
        sent(CacheMode::NoCache),
        "cache-control: max-age=0, if-none-match: \"t\""
    );
    // The others take a stale response too.
    site.wait(1000);
    let stale = site.mode(CacheMode::ForceCache);
    assert_eq!(stale.1, 0);
    assert_eq!(site.mode(CacheMode::OnlyIfCached), stale);
}

/// What a case changes in its request.
type Change = Box<dyn Fn(&mut Request)>;

/// A request that takes only a stored response never asks the server.
#[test]
fn only_if_cached_stays_in_the_cache() {
    let site = plain(&[FRESH, TAG]);
    let ask = |change: &dyn Fn(&mut Request)| {
        let (body, requests) = site.get(|r| {
            r.cache = CacheMode::OnlyIfCached;
            change(r);
        });
        assert_eq!(requests, 0);
        body
    };
    let header = |name: &'static str, value: &'static str| {
        move |r: &mut Request| r.headers.append(name, value)
    };
    let changes: [(Change, bool); 15] = [
        (Box::new(|_| {}), true),
        (Box::new(header("X-Other", "1")), true),
        (Box::new(header("Cache-Control", "max-age=0")), true),
        (Box::new(header("Cache-Control", "no-cache")), false),
        (Box::new(header("Pragma", "no-cache")), false),
        (Box::new(header("If-None-Match", "\"z\"")), false),
        (Box::new(header("If-Modified-Since", "x")), false),
        (Box::new(header("If-Match", "\"t\"")), false),
        (Box::new(header("If-Unmodified-Since", "x")), false),
        (Box::new(header("If-Range", "\"t\"")), false),
        (Box::new(header("Range", "bytes=0-")), false),
        (Box::new(|r| r.method = Method::Post), false),
        (Box::new(|r| r.method = Method::Options), false),
        (Box::new(|r| r.event_stream = true), false),
        (Box::new(|r| r.partition = None), false),
    ];
    for (change, _) in &changes {
        assert!(ask(change).starts_with("NotCached"));
    }
    site.plain();
    site.wait(1000);
    for (at, (change, found)) in changes.iter().enumerate() {
        assert_eq!(ask(change) == "1", *found, "{at}");
    }
}

/// A response without a lifetime is stored, but answers only those who take a stale one.
#[test]
fn a_response_that_says_nothing_is_not_fresh() {
    let site = plain(&[]);
    site.plain();
    assert_eq!(site.plain(), is("2", 1));
    assert_eq!(site.mode(CacheMode::ForceCache), is("2", 0));
    let site = plain(&[("Cache-Control", "no-store")]);
    site.plain();
    assert_eq!(site.mode(CacheMode::ForceCache), is("2", 1));
    assert_eq!(site.stored(), 0);
}

#[test]
fn the_headers_of_the_caller_count() {
    for (name, value, body, requests, after) in [
        // Its own condition: the 304 is its answer, and nothing is stored.
        ("If-None-Match", "\"t\"", "", 1, "1"),
        ("If-None-Match", "\"z\"", "2", 1, "1"),
        ("Cache-Control", "no-cache", "2", 1, "2"),
        ("Cache-Control", "max-age=0", "1", 1, "1"),
        ("Pragma", "no-cache", "2", 1, "2"),
        ("Cache-Control", "no-store", "1", 0, "1"),
        ("Cache-Control", "max-age=5", "1", 0, "1"),
        ("Range", "bytes=0-1", "2", 1, "1"),
        ("X-Other", "1", "1", 0, "1"),
        ("Authorization", "x", "1", 0, "1"),
    ] {
        let site = plain(&[FRESH, TAG]);
        site.plain();
        let got = site.get(|r| r.headers.append(name, value));
        assert_eq!(got, is(body, requests), "{name}: {value}");
        assert_eq!(site.plain(), is(after, 0), "{name}: {value}");
    }
}

#[test]
fn vary_keeps_one_response() {
    let send = |site: &Site, value: &str| site.get(|r| r.headers.append("X-V", value));
    let site = plain(&[FRESH, ("Vary", "X-V")]);
    assert_eq!(send(&site, "1"), is("1", 1));
    assert_eq!(send(&site, "1"), is("1", 0));
    assert_eq!(send(&site, "2"), is("2", 1));
    assert_eq!(send(&site, "1"), is("3", 1));
    let other = site.get(|r| {
        r.headers.append("X-V", "2");
        r.cache = CacheMode::ForceCache;
    });
    assert_eq!(other, is("4", 1));
    // Only the tag can say that the response is the one for other headers.
    let site = plain(&[
        FRESH,
        ("Vary", "X-V"),
        TAG,
        ("Last-Modified", "Thu, 01 Jan 2026 00:00:00 GMT"),
    ]);
    send(&site, "1");
    assert_eq!(send(&site, "2"), is("1", 1));
    assert_eq!(send(&site, "2"), is("1", 0));
    site.with(|r| r.headers.append("X-V", "3")).unwrap();
    assert!(!site.heads()[0].contains("if-modified-since"));
}

#[test]
fn unsafe_methods_remove_the_response() {
    for (method, status, asks) in [
        (Method::Post, 200, 1),
        (Method::Post, 302, 1),
        (Method::Put, 204, 1),
        (Method::Other("FOO".into()), 200, 1),
        (Method::Post, 404, 0),
        (Method::Delete, 500, 0),
        (Method::Options, 200, 0),
        (Method::Head, 200, 0),
    ] {
        let site = site(move |request, before| {
            let reads = request.method == Method::Get;
            respond(
                if reads { 200 } else { status },
                &[FRESH],
                &before.to_string(),
            )
        });
        site.plain();
        site.with(|r| r.method = method.clone()).unwrap();
        assert_eq!(site.plain().1, asks, "{method} {status}");
    }
}

/// The response of a request during which another one changed the resource is not stored.
#[test]
fn a_change_during_a_request() {
    let site = Arc::new_cyclic(|this: &std::sync::Weak<Site>| {
        let this = this.clone();
        site(move |request, before| {
            if request.method == Method::Get && before == 0 {
                let site = this.upgrade().unwrap();
                site.with(|r| r.method = Method::Post).unwrap();
            }
            respond(200, &[FRESH], &before.to_string())
        })
    });
    assert_eq!(site.plain(), is("0", 2));
    assert_eq!(site.stored(), 0);
    assert_eq!(site.plain().1, 1);
    assert_eq!(site.plain().1, 0);
}

#[test]
fn a_head_request_is_answered_but_not_stored() {
    let site = plain(&[FRESH]);
    let head = || {
        site.heads();
        let response = site.with(|r| r.method = Method::Head).unwrap();
        (site.heads().len(), response.body.len())
    };
    assert_eq!((head().0, head().0, site.stored()), (1, 1, 0));
    site.plain();
    assert_eq!(head(), (0, 0));
    assert_eq!(site.plain().1, 0);
    // A stale response is validated.
    let site = plain(&[FRESH, TAG]);
    site.plain();
    site.wait(200);
    let response = site.with(|r| r.method = Method::Head).unwrap();
    assert_eq!((response.status, response.body.len()), (200, 0));
    assert_eq!(site.plain(), is("1", 0));
}

#[test]
fn redirects_are_stored() {
    const LOCATION: (&str, &str) = ("Location", "/y");
    const CASES: [(u16, List, usize); 4] = [
        (301, &[LOCATION], 1),
        (308, &[LOCATION], 1),
        (302, &[LOCATION], 2),
        (302, &[LOCATION, FRESH], 1),
    ];
    for (status, headers, requests) in CASES {
        let site = site(move |_, _| respond(status, headers, ""));
        for _ in 0..2 {
            let response = site.with(|_| {}).unwrap();
            assert_eq!(response.headers.get("location"), Some("/y"));
        }
        assert_eq!(site.heads().len(), requests, "{status}");
    }
    // Nobody reads the body of a redirect, so a streamed one is stored with its head.
    for (status, stored) in [(301, 1), (204, 1), (200, 0)] {
        let site = site(move |_, _| respond(status, &[LOCATION], "x"));
        drop(site.fetcher.fetch_stream(&request_for("/x")).unwrap());
        assert_eq!(site.stored(), stored, "{status}");
    }
    // A loop of stored redirects ends without a request.
    let site = site(move |_, _| respond(301, &[("Location", "/x")], ""));
    for requests in [1, 0] {
        let result = crate::fetch_following_redirects(&site.fetcher, request_for("/x"));
        assert!(matches!(result, Err(NetError::TooManyRedirects(_))));
        assert_eq!(site.heads().len(), requests);
    }
}

/// A request with credentials and one without never share a response. A stored cookie is not set
/// again.
#[test]
fn credentials_and_cookies() {
    let omit = |r: &mut Request| r.credentials = CredentialsMode::Omit;
    let site = plain(&[FRESH, ("Set-Cookie", "a=1")]);
    assert_eq!(site.plain(), is("1", 1));
    assert_eq!(site.get(omit), is("2", 1));
    assert_eq!((site.plain(), site.get(omit)), (is("1", 0), is("2", 0)));
    let jar = site.fetcher.cookie_jar().unwrap();
    let request = request_for("/x");
    assert_eq!(jar.cookie_header(&request).as_deref(), Some("a=1"));
    jar.clear();
    let response = site.with(|_| {}).unwrap();
    assert!(!response.headers.contains("set-cookie"));
    assert_eq!(jar.cookie_header(&request), None);
}

#[test]
fn vary_on_a_cookie() {
    let site = plain(&[FRESH, ("Vary", "Cookie")]);
    let jar = site.fetcher.cookie_jar().unwrap();
    let url = Url::parse("http://a.test/").unwrap();
    for (cookie, requests) in [("a=1", 1), ("a=1", 0), ("a=2", 1), ("a=2", 0)] {
        jar.set_script_cookie(&url, cookie);
        assert_eq!(site.plain().1, requests, "{cookie}");
    }
}

/// What one top-level site loaded is not there for another one, nor for a frame of another
/// site; a document without a site uses no cache.
#[test]
fn partitions() {
    let site = plain(&[FRESH]);
    let ask = |top: &str, own: &str| {
        let partition = Some(CachePartition::new(top, own));
        site.get(|r| r.partition = partition).1
    };
    let (a, b) = ("http://a.test", "http://b.test");
    for (top, own) in [(a, a), (a, b), (b, a), (b, b)] {
        assert_eq!((ask(top, own), ask(top, own)), (1, 0), "{top} {own}");
    }
    for _ in 0..2 {
        assert_eq!(site.get(|r| r.partition = None).1, 1);
    }
    // A frame of the top-level site below one of another site has no `SameSite` cookies.
    let below = |r: &mut Request| r.site_for_cookies = Some(Origin::new_opaque());
    assert_eq!((site.get(below).1, site.get(below).1), (1, 0));
    // The fragment is not a part of the key.
    assert_eq!(site.get(|r| r.url.set_fragment(Some("z"))).1, 0);
}

/// The documents: a top-level one has the partition of its own site, that of a frame is apart
/// from the other requests, and one that another site asks for (without `SameSite=Strict`
/// cookies) gets no response of the site's own requests.
#[test]
fn documents() {
    let site = plain(&[FRESH]);
    let ask = |destination, initiator: Option<&str>| {
        let initiator = initiator.map(origin);
        site.get(|r| {
            r.destination = destination;
            r.initiator = initiator;
            if destination == Destination::Document {
                r.partition = None;
            }
        })
        .1
    };
    let (own, other) = (Some("http://a.test/"), Some("http://other.test/"));
    site.plain();
    // The user's navigation counts as the site's own.
    for initiator in [None, own] {
        assert_eq!(ask(Destination::Document, initiator), 0, "{initiator:?}");
    }
    assert_eq!(ask(Destination::IFrame, own), 1);
    for destination in [Destination::Document, Destination::IFrame] {
        assert_eq!((ask(destination, other), ask(destination, other)), (1, 0));
    }
    assert_eq!(ask(Destination::IFrame, own), 0);
    // A change of the resource removes all of them.
    assert_eq!(site.stored(), 4);
    site.with(|r| r.method = Method::Post).unwrap();
    assert_eq!(site.stored(), 0);
}

#[test]
fn what_goes_around_the_cache() {
    let site = plain(&[FRESH]);
    site.plain();
    let changes: [&dyn Fn(&mut Request); 4] = [
        &|r| r.destination = Destination::Video,
        &|r| r.destination = Destination::Audio,
        &|r| r.event_stream = true,
        &|r| r.headers.append("Range", "bytes=0-"),
    ];
    for change in changes {
        assert_eq!(site.get(change).1, 1);
        let only = site.get(|r| {
            change(r);
            r.cache = CacheMode::OnlyIfCached;
        });
        assert_eq!(only.1, 0);
    }
    assert_eq!(site.stored(), 1);
    for url in ["data:,a", "about:blank", "file:///x"] {
        let request = Request {
            url: Url::parse(url).unwrap(),
            ..request_for("/")
        };
        site.fetcher.fetch(&request).unwrap();
    }
    assert_eq!((site.stored(), site.heads().len()), (1, 3));
}

/// The result of a form is there for the history alone.
#[test]
fn form_submissions() {
    let site = plain(&[FRESH]);
    site.plain();
    let post = |submission, mode| {
        site.get(|r| {
            r.method = Method::Post;
            r.body = Some(b"a=1".to_vec());
            r.destination = Destination::Document;
            r.submission = submission;
            r.cache = mode;
        })
    };
    assert_eq!(post(Some(7), CacheMode::Default), is("2", 1));
    // It changed the resource, and it is not the response to a `GET`.
    assert_eq!(site.plain().1, 1);
    assert_eq!(post(Some(7), CacheMode::OnlyIfCached), is("2", 0));
    for submission in [Some(8), None] {
        let (error, requests) = post(submission, CacheMode::OnlyIfCached);
        assert!(error.starts_with("NotCached") && requests == 0);
    }
    // A reload sends the form again.
    assert_eq!(post(Some(7), CacheMode::NoCache).1, 1);
}

/// A 304 whose headers make the stored response too large: the caller gets it, the cache forgets it.
#[test]
fn a_304_with_long_headers() {
    let long = "x".repeat(CacheLimits::default().entry);
    let site = site(
        move |request, _| match request.headers.get("if-none-match") {
            Some(_) => respond(304, &[("X-New", &long)], ""),
            None => respond(200, &[FRESH, TAG], "1"),
        },
    );
    assert_eq!(site.plain(), is("1", 1));
    assert_eq!(site.stored(), 1);
    assert_eq!(site.mode(CacheMode::NoCache), is("1", 1));
    assert_eq!(site.stored(), 0);
}

/// A form whose answer is a redirect: the document after it is no result of the form. A normal
/// request finds its response, and an unsafe method removes it. No older response answers the form.
#[test]
fn a_form_with_a_redirect() {
    for (status, method, asks) in [
        (303, Method::Get, 0),
        (302, Method::Get, 0),
        (307, Method::Post, 1),
    ] {
        let site = site(move |request, before| {
            if request.url.path() == "/form" {
                return respond(status, &[("Location", "/x"), FRESH], "");
            }
            respond(200, &[FRESH], &before.to_string())
        });
        assert_eq!(site.plain(), is("0", 1));
        let mut form = request_for("/form");
        form.method = Method::Post;
        form.body = Some(b"a=1".to_vec());
        form.destination = Destination::Document;
        form.submission = Some(7);
        let response = crate::fetch_following_redirects(&site.fetcher, form).unwrap();
        assert_eq!(response.body, b"2", "{status}");
        let seen = std::mem::take(&mut *site.fetcher.inner.seen.lock().unwrap());
        assert_eq!(seen[1].method, method);
        // Neither the redirect nor the document is there for the form.
        assert_eq!(site.stored(), 1 - asks);
        assert_eq!(site.plain().1, asks, "{status}");
        site.with(|r| r.method = Method::Post).unwrap();
        assert_eq!(site.stored(), 0);
    }
}

#[test]
fn a_hit_has_a_head() {
    let site = plain(&[FRESH]);
    site.plain();
    let seen = Arc::new(HeadSeen::default());
    site.with(|r| r.head_seen = Some(Arc::clone(&seen)))
        .unwrap();
    assert_eq!(seen.url(), Some(request_for("/x").url));
}

/// The checks above the cache see the stored headers as they saw the first ones: without
/// `Access-Control-Allow-Origin` a stored response fails, and an opaque one stays opaque.
#[test]
fn a_stored_response_passes_the_cors_check_again() {
    let site = plain(&[FRESH]);
    let send = |mode| {
        let mut request = request_for("/x");
        request.initiator = Some(origin("http://app.test/"));
        request.mode = mode;
        request.credentials = CredentialsMode::Include;
        request.exposed_to_script = true;
        crate::fetch_following_redirects(&site.fetcher, request)
    };
    let opaque = send(RequestMode::NoCors).unwrap();
    assert_eq!((opaque.status, opaque.body.len()), (0, 0));
    assert!(matches!(send(RequestMode::Cors), Err(NetError::Cors(_))));
    assert_eq!(send(RequestMode::NoCors).unwrap().status, 0);
    assert_eq!(site.heads().len(), 1);
}

fn read(response: StreamResponse) -> io::Result<Vec<u8>> {
    let mut body = response.body;
    let mut read = Vec::new();
    body.read_to_end(&mut read).map(|_| read)
}

#[test]
fn a_streamed_body_is_stored_at_its_end() {
    let site = plain(&[FRESH, TAG]);
    let stream = || site.fetcher.fetch_stream(&request_for("/x")).unwrap();
    // A reader that stops early stores nothing.
    drop(stream());
    assert_eq!(site.stored(), 0);
    assert_eq!(read(stream()).unwrap(), b"2");
    assert_eq!(site.heads().len(), 2);
    assert_eq!(read(stream()).unwrap(), b"2");
    assert_eq!((site.plain(), site.heads().len()), (is("2", 0), 0));
    site.wait(200);
    assert_eq!(read(stream()).unwrap(), b"2");
    assert!(site.heads()[0].contains("if-none-match"));
    assert_eq!(read(stream()).unwrap(), b"2");
    assert_eq!(site.heads().len(), 0);
}

/// The copies of the bodies that are read at the same time share a limit.
#[test]
fn many_streamed_bodies() {
    let big = "x".repeat(1 << 20);
    let server = move |_: &Request, _: usize| respond(200, &[FRESH], &big);
    let server = Server {
        answer: Box::new(server),
        seen: Mutex::default(),
        count: AtomicUsize::new(0),
        jar: CookieJar::new(),
    };
    let limits = CacheLimits {
        copies: 3 << 20,
        ..CacheLimits::default()
    };
    let fetcher = CachingFetcher::new(server, Arc::new(HttpCache::new(limits)));
    let mut bodies: Vec<_> = (0..6)
        .map(|n| {
            fetcher
                .fetch_stream(&request_for(&format!("/{n}")))
                .unwrap()
        })
        .collect();
    let mut buffer = vec![0; 1 << 20];
    for response in &mut bodies {
        response.body.read_exact(&mut buffer).unwrap();
    }
    for response in bodies {
        assert_eq!(read(response).unwrap(), [] as [u8; 0]);
    }
    assert_eq!(fetcher.cache.usage().0, 3);
    // The memory is there again.
    read(fetcher.fetch_stream(&request_for("/6")).unwrap()).unwrap();
    assert_eq!(fetcher.cache.usage().0, 4);
}

/// The memory of a copy counts the bytes that it has allocated, and never more than one response
/// may have.
#[test]
fn a_copy_counts_what_it_allocates() {
    let site = plain(&[FRESH]);
    let request = request_for("/x");
    let mut ask = site.fetcher.ask(&request);
    ask.flight = Some(site.fetcher.cache.begin(CacheKey::of(&request).unwrap()));
    let head = respond(200, &[FRESH], "");
    let mut copy = Box::new(ask).copy(&head).unwrap();
    let largest = site.fetcher.cache.largest_body();
    let part = vec![b'x'; 70_001];
    while copy.read.len() + part.len() <= largest {
        copy.add(&part);
        let (_, _, memory) = copy.target.as_ref().unwrap();
        assert_eq!(copy.read.capacity(), memory.bytes());
        assert!(memory.bytes() <= largest);
    }
    copy.add(&part);
    assert!(copy.target.is_none());
    assert_eq!(copy.read.capacity(), 0);
}

/// From a real server: a body that may be only a part is shown, and not stored.
#[test]
fn damaged_bodies_are_not_stored() {
    let fresh = |route: Route| {
        route
            .without_ranges()
            .with_header("Cache-Control", "max-age=100")
    };
    let body = || Route::bytes(vec![b'a'; 50_000]);
    let server = TestServer::start(vec![
        ("/whole", fresh(body())),
        ("/open", fresh(body().without_length())),
        ("/cut", fresh(body().closing_after(20_000, 9))),
        ("/reset", fresh(body().without_length().resetting())),
        (
            "/coded",
            fresh(Route::bytes([&GZIP_A[..], &[0xff; 64]].concat()))
                .with_header("Content-Encoding", "gzip"),
        ),
    ]);
    for (path, stored) in [
        ("/whole", 1),
        ("/open", 1),
        ("/cut", 0),
        ("/reset", 0),
        ("/coded", 0),
    ] {
        for streamed in [false, true] {
            let cache = Arc::new(HttpCache::new(CacheLimits::default()));
            let fetcher = CachingFetcher::new(NetworkFetcher::without_proxy(), Arc::clone(&cache));
            let mut request = Request::get(server.url(path), Destination::Image)
                .with_initiator(Some(server.url("/").origin()));
            request.partition = Some(CachePartition::new("http://127.0.0.1", "http://127.0.0.1"));
            timing::reset();
            if streamed {
                let _ = fetcher.fetch_stream(&request).map(read);
            } else {
                let _ = fetcher.fetch(&request);
            }
            assert_eq!(cache.usage().0, stored, "{path} {streamed}");
        }
    }
}

/// The start of a gzip stream with a stored block of 9 bytes that is not the last one: what comes
/// after it in the test is no valid block.
const GZIP_A: [u8; 24] = [
    0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0, 9, 0, 0xf6, 0xff, b'a', b'a', b'a', b'a', b'a', b'a',
    b'a', b'a', b'a',
];

/// A hit goes through a worker of the loader, as a response of the network does: nothing completes
/// inside the call, and the times say that it came from the cache.
#[test]
fn a_hit_completes_later_and_with_its_timing() {
    let site = plain(&[FRESH]);
    site.plain();
    let request = request_for("/x");
    let loader = crate::Loader::new(Arc::new(site.fetcher), 1, Arc::new(|| {}));
    let (held, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let mut first = Request::get(Url::parse("data:,a").unwrap(), Destination::Other);
    first.on_arrival = Some(OnArrival::new(move |_| {
        let _ = hold.lock().unwrap().recv();
    }));
    loader.start(first);
    loader.start(request);
    assert!(loader.try_recv().is_none());
    drop(held);
    let wait = std::time::Duration::from_secs(60);
    loader.recv_timeout(wait).unwrap();
    let details = loader.recv_timeout(wait).unwrap().timing.unwrap().details;
    let details = details.unwrap();
    assert_eq!(details.cache, CacheUse::Local);
    assert_eq!((details.encoded_size, details.decoded_size), (1, 1));
    assert_eq!(details.protocol, "");
}
