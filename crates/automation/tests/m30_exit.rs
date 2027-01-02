//! M30 step 9, the exit test: each of the 10 works items of M30 (speed;
//! `docs/milestone-records.md`, "M30", "M30 plan"; ADR 0080 to 0083; the devlog entries
//! "M30 step 1" to "M30 step 8c") against the tests that keep its behaviour, one module per item,
//! with the verdict of the item. A module starts with the map: the tests, the hostile cases, the departures with their backlog
//! lines, and what no test checks. The pattern is `m29_exit.rs`; the helpers of the guards are
//! in `crates/engine/tests/common/exit_guards.rs`.
//!
//! This file reads the repository's files only: it needs no Chromium, no network, no local
//! fixture, no GPU and no display, and it measures no time. The guards check that a named
//! function is a `#[test]` (or a Python `def`) in its file (the source), not that it runs in
//! this build. Speed is measured by tool runs (`docs/performance.md`), not by tests: the tests
//! of a speed item keep the results equal.
//!
//! The base of the milestone is `5f0413a8`. The exit measurements (f5dbfd1e, slow cores):
//! the five goal pages load 1.63 times faster on one core and 1.74 times on four, `vm_bench` runs
//! 1.63 times faster, Ars Technica scrolls with 28 frames a second (8 before), BBC with 33 (16),
//! YouTube with 10 (6), and target 17 starts in 4.4 s on a fast core (`docs/performance.md`,
//! "M30: the exit").
//!
//! # Verdicts
//!
//! | Item | Verdict |
//! |------|---------|
//! | 1. Limits | met: step 1 (ADR 0028 section 16, ADR 0031 section 11); target 17 with fixtures; `swbtools load-times`; 3 hostile cases |
//! | 2. Instructions | met: step 2 (ADR 0026 section 18); some programs are slower (`docs/performance.md`) |
//! | 3. Calls | met with a departure: steps 3 and 3b (ADR 0026 sections 19 and 21); the realm in one error message |
//! | 4. Objects | met: step 4 (ADR 0026 section 20); 3 hostile cases |
//! | 5. The compile | met with a departure: step 5 (ADR 0081); the recursion budget of a first call (ADR 0081, "Consequences"); 6 hostile cases |
//! | 6. Shaped text | met: step 6 (`crates/text/src/cache.rs`); 2 hostile cases |
//! | 7. Layout of what changed | met with a departure from the plan: step 7 (ADR 0080) compares the box trees instead of a set of changed nodes; blocks in normal flow are laid out again; 3 hostile cases |
//! | 8. Scrolling and animation | met with departures: steps 8a, 8b and 8c (ADR 0082, 0075 section 9, 0041, 0042); a sample of a scaled image changes by at most one level; 7 hostile cases |
//! | 9. A build for daily use | met: step 8a (the Cargo profile `dist`, `just dist`) |
//! | 10. Exit | met with two departures: Ars Technica scrolls with 28.4 frames a second, not 30, on fast cores too (the page asks for no more); Wikipedia needs 11 % more memory on a single core (less than the base from two cores on) |
//!
//! # The tests of this file
//!
//! - [`guards::every_test_of_the_map_exists`]: each test and hostile case that a map names is a
//!   `#[test]` (Rust) or a `def` (Python) in its file.
//! - [`guards::the_probe_case_has_its_answer_and_a_test`]: the one probe file that M30 added
//!   (`git diff --name-status 5f0413a8 -- tools/probes`: `native-calls.json`; the other changes
//!   there are comments) has Chromium 148's answer, and its test names both files.
//! - [`guards::the_departure_table_has_the_size_of_the_map`].
//! - [`guards::the_backlog_lines_of_the_maps_exist`].
//! - [`guards::the_performance_sections_of_the_maps_exist`].
//! - [`guards::the_hostile_cases_are_exactly_the_named_ones`]: the 24 cases that M30 added, all
//!   in 7 new files of `tools/swbtools/hostile_cases/`.
//! - [`guards::the_new_decision_records_are_listed`]: ADR 0080 and later in `docs/adr/README.md`.
//! - [`guards::the_limits_of_the_docs_equal_the_constants`].
//! - [`guards::the_build_for_daily_use_is_defined`] (item 9).
//! - [`guards::the_scores_of_the_fixtures_are_at_least_the_ones_of_the_base`].

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]
// The module docs name `InstanceSize` and others as the text of the maps.
#![allow(clippy::doc_markdown)]

mod common;

use common::exit_guards::Named;

const EVENT_LOOP: &str = "crates/web/tests/event_loop.rs";
const NATIVE_CALLS: &str = "crates/engine/tests/frames/native_calls.rs";
const CALLS: &str = "crates/js/tests/calls.rs";
const CALL_UNIT: &str = "crates/js/src/vm/call_tests.rs";

mod item1_limits {
    //! Works item 1: a task may take 30 s; the budget of long tasks fills with the part of a
    //! task above 500 ms and drains at half real time; the frames of a page have bounds; tools
    //! set the limits (`--script-limits`); the second strategy game is target 17;
    //! `swbtools load-times`. Verdict: **met** (step 1).
    //!
    //! Behaviour: unit tests of the budget (the time is an argument), the event loop, the agents
    //! of frames, the option, the tools. Target 17 without JavaScript has a geometry score row
    //! (`fixture_scores.rs`). Hostile: the 3 cases of `script_limits.py` run with the limits of
    //! the browser; the rest of the set runs with 5 s and 10 s.
    //!
    //! Departures: the portrait canvas of `rts-astra` is 94 x 0 (backlog, "Percentage
    //! heights"). Accepted by the owner: a page that hangs can hold the window for up to 30 s.
    //!
    //! What no test checks: target 17 with JavaScript (tool runs: `compare --js`, a selected
    //! worker that walks to the same place as in Chromium); that no target page reaches a limit
    //! on a slow core (`swbtools load-times`; `docs/performance.md`, "M30: the base").

    use super::{EVENT_LOOP, Named};

    const BUDGET: &str = "crates/web/src/runtime/budget.rs";
    const AGENTS: &str = "crates/engine/tests/frames/agents.rs";
    const HOSTILE_PY: &str = "tools/swbtools/hostile_cases/script_limits.py";

    pub(super) const TESTS: &[Named] = &[
        (BUDGET, "a_page_of_tasks_of_one_second_goes_on"),
        (BUDGET, "tasks_of_4900_ms_stop_after_about_75_seconds"),
        (BUDGET, "a_page_that_hangs_stops_after_about_30_seconds"),
        (BUDGET, "the_level_drains_at_half_speed_down_to_zero"),
        (BUDGET, "full_means_at_the_capacity_and_ends_with_the_drain"),
        (
            EVENT_LOOP,
            "a_task_that_uses_the_rest_of_the_budget_stops_the_document",
        ),
        (
            EVENT_LOOP,
            "an_endless_animation_frame_callback_ends_with_the_budget",
        ),
        (EVENT_LOOP, "short_tasks_do_not_fill_the_budget"),
        (
            EVENT_LOOP,
            "one_callback_past_the_exemption_fills_the_budget",
        ),
        (AGENTS, "the_shared_budget_stops_the_frames_together"),
        (AGENTS, "the_top_level_stops_at_its_own_budget"),
        (
            "crates/swb/src/main.rs",
            "script_limits_set_the_task_limit_and_the_budget",
        ),
        (
            "tools/tests/test_hostile.py",
            "test_a_case_gets_the_short_script_limits_unless_it_asks_for_the_browsers",
        ),
        (
            "tools/tests/test_load_times.py",
            "test_the_log_gives_the_tasks_the_pipeline_and_the_collections",
        ),
        (
            "crates/engine/tests/fixture_scores.rs",
            "fixture_geometry_scores_do_not_regress",
        ),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (HOSTILE_PY, "limits_inline_endless_loop_js_on"),
        (HOSTILE_PY, "limits_timer_chain_endless_js_on"),
        (HOSTILE_PY, "limits_raf_endless_js_on"),
    ];
}

mod item2_instructions {
    //! Works item 2: constant operands, a comparison and its jump in one instruction, results
    //! written where they go, integer results of operators, cheaper checks. Verdict: **met**
    //! (step 2; speed in item 10).
    //!
    //! Behaviour: operators, positions and side effects against Node.js (also in the GC stress
    //! mode); the instructions that the compiler chooses; the steps of the time countdown,
    //! which did not change. A comparison in a condition is now reported at its operator, as in
    //! Chromium.
    //!
    //! Departures: none in results. Slower programs: `docs/performance.md`, "M30 step 2";
    //! backlog "BigInt arithmetic".
    //!
    //! What no test checks: the speed (`vm_bench`, `docs/performance.md`); the passes of
    //! test262 (a tool run: 41,877 pass, 107 fail, as before M30).

    use super::{CALL_UNIT, Named};

    const OPERANDS: &str = "crates/js/tests/operands.rs";
    const COMPILER: &str = "crates/js/src/compiler/operand_tests.rs";

    pub(super) const TESTS: &[Named] = &[
        (OPERANDS, "operators_in_every_form"),
        (OPERANDS, "operators_in_the_stress_mode"),
        (OPERANDS, "positions_and_side_effects"),
        (COMPILER, "constants_are_operands"),
        (COMPILER, "results_go_to_their_destination"),
        (COMPILER, "conditions_are_one_instruction"),
        (COMPILER, "loops_test_at_the_bottom"),
        (
            "crates/js/src/bytecode/mod.rs",
            "an_operand_is_a_register_or_a_constant",
        ),
        (
            "crates/js/src/bytecode/mod.rs",
            "verifier_checks_operands_and_register_pairs",
        ),
        ("crates/js/src/vm/time.rs", "the_steps_of_loops_and_calls"),
        (CALL_UNIT, "steps_of_the_countdown"),
    ];
}

mod item3_calls {
    //! Works item 3: cheaper calls of script functions, methods, natives, callbacks from
    //! natives (step 3) and a short way into all built-in and browser functions (step 3b).
    //! Verdict: **met with a departure**.
    //!
    //! Behaviour: every way of a call, the limits and the realms against Node.js; each short
    //! form of a built-in (`leaf.rs`) against its general function; 1 probe case (56 queries) of
    //! `native-calls.json` against Chromium 148; the tool `swbtools web-calls`.
    //!
    //! Departure: 1 row of `DEPARTURES` of `native_calls.rs` (a receiver of another realm in an
    //! "incompatible receiver" message). Backlog lines: "Calls (M7 13b)" (also `new` of a
    //! built-in) and "Callbacks from natives".
    //!
    //! What no test checks: the speed (`docs/performance.md`, "Cheaper calls (M30 step 3)" and
    //! "Cheaper calls of native functions").

    use super::{CALL_UNIT, CALLS, NATIVE_CALLS, Named};

    pub(super) const TESTS: &[Named] = &[
        (CALLS, "every_way_of_a_call"),
        (CALLS, "recursion_to_the_limit"),
        (CALLS, "calls_across_realms"),
        (CALL_UNIT, "depth_at_the_limits"),
        (
            "crates/js/src/builtins/leaf.rs",
            "each_leaf_has_the_result_of_its_function",
        ),
        (NATIVE_CALLS, "calls_of_natives_give_what_chromium_gives"),
        (
            "tools/tests/test_web_calls.py",
            "test_parse_output_reads_the_line_of_the_page",
        ),
    ];
}

mod item4_objects {
    //! Works item 4: cheaper objects, arrays and closures, property caches for several shapes,
    //! string joins, less work for the collector. Verdict: **met** (step 4).
    //!
    //! Behaviour: new objects, arrays and strings against Node.js; warm caches with many shapes
    //! and across realms; the collector after a burst; the keyed hash. Hostile: the 3 cases of
    //! `js_objects.py`.
    //!
    //! Departures: none. Slower: places where nearly every object has its own set of keys.
    //! Backlog lines: "Property caches" and "Objects and strings (M30 step 4)".
    //!
    //! What no test checks: the speed and the peak memory (`docs/performance.md`, "Cheaper
    //! objects (M30 step 4)").

    use super::Named;

    const CREATION: &str = "crates/js/tests/creation.rs";
    const CACHES: &str = "crates/js/tests/inline_caches.rs";
    const HASH: &str = "crates/js-text/src/hash.rs";
    const STRING: &str = "crates/js-text/src/string16.rs";
    const HOSTILE_PY: &str = "tools/swbtools/hostile_cases/js_objects.py";

    pub(super) const TESTS: &[Named] = &[
        (CREATION, "objects_arrays_and_strings"),
        (CREATION, "instances_do_not_keep_room_that_they_never_use"),
        (CACHES, "warm_sites_with_many_shapes"),
        (CACHES, "warm_sites_across_realms"),
        (
            "crates/js/src/object/cache.rs",
            "an_array_length_on_the_chain_gives_no_entry",
        ),
        (
            "crates/js/src/bytecode/code.rs",
            "instance_sizes_rise_at_once_and_fall_after_a_run",
        ),
        (
            "crates/js/src/heap/mod.rs",
            "free_slots_bound_the_collections_after_a_burst",
        ),
        (
            "crates/js/src/heap/arena.rs",
            "free_slots_are_reused_from_the_lowest_index",
        ),
        (
            "crates/js/src/heap/arena.rs",
            "a_renewed_slot_has_one_valid_handle",
        ),
        (HASH, "a_text_hash_sees_the_content_and_not_the_width"),
        (HASH, "different_texts_have_different_hashes"),
        (STRING, "the_wide_form_of_a_text_is_its_utf16"),
        (STRING, "concat_and_from_int_give_the_plain_text"),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (HOSTILE_PY, "js_many_shapes"),
        (HOSTILE_PY, "js_many_keys"),
        (HOSTILE_PY, "js_many_joins"),
    ];
}

mod item5_compile {
    //! Works item 5: external scripts, modules and style sheets are parsed on other threads; a
    //! runtime keeps the trees of the last scripts. Verdict: **met with a departure** (step 5,
    //! ADR 0081).
    //!
    //! Behaviour: each page of `background_parse.rs` gives the same log with the parse on the
    //! page's thread, finished, running or not started; prepared scripts and the pool; the trees
    //! and their bounds; the bound of a parsed sheet. Hostile: the 6 cases of
    //! `background_parse.py`.
    //!
    //! Departure: from ADR 0054 section 3, a first call with a tree needs less recursion budget
    //! than a second parse (ADR 0081, "Consequences";
    //! `a_first_call_deep_in_native_reentry_can_run_out_of_recursion_budget`). Backlog lines:
    //! "Parses on other threads", "A second parse at a first call", "Engine: a preload scanner".
    //!
    //! What no test checks: the load times and the peak memory (`docs/performance.md`, "M30 step
    //! 5"); a parse that races the page on a real network.

    use super::Named;

    const PAGES: &str = "crates/engine/tests/background_parse.rs";
    const PREPARED: &str = "crates/js/src/prepared.rs";
    const KEPT_TREES: &str = "crates/js/src/vm/kept_trees.rs";
    const POOL: &str = "crates/web/src/background.rs";
    const LAZY: &str = "crates/js/tests/lazy_functions.rs";
    const HOSTILE_PY: &str = "tools/swbtools/hostile_cases/background_parse.py";

    pub(super) const TESTS: &[Named] = &[
        (PAGES, "classic_scripts_keep_their_order_events_and_errors"),
        (PAGES, "deferred_and_inserted_scripts_run_in_their_order"),
        (PAGES, "modules_with_cycles_and_errors"),
        (PAGES, "a_script_at_the_nesting_limit"),
        (PAGES, "written_scripts_and_encodings"),
        (PAGES, "a_thousand_scripts"),
        (PAGES, "a_panic_of_the_parse_fails_the_script_only"),
        (PAGES, "style_sheets_give_the_same_styles_and_rules"),
        (PAGES, "a_closed_page_drops_its_scripts"),
        (PAGES, "the_first_rendering_waits_for_a_running_parse"),
        (PREPARED, "a_prepared_script_gives_what_the_text_gives"),
        (
            PREPARED,
            "the_runtime_takes_a_prepared_script_only_with_its_settings",
        ),
        (
            PREPARED,
            "a_limit_of_the_recursion_is_found_again_by_the_runtime",
        ),
        (PREPARED, "a_prepared_module_gives_what_the_text_gives"),
        (KEPT_TREES, "the_kept_trees_have_a_bound_and_an_end"),
        (KEPT_TREES, "the_runtimes_share_a_bound_of_trees"),
        (
            POOL,
            "the_page_gets_a_finished_result_waits_for_a_running_one_and_takes_work_back",
        ),
        (
            POOL,
            "dropped_handles_cancel_their_work_and_give_back_the_bytes",
        ),
        (POOL, "waiting_results_hold_back_new_work"),
        (POOL, "a_panic_is_a_result_and_the_thread_goes_on"),
        (POOL, "a_result_that_no_page_takes_gives_its_bytes_back"),
        (POOL, "idle_threads_end_and_new_work_starts_one"),
        (POOL, "a_fixed_background_has_its_work_at_the_stage"),
        (
            LAZY,
            "a_first_call_near_the_heap_limit_ends_the_same_way_with_and_without_the_tree",
        ),
        (
            LAZY,
            "a_first_call_deep_in_native_reentry_can_run_out_of_recursion_budget",
        ),
        (
            "crates/style/src/cssom/memory/tests.rs",
            "the_bound_of_a_parsed_sheet_is_not_below_its_size",
        ),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (HOSTILE_PY, "background_parse_huge_script"),
        (HOSTILE_PY, "background_parse_thousand_scripts"),
        (HOSTILE_PY, "background_parse_deep_nest"),
        (HOSTILE_PY, "background_parse_leaving_page"),
        (HOSTILE_PY, "background_parse_print_sheets"),
        (HOSTILE_PY, "background_parse_unused_modules"),
    ];
}

mod item6_text {
    //! Works item 6: shaped runs, font queries and font metrics stay from one layout pass to the
    //! next, within bounds. Verdict: **met** (step 6).
    //!
    //! Behaviour: a kept result equals a fresh one (in builds with debug assertions each hit is
    //! compared), the key holds all inputs, web font changes clear what depends on them.
    //! Hostile: the 2 cases of `text_cache.py`.
    //!
    //! Departures: none (the snapshots were byte equal).
    //!
    //! What no test checks: the layout time (`docs/performance.md`, "M30 step 6").

    use super::Named;

    const CACHE: &str = "crates/text/src/cache.rs";
    const SHAPE: &str = "crates/text/src/shape.rs";
    const WEB_FONTS: &str = "crates/text/tests/web_fonts.rs";
    const HOSTILE_PY: &str = "tools/swbtools/hostile_cases/text_cache.py";

    pub(super) const TESTS: &[Named] = &[
        (CACHE, "the_bytes_stay_within_the_budget"),
        (CACHE, "used_entries_stay_and_unused_ones_go"),
        (CACHE, "a_large_entry_is_not_kept_and_keys_are_compared"),
        (CACHE, "a_query_with_thousands_of_families_is_not_kept"),
        (SHAPE, "cached_results_equal_fresh_ones"),
        (SHAPE, "each_part_of_the_key_counts"),
        (SHAPE, "only_five_characters_of_context_count"),
        (SHAPE, "new_text_without_end_stays_within_the_bound"),
        (WEB_FONTS, "kept_results_follow_the_web_fonts"),
        (
            WEB_FONTS,
            "changed_descriptors_of_a_script_face_give_new_results",
        ),
        (
            WEB_FONTS,
            "the_state_changes_with_the_faces_and_their_loads",
        ),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (HOSTILE_PY, "text_always_new"),
        (HOSTILE_PY, "text_many_families"),
    ];
}

mod item7_layout {
    //! Works item 7: a layout takes the results of the layout before; only the boxes that
    //! changed and those around them are laid out again. Verdict: **met with a departure from
    //! the plan** (step 7, ADR 0080): the box trees are compared, there is no set of changed
    //! nodes; blocks in normal flow are laid out again.
    //!
    //! Behaviour: the oracle of the item. The full layout is the reference: seeded random
    //! changes compare every field (layout crate and engine), and the counts show that only
    //! what changed was computed. Hostile: the 3 cases of `layout_store.py`.
    //!
    //! Departures: none in results. Backlog line: "Layout takes the results of unchanged boxes"
    //! (what a second part can skip).
    //!
    //! What no test checks: the time of a layout pass (`docs/performance.md`, "M30 step 7");
    //! the check mode and the engine oracle exist only with debug assertions.

    use super::Named;

    const STORE: &str = "crates/layout/src/store_tests.rs";
    const HOSTILE_PY: &str = "tools/swbtools/hostile_cases/layout_store.py";

    pub(super) const TESTS: &[Named] = &[
        (STORE, "an_unchanged_document_computes_nothing"),
        (STORE, "a_change_computes_the_boxes_around_it_only"),
        (
            STORE,
            "a_moved_or_new_sibling_leaves_the_results_of_the_others",
        ),
        (STORE, "a_change_of_a_global_forgets_the_last_layout"),
        (STORE, "a_viewport_change_keeps_what_does_not_depend_on_it"),
        (
            STORE,
            "content_sizes_follow_the_height_that_percentages_resolve_against",
        ),
        (STORE, "few_results_stay_between_two_layouts"),
        (
            STORE,
            "a_change_of_an_attribute_or_a_text_drops_the_results_of_its_box",
        ),
        (
            STORE,
            "a_pass_that_reaches_a_limit_uses_no_results_and_leaves_none",
        ),
        (STORE, "random_changes_give_the_result_of_a_full_layout"),
        (
            STORE,
            "random_changes_give_the_result_of_a_full_layout_in_quirks_mode",
        ),
        (
            "crates/engine/tests/layout_oracle.rs",
            "layouts_after_random_changes_equal_full_layouts",
        ),
        (
            "crates/layout/src/svg/tests.rs",
            "parsed_paths_stay_for_the_next_box_tree",
        ),
        (
            "tools/tests/test_pipeline_log.py",
            "test_tools_read_the_stage_lines_of_the_engine",
        ),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (HOSTILE_PY, "layout_store_a_change_in_each_of_100000_items"),
        (HOSTILE_PY, "layout_store_nested_flex_changes_at_both_ends"),
        (HOSTILE_PY, "layout_store_always_new_sizes"),
    ];
}

mod item8_scrolling {
    //! Works item 8: scrolling and animation, and the work that a load repeats. Step 8a (ADR
    //! 0082): a raster in bands on threads, scaled images move with a scroll, cheaper fills.
    //! Step 8b: cheaper restyles (ADR 0041, 0042). Step 8c: work that a load repeats (the
    //! style of one element, class tests, boxes of one element, form controls, ids) and one
    //! fast keyed hash. Verdict: **met with departures**.
    //!
    //! Behaviour, equality oracles: threads equal one thread bit for bit, fast fills equal
    //! tiny-skia, targeted restyles equal full ones, chains equal full chains, kept form states
    //! equal rebuilt ones. Hostile: the 3 cases of `raster_bands.py` and the 4 of
    //! `restyle_scope.py`.
    //!
    //! Departures: a sample of a single scaled image changes by at most one level (two under a
    //! clip or a filter; ADR 0075 section 9). Backlog lines of 8a: what a scroll still draws,
    //! `merge_pairs`, a curve that an opacity layer cuts, the bounds of items, a translucent
    //! cover, layers drawn by each band, huge pages. Of 8b: "Restyles, what is left" and the
    //! transition of a `@container` value. Of 8c: form controls, the default value of a text
    //! area, the differences from Chromium in older code.
    //!
    //! What no test checks: frame rates and times of the wheel traces, threads on a real slow
    //! machine and the GUI (`docs/performance.md`, "M30 step 8a" and "M30 step 8b"); the
    //! gains of step 8c (tool runs; no section).

    use super::Named;

    const ON_THREADS: &str = "crates/paint/src/raster/tests/on_threads.rs";
    const GAIN: &str = "crates/paint/src/raster/gain.rs";
    const BANDS: &str = "crates/paint/src/raster/bands.rs";
    const LEDGER: &str = "crates/paint/src/raster/bands/ledger.rs";
    const TARGET: &str = "crates/paint/src/raster/target.rs";
    const SOLID: &str = "crates/paint/src/raster/solid.rs";
    const HASH: &str = "crates/hash/src/tests.rs";
    const ROUNDED: &str = "crates/paint/src/raster/rounded.rs";
    const SPARE: &str = "crates/paint/src/raster/spare.rs";
    const SVG_CACHE: &str = "crates/paint/src/svg/cache.rs";
    const SCOPE: &str = "crates/style/src/cascade/restyle_scope_tests.rs";
    const TARGETED: &str = "crates/style/src/cascade/targeted_tests.rs";
    const CHAIN: &str = "crates/engine/src/document/element_chain_tests.rs";
    const FORMS: &str = "crates/engine/src/document/kept_forms_tests.rs";
    const CLASSES: &str = "crates/dom/src/classes.rs";
    const RASTER_PY: &str = "tools/swbtools/hostile_cases/raster_bands.py";
    const RESTYLE_PY: &str = "tools/swbtools/hostile_cases/restyle_scope.py";

    /// Step 8a.
    pub(super) const RASTER: &[Named] = &[
        (ON_THREADS, "a_target_of_one_row_and_one_of_16384_rows"),
        (ON_THREADS, "nested_layers_over_all_bands"),
        (ON_THREADS, "the_layer_budget_is_one_for_all_bands"),
        (ON_THREADS, "a_budget_that_runs_out_in_one_band"),
        (
            ON_THREADS,
            "an_svg_image_at_more_sizes_than_one_raster_renders",
        ),
        (
            ON_THREADS,
            "large_images_whose_reduction_is_more_than_the_budget",
        ),
        (
            ON_THREADS,
            "a_cancelled_band_keeps_no_part_of_a_composited_layer",
        ),
        (ON_THREADS, "a_panic_of_a_thread_ends_the_raster"),
        (ON_THREADS, "the_rows_of_work_that_each_band_repeats"),
        (GAIN, "the_bands_cover_the_rows_and_cut_no_box"),
        (GAIN, "expensive_rasters_get_threads"),
        (GAIN, "work_that_each_band_repeats_keeps_one_thread"),
        (GAIN, "the_cuts_stay_while_they_are_good"),
        (GAIN, "the_rows_of_repeated_work_move_with_a_scroll"),
        (GAIN, "the_cost_has_what_the_bands_repeat_once"),
        (GAIN, "the_gain_counts_on_a_machine_that_is_busier_now"),
        (GAIN, "a_document_without_a_gain_goes_back_to_one_thread"),
        (LEDGER, "an_item_in_two_bands_counts_once"),
        (BANDS, "the_pixmaps_of_unused_threads_go"),
        (TARGET, "a_band_keeps_what_is_drawn_in_its_rows"),
        (TARGET, "a_thread_that_waits_often_gets_its_own_canvas"),
        (SOLID, "a_fill_equals_tiny_skias"),
        (SOLID, "a_fill_stays_inside_the_pixmap"),
        (ROUNDED, "the_parts_cover_the_box_once"),
        (ROUNDED, "a_circle_and_a_fractional_box_have_no_parts"),
        (
            "crates/paint/src/raster/rounded_clip.rs",
            "the_bands_equal_a_fill_of_the_whole_outline",
        ),
        (SPARE, "a_layer_is_clear_when_it_comes_back"),
        (SPARE, "a_mask_is_that_of_a_fill"),
        (
            "crates/paint/src/raster/tests/fast_fills.rs",
            "random_fills_equal_tiny_skias",
        ),
        (
            "crates/paint/src/raster/composite.rs",
            "faded_blend_equals_draw_pixmap",
        ),
        (
            "crates/paint/src/group_bounds.rs",
            "the_fixed_bounds_hold_what_a_filter_adds",
        ),
        (
            SVG_CACHE,
            "the_cache_gets_what_bands_made_only_when_the_raster_counts",
        ),
        (SVG_CACHE, "one_thread_decides_about_too_many_sizes"),
        (SVG_CACHE, "a_band_drops_no_rendering"),
        (
            "crates/engine/tests/damage_oracle.rs",
            "a_frame_that_changes_inside_a_composited_group",
        ),
    ];

    /// Step 8b.
    pub(super) const RESTYLE: &[Named] = &[
        (SCOPE, "only_what_children_take_restyles_them"),
        (SCOPE, "custom_properties_restyle_their_readers"),
        (SCOPE, "a_custom_property_reaches_every_map"),
        (SCOPE, "siblings_on_the_way_bound_the_reach"),
        (SCOPE, "a_details_list_item_keeps_its_number"),
        (SCOPE, "use_instances_stay_for_other_changes"),
        (SCOPE, "what_a_style_passes_on"),
        (TARGETED, "readers_of_containers"),
        (TARGETED, "containers_that_change_restyle_their_readers"),
        (TARGETED, "a_container_with_other_fonts"),
        (TARGETED, "readers_that_lose_their_style"),
        (TARGETED, "container_sizes_of_a_later_layout"),
        (
            TARGETED,
            "use_instances_in_containers_and_after_shadow_trees",
        ),
        (
            "crates/style/src/stylist.rs",
            "a_kept_index_is_the_same_index",
        ),
        (
            "crates/style/src/stylist.rs",
            "a_kept_index_outlives_a_stylist_that_did_not_use_it",
        ),
        (
            "crates/style/src/custom.rs",
            "the_memo_gives_the_map_of_the_same_input",
        ),
        (
            "crates/style/src/node_set.rs",
            "inserts_removes_and_lists_nodes",
        ),
        (
            "crates/css/src/selector/reach.rs",
            "keys_of_the_sibling_on_the_way",
        ),
        (
            "crates/style/tests/rule_lookup.rs",
            "arguments_and_attribute_names_find_their_rules",
        ),
        (
            "crates/engine/tests/restyle_oracle_inherit.rs",
            "restyles_of_containers_and_inherited_values_equal_full_restyles",
        ),
    ];

    /// Step 8c, part A.
    pub(super) const REPEATED: &[Named] = &[
        (CHAIN, "chains_from_known_ancestors_equal_full_chains"),
        (CHAIN, "chains_follow_the_focus_and_the_container_sizes"),
        (
            CHAIN,
            "a_chain_cascades_only_elements_without_a_current_style",
        ),
        (
            FORMS,
            "changes_that_do_not_concern_the_controls_keep_their_states",
        ),
        (
            FORMS,
            "changes_that_concern_the_controls_rebuild_their_states",
        ),
        (FORMS, "ids_concern_the_controls_while_one_names_its_form"),
        (
            FORMS,
            "texts_concern_a_required_select_and_a_text_area_with_elements",
        ),
        (FORMS, "kept_states_keep_the_values_of_scripts"),
        (FORMS, "states_older_than_the_last_drain_are_rebuilt"),
        (CLASSES, "tokens_of_values"),
        (CLASSES, "search_of_tokens"),
        (CLASSES, "case_of_names"),
        (CLASSES, "the_bits_follow_the_attribute"),
        (
            "crates/dom/src/id_index.rs",
            "lookups_answer_as_the_table_of_all_ids",
        ),
        ("crates/dom/src/tree.rs", "size_of_a_node"),
        (
            "crates/layout/src/fragment.rs",
            "nodes_with_boxes_are_those_of_the_element_boxes",
        ),
    ];

    /// Step 8c, part B: one keyed hash for all tables (ADR 0083).
    pub(super) const SHARED_HASH: &[Named] = &[
        (HASH, "numbers_with_any_distance_spread"),
        (HASH, "names_with_a_counter_spread"),
        (HASH, "differences_do_not_cancel"),
        (HASH, "every_byte_and_the_length_count"),
        (HASH, "blocks_and_a_rest_are_one_text"),
        (HASH, "a_borrowed_name_finds_an_owned_one"),
        (
            HASH,
            "fingerprints_are_equal_in_the_process_and_tables_differ",
        ),
        (
            "crates/hash/tests/one_hash.rs",
            "the_tables_of_pages_have_the_keyed_hash",
        ),
        (
            "crates/engine/src/web_fonts.rs",
            "stopped_faces_come_in_the_order_of_their_making",
        ),
    ];

    pub(super) const HOSTILE: &[Named] = &[
        (RASTER_PY, "raster_bands_nested_layers_over_all_bands"),
        (RASTER_PY, "raster_bands_budget_runs_out_in_one_band"),
        (RASTER_PY, "scroll_shift_3000_scaled_pictures"),
        (RESTYLE_PY, "restyle_custom_property_of_100000_elements"),
        (
            RESTYLE_PY,
            "restyle_1000_nested_containers_change_their_type",
        ),
        (RESTYLE_PY, "restyle_2000_containers_with_20_readers"),
        (RESTYLE_PY, "restyle_after_each_of_300_style_sheets"),
    ];
}

mod item9_dist {
    //! Works item 9: the Cargo profile `dist` (link-time optimization of the whole program, one
    //! code generation unit) with `just dist` and `just run-dist`. Verdict: **met**.
    //!
    //! Tests: the guard `the_build_for_daily_use_is_defined` reads the profile and the recipes.
    //!
    //! What no test checks: that the build works and what it gains (no check builds it; tool
    //! runs: `docs/performance.md`, "The build for daily use").
}

mod item10_exit {
    //! Works item 10: the exit, measured on the slow cores and compared with `5f0413a8`: no
    //! script of a target page reaches a limit and target 17 starts in at most 6 s on the fast
    //! cores; `vm_bench` 1.5 times faster; the loads of YouTube, BBC, Craigslist, GitHub and Ars
    //! Technica 1.4 times faster, none slower; the wheel traces; no lower score, the hostile
    //! sets pass, test262 the same, no page more than 10 % more memory. Verdict: **met with two
    //! departures**: Ars Technica gives 28.4 frames a second and not 30, as on fast cores (the
    //! page asks for no more), and Wikipedia needs 11 % more memory on a single core (from two
    //! cores on less than the base). The numbers: `docs/performance.md`, "M30: the exit".
    //!
    //! What no test checks: target 17 with JavaScript (backlog); `compare --js` measures it.
    //!
    //! Tests: the score rows of the base, in [`SCORES`] (a later milestone can only raise them).

    /// (fixture, geometry, pixels) of `fixtures/scores.json` at 5f0413a8, and the row of
    /// `rts-astra` that step 1 added.
    pub(super) const SCORES: &[(&str, f64, f64)] = &[
        ("ars-technica", 1.0, 0.9991),
        ("bbc", 1.0, 0.9987),
        ("craigslist-posting", 1.0, 0.9994),
        ("github-swb", 1.0, 0.9992),
        ("hacker-news", 1.0, 0.9988),
        ("osm-zagreb", 1.0, 0.9993),
        ("rts-astra", 0.9841, 0.9992),
        ("senko-clock", 1.0, 0.9998),
        ("senko-net", 1.0, 0.9989),
        ("senko-rts", 1.0, 0.9996),
        ("sunvale", 1.0, 0.9996),
        ("super-on-and-off-road", 1.0, 1.0),
        ("videojs", 1.0, 0.9999),
        ("wikipedia-web-browser", 0.9977, 0.9948),
        ("youtube-watch", 1.0, 0.995),
    ];
}

/// The backlog items of the maps: (item, how the item starts, what it contains).
const BACKLOG: &[(&str, &str, &str)] = &[
    ("item 1", "Percentage heights: the block child", "rts-astra"),
    ("item 2", "BigInt arithmetic in a loop", "M30 step 8"),
    ("item 3", "Calls (M7 13b)", "`[object Set]`"),
    ("item 3", "Callbacks from natives", "(M30 step 3)"),
    ("item 4", "Property caches (M7 13a)", "M30 step 4"),
    (
        "item 4",
        "Objects and strings (M30 step 4)",
        "`InstanceSize`",
    ),
    (
        "item 5",
        "Parses on other threads (M30 step 5",
        "`importScripts`",
    ),
    ("item 5", "A second parse at a first call", "M30 step 5"),
    ("item 5", "Engine: a preload scanner", "ADR 0081"),
    (
        "item 7",
        "Layout takes the results of unchanged boxes",
        "blocks in normal flow are laid out again",
    ),
    (
        "item 8",
        "What a scroll of the viewport still draws",
        "M30 step 8a",
    ),
    ("item 8", "More than 48 disjoint pieces", "`merge_pairs`"),
    ("item 8", "A curve that the left edge", "M30 step 8a"),
    ("item 8", "A raster computes the bounds", "M30 step 8a"),
    (
        "item 8",
        "A modal layer of one translucent color",
        "M30 step 8a",
    ),
    ("item 8", "The layer of a turned group", "ADR 0082"),
    ("item 8", "Transparent huge pages", "M30 step 8a"),
    ("item 8", "Restyles, what is left", "M30 step 8b"),
    (
        "item 8",
        "A value that comes from `@container`",
        "M30 step 8b",
    ),
    ("item 8", "Form controls, what is left", "M30 step 8c"),
    ("item 8", "A text area takes the text", "M30 step 8c"),
    (
        "item 8",
        "Small differences from Chromium 148",
        "M30 step 8c",
    ),
];

/// The sections of `docs/performance.md` that the maps name.
const SECTIONS: &[&str] = &[
    "## M30: the base",
    "## Fewer and cheaper instructions (M30 step 2)",
    "## Cheaper calls (M30 step 3)",
    "## Cheaper calls of native functions (M30 step 3b)",
    "## Cheaper objects (M30 step 4)",
    "## M30 step 5: parses on other threads",
    "## M30 step 6: shaped text stays cached",
    "## M30 step 7: a layout takes the results",
    "## M30 step 8a: the raster on threads",
    "## M30 step 8b: cheaper restyles",
    "## The build for daily use",
];

/// The limits that the docs name: (source file, declaration, document, text of the document
/// with its white space collapsed).
const LIMITS: &[(&str, &str, &str, &str)] = &[
    (
        "crates/web/src/runtime.rs",
        "TASK_TIME_LIMIT: Duration = Duration::from_secs(30);",
        "docs/adr/0028-javascript-in-the-browser.md",
        "| Time per task, checkpoint or callback | 30 s",
    ),
    (
        "crates/web/src/runtime/budget.rs",
        "SCRIPT_BUDGET: Duration = Duration::from_secs(30);",
        "docs/adr/0028-javascript-in-the-browser.md",
        "| capacity 30 s |",
    ),
    (
        "crates/web/src/runtime/budget.rs",
        "TASK_ALLOWANCE: Duration = Duration::from_millis(500);",
        "docs/adr/0028-javascript-in-the-browser.md",
        "the part of each task above 500 ms and drains at half the speed",
    ),
    (
        "crates/web/src/runtime/budget.rs",
        "FRAME_EXEMPTION: Duration = Duration::from_secs(5);",
        "docs/adr/0028-javascript-in-the-browser.md",
        "count once they pass 5 s together",
    ),
    (
        "crates/js/src/vm/kept_trees.rs",
        "MAX_KEPT_TREES: usize = 12 << 20;",
        "docs/adr/0081-background-parse.md",
        "12 MiB of trees for a runtime",
    ),
    (
        "crates/js/src/vm/kept_trees.rs",
        "MAX_PROCESS_TREES: usize = 32 << 20;",
        "docs/adr/0081-background-parse.md",
        "32 MiB for all runtimes of the process",
    ),
    (
        "crates/js/src/vm/kept_trees.rs",
        "STAY: Duration = Duration::from_secs(10);",
        "docs/adr/0081-background-parse.md",
        "All trees of a runtime go 10 s after its last script",
    ),
    (
        "crates/web/src/background.rs",
        "MAX_THREADS: usize = 3;",
        "docs/adr/0081-background-parse.md",
        "At most 3 threads for all pages",
    ),
    (
        "crates/web/src/background.rs",
        "MAX_WAITING_BYTES: usize = 128 << 20;",
        "docs/adr/0081-background-parse.md",
        "into 128 MiB",
    ),
    (
        "crates/web/src/background.rs",
        "RESULT_TIME: Duration = Duration::from_secs(10);",
        "docs/adr/0081-background-parse.md",
        "A result waits for its page for 10 s",
    ),
    (
        "crates/engine/src/document/on_arrival.rs",
        "MIN_TEXT: usize = 8 << 10;",
        "docs/adr/0081-background-parse.md",
        "texts below 8 KiB or above 16 MiB",
    ),
    (
        "crates/engine/src/document/on_arrival.rs",
        "MAX_TEXT: usize = 16 << 20;",
        "docs/adr/0081-background-parse.md",
        "texts below 8 KiB or above 16 MiB",
    ),
    (
        "crates/paint/src/raster/gain.rs",
        "MAX_THREADS: usize = 3;",
        "docs/adr/0082-the-raster-in-bands-on-threads.md",
        "one thread for each 2 ms, at most three",
    ),
    (
        "crates/paint/src/raster/gain.rs",
        "MIN_NS: f64 = 5_000_000.0;",
        "docs/adr/0082-the-raster-in-bands-on-threads.md",
        "Below 5 ms: one thread",
    ),
    (
        "crates/paint/src/raster/gain.rs",
        "NS_PER_THREAD: f64 = 2_000_000.0;",
        "docs/adr/0082-the-raster-in-bands-on-threads.md",
        "one thread for each 2 ms",
    ),
    (
        "crates/layout/src/store.rs",
        "KEPT_LAYOUTS: usize = 4;",
        "docs/adr/0080-incremental-layout.md",
        "at most 4 and 2",
    ),
    (
        "crates/layout/src/store.rs",
        "KEPT_SIZES: usize = 2;",
        "docs/adr/0080-incremental-layout.md",
        "at most 4 and 2",
    ),
    (
        "crates/layout/src/store.rs",
        "SMALL_WORK: u64 = 32;",
        "docs/adr/0080-incremental-layout.md",
        "at most 32 boxes and lines",
    ),
    (
        "crates/text/src/cache.rs",
        "SHAPE_CACHE_BUDGET: usize = 4 << 20;",
        "docs/performance.md",
        "shaped runs (at most 4 MiB)",
    ),
    (
        "crates/text/src/cache.rs",
        "QUERY_CACHE_BUDGET: usize = 512 << 10;",
        "docs/performance.md",
        "(512 KiB, part of the web font state)",
    ),
    (
        "crates/text/src/cache.rs",
        "MAX_CACHED_METRICS: usize = 4096;",
        "docs/performance.md",
        "font metrics (4,096 entries)",
    ),
];

mod probes {
    use super::NATIVE_CALLS;
    use crate::common::exit_guards::{Answer, How, Part, Probe};

    pub(super) const NATIVE: Probe = Probe {
        file: "tools/probes/native-calls.json",
        answers: "crates/engine/tests/data/native-calls.json",
        count: 1,
        parts: &[Part {
            cases: "native-calls",
            count: 1,
            answer: Answer::Probe,
            how: How::Tests(&[(NATIVE_CALLS, "calls_of_natives_give_what_chromium_gives")]),
        }],
    };
}

mod guards {
    //! The guards of the file (the module docs of the file).

    use serde_json::Value;

    use super::{
        BACKLOG, LIMITS, NATIVE_CALLS, Named, SECTIONS, item1_limits as i1,
        item2_instructions as i2, item3_calls as i3, item4_objects as i4, item5_compile as i5,
        item6_text as i6, item7_layout as i7, item8_scrolling as i8, item10_exit as i10, probes,
    };
    use crate::common::exit_guards::{
        Files, backlog_items, check_hostile_files, check_probe, read, table_entries, test_problem,
    };
    use crate::common::repo_root;

    const HOSTILE_DIR: &str = "tools/swbtools/hostile_cases";

    fn hostile() -> Vec<&'static Named> {
        [
            i1::HOSTILE,
            i4::HOSTILE,
            i5::HOSTILE,
            i6::HOSTILE,
            i7::HOSTILE,
            i8::HOSTILE,
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    #[test]
    fn every_test_of_the_map_exists() {
        let tests = [
            ("item 1", i1::TESTS),
            ("item 2", i2::TESTS),
            ("item 3", i3::TESTS),
            ("item 4", i4::TESTS),
            ("item 5", i5::TESTS),
            ("item 6", i6::TESTS),
            ("item 7", i7::TESTS),
            ("item 8", i8::RASTER),
            ("item 8", i8::RESTYLE),
            ("item 8", i8::REPEATED),
            ("item 8", i8::SHARED_HASH),
        ];
        let mut problems = Vec::new();
        for (item, tests) in tests {
            for (file, name) in tests {
                test_problem(item, file, name, false, &mut problems);
            }
        }
        for (file, name) in hostile() {
            test_problem("hostile", file, name, false, &mut problems);
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn the_probe_case_has_its_answer_and_a_test() {
        let mut problems = Vec::new();
        check_probe(
            "item 3",
            &probes::NATIVE,
            &mut problems,
            &mut Files::default(),
        );
        let name = "calls_of_natives_give_what_chromium_gives";
        test_problem("item 3", NATIVE_CALLS, name, false, &mut problems);
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// A new departure needs an entry in the map of its item (the reason and its backlog line).
    #[test]
    fn the_departure_table_has_the_size_of_the_map() {
        assert_eq!(table_entries(NATIVE_CALLS, "DEPARTURES"), 1);
    }

    #[test]
    fn the_backlog_lines_of_the_maps_exist() {
        let items = backlog_items();
        let mut problems = Vec::new();
        for (item, phrase, contains) in BACKLOG {
            let head = format!("- {phrase}");
            match items.iter().find(|i| i.starts_with(&head)) {
                None => problems.push(format!("{item}: no backlog item starts with {phrase:?}")),
                Some(text) if !text.contains(contains) => {
                    problems.push(format!("{item}: the item {phrase:?} lacks {contains:?}"));
                }
                Some(_) => {}
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn the_performance_sections_of_the_maps_exist() {
        let text = read("docs/performance.md");
        for section in SECTIONS {
            assert!(
                text.lines().any(|l| l.starts_with(section)),
                "docs/performance.md has no section {section:?}"
            );
        }
    }

    #[test]
    fn the_hostile_cases_are_exactly_the_named_ones() {
        let files = [
            ("script_limits.py", 3),
            ("js_objects.py", 3),
            ("background_parse.py", 6),
            ("text_cache.py", 2),
            ("layout_store.py", 3),
            ("raster_bands.py", 3),
            ("restyle_scope.py", 4),
        ]
        .map(|(name, count)| (format!("{HOSTILE_DIR}/{name}"), count));
        let files: Vec<(&str, &str, usize)> = files
            .iter()
            .map(|(path, count)| (path.as_str(), "", *count))
            .collect();
        assert_eq!(check_hostile_files(&files, &hostile()), 24);
    }

    #[test]
    fn the_new_decision_records_are_listed() {
        let index = read("docs/adr/README.md");
        let mut numbers = Vec::new();
        for entry in std::fs::read_dir(repo_root().join("docs/adr")).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            let Some(number) = name.split('-').next().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            if number >= 80 {
                assert!(
                    index.contains(&format!("]({name})")),
                    "docs/adr/README.md does not list {name}"
                );
                numbers.push(number);
            }
        }
        for number in 80..=82 {
            assert!(numbers.contains(&number), "ADR {number:04} is missing");
        }
    }

    #[test]
    fn the_limits_of_the_docs_equal_the_constants() {
        let mut problems = Vec::new();
        for (source, declaration, doc, text) in LIMITS {
            if !read(source).contains(declaration) {
                problems.push(format!("{source} has no {declaration:?}: update {doc}"));
            }
            let words = read(doc).split_whitespace().collect::<Vec<_>>().join(" ");
            if !words.contains(text) {
                problems.push(format!("{doc} lacks {text:?} ({source}: {declaration})"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn the_build_for_daily_use_is_defined() {
        let manifest = read("Cargo.toml");
        let profile = manifest
            .split("[profile.dist]")
            .nth(1)
            .expect("Cargo.toml has the profile dist");
        let profile = profile.split("\n[").next().unwrap_or_default();
        for line in [
            "inherits = \"release\"",
            "lto = \"fat\"",
            "codegen-units = 1",
        ] {
            assert!(profile.lines().any(|l| l == line), "profile dist: {line}");
        }
        let justfile = read("justfile");
        for recipe in ["\ndist:", "\nrun-dist "] {
            assert!(
                justfile.contains(recipe),
                "justfile has no recipe {recipe:?}"
            );
        }
    }

    #[test]
    fn the_scores_of_the_fixtures_are_at_least_the_ones_of_the_base() {
        let scores: Value = serde_json::from_str(&read("fixtures/scores.json")).unwrap();
        assert_eq!(
            scores.as_object().map(serde_json::Map::len),
            Some(i10::SCORES.len()),
            "fixtures/scores.json has other rows: update item 10"
        );
        let mut problems = Vec::new();
        for (name, geometry, pixels) in i10::SCORES {
            let row = &scores[*name];
            for (key, least) in [("geometry", geometry), ("pixels", pixels)] {
                match row[key].as_f64() {
                    Some(v) if v >= *least => {}
                    other => problems.push(format!("{name} {key}: {other:?}, at least {least}")),
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
