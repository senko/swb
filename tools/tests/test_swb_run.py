"""`tools/player/swb_run.py`: the steps and the records of the player log runs in swb."""

import importlib.util
import json
from pathlib import Path

import pytest

PATH = Path(__file__).resolve().parents[1] / "player" / "swb_run.py"
spec = importlib.util.spec_from_file_location("swb_run", PATH)
swb_run = importlib.util.module_from_spec(spec)
spec.loader.exec_module(swb_run)

GROUPS = [
    {"name": "play", "steps": [{"hover": [640, 300]}, {"wait": 3000}]},
    {
        "name": "menu",
        "steps": [
            {"wait": 600},
            {"click": ".media-menu-trigger-item:has-text('Quality')"},
            {"wait": 2500},
        ],
    },
]


def test_a_has_text_click_becomes_a_mark_and_a_click_on_it():
    steps = swb_run.flatten(GROUPS, record=False)
    assert [next(iter(s)) for s in steps] == ["hover", "wait", "wait", "eval", "click", "wait"]
    assert steps[3]["eval"].count("Quality") == 1
    assert '".media-menu-trigger-item"' in steps[3]["eval"]
    assert steps[4] == {"click": swb_run.MARK}


def test_records_come_after_the_load_and_each_group():
    steps = swb_run.flatten(GROUPS)
    kinds = [next(iter(s)) for s in steps]
    assert kinds[0] == kinds[-1] == "record" and kinds.count("record") == 3
    assert steps[0]["record"] == swb_run.RECORD


def test_extras_wait_before_a_group_and_a_negative_one_shortens_a_wait():
    steps = swb_run.flatten(GROUPS, [0, 1.5], record=False)
    assert steps[2] == {"wait": 1500}
    steps = swb_run.flatten(GROUPS, [0, -0.5], record=False)
    assert steps[1] == {"wait": 2500}
    with pytest.raises(ValueError, match="no wait to shorten"):
        swb_run.flatten(GROUPS, [0, -9], record=False)


def test_extras_after_wait_at_the_end_of_a_group_and_never_shorten():
    steps = swb_run.flatten(GROUPS, [0, 1.5], record=False, after=True)
    assert steps[-1] == {"wait": 1500} and steps.count({"wait": 1500}) == 1
    with pytest.raises(ValueError, match="cannot come after"):
        swb_run.flatten(GROUPS, [0, -0.5], record=False, after=True)


def test_an_extra_pair_waits_before_and_after_the_group():
    assert swb_run.parse_extras("0.5,1.96/1.86,2") == [0.5, (1.96, 1.86), 2.0]
    steps = swb_run.flatten(GROUPS, [(0.5, 0.25), (1.0, 2.0)], record=False)
    waits = [s["wait"] for s in steps if "wait" in s]
    # Before the first group 500 ms and after it 250 ms; the second group's 1000 ms and 2000 ms.
    assert waits[0] == 500 and 250 in waits and 1000 in waits and waits[-1] == 2000
    # In the `after` mode a pair still puts its first number before the group.
    steps = swb_run.flatten(GROUPS, [(0.5, 0.0), 1.5], record=False, after=True)
    assert steps[0] == {"wait": 500} and steps[-1] == {"wait": 1500}
    with pytest.raises(ValueError, match="cannot come after"):
        swb_run.flatten(GROUPS, [(0.5, -0.5)], record=False)


def test_the_extras_of_a_chromium_run_are_what_its_groups_took_beyond_their_waits():
    records = [{"state": {"t": 1000}}, {"state": {"t": 5000}}, {"state": {"t": 7300}}]
    assert swb_run.extras_of(GROUPS, records) == [1.0, 0.0]


def test_the_group_steps_of_the_input_tests_are_the_checked_in_data():
    path = swb_run.ROOT / "crates/automation/tests/data/videojs-player-groups-steps.json"
    assert json.loads(path.read_text(encoding="utf-8")) == swb_run.group_steps()
    for groups in swb_run.group_steps().values():
        assert groups and all(g["steps"] and g["name"] for g in groups)


def test_the_source_groups_are_not_changed():
    before = json.dumps(GROUPS)
    swb_run.flatten(GROUPS, [0, -0.5])
    assert json.dumps(GROUPS) == before


def test_records_are_the_json_texts_of_the_value_lines():
    out = "\n".join(
        [
            "not json",
            json.dumps({"value": json.dumps({"state": 1})}),
            json.dumps({"value": 5}),
            json.dumps({"error": "x"}),
            json.dumps({"value": "{broken"}),
            json.dumps({"value": json.dumps({"state": 2, "dump": None})}),
        ]
    )
    assert swb_run.records_of(out) == [{"state": 1}, {"state": 2, "dump": None}]


def test_the_steps_of_the_exit_test_are_the_checked_in_data():
    path = swb_run.ROOT / "crates/automation/tests/data/videojs-player-steps.json"
    assert json.loads(path.read_text(encoding="utf-8")) == swb_run.exit_test_steps()


def test_the_scenarios_of_the_player_steps_flatten():
    for name in ("idle", "play-end", "quality"):
        steps = swb_run.flatten(swb_run.load_groups(name), record=False)
        assert steps and all(len(s) == 1 for s in steps)
