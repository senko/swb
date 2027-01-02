//! [`CachingFetcher`]: requests through the HTTP cache. This is Fetch's "HTTP-network-or-cache
//! fetch" with the cache modes, the validation and the invalidation.
//!
//! <https://fetch.spec.whatwg.org/#http-network-or-cache-fetch>
//!
//! Measured in Chromium 148 (`tools/probes/http-cache.json`) and followed here:
//!
//! - A request with a condition of its own (`If-None-Match`, ...) goes to the server, and a 304 to
//!   the caller. One with `Cache-Control: no-cache`, `max-age=0` or `Pragma: no-cache` goes to the
//!   server, and its response is stored. Other directives of a request have no effect.
//! - A fresh response answers a `HEAD`, and a 304 to a `HEAD` confirms it; the response to a `HEAD`
//!   is not stored.
//! - A stored response that `Vary` does not fit is replaced, unless the server confirms its `ETag`.
//! - `only-if-cached` never goes to the server: with a header that asks for it (a condition,
//!   `no-cache`) it fails.
//! - `force-cache` takes a stale response, and none that `Vary` does not fit.
//!
//! What is not for the cache goes past it: `Range` requests, event streams, media (they have a
//! cache of blocks, `media/cache.rs`), other schemes than `http:` and `https:`, and requests without
//! a [`CacheKey`].
//!
//! The fetcher can wrap any other one, so that a test can put it before recorded responses.

use std::io::{self, Read};
use std::sync::Arc;

use log::debug;

use crate::budget::Reservation;
use crate::cache::{CacheKey, Flight, HttpCache, Stored, policy};
use crate::cookies::CookieJar;
use crate::error::NetError;
use crate::fetch::{Fetcher, StreamResponse};
use crate::headers::Headers;
use crate::network::request_headers;
use crate::request::{CacheMode, Destination, Method, Request};
use crate::response::Response;
use crate::slow::SlowRules;
use crate::timing::{self, CacheUse};
use crate::websocket::SocketDialer;

/// The headers with which a request sets its own condition.
/// <https://fetch.spec.whatwg.org/#http-network-or-cache-fetch>, step 8.17.
const CONDITIONS: [&str; 5] = [
    "if-modified-since",
    "if-none-match",
    "if-unmodified-since",
    "if-match",
    "if-range",
];

/// A fetcher with an HTTP cache: see the module comment.
#[derive(Debug)]
pub struct CachingFetcher<F> {
    inner: F,
    cache: Arc<HttpCache>,
}

/// What the cache says about a request.
enum Plan {
    /// The cache has no part in it.
    Around,
    /// It changes the resource of the key.
    Unsafe(CacheKey),
    /// The answer.
    Hit(Arc<Stored>),
    /// The server is to answer.
    Ask(Box<Ask>),
}

/// A request to the server whose response the cache may store.
struct Ask {
    request: Request,
    /// The headers that it sends, for `Vary`.
    sent: Headers,
    /// `None` if the response is not to be stored.
    flight: Option<Flight>,
    /// The stored response that a 304 confirms.
    stale: Option<Arc<Stored>>,
    time: u64,
    /// The request is a `HEAD`: only a 304 to it changes the cache.
    head: bool,
    /// The key of a form submission, which changes the resource too.
    changes: Option<CacheKey>,
}

impl<F: Fetcher> CachingFetcher<F> {
    /// `inner` with `cache` before it.
    pub fn new(inner: F, cache: Arc<HttpCache>) -> CachingFetcher<F> {
        CachingFetcher { inner, cache }
    }

    fn plan(&self, request: &Request) -> Result<Plan, NetError> {
        if !matches!(request.url.scheme(), "http" | "https") {
            return Ok(Plan::Around);
        }
        let key = CacheKey::of(request);
        // First, and with no way to the server.
        if request.cache == CacheMode::OnlyIfCached {
            return key
                .and_then(|key| self.only_stored(request, &key))
                .map(Plan::Hit)
                .ok_or_else(|| NetError::NotCached(request.url.clone()));
        }
        Ok(key.map_or(Plan::Around, |key| self.plan_with(request, key)))
    }

    /// The stored response for a request that takes nothing else ([`CacheMode::OnlyIfCached`]),
    /// also if it is stale.
    fn only_stored(&self, request: &Request, key: &CacheKey) -> Option<Arc<Stored>> {
        let asks_server = mode_of(request) != Some(CacheMode::OnlyIfCached)
            || policy::CacheControl::of(&request.headers).no_cache;
        let of_form = request.method == Method::Post && request.submission.is_some();
        if asks_server || !(of_form || is_for_cache(request)) {
            return None;
        }
        let found = self.cache.find(key, &self.ask(request).sent)?;
        found.matches.then_some(found.stored)
    }

    /// The plan for a request with `key` that may go to the server.
    fn plan_with(&self, request: &Request, key: CacheKey) -> Plan {
        let head = request.method == Method::Head;
        if !head && request.method != Method::Get {
            return match request.method {
                Method::Options => Plan::Around,
                // The result of a form for the history: it goes with this submission alone.
                Method::Post if request.submission.is_some() => self.plan_submission(request, key),
                _ => Plan::Unsafe(key),
            };
        }
        if !is_for_cache(request) {
            return Plan::Around;
        }
        let mut ask = self.ask(request);
        let Some(mode) = mode_of(request) else {
            // It has a condition of its own.
            ask.add_mode_headers(request.cache, true);
            return Plan::Ask(Box::new(ask));
        };
        ask.add_mode_headers(mode, false);
        if matches!(mode, CacheMode::NoStore | CacheMode::Reload) {
            if mode == CacheMode::Reload && !head {
                ask.flight = Some(self.cache.begin(key));
            }
            return Plan::Ask(Box::new(ask));
        }
        let found = self.cache.find(&key, &ask.sent);
        let takes = |stored: &Stored| match mode {
            CacheMode::ForceCache => true,
            CacheMode::NoCache => false,
            _ => stored.is_fresh(ask.time),
        };
        if let Some(found) = &found
            && found.matches
            && takes(&found.stored)
        {
            debug!("cache hit {}", request.url);
            return Plan::Hit(Arc::clone(&found.stored));
        }
        if let Some(found) = found {
            ask.validate(&found.stored, found.matches);
        }
        ask.flight = Some(self.cache.begin(key));
        Plan::Ask(Box::new(ask))
    }

    /// The request of a form submission, which always goes to the server.
    fn plan_submission(&self, request: &Request, key: CacheKey) -> Plan {
        let mut ask = self.ask(request);
        ask.add_mode_headers(CacheMode::NoCache, false);
        ask.changes = Some(key.clone());
        ask.flight = Some(self.cache.begin(key));
        Plan::Ask(Box::new(ask))
    }

    fn ask(&self, request: &Request) -> Ask {
        let cookie = request
            .sends_credentials()
            .then(|| self.inner.cookie_jar()?.cookie_header(request))
            .flatten();
        Ask {
            request: request.clone(),
            sent: request_headers(request, cookie),
            flight: None,
            stale: None,
            time: self.cache.now(),
            head: request.method == Method::Head,
            changes: None,
        }
    }

    /// After the response with `status` to a request for `key` that is no `GET` or `HEAD`.
    fn note_unsafe(&self, key: &CacheKey, status: u16) {
        if (200..400).contains(&status) {
            self.cache.invalidate(key);
        }
    }
}

impl<F: Fetcher> Fetcher for CachingFetcher<F> {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        match self.plan(request)? {
            Plan::Around => self.inner.fetch(request),
            Plan::Unsafe(key) => {
                let response = self.inner.fetch(request)?;
                self.note_unsafe(&key, response.status);
                Ok(response)
            }
            Plan::Hit(stored) => Ok(hit(&stored, request)),
            Plan::Ask(ask) => {
                let response = self.inner.fetch(&ask.request)?;
                if let Some(key) = &ask.changes {
                    self.note_unsafe(key, response.status);
                }
                if let Some(stored) = ask.confirmed(&response) {
                    return Ok(answer(&stored, request));
                }
                let wire = timing::seen();
                if wire.damaged {
                    ask.forget();
                } else {
                    let coded = wire.coded.unwrap_or(response.body.len() as u64);
                    ask.store(&response, coded);
                }
                Ok(response)
            }
        }
    }

    /// The body is stored when its reader has read it to the end.
    fn fetch_stream(&self, request: &Request) -> Result<StreamResponse, NetError> {
        match self.plan(request)? {
            Plan::Around => self.inner.fetch_stream(request),
            Plan::Unsafe(key) => {
                let response = self.inner.fetch_stream(request)?;
                self.note_unsafe(&key, response.head.status);
                Ok(response)
            }
            Plan::Hit(stored) => Ok(StreamResponse::buffered(hit(&stored, request))),
            Plan::Ask(ask) => {
                let StreamResponse { head, body } = self.inner.fetch_stream(&ask.request)?;
                if let Some(stored) = ask.confirmed(&head) {
                    return Ok(StreamResponse::buffered(answer(&stored, request)));
                }
                ask.forget();
                if has_no_body(&head) {
                    ask.store(&head, 0);
                    return Ok(StreamResponse { head, body });
                }
                let copy = ask.copy(&head);
                let body = match copy {
                    Some(copy) => Box::new(Copying { body, copy }) as Box<dyn Read + Send>,
                    None => body,
                };
                Ok(StreamResponse { head, body })
            }
        }
    }

    fn cookie_jar(&self) -> Option<&CookieJar> {
        self.inner.cookie_jar()
    }

    fn slow_rules(&self) -> Option<&SlowRules> {
        self.inner.slow_rules()
    }

    fn socket_dialer(&self) -> Option<&SocketDialer> {
        self.inner.socket_dialer()
    }

    fn http_cache(&self) -> Option<&Arc<HttpCache>> {
        Some(&self.cache)
    }
}

/// The stored response as the answer to `request`, without a question to the server.
fn hit(stored: &Stored, request: &Request) -> Response {
    note_cache(CacheUse::Local, stored);
    if let Some(seen) = &request.head_seen {
        seen.note(&request.url, stored.status, &stored.headers);
    }
    answer(stored, request)
}

/// The stored response as the answer to `request`; to a `HEAD` without the body.
fn answer(stored: &Stored, request: &Request) -> Response {
    let mut response = stored.response(request);
    if request.method == Method::Head {
        response.body = crate::Body::default();
    }
    response
}

/// True for a streamed response whose body nobody reads: a redirect, and the statuses without a
/// body. It is stored when its head is there.
fn has_no_body(head: &Response) -> bool {
    head.status == 204 || (head.is_redirect() && head.headers.contains("location"))
}

/// Notes for the timing of the request that the body is that of `stored`.
fn note_cache(used: CacheUse, stored: &Stored) {
    timing::note(|wire| {
        wire.cache = used;
        wire.set_coded(stored.coded);
    });
}

/// True for a `GET` or a `HEAD` whose response the cache can have.
fn is_for_cache(request: &Request) -> bool {
    matches!(request.method, Method::Get | Method::Head)
        && request.body.is_none()
        && !request.event_stream
        && !request.headers.contains("range")
        && !matches!(request.destination, Destination::Video | Destination::Audio)
}

/// The cache mode of `request`, with what its headers say; `None` if it has a condition of its
/// own.
fn mode_of(request: &Request) -> Option<CacheMode> {
    if CONDITIONS.iter().any(|name| request.headers.contains(name)) {
        return None;
    }
    let control = policy::CacheControl::of(&request.headers);
    Some(match request.cache {
        CacheMode::Default | CacheMode::ForceCache | CacheMode::NoCache if control.no_cache => {
            CacheMode::Reload
        }
        CacheMode::Default | CacheMode::ForceCache if control.max_age == Some(0) => {
            CacheMode::NoCache
        }
        mode => mode,
    })
}

impl Ask {
    fn add_header(&mut self, name: &str, value: &str) {
        if !self.request.headers.contains(name) {
            self.request.headers.append(name, value);
        }
    }

    /// Tells the caches on the way what `mode` wants. `own`: the request has a condition of its own.
    fn add_mode_headers(&mut self, mode: CacheMode, own: bool) {
        // The caller's headers ask for it already, alone.
        let control = policy::CacheControl::of(&self.request.headers);
        let asked = !matches!(self.request.cache, CacheMode::NoStore | CacheMode::Reload)
            && (control.no_cache || control.max_age == Some(0));
        if asked {
            return;
        }
        match mode {
            CacheMode::NoStore | CacheMode::Reload => {
                self.add_header("pragma", "no-cache");
                self.add_header("cache-control", "no-cache");
            }
            CacheMode::NoCache => self.add_header("cache-control", "max-age=0"),
            CacheMode::Default if own => self.add_header("cache-control", "max-age=0"),
            CacheMode::Default | CacheMode::ForceCache | CacheMode::OnlyIfCached => {}
        }
    }

    /// Asks whether `stored` is still valid. If it is the response for other headers
    /// (`matches` false), only its tag can tell: a time says nothing about which one it is.
    fn validate(&mut self, stored: &Arc<Stored>, matches: bool) {
        for (field, condition) in [
            ("etag", "if-none-match"),
            ("last-modified", "if-modified-since"),
        ] {
            if field == "last-modified" && !matches {
                continue;
            }
            if let Some(value) = stored.headers.get(field).filter(|v| !v.is_empty()) {
                self.request.headers.append(condition, value);
                self.stale = Some(Arc::clone(stored));
            }
        }
    }

    /// The stored response, if `response` is the 304 that confirms it: with the new headers, and
    /// stored again.
    fn confirmed(&self, response: &Response) -> Option<Arc<Stored>> {
        let stale = self.stale.as_ref().filter(|_| response.status == 304)?;
        debug!("cache entry confirmed {}", self.request.url);
        let mut stored = Stored::clone(stale);
        policy::update(&mut stored.headers, &response.headers);
        stored.request_time = self.time;
        stored.varied = policy::varied(&stored.headers, &self.sent);
        let stored = Arc::new(match &self.flight {
            Some(flight) => Stored {
                response_time: flight.cache().now(),
                ..stored
            },
            None => stored,
        });
        note_cache(CacheUse::Validated, &stored);
        // What the 304 itself says about storing counts.
        if let Some(flight) = &self.flight {
            if policy::may_store(stored.status, &stored.headers) {
                flight.store(Arc::clone(&stored));
            } else {
                flight.forget();
            }
        }
        Some(stored)
    }

    /// Stores `response`, or forgets the old one.
    fn store(&self, response: &Response, coded: u64) {
        let Some(flight) = self.flight.as_ref().filter(|_| !self.head) else {
            return;
        };
        // The history keeps no form for a document that came after a redirect.
        let unused = self.changes.is_some() && response.is_redirect();
        if unused || !policy::may_store(response.status, &response.headers) {
            flight.forget();
            return;
        }
        flight.store(Arc::new(Stored {
            status: response.status,
            headers: policy::stored_headers(&response.headers),
            body: response.body.clone(),
            coded,
            request_time: self.time,
            response_time: flight.cache().now(),
            varied: policy::varied(&response.headers, &self.sent),
        }));
    }

    /// Another response than the stored one came.
    fn forget(&self) {
        if let Some(flight) = self.flight.as_ref().filter(|_| !self.head) {
            flight.forget();
        }
    }

    /// Where the body of the streamed response `head` is copied to; `None` if it is not for the
    /// cache.
    fn copy(self: Box<Self>, head: &Response) -> Option<Copy> {
        let cache = self.flight.as_ref().filter(|_| !self.head)?.cache();
        let length = head
            .headers
            .get("content-length")
            .and_then(|v| v.parse().ok());
        if !policy::may_store(head.status, &head.headers)
            || length.is_some_and(|n: usize| n > cache.largest_body())
        {
            return None;
        }
        let memory = cache.copy_memory()?;
        Some(Copy {
            read: Vec::new(),
            coded: timing::seen().counter,
            target: Some((self, head.clone(), memory)),
        })
    }
}

/// The copy of a body that is read in parts.
struct Copy {
    read: Vec<u8>,
    /// Counts the bytes as sent.
    coded: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// `None` when the body cannot go to the cache (any more).
    target: Option<(Box<Ask>, Response, Arc<Reservation>)>,
}

impl Copy {
    /// The body has `part` next.
    fn add(&mut self, part: &[u8]) {
        let Some((ask, _, memory)) = &self.target else {
            return;
        };
        let length = self.read.len() + part.len();
        let largest = ask.flight.as_ref().map_or(0, |f| f.cache().largest_body());
        let room = self.read.capacity();
        if length > room {
            // The memory counts what the copy has room for: twice as much, or what it needs.
            let doubled = room.saturating_mul(2).min(largest).max(length);
            let room = [doubled, length]
                .into_iter()
                .find(|&room| length <= largest && memory.set_response(room));
            let Some(room) = room else {
                self.stop();
                return;
            };
            self.read.reserve_exact(room - self.read.len());
        }
        self.read.extend_from_slice(part);
    }

    /// The body ended.
    fn finish(&mut self) {
        if let Some((ask, mut head, _memory)) = self.target.take() {
            let mut read = std::mem::take(&mut self.read);
            read.shrink_to_fit();
            head.body = read.into();
            let coded = self.coded.as_ref().map_or(head.body.len() as u64, |coded| {
                coded.load(std::sync::atomic::Ordering::Relaxed)
            });
            ask.store(&head, coded);
        }
    }

    fn stop(&mut self) {
        self.target = None;
        self.read = Vec::new();
    }
}

/// A body that goes to the cache when it was read to its end.
struct Copying {
    body: Box<dyn Read + Send>,
    copy: Copy,
}

impl Read for Copying {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let result = self.body.read(buf);
        match &result {
            Ok(0) => self.copy.finish(),
            Ok(n) => self.copy.add(buf.get(..*n).unwrap_or_default()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => self.copy.stop(),
        }
        result
    }
}

#[cfg(test)]
mod tests;
