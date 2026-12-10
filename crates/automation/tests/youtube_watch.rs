//! M20 steps 2 and 3a for the `YouTube` watch page with JavaScript on: the local fixture
//! `fixtures/js/youtube-watch` (git-ignored; set `SWB_JS_FIXTURES` to the directory
//! `fixtures/js` of another checkout), with the page clock fixed at the `captured` time
//! of the fixture. The test skips when the fixture is missing.
//!
//! Before step 2 the page's `ShadyDOM` polyfill (`webcomponents-sd.js`) threw at the
//! missing `CDATASection` ("Cannot read properties of undefined (reading
//! 'prototype')"), and `YouTube`'s app did not start: the page kept its server-rendered
//! skeleton. The test checks that the app starts (the DOM has what its templates make)
//! and that no script error is about the polyfill.
//!
//! Until step 3a the page's script heap passed the limit of 256 MiB during the load: the
//! runtime was dropped ("terminated: the heap limit was exceeded"), after two
//! `RangeError: Array buffer allocation failed` of `new Uint8Array(4096)` that the limit
//! caused (the 90 % rule of ADR 0028: the page allocates a 4 KiB buffer with the heap
//! full). With one key index per key list and a limit of 512 MiB the heap stays below
//! the limit, so the page logs no error or warning at all.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{fixture, load_at_capture, on_page_thread};
use swb_engine::ConsoleLevel;

#[test]
fn the_app_starts_after_the_load_and_the_console_has_no_error() {
    let Some(dir) = fixture("youtube-watch") else {
        eprintln!("skipped: fixtures/js/youtube-watch is missing");
        return;
    };
    on_page_thread(move || {
        let page = load_at_capture(&dir, Duration::from_millis(300));
        let problems: Vec<String> = page
            .console_messages()
            .into_iter()
            .filter(|m| matches!(m.level, ConsoleLevel::Error | ConsoleLevel::Warn))
            .map(|m| m.text)
            .collect();
        assert_eq!(problems, Vec::<String>::new());
        assert!(page.has_script_runtime(), "the page's runtime was dropped");
        // The DOM has what only the app's templates make (the server-rendered skeleton
        // has none of these): the `css-build:shady` comments that the ShadyCSS templates
        // leave, the snippet of the description and the `is-empty` attribute of
        // `yt-formatted-string`.
        let dump = swb_dom::dump_tree(page.document().unwrap());
        for marker in ["css-build:shady", "id=\"snippet-text\"", "is-empty"] {
            assert!(dump.contains(marker), "the app did not render {marker}");
        }
    });
}
