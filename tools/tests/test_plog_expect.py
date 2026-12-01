"""`tools/player/plog.py expect`: what the exit test of M15 step 3c compares."""

import importlib.util
import json
from pathlib import Path

PLOG_PATH = Path(__file__).resolve().parents[1] / "player" / "plog.py"
spec = importlib.util.spec_from_file_location("plog_expect", PLOG_PATH)
plog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plog)


def test_expected_keeps_the_parts_that_the_exit_test_compares():
    log = [
        {"k": "call", "m": "addSourceBuffer", "a": ["video/mp4;codecs=avc1.640020"]},
        {"k": "call", "m": "addSourceBuffer", "a": ["audio/mp4;codecs=mp4a.40.2"]},
        {"k": "call", "o": "sb#1", "m": "appendBuffer", "bytes": 676},
        {"k": "call", "o": "sb#2", "m": "appendBuffer", "bytes": 620},
        {"k": "call", "o": "sb#1", "m": "remove", "a": [12.971288888, 35.925333]},
        {"k": "set", "o": "ms#1", "p": "duration", "v": 35.95354},
        {"k": "ms-ev", "o": "ms#1", "ev": "sourceopen"},
        {"k": "call", "o": "ms#1", "m": "endOfStream", "a": []},
        {
            "k": "media-ev",
            "o": "video#1",
            "ev": "resize",
            "rs": 4,
            "vw": 1280,
            "vh": 720,
            "ct": 3.9449,
        },
        {"k": "media-ev", "o": "video#1", "ev": "timeupdate", "rs": 4, "vw": 1, "vh": 1, "ct": 4},
        {"k": "media-ev", "o": "video#2", "ev": "volumechange", "rs": 0, "vw": 0, "vh": 0, "ct": 0},
    ]
    assert plog.expected(log) == {
        "element": ["resize rs=4 1280x720"],
        "resize": [[1280, 720, 3.94]],
        "video": ["append 676", "remove 12.971 35.925"],
        "audio": ["append 620"],
        "source": ["duration 35.95354", "sourceopen", "endOfStream"],
    }


def test_expect_prints_the_first_run_and_names_the_runs_that_differ(tmp_path, capsys):
    def make(size: int) -> list[dict]:
        log = [
            {"t": 1.0, "k": "call", "m": "addSourceBuffer", "a": ["video/mp4"]},
            {"t": 2.0, "k": "call", "o": "sb#1", "m": "appendBuffer", "bytes": size},
        ]
        state = {"t": 1.0, "video": None, "skin": {}, "fsEl": None}
        return [{"state": state, "len": 2, "dump": {"log": log}}]

    a, b = tmp_path / "a.json", tmp_path / "b.json"
    a.write_text(json.dumps(make(1)))
    b.write_text(json.dumps(make(2)))
    assert plog.main(["plog.py", "expect", str(a), str(b)]) == 0
    captured = capsys.readouterr()
    assert json.loads(captured.out)["video"] == ["append 1"]
    assert "b.json differs from a.json" in captured.err
