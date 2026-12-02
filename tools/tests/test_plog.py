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


def video(ct, paused=False):
    return {
        "ct": ct,
        "paused": paused,
        "ended": False,
        "muted": False,
        "vol": 1.0,
        "rate": 1,
        "seeking": False,
        "rs": 4,
    }


def state(t, ct, paused=False, **more):
    base = {
        "t": t,
        "video": video(ct, paused),
        "skin": {},
        "controls": {"op": "1", "vis": "visible"},
        "volSlider": None,
        "menu": ["QualityAuto (540p)"],
        "popovers": ["div#tip-_r1_.media-popup"],
        "expanded": ["button#a-_r2_.x=false"],
        "pressed": [],
        "active": "div#c.media-container",
        "dialogs": [],
        "fsEl": None,
    }
    base.update(more)
    return base


def group_run():
    log = [
        {"t": 1100.0, "k": "input", "ev": "keydown", "key": "ArrowRight"},
        {"t": 1101.0, "k": "set", "o": "media", "p": "currentTime", "v": 20.26},
        {"t": 1102.0, "k": "media-ev", "o": "video#1", "ev": "seeking", "vw": 1280, "vh": 720},
        {"t": 1103.0, "k": "media-ev", "o": "video#1", "ev": "resize", "vw": 960, "vh": 540},
        {"t": 1104.0, "k": "media-ev", "o": "video#1", "ev": "timeupdate", "vw": 960, "vh": 540},
        {"t": 1105.0, "k": "media-ev", "o": "video#1", "ev": "seeked", "vw": 960, "vh": 540},
        {
            "t": 1106.0,
            "k": "attr",
            "el": "div#tip-_r1_.media-popup",
            "name": "data-open",
            "old": None,
            "v": "",
        },
        {
            "t": 1107.0,
            "k": "attr",
            "el": "time.video-controls-remaining-time-value",
            "name": "aria-label",
            "old": "a",
            "v": "b",
        },
        {
            "t": 1108.0,
            "k": "attr",
            "el": "div.video-controls",
            "name": "data-swbpick",
            "old": None,
            "v": "1",
        },
        {
            "t": 3100.0,
            "k": "attr",
            "el": "div.video-controls",
            "name": "data-user-active",
            "old": "",
            "v": None,
        },
    ]
    return [
        {"state": state(1000.0, 10.0), "len": 0, "dump": None},
        {"state": state(3200.0, 22.5, popovers=[]), "len": len(log), "dump": {"log": log}},
    ]


def test_a_group_records_the_events_the_seek_targets_and_the_attribute_changes():
    (group,) = plog.player_groups(group_run())
    assert group["events"] == ["seeking", "resize", "seeked"]  # a seek keeps `resize` in place
    assert group["resizes"] == [[960, 540]]
    assert group["seekTargets"] == [20.3]
    # The time label and the tool's own mark are left out, the ids of the elements too.
    assert group["attrs"] == ["div.media-popup data-open="]
    assert group["userActive"] == [["div.video-controls", None, 2000]]
    assert group["menu"] == ["QualityAuto (?p)"]
    assert group["expanded"] == ["button.x=false"] and group["active"] == "div.media-container"
    # The playhead at the first input: 22.5 s now, 2.1 s of play since the key at 1100 ms; the
    # previous group's 10.0 s was 0.1 s earlier, so the jump is 10.3 s.
    assert group["ctAtInput"] == pytest.approx(20.4, abs=0.001)
    assert group["jump"] == pytest.approx(10.3, abs=0.001)


def test_a_group_without_a_seek_has_no_resize_event_in_its_events():
    run = group_run()
    run[1]["dump"]["log"][2] = {
        "t": 1102.0,
        "k": "media-ev",
        "o": "video#1",
        "ev": "pause",
        "vw": 1,
        "vh": 1,
    }
    (group,) = plog.player_groups(run)
    assert "resize" not in group["events"] and group["resizes"] == [[960, 540]]


def test_loose_same_ignores_cuechange_and_the_seek_targets():
    a = run("blob:x")
    b = run("blob:x", [{"t": 30.0, "k": "track-ev", "ev": "cuechange", "o": "track#1"}])
    b[1]["dump"]["log"][5]["v"] = 3.0
    first = plog.reduce(plog.log_of(a), loose=True)
    assert plog.first_difference(first, plog.reduce(plog.log_of(b), loose=True)) is None
    assert (
        plog.first_difference(plog.reduce(plog.log_of(a)), plog.reduce(plog.log_of(b))) is not None
    )


def slow_run():
    """A run with the click, a stall with a spinner, a late append and a rendition switch."""

    def video_event(t, ev, ct, rs, w=960, h=540):
        base = {"t": t, "k": "media-ev", "o": "video#1", "ev": ev}
        return {**base, "ct": ct, "rs": rs, "vw": w, "vh": h}

    def spinner(t, v):
        return {
            "t": t,
            "k": "attr",
            "el": "div.media-buffering-indicator",
            "name": "data-visible",
            "old": None,
            "v": v,
        }

    log = [
        {"t": 500.0, "k": "call", "o": "ms#1", "m": "addSourceBuffer", "a": ["video/mp4; c=x"]},
        {"t": 500.0, "k": "call", "o": "ms#1", "m": "addSourceBuffer", "a": ["audio/mp4; c=y"]},
        {"t": 600.0, "k": "call", "o": "sb#1", "m": "appendBuffer", "bytes": 675},
        {"t": 1000.0, "k": "input", "ev": "click"},
        video_event(1010.0, "playing", 0.0, 4),
        video_event(4900.0, "waiting", 3.9, 2),
        spinner(5400.0, ""),
        {"t": 7000.0, "k": "call", "o": "sb#2", "m": "appendBuffer", "bytes": 97934},
        {"t": 7000.0, "k": "call", "o": "sb#1", "m": "remove", "a": [1.0, 2.0]},
        video_event(7001.0, "playing", 3.9, 4),
        spinner(7001.0, None),
        video_event(7100.0, "resize", 3.962, 4, 1280, 720),
        {"t": 7200.0, "k": "call", "o": "ms#1", "m": "endOfStream", "a": []},
    ]
    resources = [{"u": "abc/1.m4s", "s": 1500, "re": 7000}, {"u": "x.js", "s": 1, "re": 2}]
    state = {"t": 1.0, "video": {"ct": 0}, "skin": {}, "fsEl": None}
    return [
        {"state": state, "len": 0, "dump": None},
        {"state": state, "len": len(log), "dump": {"log": log, "resources": resources}},
    ]


def test_moments_are_the_times_since_the_first_click():
    m = plog.moments(slow_run())
    assert m["events"][:3] == [
        ["playing", 10, 0.0, 4, "960x540"],
        ["waiting", 3900, 3.9, 2, "960x540"],
        ["playing", 6001, 3.9, 4, "960x540"],
    ]
    assert m["spinner"] == [["on", 4400], ["off", 6001]]
    assert m["appends"] == {"video": [[675, -400]], "audio": [[97934, 6000]]}
    assert m["removes"] == [["video", 1.0, 2.0, 6000]]
    assert m["resizes"] == [[1280, 720, 3.96]]
    assert m["source"] == [["endOfStream", 6200]]
    assert m["requests"] == [["abc/1.m4s", 500, 6000]]


def test_a_run_without_a_click_has_no_moments():
    empty = [{"state": {}, "len": 0, "dump": {"log": []}}]
    with pytest.raises(ValueError, match="no click"):
        plog.moments(empty)


def test_media_groups_have_the_calls_the_spinner_and_the_size():
    records = slow_run()
    records[0]["state"] = state(1.0, 0.0)
    records[1]["state"] = state(8000.0, 4.5, buffering={"op": "0", "vis": "hidden", "data": ""})
    records[1]["state"]["video"].update({"vw": 1280, "vh": 720})
    (group,) = plog.player_groups(records, media=True)
    assert group["media"] == {
        "video": ["append 675", "remove 1.000 2.000"],
        "audio": ["append 97934"],
        "source": ["endOfStream"],
    }
    assert group["buffering"] == ["", "0", "hidden"] and group["size"] == [1280, 720]
    # Without the option the group is what it was before.
    assert "media" not in plog.player_groups(records)[0]
