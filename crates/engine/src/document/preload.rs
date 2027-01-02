//! `link rel=preload`: the requests of the links, their events, and the one response that a
//! preload gives to the request that needs the file (ADR 0084, M31 step 1).
//!
//! - A `link` in the document with `rel=preload`, an `as` that names a destination, a `type`
//!   that swb can use and a `media` that matches starts a request when it is inserted. It starts
//!   one again when its `rel`, `as`, `href` or `type` gets another value, or when its `media`
//!   begins to match because the attribute changed. Nothing else does (not `crossorigin`,
//!   `imagesrcset`, `imagesizes`, nor another viewport).
//! - The `link` gets `load` or `error` ([`has_loaded`]). What asks for nothing fires nothing.
//!   Preloads do not delay the window's `load`.
//! - A document has one preload for each URL and destination ([`Key`]). Another link for the same
//!   two joins it, also with another `crossorigin`. The next request of the document for them,
//!   with the same mode and credentials ([`Access`]), takes the response, also in flight, and
//!   also if no cache may store it. The request after it goes to the network.
//! - A request of a script, a style sheet, an image or a font that is in flight is shared too:
//!   with a preload that comes after it, and, if a preload is part of it, with the next
//!   requests. With an HTTP cache, equal requests share without a preload too, as in Chromium
//!   (`tools/probes/http-cache.json`, case `concurrent`); without one they stay apart.
//! - A link that changes or leaves the document before its answer ends its preload, unless
//!   another link or a request waits for it. After the answer the response stays.
//! - Without JavaScript, preloads work except those of scripts.
//! - Limits: [`MAX_PRELOADS`] and [`MAX_WAITING_LINKS`] for a document, past which a link gets
//!   `error`, and [`swb_net::Loader::preload_budget`] for the responses of a page, past which a
//!   response is dropped (the request that needs it then goes to the network). A further link for
//!   a file costs no copy of the file: the links wait for one request, whose completion has no
//!   body.
//!
//! All this is measured in Chromium 148 (`tools/probes/preload-links.json`;
//! `crates/automation/tests/preload_probe.rs` has the departures).
//!
//! The loader checks each request that wants to share ([`SharedDownload`]); the document only
//! chooses.
//!
//! <https://html.spec.whatwg.org/multipage/links.html#link-type-preload>

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use swb_dom::{ElementData, NodeId, is_html_whitespace};
use swb_hash::HashMap;
use swb_net::{
    CredentialsMode, Destination, NetError, OnArrival, Request, RequestId, RequestMode,
    Reservation, Response, Share, SharedDownload, Url,
};

use super::DocumentState;
use crate::image_source;
use crate::resources::{ImageState, Pending};

/// The most preloads of a document that are in flight or whose response no request took.
const MAX_PRELOADS: usize = 4096;

/// The most links of a document that wait for the events of preloads in flight (32,768): half of
/// the events that can wait for the scripts, so that those of one file fit beside others.
const MAX_WAITING_LINKS: usize = super::element_events::MAX_WATCHES / 2;

/// The bytes that a preload counts for in the page's budget besides its URL and its response.
const PRELOAD_BYTES: usize = 1 << 10;

/// What names a preload of a document.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    /// Without the fragment.
    url: Url,
    destination: Destination,
}

impl Key {
    /// `None` for a URL whose requests are not shared: what `data:` and `blob:` URLs name is
    /// here already.
    fn new(url: &Url, destination: Destination) -> Option<Key> {
        matches!(url.scheme(), "http" | "https").then(|| {
            let mut url = url.clone();
            url.set_fragment(None);
            Key { url, destination }
        })
    }
}

/// How a request goes to another origin: the `crossorigin` of its element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Access {
    mode: RequestMode,
    credentials: CredentialsMode,
}

impl Access {
    /// <https://html.spec.whatwg.org/multipage/urls-and-fetching.html#create-a-potential-cors-request>
    pub(super) fn of_element(element: &ElementData) -> Access {
        let (mode, credentials) = match element.attr("crossorigin") {
            None => (RequestMode::NoCors, CredentialsMode::Include),
            Some(value) if value.eq_ignore_ascii_case("use-credentials") => {
                (RequestMode::Cors, CredentialsMode::Include)
            }
            Some(_) => (RequestMode::Cors, CredentialsMode::SameOrigin),
        };
        Access { mode, credentials }
    }

    fn of_request(request: &Request) -> Access {
        Access {
            mode: request.mode,
            credentials: request.credentials,
        }
    }

    pub(super) fn apply(self, request: &mut Request) {
        request.mode = self.mode;
        request.credentials = self.credentials;
    }
}

/// A preload whose response no request took yet.
#[derive(Debug)]
struct Preload {
    download: Arc<SharedDownload>,
    access: Access,
    request: RequestId,
    /// Whether it loaded; `None` while it is in flight.
    loaded: Option<bool>,
}

/// What a `link` asked for when it was processed last: another value processes it again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wish {
    /// `rel`, `as`, `href` and `type`.
    attributes: [Option<String>; 4],
    /// Whether its `media` matches.
    matches: bool,
}

#[derive(Debug)]
struct Link {
    wish: Wish,
    /// The preload in flight whose event the link gets, and the place of the link in
    /// [`InFlight::links`].
    waits_for: Option<(RequestId, u64)>,
}

/// The request of a preload in flight.
#[derive(Debug)]
struct InFlight {
    /// `None` for one that no other request can take.
    key: Option<Key>,
    /// The links that get its event, in the order in which they came. (By their places, so that
    /// many links can leave one by one.)
    links: BTreeMap<u64, NodeId>,
}

/// A request of an element in flight that others can join.
#[derive(Debug)]
struct Running {
    download: Weak<SharedDownload>,
    /// The preload that is part of it: the next requests join too, and the next links wait for
    /// this one.
    preload: Option<RequestId>,
}

/// The preloads of a document.
#[derive(Debug, Default)]
pub(crate) struct Preloads {
    links: HashMap<NodeId, Link>,
    /// The requests of preloads in flight; each is in the document's requests too.
    waiting: HashMap<RequestId, InFlight>,
    /// The links in all of `waiting`.
    waiting_links: usize,
    /// The last place that a link got.
    last_place: u64,
    /// The preloads that the next request takes.
    unused: HashMap<Key, Preload>,
    /// The requests of elements in flight.
    running: HashMap<(Key, Access), Running>,
    /// The length of `running` at which its dead entries go.
    sweep_at: usize,
    /// A link was refused: one warning for the document.
    warned: bool,
}

impl Preloads {
    /// The number of requests in flight. They do not delay the `load` event.
    pub(crate) fn in_flight(&self) -> usize {
        self.waiting.len()
    }

    fn note_running(
        &mut self,
        key: Key,
        access: Access,
        download: &Arc<SharedDownload>,
        preload: Option<RequestId>,
    ) {
        if self.running.len() >= self.sweep_at {
            self.running
                .retain(|_, r| r.download.upgrade().is_some_and(|d| d.is_loading()));
            self.sweep_at = (self.running.len() * 2).max(64);
        }
        let running = Running {
            download: Arc::downgrade(download),
            preload,
        };
        self.running.insert((key, access), running);
    }

    /// The request of an element for `key` in flight, and the preload that is part of it.
    fn running(
        &self,
        key: &Key,
        access: Access,
    ) -> Option<(Arc<SharedDownload>, Option<RequestId>)> {
        let running = self.running.get(&(key.clone(), access))?;
        let download = running.download.upgrade().filter(|d| d.is_loading())?;
        Some((download, running.preload))
    }
}

/// The destination that the `as` of a preload names; `None` for one that starts nothing.
/// <https://html.spec.whatwg.org/multipage/links.html#translate-a-preload-destination>
fn destination(name: &str) -> Option<Destination> {
    const NAMES: [(&str, Destination); 6] = [
        ("style", Destination::Style),
        ("script", Destination::Script),
        ("font", Destination::Font),
        ("image", Destination::Image),
        ("fetch", Destination::Other),
        ("track", Destination::Track),
    ];
    NAMES
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|&(_, destination)| destination)
}

/// True if swb can use a resource of the MIME type `value` (the `type` attribute, which may be
/// empty) for `destination`.
/// <https://mimesniff.spec.whatwg.org/#supported-by-the-user-agent>
fn is_usable_type(value: &str, destination: Destination) -> bool {
    const FONTS: [&str; 5] = [
        "font/woff2",
        "font/woff",
        "font/ttf",
        "font/otf",
        "font/sfnt",
    ];
    if value.is_empty() {
        return true;
    }
    match destination {
        Destination::Style => value.eq_ignore_ascii_case("text/css"),
        Destination::Script => swb_web::is_javascript_mime_type(value),
        Destination::Font => FONTS.iter().any(|t| t.eq_ignore_ascii_case(value)),
        Destination::Image => swb_paint::is_supported_image_type(value),
        Destination::Track => value.eq_ignore_ascii_case("text/vtt"),
        _ => true,
    }
}

/// True if the preload of a file for `destination` gets `load`. `is_image`: the file is an image
/// ([`looks_like_image`]). Measured (case `events`): an image counts by its data and not by the
/// status, a file for `fetch()` or a track counts always.
fn has_loaded(response: &Response, destination: Destination, is_image: bool) -> bool {
    match destination {
        Destination::Image => is_image,
        Destination::Other | Destination::Track => true,
        Destination::Style if response.status < 400 => {
            let css = response
                .content_type()
                .is_some_and(|c| c.essence == "text/css");
            css || !super::scripts::has_nosniff(response)
        }
        _ => response.status < 400,
    }
}

/// True if `response` is an image that swb can show, as far as its header tells. (The network
/// thread calls it, so it decodes nothing.)
fn looks_like_image(response: &Response) -> bool {
    let is_svg = response
        .content_type()
        .is_some_and(|c| c.essence == swb_paint::SVG_MIME_TYPE);
    if is_svg {
        starts_with_svg(&response.body)
    } else {
        swb_paint::raster_size(&response.body).is_some()
    }
}

/// True if the first element of the XML text `data` is an `svg`.
fn starts_with_svg(data: &[u8]) -> bool {
    let text = String::from_utf8_lossy(data);
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        // What can come before the root: the XML declaration, comments, a doctype.
        let end = if rest.starts_with("<?") {
            "?>"
        } else if rest.starts_with("<!--") {
            "-->"
        } else if rest.starts_with("<!") {
            // The subset of a doctype has declarations of its own.
            match (rest.find('['), rest.find('>')) {
                (Some(subset), Some(end)) if subset < end => "]>",
                _ => ">",
            }
        } else {
            break;
        };
        match rest.split_once(end) {
            Some((_, after)) => rest = after.trim_start(),
            None => return false,
        }
    }
    let Some(tag) = rest.strip_prefix('<') else {
        return false;
    };
    let name = tag
        .split(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .next()
        .unwrap_or_default();
    name.rsplit(':').next() == Some("svg")
}

/// True if `element`, a `link`, is a preload.
fn is_preload(element: &ElementData) -> bool {
    element.attr("rel").is_some_and(|rel| {
        rel.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("preload"))
    })
}

/// The URL of the `href` of a `link`, if it is not empty.
pub(super) fn link_url(element: &ElementData, base: &Url) -> Option<Url> {
    let href = element.attr("href")?.trim_matches(is_html_whitespace);
    if href.is_empty() {
        return None;
    }
    base.join(href).ok()
}

impl DocumentState {
    /// Processes the `link` element `node`, which was inserted into the document or changed.
    /// `moved`: it left the document and came back.
    pub(super) fn reconcile_preload(&mut self, node: NodeId, moved: bool) {
        if self.retired {
            return;
        }
        let Some(wish) = self.preload_wish(node) else {
            self.forget_preload(node);
            return;
        };
        if let Some(link) = self.preloads.links.get(&node)
            && link.wish == wish
            && (!moved || link.waits_for.is_some())
        {
            return;
        }
        self.forget_preload(node);
        let matches = wish.matches;
        let link = Link {
            wish,
            waits_for: None,
        };
        self.preloads.links.insert(node, link);
        if matches {
            self.preload(node);
        }
    }

    /// What the `link` element `node` asks for, if it is a preload.
    fn preload_wish(&self, node: NodeId) -> Option<Wish> {
        let element = self.dom.element(node).filter(|e| is_preload(e))?;
        let matches = element.attr("media").is_none_or(|media| {
            swb_css::MediaQueryList::parse_str(media).matches(&self.media_environment())
        });
        Some(Wish {
            attributes: ["rel", "as", "href", "type"]
                .map(|name| element.attr(name).map(str::to_owned)),
            matches,
        })
    }

    /// Ends what the `link` element `node` asked for: it left the document, or asks for
    /// something else. It gets no event any more; a preload in flight that nobody else waits for
    /// ends.
    pub(super) fn forget_preload(&mut self, node: NodeId) {
        let Some(link) = self.preloads.links.remove(&node) else {
            return;
        };
        let Some((request, place)) = link.waits_for else {
            return;
        };
        let preloads = &mut self.preloads;
        let Some(in_flight) = preloads.waiting.get_mut(&request) else {
            return;
        };
        if in_flight.links.remove(&place).is_some() {
            preloads.waiting_links -= 1;
        }
        if !in_flight.links.is_empty() {
            return;
        }
        // Without a key it is a request that nobody can take.
        if let Some(key) = &in_flight.key {
            let unused = preloads.unused.get(key);
            if unused.is_none_or(|preload| preload.request != request) {
                // A request waits for it, or it waits for the request of an element.
                return;
            }
            preloads.unused.remove(key);
        }
        preloads.waiting.remove(&request);
        self.requests.pending.remove(&request);
        self.forget_resource(request);
        self.loader.cancel(request);
    }

    /// Forgets the links that are not in the document.
    pub(super) fn retain_preloads(&mut self) {
        let gone: Vec<NodeId> = self
            .preloads
            .links
            .keys()
            .copied()
            .filter(|&node| !super::changes::in_document(&self.dom, node))
            .collect();
        for node in gone {
            self.forget_preload(node);
        }
    }

    /// The URL and the request parameters of the preload of `node`; `None` if it asks for
    /// nothing.
    fn preload_target(&self, node: NodeId) -> Option<(Url, Destination, Access)> {
        let element = self.dom.element(node)?;
        let destination = destination(element.attr("as")?)?;
        // The text of a script is of no use without JavaScript.
        if destination == Destination::Script && !self.dom.scripting() {
            return None;
        }
        if !is_usable_type(element.attr("type").unwrap_or_default(), destination) {
            return None;
        }
        let base = self.base_url.value();
        let candidate = (destination == Destination::Image)
            .then(|| image_source::select_preload(element, base, &self.media_environment()))
            .flatten();
        let url = match candidate {
            Some(url) => url,
            None => link_url(element, base)?,
        };
        Some((url, destination, Access::of_element(element)))
    }

    /// <https://html.spec.whatwg.org/multipage/links.html#preload>
    fn preload(&mut self, node: NodeId) {
        let Some((url, destination, access)) = self.preload_target(node) else {
            return;
        };
        // (Measured: also `about:blank` fails.)
        if !self.may_load_resource(&url) || url.scheme() == "about" {
            log::warn!("not allowed to preload {url}");
            self.sheet_event(node, false);
            return;
        }
        // The images of elements are requests without CORS.
        if destination == Destination::Image
            && access.mode == RequestMode::NoCors
            && self
                .images
                .by_url
                .get(&url)
                .is_some_and(ImageState::is_loaded)
        {
            self.sheet_event(node, true);
            return;
        }
        let key = Key::new(&url, destination);
        if let Some(key) = &key
            && let Some(preload) = self.preloads.unused.get(key)
        {
            // The same preload again: one download, an event for each link.
            match preload.loaded {
                Some(loaded) => self.sheet_event(node, loaded),
                None => self.wait_for_preload(node, preload.request),
            }
            return;
        }
        let running = key
            .as_ref()
            .and_then(|key| self.preloads.running(key, access));
        if let Some((_, Some(preload))) = running
            && self.preloads.waiting.contains_key(&preload)
        {
            self.wait_for_preload(node, preload);
            return;
        }
        if self.preloads.waiting.len() >= MAX_PRELOADS
            || self.preloads.waiting_links >= MAX_WAITING_LINKS
        {
            self.refuse_preload(node);
            return;
        }
        let mut request = Request::get(url, destination);
        access.apply(&mut request);
        request.referrer_policy = crate::referrer::element_policy(&self.dom, node);
        let Some(key) = key else {
            self.start_preload(node, request, None);
            return;
        };
        if let Some((download, _)) = running {
            // An element loads it already.
            request.share = Some(Share::follow(&download));
            let preload = self.start_preload(node, request, Some(key.clone()));
            self.preloads
                .note_running(key, access, &download, Some(preload));
            return;
        }
        let bytes = PRELOAD_BYTES + 2 * key.url.as_str().len();
        let memory = Reservation::new(self.loader.preload_budget(), bytes)
            .filter(|_| self.preloads.unused.len() < MAX_PRELOADS);
        let Some(memory) = memory else {
            self.refuse_preload(node);
            return;
        };
        let download = SharedDownload::kept(memory);
        request.share = Some(Share::lead(&download));
        let request = self.start_preload(node, request, Some(key.clone()));
        let preload = Preload {
            download,
            access,
            request,
            loaded: None,
        };
        self.preloads.unused.insert(key, preload);
    }

    /// The document has too many preloads for the one of `node`.
    fn refuse_preload(&mut self, node: NodeId) {
        if !std::mem::replace(&mut self.preloads.warned, true) {
            log::warn!("{}: too many preloads", self.url);
        }
        self.sheet_event(node, false);
    }

    /// The link `node` gets the event of `request`, a preload in flight.
    fn wait_for_preload(&mut self, node: NodeId, request: RequestId) {
        let preloads = &mut self.preloads;
        if preloads.waiting_links >= MAX_WAITING_LINKS {
            self.refuse_preload(node);
            return;
        }
        let Some(in_flight) = preloads.waiting.get_mut(&request) else {
            return;
        };
        preloads.last_place += 1;
        preloads.waiting_links += 1;
        in_flight.links.insert(preloads.last_place, node);
        if let Some(link) = preloads.links.get_mut(&node) {
            link.waits_for = Some((request, preloads.last_place));
        }
    }

    /// Starts the request of a preload for `node`; its id.
    fn start_preload(&mut self, node: NodeId, mut request: Request, key: Option<Key>) -> RequestId {
        #[cfg(test)]
        self.load_log.push(format!("preload {}", request.url));
        log::debug!("preload request: {} {}", request.destination, request.url);
        let destination = request.destination;
        let is_image = Arc::new(AtomicBool::new(false));
        let result = (destination == Destination::Image).then(|| Arc::clone(&is_image));
        // One that leads a kept download leaves the body there; the copy of a follower has no use.
        let drops_body = request.share.as_ref().is_none_or(|share| !share.leads());
        request.on_arrival = Some(OnArrival::new(move |response| {
            if let Some(result) = &result {
                result.store(looks_like_image(response), Ordering::Release);
            }
            if drops_body {
                response.body = swb_net::Body::default();
            }
        }));
        let id = self.start_recorded(request, "link", false);
        let in_flight = InFlight {
            key: key.clone(),
            links: BTreeMap::new(),
        };
        self.preloads.waiting.insert(id, in_flight);
        self.wait_for_preload(node, id);
        let pending = Pending::Preload(Box::new(PendingPreload {
            request: id,
            destination,
            key,
            is_image,
        }));
        self.requests.pending.insert(id, pending);
        id
    }

    /// The preload `pending` ended.
    pub(super) fn preload_arrived(
        &mut self,
        pending: &PendingPreload,
        result: &Result<Response, NetError>,
    ) {
        let loaded = match result {
            Ok(response) => {
                let is_image = pending.is_image.load(Ordering::Acquire);
                has_loaded(response, pending.destination, is_image)
            }
            Err(error) => {
                log::warn!("a preload failed: {error}");
                false
            }
        };
        let preloads = &mut self.preloads;
        if let Some(key) = &pending.key
            && let Some(preload) = preloads.unused.get_mut(key)
            && preload.request == pending.request
        {
            preload.loaded = Some(loaded);
            if !preload.download.has_response() {
                // There was no room for it.
                preloads.unused.remove(key);
            }
        }
        let Some(in_flight) = preloads.waiting.remove(&pending.request) else {
            return;
        };
        preloads.waiting_links -= in_flight.links.len();
        for node in in_flight.links.into_values() {
            if let Some(link) = self.preloads.links.get_mut(&node) {
                link.waits_for = None;
            }
            self.sheet_event(node, loaded);
        }
    }

    /// True if the event of a preload is to come.
    pub(super) fn has_preload_events(&self) -> bool {
        self.dom.scripting() && self.preloads.in_flight() > 0
    }

    /// Before the document starts `request`, which is no preload: it takes the response of a
    /// preload, or joins the same request in flight. `blocking`: it blocks rendering; then a
    /// preload in flight does too, for its resource timing entry (measured, case
    /// `timing-parser`).
    pub(super) fn share_request(&mut self, request: &mut Request, blocking: bool) {
        let destination = request.destination;
        // Two calls of `fetch()` stay apart, also if one of them took a preload (measured).
        let joins = matches!(
            destination,
            Destination::Script | Destination::Style | Destination::Image | Destination::Font
        );
        if (self.preloads.unused.is_empty() && !joins) || !request.can_follow() {
            return;
        }
        let Some(key) = Key::new(&request.url, destination) else {
            return;
        };
        let access = Access::of_request(request);
        let preloads = &mut self.preloads;
        if preloads
            .unused
            .get(&key)
            .is_some_and(|preload| preload.access == access)
            && let Some(preload) = preloads.unused.remove(&key)
        {
            request.share = Some(Share::follow(&preload.download));
            if joins && preload.loaded.is_none() {
                let request = Some(preload.request);
                preloads.note_running(key, access, &preload.download, request);
            }
            if blocking {
                self.note_resource_blocks(preload.request);
            }
            return;
        }
        if !joins {
            return;
        }
        // Without a cache only a preload makes equal requests one.
        let shares = self.loader.has_http_cache();
        if let Some((download, preload)) = preloads.running(&key, access)
            && (preload.is_some() || shares)
        {
            request.share = Some(Share::follow(&download));
            return;
        }
        // A preload can come after the request of its element, above all in the parse of one
        // part of a document.
        let download = SharedDownload::passing();
        request.share = Some(Share::lead(&download));
        preloads.note_running(key, access, &download, None);
    }
}

/// A preload in flight.
#[derive(Debug)]
pub(crate) struct PendingPreload {
    request: RequestId,
    destination: Destination,
    /// `None` for one that no other request can take.
    key: Option<Key>,
    /// Set by the network thread for an image that swb can show.
    is_image: Arc<AtomicBool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_element_makes_an_svg() {
        for text in [
            "<svg/>",
            "\u{feff} <svg xmlns='x'>",
            "<?xml version='1.0'?>\n<!-- <html> --><svg>",
            "<!DOCTYPE svg PUBLIC 'a' 'b'><svg>",
            "<!DOCTYPE svg [<!ENTITY a 'b'>]><s:svg>",
        ] {
            assert!(starts_with_svg(text.as_bytes()), "{text}");
        }
        for text in [
            "",
            "text",
            "<html>",
            "<!-- <svg>",
            "<!DOCTYPE svg",
            "<?xml",
            "<",
            "<svgs>",
        ] {
            assert!(!starts_with_svg(text.as_bytes()), "{text}");
        }
    }
}
