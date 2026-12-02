"""The videojs.org hero in swb's GUI: the cases `hero:STATE:full` of
`swbtools media-gui` (M15 step 7a, docs/testing.md "The hero in the GUI").

The tool runs the release media binary on its private Xvfb with
`--js --replay fixtures/js/videojs-player https://videojs.org/` (no network)
in a window whose viewport is 1280 x 720 (the toolbar is 40 px), and drives it
with real X events (XTEST): a click on the play button is the user activation,
a click on the time slider seeks, three clicks choose a quality in the menu.

Marks. `tools/player/gui-marks.js` is an init script (`swb --init-script`, which
works in the window): it writes the events of the page's `video` (with the
element's `currentTime`, `readyState` and size), the page's `click` and
`pointerdown`, and the rectangles of the controls to the console, which swb's
log prints at the warn level. The tool reads them from the same standard error
as the frame log, so the runs with sound (which have no automation server) have
the same marks as the silent ones. The time of a mark is its `Date.now()`
mapped to the clock of the frame log by the median offset of the run; the time
from the navigation to `canplay` is its `performance.now()`.

How the numbers are found:

- `canplay_ms`: `performance.now()` at the `canplay` mark (Chromium's number of
  `player_budget.py`: the time from the navigation).
- `first_frame_ms`: from the page's `click` event on the play button to the first
  `sync` line after it (swb writes a `sync` line when the pipeline presents each
  frame of a playing painted video to the page). The page's draw that puts the
  frame on the screen comes after the line, about one page frame (12 to 25 ms of
  render) later, so this number is optimistic against Chromium's: the first
  `requestVideoFrameCallback` after `playing`; swb has no such callback.
- `excess_max_ms` (a diagnostic, not the works measure, which is the raw
  `media - video` against one frame period): for each `sync` line, `media - video`
  minus the period minus the render, composition and present time of the first
  `frame` line after the `sync` line (the draw that puts the frame on the screen).
- A seek is a click on the time slider. `click_to_seeked_ms` is from the page's
  `click` event to `seeked`. `click_to_frame_ms` is to the first presented frame
  after `seeked` while playing (the first `sync` line; Chromium's measure) and,
  while paused, to the first frame that rasterized pixels after `seeked` (no
  `sync` line is drawn for a paused video).
- A phase (`loaded`, `playing`, `paused`, `ended`) is a window of
  `--seconds` (default 20) after its settle time: the CPU of the process (all
  threads, `/proc`), the CPU by thread, the memory and the counters of the frame
  log's `media` lines. `rss_above_idle_mib` is against the `loaded` phase of the
  same run (the page before play), `cpu_above_page_pct` likewise.

States: `session` (the phases of `player_budget.py` in one run), `quality`
(the quality menu: 360p, 2160p, Auto while playing), `sync` (with sound: the
whole stream, a replay, six seeks and the three quality choices) and `stall`
(the slow replay of step 6b).
"""

import bisect
import json
import logging
import re
import shutil
import statistics
import struct
import tempfile
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np

from swbtools import automation, paths, pw_private
from swbtools.gui_latency import monotonic, start_xvfb, stop
from swbtools.media_gui import (
    Case,
    FrameLine,
    Log,
    LogReader,
    Options,
    SyncLine,
    counters,
    drain,
    parse_log,
    snapshot,
    start_swb,
    sync_stats,
    thread_shares,
    with_seconds,
)
from swbtools.xinput import XDisplay

log = logging.getLogger(__name__)

HERO_URL = "https://videojs.org/"
FIXTURE = "videojs-player"
MARKS_SCRIPT = "tools/player/gui-marks.js"
STALL_RULE = r"count=2,delay=6000,match=/1\.m4s"
"""The slow rule of step 6b: the two segments 1 (video and audio) come 6 s late."""

WINDOW = (1280, 760)
"""The window: the toolbar is 40 px, so the viewport is 1280 x 720 as in
Chromium's budget run."""
TOOLBAR = 40
PHASE_S = 20.0
FPS = 24.0
HOVER = (640, 300)
"""A point over the video: the pointer moves there before a click on a control
(the controls show on a pointer move)."""

SEEKS_PLAYING = 0.3
SEEKS_PAUSED = 0.6
SYNC_SEEKS = (0.5, 0.15, 0.75, 0.3, 0.6, 0.05)
"""The fractions of the time slider that the `sync` case clicks: six seeks
spread over the stream, far and near, forward and back."""
SYNC_SEEK_GAP_S = 3.0
SYNC_SWITCH_S = 7.5
"""The seconds that the `sync` case plays after a seek and after a quality
choice before the next action."""
QUALITY_CHOICES = ("q360", "q2160", "qauto")
POLL_JS = "window.__swbPoll && (window.__swbPoll(), true)"
POLL_STOP_JS = "window.__swbPollStop && (window.__swbPollStop(), true)"
POKE_EVERY_S = 0.25
"""The time between two polls of the page's rectangles that the tool runs itself (`--poll tool`):
the period of the page's own timer."""


# ----- Marks -----

_CONSOLE = r"^\[\S+ +\w+ +console\] "
"""The prefix of a console line in swb's log (`[2026-12-02T12:47:21Z WARN  console] `): a line of
the page's own output or of another log target does not carry it."""
_MARK_LINE = re.compile(_CONSOLE + r"swbmark ")
_MARK = re.compile(_CONSOLE + r"swbmark (\w+) (\d+) ([0-9.]+) (\{.*\})\s*$")
_RECT = re.compile(r"swbrect (\w+) (none|[-0-9. ]+)\s*$")
_STATE = re.compile(r"swbstate popovers (\d+)\s*$")


@dataclass(frozen=True)
class Mark:
    """An event of the page (`swbmark`): its name, `Date.now()` (ms),
    `performance.now()` (ms), the element's state or the click's position, and
    the time at which the line arrived (`CLOCK_MONOTONIC`)."""

    name: str
    epoch_ms: int
    perf_ms: float
    data: dict[str, Any]
    arrived: float


def parse_mark(line: str, arrived: float) -> Mark | None:
    """The mark of a console line of the log, or None for another line. Raises ValueError for
    a console line that starts a mark and is malformed (the caller counts it)."""
    if _MARK_LINE.search(line) is None:
        return None
    match = _MARK.search(line)
    if match is None:
        raise ValueError(f"malformed mark line: {line.strip()[:120]}")
    try:
        data = json.loads(match[4])
    except ValueError as error:
        raise ValueError(f"malformed mark data: {line.strip()[:120]}") from error
    if not isinstance(data, dict):
        raise ValueError(f"mark data is not an object: {line.strip()[:120]}")
    return Mark(match[1], int(match[2]), float(match[3]), data, arrived)


def parse_rect(line: str) -> tuple[str, list[float] | None] | None:
    """`(name, [x, y, w, h])` or `(name, None)` of a `swbrect` line."""
    match = _RECT.search(line)
    if match is None:
        return None
    if match[2] == "none":
        return match[1], None
    values = [float(v) for v in match[2].split()]
    return (match[1], values) if len(values) == 4 else None


class MarkLog:
    """The marks and the control rectangles of a run, read from the lines of a
    `LogReader` as they arrive."""

    def __init__(self, reader: LogReader) -> None:
        self.reader = reader
        self.cursor = 0
        self.marks: list[Mark] = []
        self.rects: dict[str, tuple[list[float] | None, float]] = {}
        """The last rectangle of each control and the time of its last change."""
        self.popovers = 0
        """The number of open popovers (menus) that the last `swbstate` line gave."""
        self.malformed = 0
        """The number of console lines that began a mark and were malformed."""
        self.offset = 0.0
        self.poke: Callable[[], None] | None = None
        """Runs one poll of the page's rectangles (`window.__swbPoll()`, through the automation
        server); set when the page's timer is off (`--poll tool`). The waits call it."""
        self.poked = 0.0
        self.stop_poll: Callable[[], None] | None = None
        """Stops the page's own timer (`window.__swbPollStop()`); set with `poke`."""

    def tool_polls(self) -> None:
        """Hands the poll to the tool: the page's timer stops, and the waits call
        `poll_now`. A failure leaves the page's timer on (the waits still work)."""
        if self.stop_poll is None:
            return
        try:
            self.stop_poll()
        except Exception as error:
            log.warning("cannot stop the page's poll: %s", error)

    def poll_now(self) -> None:
        """Runs one poll of the page (at most every `POKE_EVERY_S`) when the tool polls."""
        if self.poke is None or monotonic() - self.poked < POKE_EVERY_S:
            return
        self.poked = monotonic()
        try:
            self.poke()
        except Exception as error:  # the page may be busy or gone; the wait times out then
            log.warning("cannot poll the page: %s", error)

    def refresh(self) -> None:
        """Reads the lines that arrived since the last call."""
        end = min(len(self.reader.lines), len(self.reader.times))
        for index in range(self.cursor, end):
            line, arrived = self.reader.lines[index], self.reader.times[index]
            try:
                mark = parse_mark(line, arrived)
            except ValueError as error:
                self.malformed += 1
                log.warning("%s", error)
                continue
            if mark is not None:
                self.marks.append(mark)
            elif (rect := parse_rect(line)) is not None:
                self.rects[rect[0]] = (rect[1], arrived)
            elif (state := _STATE.search(line)) is not None:
                self.popovers = int(state[1])
        self.cursor = end

    def calibrate(self) -> None:
        """Sets the offset from the page's `Date.now()` to the clock of the frame
        log: the median over the marks of the arrival time minus the page time."""
        self.refresh()
        diffs = [m.arrived - m.epoch_ms / 1000 for m in self.marks]
        self.offset = statistics.median(diffs) if diffs else 0.0

    def at(self, mark: Mark) -> float:
        """The time of a mark on the clock of the frame log (after `calibrate`)."""
        return mark.epoch_ms / 1000 + self.offset

    def named(self, name: str) -> list[Mark]:
        """The marks of that name, in order."""
        return [m for m in self.marks if m.name == name]

    def first_after(self, name: str, t: float, key: str = "arrived") -> Mark | None:
        """The first mark of that name whose time (`arrived`, or `at`) is not before `t`."""
        for mark in self.marks:
            if mark.name != name:
                continue
            when = mark.arrived if key == "arrived" else self.at(mark)
            if when >= t:
                return mark
        return None

    def wait_mark(self, name: str, after: float, timeout_s: float) -> Mark | None:
        """Waits for a mark that arrived at or after `after` (`CLOCK_MONOTONIC`)."""
        end = time.monotonic() + timeout_s
        while True:
            self.refresh()
            if (mark := self.first_after(name, after)) is not None:
                return mark
            if time.monotonic() >= end:
                return None
            time.sleep(0.02)

    def wait_rect(
        self, name: str, after: float = 0.0, timeout_s: float = 10.0, stable_s: float = 0.35
    ) -> list[float]:
        """Waits until the control has a rectangle that changed at or after
        `after` and did not change for `stable_s` (the player's controls and menus
        animate; the poll writes a line only for a change). Raises RuntimeError on
        a timeout."""
        end = time.monotonic() + timeout_s
        while time.monotonic() < end:
            self.poll_now()
            self.refresh()
            rect, since = self.rects.get(name, (None, 0.0))
            if rect is not None and since >= after and monotonic() - since >= stable_s:
                return rect
            time.sleep(0.03)
        raise RuntimeError(f"the control {name!r} did not appear in {timeout_s} s")

    def wait_popovers(self, count: int, timeout_s: float = 5.0) -> None:
        """Waits until the page has `count` open popovers (the menus). Raises
        RuntimeError on a timeout."""
        end = time.monotonic() + timeout_s
        while time.monotonic() < end:
            self.poll_now()
            self.refresh()
            if self.popovers == count:
                return
            time.sleep(0.03)
        raise RuntimeError(f"{self.popovers} popovers open, expected {count}")


# ----- Numbers -----


def first_sync_after(lines: list[SyncLine], t: float) -> SyncLine | None:
    """The first `sync` line (a presented frame of a playing video) at or after `t`."""
    return next((s for s in lines if s.at >= t), None)


def first_pixels_after(frames: list[FrameLine], t: float) -> FrameLine | None:
    """The first presented frame that rasterized pixels at or after `t`."""
    return next((f for f in frames if f.at >= t and f.pixels > 0), None)


def merge_stats(parts: list[dict[str, Any] | None]) -> dict[str, Any] | None:
    """The `sync_stats` of several windows as one: the counts add, the minimum
    and maximum are the extremes, the mean and the audio share are weighted by
    the lines. None when no window had lines."""
    parts_ = [p for p in parts if p]
    if not parts_:
        return None
    total = sum(p["n"] for p in parts_)
    worst = max(parts_, key=lambda p: p["max_ms"])
    return {
        "windows": len(parts_),
        "jumps": sum(p["jumps"] for p in parts_),
        "n": total,
        "min_ms": min(p["min_ms"] for p in parts_),
        "mean_ms": round(sum(p["mean_ms"] * p["n"] for p in parts_) / total, 2),
        "max_ms": worst["max_ms"],
        "max_at_s": worst["max_at_s"],
        "over_period": sum(p["over_period"] for p in parts_),
        "audio_share": round(sum(p["audio_share"] * p["n"] for p in parts_) / total, 3),
    }


def draw_excess(
    lines: list[SyncLine],
    frames: list[FrameLine],
    windows: list[tuple[float, float]],
    period_ms: float,
) -> dict[str, Any]:
    """A diagnostic number, not the works measure (that is the raw `media - video` against one
    frame period, M14 item 4; see `HERO_WORKS` in `media_gui.py`): how far `media - video` is
    over a frame period plus the time that the draw of the frame took. For each `sync` line of
    the windows: its lag minus the period minus the render, composition and present time of the
    first `frame` line after it. The pipeline presents the frame to the page, the `sync` line is
    written then, and the page's next draw is the one that puts the frame on the screen.
    `excess_max_ms` is the largest (negative: all within), `over_bound` the lines above 0."""
    times = [f.at for f in frames]
    excess: list[float] = []
    for start, end in windows:
        for s in lines:
            if not start <= s.at <= end:
                continue
            index = bisect.bisect_left(times, s.at)
            draw = 0.0
            if index < len(frames):
                f = frames[index]
                draw = (f.render + f.compose + f.present) * 1000
            excess.append(s.lag_ms - period_ms - draw)
    if not excess:
        return {}
    return {
        "excess_max_ms": round(max(excess), 2),
        "over_bound": sum(1 for e in excess if e > 0),
    }


def window_stats(
    lines: list[SyncLine],
    windows: list[tuple[float, float]],
    period_ms: float,
    frames: list[FrameLine] | None = None,
) -> dict[str, Any] | None:
    """`sync_stats` over the windows (start, end) together; `max_at_s` is the
    seconds from the start of its window. With `frames`, the result has
    `draw_excess`'s numbers too."""
    parts = []
    for start, end in windows:
        stats = sync_stats(lines, start, end, period_ms)
        if stats is not None:
            parts.append(stats)
    merged = merge_stats(parts)
    if merged is not None and frames is not None:
        merged.update(draw_excess(lines, frames, windows, period_ms))
    return merged


@dataclass
class Timeline:
    """What a scenario did, on the clock of the frame log: the measured
    windows by name (`a`, `b` and the two process snapshots), and the actions
    (a click on a control: its name and the time of its press)."""

    phases: dict[str, tuple[dict[str, Any], dict[str, Any]]] = field(default_factory=dict)
    actions: list[tuple[str, float]] = field(default_factory=list)

    def when(self, name: str, index: int = 0) -> float | None:
        """The press time of the `index`th action of that name."""
        times = [t for n, t in self.actions if n == name]
        return times[index] if index < len(times) else None


def phase_numbers(
    a: dict[str, Any], b: dict[str, Any], log_data: Log, fps: float = FPS
) -> dict[str, Any]:
    """The numbers of one measured window from its two process snapshots and the
    frame log: CPU (all threads and by thread), memory, switches, the frames."""
    dt = b["t"] - a["t"]
    frames = [f for f in log_data.frames if a["t"] <= f.at <= b["t"]]
    counts = counters(log_data.media, a["t"], b["t"])
    span = counts["span"] or dt
    return {
        "window_s": round(dt, 2),
        "cpu_pct": round(100 * (b["cpu"] - a["cpu"]) / dt, 2),
        "thread_cpu_pct": thread_shares(a["by_thread"], b["by_thread"], dt),
        "rss_settled_mib": round(b["rss_kib"] / 1024, 1),
        "rss_peak_mib": round(b["peak_kib"] / 1024, 1),
        "switches_per_s": round((b["switches"] - a["switches"]) / dt, 1),
        "threads": b["threads"],
        "presented_per_s": round(len(frames) / dt, 1),
        "shown": counts["shown"],
        "dropped": counts["dropped"],
        "shown_per_s": round(counts["shown"] / span, 2),
        "fps_ratio": round(counts["shown"] / span / fps, 3),
        "wakeups_per_s": round(counts["wakeups"] / span, 1)
        if counts["wakeups"] is not None
        else None,
    }


def add_baseline(phases: dict[str, dict[str, Any]], idle: str = "loaded") -> None:
    """Adds `rss_above_idle_mib`, `rss_peak_above_idle_mib` and `cpu_above_page_pct`
    to each phase: against the settled memory and the CPU of the `idle` phase."""
    base = phases.get(idle)
    if base is None:
        return
    for name, phase in phases.items():
        phase["rss_above_idle_mib"] = round(phase["rss_settled_mib"] - base["rss_settled_mib"], 1)
        phase["rss_peak_above_idle_mib"] = round(phase["rss_peak_mib"] - base["rss_settled_mib"], 1)
        if name != idle:
            phase["cpu_above_page_pct"] = round(phase["cpu_pct"] - base["cpu_pct"], 2)


def click_numbers(marks: MarkLog, log_data: Log, t_press: float, playing: bool) -> dict[str, Any]:
    """The times of the click that came at `t_press`: the page's `click` event,
    and `seeking`, `seeked`, the first frame after them and the first sound-free
    `resize` that follow. Milliseconds from the page's `click` event; keys are
    missing for an event that did not come."""
    click = marks.first_after("click", t_press)
    if click is None:
        return {}
    t0 = marks.at(click)
    out: dict[str, Any] = {
        "click_at": round(t0, 3),
        "press_to_click_ms": _ms(click.arrived, t_press),
    }
    seeked = marks.first_after("seeked", click.arrived)
    if seeked is not None:
        t1 = marks.at(seeked)
        out["click_to_seeked_ms"] = round((t1 - t0) * 1000, 1)
        if playing:
            frame = first_sync_after(log_data.sync, t1)
            at = frame.at if frame else None
        else:
            pixels = first_pixels_after(log_data.frames, t1)
            at = pixels.at if pixels else None
        if at is not None:
            out["click_to_frame_ms"] = round((at - t0) * 1000, 1)
    return out


def _ms(later: float, earlier: float) -> float:
    return round((later - earlier) * 1000, 1)


def start_numbers(marks: MarkLog, log_data: Log, t_press: float) -> dict[str, Any]:
    """The start of the page and of the first play: `canplay_ms` (the page's
    `performance.now()`), `playing_ms` and `first_frame_ms` from the click on
    the play button."""
    out: dict[str, Any] = {}
    for name in ("loadedmetadata", "loadeddata", "canplay"):
        found = marks.named(name)
        if found:
            out[f"{name}_ms"] = found[0].perf_ms
    click = marks.first_after("click", t_press)
    if click is None:
        return out
    t0 = marks.at(click)
    playing = marks.first_after("playing", click.arrived)
    if playing is not None:
        out["click_to_playing_ms"] = round((marks.at(playing) - t0) * 1000, 1)
    frame = first_sync_after(log_data.sync, t0)
    if frame is not None:
        out["first_frame_ms"] = round((frame.at - t0) * 1000, 1)
    return out


# ----- The audio recording -----


def read_wav(path: Path) -> tuple[np.ndarray, int]:
    """The samples (frames x channels, float) and the rate of a WAV file of
    32-bit floats (what `pw-record` writes); the data chunk may have a size
    of 0 or 2^32-1 (an unfinished file): the rest of the file counts. Raises
    ValueError for another format."""
    raw = path.read_bytes()
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError("not a WAV file")
    position, channels, rate, bits = 12, 0, 0, 0
    while position + 8 <= len(raw):
        chunk, size = raw[position : position + 4], struct.unpack_from("<I", raw, position + 4)[0]
        body = position + 8
        if chunk == b"fmt ":
            _tag, channels, rate, _bytes, _align, bits = struct.unpack_from("<HHIIHH", raw, body)
        elif chunk == b"data":
            if bits != 32 or channels < 1:
                raise ValueError(f"expected 32-bit float samples, got {bits} bits")
            end = len(raw) if size in (0, 0xFFFFFFFF) else min(len(raw), body + size)
            usable = (end - body) // (4 * channels) * (4 * channels)
            data = np.frombuffer(raw, dtype="<f4", count=usable // 4, offset=body)
            return data.reshape(-1, channels), rate
        position = body + size + (size & 1)
    raise ValueError("no data chunk")


def silent_runs(
    samples: np.ndarray, rate: int, min_ms: float = 5.0, threshold: float = 1e-4
) -> list[tuple[float, float]]:
    """The runs of digital silence (every channel below `threshold`) of at least
    `min_ms` between the first and the last sound: `(start seconds, length ms)`.
    The lead-in before the first sound and the tail after the last do not count.
    A gap in the output (an underrun, a flush, a missing buffer) is such a run."""
    if samples.size == 0:
        return []
    loud = np.abs(samples).max(axis=1) >= threshold
    sound = np.flatnonzero(loud)
    if sound.size == 0:
        return []
    first, last = int(sound[0]), int(sound[-1])
    quiet = ~loud[first : last + 1]
    edges = np.diff(np.concatenate(([0], quiet.view(np.int8), [0])))
    starts, ends = np.flatnonzero(edges == 1), np.flatnonzero(edges == -1)
    runs = []
    for s, e in zip(starts, ends, strict=True):
        length_ms = (e - s) * 1000 / rate
        if length_ms >= min_ms:
            runs.append((round((first + s) / rate, 4), round(float(length_ms), 1)))
    return runs


def first_sound_s(samples: np.ndarray, rate: int, threshold: float = 1e-4) -> float | None:
    """The time of the first sample at or above `threshold`, in seconds."""
    if samples.size == 0:
        return None
    sound = np.flatnonzero(np.abs(samples).max(axis=1) >= threshold)
    return float(sound[0]) / rate if sound.size else None


def gaps_near(
    runs: list[tuple[float, float]], t0: float, events: list[tuple[str, float]], radius_s: float
) -> list[dict[str, Any]]:
    """The silent runs near an event: `t0` is the frame-log time of the recording's
    time 0; each result has the event, the run's start relative to the event
    (seconds) and its length (ms)."""
    found = []
    for start, length in runs:
        at = t0 + start
        for name, when in events:
            if abs(at - when) <= radius_s or abs(at + length / 1000 - when) <= radius_s:
                found.append({"event": name, "start_s": round(at - when, 3), "length_ms": length})
    return found


# ----- The driver -----


class Hero:
    """One run of the hero: the display, the marks and the actions."""

    def __init__(self, display: XDisplay, marks: MarkLog, pid: int) -> None:
        self.display = display
        self.marks = marks
        self.pid = pid
        self.timeline = Timeline()

    def hover(self) -> None:
        """Puts the pointer over the video, so that the controls show. The controls
        move while they appear and the rectangles come at the 250 ms of the poll, so the
        wait is 0.7 s (a click after 0.3 s missed the settings button)."""
        self.pointer(*HOVER)
        time.sleep(0.7)

    def pointer(self, x: float, y: float) -> None:
        """Moves the pointer to a point of the viewport."""
        self.display.motion(round(x), round(y) + TOOLBAR)

    def click_at(self, name: str, x: float, y: float) -> float:
        """Moves the pointer to the viewport point, presses and releases the
        left button, and records the action. Returns the time of the press."""
        self.pointer(x, y)
        time.sleep(0.05)
        t = monotonic()
        self.display.button(1, True)
        time.sleep(0.03)
        self.display.button(1, False)
        self.timeline.actions.append((name, t))
        return t

    def click_control(
        self,
        control: str,
        name: str | None = None,
        frac: float = 0.5,
        after: float = 0.0,
        stable_s: float = 0.35,
    ) -> float:
        """Waits for the control's rectangle (one that changed at or after
        `after`, and did not change for `stable_s`) and clicks it (`frac` of its
        width from the left: a click on the time slider's place)."""
        x, y, w, h = self.marks.wait_rect(control, after, stable_s=stable_s)
        return self.click_at(name or control, x + w * frac, y + h / 2)

    def play_click(self, name: str, stable_s: float = 0.35) -> float:
        """A click on the play button (it toggles play and pause; at the end it replays)."""
        self.hover()
        return self.click_control("play", name, stable_s=stable_s)

    def seek_click(self, name: str, frac: float) -> float:
        """A click on the time slider at `frac` of its width."""
        self.hover()
        return self.click_control("slider", name, frac)

    def scroll_into_view(self, item: str, opened: float, after: float) -> None:
        """Turns the mouse wheel over the open menu (opened at `opened`) until the
        item's rectangle (listed at `after`) lies in the menu: the list is longer
        than the menu (the 2160p item is below it; Chromium's click scrolls it in).
        Raises RuntimeError after 6 notches."""
        popup = self.marks.wait_rect("popup", opened)
        for _ in range(6):
            _x, y, _w, h = self.marks.wait_rect(item, after)
            top, bottom = popup[1], popup[1] + popup[3]
            if top <= y and y + h <= bottom:
                return
            self.pointer(popup[0] + popup[2] / 2, popup[1] + popup[3] / 2)
            time.sleep(0.05)
            before = monotonic()
            self.display.button(5, True)
            self.display.button(5, False)
            time.sleep(0.4)
            after = max(after, before)
        raise RuntimeError(f"the menu item {item!r} did not scroll into the menu")

    def choose_quality(self, item: str) -> float:
        """The settings menu, Quality, and the item (`q360`, `q2160`, `qauto`), then
        Escape twice (as the steps of the scenario `quality`). Returns the time
        of the click on the item. A step that does not find its control closes the
        menu and tries once more."""
        try:
            return self._choose_quality(item)
        except RuntimeError as error:
            log.warning("quality %s: %s; trying again", item, error)
            for _ in range(2):
                self.display.key("Escape")
                time.sleep(0.3)
            return self._choose_quality(item)

    def _choose_quality(self, item: str) -> float:
        self.hover()
        opened = self.click_control("settings", f"{item}:settings")
        listed = self.click_control("quality", f"{item}:quality", after=opened)
        self.marks.wait_rect(item, listed)
        self.scroll_into_view(item, opened, listed)
        t = self.click_control(item, item, after=listed)
        time.sleep(0.6)
        for _ in range(2):
            self.display.key("Escape")
            time.sleep(0.3)
        self.marks.wait_popovers(0)
        return t

    def phase(self, name: str, seconds: float) -> None:
        """Measures a window of `seconds`: the process before and after."""
        a = snapshot(self.pid)
        time.sleep(seconds)
        self.timeline.phases[name] = (a, snapshot(self.pid))

    def load(self, settle_s: float = 1.5) -> None:
        """Waits for `canplay`, then the page settles."""
        if self.marks.wait_mark("canplay", 0.0, 30.0) is None:
            raise RuntimeError("the hero did not reach canplay in 30 s")
        self.marks.tool_polls()
        time.sleep(settle_s)


def scenario_session(hero: Hero, seconds: float) -> None:
    """The phases of `tools/player/player_budget.py`: the page before play,
    play and 3 s of warm-up, playing, a seek by a click on the time slider, a
    pause, paused, a seek, a seek to the end and the end, ended."""
    hero.load()
    hero.phase("loaded", seconds)
    hero.play_click("play")
    time.sleep(3.0)
    hero.phase("playing", seconds)
    hero.seek_click("seek_playing", SEEKS_PLAYING)
    time.sleep(1.5)
    hero.play_click("pause")
    time.sleep(1.5)
    hero.phase("paused", seconds)
    hero.seek_click("seek_paused", SEEKS_PAUSED)
    time.sleep(1.0)
    hero.seek_click("seek_end", 0.999)
    time.sleep(0.5)
    t = hero.play_click("play_end")
    if hero.marks.wait_mark("ended", t, 15.0) is None:
        raise RuntimeError("the hero did not end")
    time.sleep(1.5)
    hero.phase("ended", seconds)


def scenario_quality(hero: Hero, seconds: float) -> None:
    """The page before play (the baseline), play, 3 s of warm-up, then 360p,
    2160p and Auto by the settings menu, each 6 s after the one before, and 6 s
    more. The phase `quality` covers the choices (from the first one's menu)."""
    hero.load()
    hero.phase("loaded", min(seconds, 5.0))
    hero.play_click("play")
    time.sleep(3.0)
    a = snapshot(hero.pid)
    for item in QUALITY_CHOICES:
        hero.choose_quality(item)
        time.sleep(SYNC_SWITCH_S - 1.2)
    time.sleep(2.0)
    hero.timeline.phases["quality"] = (a, snapshot(hero.pid))


def scenario_sync(hero: Hero, seconds: float) -> None:
    """With sound: play the whole stream to its end, replay, six seeks by the
    time slider, three quality choices."""
    hero.load()
    t = hero.play_click("play")
    if hero.marks.wait_mark("ended", t, 60.0) is None:
        raise RuntimeError("the hero did not end in 60 s")
    time.sleep(1.0)
    hero.timeline.actions.append(("ended", monotonic()))
    t = hero.play_click("replay")
    if hero.marks.wait_mark("playing", t, 15.0) is None:
        raise RuntimeError("the replay did not play")
    time.sleep(SYNC_SEEK_GAP_S)
    for number, frac in enumerate(SYNC_SEEKS):
        hero.seek_click(f"seek{number}", frac)
        time.sleep(SYNC_SEEK_GAP_S)
    for item in QUALITY_CHOICES:
        hero.choose_quality(item)
        time.sleep(SYNC_SWITCH_S - 1.2)


def scenario_stall(hero: Hero, seconds: float) -> None:
    """The slow replay (the segments 1 come 6 s late, counted from the request, which
    hls.js makes at the start of the page): play as early as the button is there, so
    that the click comes about 1 s into the page as in the Chromium scenario `slow`;
    wait for `waiting` and for `playing` after it, then 5 s more."""
    hero.load(settle_s=0.0)
    t = hero.play_click("play", stable_s=0.1)
    waiting = hero.marks.wait_mark("waiting", t, 20.0)
    if waiting is None:
        raise RuntimeError("no stall: no `waiting` in 20 s")
    if hero.marks.wait_mark("playing", waiting.arrived, 30.0) is None:
        raise RuntimeError("playback did not resume in 30 s")
    time.sleep(5.0)


SCENARIOS = {
    "session": scenario_session,
    "quality": scenario_quality,
    "sync": scenario_sync,
    "stall": scenario_stall,
}


# ----- The analysis of a run -----


def stall_numbers(marks: MarkLog, t_play: float) -> dict[str, Any]:
    """After a stall: the playhead at `waiting` and at the `playing` that follows,
    the seconds between, and the order of `resize` and `playing` (a `resize`
    within 1 s of `playing`; milliseconds, negative: before)."""
    click = marks.first_after("click", t_play)
    if click is None:
        return {}
    waiting = marks.first_after("waiting", click.arrived)
    if waiting is None:
        return {}
    playing = marks.first_after("playing", waiting.arrived)
    out: dict[str, Any] = {"waiting_t": waiting.data.get("t")}
    if playing is None:
        return out
    out["playing_t"] = playing.data.get("t")
    out["stall_s"] = round(marks.at(playing) - marks.at(waiting), 3)
    sizes = [
        m
        for m in marks.named("resize")
        if abs(marks.at(m) - marks.at(playing)) < 1.0 and m.arrived > click.arrived
    ]
    if sizes:
        resize = sizes[0]
        out["resize_minus_playing_ms"] = round((marks.at(resize) - marks.at(playing)) * 1000, 1)
        out["resize_size"] = f"{resize.data.get('w')}x{resize.data.get('h')}"
        out["resize_t"] = resize.data.get("t")
    return out


def quality_numbers(marks: MarkLog, timeline: Timeline) -> dict[str, Any]:
    """Per quality choice: the size that the next `resize` gave and the seconds
    from the click on the item to it, and the number of `waiting` marks."""
    out: dict[str, Any] = {}
    for item in QUALITY_CHOICES:
        t = timeline.when(item)
        if t is None:
            continue
        click = marks.first_after("click", t)
        resize = marks.first_after("resize", click.arrived) if click else None
        if click is not None and resize is not None:
            out[f"{item}_resize_s"] = round(marks.at(resize) - marks.at(click), 2)
            out[f"{item}_size"] = f"{resize.data.get('w')}x{resize.data.get('h')}"
    out["waiting_marks"] = len(marks.named("waiting"))
    out["resize_marks"] = [f"{m.data.get('w')}x{m.data.get('h')}" for m in marks.named("resize")]
    return out


def sync_numbers(marks: MarkLog, timeline: Timeline, log_data: Log) -> dict[str, Any]:
    """The sync trace of the `sync` case: over the stream's first play, after
    the replay and each seek, and after each quality choice (the `media - video`
    of the `sync` lines in windows after the action)."""
    period = 1000 / FPS
    out: dict[str, Any] = {"sync_period_ms": round(period, 2)}
    t_play, t_end = timeline.when("play"), timeline.when("ended")
    frames = log_data.frames
    if t_play is not None and t_end is not None:
        out["sync_long"] = window_stats(
            log_data.sync, [(t_play + 1.0, t_end - 0.3)], period, frames
        )
    windows = {"replay": [], "seeks": [], "switches": []}
    for name, t in timeline.actions:
        if name == "replay":
            windows["replay"].append((t, t + SYNC_SEEK_GAP_S))
        elif name.startswith("seek") and name[4:].isdigit():
            windows["seeks"].append((t, t + SYNC_SEEK_GAP_S - 0.1))
        elif name in QUALITY_CHOICES:
            windows["switches"].append((t, t + SYNC_SWITCH_S - 0.1))
    for key, spans in windows.items():
        out[f"sync_{key}"] = window_stats(log_data.sync, spans, period, frames)
    out["seek_windows"] = {
        name: window_stats(log_data.sync, [(t, t + SYNC_SEEK_GAP_S - 0.1)], period)
        for name, t in timeline.actions
        if name.startswith("seek") and name[4:].isdigit()
    }
    out["switch_windows"] = {
        name: window_stats(log_data.sync, [(t, t + SYNC_SWITCH_S - 0.1)], period)
        for name, t in timeline.actions
        if name in QUALITY_CHOICES
    }
    return out


def drop_events(media: list[Any], origin: float) -> list[list[float]]:
    """Where frames dropped: `[seconds from origin, frames dropped, frames shown so far]` at each
    `media` line of the frame log whose dropped counter rose (the lines come at most twice a
    second, so a time is the end of a 0.5 s span)."""
    out: list[list[float]] = []
    previous = None
    for line in media:
        if previous is not None and line.dropped > previous.dropped:
            out.append([round(line.at - origin, 2), line.dropped - previous.dropped, line.shown])
        previous = line
    return out


def timeline_numbers(hero: "Hero", log_data: Log) -> dict[str, Any]:
    """The run's events from the first click on the play button, in seconds: the actions, the
    sizes of the `resize` marks and the places where frames dropped."""
    origin = hero.timeline.when("play")
    if origin is None:
        return {}
    marks = hero.marks
    return {
        "actions": [[n, round(t - origin, 2)] for n, t in hero.timeline.actions],
        "resizes": [
            [round(marks.at(m) - origin, 2), f"{m.data.get('w')}x{m.data.get('h')}"]
            for m in marks.named("resize")
        ],
        "drops": drop_events(log_data.media, origin),
    }


def hero_problems(case: Case, marks: MarkLog, page: dict[str, Any] | None) -> list[str]:
    """The reasons why the run did not reach its state (empty when it did)."""
    problems = [f"error event at {m.data.get('t')}" for m in marks.named("error")]
    if not marks.named("canplay"):
        problems.append("no canplay")
    if case.state == "session":
        if not marks.named("ended"):
            problems.append("not ended")
        if len(marks.named("seeked")) < 2:
            problems.append("fewer than two seeks")
    # A seek to a place that the decoder has not reached makes a `waiting` (readyState 1)
    # in Chromium too; the quality choices and the plain play must not stall.
    if case.state == "quality" and marks.named("waiting"):
        problems.append(f"{len(marks.named('waiting'))} waiting events")
    if page is not None:
        video = page.get("video") or {}
        if video.get("err") is not None:
            problems.append(f"media error {video['err']}")
        if case.state == "session" and not video.get("ended"):
            problems.append("the element is not ended at the end")
    return problems


PAGE_STATE_JS = (
    "(() => { const v = document.querySelector('video');"
    " return {video: v && {paused: v.paused, ended: v.ended, t: v.currentTime,"
    " rs: v.readyState, w: v.videoWidth, h: v.videoHeight, d: v.duration,"
    " err: v.error ? v.error.code : null}, innerHeight: window.innerHeight,"
    " innerWidth: window.innerWidth}; })()"
)


def _page_state(browser: automation.Browser | None) -> dict[str, Any] | None:
    if browser is None:
        return None
    try:
        answer = browser.call("page.evaluate", expression=PAGE_STATE_JS, timeoutMs=10_000)
    except Exception as error:  # the process may be gone
        log.warning("cannot read the page's state: %s", error)
        return None
    value = answer.get("value")
    return value if isinstance(value, dict) else None


def analyze(case: Case, hero: Hero, log_data: Log, page: dict[str, Any] | None) -> dict[str, Any]:
    """The result of a run from its timeline, the marks and the frame log."""
    marks, timeline = hero.marks, hero.timeline
    result: dict[str, Any] = {}
    phases = {name: phase_numbers(a, b, log_data) for name, (a, b) in timeline.phases.items()}
    add_baseline(phases)
    for name, numbers in phases.items():
        result[name] = numbers
    result["phases"] = list(phases)
    t_play = timeline.when("play")
    if t_play is not None:
        result["start"] = start_numbers(marks, log_data, t_play)
    for name, playing in (("seek_playing", True), ("seek_paused", False)):
        t = timeline.when(name)
        if t is not None:
            result[name] = click_numbers(marks, log_data, t, playing)
    if case.state == "quality" and "quality" in result:
        result["quality"].update(quality_numbers(marks, timeline))
    if case.state == "stall" and t_play is not None:
        result["stall"] = stall_numbers(marks, t_play)
    if case.state == "sync":
        result.update(sync_numbers(marks, timeline, log_data))
    result["timeline"] = timeline_numbers(hero, log_data)
    result["marks"] = {
        name: len(marks.named(name)) for name in sorted({m.name for m in marks.marks})
    }
    result["problems"] = hero_problems(case, marks, page)
    if page is not None:
        result["page"] = page
    return result


# ----- The process -----


def hero_page_args(case: Case, marks_script: Path | None = None) -> list[str]:
    """The page's arguments: JavaScript, the marks (`marks_script` replaces
    `tools/player/gui-marks.js`: a diagnosis variant), the replay of the fixture
    and, for `stall`, the slow rule; then the URL."""
    args = [
        "--js",
        "--init-script",
        str(marks_script or paths.repo_root() / MARKS_SCRIPT),
        "--replay",
        str(paths.js_fixture_dir(FIXTURE)),
    ]
    if case.state == "stall":
        args += ["--replay-slow", STALL_RULE]
    return [*args, HERO_URL]


def run_hero(case: Case, options: Options) -> dict[str, Any]:
    """Runs one hero case once on a fresh Xvfb and a fresh swb. Returns its
    result (docs/testing.md "The hero in the GUI")."""
    if not paths.js_fixture_dir(FIXTURE).is_dir():
        raise FileNotFoundError(f"the fixture fixtures/js/{FIXTURE} is missing")
    case = with_seconds(case, options.seconds)
    seconds = case.seconds if case.seconds is not None else PHASE_S
    sound = options.audio == "pw-private"
    work = Path(tempfile.mkdtemp(prefix="media-gui-hero-", dir=options.tmp))
    work.chmod(0o700)
    result: dict[str, Any] = {"case": case.name, "audio": options.audio, "seconds": seconds}
    xvfb, display_name = start_xvfb()
    gui = None
    reader: LogReader | None = None
    display: XDisplay | None = None
    recorder: tuple[threading.Thread, threading.Event, Path] | None = None
    recording_problem: str | None = None
    reader_problem: str | None = None
    try:
        display = XDisplay(display_name)
        gui = start_swb(
            options, display_name, work, HERO_URL, hero_page_args(case, options.marks_script)
        )
        reader = LogReader(gui.stderr)
        reader.start()
        browser = None if sound else automation.Browser(automation.read_address(gui), gui)
        threading.Thread(target=drain, args=(gui.stdout,), daemon=True).start()
        window = display.wait_for_window(30.0)
        display.move_resize(window, 0, 0, *WINDOW)
        display.focus(window)  # Xvfb has no window manager to give the focus
        display.motion(0, 0)
        if sound and options.record_dir is not None and options.daemon_dir is not None:
            recorder = _start_recorder(options, case)
        hero = Hero(display, MarkLog(reader), gui.pid)
        if browser is not None and options.poll == "tool":
            hero.marks.poke = lambda: browser.call(
                "page.evaluate", expression=POLL_JS, timeoutMs=5_000
            )
            hero.marks.stop_poll = lambda: browser.call(
                "page.evaluate", expression=POLL_STOP_JS, timeoutMs=5_000
            )
        scenario_error = run_scenario(case, hero, seconds)
        page_state = _page_state(browser)
        gui_status = gui.poll()
        result["alive"] = int(gui_status is None)
    finally:
        recording_problem = finish_recording(recorder)
        if display is not None:
            display.close()
        if gui is not None:
            stop(gui)
            if reader is not None:
                reader_problem = finish_log(reader)
        stop(xvfb)
        shutil.rmtree(work, ignore_errors=True)
    hero.marks.calibrate()
    if options.log_dir is not None:
        options.log_dir.mkdir(parents=True, exist_ok=True)
        name = f"{case.name.replace(':', '-')}-{options.audio}-{time.strftime('%H%M%S')}.log"
        (options.log_dir / name).write_text("".join(reader.lines), encoding="utf-8")
    log_data = parse_log(reader.lines)
    result.update(analyze(case, hero, log_data, page_state))
    problems = result["problems"]
    if scenario_error is not None:
        problems.insert(0, scenario_error)
    problems += [p for p in (recording_problem, reader_problem) if p is not None]
    if hero.marks.malformed:
        problems.append(f"{hero.marks.malformed} malformed mark lines")
    if gui_status is not None:
        problems.append(f"swb exited with {gui_status}")
    problems += [line[-120:] for line in log_data.other if "Uncaught" in line]
    if sound and not log_data.streaming:
        problems.append("the audio output did not stream")
    if log_data.streaming:
        result["audio_streaming"] = log_data.streaming
    if recorder is not None and recording_problem is None:
        result["recording"] = _check_recording(recorder[2], hero, log_data)
    result["stderr_other"] = [
        line for line in log_data.other if "swbmark" not in line and "swbrect" not in line
    ][:5]
    return result


def run_scenario(case: Case, hero: Hero, seconds: float) -> str | None:
    """Runs the scenario of the case. Returns its error, or None: the page did not do what the
    scenario waits for (RuntimeError), X refused an event (XError), or anything else. The run
    then fails with that problem and the suite goes on with the other runs."""
    try:
        SCENARIOS[case.state](hero, seconds)
    except Exception as error:  # one run's failure must not stop the suite
        # A plain RuntimeError is the scenario's own wait that ran out; any other type (an
        # XError, which is a RuntimeError too, an OSError, a bug) names itself.
        text = str(error) if type(error) is RuntimeError else f"{type(error).__name__}: {error}"
        log.error("%s: %s", case.name, text)
        return text
    return None


RECORDER_JOIN_S = 10.0
READER_JOIN_S = 5.0


def finish_recording(
    recorder: tuple[threading.Thread, threading.Event, Path] | None,
    timeout_s: float = RECORDER_JOIN_S,
) -> str | None:
    """Stops the recorder and waits for it. Returns a problem when it did not finish (its WAV
    file may be unfinished: the caller does not read it)."""
    if recorder is None:
        return None
    thread, event, _path = recorder
    event.set()
    thread.join(timeout_s)
    return f"the recording did not finish in {timeout_s:g} s" if thread.is_alive() else None


def finish_log(reader: LogReader, timeout_s: float = READER_JOIN_S) -> str | None:
    """Waits for the reader of swb's standard error (swb has stopped, so the pipe is closed)
    before the log is parsed. Returns a problem when it did not finish."""
    reader.join(timeout_s)
    return f"the log reader did not finish in {timeout_s:g} s" if reader.is_alive() else None


def _start_recorder(options: Options, case: Case) -> tuple[threading.Thread, threading.Event, Path]:
    """Starts `pw-record` of the null sink's monitor (the private daemon's) in a thread."""
    assert options.record_dir is not None and options.daemon_dir is not None
    options.record_dir.mkdir(parents=True, exist_ok=True)
    out = options.record_dir / f"{case.name.replace(':', '-')}-{time.strftime('%H%M%S')}.wav"
    event = threading.Event()
    thread = threading.Thread(
        target=pw_private.record, args=(options.daemon_dir, out, 900.0, event), daemon=True
    )
    thread.start()
    return thread, event, out


def _check_recording(path: Path, hero: Hero, log_data: Log) -> dict[str, Any]:
    """The silent runs of the output's recording, and those near the
    actions. The recording's time 0 is placed so that its first sound is at the
    first `playing` mark after the play click (the sound starts with it, within
    about 100 ms)."""
    try:
        samples, rate = read_wav(path)
    except (OSError, ValueError) as error:
        return {"file": str(path), "error": str(error)}
    runs = silent_runs(samples, rate)
    first = first_sound_s(samples, rate)
    t_play = hero.timeline.when("play")
    playing = hero.marks.first_after("playing", t_play) if t_play is not None else None
    out: dict[str, Any] = {
        "file": str(path),
        "seconds": round(len(samples) / rate, 2),
        "first_sound_s": first,
        "silent_runs": len(runs),
        "longest_ms": max((length for _, length in runs), default=0.0),
        "runs": runs[:40],
    }
    if first is not None and playing is not None:
        t0 = hero.marks.at(playing) - first
        events = list(hero.timeline.actions)
        # The rendition switches themselves: a `resize` shows the new size.
        events += [
            (f"resize {m.data.get('w')}x{m.data.get('h')}", hero.marks.at(m))
            for m in hero.marks.named("resize")
        ]
        out["near_actions"] = gaps_near(runs, t0, events, 0.5)
    return out
