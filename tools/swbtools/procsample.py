"""Samples of the CPU time and the memory of a process, or of Chromium's process tree,
over a run (M16 step 1b, docs/testing.md "Live streams").

`ProcessSampler` reads `/proc/PID` every few seconds in a thread; `summarize` turns the
samples into the numbers of a budget: the CPU as a share of one core between a start
point and the end (the page's load and the burst are left out), and the resident memory
at the start point, at the end and at the peak. `summarize_tree` does the same for the
samples of Chromium's processes by type (`live_cpu.chromium_run`).

M16 step 3c (works item 5): every sample also has the proportional set size (`Pss`, from
`/proc/PID/smaps_rollup`), which counts a page that processes share once over all of them,
so the sum over Chromium's process tree is not inflated by shared pages. `summarize` and
`summarize_tree` add the PSS like the resident memory, the CPU of each interval as a share
of one core (`cpu_series_pct`: the delta between two samples over their time), and, with
`at_s`, the memory at given times after the first sample (for example 600 and 1,800
seconds). A tree sample has `procs`, the table of the processes by id; the CPU of each
process is then a delta between its own samples (`cpu_pct_by_process`), so a process that
starts or ends during the run counts for the time it lived.
"""

import threading
import time
from collections.abc import Sequence
from typing import Any

from swbtools.procfs import process_cpu_s, pss_kib, status_kib, thread_cpu

INTERVAL_S = 5.0
"""The time between two samples."""
AT_S = (600.0, 1800.0)
"""The times (seconds after the first sample) at which the budget runs of works item 5 read
the memory: 10 and 30 minutes."""
SKIP_S = 15.0
"""The seconds after the start that `summarize` leaves out by default: the page loads
and the burst arrives."""


def snapshot(pid: int) -> dict[str, float | None]:
    """The resident memory and the PSS of a process now, in MiB: one reading outside a
    `ProcessSampler`, for example before the click of a run. `pss_mib` is `None` when it
    cannot be read; a process that has gone gives `rss_mib` 0.0 and `pss_mib` `None`."""
    pss = pss_kib(pid)
    return {
        "rss_mib": round(status_kib(pid, "VmRSS") / 1024, 1),
        "pss_mib": None if pss is None else round(pss / 1024, 1),
    }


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
                "pss_kib": pss_kib(self.pid),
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
    samples: list[dict[str, Any]],
    skip_s: float = SKIP_S,
    top: int = 6,
    at_s: Sequence[float] = (),
) -> dict[str, Any]:
    """The numbers of a run from the samples of `ProcessSampler` (`cpu` in seconds,
    `rss_kib`, `pss_kib`): the CPU as a share of one core (100 is one core) from the first
    sample at or after `skip_s` seconds to the last, the CPU of each interval, the resident
    memory and the PSS there and at the end, the peaks, the memory at the times `at_s`
    (seconds after the first sample), and the threads that used most CPU in that window."""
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
    out = {
        "samples": len(samples),
        "window_s": round(seconds, 1),
        "cpu_pct": round(100 * (end["cpu"] - start["cpu"]) / seconds, 2),
        "cpu_total_s": round(end["cpu"], 2),
        "cpu_series_pct": _deltas(samples, [s["cpu"] for s in samples]),
        "rss_start_mib": round(start["rss_kib"] / 1024, 1),
        "rss_end_mib": round(end["rss_kib"] / 1024, 1),
        "rss_peak_mib": round(max(s["peak_kib"] for s in samples) / 1024, 1),
        "rss_series_mib": [round(s["rss_kib"] / 1024) for s in samples],
        "busiest_threads_pct": dict(busiest),
    }
    if "pss_kib" in end:
        out.update(_pss(samples, start, [s["pss_kib"] for s in samples]))
    at = _at(samples, at_s, "rss_kib", "pss_kib" if "pss_kib" in end else None)
    if at:
        out["at"] = at
    return out


def _deltas(samples: list[dict[str, Any]], cpu: Sequence[float]) -> list[float]:
    """The CPU of each interval between two samples as a share of one core: the delta of
    `cpu` (one number per sample, seconds) over the time between the samples."""
    out = []
    for i in range(1, len(samples)):
        dt = samples[i]["t"] - samples[i - 1]["t"]
        out.append(round(100 * (cpu[i] - cpu[i - 1]) / dt, 2) if dt > 0 else 0.0)
    return out


def _pss(
    samples: list[dict[str, Any]], start: dict[str, Any], kib: Sequence[int | None]
) -> dict[str, Any]:
    """The `pss_*` numbers of the summaries: at the start of the window, at the end, the
    peak over the samples and the series, in MiB (`kib`: one number per sample, `None` for a
    sample whose PSS could not be read). Such samples are left out of the series and the
    peak; the start is the first readable sample from the window start, the end the last
    readable one. No readable sample: no `pss_*` numbers."""
    known = [(i, v) for i, v in enumerate(kib) if v is not None]
    if not known:
        return {}
    first = samples.index(start)
    start_kib = next((v for i, v in known if i >= first), known[-1][1])
    return {
        "pss_start_mib": round(start_kib / 1024, 1),
        "pss_end_mib": round(known[-1][1] / 1024, 1),
        "pss_peak_mib": round(max(v for _, v in known) / 1024, 1),
        "pss_series_mib": [round(v / 1024) for _, v in known],
    }


def _at(
    samples: list[dict[str, Any]], at_s: Sequence[float], rss_key: str, pss_key: str | None
) -> dict[str, dict[str, float | None] | None]:
    """The memory at each time of `at_s` (seconds after the first sample) from the first
    sample at or after it. A time that the run did not reach has the explicit value `None`
    (the report shows `null` for the mark, so that a run shorter than a mark is not mistaken
    for a missing field); a PSS that could not be read is `None` in its row. `rss_key` and
    `pss_key` name the sample fields (KiB; a number, or a table of the processes that is
    summed; `None` for an unreadable PSS)."""

    def value(sample: dict[str, Any], key: str) -> float | None:
        v = sample[key]
        if v is None:
            return None
        return float(sum(v.values()) if isinstance(v, dict) else v)

    def mib(v: float | None) -> float | None:
        return None if v is None else round(v / 1024, 1)

    t_first = samples[0]["t"]
    out: dict[str, dict[str, float | None] | None] = {}
    for seconds in at_s:
        sample = next((s for s in samples if s["t"] - t_first >= seconds), None)
        if sample is None:
            out[f"{seconds:g}"] = None
            continue
        row = {"rss_mib": mib(value(sample, rss_key))}
        if pss_key is not None:
            row["pss_mib"] = mib(value(sample, pss_key))
        out[f"{seconds:g}"] = row
    return out


def _tree_pss(sample: dict[str, Any]) -> int | None:
    """The PSS of the processes of a tree sample, KiB; `None` when a process has no readable
    PSS (the sum would be too low) or the sample has no processes."""
    values = [p.get("pss_kib") for p in sample.get("procs", {}).values()]
    if not values or any(v is None for v in values):
        return None
    return sum(values)


def _tree_process_cpu(samples: list[dict[str, Any]], start: dict[str, Any]) -> dict[str, float]:
    """The CPU of each process of a tree from `start` to the last sample, in seconds, as a
    sum of the deltas between the samples of the same process (a process that appears
    after `start` counts from its first sample; one that ends counts up to its last)."""
    out: dict[str, float] = {}
    previous = start.get("procs", {})
    for sample in samples[samples.index(start) + 1 :]:
        current = sample.get("procs", {})
        for pid, proc in current.items():
            before = previous.get(pid)
            if before is not None:
                out[pid] = out.get(pid, 0.0) + max(0.0, proc["cpu"] - before["cpu"])
        previous = current
    return out


def summarize_tree(
    samples: list[dict[str, Any]], skip_s: float = SKIP_S, at_s: Sequence[float] = ()
) -> dict[str, Any]:
    """The same for Chromium's process tree: each sample has `t`, `cpu` (seconds by process
    type) and `rss` (KiB by process type), and may have `procs` (`{id: {"type", "cpu",
    "rss_kib", "pss_kib"}}`, `live_cpu.process_table`). The CPU and the memory are summed
    over all processes; the numbers by type are given too. With `procs` the summary adds the
    PSS (`pss_*`, summed over the processes of each sample), the CPU of each interval of the
    whole tree (`cpu_series_pct`) and of each process (`cpu_pct_by_process`, by id, with the
    type: `[type, pct]`)."""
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
    out = {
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
    if any(s.get("procs") for s in samples):
        out.update(_pss(samples, start, [_tree_pss(s) for s in samples]))
        out["cpu_series_pct"] = _tree_series(samples)
        deltas = _tree_process_cpu(samples, start)
        kinds = {pid: p["type"] for s in samples for pid, p in s.get("procs", {}).items()}
        out["cpu_pct_by_process"] = {
            pid: [kinds[pid], round(100 * cpu / seconds, 2)] for pid, cpu in deltas.items()
        }
        out["cpu_pct_procs"] = round(sum(100 * c for c in deltas.values()) / seconds, 2)
        out["procs_end"] = len(end.get("procs", {}))
    has_pss = any(s.get("procs") for s in samples)
    view = [{**s, "pss": _tree_pss(s)} for s in samples]
    at = _at(view, at_s, "rss", "pss" if has_pss else None)
    if at:
        out["at"] = at
    return out


def _tree_series(samples: list[dict[str, Any]]) -> list[float]:
    """The CPU of each interval of a tree as a share of one core: the sum of the deltas of
    the processes that the two samples have both."""
    out = []
    for i in range(1, len(samples)):
        before = samples[i - 1].get("procs", {})
        dt = samples[i]["t"] - samples[i - 1]["t"]
        used = sum(
            max(0.0, p["cpu"] - before[pid]["cpu"])
            for pid, p in samples[i].get("procs", {}).items()
            if pid in before
        )
        out.append(round(100 * used / dt, 2) if dt > 0 else 0.0)
    return out
