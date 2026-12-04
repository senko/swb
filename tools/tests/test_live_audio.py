"""Tests of the live audio measurement: the page, the analysis of its marks and the
console parser of the GUI run (no swb, no network)."""

import json
import shutil
import struct
import subprocess
from pathlib import Path

import pytest

from swbtools import pw_private
from swbtools.live_audio import (
    EVENTS,
    analyze,
    event_lines,
    media_time,
    page_html,
    probe_values,
    read_marks,
    run_headless,
)
from swbtools.live_gui import _silent_report, cache_series, media_log_lines, parse_marks
from swbtools.live_stream import Plan, Recording
from swbtools.media_gui import parse_case
from swbtools.procsample import snapshot


def sample(t: int, ct: float, rs: int = 4, paused: bool = False, end: float | None = None) -> dict:
    return {
        "t": t,
        "ct": ct,
        "rs": rs,
        "ns": 2,
        "p": paused,
        "e": False,
        "d": "NaN",
        "b": [[0, end if end is not None else ct + 30]],
        "sk": [],
    }


def steady(t0: int, ct0: float, seconds: float) -> list[dict]:
    """Samples every 250 ms at the real time."""
    return [sample(t0 + i * 250, ct0 + i * 0.25) for i in range(int(seconds * 4))]


def test_a_steady_run_has_no_stall() -> None:
    samples = steady(300, 0.01, 20)
    out = media_time(samples, 0)
    assert out["stall_count"] == 0
    assert out["ct_rate"] == 1.0
    assert out["max_lag_s"] < 0.01
    assert out["buffered_ahead_s"]["min"] == 30


def test_a_stall_is_a_run_where_the_media_time_stands_still() -> None:
    samples = steady(300, 0.01, 4)  # to 4.3 s of wall time
    stand = samples[-1]["ct"]
    for _ in range(6):  # 1.5 s still
        samples.append(sample(samples[-1]["t"] + 250, stand, rs=2))
    last = samples[-1]
    samples += [sample(last["t"] + 250 * i, stand + 0.25 * i) for i in range(1, 9)]
    out = media_time(samples, 0)
    assert out["stall_count"] == 1
    start, length = out["stalls"][0]
    assert 4000 <= start <= 4300
    assert 1500 <= length <= 1800
    assert out["ready_states"] == [2, 4]
    assert out["ct_rate"] < 0.9


def test_paused_samples_and_the_time_before_playing_do_not_count() -> None:
    samples = [sample(i * 250, 0.0, rs=1) for i in range(8)] + steady(2000, 0.5, 3)
    samples += [sample(2000 + 3000 + i * 250, 3.5, paused=True) for i in range(8)]
    out = media_time(samples, 0)
    assert out["stall_count"] == 0
    assert out["first_playing_sample_ms"] == 2000
    assert media_time(samples[:3], 0) == {"playing_samples": 0}


def test_analyze_counts_the_events_and_the_waiting_times() -> None:
    events = [
        {"t": 10, "e2": "loadstart", "ct": 0},
        {"t": 500, "e2": "playing", "ct": 0},
        {"t": 2500, "e2": "waiting", "ct": 2.0},
        {"t": 3500, "e2": "playing", "ct": 2.0},
        {"t": 5500, "e2": "waiting", "ct": 4.0},
    ]
    out = analyze({"ev": events, "s": steady(0, 0.1, 3), "t0": 10, "play": "resolved"}, 60)
    assert out["event_counts"] == {"loadstart": 1, "playing": 2, "waiting": 2}
    assert out["first_event_ms"]["playing"] == 490
    assert out["waiting_at_ms"] == [2490, 5490]
    assert out["play_promise"] == "resolved"


def test_the_page_names_the_stream_and_listens_to_every_event() -> None:
    html = page_html("http://127.0.0.1:1234/stream", 500, click=True, console=True)
    assert "http://127.0.0.1:1234/stream" in html
    assert "new Audio(" in html and ".play()" in html and "a.volume=0.8" in html
    assert "addEventListener('click',start" in html
    assert "setInterval" in html and "500);" in html
    for name in ("waiting", "stalled", "playing", "ended", "error", "progress"):
        assert name in EVENTS and name in html
    assert "console.warn('livemark '" in html
    assert "start();" in page_html("x", click=False)  # no click: starts at the load


def test_read_marks_takes_the_eval_answer() -> None:
    assert read_marks(json.dumps({"s": [1]})) == {"s": [1]}
    assert read_marks({"s": [2]}) == {"s": [2]}
    assert read_marks(None) == {}


def test_run_headless_runs_the_binary_with_a_click_and_a_wait_and_reads_the_marks(
    tmp_path: Path,
) -> None:
    """A fake binary stands in for swb: the command line has the click step and the wait,
    and the answer's marks are analyzed."""
    marks = {"ev": [], "s": steady(0, 0.0, 3), "t0": 0, "play": "resolved"}
    answer = json.dumps({"value": json.dumps(marks)})
    binary = tmp_path / "swb"
    binary.write_text(f"#!/bin/sh\necho \"$@\" > {tmp_path}/args\necho '{answer}'\n")
    binary.chmod(0o755)
    body = tmp_path / "rec"
    body.mkdir()
    (body / "body.bin").write_bytes(bytes(10_000))
    recording = Recording(body, "u", "", "HTTP/1.0 200 OK", [], [(0.0, 5_000), (1.0, 10_000)])
    result = run_headless(binary, recording, Plan(), 2.0, tmp_path / "out", "t")
    assert result["exit"] == 0
    assert result["play_promise"] == "resolved"
    assert result["ct_rate"] == 1.0
    args = (tmp_path / "args").read_text()
    assert "--headless" in args and "--js" in args
    assert '[{"click": "#b"}, {"wait": 2000}]' in args
    assert "JSON.stringify(window.__m)" in args
    assert (tmp_path / "out" / "t.html").read_text().count("new Audio(") == 1
    assert json.loads((tmp_path / "out" / "t.marks.json").read_text())["play"] == "resolved"


def test_the_live_case_and_the_daemon_cycle_are_accepted() -> None:
    case = parse_case("live:playing:full:60")
    assert (case.file, case.state, case.seconds) == ("live", "playing", 60.0)
    for bad in ("live:paused:full", "live:playing:box"):
        with pytest.raises(ValueError):
            parse_case(bad)
    config = pw_private.config_text(4096)
    assert "default.clock.quantum = 4096" in config and "default.clock.max-quantum = 4096" in config
    assert "default.clock.quantum = 512" in pw_private.config_text()


def test_a_record_without_a_reference_lists_the_long_silent_runs(tmp_path: Path) -> None:
    import numpy as np

    rate = 48000
    sound = np.full((rate, 2), 0.2, dtype=np.float32)
    quiet = np.zeros((rate // 2, 2), dtype=np.float32)
    short = np.zeros((rate // 100, 2), dtype=np.float32)  # 10 ms: the stream's own
    samples = np.concatenate([sound, quiet, sound, short, sound])
    data = samples.astype("<f4").tobytes()
    fmt = struct.pack("<HHIIHH", 3, 2, rate, rate * 8, 8, 32)
    chunks = (
        b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data))
    )
    wav = tmp_path / "a.wav"
    wav.write_bytes(b"RIFF" + struct.pack("<I", len(chunks) + len(data)) + chunks + data)
    report = _silent_report(wav)
    assert report["silent_runs_2ms"] == 2
    assert report["silent_runs"] == 1
    assert report["silent_ms_total"] == 500.0
    assert report["silent"][0]["at_s"] == 1.0


def test_the_console_marks_of_a_gui_run_are_parsed_from_the_log() -> None:
    lines = [
        '[2026-12-03T07:41:18Z WARN  console] livemark {"t":5,"k":"click"}\n',
        '[2026-12-03T07:41:18Z WARN  console] livemark {"ct":0,"e2":"loadstart","t":6,"k":"ev"}\n',
        '[2026-12-03T07:41:19Z WARN  console] livemark {"ct":0.5,"rs":4,"t":300,"k":"s"}\n',
        '[2026-12-03T07:41:19Z WARN  console] livemark {"r":"resolved","t":9,"k":"play"}\n',
        "[2026-12-03T07:41:19Z WARN  console] livemark {not json\n",
        "[2026-12-03T07:41:19Z DEBUG swb_media::output] ran 2008 ms\n",
        "[2026-12-03T07:41:19Z DEBUG swb_net::media] media read waited 1200 ms\n",
    ]
    marks = parse_marks(lines)
    assert marks["t0"] == 5 and marks["play"] == "resolved"
    assert [e["e2"] for e in marks["ev"]] == ["loadstart"]
    assert [s["t"] for s in marks["s"]] == [300]
    kept = media_log_lines(lines)
    assert len(kept) == 2 and all("livemark" not in line for line in kept)


def probe_output(value: dict) -> str:
    """The shape of `swbtools probe --json` for one case with one `js` row."""
    row = {"kind": "js", "label": "liveRun(30000)", "value": value}
    other = {"name": "css", "results": [{"kind": "boxes", "label": "p", "boxes": []}]}
    return json.dumps({"cases": [{"name": "burst", "results": [row]}, other]})


def test_the_probe_output_gives_the_marks_of_each_live_case() -> None:
    events = [
        {**sample(40, 0.0, rs=1), "e2": "loadedmetadata", "d": "Infinity", "sk": [[0, None]]},
        {**sample(90, 0.0, rs=3, end=0.5), "e2": "playing", "tag": "first", "er": None},
        {**sample(95, 0.01), "e2": "progress"},
    ]
    marks = {"ev": events, "s": steady(100, 0.0, 5), "play": "resolved", "t0": 10}
    values = probe_values(probe_output({"m": marks, "log": [{"sent": 5}], "end": 5100}))
    assert list(values) == ["burst"]  # the case without a `js` value is left out
    assert values["burst"]["log"] == [{"sent": 5}]
    out = analyze(values["burst"]["m"], 5)  # the same analysis as swb's runs
    assert out["first_event_ms"] == {"loadedmetadata": 30, "playing": 80, "progress": 85}
    assert out["ct_rate"] == 1.0
    lines = event_lines(values["burst"]["m"])
    assert len(lines) == 2  # the `progress` event is skipped
    assert lines[0].startswith("     30 ms ") and "duration=Infinity" in lines[0]
    assert "seekable=[0.00-None]" in lines[0] and "rs=1" in lines[0]
    assert probe_values(json.dumps({"cases": []})) == {}


def test_live_analyze_prints_the_analysis_and_the_events(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    from swbtools.cli import build_parser

    events = [{**sample(40, 0.0, rs=1), "e2": "loadedmetadata", "d": "Infinity"}]
    marks = {"ev": events, "s": steady(100, 0.0, 5), "play": "resolved", "t0": 10}
    path = tmp_path / "probe.json"
    path.write_text(probe_output({"m": marks, "log": [], "end": 5100}), encoding="utf-8")
    args = build_parser().parse_args(["live-analyze", str(path), "--events"])
    assert args.func(args) == 0
    out = capsys.readouterr().out
    assert out.startswith("== burst") and '"ct_rate": 1.0' in out and "loadedmetadata" in out
    args = build_parser().parse_args(["live-analyze", str(path), "--case", "nope"])
    assert args.func(args) == 2
    args = build_parser().parse_args(["live-analyze", str(tmp_path / "missing.json")])
    assert args.func(args) == 2


def run_page_in_node(html: str, ticks: int, tick_ms: int) -> dict:
    """Runs the script of the page in node with a fake `Audio` (fires `timeupdate` and
    `progress` at each tick, `playing` once), a fake clock and a fake console; the answer
    is `{m: window.__m, console: the livemark lines}`."""
    script = html.split("<script>", 1)[1].split("</script>", 1)[0]
    driver = (
        "const vm=require('vm');let clock=0;const timers=[];const lines=[];const L={};\n"
        "class A{constructor(u){this.currentTime=0;this.readyState=4;this.networkState=2;"
        "this.paused=false;this.ended=false;this.duration=NaN;"
        "this.buffered={length:1,start:()=>0,end:()=>this.currentTime+30};"
        "this.seekable={length:0};this.L={};globalThis.__a=this}\n"
        "addEventListener(e,f){(this.L[e]=this.L[e]||[]).push(f)}\n"
        "fire(e){(this.L[e]||[]).forEach(f=>f())}\n"
        "play(){return Promise.resolve()}}\n"
        "const sandbox={Audio:A,console:{warn:s=>lines.push(s)},"
        "Date:{now:()=>clock},setInterval:(f,ms)=>timers.push([f,ms]),"
        "document:{addEventListener:()=>{}}};sandbox.window=sandbox;\n"
        "vm.createContext(sandbox);\n"
        f"vm.runInContext({json.dumps(script)},sandbox);\n"
        "const a=globalThis.__a;a.fire('playing');\n"
        f"for(let i=0;i<{ticks};i++){{clock+={tick_ms};a.currentTime+={tick_ms}/1000;"
        "a.fire('timeupdate');a.fire('progress');timers.forEach(([f])=>f())}\n"
        "setTimeout(()=>console.log(JSON.stringify({m:sandbox.__m,console:lines})),0)\n"
    )
    done = subprocess.run(["node", "-e", driver], capture_output=True, text=True, check=True)
    return json.loads(done.stdout)


@pytest.mark.skipif(shutil.which("node") is None, reason="needs node")
def test_the_lean_page_keeps_no_history() -> None:
    """Ten minutes of 1 s samples, `timeupdate` and `progress` at each: the lean page keeps
    the last sample, only the `playing` event, the counts of all, and writes one sample per
    minute and no quiet event; the page of the other runs keeps everything."""
    html = page_html("http://x/s", 1000, click=False, console=True, lean=True)
    lean = run_page_in_node(html, 600, 1000)
    assert lean["m"]["s"] == []
    assert lean["m"]["last"]["ct"] == 600.0
    assert [e["e2"] for e in lean["m"]["ev"]] == ["playing"]
    assert lean["m"]["n"]["timeupdate"] == 600 and lean["m"]["n"]["progress"] == 600
    kinds = [json.loads(line.removeprefix("livemark "))["k"] for line in lean["console"]]
    assert kinds.count("s") == 10  # at 1 s, 61 s, ..., 541 s
    assert "timeupdate" not in "".join(lean["console"])
    assert "progress" not in "".join(lean["console"])
    assert kinds.count("ev") == 1
    full = run_page_in_node(page_html("http://x/s", 1000, console=True), 600, 1000)
    assert len(full["m"]["s"]) == 600 and len(full["m"]["ev"]) == 1201


@pytest.mark.skipif(shutil.which("node") is None, reason="needs node")
def test_the_bare_page_has_no_listener_and_no_sampler() -> None:
    html = page_html("http://x/s", 1000, click=False, console=True, bare=True)
    bare = run_page_in_node(html, 120, 1000)
    assert bare["m"]["ev"] == [] and bare["m"]["s"] == [] and bare["m"]["n"] == {}
    kinds = [json.loads(line.removeprefix("livemark "))["k"] for line in bare["console"]]
    assert kinds == ["click", "play"]
    assert bare["m"]["play"] == "resolved"


def test_the_lean_option_reaches_the_live_setup() -> None:
    from swbtools.cli import build_parser
    from swbtools.live_gui import LiveSetup

    args = build_parser().parse_args(["media-gui", "live:playing:full:60", "--lean"])
    assert args.lean is True
    assert build_parser().parse_args(["media-gui", "live:playing:full:60"]).lean is False
    args = build_parser().parse_args(["media-gui", "live:playing:full:60", "--bare"])
    assert args.bare is True and args.lean is False
    assert LiveSetup().lean is False and LiveSetup().bare is False
    assert "const BARE=true" in page_html("x", bare=True)
    assert "const LEAN=false" in page_html("x")
    assert "const LEAN=true" in page_html("x", lean=True)


def test_the_cache_lines_of_the_log_give_the_series() -> None:
    lines = [
        "[2026-12-04T10:00:03Z DEBUG swb_net::media::job] media cache 131072 B "
        "(limit 4294967296 B, peak 196608 B, read at 40000) http://127.0.0.1:1/s\n",
        "[2026-12-04T10:01:03Z DEBUG swb_net::media::job] media cache 2162688 B "
        "(limit 4294967296 B, peak 2228224 B, read at 1900000) http://127.0.0.1:1/s\n",
        "[2026-12-04T10:01:03Z DEBUG swb_net::media] media read waited 1200 ms\n",
    ]
    series = cache_series(lines)
    assert [s["bytes"] for s in series] == [131072, 2162688]
    assert series[1]["read"] == 1900000 and series[0]["at"] == "2026-12-04T10:00:03Z"


def test_snapshot_reads_the_memory_of_a_process_and_survives_a_gone_one() -> None:
    import os

    now = snapshot(os.getpid())
    assert now["rss_mib"] and now["rss_mib"] > 1
    assert now["pss_mib"] is None or now["pss_mib"] > 1
    assert snapshot(2**22 + 12345) == {"rss_mib": 0.0, "pss_mib": None}
