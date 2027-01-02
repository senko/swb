//! What the script runtime needs of the document for its script elements
//! (ADR 0028 section 8, M8 feature 5c, M9 feature 7) and its module map
//! (ADR 0034 sections 8 and 10): the fetches of classic scripts and modules
//! and their results, and the style sheets that block scripts.
//!
//! A module fetch of `import()` does not delay the `load` event: it does not
//! count in [`DocumentState::is_loading`], only in the page's activity.
//!
//! A fetch is a `GET` with the destination `script` from the document's
//! origin. A classic script without `crossorigin` is fetched in the mode
//! `no-cors`; one with it, and a module script, in the mode `cors` with the
//! credentials mode `same-origin`, or `include` for
//! `crossorigin=use-credentials` (HTML "create a potential-CORS request"
//! and "fetch a module script graph"), so that a response from another
//! origin needs `Access-Control-Allow-Origin`. At most [`MAX_SCRIPT_FETCHES`] run at
//! once; the next ones wait in a queue (ADR 0028 section 16) and still
//! delay the load event. A
//! response with an error status, a type that a script may not have
//! (`image/*`, `audio/*`, `video/*`, `text/csv`), or a type that is not
//! JavaScript under `X-Content-Type-Options: nosniff` is a network error
//! (Fetch "should response to request be blocked due to its MIME type?"
//! and "... due to nosniff?"). The text is decoded with the BOM, else the
//! response's charset, else the document's encoding (HTML "fetch a classic
//! script"; the `charset` attribute is not used). A module script must have
//! a JavaScript type, also without `nosniff`, and its text is decoded with
//! the BOM, else the response's charset, else UTF-8 (measured in Chromium,
//! `tools/probes/web-module-scripts.json`, case `encoding-page`; HTML says
//! UTF-8 only).

use std::sync::Arc;

use encoding_rs::Encoding;
use swb_dom::NodeId;
use swb_net::{CredentialsMode, Destination, NetError, Request, RequestMode, Response, Url};
use swb_web::{ModuleFetch, PreparedScript, ScriptFetchMode};

use super::DocumentState;
use super::on_arrival::ArrivedSlot;
use crate::resources::{MAX_SCRIPT_FETCHES, Pending, ScriptTarget};

/// True if a response may not run as a script because of its MIME type
/// ([`refused_script_type`]), with a warning.
pub(crate) fn script_type_is_refused(response: &Response, module: bool) -> bool {
    let refused = refused_script_type(response, module);
    if let Some(essence) = &refused {
        log::warn!(
            "script {} refused: its MIME type ('{essence}') is not executable",
            response.url
        );
    }
    refused.is_some()
}

/// The MIME type of a response that may not run as a script because of it (the module
/// comment). A module needs a JavaScript type (HTML "fetch a single module script": a response
/// with another MIME type essence is a network error), with or without `nosniff`.
pub(super) fn refused_script_type(response: &Response, module: bool) -> Option<String> {
    let essence = response.content_type().map_or(String::new(), |c| c.essence);
    let blocked = essence.starts_with("audio/")
        || essence.starts_with("image/")
        || essence.starts_with("video/")
        || essence == "text/csv";
    let refused = blocked
        || ((has_nosniff(response) || module) && !swb_web::is_javascript_mime_type(&essence));
    refused.then_some(essence)
}

/// True if the response forbids to guess its type (Fetch "determine nosniff").
pub(super) fn has_nosniff(response: &Response) -> bool {
    response
        .headers
        .get("x-content-type-options")
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"))
}

/// True for a response that runs with any type: Chromium 148 runs a classic script of a Blob of
/// any type, also `image/png` (measured, case `script-types`).
pub(super) fn runs_any_type(response: &Response, module: bool) -> bool {
    !module && response.url.scheme() == "blob"
}

/// The text of a script: decoded with its byte order mark, else `charset`, else `fallback`.
pub(crate) fn decode_script(
    body: &[u8],
    charset: Option<&str>,
    fallback: &'static Encoding,
) -> String {
    let encoding = charset
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .unwrap_or(fallback);
    encoding.decode(body).0.into_owned()
}

/// [`decode_script`] for a whole response body, whose clones share the text.
pub(super) fn shared_script_text(
    body: &swb_net::Body,
    charset: Option<&str>,
    fallback: &'static Encoding,
) -> Arc<String> {
    let encoding = format!("{} {}", charset.unwrap_or_default(), fallback.name());
    body.text(&encoding, |bytes| decode_script(bytes, charset, fallback))
}

impl DocumentState {
    /// Starts the fetch of the script at `url` for the script element
    /// `node`, or queues it. False if the document may not load it.
    pub(crate) fn fetch_script(&mut self, node: NodeId, url: &str, mode: ScriptFetchMode) -> bool {
        self.fetch_script_for(ScriptTarget::Element(node), url, mode)
    }

    /// Starts the fetch of a module of the runtime's module map (`id`), or
    /// queues it. False if the document may not load it.
    pub(crate) fn fetch_module(&mut self, id: u64, url: &str, options: ModuleFetch) -> bool {
        let target = ScriptTarget::Module {
            id,
            delays_load: options.delays_load,
        };
        let mode = ScriptFetchMode::Module {
            credentials: options.credentials,
        };
        self.fetch_script_for(target, url, mode)
    }

    /// Makes the module fetch `id`, in flight or queued, delay the `load`
    /// event (a script element joined the fetch of an `import()`).
    pub(crate) fn delay_load_for_module(&mut self, id: u64) {
        let fetches = &mut self.script_fetches;
        for pending in self.requests.pending.values_mut() {
            if let Pending::Script {
                target:
                    ScriptTarget::Module {
                        id: fetch,
                        delays_load,
                    },
                ..
            } = pending
                && *fetch == id
            {
                if !*delays_load {
                    *delays_load = true;
                    fetches.quiet_in_flight = fetches.quiet_in_flight.saturating_sub(1);
                }
                return;
            }
        }
        for (target, _, _) in &mut fetches.queued {
            if let ScriptTarget::Module {
                id: fetch,
                delays_load,
            } = target
                && *fetch == id
            {
                if !*delays_load {
                    *delays_load = true;
                    fetches.quiet_queued = fetches.quiet_queued.saturating_sub(1);
                }
                return;
            }
        }
    }

    fn fetch_script_for(&mut self, target: ScriptTarget, url: &str, mode: ScriptFetchMode) -> bool {
        if self.retired {
            return false;
        }
        let Ok(url) = Url::parse(url) else {
            return false;
        };
        if !self.may_load_resource(&url) {
            log::warn!("not allowed to load the script {url}");
            return false;
        }
        // The content of a `blob:` URL goes with the request now: the page can revoke the URL
        // while the fetch waits for a place.
        let mut request = Box::new(Request::get(url, Destination::Script));
        self.attach_blob(&mut request);
        if request.url.scheme() == "blob" && request.blob.is_none() {
            // The URL names nothing: the load fails at once.
            log::warn!("{} names no blob of the document", request.url);
            return false;
        }
        if self.script_fetches.in_flight >= MAX_SCRIPT_FETCHES {
            if target.is_quiet() {
                self.script_fetches.quiet_queued += 1;
            }
            self.script_fetches
                .queued
                .push_back((target, request, mode));
        } else {
            self.start_script_fetch(target, request, mode);
        }
        true
    }

    fn start_script_fetch(
        &mut self,
        target: ScriptTarget,
        mut request: Box<Request>,
        mode: ScriptFetchMode,
    ) {
        #[cfg(test)]
        self.load_log.push(format!("script {}", request.url));
        if let ScriptFetchMode::Module { credentials }
        | ScriptFetchMode::ClassicCors { credentials } = mode
        {
            request.mode = RequestMode::Cors;
            request.credentials = if credentials {
                CredentialsMode::Include
            } else {
                CredentialsMode::SameOrigin
            };
        }
        if let ScriptTarget::Element(node) = target {
            request.referrer_policy = crate::referrer::element_policy(&self.dom, node);
        }
        // A classic script of the parser in the `head` blocks rendering (a script that
        // a script inserts after the parse does not).
        let blocking = self.parser.is_some()
            && !matches!(mode, ScriptFetchMode::Module { .. })
            && matches!(target, ScriptTarget::Element(node)
                if self.is_in_head(node)
                    && self.dom.element(node).is_some_and(|e| e.attr("async").is_none() && e.attr("defer").is_none()));
        let module = matches!(mode, ScriptFetchMode::Module { .. });
        let arrived =
            super::on_arrival::script(&self.background, module, self.script_encoding(module));
        let arrived = arrived.map(|(function, slot)| {
            request.on_arrival = Some(function);
            slot
        });
        self.share_request(&mut request, blocking);
        let id = self.start_recorded(*request, "script", blocking);
        let pending = Pending::Script {
            target,
            mode,
            arrived,
        };
        self.requests.pending.insert(id, pending);
        self.script_fetches.in_flight += 1;
        if target.is_quiet() {
            self.script_fetches.quiet_in_flight += 1;
        }
    }

    /// The response of a script fetch: the decoded script, or `None` for a
    /// network error. The next queued fetch starts.
    pub(super) fn script_arrived(
        &mut self,
        target: ScriptTarget,
        mode: ScriptFetchMode,
        arrived: Option<ArrivedSlot<PreparedScript>>,
        result: Result<Response, NetError>,
    ) {
        let fetches = &mut self.script_fetches;
        fetches.in_flight = fetches.in_flight.saturating_sub(1);
        if target.is_quiet() {
            fetches.quiet_in_flight = fetches.quiet_in_flight.saturating_sub(1);
        }
        let script = match result {
            Ok(response) => self.script_of(&response, mode, arrived),
            Err(error) => {
                log::warn!("script failed: {error}");
                None
            }
        };
        self.script_fetches.arrived.push((target, script));
        if let Some((next, request, next_mode)) = self.script_fetches.queued.pop_front() {
            if next.is_quiet() {
                let fetches = &mut self.script_fetches;
                fetches.quiet_queued = fetches.quiet_queued.saturating_sub(1);
            }
            self.start_script_fetch(next, request, next_mode);
        }
    }

    /// The script of a response, or `None` if it is a network error for a
    /// script.
    fn script_of(
        &self,
        response: &Response,
        mode: ScriptFetchMode,
        arrived: Option<ArrivedSlot<PreparedScript>>,
    ) -> Option<swb_web::FetchedScript> {
        if !response.is_success() {
            log::warn!("script {} failed: HTTP {}", response.url, response.status);
            return None;
        }
        let module = matches!(mode, ScriptFetchMode::Module { .. });
        if !runs_any_type(response, module) && script_type_is_refused(response, module) {
            return None;
        }
        let arrived = ArrivedSlot::text_or(arrived, response, || {
            let charset = response.content_type().and_then(|c| c.charset);
            shared_script_text(
                &response.body,
                charset.as_deref(),
                self.script_encoding(module),
            )
        });
        Some(swb_web::FetchedScript {
            source: arrived.text,
            url: response.url.to_string(),
            prepared: arrived.parsed,
        })
    }

    /// The encoding of a script whose response names none and that has no
    /// byte order mark.
    fn script_encoding(&self, module: bool) -> &'static Encoding {
        if module {
            encoding_rs::UTF_8
        } else {
            self.encoding
        }
    }

    /// The scripts that arrived since the last call, for the runtime, in
    /// order of arrival.
    pub(crate) fn take_arrived_scripts(
        &mut self,
    ) -> Vec<(ScriptTarget, Option<swb_web::FetchedScript>)> {
        std::mem::take(&mut self.script_fetches.arrived)
    }

    /// Drops the fetches of scripts (the document's scripts stopped): the
    /// queue and the results that wait are discarded, and the responses of
    /// the requests in flight are ignored.
    pub(crate) fn abandon_scripts(&mut self) {
        self.script_fetches = crate::resources::ScriptFetches::default();
        self.requests
            .pending
            .retain(|_, pending| !matches!(pending, Pending::Script { .. }));
    }

    /// True if a style sheet blocks scripts: the parser inserted its
    /// `link`, it has not arrived or failed, and its media match.
    pub(crate) fn style_sheets_block_scripts(&mut self) -> bool {
        // The sheets of the elements that scripts inserted come first.
        self.process_changes();
        let env = self.media_environment();
        self.sheets.iter().any(|sheet| {
            sheet.blocks_scripts
                && !sheet.is_settled()
                && sheet
                    .media
                    .as_deref()
                    .is_none_or(|m| swb_css::MediaQueryList::parse_str(m).matches(&env))
        })
    }
}
