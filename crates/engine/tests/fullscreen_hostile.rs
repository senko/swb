//! M15 step 5 (ADR 0048 section 10): hostile use of the Fullscreen API. No
//! panic, no hang, and the work stays bounded: requests in a loop with an
//! activation each, a stack of many levels and the removal of its root, a
//! request from a handler of `fullscreenchange`, an exit while a request
//! waits, and a request on a node of a document without a browsing context.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::media_probe::evaluate_strict as evaluate;
use common::{OnePage, new_page, on_page_thread};
use serde_json::{Value, json};
use swb_engine::{ClockMode, Page, PageClock, Size, Url};

/// A page with the markup `body` and the script `script`, in virtual time.
fn open(body: &str, script: &str) -> Page {
    let html =
        format!("<!DOCTYPE html><body style='margin:0'>{body}<script>{script}</script></body>");
    let mut page = new_page(
        Arc::new(OnePage::with_data_urls(html)),
        2,
        Size::new(400.0, 300.0),
    );
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.set_evaluation_activation(true);
    page.navigate(Url::parse(common::CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page.run_event_loop(Duration::from_millis(1), Duration::from_secs(60));
    page
}

fn settle(page: &mut Page) {
    page.run_event_loop(Duration::from_millis(100), Duration::from_secs(60));
}

#[test]
fn requests_in_a_loop_with_an_activation_each_stay_bounded() {
    on_page_thread(|| {
        let mut page = open(
            "<button id=b style='width:50px;height:20px'>b</button><div id=a></div><div id=c></div>",
            "window.R = []; const els = ['a', 'c', 'b'].map((i) => document.getElementById(i));
             document.getElementById('b').addEventListener('click', () => {
               for (let i = 0; i < 3; i++) els[i % 3].requestFullscreen().then(() => R.push('ok'), (e) => R.push(e.name));
             });",
        );
        let started = Instant::now();
        for _ in 0..200 {
            page.click(10.0, 10.0);
            settle(&mut page);
            // The fullscreen element covers the button: leave it for the
            // next click.
            evaluate(&mut page, "document.exitFullscreen().catch(() => {}); true");
            settle(&mut page);
        }
        // One click: one activation: the first request passes, the others
        // reject; every click is a new activation.
        let results = evaluate(
            &mut page,
            "[R.length, R.filter((x) => x === 'ok').length, document.fullscreenElement && document.fullscreenElement.id]",
        );
        assert_eq!(results[0], 600);
        assert_eq!(results[1], 200, "one request of each click passes");
        assert_eq!(results[2], Value::Null);
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the loop took too long"
        );
    });
}

#[test]
fn a_deep_stack_and_the_removal_of_its_root_subtree() {
    on_page_thread(|| {
        let mut page = open(
            "<button id=b style='width:50px;height:20px'>b</button><div id=root></div>",
            "window.N = 0; window.EV = 0;
             let parent = document.getElementById('root');
             for (let i = 0; i < 400; i++) { const d = document.createElement('div'); d.id = 'n' + i; parent.append(d); parent = d; }
             document.addEventListener('fullscreenchange', () => { EV++; });
             document.getElementById('b').addEventListener('click', () => { document.getElementById('n' + N++).requestFullscreen().catch(() => {}); });",
        );
        for _ in 0..300 {
            page.click(10.0, 10.0);
            settle(&mut page);
        }
        // The stack is capped (256 levels); the rest rejects.
        let depth = evaluate(
            &mut page,
            "(async () => { let n = 0; while (document.fullscreenElement) { await document.exitFullscreen().catch(() => {}); n++; if (n > 1000) break; await new Promise((r) => setTimeout(r)); } return n; })()",
        );
        assert!(depth.as_u64().unwrap() <= 256, "{depth}");
        // Again, then remove the root's subtree in one step.
        for _ in 0..40 {
            evaluate(&mut page, "N = 0; true");
            page.click(10.0, 10.0);
            settle(&mut page);
        }
        evaluate(&mut page, "document.getElementById('root').remove(); true");
        settle(&mut page);
        assert_eq!(
            evaluate(&mut page, "document.fullscreenElement"),
            Value::Null
        );
        // No element is fullscreen any more.
        assert_eq!(
            evaluate(&mut page, "document.querySelectorAll(':fullscreen').length"),
            json!(0)
        );
    });
}

#[test]
fn a_request_from_a_fullscreenchange_handler() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a></div><div id=b></div>",
            "window.L = []; window.A = document.getElementById('a'); window.B = document.getElementById('b');
             document.addEventListener('fullscreenchange', () => {
               L.push(document.fullscreenElement && document.fullscreenElement.id);
               if (L.length < 20) B.requestFullscreen().then(() => L.push('then'), (e) => L.push(e.name));
             });",
        );
        evaluate(&mut page, "A.requestFullscreen().catch(() => {}); true");
        settle(&mut page);
        // The first request passes; the handler's request has no activation
        // (the first consumed it) and rejects; the rejection fires an error
        // event, not a change event.
        let log = evaluate(&mut page, "L");
        assert_eq!(log, json!(["a", "TypeError"]), "{log}");
    });
}

#[test]
fn an_exit_while_a_request_waits() {
    on_page_thread(|| {
        let mut page = open("<div id=a></div>", "");
        let out = evaluate(
            &mut page,
            "(async () => { const a = document.getElementById('a');
               const r = a.requestFullscreen().then(() => 'ok', (e) => e.name);
               const x = document.exitFullscreen().then(() => 'exit ok', (e) => e.name);
               const results = await Promise.all([r, x]);
               await new Promise((r) => setTimeout(r, 100));
               return [...results, document.fullscreenElement && document.fullscreenElement.id]; })()",
        );
        // The exit finds no fullscreen element when it is called: it
        // rejects, as in the specification. The request goes through.
        assert_eq!(out, json!(["ok", "TypeError", "a"]), "{out}");
    });
}

/// The user presses Escape while the most requests that a document can queue
/// (256) wait for the next rendering update: every promise rejects with a
/// `TypeError` at that update (review fix: they used to stay pending for
/// ever, with their entries as GC roots), nothing becomes fullscreen, and the
/// next request works.
#[test]
fn escape_rejects_the_requests_that_wait() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a></div>",
            "window.R = []; window.A = document.getElementById('a');",
        );
        // No rendering update runs between the evaluations: each is one
        // activation and queues one request that passes its checks.
        for _ in 0..256 {
            evaluate(
                &mut page,
                "A.requestFullscreen().then(() => R.push('ok'), (e) => R.push(e.name)); true",
            );
        }
        // The 257th finds the queue full and rejects at once, in its task.
        evaluate(
            &mut page,
            "A.requestFullscreen().then(() => R.push('ok'), (e) => R.push(e.name)); true",
        );
        // Escape before any update.
        page.exit_fullscreen_fully();
        settle(&mut page);
        let out = evaluate(
            &mut page,
            "[R.length, R.filter((x) => x === 'TypeError').length, document.fullscreenElement]",
        );
        assert_eq!(out, json!([257, 257, null]), "{out}");
        // The queue is empty: a request goes through.
        let again = evaluate(
            &mut page,
            "(async () => { await A.requestFullscreen(); return document.fullscreenElement.id; })()",
        );
        assert_eq!(again, json!("a"));
    });
}

/// A navigation or the removal of the frame whose document is fullscreen
/// ends the fullscreen state of the window too (review fix: the parent kept
/// the `iframe` as its fullscreen element, and the GUI kept the toolbar
/// hidden over the new document): `Page::is_fullscreen` is what the GUI
/// follows.
#[test]
fn a_fullscreen_frame_that_navigates_or_goes_leaves_fullscreen() {
    on_page_thread(|| {
        for change in [
            "f.srcdoc = '<p id=q>new</p>'",
            "f.src = 'about:blank'",
            "f.contentWindow.location.href = 'about:blank'",
            "f.remove()",
        ] {
            let mut page = open(
                "<iframe id=f srcdoc='<div id=p>p</div>' allowfullscreen width=100 height=60></iframe>",
                "window.f = document.getElementById('f');",
            );
            settle(&mut page);
            evaluate(
                &mut page,
                "f.contentDocument.getElementById('p').requestFullscreen().catch(() => {}); true",
            );
            settle(&mut page);
            assert!(page.is_fullscreen(), "{change}: entered");
            evaluate(&mut page, &format!("{change}; true"));
            settle(&mut page);
            assert!(!page.is_fullscreen(), "{change}: left");
            assert_eq!(
                evaluate(
                    &mut page,
                    "[document.fullscreenElement, document.querySelectorAll(':fullscreen').length]"
                ),
                json!([null, 0]),
                "{change}"
            );
        }
    });
}

#[test]
fn a_node_of_a_document_without_a_browsing_context() {
    on_page_thread(|| {
        let mut page = open("<div id=a></div>", "");
        let out = evaluate(
            &mut page,
            "(async () => { const d = document.implementation.createHTMLDocument('x');
               const results = [];
               for (const e of [d.body, d.documentElement, document.createElement('template').content.appendChild(document.createElement('p'))]) {
                 results.push(await e.requestFullscreen().then(() => 'ok', (err) => err.name));
               }
               results.push(d.fullscreenEnabled, d.fullscreenElement);
               // A node adopted into another document and removed again.
               const a = document.getElementById('a');
               d.body.append(a);
               results.push(await a.requestFullscreen().then(() => 'ok', (err) => err.name));
               return results; })()",
        );
        assert_eq!(
            out,
            json!([
                "TypeError",
                "TypeError",
                "TypeError",
                false,
                null,
                "TypeError"
            ]),
            "{out}"
        );
        // The page still works.
        assert_eq!(evaluate(&mut page, "1 + 1").as_i64(), Some(2));
    });
}
