//! M15 step 6a: what the videojs.org hero needs of the engine for its menus, against
//! Chromium 148 (`tools/probes/player-focus.json`; the answers in `tests/data/player-focus.json`
//! are `swbtools probe --json`, three equal runs).
//!
//! `focus()` in an animation frame after content became rendered in the same task. The Settings
//! menu of the hero opens a popover, and a frame later the page focuses the first item
//! (`focus({preventScroll: true})`); swb's check "is it rendered" used the styles of the whole
//! document that a read had computed for the transition of an element of the chain, and found
//! no styles for the ancestors, so the focus stayed on the button (the group `settings menu` of
//! `tools/player/steps/menus.json`: `document.activeElement` is the first item in Chromium).
//! The cases: a popover that opens with a transition (a frame later, and at once), a box that a
//! class shows with and without a transition on its child, and a box that stays hidden (the
//! focus must stay where it was).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use common::media_probe::{answers, run_case};
use common::on_page_thread;
use common::probe_rows::load_cases;

const FOCUS_PROBE: &str = "tools/probes/player-focus.json";
const FOCUS_ANSWERS: &str = include_str!("data/player-focus.json");

#[test]
fn focus_in_the_frame_after_the_content_became_rendered_matches_chromium() {
    let cases = load_cases(FOCUS_PROBE, answers(FOCUS_ANSWERS));
    assert_eq!(cases.len(), 5);
    let failures: Vec<String> = on_page_thread(move || {
        let mut failures = Vec::new();
        for (case, answer) in cases {
            for (path, text) in run_case(FOCUS_PROBE, case, answer) {
                failures.push(format!("{} {path}: {text}", case["name"]));
            }
        }
        failures
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
