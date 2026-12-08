//! The origin-clean flag of `drawImage` of an `<img>` (ADR 0051 section 9):
//! it follows the document's origin and the response of the image: its URL
//! after the redirects, and whether the fetch made it opaque (a chain of
//! redirects that left the origin). A same-origin URL that redirects to
//! another origin taints the canvas (`getImageData` throws
//! `SecurityError`); a same-origin image that does not redirect leaves it
//! clean; a document with an opaque origin (a sandboxed frame without
//! `allow-same-origin`) is tainted by every image but a `data:` one.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use swb_engine::{ClockMode, PageClock, Size, Url};
use swb_net::{Fetcher, Headers, NetError, NetworkFetcher, Request, Response};

use common::{answer, html_response, new_page, on_page_thread, pump_for, tiny_png};

/// `http://a.test/` is the document's origin. `/same.png` is served from it;
/// `/hop.png` is a redirect to `http://b.test/x.png` (the response has the
/// final URL and `redirected`); `/back.png` is a redirect inside the
/// document's origin; `/loop.png` is a chain of real redirects that leaves
/// the origin and returns (a.test, b.test, a.test); `http://b.test/direct.png`
/// is another origin. `/frame.html` draws `same.png` and reports the result
/// as a request for `/report-<result>`.
struct Site {
    requests: Mutex<Vec<String>>,
    page: String,
}

impl Fetcher for Site {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let url = request.url.as_str();
        self.requests.lock().unwrap().push(url.to_owned());
        if request.url.scheme() == "data" {
            return NetworkFetcher::new().fetch(request);
        }
        let png = |final_url: &str, redirected: bool| {
            let headers: Headers = [("content-type", "image/png")].into_iter().collect();
            Response {
                url: Url::parse(final_url).unwrap(),
                status: 200,
                headers,
                body: tiny_png(),
                redirected,
            }
        };
        let redirect = |to: &str| {
            let headers: Headers = [("location", to)].into_iter().collect();
            Response {
                url: request.url.clone(),
                status: 302,
                headers,
                body: Vec::new(),
                redirected: false,
            }
        };
        Ok(match url {
            "http://a.test/page.html" => html_response(request, 200, self.page.as_bytes().to_vec()),
            "http://a.test/frame.html" => html_response(request, 200, FRAME.as_bytes().to_vec()),
            "http://a.test/same.png" | "http://b.test/direct.png" => png(url, false),
            "http://a.test/hop.png" => png("http://b.test/x.png", true),
            "http://a.test/back.png" => png("http://a.test/other.png", true),
            "http://a.test/loop.png" => redirect("http://b.test/mid.png"),
            "http://b.test/mid.png" => redirect("http://a.test/same.png"),
            _ if url.starts_with("http://a.test/report-") => png(url, false),
            _ => html_response(request, 404, b"not found".to_vec()),
        })
    }
}

const FRAME: &str = "<!DOCTYPE html><script>\
    const i = new Image();\
    i.onload = () => {\
      const c = document.createElement('canvas'); c.width = 8; c.height = 8;\
      const x = c.getContext('2d'); x.drawImage(i, 0, 0);\
      let r = 'clean';\
      try { x.getImageData(0, 0, 1, 1); } catch (e) { r = e.name; }\
      new Image().src = '/report-' + r;\
    };\
    i.src = 'same.png';\
    </script>";

/// The base64 of `bytes` (for a `data:` URL).
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(char::from(DIGITS[((n >> (18 - 6 * k)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn open(page_html: &str) -> (swb_engine::Page, Arc<Site>) {
    let site = Arc::new(Site {
        requests: Mutex::new(Vec::new()),
        page: page_html.to_owned(),
    });
    let mut page = new_page(site.clone(), 2, Size::new(800.0, 600.0));
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(Url::parse("http://a.test/page.html").unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    (page, site)
}

/// Draws the image `id` into a fresh canvas and tells whether
/// `getImageData` throws a `SecurityError`.
fn tainted(page: &mut swb_engine::Page, id: &str) -> serde_json::Value {
    answer(
        page,
        &format!(
            "(() => {{ const c = document.createElement('canvas'); c.width = 8; c.height = 8; \
             const x = c.getContext('2d'); x.drawImage(document.getElementById('{id}'), 0, 0); \
             try {{ x.getImageData(0, 0, 1, 1); return 'clean'; }} \
             catch (e) {{ return e.name; }} }})()"
        ),
    )
}

#[test]
fn a_redirect_to_another_origin_taints_and_a_same_origin_image_does_not() {
    on_page_thread(|| {
        let (mut page, _site) = open(
            "<!DOCTYPE html><canvas id=c width=8 height=8></canvas>\
             <img id=same src=same.png><img id=hop src=hop.png>\
             <img id=back src=back.png><img id=direct src=http://b.test/direct.png>\
             <img id=loop src=loop.png>",
        );
        assert_eq!(tainted(&mut page, "same"), "clean");
        assert_eq!(tainted(&mut page, "back"), "clean");
        assert_eq!(tainted(&mut page, "hop"), "SecurityError");
        assert_eq!(tainted(&mut page, "direct"), "SecurityError");
        // a.test -> b.test -> a.test: the final URL is in the origin, the
        // fetch's tainting is opaque.
        assert_eq!(tainted(&mut page, "loop"), "SecurityError");
    });
}

#[test]
fn a_data_image_is_clean() {
    on_page_thread(|| {
        let data = format!("data:image/png;base64,{}", base64(&tiny_png()));
        let (mut page, _site) = open(&format!("<!DOCTYPE html><img id=d src='{data}'>"));
        assert_eq!(tainted(&mut page, "d"), "clean");
    });
}

#[test]
fn the_flag_follows_the_source_that_the_element_shows() {
    on_page_thread(|| {
        // The `src` changes while the first image loads, in both directions.
        let (mut page, _site) = open(
            "<!DOCTYPE html>\
             <img id=to_same src=http://b.test/direct.png>\
             <img id=to_other src=same.png>\
             <script>document.getElementById('to_same').src = 'same.png';\
             document.getElementById('to_other').src = 'http://b.test/direct.png';</script>",
        );
        assert_eq!(tainted(&mut page, "to_same"), "clean");
        assert_eq!(tainted(&mut page, "to_other"), "SecurityError");
    });
}

#[test]
fn the_flag_follows_the_source_that_srcset_and_picture_select() {
    on_page_thread(|| {
        // At the scale factor 1 the `1x` candidate is chosen; the `<source>`
        // of the `<picture>` matches, so its URL wins over the `src`.
        let (mut page, _site) = open(
            "<!DOCTYPE html>\
             <img id=set srcset='http://b.test/direct.png 2x, same.png 1x'>\
             <img id=set_other srcset='http://b.test/direct.png 1x, same.png 2x'>\
             <picture><source srcset='http://b.test/direct.png' media='(min-width: 1px)'>\
             <img id=pic src=same.png></picture>\
             <picture><source srcset='same.png' media='(min-width: 1px)'>\
             <img id=pic_same src=http://b.test/direct.png></picture>",
        );
        assert_eq!(tainted(&mut page, "set"), "clean");
        assert_eq!(tainted(&mut page, "set_other"), "SecurityError");
        assert_eq!(tainted(&mut page, "pic"), "SecurityError");
        assert_eq!(tainted(&mut page, "pic_same"), "clean");
    });
}

/// What the frame `sandbox` makes of the frame's own image: the frame draws
/// `same.png` (a.test) and reports through a request.
fn frame_result(sandbox: &str) -> String {
    let (mut page, site) = open(&format!(
        "<!DOCTYPE html><iframe src='http://a.test/frame.html' {sandbox}></iframe>"
    ));
    pump_for(&mut page, Duration::from_millis(500));
    let requests = site.requests.lock().unwrap().clone();
    requests
        .iter()
        .find_map(|url| url.strip_prefix("http://a.test/report-"))
        .map_or_else(|| format!("no report in {requests:?}"), str::to_owned)
}

#[test]
fn a_sandboxed_frame_has_an_opaque_origin_and_is_tainted_by_its_own_site() {
    on_page_thread(|| {
        assert_eq!(frame_result(""), "clean");
        assert_eq!(frame_result("sandbox='allow-scripts'"), "SecurityError");
        assert_eq!(
            frame_result("sandbox='allow-scripts allow-same-origin'"),
            "clean"
        );
    });
}
