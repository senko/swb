//! The parse of scripts and style sheets on other threads (ADR 0081): a page gives the same log of
//! results, events, errors and positions when its texts are parsed on its own thread, and when the
//! background parse has finished, runs, or has not started at the moment where the page needs it.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{new_page, on_page_thread, settle, value};
use swb_engine::{Background, ClockMode, Page, PageClock, Size, Stage, Url};
use swb_net::{Fetcher, NetError, Request, Response};

const PAGE: &str = "http://page.test/index.html";

/// Text that makes a script long enough for a background parse.
fn padding() -> String {
    format!("/*{}*/\n", "-".repeat(10_000))
}

/// Serves its texts by path: HTML, JavaScript, CSS or (`*.png`) an image type by the extension;
/// `latin*` has the encoding windows-1252.
#[derive(Default)]
struct Site(HashMap<String, Vec<u8>>);

impl Site {
    fn with(mut self, path: &str, body: &str) -> Self {
        self.0.insert(path.to_owned(), body.as_bytes().to_vec());
        self
    }

    /// A script after [`padding`].
    fn script(self, path: &str, body: &str) -> Self {
        let text = padding() + body;
        self.with(path, &text)
    }
}

impl Fetcher for Site {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let path = request.url.path();
        let (status, body) = match self.0.get(path) {
            Some(body) => (200, body.clone()),
            None => (404, b"gone".repeat(1000)),
        };
        let kind = match path.rsplit('.').next() {
            Some("js" | "mjs") => "text/javascript",
            Some("css") => "text/css",
            Some("png") => "image/png",
            _ => "text/html; charset=utf-8",
        };
        Ok(Response {
            url: request.url.clone(),
            status,
            headers: [("content-type", kind)].into_iter().collect(),
            body: body.into(),
            redirected: false,
        })
    }
}

/// The ways to parse: on the page's thread first.
fn ways() -> Vec<(&'static str, Background)> {
    vec![
        ("off", Background::off()),
        ("finished", Background::fixed(Stage::Finished)),
        ("running", Background::fixed(Stage::Running)),
        ("not started", Background::fixed(Stage::NotStarted)),
        ("shared", Background::shared()),
    ]
}

fn open(site: &Arc<Site>, background: Background) -> Page {
    let mut page = new_page(
        Arc::clone(site) as Arc<dyn Fetcher>,
        1,
        Size::new(600.0, 400.0),
    );
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.set_background(background);
    page.navigate(Url::parse(PAGE).unwrap());
    page
}

/// What the page `head` and `body` logs, with the console messages and the page time at the end.
const LOG: &str = "<script>
    const log = [];
    const L = (text) => log.push(String(text));
    addEventListener('error', (e) => {
        if (e.target === window) {
            L(`error ${e.message} ${e.filename} ${e.lineno}:${e.colno} ${e.error && e.error.name}`);
        } else {
            L(`error at ${e.target.id || e.target.localName}`);
        }
    }, true);
    document.addEventListener('load', (e) => L(`load of ${e.target.id}`), true);
    addEventListener('load', () => L('load of the page'));
    document.addEventListener('DOMContentLoaded', () => L('DOMContentLoaded'));
    addEventListener('unhandledrejection', (e) => L(`rejected ${e.reason}`));
</script>";

fn log_of(site: &Arc<Site>, background: Background) -> String {
    let mut page = open(site, background);
    settle(&mut page);
    // A fetch of `import()` does not keep a page from being settled.
    page.run_event_loop(Duration::from_millis(100), Duration::from_secs(20));
    let mut log = value(&mut page, "log.join('\\n')").replace("\\n", "\n");
    for message in page.console_messages() {
        let _ = write!(log, "\nconsole {:?} {}", message.level, message.text);
    }
    let _ = write!(
        log,
        "\ntime {}",
        value(&mut page, "Math.round(performance.now())")
    );
    log
}

/// Checks that the page of `site` logs the same in all ways, and that the log has the lines
/// `expected` in this order (among others).
fn check(site: Site, expected: &[&str]) {
    let site = Arc::new(site);
    let expected: Vec<String> = expected.iter().map(|&s| s.to_owned()).collect();
    on_page_thread(move || {
        let mut first = None;
        for (name, background) in ways() {
            let log = log_of(&site, background);
            let first = first.get_or_insert_with(|| log.clone());
            assert_eq!(&log, first, "{name}");
        }
        let log = first.unwrap();
        let mut lines = log.lines();
        for line in &expected {
            assert!(lines.any(|l| l.contains(line)), "no '{line}' in\n{log}");
        }
    });
}

#[test]
fn classic_scripts_keep_their_order_events_and_errors() {
    let html = format!(
        "<!DOCTYPE html>{LOG}
        <script src=defer1.js defer id=defer1></script>
        <script src=blocking.js id=blocking></script>
        <script src=syntax.js id=syntax></script>
        <script src=throws.js id=throws></script>
        <script src=missing.js id=missing></script>
        <script src=picture.png id=picture></script>
        <script src=defer2.js defer id=defer2></script>
        <script src=async.js async id=async></script>
        <script>L('inline')</script>
        <script src=inserts.js id=inserts></script><p>end"
    );
    let site = Site::default()
        .with("/index.html", &html)
        .script(
            "/blocking.js",
            "L(`blocking ${document.currentScript.id} ${document.querySelector('p')}`);",
        )
        .script("/syntax.js", "L('never');\n  let a; let a;")
        .script(
            "/throws.js",
            "function late() {\n  return null.x;\n}\nL('before'); late();",
        )
        .script("/picture.png", "L('never')")
        .script("/async.js", "var fromAsync = 1;")
        .script(
            "/defer1.js",
            "L(`defer1 ${document.querySelector('p').textContent}`)",
        )
        .script("/defer2.js", "L(new Error('here').stack)")
        .script(
            "/inserts.js",
            "for (const name of ['inserted1', 'inserted2']) {
                const script = document.createElement('script');
                script.src = name + '.js';
                script.id = name;
                script.async = false;
                document.head.append(script);
            }
            L('inserts');",
        )
        .script("/inserted1.js", "L('inserted1')")
        .script("/inserted2.js", "L('inserted2'); } ");
    check(
        site,
        &[
            "blocking blocking null",
            "load of blocking",
            "error Uncaught SyntaxError: Identifier 'a' has already been declared http://page.test/syntax.js 3:14 SyntaxError",
            "load of syntax",
            "before",
            "error Uncaught TypeError: Cannot read properties of null (reading 'x') http://page.test/throws.js 3:15 TypeError",
            "load of throws",
            "error at missing",
            "error at picture",
            "inline",
            "inserts",
            "load of inserts",
            "load of the page",
        ],
    );
}

#[test]
fn deferred_and_inserted_scripts_run_in_their_order() {
    let html = format!(
        "<!DOCTYPE html>{LOG}<script src=defer1.js defer id=defer1></script>
        <script src=defer2.js defer id=defer2></script>"
    );
    let site = Site::default()
        .with("/index.html", &html)
        .script("/defer1.js", "L('defer1')")
        .script("/defer2.js", "L(new Error('here').stack)");
    check(
        site,
        &[
            "defer1",
            "load of defer1",
            "Error: here",
            "at http://page.test/defer2.js:2:3",
            "load of defer2",
            "DOMContentLoaded",
            "load of the page",
        ],
    );
}

#[test]
fn modules_with_cycles_and_errors() {
    let html = format!(
        "<!DOCTYPE html>{LOG}
        <link rel=modulepreload href=shared.mjs>
        <script type=module src=main.mjs id=main></script>
        <script type=module src=syntax.mjs id=syntax></script>
        <script type=module src=child-error.mjs id=child></script>
        <script type=module src=child-missing.mjs id=nochild></script>
        <script type=module src='shared.mjs#again' id=fragment></script>"
    );
    let site = Site::default()
        .with("/index.html", &html)
        .script(
            "/main.mjs",
            "import { a, readB } from './a.mjs'; import './shared.mjs';
             L(`main ${a} ${readB()} ${import.meta.url}`);
             const late = await import('./late.mjs');
             L(`late ${late.default()}`);
             import('./syntax.mjs').catch((e) => L(`import ${e}`));",
        )
        .script(
            "/a.mjs",
            "import { b } from './b.mjs'; export const a = 'A'; export const readB = () => b; L('a');",
        )
        .script(
            "/b.mjs",
            "import { a } from './a.mjs'; export const b = 'B'; export const readA = () => a; L('b');",
        )
        .script("/shared.mjs", "L(`shared ${import.meta.url}`);")
        .script("/late.mjs", "export default () => 'L' + (() => 1)();")
        .script("/syntax.mjs", "export const x = 1;\nexport { nothing };")
        .script("/child-error.mjs", "import './syntax.mjs'; L('never');")
        .script("/child-missing.mjs", "import './missing.mjs'; L('never');");
    check(
        site,
        &[
            "b",
            "a",
            "shared http://page.test/shared.mjs",
            "main A B http://page.test/main.mjs",
            "late L1",
            "import SyntaxError",
        ],
    );
}

#[test]
fn a_script_at_the_nesting_limit() {
    // One of them parses, the other reaches the recursion limit of the page.
    let nested = |depth: usize| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let html = format!(
        "<!DOCTYPE html>{LOG}<script src=ok.js id=ok></script><script src=deep.js id=deep></script>
        <script type=module src=deep.mjs id=module></script>"
    );
    let site = Site::default()
        .with("/index.html", &html)
        .script("/ok.js", &format!("L(({}).length);", nested(1000)))
        .script("/deep.js", &format!("\nL('never', {});", nested(300_000)))
        .script("/deep.mjs", &format!("\nL('never', {});", nested(300_000)));
    check(
        site,
        &[
            "1",
            "load of ok",
            "error Uncaught RangeError",
            "load of deep",
        ],
    );
}

#[test]
fn written_scripts_and_encodings() {
    let html = format!(
        "<!DOCTYPE html><meta charset=windows-1252>{LOG}
        <script>document.write('<script src=written.js id=written><\\/script><p>after');
        L(document.querySelector('p'));</script>
        <script>L(document.querySelector('p').textContent)</script>
        <script src=latin.js></script><script src=bom.js></script><script src=wide.js></script>"
    );
    let mut site = Site::default()
        .with("/index.html", &html)
        .script(
            "/written.js",
            "L(`written ${document.querySelector('p')}`); document.write('<i>1</i>');",
        )
        .with("/bom.js", &format!("\u{feff}{}L('bom \u{e9}');", padding()))
        .with(
            "/wide.js",
            &format!(
                "\u{feff}{}L('wide \u{11f}' + (() => '\u{1f600}')());",
                padding()
            ),
        );
    let latin = [padding().as_bytes(), b"L('latin \xe9');"].concat();
    site.0.insert("/latin.js".to_owned(), latin);
    // The page has the type `text/html; charset=utf-8`, so the scripts without a BOM are UTF-8.
    check(
        site,
        &[
            "null",
            "written null",
            "load of written",
            "after",
            "latin \u{fffd}",
            "bom \u{e9}",
            "wide \u{11f}\u{1f600}",
        ],
    );
}

#[test]
fn a_thousand_scripts() {
    let mut html = format!("<!DOCTYPE html>{LOG}<script>var sum = 0;</script>");
    let mut site = Site::default();
    for index in 0..1000 {
        let kind = ["", "defer", "async", "type=module"][index % 4];
        let _ = write!(html, "<script src=s{index}.js {kind}></script>");
        site = site.script(
            &format!("/s{index}.js"),
            &format!("(() => {{ const add = (n) => {{ sum += n; }}; add({index}); }})();"),
        );
    }
    html.push_str("<script>addEventListener('load', () => L(`sum ${sum}`))</script>");
    // The order of async scripts is that of their arrival: one network thread.
    check(site.with("/index.html", &html), &["sum 499500"]);
}

#[test]
fn a_panic_of_the_parse_fails_the_script_only() {
    let html = format!(
        "<!DOCTYPE html>{LOG}<link rel=stylesheet href=s.css id=sheet>
        <script src=classic.js id=classic></script>
        <script type=module src=module.mjs id=module></script>
        <script>L('inline')</script><p id=p>text"
    );
    let css = format!("{}#p {{ color: rgb(1, 2, 3) }}", padding());
    let site = Arc::new(
        Site::default()
            .with("/index.html", &html)
            .script("/classic.js", "L('never')")
            .script("/module.mjs", "L('never')")
            .with("/s.css", &css),
    );
    on_page_thread(move || {
        let log = log_of(&site, Background::fixed(Stage::Panicked));
        for line in [
            "error at classic",
            "error at module",
            "inline",
            "load of the page",
        ] {
            assert!(log.contains(line), "no '{line}' in\n{log}");
        }
        assert!(!log.contains("never"), "{log}");
    });
}

#[test]
fn style_sheets_give_the_same_styles_and_rules() {
    let rules: String = (0..300).fold(String::new(), |mut css, index| {
        let _ = writeln!(
            css,
            ".c{index} {{ color: rgb({}, 1, 2); margin: 1px }}",
            index % 256
        );
        css
    });
    let html = format!(
        "<!DOCTYPE html>{LOG}<link rel=stylesheet href=a.css id=a>
        <link rel=stylesheet href=missing.css id=missing>
        <script>
            const sheet = document.styleSheets[0];
            L(sheet.cssRules.length);
            L(sheet.cssRules[299].cssText);
            L(getComputedStyle(document.documentElement).color);
        </script>
        <body class=c7><script>
            L(getComputedStyle(document.body).color);
            sheet.insertRule('body {{ color: red !important }}', 300);
            L(getComputedStyle(document.body).color);
        </script>"
    );
    let site = Site::default()
        .with("/index.html", &html)
        .with("/a.css", &rules);
    check(
        site,
        &[
            "load of a",
            "300",
            ".c299 { color: rgb(43, 1, 2); margin: 1px; }",
            "rgb(0, 0, 0)",
            "rgb(7, 1, 2)",
            "rgb(255, 0, 0)",
        ],
    );
}

/// A page that is closed, or navigates, while its scripts are parsed or wait, holds nothing up.
#[test]
fn a_closed_page_drops_its_scripts() {
    let big = format!(
        "var never = [{}];",
        "function (a, b) { return a + b * 2; }, ".repeat(40_000)
    );
    let mut html = "<!DOCTYPE html>".to_owned();
    let mut site = Site::default().with("/other.html", "<!DOCTYPE html><title>Other</title>");
    for index in 0..30 {
        let _ = write!(html, "<script src=s{index}.js defer></script>");
        site = site.with(&format!("/s{index}.js"), &big);
    }
    let site = Arc::new(site.with("/index.html", &html));
    on_page_thread(move || {
        for background in [
            Background::shared(),
            Background::fixed(Stage::Running),
            Background::fixed(Stage::NotStarted),
        ] {
            let started = Instant::now();
            let mut page = open(&site, background.clone());
            // Some responses arrive, no script runs.
            for _ in 0..20 {
                page.pump();
                std::thread::park_timeout(Duration::from_millis(1));
            }
            page.navigate(Url::parse("http://page.test/other.html").unwrap());
            settle(&mut page);
            assert_eq!(page.title(), "Other");
            assert_eq!(value(&mut page, "typeof never"), r#""undefined""#);
            let mut page = open(&site, background);
            page.pump();
            drop(page);
            assert!(started.elapsed() < Duration::from_secs(20));
        }
    });
}

/// The page's color comes from a sheet that is parsed while the page waits for it.
#[test]
fn the_first_rendering_waits_for_a_running_parse() {
    let css = format!("{}#p {{ color: rgb(1, 2, 3) }}", padding());
    let site = Arc::new(
        Site::default()
            .with(
                "/index.html",
                "<!DOCTYPE html><link rel=stylesheet href=s.css><p id=p>text",
            )
            .with("/s.css", &css),
    );
    on_page_thread(move || {
        for (name, background) in ways() {
            let mut page = open(&site, background);
            settle(&mut page);
            assert_eq!(
                value(&mut page, "getComputedStyle(p).color"),
                r#""rgb(1, 2, 3)""#,
                "{name}"
            );
        }
    });
}

/// The preload does not parse; the script or the sheet that takes its response is parsed on
/// another thread like any other (ADR 0084): with the preload complete (`later`) and in flight.
#[test]
fn preloaded_scripts_and_sheets() {
    let html = format!(
        "<!DOCTYPE html>{LOG}
        <link rel=preload as=script href=first.js id=p1>
        <link rel=preload as=script href=module.mjs crossorigin id=p2>
        <link rel=preload as=script href=syntax.js id=p3>
        <link rel=preload as=style href=s.css id=p4>
        <script src=first.js id=first></script>
        <script type=module src=module.mjs id=module></script>
        <script src=syntax.js id=syntax></script>
        <p id=text>text</p>
        <link rel=stylesheet href=s.css id=sheet onload=\"L(getComputedStyle(text).color)\">
        <script>function use() {{
            const script = document.createElement('script');
            script.src = 'later.js';
            script.id = 'later';
            document.head.append(script);
        }}</script>
        <link rel=preload as=script href=later.js id=p5 onload='use()'>"
    );
    let css = format!("{}#text {{ color: rgb(1, 2, 3) }}", padding());
    let site = Site::default()
        .with("/index.html", &html)
        .with("/s.css", &css)
        .script("/first.js", "L(new Error('first').stack)")
        .script("/module.mjs", "export {}; L(new Error('module').stack)")
        .script("/syntax.js", "L('never');\n  let a; let a;")
        .script("/later.js", "L(new Error('later').stack)");
    let site = Arc::new(site);
    on_page_thread(move || {
        let mut first = None;
        for (name, background) in ways() {
            let log = log_of(&site, background);
            // The network thread and the page race for the order of the loads. The quotes around
            // the log are not part of its first and last line.
            let log = log.trim_matches('"');
            let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
            lines.sort();
            let first = first.get_or_insert_with(|| lines.clone());
            assert_eq!(&lines, first, "{name}");
        }
        let lines = first.unwrap();
        for line in [
            "Error: first",
            "    at http://page.test/first.js:2:3",
            "Error: module",
            "    at http://page.test/module.mjs:2:14",
            "load of syntax",
            "Error: later",
            "    at http://page.test/later.js:2:3",
            "load of later",
            "rgb(1, 2, 3)",
            "load of p5",
        ] {
            assert!(
                lines.iter().any(|l| l.contains(line)),
                "no '{line}' in {lines:#?}"
            );
        }
    });
}
