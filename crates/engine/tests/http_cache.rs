//! Pages with the HTTP cache (ADR 0084), what the probe cases cannot show: pages without a cache
//! and without JavaScript, a navigation during a special load, and a recorded page with a cache
//! before it. The behaviour against Chromium is in
//! `crates/automation/tests/http_cache_probe.rs`, the rules are in `swb-net`.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use swb_engine::{Page, Size, Url};
use swb_net::{
    CacheLimits, CachingFetcher, Destination, Fetcher, HttpCache, NetError, ReplayFetcher, Request,
    Response,
};

mod common;
use common::{new_page, on_page_thread, until, value};

const WAIT: Duration = Duration::from_secs(60);

/// A server at `http://a.test`. The query of a URL is the `Cache-Control` of its answer, and each has
/// the `ETag` `"t"`. What is at `/gate...` waits until [`Site::open`] is called.
#[derive(Default)]
struct Site {
    /// The path, and what the request says about caches.
    log: Mutex<Vec<String>>,
    open: Mutex<bool>,
    opened: Condvar,
}

const PAGE: &str = "<!DOCTYPE html><link rel=stylesheet href='a.css?max-age=9'>\
    <link rel=stylesheet href='n.css'><script src='b.js?max-age=9'></script>\
    <link rel=prefetch href='p.js?max-age=9'><p>x</p>";

fn body(path: &str) -> (&'static str, String) {
    let text = |text: &str| text.to_owned();
    match path {
        "/a.css" | "/n.css" | "/s.css" => ("text/css", text("p { color: rgb(1, 2, 3) }")),
        "/b.js" | "/p.js" | "/s.js" | "/gate.js" => {
            ("text/javascript", text("window.n = (window.n || 0) + 1"))
        }
        "/page" => ("text/html", text(PAGE)),
        "/inner" => ("text/html", PAGE.replace("rel=prefetch", "rel=x")),
        "/gated" => (
            "text/html",
            format!(
                "{}<script src=gate.js></script>",
                PAGE.replace("rel=prefetch", "rel=x")
            ),
        ),
        "/frames" => (
            "text/html",
            text("<!DOCTYPE html><iframe src=inner></iframe>"),
        ),
        _ => ("text/html", text("<!DOCTYPE html><p>empty</p>")),
    }
}

impl Fetcher for Site {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let path = request.url.path();
        let mut line = path.to_owned();
        for name in ["cache-control", "pragma", "if-none-match", "sec-purpose"] {
            let computed = request.computed_headers();
            let computed = computed.iter().find(|(n, _)| *n == name);
            let value = request
                .headers
                .get(name)
                .or(computed.map(|(_, v)| v.as_str()));
            line.extend(value.map(|value| format!(" {value}")));
        }
        self.log.lock().unwrap().push(line);
        if path.starts_with("/gate.") {
            let open = self.open.lock().unwrap();
            let wait = self.opened.wait_timeout_while(open, WAIT, |open| !*open);
            assert!(!wait.unwrap().1.timed_out());
        }
        let (kind, text) = body(path);
        let control = request.url.query().unwrap_or("no-transform");
        let confirmed = request.headers.contains("if-none-match");
        Ok(Response {
            url: request.url.clone(),
            status: if confirmed { 304 } else { 200 },
            headers: [
                ("content-type", kind),
                ("cache-control", control),
                ("etag", "\"t\""),
            ]
            .into_iter()
            .collect(),
            body: text.into_bytes().into(),
            redirected: false,
        })
    }
}

impl Site {
    /// The requests since the last call, sorted.
    fn requests(&self) -> Vec<String> {
        let mut log = std::mem::take(&mut *self.log.lock().unwrap());
        log.sort();
        log
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

fn with_cache(site: &Arc<Site>) -> Arc<dyn Fetcher> {
    let cache = HttpCache::new(CacheLimits::default());
    Arc::new(CachingFetcher::new(Arc::clone(site), Arc::new(cache)))
}

fn page(fetcher: Arc<dyn Fetcher>, javascript: bool) -> Page {
    let mut page = new_page(fetcher, 4, Size::new(600.0, 400.0));
    page.set_javascript(javascript);
    page
}

fn url(path: &str) -> Url {
    Url::parse(&format!("http://a.test/{path}")).unwrap()
}

/// Waits for the load and the layout after it.
fn load(page: &mut Page) {
    for _ in 0..2 {
        assert!(page.wait_until_idle(Duration::from_millis(50), WAIT));
        page.update_layout();
    }
    assert_eq!(page.error(), None);
}

/// Without a cache nothing of it happens: each visit, each reload and each way back asks for every
/// file, without headers for caches, the cache modes of `fetch()` change nothing, equal requests
/// stay apart, and a prefetch link does nothing. (The requests are those before the cache came.)
#[test]
fn a_page_without_a_cache() {
    on_page_thread(|| {
        let site = Arc::new(Site::default());
        let mut page = page(Arc::clone(&site) as Arc<dyn Fetcher>, true);
        let all = ["/a.css", "/b.js", "/n.css", "/page"];
        for visit in 0..4 {
            match visit {
                0 | 1 => page.navigate(url("page?max-age=9")),
                2 => page.reload(),
                _ => page.reload_around_cache(),
            }
            load(&mut page);
            assert_eq!(site.requests(), all, "{visit}");
        }
        page.navigate(url("other"));
        load(&mut page);
        assert!(page.go_back());
        load(&mut page);
        assert_eq!(
            site.requests(),
            ["/a.css", "/b.js", "/n.css", "/other", "/page"]
        );
        let results = value(
            &mut page,
            "(async () => { const all = [];
             for (const cache of ['default', 'no-store', 'reload', 'no-cache', 'force-cache',
                                  'only-if-cached']) {
                 const answer = await fetch('x?max-age=9', { cache, mode: 'same-origin' });
                 await answer.text();
                 all.push(answer.status);
             }
             const add = (tag, attrs) => new Promise((done) => {
                 const e = Object.assign(document.createElement(tag), attrs, { onload: done });
                 document.head.append(e);
             });
             const two = (...a) => Promise.all([add(...a), add(...a)]);
             await two('script', { src: 's.js' });
             await two('link', { rel: 'stylesheet', href: 's.css' });
             const entry = performance.getEntriesByName(location.origin + '/x?max-age=9')[1];
             return [...all, n, entry.deliveryType, entry.transferSize > 300].join(); })()",
        );
        assert_eq!(results, "\"200,200,200,200,200,200,3,,true\"");
        let mut expected = vec!["/s.css", "/s.css", "/s.js", "/s.js"];
        expected.extend(["/x"; 6]);
        assert_eq!(site.requests(), expected);
    });
}

/// The same page with a cache, in both settings of JavaScript: without scripts there is no `load`
/// event, and the end of the loads ends the special rules.
#[test]
fn a_page_with_a_cache_and_without_javascript() {
    for javascript in [true, false] {
        on_page_thread(move || {
            let site = Arc::new(Site::default());
            let mut page = page(with_cache(&site), javascript);
            page.navigate(url("page?max-age=9"));
            load(&mut page);
            let all = ["/a.css", "/b.js", "/n.css", "/p.js prefetch", "/page"];
            let all = all
                .iter()
                .filter(|line| javascript || !line.contains(".js"));
            let prefetch = ["/p.js prefetch"].iter().filter(|_| !javascript);
            let mut all: Vec<_> = all.chain(prefetch).collect();
            all.sort();
            // The prefetch comes after the load, which does not wait for it.
            let mut log = Vec::new();
            common::wait_for("the prefetch", WAIT, || {
                load(&mut page);
                log.extend(site.requests());
                log.len() >= all.len()
            });
            log.sort();
            assert_eq!(log.iter().collect::<Vec<_>>(), all);
            page.navigate(url("page?max-age=9"));
            load(&mut page);
            assert_eq!(site.requests(), ["/n.css \"t\""]);
            page.reload();
            load(&mut page);
            let reload = ["/n.css \"t\"", "/page max-age=0 \"t\""];
            assert_eq!(site.requests(), reload);
            page.reload_around_cache();
            load(&mut page);
            let around = ["/a.css", "/b.js", "/n.css", "/page"];
            let around = around
                .iter()
                .filter(|line| javascript || !line.contains(".js"));
            let around: Vec<_> = around.map(|l| format!("{l} no-cache no-cache")).collect();
            // (The prefetch is there, and fresh.)
            assert_eq!(site.requests(), around);
            // The next one is a normal reload again.
            page.reload();
            load(&mut page);
            assert_eq!(site.requests(), reload);
            page.navigate(url("other"));
            load(&mut page);
            site.requests();
            assert!(page.go_back());
            load(&mut page);
            assert_eq!(site.requests(), [] as [String; 0]);
            assert!(page.go_forward());
            load(&mut page);
            assert_eq!(site.requests(), [] as [String; 0]);
        });
    }
}

/// A reload while the way back is pending repeats it, at its place in the history: the document is
/// validated, or comes around the cache with all that it loads.
#[test]
fn a_reload_of_a_pending_traversal() {
    on_page_thread(|| {
        let site = Arc::new(Site::default());
        let mut page = page(with_cache(&site), true);
        page.navigate(url("inner?max-age=9"));
        load(&mut page);
        for around in [false, true] {
            page.navigate(url("other"));
            load(&mut page);
            site.requests();
            assert!(page.go_back());
            if around {
                page.reload_around_cache();
            } else {
                page.reload();
            }
            load(&mut page);
            let expected: &[&str] = if around {
                &[
                    "/a.css no-cache no-cache",
                    "/b.js no-cache no-cache",
                    "/inner no-cache no-cache",
                    "/n.css no-cache no-cache",
                ]
            } else {
                &["/inner max-age=0 \"t\"", "/n.css \"t\""]
            };
            assert_eq!(site.requests(), expected);
            assert!(page.can_go_forward() && !page.can_go_back());
        }
    });
}

/// A page gets events for a limited number of prefetch links; more of them, for other files or for
/// one file, get `error`. A link for a file that waits already needs no place for a file.
#[test]
fn many_prefetch_links() {
    on_page_thread(|| {
        // The URL of link number `i`, the number of links, and what comes: requests, `load`, `error`.
        for (href, links, expected) in [
            ("i % 4100", 8200, (4096, 8192, 8)),
            ("0", 16_400, (1, 16_384, 16)),
        ] {
            let site = Arc::new(Site::default());
            let mut page = page(with_cache(&site), true);
            page.navigate(url("other"));
            load(&mut page);
            site.requests();
            let script = format!(
                "window.ends = {{ load: 0, error: 0 }};
                 const all = document.createDocumentFragment();
                 for (let i = 0; i < {links}; i++) {{
                     const link = document.createElement('link');
                     link.rel = 'prefetch';
                     link.href = 'p.js?max-age=99&' + ({href});
                     link.onload = link.onerror = (e) => {{ ends[e.type]++; }};
                     all.append(link);
                 }}
                 document.head.append(all); 1"
            );
            assert_eq!(value(&mut page, &script), "1");
            let ended = format!("ends.load + ends.error == {links}");
            until(&mut page, &ended, WAIT, |page| {
                page.run_event_loop(Duration::from_millis(1), Duration::from_millis(20));
            });
            let (requests, loads, errors) = expected;
            assert_eq!(site.requests().len(), requests);
            let ends = value(&mut page, "ends.load + ' ' + ends.error");
            assert_eq!(ends, format!("\"{loads} {errors}\""));
        }
    });
}

/// The documents of frames follow the load of the page that they are a part of.
#[test]
fn the_frames_of_a_page() {
    on_page_thread(|| {
        let site = Arc::new(Site::default());
        let mut page = page(with_cache(&site), true);
        page.navigate(url("frames"));
        load(&mut page);
        site.requests();
        page.navigate(url("other"));
        load(&mut page);
        assert_eq!(site.requests(), ["/other"]);
        assert!(page.go_back());
        load(&mut page);
        assert_eq!(site.requests(), [] as [String; 0]);
        // After the load the normal rules are back, in the frame too.
        let script = "(async () => { for (const w of [window, frames[0]])
            await (await w.fetch('n.css')).text(); return 1; })()";
        assert_eq!(value(&mut page, script), "1");
        assert_eq!(site.requests(), ["/n.css \"t\"", "/n.css \"t\""]);
        page.reload_around_cache();
        load(&mut page);
        let around = site.requests();
        assert!(
            around.contains(&"/inner no-cache no-cache".to_owned()),
            "{around:?}"
        );
        assert!(
            around.contains(&"/b.js no-cache no-cache".to_owned()),
            "{around:?}"
        );
    });
}

/// A page that goes away before its `load` leaves its cache mode behind, and so does a stop.
#[test]
fn a_navigation_during_a_special_load() {
    on_page_thread(|| {
        for stop in [false, true] {
            let site = Arc::new(Site::default());
            let mut page = page(with_cache(&site), true);
            site.open();
            page.navigate(url("gated"));
            load(&mut page);
            *site.open.lock().unwrap() = false;
            site.requests();
            page.reload_around_cache();
            let mut log = Vec::new();
            until(
                &mut page,
                "document.readyState == 'loading'",
                WAIT,
                |page| {
                    page.run_event_loop(Duration::from_millis(1), Duration::from_millis(5));
                    log.extend(site.requests());
                },
            );
            if stop {
                page.stop();
            }
            page.navigate(url("inner?max-age=9"));
            site.open();
            load(&mut page);
            log.extend(site.requests());
            assert!(log.contains(&"/inner".to_owned()), "{stop} {log:?}");
            page.navigate(url("inner?max-age=9"));
            load(&mut page);
            assert_eq!(site.requests(), ["/n.css \"t\""], "{stop}");
        }
    });
}

/// Recorded responses with headers for caches, and the number of requests that reach them.
struct Recorded {
    replay: ReplayFetcher,
    /// The headers that the answer to a request gets. (The recordings keep only the type and the
    /// `Location` of a response: docs/testing.md.)
    headers: fn(&Request) -> Option<(&'static str, &'static str)>,
    log: Mutex<Vec<String>>,
}

impl Fetcher for Recorded {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let mut response = self.replay.fetch(request)?;
        self.log.lock().unwrap().push(request.url.path().to_owned());
        if let Some((name, value)) = (self.headers)(request) {
            response.headers.append(name, value);
        }
        Ok(response)
    }
}

/// The second visit of a recorded page asks the server only for what is not fresh: the cache
/// works before recorded responses.
#[test]
fn the_second_visit_of_a_recorded_page() {
    let dir = common::repo_root().join("fixtures/js/hacker-news");
    if !dir.join("manifest.json").is_file() {
        eprintln!("skipped: no fixture {}", dir.display());
        return;
    }
    on_page_thread(move || {
        let visits = |headers| {
            let recorded = Arc::new(Recorded {
                replay: ReplayFetcher::load(&dir).unwrap(),
                headers,
                log: Mutex::default(),
            });
            let cache = HttpCache::new(CacheLimits::default());
            let fetcher = CachingFetcher::new(Arc::clone(&recorded), Arc::new(cache));
            let mut page = page(Arc::new(fetcher), true);
            [(); 2].map(|()| {
                page.navigate(Url::parse("https://news.ycombinator.com/").unwrap());
                load(&mut page);
                let mut log = std::mem::take(&mut *recorded.log.lock().unwrap());
                log.sort();
                log
            })
        };
        let all = [
            "/",
            "/hn.js",
            "/news.css",
            "/s.gif",
            "/triangle.svg",
            "/y18.svg",
        ];
        assert_eq!(visits(|_| None), [all, all]);
        let fresh = visits(|request| {
            let document = request.destination == Destination::Document;
            (!document).then_some(("Cache-Control", "max-age=315360000"))
        });
        assert_eq!(fresh[0], all);
        assert_eq!(fresh[1], ["/"]);
    });
}
