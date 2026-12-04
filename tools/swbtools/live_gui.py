"""`swbtools media-gui live:playing:full:SECONDS`: swb's GUI with sound on a live
stream (M16 step 1a, docs/testing.md "Live streams").

The case starts the local live server for a recording (`--live-dir`, the plan options
of `live-serve`), or takes a URL (`--live-url`: the real stream; network), or runs a
real page (`--live-page`: the 1.fm page; network) and clicks at a point of it. The
private PipeWire daemon (`pw-private`, its isolation proof first) gets swb's stream;
`pw-record` records the null sink's monitor for the whole run; the gap finder
(`audio_gaps`) compares the record with the recording's decoded audio. The page of a
local run is `live_audio.page_html` (a click starts it; its marks go to the console
and so to the log: the GUI with sound has no automation server).

The result has the page's analysis (`live_audio.analyze`), the gap finder's report,
the output's log lines (the stream's `ran N ms`, the delay), and the debug lines of the
media pipeline that the levels need.
"""

import itertools
import json
import logging
import math
import os
import re
import shutil
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from swbtools import audio_gaps, live_audio, pw_private
from swbtools.gui_latency import monotonic, start_xvfb, stop
from swbtools.live_stream import LiveServer, Plan, load_stream, steady_rate
from swbtools.media_gui import (
    CLICK,
    WINDOW,
    Case,
    LogReader,
    Options,
    drain,
    parse_log,
    start_swb,
)
from swbtools.media_gui_hero import read_wav, silent_runs
from swbtools.procsample import AT_S, ProcessSampler, snapshot, summarize
from swbtools.xinput import XDisplay

log = logging.getLogger(__name__)

LONG_RUN_MS = 100.0
"""A silent run of a record without a reference counts as a gap from this length."""

TOOLBAR = 40
"""The height of the window's toolbar: a point of the viewport is this many pixels lower."""

LEAN_SAMPLE_MS = 1000
"""The page's sampling interval in a lean run (the console gets one sample per minute)."""

_MARK = re.compile(r"livemark (\{.*\})")
_CACHE = re.compile(r"media cache (\d+) B \(limit (\d+) B, peak (\d+) B, read at (\d+)\)")
_STAMP = re.compile(r"^\[?(\d{4}-\d\d-\d\dT[\d:.]+Z?)")


def cache_series(lines: list[str]) -> list[dict[str, Any]]:
    """The byte source's cache sizes from the log's `media cache N B (...)` lines
    (`crates/net/src/media/job.rs`, a `debug!` line per resource and minute, with
    `--rust-log-extra swb_net::media=debug`): `bytes`, `limit`, `peak`, `read` (the read
    position) and `at` (the line's time stamp, or `None`)."""
    series = []
    for line in lines:
        match = _CACHE.search(line)
        if match is None:
            continue
        stamp = _STAMP.match(line)
        series.append(
            {
                "at": stamp[1] if stamp else None,
                "bytes": int(match[1]),
                "limit": int(match[2]),
                "peak": int(match[3]),
                "read": int(match[4]),
            }
        )
    return series


@dataclass
class LiveSetup:
    """What a live case plays."""

    recording: Path | None = None
    """A recording directory of `live-record`, or a plain audio file (`burst_s`)."""
    burst_s: float = 20.0
    plan: Plan = field(default_factory=Plan)
    url: str | None = None
    """Play this stream instead of the local server (the real stream: network)."""
    page: str | None = None
    """Run this page (a real site: network) instead of the tool's page, and click at
    `click` (viewport pixels)."""
    click: tuple[int, int] | None = None
    lean: bool = False
    """The tool's page keeps no history (`live_audio.page_html(lean=True)`): the memory of
    a long run is then the browser's. The analysis then has one sample per minute and
    only the events that are not `progress`, `suspend` or `timeupdate`."""
    bare: bool = False
    """The tool's page has no listener and no sampler (`live_audio.page_html(bare=True)`):
    no media analysis, the memory of the browser with the least page activity."""


_RUNS = itertools.count(1)


def run_id() -> str:
    """A name for the files of one run: the time, the process id and a count, so that
    parallel tool runs and later runs of the same invocation never share a file."""
    return f"{time.strftime('%H%M%S')}-{os.getpid()}-{next(_RUNS)}"


def parse_marks(lines: list[str]) -> dict[str, Any]:
    """The page's marks (`window.__m` of `live_audio.page_html`) from the console
    lines of the log: `ev` (the events), `s` (the samples), `t0`, `play`."""
    marks: dict[str, Any] = {"ev": [], "s": [], "play": None, "t0": 0}
    for line in lines:
        match = _MARK.search(line)
        if match is None:
            continue
        try:
            mark = json.loads(match[1])
        except ValueError:
            continue
        kind = mark.get("k")
        if kind == "ev":
            marks["ev"].append(mark)
        elif kind == "s":
            marks["s"].append(mark)
        elif kind == "click":
            marks["t0"] = mark["t"]
        elif kind == "play":
            marks["play"] = mark.get("r")
    return marks


def media_log_lines(lines: list[str]) -> list[str]:
    """The lines of swb's log about the media pipeline and the output (not the page's
    marks and not the frame log), without the timestamps' date."""
    return [
        line.rstrip()
        for line in lines
        if "livemark" not in line and ("swb_media" in line or "swb_net::media" in line)
    ]


def run_live(case: Case, options: Options, setup: LiveSetup) -> dict[str, Any]:
    """Runs one live case once on a fresh Xvfb, the private daemon and a fresh swb."""
    if options.audio != "pw-private" or options.daemon_dir is None:
        raise RuntimeError("the live cases need --audio pw-private")
    seconds = case.seconds if case.seconds is not None else 180.0
    stem = f"{case.name.replace(':', '-')}-{run_id()}"
    work = Path(tempfile.mkdtemp(prefix="live-gui-", dir=options.tmp))
    work.chmod(0o700)
    result: dict[str, Any] = {"case": case.name, "audio": options.audio, "seconds": seconds}
    server: LiveServer | None = None
    recording = load_stream(setup.recording, setup.burst_s) if setup.recording else None
    stream_url = setup.url
    if stream_url is None and setup.page is None:
        if recording is None:
            raise RuntimeError("a live case needs --live-dir, --live-url or --live-page")
        server = LiveServer(recording, setup.plan).start()
        stream_url = server.url
    sample_ms = max(live_audio.SAMPLE_MS, int(seconds * 1000 / 700))
    if setup.lean:
        sample_ms = LEAN_SAMPLE_MS
    if setup.page is None:
        page = work / "live.html"
        page.write_text(
            live_audio.page_html(
                stream_url or "",
                sample_ms,
                click=True,
                console=True,
                lean=setup.lean,
                bare=setup.bare,
            ),
            encoding="utf-8",
        )
        page_args = ["--js", f"file://{page}"]
        url = f"file://{page}"
    else:
        page_args = ["--js", setup.page]
        url = setup.page
    xvfb, display_name = start_xvfb()
    gui = None
    reader: LogReader | None = None
    display: XDisplay | None = None
    recorder: tuple[threading.Thread, threading.Event, Path] | None = None
    record_problem: str | None = None
    t_click = 0.0
    try:
        display = XDisplay(display_name)
        gui = start_swb(options, display_name, work, url, page_args)
        reader = LogReader(gui.stderr)
        reader.start()
        threading.Thread(target=drain, args=(gui.stdout,), daemon=True).start()
        window = display.wait_for_window(30.0)
        display.move_resize(window, 0, 0, *WINDOW)
        display.focus(window)
        display.motion(0, 0)
        time.sleep(3.0 if setup.page else 1.0)  # the page loads
        recorder = _start_recorder(options, work, stem)
        time.sleep(0.5)
        result["before_click"] = snapshot(gui.pid)  # the loaded page, no stream yet
        x, y = setup.click if setup.click else CLICK
        t_click = monotonic()
        display.motion(x, y + (TOOLBAR if setup.click else 0))
        display.button(1, True)
        display.button(1, False)
        display.motion(0, 0)
        sampler = ProcessSampler(gui.pid).start()
        try:
            time.sleep(seconds)
        finally:
            sampler.stop()
        result["process"] = summarize(sampler.samples, at_s=AT_S)
        gui_status = gui.poll()
        result["alive"] = int(gui_status is None)
    finally:
        record_problem = _finish_recorder(recorder)
        if display is not None:
            display.close()
        if gui is not None:
            stop(gui)
        stop(xvfb)
        if reader is not None:
            reader.join(5)
        if server is not None:
            server.stop()
    lines = reader.lines if reader is not None else []
    out_dir = options.log_dir or work
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / f"{stem}.log").write_text("".join(lines), encoding="utf-8")
    marks = parse_marks(lines)
    (out_dir / f"{stem}.marks.json").write_text(json.dumps(marks), encoding="utf-8")
    result["marks"] = len(marks["ev"]) + len(marks["s"])
    result.update(live_audio.analyze(marks, seconds))
    log_data = parse_log(lines)
    result["audio_streaming"] = log_data.streaming
    problems = [record_problem] if record_problem else []
    if not log_data.streaming:
        problems.append("the audio output did not stream")
    if recorder is not None and record_problem is None:
        if server is not None:
            result["record"] = _gap_report(recorder[2], server, out_dir, stem, seconds)
        else:  # a stream that is not the recording's: no reference, only the silent runs
            result["record"] = _silent_report(recorder[2])
    result["media_log"] = media_log_lines(lines)[:200]
    result["cache"] = cache_series(lines)
    result["lean"] = setup.lean
    result["bare"] = setup.bare
    if server is not None and server.connections:
        result["server"] = [
            {
                "request": c.request.splitlines()[0] if c.request else "",
                "sent_bytes": c.sent[-1][1] if c.sent else 0,
                "late": c.late[:20],
                "closed_by": c.closed_by,
            }
            for c in server.connections
        ]
    result["t_click"] = round(t_click, 3)
    result["problems"] = problems
    result["log"] = str(out_dir / f"{stem}.log")
    shutil.rmtree(work, ignore_errors=True)
    return result


def _start_recorder(
    options: Options, work: Path, stem: str
) -> tuple[threading.Thread, threading.Event, Path]:
    """Starts `pw-record` of the null sink's monitor in a thread (the private daemon's)."""
    assert options.daemon_dir is not None
    directory = options.record_dir or work
    directory.mkdir(parents=True, exist_ok=True)
    out = directory / f"{stem}.wav"
    event = threading.Event()
    thread = threading.Thread(
        target=pw_private.record, args=(options.daemon_dir, out, 3600.0, event), daemon=True
    )
    thread.start()
    return thread, event, out


def _finish_recorder(recorder: tuple[threading.Thread, threading.Event, Path] | None) -> str | None:
    if recorder is None:
        return None
    thread, event, _ = recorder
    event.set()
    thread.join(15)
    return "the recorder did not finish" if thread.is_alive() else None


def _silent_report(wav: Path) -> dict[str, Any]:
    """The silent runs of a record without a reference (the real stream): the runs of
    digital silence between the first and the last sound."""
    try:
        samples, rate = read_wav(wav)
    except (OSError, ValueError) as error:
        return {"wav": str(wav), "error": str(error)}
    runs = silent_runs(samples, rate, min_ms=2.0)
    # The stream has quiet moments of exact zeros of a few ms; a gap of the output is
    # longer. Without a reference the two cannot be told apart: the long runs are listed.
    long = [(at, length) for at, length in runs if length >= LONG_RUN_MS]
    return {
        "wav": str(wav),
        "seconds": round(len(samples) / rate, 2),
        "silent_runs_2ms": len(runs),
        "silent_runs": len(long),
        "silent_longest_ms": max((length for _, length in runs), default=0.0),
        "silent_ms_total": round(sum(length for _, length in long), 1),
        "silent": [{"at_s": at, "length_ms": length} for at, length in long[:120]],
    }


def _gap_report(
    wav: Path, server: LiveServer, out_dir: Path, stem: str, seconds: float
) -> dict[str, Any]:
    """The gap finder's report of the record against the audio that the server sent:
    the bytes of one pass (with a loop, cut to whole frames, as the server sends
    them), repeated enough times for the run."""
    reference = out_dir / f"{stem}.reference.mp3"
    reference.write_bytes(server.data)
    repeat = 1
    if server.plan.loop:
        rate = steady_rate(server.recording.timeline)
        pass_seconds = len(server.data) / rate if rate > 0 else 0.0
        repeat = math.ceil(seconds / pass_seconds) + 1 if pass_seconds > 0 else 1
    try:
        report = audio_gaps.audio_gaps(wav, reference, repeat)
    except audio_gaps.GapError as error:
        return {"wav": str(wav), "error": str(error)}
    finally:
        reference.unlink(missing_ok=True)
    data = report.as_dict()
    data["wav"] = str(wav)
    (out_dir / f"{stem}.gaps.json").write_text(json.dumps(data, indent=1), encoding="utf-8")
    return data


def live_runner(setup: LiveSetup) -> Any:
    """The `Options.live_runner` for a setup."""

    def run(case: Case, options: Options) -> dict[str, Any]:
        return run_live(case, options, setup)

    return run
