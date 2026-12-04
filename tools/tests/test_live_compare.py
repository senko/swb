"""Tests of the comparison of swb's live-stream runs with Chromium's committed answers (M16
step 3a): the compact form, the checks and the tolerances, the departures, the answers file
against the cases file, and the swb command line of a live case (real time, the timeout of
the case). No swb and no Chromium run."""

import importlib
import json
from pathlib import Path

import pytest

from swbtools import live_compare
from swbtools.live_cases import CASES_FILE, CASES_FILES, FORMS_CASES_FILE, swb_arguments
from swbtools.live_compare import (
    ANSWERS_FILE,
    FORMS_ANSWERS_FILE,
    LEAD_LESS_S,
    LEAD_MORE_S,
    TOLERANCE_BUFFERED_S,
    TOLERANCE_MS,
    build_answers,
    compact_case,
    compare_case,
    load_answers,
    merge_runs,
)
from swbtools.probe_cases import read_cases

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture(autouse=True)
def no_departures(monkeypatch: pytest.MonkeyPatch) -> None:
    """The tests of the checks run without the real lists of departures and truncations (a
    case named `x` has none anyway; the real lists have no wildcard)."""
    monkeypatch.setattr(live_compare, "DEPARTURES", {})
    monkeypatch.setattr(live_compare, "STATE_DEPARTURES", {})
    monkeypatch.setattr(live_compare, "END_DEPARTURES", {})
    monkeypatch.setattr(live_compare, "TRUNCATE_AFTER", {})


def state(e: str, t: float, ct: float = 0.0, rs: int = 3, ns: int = 2, b: float = 0.5) -> dict:
    return {
        "e2": e,
        "t": t,
        "ct": ct,
        "rs": rs,
        "ns": ns,
        "p": False,
        "e": False,
        "d": "Infinity",
        "b": [[0, ct + b]] if b else [],
        "sk": [[0, None]],
    }


def run(
    shift: float = 0.0,
    events: list[str] | None = None,
    ahead: float = 2.3,
    event_ahead: float = 0.5,
) -> dict:
    """The value of a `liveRun` of a case that plays 6 s: the click at t0 = 100 ms. The events
    have `event_ahead` seconds of `buffered` ahead of the position, the samples `ahead`."""
    names = events or [
        "play", "loadstart", "durationchange", "loadedmetadata", "canplay", "playing",
    ]  # fmt: skip
    ev = [state(n, 100 + 10 * i + shift, b=event_ahead) for i, n in enumerate(names)]
    samples = []
    for i in range(24):
        s = state("s", 100 + 250 * i, ct=0.25 * i, rs=4, ns=1, b=ahead)
        samples.append(s)
    marks = {"t0": 100, "ev": ev, "s": samples, "play": "resolved", "marks": []}
    return {
        "m": marks,
        "log": [{"path": "live.mp3", "range": "bytes=0-", "closed_by": ""}],
        "end": 6000,
    }


def test_the_compact_form_has_the_events_with_times_after_the_click() -> None:
    answer = compact_case(run())
    assert [e["e"] for e in answer["events"]] == [
        "play", "loadstart", "durationchange", "loadedmetadata", "canplay", "playing",
    ]  # fmt: skip
    assert answer["events"][0]["t"] == 0
    assert answer["events"][1]["t"] == 10
    assert answer["events"][2]["sk"] == [[0, None]]
    assert answer["steady_ahead"] == {"min": 2.3, "max": 2.3}
    assert answer["end"]["rs"] == 4


def test_progress_and_suspend_are_kept_once_with_their_count() -> None:
    value = run(events=["play", "progress", "suspend", "progress", "suspend", "progress"])
    answer = compact_case(value)
    names = [(e["e"], e.get("n")) for e in answer["events"]]
    assert names == [("play", None), ("progress", 3), ("suspend", 2)]


def test_the_median_of_the_runs_is_the_time_of_an_event() -> None:
    runs = [compact_case(run(shift=s)) for s in (0, 6, 30)]
    merged = merge_runs(runs)
    assert merged["events"][0]["t"] == 6
    assert (merged["events"][0]["t_min"], merged["events"][0]["t_max"]) == (0, 30)
    assert merged["runs"] == 3


def test_equal_runs_agree() -> None:
    answer = compact_case(run())
    report = compare_case("x", answer, run(shift=TOLERANCE_MS - 1))
    assert not report.failed, [c for c in report.checks if not c.ok]


def test_an_event_later_than_the_tolerance_fails() -> None:
    report = compare_case("x", compact_case(run()), run(shift=TOLERANCE_MS + 10))
    failed = {c.key for c in report.checks if c.failed}
    assert failed == {"event-times"}


def test_a_missing_or_extra_event_fails_the_order_check() -> None:
    answer = compact_case(run())
    other = run(events=["play", "loadstart", "durationchange", "loadedmetadata", "playing"])
    report = compare_case("x", answer, other)
    failed = {c.key for c in report.checks if c.failed}
    assert "events" in failed
    detail = next(c.detail for c in report.checks if c.key == "events")
    assert "canplay" in detail


def test_a_state_that_differs_at_an_event_fails() -> None:
    value = run()
    value["m"]["ev"][5]["rs"] = 4
    report = compare_case("x", compact_case(run()), value)
    assert {c.key for c in report.checks if c.failed} == {"states"}


def test_buffered_ahead_is_bounded_on_both_sides() -> None:
    """The lead while playing: the greatest may be `LEAD_MORE_S` more than Chromium's (the
    backlog of the demuxer counts), the least only `LEAD_LESS_S` less."""
    answer = compact_case(run(ahead=2.3))
    for ahead in (2.3 + LEAD_MORE_S - 0.01, 2.3 - LEAD_LESS_S + 0.01):
        report = compare_case("x", answer, run(ahead=ahead))
        assert not any(c.failed for c in report.checks), ahead
    for ahead in (2.3 + LEAD_MORE_S + 0.05, 2.3 - LEAD_LESS_S - 0.05):
        report = compare_case("x", answer, run(ahead=ahead))
        assert {c.key for c in report.checks if c.failed} == {"buffered-ahead"}, ahead


def test_the_lead_at_an_event_is_bounded_and_less_is_allowed_at_canplaythrough() -> None:
    names = ["play", "loadedmetadata", "canplaythrough", "playing"]
    answer = compact_case(run(events=names, event_ahead=2.3))
    inside = compare_case("x", answer, run(events=names, event_ahead=2.3 + LEAD_MORE_S - 0.01))
    assert not any(c.failed for c in inside.checks)
    more = compare_case("x", answer, run(events=names, event_ahead=2.3 + LEAD_MORE_S + 0.05))
    assert {c.key for c in more.checks if c.failed} == {"buffered-lead"}
    # 1 s less: at `canplaythrough` only (the backlog has not filled), not at `playing`.
    value = run(events=names, event_ahead=2.3)
    for e in value["m"]["ev"]:
        if e["e2"] == "canplaythrough":
            e["b"] = [[0, e["ct"] + 1.3]]
    assert not any(c.failed for c in compare_case("x", answer, value).checks)
    for e in value["m"]["ev"]:
        if e["e2"] == "playing":
            e["b"] = [[0, e["ct"] + 1.3]]
    less = compare_case("x", answer, value)
    assert {c.key for c in less.checks if c.failed} == {"buffered-lead"}


def test_the_structure_of_buffered_has_no_departure() -> None:
    """Empty or not, the number of ranges and the start: wherever the lead is not compared."""
    answer = compact_case(run(event_ahead=0.5))
    empty = run(event_ahead=0.5)
    empty["m"]["ev"][3]["b"] = []
    report = compare_case("x", answer, empty)
    assert {c.key for c in report.checks if c.failed} == {"buffered"}
    two = run(event_ahead=0.5)
    two["m"]["ev"][3]["b"] = [[0, 0.2], [0.4, 0.8]]
    assert {c.key for c in compare_case("x", answer, two).checks if c.failed} == {"buffered"}
    late = run(event_ahead=0.5)
    late["m"]["ev"][3]["b"] = [[0.3, 0.5]]
    assert {c.key for c in compare_case("x", answer, late).checks if c.failed} == {"buffered"}


def test_the_real_departures_have_no_wildcard() -> None:
    importlib.reload(live_compare)
    try:
        assert not [k for k in live_compare.DEPARTURES if k[0] == "*"]
        assert not [k for k in live_compare.STATE_DEPARTURES if k[0] == "*"]
        assert not [k for k in live_compare.END_DEPARTURES if k[0] == "*"]
    finally:
        importlib.reload(live_compare)


def test_a_state_departure_lists_one_field_and_the_others_still_fail(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setitem(live_compare.STATE_DEPARTURES, ("x", "ns"), "the loader fetches again")
    value = run()
    for e in value["m"]["ev"][3:]:
        e["ns"] = 1
    report = compare_case("x", compact_case(run()), value)
    assert not report.failed
    line = next(c for c in report.checks if c.key == "states.ns")
    assert line.reason == "the loader fetches again"
    value["m"]["ev"][5]["rs"] = 4
    report = compare_case("x", compact_case(run()), value)
    assert {c.key for c in report.checks if c.failed} == {"states"}


def test_an_end_departure_lists_one_field_and_the_others_still_fail(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setitem(live_compare.END_DEPARTURES, ("x", "rs"), "ends in a stall")
    value = run()
    value["m"]["s"][-1]["rs"] = 2
    report = compare_case("x", compact_case(run()), value)
    assert not report.failed
    assert next(c for c in report.checks if c.key == "end.rs").reason == "ends in a stall"
    value["m"]["s"][-1]["ns"] = 3
    report = compare_case("x", compact_case(run()), value)
    assert {c.key for c in report.checks if c.failed} == {"end"}


def test_a_truncated_case_compares_the_events_up_to_the_first_one_named(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setitem(live_compare.TRUNCATE_AFTER, "x", "playing")
    names = ["play", "loadedmetadata", "playing", "waiting", "canplay", "playing"]
    answer = compact_case(run(events=names))
    stalls = run(events=[*names, "waiting", "canplay", "playing"])
    stalls["m"]["ev"][3]["rs"] = 2
    assert not any(c.failed for c in compare_case("x", answer, stalls).checks)
    # Before the first `playing` everything is compared.
    late = run(events=names, shift=0.0)
    late["m"]["ev"][2]["t"] += TOLERANCE_MS + 20
    assert {c.key for c in compare_case("x", answer, late).checks if c.failed} == {"event-times"}


def test_a_listed_departure_does_not_fail_and_says_why(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setitem(
        live_compare.DEPARTURES, ("x", "buffered-ahead"), "the backlog counts as buffered"
    )
    report = compare_case("x", compact_case(run(ahead=2.3)), run(ahead=4.0))
    assert not report.failed
    ahead = next(c for c in report.checks if c.key == "buffered-ahead")
    assert not ahead.ok
    assert ahead.reason == "the backlog counts as buffered"
    text = live_compare.format_reports([report])
    assert "departure: the backlog counts as buffered" in text


def test_seek_values_do_not_depend_on_the_length_of_buffered() -> None:
    seeks = [
        {"label": "inside", "to": 3.6, "threw": None, "ct_after_set": 3.6, "ct_after_3s": 6.55},
        {"label": "past", "to": 57.2, "threw": None, "ct_after_set": 57.2, "ct_after_3s": 57.2},
    ]
    base = run()
    chromium = {**base, "seeks": seeks, "buffered_at_seeks": {"start": 0, "end": 7.26}}
    other = [{**seeks[0], "to": 4.0, "ct_after_set": 4.0, "ct_after_3s": 7.0}, dict(seeks[1])]
    swb = {**base, "seeks": other, "buffered_at_seeks": {"start": 0, "end": 8.0}}
    report = compare_case("seek", compact_case(chromium), swb)
    assert not any(c.failed for c in report.checks), [c for c in report.checks if c.failed]
    swb["seeks"][1]["ct_after_3s"] = 60.2
    report = compare_case("seek", compact_case(chromium), swb)
    assert {c.key for c in report.checks if c.failed} == {"extra"}


def test_the_server_view_compares_ranges_and_the_client_close() -> None:
    answer = compact_case(run())
    other = run()
    other["log"] = [{"path": "live.mp3", "range": "bytes=0-", "closed_by": "client"}]
    report = compare_case("x", answer, other)
    assert {c.key for c in report.checks if c.failed} == {"server"}
    # An open connection and the end of the stream are the same to the client.
    other["log"] = [{"path": "live.mp3", "range": "bytes=0-", "closed_by": "end"}]
    assert not compare_case("x", answer, other).failed


def test_requests_that_start_together_may_arrive_in_any_order() -> None:
    first = {"path": "a.mp3", "range": "bytes=0-", "closed_by": ""}
    second = {"path": "b.mp3", "range": "bytes=0-", "closed_by": ""}
    value = run()
    value["log"] = [first, second]
    other = run()
    other["log"] = [second, first]
    assert not compare_case("x", compact_case(value), other).failed


def test_the_answers_file_has_every_case_of_the_cases_file() -> None:
    names = [case.name for case in read_cases(ROOT / CASES_FILE)]
    answers = load_answers(ROOT / ANSWERS_FILE)
    assert answers["tolerance"] == {"event_ms": TOLERANCE_MS, "buffered_s": TOLERANCE_BUFFERED_S}
    assert sorted(answers["cases"]) == sorted(names)
    for name, case in answers["cases"].items():
        assert case["server"], name
        if name != "loadedmetadata-threshold":
            assert case["events"], name
            assert case["events"][0]["t"] <= case["events"][-1]["t"], name


def test_the_forms_answers_have_every_case_of_the_forms_file() -> None:
    names = [case.name for case in read_cases(ROOT / FORMS_CASES_FILE)]
    answers = load_answers(ROOT / FORMS_ANSWERS_FILE)
    assert len(names) == len(set(names))
    assert sorted(answers["cases"]) == sorted(names)
    assert not set(names) & {case.name for case in read_cases(ROOT / CASES_FILE)}
    for name, case in answers["cases"].items():
        assert case["server"] and case["events"], name
        assert case["runs"] == 3, name


def test_every_departure_names_a_case_that_the_files_have() -> None:
    """A typo in a case name would leave a difference unlisted (the lists are reloaded: the
    autouse fixture empties them)."""
    names = {case.name for file in CASES_FILES for case in read_cases(ROOT / file)}
    module = importlib.reload(live_compare)
    try:
        for table in (module.DEPARTURES, module.STATE_DEPARTURES, module.END_DEPARTURES):
            for case, _key in table:
                assert case in names, case
    finally:
        importlib.reload(live_compare)


def test_the_answers_are_made_from_runs_and_keep_the_order_of_events() -> None:
    text = json.dumps({"cases": [{"name": "c", "results": [{"kind": "js", "value": run()}]}]})
    answers = build_answers([text, text], "test")
    assert answers["runs"] == 2
    assert list(answers["cases"]) == ["c"]
    assert answers["cases"]["c"]["runs"] == 2


def test_probe_with_swb_compares_a_live_case_by_the_comparison_not_as_text() -> None:
    from swbtools.probe import attach_live_comparison
    from swbtools.probe_format import CaseResult, Row, SwbValue

    chromium = run()
    late = run(shift=TOLERANCE_MS + 20)
    for swb_value, outside in ((run(shift=5), False), (late, True)):
        row = Row("js", "liveRun(30000)", {"value": chromium})
        row.swb_value = SwbValue(json.dumps(swb_value), outside=True)  # the text differs
        result = CaseResult("x", (400, 200), [row])
        attach_live_comparison(result, "x")
        assert row.swb_value is not None
        assert row.swb_value.outside is outside, row.swb_value.text
        assert row.swb_value.text.startswith("== x:")


def test_a_live_case_runs_in_real_time_with_the_timeout_of_the_case() -> None:
    cases = {case.name: case for case in read_cases(ROOT / CASES_FILE)}
    burst = swb_arguments(cases["burst"])
    assert "--virtual-time" not in burst
    assert burst[burst.index("--timeout") + 1] == "150"
    assert "--js" in burst
    assert any(a.startswith("--eval=liveRun(30000)") for a in burst)
    assert any(a.startswith('--steps=[{"click"') for a in burst)
