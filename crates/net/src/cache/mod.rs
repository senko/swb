//! [`HttpCache`]: a private HTTP cache (RFC 9111) in memory (ADR 0084).
//!
//! - It works on one request and its response, below the redirects, the CORS check and the
//!   filters of [`crate::fetch_following_redirects`]: a stored response passes the same checks as
//!   one from the network, for each request. [`CachingFetcher`](crate::CachingFetcher) asks it; the
//!   rules of the RFC are in `policy.rs`.
//! - **Key** ([`CacheKey`]): the site of the top-level document and the site of the frame, the
//!   URL without its fragment, whether the request carries credentials, its `SameSite` context, and
//!   whether it loads the document of a frame. One response for a key; `Vary` counts at the lookup.
//! - **Stored**: whole responses of `GET` requests, decoded, up to [`CacheLimits::entry`], and
//!   the results of form submissions for the history.
//! - **Limits**: the least recently used responses go when the sum of their costs passes
//!   [`CacheLimits::memory`]. Each has a cost besides its body, so many empty ones have a limit too.
//!   An operation costs O(log n).
//! - **Lock**: one, for one look or change of the tables. Bodies are shared ([`Body`]): none is
//!   copied or dropped under the lock.
//! - A page has a cache only if its fetcher has one: that of the window.
//!
//! <https://httpwg.org/specs/rfc9111.html>

mod memory;
pub(crate) mod policy;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use url::Url;

use self::memory::Memory;
use crate::budget::{ByteBudget, Reservation};
use crate::cookies::{SameSiteContext, TimeSource};
use crate::headers::Headers;
use crate::request::{Destination, Request};
use crate::response::{Body, Response};
use crate::site::site_text;

/// The limits of an [`HttpCache`], in bytes.
#[derive(Debug, Clone, Copy)]
pub struct CacheLimits {
    /// The costs of all responses.
    pub memory: usize,
    /// The cost of one response: its body, its headers and its place.
    pub entry: usize,
    /// The copies of all bodies that a page reads in parts, until each is complete.
    pub copies: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        CacheLimits {
            memory: 128 << 20,
            entry: 16 << 20,
            copies: 32 << 20,
        }
    }
}

/// The part of the cache that the requests of a document use, so that no site learns from
/// the cache what the user did on another one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CachePartition {
    /// The site of the top-level document.
    top: Arc<str>,
    /// The site of the document itself, if it is another one.
    frame: Option<Arc<str>>,
}

impl CachePartition {
    /// For a document of the site `own` ([`site_text`]) in a page of the site `top`.
    pub fn new(top: &str, own: &str) -> CachePartition {
        CachePartition {
            top: top.into(),
            frame: (top != own).then(|| own.into()),
        }
    }
}

/// A response in the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) status: u16,
    /// Without `Set-Cookie` ([`policy::stored_headers`]).
    pub(crate) headers: Headers,
    /// Decoded.
    pub(crate) body: Body,
    /// The bytes of the body as sent, for [`crate::Timing`].
    pub(crate) coded: u64,
    /// When the request was sent and when its response came, in seconds since the Unix epoch.
    pub(crate) request_time: u64,
    pub(crate) response_time: u64,
    /// See [`policy::varied`].
    pub(crate) varied: Headers,
}

impl Stored {
    /// True if the response may answer at `now` without a question to the server.
    pub(crate) fn is_fresh(&self, now: u64) -> bool {
        let lifetime = policy::lifetime(self.status, &self.headers, self.response_time);
        lifetime > policy::age(&self.headers, self.request_time, self.response_time, now)
    }

    /// The response for `request`.
    pub(crate) fn response(&self, request: &Request) -> Response {
        Response {
            url: request.url.clone(),
            status: self.status,
            headers: self.headers.clone(),
            body: self.body.clone(),
            redirected: false,
        }
    }

    /// The memory that it takes, with its place in the tables: an estimate that is too large
    /// for short headers.
    fn cost(&self, url: &Url) -> usize {
        let headers: usize = self
            .headers
            .iter()
            .chain(self.varied.iter())
            .map(|(n, v)| n.len() + v.len() + 96)
            .sum();
        self.body.len() + headers + 2 * url.as_str().len() + 768
    }
}

/// What several responses for one URL have in common: a change of the resource removes them
/// together.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Resource {
    partition: CachePartition,
    /// Without the fragment.
    url: Url,
    /// The form submission that made the response ([`Request::submission`]).
    submission: Option<u64>,
}

/// What separates the responses of a [`Resource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Variant {
    credentials: bool,
    /// Which `SameSite` cookies the request may carry: a document that another site asks for gets
    /// no response that `SameSite=Strict` cookies made.
    context: SameSiteContext,
    /// The document of a frame.
    frame_document: bool,
}

/// The place of a response in the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheKey {
    resource: Arc<Resource>,
    variant: Variant,
}

impl CacheKey {
    /// The key of `request`; `None` if it has no place in the cache: its document has an opaque
    /// origin, or the browser itself asks.
    pub(crate) fn of(request: &Request) -> Option<CacheKey> {
        let own = || site_text(&request.url.origin());
        let partition = match request.destination {
            // A document is the one that its requests have in common.
            Destination::Document => {
                let site = own()?;
                CachePartition::new(&site, &site)
            }
            Destination::IFrame => CachePartition::new(&request.partition.as_ref()?.top, &own()?),
            _ => request.partition.clone()?,
        };
        let mut url = request.url.clone();
        url.set_fragment(None);
        Some(CacheKey {
            resource: Arc::new(Resource {
                partition,
                url,
                submission: request.submission,
            }),
            variant: Variant {
                credentials: request.sends_credentials(),
                context: SameSiteContext::of(request),
                frame_document: request.destination == Destination::IFrame,
            },
        })
    }
}

/// What the cache has for a request.
pub(crate) struct Found {
    pub(crate) stored: Arc<Stored>,
    /// The request has the headers that `Vary` names as the stored one had them. Else only the
    /// server can say that the response fits.
    pub(crate) matches: bool,
}

/// A request in flight whose response can go to the cache. It notices when another request
/// changes the resource: its own response then may be the old one.
pub(crate) struct Flight {
    cache: Arc<HttpCache>,
    key: CacheKey,
    /// The number of changes of the resource at the start.
    changes: u64,
}

impl Flight {
    /// Stores `stored` in the place of what was there, unless the resource changed meanwhile
    /// or a later request was faster.
    pub(crate) fn store(&self, stored: Arc<Stored>) {
        let cache = &self.cache;
        let cost = stored.cost(&self.key.resource.url);
        if cost > cache.limits.entry {
            self.forget();
            return;
        }
        // What goes is dropped after the lock.
        let _gone = {
            let mut memory = cache.memory();
            if memory.changes_of(&self.key.resource) != self.changes {
                return;
            }
            memory.insert(&self.key, stored, cost)
        };
    }

    /// Another response than the stored one came, and it may not be stored.
    pub(crate) fn forget(&self) {
        let _gone = self.cache.memory().remove(&self.key);
    }

    /// The cache.
    pub(crate) fn cache(&self) -> &Arc<HttpCache> {
        &self.cache
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.cache.memory().end_flight(&self.key.resource);
    }
}

/// The cache: see the module comment. Several threads can use it.
pub struct HttpCache {
    limits: CacheLimits,
    memory: Mutex<Memory>,
    /// See [`CacheLimits::copies`].
    copies: Arc<ByteBudget>,
    time: Option<TimeSource>,
}

impl HttpCache {
    /// An empty cache.
    pub fn new(limits: CacheLimits) -> HttpCache {
        HttpCache {
            limits,
            memory: Mutex::new(Memory::new(limits.memory)),
            copies: ByteBudget::new(limits.copies),
            time: None,
        }
    }

    /// The cache with another clock (seconds since the Unix epoch).
    #[must_use]
    pub fn with_time_source(mut self, time: TimeSource) -> HttpCache {
        self.time = Some(time);
        self
    }

    /// Now, in seconds since the Unix epoch.
    pub(crate) fn now(&self) -> u64 {
        match &self.time {
            Some(time) => u64::try_from(time()).unwrap_or(0),
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.as_secs()),
        }
    }

    /// The memory for the copy of a body that is read in parts.
    pub(crate) fn copy_memory(&self) -> Option<Arc<Reservation>> {
        Reservation::new(&self.copies, 0)
    }

    /// More bytes than any body that is stored.
    pub(crate) fn largest_body(&self) -> usize {
        self.limits.entry
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stored response for a request with `key` that sends the headers `sent`; its freshness
    /// is the caller's to check.
    pub(crate) fn find(&self, key: &CacheKey, sent: &Headers) -> Option<Found> {
        let stored = self.memory().get(key)?;
        let matches = policy::fits(&stored.headers, &stored.varied, sent);
        Some(Found { stored, matches })
    }

    /// A request for `key` starts.
    pub(crate) fn begin(self: &Arc<Self>, key: CacheKey) -> Flight {
        let changes = self.memory().begin_flight(&key.resource);
        Flight {
            cache: Arc::clone(self),
            key,
            changes,
        }
    }

    /// A request changed the resource of `key`: all its responses in the partition go, and
    /// those in flight are not stored.
    ///
    /// <https://httpwg.org/specs/rfc9111.html#invalidation>
    pub(crate) fn invalidate(&self, key: &CacheKey) {
        let resource = Resource {
            submission: None,
            ..Resource::clone(&key.resource)
        };
        let _gone = self.memory().invalidate(&resource);
    }

    /// The number of responses and the sum of their costs.
    pub fn usage(&self) -> (usize, usize) {
        self.memory().size()
    }
}

impl fmt::Debug for HttpCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (entries, bytes) = self.usage();
        f.debug_struct("HttpCache")
            .field("limits", &self.limits)
            .field("entries", &entries)
            .field("bytes", &bytes)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
