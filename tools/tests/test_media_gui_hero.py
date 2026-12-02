"""Tests of the hero cases of `swbtools media-gui` (M15 step 7a): the marks of the page, the
numbers from them and from the frame log, the recording check and the budgets. No GUI runs
here."""

import ast
import io
import json
import math
import struct
import threading
from pathlib import Path

import numpy as np
import pytest

from swbtools import media_gui as mg
from swbtools import media_gui_hero as mh
from swbtools.gui_latency import monotonic
from swbtools.media_gui import Case, FrameLine, Log, MediaLine, SyncLine

MARK = "[2026-12-02T12:06:15Z WARN  console] swbmark {name} {epoch} {perf} {data}"


def mark_line(name: str, epoch_ms: int, perf: float = 0.0, **data: object) -> str:
    return MARK.format(name=name, epoch=epoch_ms, perf=perf, data=json.dumps(data))


class FakeReader:
    """Stands in for a `LogReader`: the lines and their arrival times."""

    def __init__(self, lines: list[tuple[str, float]]) -> None:
        self.lines = [line for line, _ in lines]
        self.times = [t for _, t in lines]


def marks_of(lines: list[tuple[str, float]]) -> mh.MarkLog:
    marks = mh.MarkLog(FakeReader(lines))  # type: ignore[arg-type]
    marks.calibrate()
    return marks


def test_a_mark_line_is_parsed() -> None:
    line = mark_line("seeked", 1796213175409, 410.7, t=12.5, rs=4, w=1280, h=720, p=False)
    mark = mh.parse_mark(line, 7.0)
    assert mark is not None
    assert (mark.name, mark.epoch_ms, mark.perf_ms, mark.arrived) == (
        "seeked",
        1796213175409,
        410.7,
        7.0,
    )
    assert mark.data["w"] == 1280
    assert mh.parse_mark("[x WARN  console] something else", 1.0) is None


def test_a_mark_needs_the_console_prefix_and_a_bad_one_is_an_error() -> None:
    # The page's own output or another log target is no mark, even with the same words.
    assert mh.parse_mark("swbmark seeked 1 2.0 {}", 1.0) is None
    assert (
        mh.parse_mark("[2026-12-02T12:06:15Z WARN  swb::gui] swbmark seeked 1 2.0 {}", 1.0) is None
    )
    assert mh.parse_mark("page printed: swbmark seeked 1 2.0 {}", 1.0) is None
    # A console line that starts a mark and is malformed raises.
    prefix = "[2026-12-02T12:06:15Z WARN  console] "
    for bad in ("swbmark seeked 1 2.0 {bad", "swbmark seeked 1 2.0 [1]", "swbmark seeked x"):
        with pytest.raises(ValueError, match="mark"):
            mh.parse_mark(prefix + bad, 1.0)


def test_malformed_mark_lines_are_counted_not_dropped() -> None:
    lines = [
        (mark_line("canplay", 1_000), 1.0),
        ("[2026-12-02T12:06:15Z WARN  console] swbmark seeked 2 3.0 {broken", 2.0),
        ("[2026-12-02T12:06:15Z WARN  console] swbmark playing", 3.0),
        ("swbmark playing 1 1.0 {}", 4.0),  # no prefix: not a mark line at all
    ]
    marks = marks_of(lines)
    assert [m.name for m in marks.marks] == ["canplay"]
    assert marks.malformed == 2


def test_a_rect_line_is_parsed() -> None:
    assert mh.parse_rect("[x WARN  console] swbrect play 71.7 671.7 35.6 35.6") == (
        "play",
        [71.7, 671.7, 35.6, 35.6],
    )
    assert mh.parse_rect("[x WARN  console] swbrect q360 none") == ("q360", None)
    assert mh.parse_rect("swbrect play 1 2 3") is None
    assert mh.parse_rect("nothing") is None


def test_the_offset_maps_the_page_clock_to_the_log_clock() -> None:
    # The page's Date.now() 1000.000 s arrives at 500.010; 1002.000 at 502.012.
    marks = marks_of(
        [
            (mark_line("canplay", 1_000_000), 500.010),
            (mark_line("click", 1_001_000), 501.011),
            (mark_line("seeked", 1_002_000), 502.012),
        ]
    )
    assert marks.offset == pytest.approx(-499.989)
    assert marks.at(marks.named("seeked")[0]) == pytest.approx(502.011)
    assert marks.first_after("click", 501.0) is not None
    assert marks.first_after("click", 501.5) is None
    assert marks.first_after("seeked", 502.0, key="at").name == "seeked"


def test_a_rectangle_must_be_stable_and_newer_than_the_action() -> None:
    now = monotonic()
    lines = [
        ("[x WARN  console] swbrect quality 10 20 30 40", now - 5.0),
        ("[x WARN  console] swbrect q360 1 2 3 4", now - 0.1),
        ("[x WARN  console] swbstate popovers 1", now - 0.1),
    ]
    marks = mh.MarkLog(FakeReader(lines))  # type: ignore[arg-type]
    assert marks.wait_rect("quality") == [10.0, 20.0, 30.0, 40.0]
    # Written before the action: not the control that the action opened.
    with pytest.raises(RuntimeError, match="did not appear"):
        marks.wait_rect("quality", after=now - 1.0, timeout_s=0.1)
    # Written 0.1 s ago: not yet stable for 0.35 s.
    with pytest.raises(RuntimeError, match="did not appear"):
        marks.wait_rect("q360", timeout_s=0.1)
    assert marks.wait_rect("q360", stable_s=0.05) == [1.0, 2.0, 3.0, 4.0]
    marks.wait_popovers(1)
    with pytest.raises(RuntimeError, match="1 popovers open"):
        marks.wait_popovers(0, timeout_s=0.1)


def test_the_tool_polls_the_page_while_it_waits_for_a_control() -> None:
    now = monotonic()
    lines = [("[x WARN  console] swbrect play 1 2 3 4", now - 5.0)]
    marks = mh.MarkLog(FakeReader(lines))  # type: ignore[arg-type]
    calls: list[str] = []
    # Without `poke` (the page's own timer polls) a wait calls nothing.
    assert marks.wait_rect("play") == [1.0, 2.0, 3.0, 4.0]
    marks.poke = lambda: calls.append("poll")
    marks.stop_poll = lambda: calls.append("stop")
    marks.tool_polls()
    assert marks.wait_rect("play") == [1.0, 2.0, 3.0, 4.0]
    assert calls == ["stop", "poll"]
    # At most one poll in `POKE_EVERY_S`; a failing poll is a warning, the wait goes on.
    marks.wait_rect("play")
    assert calls == ["stop", "poll"]

    def broken() -> None:
        raise OSError("gone")

    marks.poked = 0.0
    marks.poke = broken
    assert marks.wait_rect("play") == [1.0, 2.0, 3.0, 4.0]


def test_the_diagnosis_options_reach_swb(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    script = tmp_path / "marks.js"
    args = mh.hero_page_args(Case("hero", "session", "full"), script)
    assert args[args.index("--init-script") + 1] == str(script)
    binary = tmp_path / "swb"
    binary.write_text('#!/bin/sh\necho "LOG:$RUST_LOG"\n', encoding="utf-8")
    binary.chmod(0o755)
    monkeypatch.setattr(mg, "have_systemd_scope", lambda: False)
    work = tmp_path / "work"
    work.mkdir()
    for extra, expected in (
        (None, mg.RUST_LOG),
        ("task-time=debug", mg.RUST_LOG + ",task-time=debug"),
    ):
        options = mg.Options(binary=binary, audio="none", tmp=tmp_path, rust_log_extra=extra)
        out, _ = mg.start_swb(options, ":99", work, mh.HERO_URL, args).communicate(timeout=30)
        assert out.strip() == f"LOG:{expected}"
        work = tmp_path / ("work" + str(extra))
        work.mkdir()


def sync(at: float, video: float, media: float | None = None, audio: bool = True) -> SyncLine:
    return SyncLine(at, video, video + 0.01 if media is None else media, audio)


def test_the_first_frame_is_the_first_sync_line_after_the_click() -> None:
    marks = marks_of(
        [
            (mark_line("canplay", 100_000, 410.7), 50.0),
            (mark_line("click", 103_000), 53.0),
            (mark_line("playing", 103_035), 53.035),
        ]
    )
    log = Log(sync=[sync(52.9, 0.0), sync(53.040, 0.0), sync(53.082, 0.04)])
    got = mh.start_numbers(marks, log, 52.99)
    assert got["canplay_ms"] == 410.7
    assert got["click_to_playing_ms"] == pytest.approx(35.0, abs=0.5)
    assert got["first_frame_ms"] == pytest.approx(40.0, abs=0.5)


def test_a_seek_while_playing_ends_at_the_first_sync_line_after_seeked() -> None:
    marks = marks_of(
        [
            (mark_line("click", 200_000), 60.0),
            (mark_line("seeking", 200_005), 60.005),
            (mark_line("seeked", 200_100), 60.1),
        ]
    )
    log = Log(sync=[sync(60.05, 5.0), sync(60.16, 10.8)])
    got = mh.click_numbers(marks, log, 59.95, playing=True)
    assert got["click_to_seeked_ms"] == pytest.approx(100.0, abs=0.5)
    assert got["click_to_frame_ms"] == pytest.approx(160.0, abs=0.5)
    assert got["press_to_click_ms"] == pytest.approx(50.0, abs=0.5)


def test_a_seek_while_paused_ends_at_the_first_frame_with_pixels() -> None:
    marks = marks_of([(mark_line("click", 300_000), 70.0), (mark_line("seeked", 300_050), 70.05)])
    frames = [
        FrameLine(70.02, 0, 0, 0, 100),
        FrameLine(70.06, 0, 0, 0, 0),
        FrameLine(70.09, 0, 0, 0, 900),
    ]
    got = mh.click_numbers(marks, Log(frames=frames), 69.9, playing=False)
    assert got["click_to_frame_ms"] == pytest.approx(90.0, abs=0.5)
    assert mh.click_numbers(marks, Log(), 80.0, playing=False) == {}


def snap(t: float, cpu: float, rss_kib: int, peak_kib: int | None = None, **threads: float) -> dict:
    return {
        "t": t,
        "cpu": cpu,
        "rss_kib": rss_kib,
        "peak_kib": peak_kib or rss_kib,
        "switches": int(t * 100),
        "threads": 20,
        "by_thread": {"swb": cpu, **threads},
    }


def test_a_phase_has_the_cpu_the_memory_and_the_counters() -> None:
    log = Log(
        frames=[
            FrameLine(10.5, 0, 0, 0, 5),
            FrameLine(11.0, 0, 0, 0, 5),
            FrameLine(40.0, 0, 0, 0, 5),
        ],
        media=[
            MediaLine(9.5, 100, 10, 0, 12, 10),
            MediaLine(20.0, 400, 250, 1, 255, 250),
            MediaLine(30.0, 700, 490, 3, 495, 490),
        ],
    )
    a, b = snap(10.0, 5.0, 400 * 1024, swb=5.0), snap(30.0, 25.0, 500 * 1024, 600 * 1024, swb=20.0)
    got = mh.phase_numbers(a, b, log)
    assert got["window_s"] == 20.0
    assert got["cpu_pct"] == 100.0
    assert got["rss_settled_mib"] == 500.0
    assert got["rss_peak_mib"] == 600.0
    assert got["dropped"] == 3
    assert got["shown"] == 480
    assert got["presented_per_s"] == 0.1
    assert got["fps_ratio"] == pytest.approx(480 / 20.5 / mh.FPS, abs=0.01)


def test_the_baseline_is_the_page_before_play() -> None:
    phases = {
        "loaded": {"rss_settled_mib": 450.0, "rss_peak_mib": 460.0, "cpu_pct": 2.5},
        "playing": {"rss_settled_mib": 600.0, "rss_peak_mib": 700.0, "cpu_pct": 90.0},
        "paused": {"rss_settled_mib": 590.0, "rss_peak_mib": 700.0, "cpu_pct": 2.9},
    }
    mh.add_baseline(phases)
    assert phases["playing"]["rss_above_idle_mib"] == 150.0
    assert phases["playing"]["rss_peak_above_idle_mib"] == 250.0
    assert phases["playing"]["cpu_above_page_pct"] == 87.5
    assert phases["paused"]["cpu_above_page_pct"] == pytest.approx(0.4)
    assert "cpu_above_page_pct" not in phases["loaded"]
    mh.add_baseline({"playing": {"rss_settled_mib": 1.0}})  # no loaded phase: unchanged


def test_windows_of_sync_lines_are_merged() -> None:
    lines = [
        sync(1.0, 1.0, 1.020),
        sync(1.1, 1.1, 1.130),
        sync(5.0, 8.0, 8.010),
        sync(5.1, 8.1, 8.150, audio=False),
    ]
    got = mh.window_stats(lines, [(0.9, 1.5), (4.9, 5.5), (20.0, 21.0)], 41.7)
    assert got is not None
    assert got["windows"] == 2
    assert got["n"] == 4
    assert got["max_ms"] == pytest.approx(50.0)
    assert got["min_ms"] == pytest.approx(10.0)
    assert got["over_period"] == 1
    assert got["audio_share"] == 0.75
    assert got["jumps"] == 0
    assert mh.window_stats(lines, [(20.0, 21.0)], 41.7) is None
    assert mh.merge_stats([None, None]) is None


def test_the_timeline_knows_its_actions() -> None:
    timeline = mh.Timeline(actions=[("play", 1.0), ("seek0", 5.0), ("seek0", 9.0)])
    assert timeline.when("play") == 1.0
    assert timeline.when("seek0", 1) == 9.0
    assert timeline.when("seek0", 2) is None
    assert timeline.when("none") is None


def test_the_sync_numbers_have_a_window_for_each_action() -> None:
    marks = marks_of([(mark_line("canplay", 1_000), 1.0)])
    timeline = mh.Timeline(
        actions=[
            ("play", 10.0),
            ("ended", 50.0),
            ("replay", 51.0),
            ("seek0", 55.0),
            ("seek1", 58.0),
            ("q360", 62.0),
            ("q360:settings", 61.0),
        ]
    )
    lines = [sync(11.5, 1.5, 1.52)] + [
        sync(52 + i * 0.1, 1.0 + i * 0.1, 1.03 + i * 0.1) for i in range(5)
    ]
    lines += [sync(56.0, 20.0, 20.03), sync(59.0, 5.0, 5.04), sync(63.0, 2.0, 2.05)]
    got = mh.sync_numbers(marks, timeline, Log(sync=lines))
    assert got["sync_period_ms"] == pytest.approx(41.67)
    assert got["sync_long"]["n"] == 1
    assert got["sync_replay"]["n"] == 5
    assert got["sync_seeks"]["n"] == 2
    assert got["sync_seeks"]["windows"] == 2
    assert got["sync_switches"]["max_ms"] == pytest.approx(50.0)
    assert set(got["seek_windows"]) == {"seek0", "seek1"}
    assert set(got["switch_windows"]) == {"q360"}


def test_a_stall_gives_the_playhead_and_the_order_of_resize_and_playing() -> None:
    marks = marks_of(
        [
            (mark_line("click", 100_000), 10.0),
            (mark_line("playing", 100_030, t=0.03), 10.03),
            (mark_line("waiting", 103_885, t=3.885), 13.885),
            (mark_line("playing", 110_000, t=3.968), 20.0),
            (mark_line("resize", 109_998, t=3.968, w=1280, h=720), 19.998),
        ]
    )
    got = mh.stall_numbers(marks, 9.99)
    assert got["waiting_t"] == 3.885
    assert got["playing_t"] == 3.968
    assert got["stall_s"] == pytest.approx(6.115, abs=0.01)
    assert got["resize_minus_playing_ms"] == pytest.approx(-2.0, abs=0.5)
    assert got["resize_size"] == "1280x720"
    assert mh.stall_numbers(marks, 30.0) == {}


def test_the_quality_choices_give_the_size_after_each() -> None:
    marks = marks_of(
        [
            (mark_line("click", 100_000), 10.0),
            (mark_line("resize", 106_300, w=640, h=360), 16.3),
            (mark_line("click", 120_000), 30.0),
            (mark_line("resize", 125_000, w=3840, h=2160), 35.0),
            (mark_line("resize", 135_000, w=1280, h=720), 45.0),
        ]
    )
    timeline = mh.Timeline(actions=[("q360", 9.99), ("q2160", 29.99)])
    got = mh.quality_numbers(marks, timeline)
    assert got["q360_size"] == "640x360"
    assert got["q360_resize_s"] == pytest.approx(6.3, abs=0.01)
    assert got["q2160_size"] == "3840x2160"
    assert "qauto_size" not in got
    assert got["waiting_marks"] == 0
    assert got["resize_marks"] == ["640x360", "3840x2160", "1280x720"]


def test_the_places_where_frames_dropped_are_listed() -> None:
    media = [
        MediaLine(100.0, 1, 10, 0, 0, 0),
        MediaLine(100.5, 2, 22, 0, 0, 0),
        MediaLine(101.0, 3, 34, 4, 0, 0),
        MediaLine(101.5, 4, 46, 4, 0, 0),
        MediaLine(102.0, 5, 58, 5, 0, 0),
    ]
    assert mh.drop_events(media, 99.0) == [[2.0, 4, 34], [3.0, 1, 58]]


def write_wav(path: Path, samples: np.ndarray, rate: int = 48000, size: int | None = None) -> None:
    data = samples.astype("<f4").tobytes()
    fmt = struct.pack("<HHIIHH", 3, samples.shape[1], rate, rate * 8, 8, 32)
    header = b"WAVEfmt " + struct.pack("<I", 16) + fmt + b"data"
    header += struct.pack("<I", len(data) if size is None else size)
    path.write_bytes(b"RIFF" + struct.pack("<I", 4 + len(header) - 4 + len(data)) + header + data)


def tone(seconds: float, rate: int = 48000) -> np.ndarray:
    t = np.arange(int(seconds * rate)) / rate
    wave = (0.3 * np.sin(2 * np.pi * 440 * t)).astype("f4")
    return np.stack([wave, wave], axis=1)


def test_a_gap_in_the_recording_is_a_run_of_digital_silence(tmp_path: Path) -> None:
    rate = 48000
    silence = np.zeros((int(0.5 * rate), 2), dtype="f4")
    short = np.zeros((int(0.002 * rate), 2), dtype="f4")  # 2 ms: below the limit
    gap = np.zeros((int(0.020 * rate), 2), dtype="f4")
    samples = np.concatenate([silence, tone(1.0), short, tone(1.0), gap, tone(0.5), silence])
    path = tmp_path / "a.wav"
    write_wav(path, samples)
    got, got_rate = mh.read_wav(path)
    assert got_rate == rate
    assert got.shape == samples.shape
    assert mh.first_sound_s(got, rate) == pytest.approx(0.5, abs=0.001)
    runs = mh.silent_runs(got, rate)
    # The 20 ms gap only: the lead-in, the tail and the 2 ms run are not gaps (the tone
    # crosses zero, but not for 5 ms).
    assert len(runs) == 1
    assert runs[0][0] == pytest.approx(2.5 + 0.002, abs=0.01)
    assert runs[0][1] == pytest.approx(20.0, abs=0.1)


def test_an_unfinished_wav_file_counts_to_its_end(tmp_path: Path) -> None:
    path = tmp_path / "u.wav"
    write_wav(path, tone(0.1), size=0xFFFFFFFF)
    samples, _ = mh.read_wav(path)
    assert samples.shape == (4800, 2)
    path.write_bytes(b"not a wav file at all")
    with pytest.raises(ValueError):
        mh.read_wav(path)
    assert mh.silent_runs(np.zeros((0, 2), dtype="f4"), 48000) == []
    assert mh.silent_runs(np.zeros((100, 2), dtype="f4"), 48000) == []
    assert mh.first_sound_s(np.zeros((100, 2), dtype="f4"), 48000) is None


def test_gaps_are_attributed_to_the_action_near_them() -> None:
    runs = [(10.0, 20.0), (30.0, 8.0), (50.0, 6.0)]
    events = [("q360", 110.1), ("seek1", 140.0)]
    got = mh.gaps_near(runs, 100.0, events, 0.5)
    assert got == [{"event": "q360", "start_s": -0.1, "length_ms": 20.0}]


def test_the_hero_cases_are_parsed() -> None:
    files = mg.media_files()
    case = mg.parse_case("hero:session:full:5", files)
    assert (case.file, case.state, case.seconds) == ("hero", "session", 5.0)
    for state in mg.HERO_STATES:
        mg.parse_case(f"hero:{state}:full", files)
    for bad in ("hero:playing:full", "hero:session:box", "1080p:session:full"):
        with pytest.raises(ValueError):
            mg.parse_case(bad, files)


def test_the_hero_runs_the_replay_with_the_marks_script() -> None:
    args = mh.hero_page_args(Case("hero", "session", "full"))
    assert args[0] == "--js"
    assert args[args.index("--init-script") + 1].endswith("tools/player/gui-marks.js")
    assert args[args.index("--replay") + 1].endswith("fixtures/js/videojs-player")
    assert args[-1] == "https://videojs.org/"
    assert "--replay-slow" not in args
    stall = mh.hero_page_args(Case("hero", "stall", "full"))
    assert stall[stall.index("--replay-slow") + 1] == r"count=2,delay=6000,match=/1\.m4s"
    assert Path(args[args.index("--init-script") + 1]).is_file()


def test_the_hero_command_line_keeps_the_silent_arguments(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = tmp_path / "swb"
    binary.write_text('#!/bin/sh\nfor a in "$@"; do echo "ARG:$a"; done\n', encoding="utf-8")
    binary.chmod(0o755)
    monkeypatch.setattr(mg, "have_systemd_scope", lambda: False)
    work = tmp_path / "work"
    work.mkdir()
    options = mg.Options(binary=binary, audio="none", tmp=tmp_path)
    page_args = mh.hero_page_args(Case("hero", "session", "full"))
    out, _ = mg.start_swb(options, ":99", work, mh.HERO_URL, page_args).communicate(timeout=30)
    args = [line[4:] for line in out.splitlines() if line.startswith("ARG:")]
    assert args[:3] == ["--no-audio-output", "--remote-port", "0"]
    assert args[3:] == page_args


def test_a_hero_run_with_phases_has_a_row_per_phase() -> None:
    run = {
        "case": "hero:session:full",
        "audio": "none",
        "phases": ["loaded", "playing"],
        "loaded": {"cpu_pct": 2.5, "rss_settled_mib": 450.0},
        "playing": {"cpu_pct": 100.0, "rss_settled_mib": 600.0, "dropped": 0},
    }
    rows = mg.table([run]).splitlines()
    assert len(rows) == 4
    assert rows[2].startswith("| hero:session:full / loaded | 2.5 |")
    assert "| 100 |" in rows[3]


def test_hero_budgets_read_the_numbers_of_the_phases() -> None:
    budget = mg.Budget("hero:session:full", "playing.cpu_pct", "max", 200.0, "cpu")
    runs = [
        {"case": "hero:session:full", "audio": "none", "playing": {"cpu_pct": 110.0}},
        {"case": "hero:session:full", "audio": "none", "playing": {"cpu_pct": 190.0}},
    ]
    assert [(c.value, c.ok) for c in mg.check_budgets(runs, [budget])] == [(190.0, True)]
    runs[0]["playing"]["cpu_pct"] = 201.0
    assert [c.ok for c in mg.check_budgets(runs, [budget])] == [False]


# The known misses of the hero against the works items (M15 step 7a): the budgets that are above
# their works limit, each with the reason in `mg.HERO_WORKS`. A new miss is an edit of this set.
KNOWN_MISSES = {
    ("hero:quality:full", "quality.dropped"),
    ("hero:quality:full", "quality.rss_peak_above_idle_mib"),
    ("hero:sync:full", "sync_long.max_ms"),
    ("hero:sync:full", "sync_seeks.max_ms"),
    ("hero:sync:full", "sync_switches.max_ms"),
}
# Budgets with no works number: ratios, the audio-clock share, and the diagnostic excess.
NO_WORKS_NUMBER = {
    ("hero:session:full", "playing.fps_ratio"),
    ("hero:sync:full", "sync_long.audio_share"),
    ("hero:sync:full", "sync_long.excess_max_ms"),
    ("hero:sync:full", "sync_seeks.excess_max_ms"),
    ("hero:sync:full", "sync_switches.excess_max_ms"),
}


def hero_budgets() -> dict[tuple[str, str], mg.Budget]:
    return {(b.case, b.metric): b for b in mg.BUDGETS if b.case.startswith("hero:")}


def test_every_hero_budget_with_a_works_limit_is_within_it_unless_it_is_a_known_miss() -> None:
    by_key = hero_budgets()
    problems = []
    for works in mg.HERO_WORKS:
        key = (works.case, works.metric)
        budget = by_key.get(key)
        if budget is None:
            problems.append(f"no budget for {key}")
        elif budget.kind != works.kind:
            problems.append(f"{key} is a {budget.kind} budget, not {works.kind}")
        elif works.miss is None and budget.limit > works.limit + 0.05:
            problems.append(f"{key}: limit {budget.limit} above the works limit {works.limit}")
    assert not problems, "\n".join(problems)


def test_every_known_miss_has_a_limit_beyond_its_works_limit() -> None:
    # The list cannot hide a budget that meets its works limit: a miss needs a budget above it,
    # and the set of misses is fixed here.
    by_key = hero_budgets()
    misses = {(w.case, w.metric): w for w in mg.HERO_WORKS if w.miss}
    assert set(misses) == KNOWN_MISSES
    for key, works in misses.items():
        assert by_key[key].limit > works.limit + 0.05, key
        assert len(works.miss or "") > 20, f"{key}: say why"


def test_the_hero_works_table_covers_every_budget_once() -> None:
    keys = [(w.case, w.metric) for w in mg.HERO_WORKS]
    assert len(keys) == len(set(keys))
    covered = set(keys) | NO_WORKS_NUMBER
    assert covered == set(hero_budgets())
    assert not set(keys) & NO_WORKS_NUMBER


def rule_limit(metric: str, worst: float) -> float | None:
    """The rule of the limits: the worst of three runs plus 25 %, rounded up to 5 (CPU %, ms,
    frames) or 10 (MiB). None for the numbers with another rule (ratios, the idle states)."""
    if metric.endswith(("_ratio", "audio_share", "cpu_above_page_pct")):
        return None
    step = 10 if metric.endswith("_mib") else 5
    return float(math.ceil(round(worst * 1.25 / step, 9)) * step)


def test_the_hero_limits_follow_the_rule_from_the_worst_of_the_runs() -> None:
    assert [(b.case, b.metric) for b in (hl.budget() for hl in mg.HERO_LIMITS)] == list(
        hero_budgets()
    )
    by_works = {(w.case, w.metric): w.limit for w in mg.HERO_WORKS}
    for hl in mg.HERO_LIMITS:
        key = (hl.case, hl.metric)
        expected = rule_limit(hl.metric, hl.worst)
        if expected is not None:
            assert hl.limit == pytest.approx(expected), f"{key}: worst {hl.worst}"
        # Never looser than the works limit, unless a known miss.
        if key in by_works and key not in KNOWN_MISSES:
            assert hl.limit <= by_works[key] + 0.05, key
    # The idle states: the page plus one point; the ratios keep their works-level limits.
    limits = {(hl.case, hl.metric): hl.limit for hl in mg.HERO_LIMITS}
    assert limits[("hero:session:full", "paused.cpu_above_page_pct")] == 1.0
    assert limits[("hero:session:full", "ended.cpu_above_page_pct")] == 1.0
    assert limits[("hero:session:full", "playing.fps_ratio")] == 0.98
    assert limits[("hero:sync:full", "sync_long.audio_share")] == 0.99


def test_the_sync_excess_is_not_the_works_measure() -> None:
    # The works measure is the raw `media - video` against one frame period of the file.
    works = {(w.case, w.metric) for w in mg.HERO_WORKS}
    assert not {k for k in works if "excess" in k[1]}
    assert pytest.approx(41.67, abs=0.01) == mg.FRAME_PERIOD_24_MS


def test_the_hero_sync_budgets_are_for_runs_with_sound_only() -> None:
    sync = [b for b in mg.BUDGETS if b.case == "hero:sync:full"]
    assert len(sync) == 7
    assert all(b.audio == "pw-private" for b in sync)


def test_every_hero_budget_case_is_in_a_suite() -> None:
    suite_cases = {":".join(t.split(":")[:3]) for cases in mg.SUITES.values() for t in cases}
    for budget in mg.BUDGETS:
        if budget.case.startswith("hero:"):
            assert budget.case in suite_cases, budget


def test_a_hero_run_that_did_not_end_has_problems() -> None:
    case = Case("hero", "session", "full")
    marks = marks_of([(mark_line("canplay", 1_000), 1.0), (mark_line("waiting", 2_000), 2.0)])
    problems = mh.hero_problems(case, marks, {"video": {"ended": False, "err": None}})
    assert "not ended" in problems
    assert "fewer than two seeks" in problems
    assert "the element is not ended at the end" in problems
    # A `waiting` is a problem of the quality choices only (a seek makes one).
    assert not any("waiting" in p for p in problems)
    assert mh.hero_problems(Case("hero", "quality", "full"), marks, None) == ["1 waiting events"]
    assert mh.hero_problems(Case("hero", "stall", "full"), marks, None) == []
    assert mh.hero_problems(case, marks_of([]), None)[0] == "no canplay"


def test_the_lag_is_checked_against_a_period_plus_the_draw_time_of_the_next_frame() -> None:
    # 41.67 ms period; the frame after the first line (the draw that puts the frame on the
    # screen) took 20 ms to draw, the one after the second 1 ms; a frame before a line does not
    # count.
    frames = [
        FrameLine(0.9, 0.050, 0, 0, 5),
        FrameLine(1.01, 0.015, 0.004, 0.001, 5),
        FrameLine(2.01, 0.001, 0, 0, 5),
    ]
    lines = [sync(1.001, 1.0, 1.060), sync(2.001, 2.0, 2.050)]
    got = mh.draw_excess(lines, frames, [(0.5, 2.5)], 1000 / 24)
    # 60 - 41.67 - 20 = -1.67 (within); 50 - 41.67 - 1 = 7.33 (over).
    assert got == {"excess_max_ms": 7.33, "over_bound": 1}
    assert mh.draw_excess(lines, frames, [(5.0, 6.0)], 41.67) == {}
    # No frame line after the sync line: no draw time is subtracted.
    last = [sync(3.0, 3.0, 3.060)]
    assert mh.draw_excess(last, frames, [(2.5, 3.5)], 41.67) == {
        "excess_max_ms": 18.33,
        "over_bound": 1,
    }
    stats = mh.window_stats(lines, [(0.5, 2.5)], 41.67, frames)
    assert stats is not None
    assert stats["over_bound"] == 1


class FakeHero:
    """A hero whose scenario is replaced: only `run_scenario` touches it."""


def test_a_scenario_error_is_a_problem_of_the_run_not_the_end_of_the_suite(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from swbtools.xinput import XError

    def refused(_hero: object, _seconds: float) -> None:
        raise XError("XTEST refused a button event")

    def waited(_hero: object, _seconds: float) -> None:
        raise RuntimeError("the hero did not end in 60 s")

    def broken(_hero: object, _seconds: float) -> None:
        raise KeyError("slider")

    def fine(_hero: object, _seconds: float) -> None:
        return None

    case = Case("hero", "session", "full")
    hero = FakeHero()
    for scenario, expected in (
        (refused, "XError: XTEST refused a button event"),
        (waited, "the hero did not end in 60 s"),
        (broken, "KeyError: 'slider'"),
        (fine, None),
    ):
        monkeypatch.setitem(mh.SCENARIOS, "session", scenario)
        assert mh.run_scenario(case, hero, 20.0) == expected  # type: ignore[arg-type]


def test_a_recording_that_does_not_finish_is_a_problem_and_a_finished_one_is_not() -> None:
    release = threading.Event()
    stop = threading.Event()
    stuck = threading.Thread(target=release.wait, args=(30,), daemon=True)
    stuck.start()
    path = Path("a.wav")
    problem = mh.finish_recording((stuck, stop, path), timeout_s=0.05)
    assert problem == "the recording did not finish in 0.05 s"
    assert stop.is_set()
    release.set()
    stuck.join(5)
    assert mh.finish_recording((stuck, threading.Event(), path), timeout_s=0.05) is None
    assert mh.finish_recording(None) is None


class BlockedStream:
    """A pipe that gives its lines and then does not close until released."""

    def __init__(self, lines: list[str], release: threading.Event) -> None:
        self.lines, self.release = lines, release

    def __iter__(self):
        yield from self.lines
        self.release.wait(30)


def test_the_log_reader_is_joined_before_the_log_is_parsed() -> None:
    reader = mg.LogReader(io.StringIO("one\ntwo\n"))
    reader.start()
    assert mh.finish_log(reader, timeout_s=5.0) is None
    assert reader.lines == ["one\n", "two\n"]
    assert len(reader.times) == 2
    release = threading.Event()
    stuck = mg.LogReader(BlockedStream(["x\n"], release))
    stuck.start()
    assert mh.finish_log(stuck, timeout_s=0.1) == "the log reader did not finish in 0.1 s"
    release.set()
    stuck.join(5)


def test_the_hero_runner_comes_from_the_options(tmp_path: Path) -> None:
    case = Case("hero", "session", "full")
    options = mg.Options(binary=tmp_path / "swb", tmp=tmp_path)
    with pytest.raises(RuntimeError, match="no hero runner"):
        mg._run_all([case], options, mg.media_files())
    seen: list[str] = []

    def runner(got: Case, _options: mg.Options) -> dict:
        seen.append(got.name)
        return {"case": got.name, "audio": "none", "problems": []}

    options.hero_runner = runner
    results = mg._run_all([case], options, mg.media_files())
    assert seen == ["hero:session:full"]
    assert results[0]["run"] == 1


def _imports(path: Path) -> list[tuple[str, list[str]]]:
    tree = ast.parse(path.read_text(encoding="utf-8"))
    found: list[tuple[str, list[str]]] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom):
            found.append((node.module or "", [a.name for a in node.names]))
        elif isinstance(node, ast.Import):
            found += [(a.name, []) for a in node.names]
    return found


def test_the_two_hero_modules_do_not_import_each_other_or_a_private_name() -> None:
    folder = Path(mh.__file__).parent
    for module, _names in _imports(folder / "media_gui.py"):
        assert "media_gui_hero" not in module
    for module, names in _imports(folder / "media_gui_hero.py"):
        if module.startswith("swbtools"):
            assert not [n for n in names if n.startswith("_")], (module, names)
