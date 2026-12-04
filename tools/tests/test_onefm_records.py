"""`tools/onefm_records.py` (M16 step 3c): the reduction of Chromium's runs and the choice of pixel
points. No Chromium: the runs and the screenshots are data."""

import importlib.util
import json
import sys
from pathlib import Path

import pytest
from PIL import Image, ImageDraw

SCRIPT = Path(__file__).resolve().parents[1] / "onefm_records.py"
spec = importlib.util.spec_from_file_location("onefm_records", SCRIPT)
assert spec is not None and spec.loader is not None
records = importlib.util.module_from_spec(spec)
sys.modules["onefm_records"] = records
spec.loader.exec_module(records)


def run(t_play: int, view: str = "v") -> list:
    """The records of one replay: after the load, after the last group (as the text of
    `window.__ofm.dump()`, which is what `replay` keeps for a string value)."""
    first = {"view": view, "elements": 1, "phases": {}}
    last = {
        "view": view,
        "elements": 4,
        "phases": {
            "play": [{"t": 0, "ev": "state a"}, {"t": t_play, "ev": "play() resolved"}],
            "stop": [{"t": 1, "ev": "pause()"}],
        },
    }
    return [json.dumps(first), {}, json.dumps(last)]


def test_the_runs_give_the_least_and_the_greatest_time_of_each_event() -> None:
    data = records.reduce_runs([run(270), run(276), run(274)])
    assert data["view"] == "v" and data["elements"] == 4
    assert data["phases"]["play"] == [["state a", 0, 0], ["play() resolved", 270, 276]]
    assert data["phases"]["stop"] == [["pause()", 1, 1]]


def test_runs_that_differ_in_the_first_view_or_the_events_are_an_error() -> None:
    with pytest.raises(ValueError, match="first view of run 2"):
        records.reduce_runs([run(270), run(270, view="other")])
    other = run(270)
    last = json.loads(other[-1])
    last["phases"]["play"].append({"t": 300, "ev": "extra"})
    other[-1] = json.dumps(last)
    with pytest.raises(ValueError, match="differ between the runs"):
        records.reduce_runs([run(270), other])


def test_points_are_flat_squares_and_the_play_group_has_the_changed_ones() -> None:
    load = Image.new("RGB", (1280, 800), (250, 250, 250))
    play = load.copy()
    draw = ImageDraw.Draw(play)
    draw.rectangle((294, 318, 379, 403), fill=(10, 20, 30))  # the hero's button changed
    draw.line((0, 100, 1280, 100), fill=(0, 0, 0))  # a thin line: not a flat square
    noisy = load.copy()
    ImageDraw.Draw(noisy).point((128, 80), fill=(0, 0, 0))  # an isolated pixel at a grid point
    points = records.pick_points(noisy, play)
    xy = {(x, y) for x, y, *_ in points["load"]}
    assert (128, 80) not in xy and (8, 8) in xy  # the square around (128, 80) is not flat
    assert all(r == g == b == 250 for _, _, r, g, b in points["load"])
    changed = {(x, y): rgb for x, y, *rgb in points["play"]}
    inside = {p: rgb for p, rgb in changed.items() if 294 <= p[0] <= 379 and 318 <= p[1] <= 403}
    assert inside and all(rgb == [10, 20, 30] for rgb in inside.values())
    # Points that did not change between the two states are not in the play group; the
    # isolated pixel of `noisy` makes (128, 80) differ, and it is flat in `play`.
    assert (8, 8) not in changed and set(changed) - set(inside) == {(128, 80)}
