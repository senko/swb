"""Samples of the CPU time and the memory of a process, or of Chromium's process tree,
over a run (M16 step 1b, docs/testing.md "Live streams").

`ProcessSampler` reads `/proc/PID` every few seconds in a thread; `summarize` turns the
samples into the numbers of a budget: the CPU as a share of one core between a start
point and the end (the page's load and the burst are left out), and the resident memory
at the start point, at the end and at the peak. `summarize_tree` does the same for the
samples of Chromium's processes by type (`live_cpu.chromium_run`).
"""

import threading
import time
from typing import Any

from swbtools.procfs import process_cpu_s, status_kib, thread_cpu

INTERVAL_S = 5.0
"""The time between two samples."""
SKIP_S = 15.0
"""The seconds after the start that `summarize` leaves out by default: the page loads
and the burst arrives."""


class ProcessSampler:
    """Samples the CPU time, the resident memory and the CPU time by thread of a process
    every `interval` seconds in a thread, until `stop`."""

    def __init__(self, pid: int, interval: float = INTERVAL_S) -> None:
        self.pid = pid
        self.interval = interval
        self.samples: list[dict[str, Any]] = []
        self._done = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> "ProcessSampler":
        """Takes the first sample and starts the thread."""
        self._take()
        self._thread.start()
        return self

    def stop(self) -> None:
        """Stops the thread after a last sample."""
        self._done.set()
        self._thread.join(self.interval + 5)
        self._take()

    def _run(self) -> None:
        while not self._done.wait(self.interval):
            self._take()

    def _take(self) -> None:
        try:
            sample = {
                "t": time.monotonic(),
                "cpu": process_cpu_s(self.pid),
                "rss_kib": status_kib(self.pid, "VmRSS"),
                "peak_kib": status_kib(self.pid, "VmHWM"),
                "threads": thread_cpu(self.pid),
            }
        except (OSError, ValueError):  # the process has gone
            return
        self.samples.append(sample)


def _window(samples: list[dict[str, Any]], skip_s: float) -> tuple[dict[str, Any], float] | None:
    """The first sample at or after `skip_s` seconds from the start (the one before the
    last when there is none) and the seconds from it to the last sample."""
    if len(samples) < 2:
        return None
    t_first = samples[0]["t"]
    start = next((s for s in samples if s["t"] - t_first >= skip_s), samples[-2])
    seconds = samples[-1]["t"] - start["t"]
    return (start, seconds) if seconds > 0 else None


def summarize(
    samples: list[dict[str, Any]], skip_s: float = SKIP_S, top: int = 6
) -> dict[str, Any]:
    """The numbers of a run from the samples of `ProcessSampler` (`cpu` in seconds,
    `rss_kib`): the CPU as a share of one core (100 is one core) from the first sample at
    or after `skip_s` seconds to the last, the resident memory there and at the end, the
    peak, and the threads that used most CPU in that window."""
    window = _window(samples, skip_s)
    if window is None:
        return {"samples": len(samples)}
    start, seconds = window
    end = samples[-1]
    threads = {
        name: round(100 * (cpu - start.get("threads", {}).get(name, 0.0)) / seconds, 2)
        for name, cpu in end.get("threads", {}).items()
    }
    busiest = sorted(threads.items(), key=lambda item: -item[1])[:top]
    return {
        "samples": len(samples),
        "window_s": round(seconds, 1),
        "cpu_pct": round(100 * (end["cpu"] - start["cpu"]) / seconds, 2),
        "cpu_total_s": round(end["cpu"], 2),
        "rss_start_mib": round(start["rss_kib"] / 1024, 1),
        "rss_end_mib": round(end["rss_kib"] / 1024, 1),
        "rss_peak_mib": round(max(s["peak_kib"] for s in samples) / 1024, 1),
        "rss_series_mib": [round(s["rss_kib"] / 1024) for s in samples],
        "busiest_threads_pct": dict(busiest),
    }


def summarize_tree(samples: list[dict[str, Any]], skip_s: float = SKIP_S) -> dict[str, Any]:
    """The same for Chromium's process tree: each sample has `t`, `cpu` (seconds by process
    type) and `rss` (KiB by process type). The CPU and the memory are summed over all
    processes; the numbers by type are given too."""
    window = _window(samples, skip_s)
    if window is None:
        return {"samples": len(samples)}
    start, seconds = window
    end = samples[-1]
    by_type = {
        kind: round(100 * (cpu - start["cpu"].get(kind, 0.0)) / seconds, 2)
        for kind, cpu in end["cpu"].items()
    }
    totals = [sum(s["rss"].values()) for s in samples]
    return {
        "samples": len(samples),
        "window_s": round(seconds, 1),
        "cpu_pct": round(sum(by_type.values()), 2),
        "cpu_pct_by_type": by_type,
        "rss_start_mib": round(sum(start["rss"].values()) / 1024, 1),
        "rss_end_mib": round(sum(end["rss"].values()) / 1024, 1),
        "rss_peak_mib": round(max(totals) / 1024, 1),
        "rss_end_by_type_mib": {k: round(v / 1024) for k, v in end["rss"].items()},
        "rss_series_mib": [round(t / 1024) for t in totals],
    }
