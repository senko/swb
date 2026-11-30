"""`tools/player/plog.py`: the reader of the player log runs (no Chromium)."""

import importlib.util
import json
from pathlib import Path

import pytest

PLOG_PATH = Path(__file__).resolve().parents[1] / "player" / "plog.py"
spec = importlib.util.spec_from_file_location("plog", PLOG_PATH)
plog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plog)


def run(src: str, extra: list[dict] | None = None) -> list[dict]:
    log = [
        {"t": 10.0, "k": "create", "o": "ms#1", "what": "MediaSource"},
        {"t": 11.0, "k": "set", "o": "media", "p": "src", "v": src},
        {
            "t": 12.0,
            "k": "call",
            "o": "sb#1",
            "m": "appendBuffer",
            "bytes": 676,
            "ts": 0,
            "bufBefore": "",
        },
        {"t": 13.0, "k": "media-ev", "ev": "timeupdate", "ct": 0.2},
        {"t": 14.0, "k": "input", "ev": "click", "x": 1, "y": 2},
        {"t": 15.0, "k": "set", "o": "media", "p": "currentTime", "v": 17.903},
        {"t": 16.0, "k": "attr", "el": "div", "name": "data-user-active", "old": "", "v": None},
    ]
    log.extend(extra or [])
    state = {"t": 1.0, "video": {"ct": 0}, "skin": {}, "fsEl": None}
    return [
        {"state": state, "len": 0, "dump": None},
        {"state": state, "len": len(log), "dump": {"log": log}},
    ]


def test_runs_with_other_times_blob_urls_and_seek_times_are_the_same():
    a = plog.reduce(plog.log_of(run("blob:https://x/1")))
    shifted = run("blob:https://x/2")
    shifted[1]["dump"]["log"][5]["v"] = 17.8
    for entry in shifted[1]["dump"]["log"]:
        entry["t"] += 5
    assert plog.first_difference(a, plog.reduce(plog.log_of(shifted))) is None


def test_a_different_call_is_the_first_difference():
    other = run("blob:x", [{"t": 20.0, "k": "call", "o": "sb#1", "m": "remove", "a": [0, 1]}])
    difference = plog.first_difference(
        plog.reduce(plog.log_of(run("blob:x"))), plog.reduce(plog.log_of(other))
    )
    assert difference is not None and "prefix" in difference


def test_show_filters_by_kind_and_time():
    log = plog.log_of(run("blob:x"))
    lines = plog.show_lines(log, {"set"}, start=10.5)
    assert len(lines) == 2 and all(" set " in line for line in lines)
    assert (
        plog.show_lines(log, skip=frozenset({"input", "attr"}), end=12.0)[-1].split()[1] == "call"
    )


def test_a_run_without_a_dump_has_an_empty_log(tmp_path):
    path = tmp_path / "run.json"
    path.write_text(json.dumps(run("x")[:1]))
    assert plog.log_of(plog.load(path)) == []
    assert plog.state_lines(plog.load(path))[0].startswith("t=")


def test_same_needs_two_runs_and_compares_them(tmp_path, capsys):
    a, b = tmp_path / "a.json", tmp_path / "b.json"
    a.write_text(json.dumps(run("blob:x")))
    b.write_text(json.dumps(run("blob:y")))
    with pytest.raises(SystemExit) as error:
        plog.main(["plog.py", "same", str(a)])
    assert error.value.code == 2
    assert plog.main(["plog.py", "same", str(a), str(b)]) == 0
    assert "b.json: equal" in capsys.readouterr().out
