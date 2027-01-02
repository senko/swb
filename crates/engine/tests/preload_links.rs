//! `link rel=preload` (ADR 0084), what the probe cases cannot show: pages without JavaScript and
//! the limits. The behaviour against Chromium is in `crates/automation/tests/preload_probe.rs`.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use swb_engine::{ClockMode, Page, PageClock, Size, Url};
use swb_net::{Fetcher, NetError, Request, Response};

mod common;
use common::{html_response, new_page, on_page_thread, settle, value};

/// Serves the page `html`, and `SIZE.txt` with this many bytes; every answer allows CORS. The
/// answers of `gate.*` wait until someone asks for `open`. Logs the requests as `NAME DESTINATION`.
struct Site {
    html: String,
    log: Mutex<Vec<String>>,
}

impl Site {
    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
}

impl Fetcher for Site {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let name = request.url.path().trim_start_matches('/');
        if request.destination == swb_net::Destination::Document {
            return Ok(html_response(request, 200, self.html.as_bytes().to_vec()));
        }
        let line = format!("{name} {}", request.destination);
        self.log.lock().unwrap().push(line);
        if name.starts_with("gate.") {
            let is_open = || self.log.lock().unwrap().iter().any(|l| l == "open other");
            common::wait_for("the gate", Duration::from_secs(60), is_open);
        }
        let (kind, body) = match name.rsplit_once('.') {
            Some(("frame", _)) => ("text/html", b"<!DOCTYPE html><p>frame</p>".to_vec()),
            Some((size, "txt")) => ("text/plain", vec![b'x'; size.parse().unwrap_or(1)]),
            Some((_, "css")) => ("text/css", b"p { color: rgb(1, 2, 3) }".to_vec()),
            Some((_, "js")) => ("text/javascript", b"window.ran = 1".to_vec()),
            Some((_, "png")) => return Ok(common::png_response(&request.url, false)),
            _ => ("application/octet-stream", Vec::new()),
        };
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: [("content-type", kind), ("access-control-allow-origin", "*")]
                .into_iter()
                .collect(),
            body: body.into(),
            redirected: false,
        })
    }
}

fn open(html: &str, javascript: bool) -> (Page, Arc<Site>) {
    let site = Arc::new(Site {
        html: html.to_owned(),
        log: Mutex::default(),
    });
    let mut page = new_page(
        Arc::clone(&site) as Arc<dyn Fetcher>,
        2,
        Size::new(600.0, 400.0),
    );
    page.set_javascript(javascript);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(Url::parse("http://a.test/").unwrap());
    settle(&mut page);
    (page, site)
}

/// The cases `no-javascript` and `no-javascript-uses` of `tools/probes/preload-links.json`, with
/// Chromium 148's requests: all preloads but those of scripts.
#[test]
fn preloads_work_without_javascript() {
    on_page_thread(|| {
        for (html, expected) in [
            (
                "<!DOCTYPE html><link rel=preload as=script href=a.js>\
                 <link rel=preload as=style href=a.css><link rel=preload as=image href=a.png>\
                 <link rel=preload as=fetch crossorigin href=a.txt>\
                 <link rel=preload as=font crossorigin href=a.woff>\
                 <link rel=modulepreload href=m.js><img src=a.png><script src=b.js></script>",
                &["a.css style", "a.png image", "a.txt other", "a.woff font"][..],
            ),
            (
                "<!DOCTYPE html><link rel=preload as=style href=a.css>\
                 <link rel=preload as=image href=a.png><link rel=stylesheet href=a.css><p>x</p>\
                 <img src=a.png>",
                &["a.css style", "a.png image"][..],
            ),
        ] {
            let (_page, site) = open(html, false);
            let mut log: Vec<String> = Vec::new();
            common::wait_for("the requests", Duration::from_secs(20), || {
                log.extend(site.take_log());
                log.len() >= expected.len()
            });
            log.sort();
            assert_eq!(log, expected);
        }
    });
}

const SCRIPT: &str = "<!DOCTYPE html><script>
    const events = {load: 0, error: 0};
    const preload = (href, doc = document) => new Promise((done) => {
        const link = doc.createElement('link');
        Object.assign(link, {rel: 'preload', as: 'fetch', crossOrigin: '', href});
        link.onload = link.onerror = (e) => { events[e.type] += 1; done(e.type); };
        doc.head.append(link);
    });
    const read = async (href, w = window) => (await (await w.fetch(href)).text()).length;
    </script><iframe src=frame.html></iframe><p>x";

fn run(page: &mut Page, script: &str) -> String {
    value(page, &format!("(async () => {{ {script} }})()"))
}

/// The responses that nobody took share 64 MiB for all documents of the page. One that does not
/// fit is dropped: its link gets `load`, and its use asks the server.
#[test]
fn the_bodies_of_a_page_have_a_limit() {
    on_page_thread(|| {
        let (mut page, site) = open(SCRIPT, true);
        site.take_log();
        let size = 20 << 20;
        let result = run(
            &mut page,
            &format!(
                "const d = frames[0].document;
                 for (const n of ['a', 'b']) await preload('/{size}.txt?' + n);
                 for (const n of ['c', 'd']) await preload('/{size}.txt?' + n, d);
                 return [events.load, events.error];"
            ),
        );
        assert_eq!(result, "[4,0]");
        assert_eq!(site.take_log().len(), 4);
        let result = run(
            &mut page,
            &format!(
                "const sizes = [];
                 for (const n of ['a', 'b']) sizes.push(await read('/{size}.txt?' + n));
                 for (const n of ['c', 'd']) sizes.push(await read('/{size}.txt?' + n, frames[0]));
                 return sizes.every((n) => n === {size});"
            ),
        );
        assert_eq!(result, "true");
        // The fourth had no room.
        assert_eq!(site.take_log().len(), 1);
        // The room is free again.
        let result = run(
            &mut page,
            &format!(
                "for (const n of ['e', 'f', 'g']) await preload('/{size}.txt?' + n);
                 for (const n of ['e', 'f', 'g']) await read('/{size}.txt?' + n);
                 return events.load;"
            ),
        );
        assert_eq!(result, "7");
        assert_eq!(site.take_log().len(), 3);
    });
}

/// A document has at most 4096 preloads that nobody took; the links past them get `error`
/// without a request.
#[test]
fn the_number_of_preloads_has_a_limit() {
    on_page_thread(|| {
        let (mut page, site) = open(SCRIPT, true);
        site.take_log();
        let count = "const all = [];
             for (let i = 0; i < 5000; i++) all.push(preload(PREFIX + i));
             await Promise.all(all); return [events.load, events.error];";
        let result = run(&mut page, &count.replace("PREFIX", "'/1.txt?'"));
        assert_eq!(result, "[4096,904]");
        assert_eq!(site.take_log().len(), 4096);
        // Each one that is taken makes room for another.
        let result = run(
            &mut page,
            "await read('/1.txt?0'); return [await preload('/1.txt?new'), await preload('/1.txt?more')];",
        );
        assert_eq!(result, r#"["load","error"]"#);
        assert_eq!(site.take_log().len(), 1);
        // What a `data:` URL names is here already: nothing waits for its use.
        let result = run(
            &mut page,
            "for (let i = 0; i < 5; i++) await preload('data:,' + i); return [events.load, events.error];",
        );
        assert_eq!(result, "[4102,905]");
    });
}

/// A page that changes the `href` of its preload all the time has one request at a time: the
/// ones before are cancelled.
#[test]
fn a_link_that_changes_has_one_preload() {
    on_page_thread(|| {
        let (mut page, _site) = open(SCRIPT, true);
        let result = run(
            &mut page,
            "const link = document.createElement('link');
             Object.assign(link, {rel: 'preload', as: 'fetch', crossOrigin: '', href: '/1.txt'});
             let n = 0;
             const done = new Promise((r) => { link.onload = () => { n += 1; r(); }; });
             document.head.append(link);
             for (let i = 0; i < 6000; i++) { link.href = '/1.txt?' + i; link.sheet; document.fonts.size;
               if (i % 100 === 0) document.body.offsetWidth; }
             await done; return [n, await preload('/1.txt?next'), events.error];",
        );
        assert_eq!(result, r#"[1,"load",0]"#);
    });
}

/// Any number of links can wait for one file: the request of the element and one of a preload
/// that follows it are all that the loader has. 32,768 links wait, the others get `error`.
#[test]
fn many_links_wait_for_the_request_of_an_element() {
    on_page_thread(|| {
        let (mut page, site) = open(SCRIPT, true);
        site.take_log();
        // A link that leaves while it waits gets no event.
        let result = run(
            &mut page,
            "const add = (attributes) => {
               const e = Object.assign(document.createElement('link'), attributes);
               e.onload = e.onerror = (e) => { events[e.type] += 1; };
               document.head.append(e); return e;
             };
             const preloads = {rel: 'preload', as: 'style', href: '/gate.css'};
             add({rel: 'stylesheet', href: '/gate.css'}); document.body.offsetWidth;
             const gone = add(preloads); document.body.offsetWidth;
             for (let i = 0; i < 3000; i++) add(preloads);
             document.body.offsetWidth; gone.remove();
             await fetch('/open'); while (events.load < 3001) await new Promise((r) => setTimeout(r, 10));
             return [events.load, events.error];",
        );
        assert_eq!(result, "[3001,0]");
        assert_eq!(site.take_log(), ["gate.css style", "open other"]);
        // The same for a preload in flight that a script took.
        let result = run(
            &mut page,
            "const all = []; const add = () => {
               const e = Object.assign(document.createElement('link'), {rel: 'preload', as: 'script', href: '/gate.js'});
               all.push(new Promise((r) => { e.onload = e.onerror = (e) => r(e.type); }));
               document.head.append(e);
             };
             add(); document.body.offsetWidth;
             const script = document.createElement('script'); script.src = '/gate.js';
             document.head.append(script); document.body.offsetWidth;
             for (let i = 0; i < 32_867; i++) add();
             document.body.offsetWidth; await fetch('/open');
             const types = await Promise.all(all);
             return [types.length, types.filter((t) => t === 'load').length, types.indexOf('error')];",
        );
        assert_eq!(result, "[32868,32768,32768]");
        assert_eq!(site.take_log(), ["gate.js script", "open other"]);
    });
}
