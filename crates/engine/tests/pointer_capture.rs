//! M15 step 6a: pointer capture (`setPointerCapture()`, `releasePointerCapture()`,
//! `hasPointerCapture()`, `gotpointercapture` and `lostpointercapture`) against Chromium 148.
//! The seven cases of `tools/probes/pointer-capture.json` run in the engine in virtual time and
//! each `js` row is compared with Chromium's answer (`tests/data/pointer-capture.json`:
//! `swbtools probe --json`, three equal runs). The time slider of the hero captures the pointer
//! at `pointerdown` (`setPointerCapture(e.pointerId)`) and reads the drag from the `pointermove`
//! events that follow, also outside the slider.
//!
//! The cases: a capture on the pressed element while the pointer moves out and is released
//! outside it, a capture on an ancestor of the pressed element (the slider and its track: the
//! `pointerout`, `pointerleave` and `pointerover` before `gotpointercapture`, the `mouseout`,
//! `mouseleave` and `mouseover` after it), a click that does not move, the errors and messages
//! of the three methods, a capture target that leaves the document, a request in a `pointerup`
//! listener, and a capture with a drag and a release over a frame.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use common::media_probe::{answers, run_case};
use common::on_page_thread;
use common::probe_rows::load_cases;

const PROBE: &str = "tools/probes/pointer-capture.json";
const ANSWERS: &str = include_str!("data/pointer-capture.json");

/// The failures of the case `name`.
fn failures(names: &[&str]) -> Vec<String> {
    let cases = load_cases(PROBE, answers(ANSWERS));
    let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
    on_page_thread(move || {
        let mut failures = Vec::new();
        let mut ran = 0;
        for (case, answer) in cases {
            if !names.contains(&case["name"].as_str().unwrap().to_owned()) {
                continue;
            }
            ran += 1;
            for (path, text) in run_case(PROBE, case, answer) {
                failures.push(format!("{} {path}: {text}", case["name"]));
            }
        }
        assert_eq!(
            ran,
            names.len(),
            "a case of the list is not in the probe file"
        );
        failures
    })
}

#[test]
fn a_capture_on_the_pressed_element_keeps_the_events_while_the_pointer_leaves_it() {
    let failures = failures(&["capture-on-the-target-move-out-and-release-outside"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_capture_on_an_ancestor_moves_the_pointer_onto_it_and_the_click_goes_there() {
    let failures = failures(&["capture-on-an-ancestor-of-the-target"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_click_with_a_capture_and_no_move_matches_chromium() {
    let failures = failures(&["capture-then-click-without-moving"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_methods_throw_and_answer_as_chromium_does() {
    let failures = failures(&["capture-api-edges"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_capture_target_that_leaves_the_document_loses_the_capture_at_the_document() {
    let failures = failures(&["capture-target-removed-during-the-press"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Pointer Events "implicit release": the buttons are up when `pointerup` fires, so a request
/// in its listener has no effect (Chromium: `hasPointerCapture()` is false in the listener, in
/// the `mouseup` and `click` listeners, in a microtask, and after the move that follows; no
/// `gotpointercapture`).
#[test]
fn a_request_in_a_pointerup_listener_has_no_effect() {
    let failures = failures(&["capture-requested-in-pointerup"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A capture holds the pointer's events over a same-origin frame too: the moves and the release
/// go to the capture target, `lostpointercapture` follows `mouseup` and comes before `click`,
/// and the frame's document gets no event until the capture is over (Chromium).
#[test]
fn a_release_over_a_frame_goes_to_the_capture_target_and_ends_the_capture() {
    let failures = failures(&["capture-with-a-release-over-an-iframe"]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
