//! What the strategy game's input code (target 13, M19 step 5) needs from the engine in the GUI,
//! on a small page with the same listeners as the game's map canvas: the right and the middle
//! button (the page prevents `contextmenu` and `auxclick`, so nothing else may happen), a drag
//! with the middle button and a pointer capture, the cursor that a script changes without a
//! pointer move, F5 (the page gets `keydown` first; the GUI reloads only when `key_down` says
//! that the page did not handle the key), Ctrl and Alt with a digit, and the window's focus.
//! The GUI's own part (which window button goes to which call) is in `crates/swb/src/gui/mod.rs`.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use swb_engine::{ClockMode, Cursor, Key, Modifiers, MouseButton, Page, PageClock, Size};

mod common;
use common::{OnePage, new_page, on_page_thread, value};

/// A canvas of 400 x 300 px at the top left, with the game's listeners (a log instead of the
/// game's reactions) and the keys that it uses.
const PAGE: &str = "<!DOCTYPE html><style>body{margin:0}canvas{display:block;width:400px;height:300px}\
#a{position:absolute;left:0;top:320px;width:100px;height:40px}</style>\
<canvas id=game width=400 height=300></canvas><div id=a></div><script>\
window.log = []; window.pan = false; window.cam = 0; window.last = null;\
const canvas = document.getElementById('game');\
const note = (e) => log.push(e.type + ':' + e.button + ':' + e.buttons + (e.defaultPrevented ? '!' : ''));\
for (const t of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) canvas.addEventListener(t, note);\
canvas.addEventListener('pointerdown', (e) => {\
  if (e.button === 1) { e.preventDefault(); pan = true; last = e.clientX; canvas.setPointerCapture(e.pointerId); }\
});\
canvas.addEventListener('pointermove', (e) => { if (pan) { cam += last - e.clientX; last = e.clientX; } });\
canvas.addEventListener('pointerup', (e) => { if (e.button === 1) pan = false; });\
canvas.addEventListener('contextmenu', (e) => { log.push('contextmenu'); e.preventDefault(); });\
canvas.addEventListener('auxclick', (e) => { log.push('auxclick:' + e.button); e.preventDefault(); });\
window.keys = [];\
addEventListener('keydown', (e) => { keys.push(e.key + ':' + e.code + ':' + e.ctrlKey + ':' + e.altKey + ':' + e.repeat); \
  if (e.key === 'F5' && window.stopF5) e.preventDefault(); if (/^[1-9]$/.test(e.key) && (e.ctrlKey || e.altKey)) e.preventDefault(); });\
</script>";

fn open() -> Page {
    let mut page = new_page(Arc::new(OnePage::new(PAGE)), 2, Size::new(800.0, 600.0));
    page.set_javascript(true);
    page.set_clock(PageClock::new(ClockMode::Virtual, None));
    page.navigate(common::CASE_PAGE.parse().expect("a URL"));
    assert!(page.wait_until_loaded(Duration::from_secs(20)));
    page
}

fn wait(page: &mut Page, ms: u64) {
    page.run_event_loop(Duration::from_millis(ms), Duration::from_secs(10));
}

fn log_of(page: &mut Page) -> String {
    value(page, "log.join(' ')").trim_matches('"').to_owned()
}

/// The right button over the canvas: the page gets the pointer and mouse events with button 2,
/// `contextmenu` (prevented) at the press, and no click; nothing else changes (no selection, no
/// focus change).
#[test]
fn the_right_button_gives_the_page_its_events_and_nothing_else() {
    on_page_thread(|| {
        let mut page = open();
        page.mouse_move(100.0, 100.0);
        page.mouse_down(100.0, 100.0, MouseButton::Secondary, Modifiers::NONE, 1);
        page.mouse_up(100.0, 100.0, MouseButton::Secondary);
        wait(&mut page, 50);
        let log = log_of(&mut page);
        assert_eq!(
            log, "pointerdown:2:2 mousedown:2:2 contextmenu pointerup:2:0 mouseup:2:0 auxclick:2",
            "{log}"
        );
        assert_eq!(value(&mut page, "String(getSelection())"), "\"\"");
    });
}

/// The middle button drags: `pointerdown` with button 1 and `buttons` 4, moves with `buttons` 4
/// reach the page on the captured target also outside the canvas, `pointerup` and `auxclick`.
#[test]
fn the_middle_button_drags_with_a_capture_and_gives_auxclick() {
    on_page_thread(|| {
        let mut page = open();
        page.mouse_move(100.0, 100.0);
        page.mouse_down(100.0, 100.0, MouseButton::Middle, Modifiers::NONE, 1);
        page.mouse_move(80.0, 100.0);
        // Outside the canvas: the capture keeps the target.
        page.mouse_move(40.0, 340.0);
        page.mouse_up(40.0, 340.0, MouseButton::Middle);
        wait(&mut page, 50);
        let log = log_of(&mut page);
        // The game prevents `pointerdown`: no compatibility mouse events follow (the log's
        // listener ran before the game's, so it did not see the prevention).
        assert_eq!(log, "pointerdown:1:4 pointerup:1:0 auxclick:1", "{log}");
        assert_eq!(value(&mut page, "cam"), "60", "{log}");
        assert_eq!(value(&mut page, "pan"), "false");
    });
}

/// A script that sets `canvas.style.cursor` changes the cursor under a still pointer (the GUI
/// asks `Page::cursor` after the page's tasks).
#[test]
fn a_script_changes_the_cursor_under_a_still_pointer() {
    on_page_thread(|| {
        let mut page = open();
        page.mouse_move(100.0, 100.0);
        assert_eq!(page.cursor(), Cursor::Default);
        value(&mut page, "canvas.style.cursor = 'crosshair'; 0");
        wait(&mut page, 50);
        assert_eq!(page.cursor(), Cursor::Crosshair);
        value(&mut page, "canvas.style.cursor = 'pointer'; 0");
        wait(&mut page, 50);
        assert_eq!(page.cursor(), Cursor::Pointer);
        value(&mut page, "canvas.style.cursor = ''; 0");
        wait(&mut page, 50);
        assert_eq!(page.cursor(), Cursor::Default);
    });
}

/// F5: the page gets `keydown` first; `key_down` says whether the page handled it (the GUI
/// reloads when it did not).
#[test]
fn f5_goes_to_the_page_first_and_a_prevented_keydown_says_so() {
    on_page_thread(|| {
        let mut page = open();
        assert!(!page.key_down(&Key::Function(5), Modifiers::NONE));
        assert_eq!(
            value(&mut page, "keys.join(' ')"),
            "\"F5:F5:false:false:false\""
        );
        value(&mut page, "window.stopF5 = true; 0");
        assert!(page.key_down(&Key::Function(5), Modifiers::NONE));
    });
}

/// Ctrl and Alt with a digit reach the page with the modifier, with `key` the digit (control
/// groups of the game); the plain digit has none.
#[test]
fn a_digit_with_ctrl_or_alt_reaches_the_page() {
    on_page_thread(|| {
        let mut page = open();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::NONE
        };
        assert!(page.key_down(&Key::Character("3".to_owned()), ctrl));
        assert!(page.key_down(&Key::Character("4".to_owned()), alt));
        assert!(!page.key_down(&Key::Character("5".to_owned()), Modifiers::NONE));
        assert_eq!(
            value(&mut page, "keys.join(' ')"),
            "\"3:Digit3:true:false:false 4:Digit4:false:true:false 5:Digit5:false:false:false\""
        );
    });
}
