//! `link rel=prefetch`: a request for a file that a later page may need, whose response goes to the
//! HTTP cache (ADR 0084). Without a cache the links do nothing, as before.
//!
//! - A link starts its request when it is inserted, and again when its `rel`, `as` or `href` gets
//!   another value. `media`, `type` and the value of `as` have no effect (measured).
//! - The link gets `load`, also if the response may not be stored, or `error` for a status from 400 and
//!   for a failure. Links for one file in flight share the request. A link that leaves the document
//!   before the answer gets no event.
//! - Departure from Chromium, which starts a prefetch with a low priority: the loader has no
//!   priorities, so the prefetches of a document start after its `load` event, and at most
//!   [`MAX_RUNNING`] at a time. They do not delay that event.
//! - Limits: [`MAX_FILES`] and [`MAX_WAITING_LINKS`] for a document, past which a link gets `error`.
//! - Nothing of the response reaches the document: its body is dropped on the network thread.
//!
//! Measured in Chromium 148 (`tools/probes/http-cache.json`, cases `prefetch-*`).
//!
//! <https://html.spec.whatwg.org/multipage/links.html#link-type-prefetch>

use std::collections::{BTreeMap, BTreeSet};

use swb_dom::{ElementData, NodeId};
use swb_hash::HashMap;
use swb_net::{Destination, NetError, OnArrival, Request, RequestId, Response, Url};

use super::DocumentState;
use super::preload::{Access, link_url};
use crate::resources::Pending;

/// The most prefetches of a document in flight: the page's own loads need the network threads.
const MAX_RUNNING: usize = 2;

/// The most files of a document whose prefetch did not end; a link for another one gets `error`.
const MAX_FILES: usize = 4096;

/// The most links of a document whose events are to come (16,384; another one gets `error`): a
/// quarter of the events that can wait for the scripts, beside the half of the preloads.
const MAX_WAITING_LINKS: usize = super::element_events::MAX_WATCHES / 4;

/// What a request is for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    /// Without the fragment.
    url: Url,
    access: Access,
}

/// A prefetch that did not end. Its number tells its place in the queue.
#[derive(Debug)]
struct Job {
    key: Key,
    /// The links that get its event, in the order in which they came.
    links: BTreeMap<u64, NodeId>,
    /// `None` while it waits for its turn.
    request: Option<RequestId>,
}

#[derive(Debug)]
struct Link {
    /// `rel`, `as` and `href`.
    wish: [Option<String>; 3],
    /// The number of the job whose event the link gets, and the place of the link there.
    job: Option<(u64, u64)>,
}

/// The prefetches of a document.
#[derive(Debug, Default)]
pub(crate) struct Prefetches {
    /// The document had its `load` event.
    allowed: bool,
    links: HashMap<NodeId, Link>,
    jobs: HashMap<u64, Job>,
    numbers: HashMap<Key, u64>,
    /// The jobs that wait for their turn.
    queue: BTreeSet<u64>,
    running: HashMap<RequestId, u64>,
    /// The links in all jobs.
    waiting_links: usize,
    /// The last number of a job or a link.
    last_number: u64,
    /// A link was refused: one warning for the document.
    warned: bool,
}

impl Prefetches {
    /// The number of requests in flight. They do not delay the `load` event.
    pub(crate) fn in_flight(&self) -> usize {
        self.running.len()
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    /// The number of the job for `key`, a new one if there is none; `None` past the limit.
    fn job_for(&mut self, key: Key) -> Option<u64> {
        if let Some(&number) = self.numbers.get(&key) {
            return Some(number);
        }
        if self.jobs.len() >= MAX_FILES {
            return None;
        }
        let number = self.next_number();
        self.numbers.insert(key.clone(), number);
        self.queue.insert(number);
        let job = Job {
            key,
            links: BTreeMap::new(),
            request: None,
        };
        self.jobs.insert(number, job);
        Some(number)
    }

    /// The link `node` gets the event of the prefetch of `key`. False if there are too many.
    fn wait(&mut self, node: NodeId, key: Key) -> bool {
        if self.waiting_links >= MAX_WAITING_LINKS {
            return false;
        }
        let Some(number) = self.job_for(key) else {
            return false;
        };
        let place = self.next_number();
        if let Some(job) = self.jobs.get_mut(&number) {
            job.links.insert(place, node);
            self.waiting_links += 1;
        }
        if let Some(link) = self.links.get_mut(&node) {
            link.job = Some((number, place));
        }
        true
    }

    /// Removes the job `number`; its links are not told.
    fn remove(&mut self, number: u64) -> Option<Job> {
        let job = self.jobs.remove(&number)?;
        self.numbers.remove(&job.key);
        self.queue.remove(&number);
        if let Some(request) = job.request {
            self.running.remove(&request);
        }
        self.waiting_links -= job.links.len();
        Some(job)
    }
}

/// True if `element`, a `link`, is a prefetch.
fn is_prefetch(element: &ElementData) -> bool {
    element.attr("rel").is_some_and(|rel| {
        rel.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("prefetch"))
    })
}

impl DocumentState {
    /// Processes the `link` element `node`, which was inserted into the document or changed.
    pub(super) fn reconcile_prefetch(&mut self, node: NodeId) {
        if self.retired || !self.loader.has_http_cache() {
            return;
        }
        let Some(element) = self.dom.element(node).filter(|e| is_prefetch(e)) else {
            self.forget_prefetch(node);
            return;
        };
        let wish = ["rel", "as", "href"].map(|name| element.attr(name).map(str::to_owned));
        if self
            .prefetches
            .links
            .get(&node)
            .is_some_and(|l| l.wish == wish)
        {
            return;
        }
        let access = Access::of_element(element);
        let url = link_url(element, self.base_url.value());
        self.forget_prefetch(node);
        let link = Link { wish, job: None };
        self.prefetches.links.insert(node, link);
        if let Some(url) = url {
            self.prefetch(node, url, access);
        }
    }

    fn prefetch(&mut self, node: NodeId, mut url: Url, access: Access) {
        if !matches!(url.scheme(), "http" | "https") {
            // What the URL names is here already, or is not for the page.
            self.sheet_event(node, matches!(url.scheme(), "data" | "blob"));
            return;
        }
        url.set_fragment(None);
        if !self.prefetches.wait(node, Key { url, access }) {
            if !std::mem::replace(&mut self.prefetches.warned, true) {
                log::warn!("{}: too many prefetches", self.url);
            }
            self.sheet_event(node, false);
            return;
        }
        self.start_prefetches();
    }

    /// The document had its `load` event: its prefetches may start.
    pub(crate) fn allow_prefetches(&mut self) {
        self.prefetches.allowed = true;
        self.start_prefetches();
    }

    fn start_prefetches(&mut self) {
        while self.prefetches.allowed
            && self.prefetches.running.len() < MAX_RUNNING
            && let Some(number) = self.prefetches.queue.pop_first()
        {
            let Some(job) = self.prefetches.jobs.get(&number) else {
                continue;
            };
            log::debug!("prefetch request: {}", job.key.url);
            let mut request = Request::get(job.key.url.clone(), Destination::Other);
            job.key.access.apply(&mut request);
            request.prefetch = true;
            let first = job.links.values().next();
            request.referrer_policy =
                first.and_then(|&node| crate::referrer::element_policy(&self.dom, node));
            request.on_arrival = Some(OnArrival::new(|response| {
                response.body = swb_net::Body::default();
            }));
            let id = self.start_recorded(request, "link", false);
            if let Some(job) = self.prefetches.jobs.get_mut(&number) {
                job.request = Some(id);
            }
            self.prefetches.running.insert(id, number);
            self.requests.pending.insert(id, Pending::Prefetch(id));
        }
    }

    /// The prefetch `id` ended.
    pub(super) fn prefetch_arrived(&mut self, id: RequestId, result: &Result<Response, NetError>) {
        let number = self.prefetches.running.get(&id).copied();
        let Some(job) = number.and_then(|number| self.prefetches.remove(number)) else {
            return;
        };
        let loaded = match result {
            Ok(response) => response.status < 400,
            Err(error) => {
                log::warn!("a prefetch failed: {error}");
                false
            }
        };
        for node in job.links.into_values() {
            if let Some(link) = self.prefetches.links.get_mut(&node) {
                link.job = None;
            }
            self.sheet_event(node, loaded);
        }
        self.start_prefetches();
    }

    /// The `link` element `node` left the document or asks for something else: it gets no event
    /// any more, and a prefetch that no other link asks for ends.
    pub(super) fn forget_prefetch(&mut self, node: NodeId) {
        let prefetches = &mut self.prefetches;
        let Some((number, place)) = prefetches.links.remove(&node).and_then(|link| link.job) else {
            return;
        };
        let Some(job) = prefetches.jobs.get_mut(&number) else {
            return;
        };
        if job.links.remove(&place).is_some() {
            prefetches.waiting_links -= 1;
        }
        if !job.links.is_empty() {
            return;
        }
        if let Some(request) = prefetches.remove(number).and_then(|job| job.request) {
            self.requests.pending.remove(&request);
            self.forget_resource(request);
            self.loader.cancel(request);
            self.start_prefetches();
        }
    }

    /// Forgets the links that are not in the document.
    pub(super) fn retain_prefetches(&mut self) {
        let gone: Vec<NodeId> = self
            .prefetches
            .links
            .keys()
            .copied()
            .filter(|&node| !super::changes::in_document(&self.dom, node))
            .collect();
        for node in gone {
            self.forget_prefetch(node);
        }
    }

    /// True if the event of a prefetch that may run is to come.
    pub(super) fn has_prefetch_events(&self) -> bool {
        self.dom.scripting() && self.prefetches.allowed && !self.prefetches.jobs.is_empty()
    }
}
