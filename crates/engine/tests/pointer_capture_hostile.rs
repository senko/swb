//! M15 step 6a: hostile use of pointer capture. No panic, no hang, and the work stays bounded:
//! 100,000 calls of the three methods in one handler, a press and a release in a loop with a
//! capture on a new element each time (the old target is removed), a capture target that leaves
//! the document while the button is held, a capture request from the handlers of
//! `gotpointercapture` and `lostpointercapture` that asks again, and a handler that moves the
//! capture to another element at each `pointermove`.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::media_probe::evaluate_strict as evaluate;
use common::{OnePage, new_page, on_page_thread};
use serde_json::json;
use swb_engine::{ClockMode, Modifiers, MouseButton, Page, PageClock, Size, Url};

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
    page.navigate(Url::parse(common::CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(30)));
    page.run_event_loop(Duration::from_millis(1), Duration::from_secs(60));
    page
}

fn settle(page: &mut Page) {
    page.run_event_loop(Duration::from_millis(50), Duration::from_secs(60));
}

fn press(page: &mut Page, x: f32, y: f32) {
    page.mouse_move(x, y);
    page.mouse_down(x, y, MouseButton::Primary, Modifiers::NONE, 1);
}

fn release(page: &mut Page, x: f32, y: f32) {
    page.mouse_up(x, y, MouseButton::Primary);
}

#[test]
fn a_hundred_thousand_calls_in_one_handler_stay_bounded() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a style='width:100px;height:100px'></div>",
            "window.R = null; a.addEventListener('pointerdown', (e) => {
               let n = 0;
               for (let i = 0; i < 100000; i++) {
                 a.setPointerCapture(e.pointerId); if (a.hasPointerCapture(e.pointerId)) n++;
                 a.releasePointerCapture(e.pointerId);
                 try { a.setPointerCapture(i + 2); } catch (x) { n += 0; }
               }
               a.setPointerCapture(e.pointerId);
               R = n;
             });",
        );
        let started = Instant::now();
        press(&mut page, 10.0, 10.0);
        settle(&mut page);
        assert_eq!(evaluate(&mut page, "R"), json!(100_000));
        assert_eq!(evaluate(&mut page, "a.hasPointerCapture(1)"), json!(true));
        release(&mut page, 10.0, 10.0);
        settle(&mut page);
        assert_eq!(evaluate(&mut page, "a.hasPointerCapture(1)"), json!(false));
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    });
}

#[test]
fn presses_with_a_new_capture_target_each_time_and_removals_stay_bounded() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=host style='width:100px;height:100px'></div>",
            "window.LOG = {got: 0, lost: 0, lostAtDocument: 0};
             document.addEventListener('gotpointercapture', () => LOG.got++, true);
             document.addEventListener('lostpointercapture', (e) => { LOG.lost++; if (e.target === document) LOG.lostAtDocument++; }, true);
             let n = 0;
             host.addEventListener('pointerdown', (e) => {
               const t = document.createElement('div'); t.id = 't' + n++;
               host.appendChild(t); t.setPointerCapture(e.pointerId);
               if (n % 2) t.remove();
             });",
        );
        let started = Instant::now();
        for _ in 0..300 {
            press(&mut page, 10.0, 10.0);
            page.mouse_move(20.0, 20.0);
            release(&mut page, 20.0, 20.0);
            page.mouse_move(10.0, 10.0);
        }
        settle(&mut page);
        let log = evaluate(&mut page, "LOG");
        // The elements that stayed (every second press) got the capture and lost it at the
        // release; the removed ones never became the target.
        assert_eq!(log["got"], 150);
        assert_eq!(log["lost"], 150);
        assert_eq!(log["lostAtDocument"], 0);
        assert!(started.elapsed() < Duration::from_secs(30));
    });
}

#[test]
fn a_target_that_leaves_while_the_button_is_held_loses_the_capture_at_the_document() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a style='width:100px;height:100px'></div>",
            "window.LOG = [];
             document.addEventListener('lostpointercapture', (e) => LOG.push(e.target === document ? 'document' : e.target.id), true);
             a.addEventListener('pointerdown', (e) => a.setPointerCapture(e.pointerId));",
        );
        press(&mut page, 10.0, 10.0);
        evaluate(&mut page, "a.remove(); true");
        page.mouse_move(50.0, 50.0);
        release(&mut page, 50.0, 50.0);
        settle(&mut page);
        assert_eq!(evaluate(&mut page, "LOG"), json!(["document"]));
        // The next press captures again, and the page still works.
        evaluate(
            &mut page,
            "document.body.insertAdjacentHTML('afterbegin', '<div id=b style=\"width:80px;height:80px\"></div>'); b.addEventListener('pointerdown', (e) => b.setPointerCapture(e.pointerId)); true",
        );
        press(&mut page, 10.0, 10.0);
        assert_eq!(evaluate(&mut page, "b.hasPointerCapture(1)"), json!(true));
        release(&mut page, 10.0, 10.0);
    });
}

/// Pointer Events "implicit release of pointer capture": every release of the last button ends
/// the capture, also one that no listener sees. A timer asks for a capture while the press of a
/// default control goes on (the press and the release give the page no event); the release then
/// clears the request, and the next move does not make it a capture.
#[test]
fn the_release_of_a_press_on_a_default_control_clears_a_pending_capture() {
    on_page_thread(|| {
        let mut page = open(
            "<audio id=au controls style='display:block;width:300px;height:54px'></audio>
             <div id=a style='width:100px;height:100px'></div>",
            "window.LOG = [];
             for (const t of ['gotpointercapture', 'lostpointercapture', 'pointermove', 'pointerup'])
               document.addEventListener(t, (e) => LOG.push(t + ':' + e.target.id), true);",
        );
        press(&mut page, 150.0, 27.0);
        evaluate(&mut page, "a.setPointerCapture(1); true");
        assert_eq!(evaluate(&mut page, "a.hasPointerCapture(1)"), json!(true));
        release(&mut page, 150.0, 27.0);
        settle(&mut page);
        assert_eq!(evaluate(&mut page, "a.hasPointerCapture(1)"), json!(false));
        page.mouse_move(20.0, 100.0);
        page.mouse_move(30.0, 110.0);
        settle(&mut page);
        // No capture events at all; the moves go to the element under the pointer.
        let log = evaluate(&mut page, "LOG");
        assert!(
            log.as_array()
                .unwrap()
                .iter()
                .all(|e| !e.as_str().unwrap().contains("capture")),
            "{log}"
        );
    });
}

/// The release that finds no element to hit (the document has no root element) still ends the
/// capture of a request that a timer made while the press went on, and the page stays usable.
#[test]
fn a_release_with_no_element_to_hit_ends_the_capture() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a style='width:100px;height:100px'></div>",
            "window.LOG = []; window.A = a;
             document.addEventListener('lostpointercapture', (e) => LOG.push(e.target === document ? 'document' : e.target.id), true);
             a.addEventListener('pointerdown', (e) => a.setPointerCapture(e.pointerId));",
        );
        press(&mut page, 10.0, 10.0);
        evaluate(&mut page, "document.documentElement.remove(); true");
        release(&mut page, 10.0, 10.0);
        // The capture ended at the release, not at some later pointer event.
        assert_eq!(evaluate(&mut page, "LOG"), json!(["document"]));
        assert_eq!(evaluate(&mut page, "A.hasPointerCapture(1)"), json!(false));
        page.mouse_move(50.0, 50.0);
        settle(&mut page);
        assert_eq!(evaluate(&mut page, "LOG"), json!(["document"]));
    });
}

#[test]
fn handlers_that_ask_for_the_capture_again_do_not_loop() {
    on_page_thread(|| {
        let mut page = open(
            "<div id=a style='width:100px;height:100px'></div><div id=b style='width:100px;height:100px'></div>",
            "window.N = 0;
             a.addEventListener('pointerdown', (e) => a.setPointerCapture(e.pointerId));
             a.addEventListener('gotpointercapture', (e) => { N++; if (N < 1000000) b.setPointerCapture(e.pointerId); });
             b.addEventListener('gotpointercapture', (e) => { N++; if (N < 1000000) a.setPointerCapture(e.pointerId); });
             a.addEventListener('lostpointercapture', () => { N++; });
             b.addEventListener('lostpointercapture', () => { N++; });
             a.addEventListener('pointermove', (e) => { b.setPointerCapture(e.pointerId); });
             b.addEventListener('pointermove', (e) => { a.setPointerCapture(e.pointerId); });",
        );
        let started = Instant::now();
        press(&mut page, 10.0, 10.0);
        for i in 0..2000 {
            page.mouse_move(10.0 + (i % 50) as f32, 20.0);
        }
        release(&mut page, 10.0, 20.0);
        settle(&mut page);
        // A capture request from a capture event is handled at the next pointer event, one
        // per event: the count follows the events, not the handlers.
        let n = evaluate(&mut page, "N").as_u64().unwrap();
        assert!(n < 20_000, "{n} capture events");
        assert!(started.elapsed() < Duration::from_secs(20));
    });
}
