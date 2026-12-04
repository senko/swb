"""Tests of the process samples (CPU and memory of a live run): the summaries of
synthetic samples, the sampler on a real process, and Chromium's tree summary."""

import os
import subprocess
import sys
import time
from pathlib import Path

import pytest

from swbtools.procsample import ProcessSampler, summarize, summarize_tree


def process_sample(t: float, cpu: float, rss_mib: int, peak_mib: int, **threads: float) -> dict:
    return {
        "t": t,
        "cpu": cpu,
        "rss_kib": rss_mib * 1024,
        "peak_kib": peak_mib * 1024,
        "threads": threads,
    }


def test_the_cpu_is_a_share_of_one_core_after_the_skipped_start() -> None:
    samples = [
        process_sample(0, 0.0, 50, 50, a=0.0, b=0.0),
        process_sample(5, 5.0, 80, 90, a=4.0, b=1.0),  # the start: all the CPU of 5 s
        process_sample(20, 5.6, 82, 90, a=4.3, b=1.3),
        process_sample(65, 7.4, 85, 95, a=5.8, b=1.6),
    ]
    out = summarize(samples, skip_s=15)  # the window starts at the sample of t=20
    assert out["window_s"] == 45.0
    assert out["cpu_pct"] == pytest.approx(100 * 1.8 / 45, abs=0.01)
    assert (out["rss_start_mib"], out["rss_end_mib"], out["rss_peak_mib"]) == (82, 85, 95)
    assert out["rss_series_mib"] == [50, 80, 82, 85]
    assert out["busiest_threads_pct"]["a"] == pytest.approx(100 * 1.5 / 45, abs=0.01)
    assert out["busiest_threads_pct"]["b"] == pytest.approx(100 * 0.3 / 45, abs=0.01)
    assert list(out["busiest_threads_pct"]) == ["a", "b"]  # the busiest first


def test_a_run_that_is_shorter_than_the_skip_uses_the_last_interval() -> None:
    samples = [process_sample(0, 0.0, 10, 10), process_sample(4, 2.0, 12, 12)]
    assert summarize(samples, skip_s=15)["cpu_pct"] == pytest.approx(50.0)
    assert summarize(samples[:1]) == {"samples": 1}
    assert summarize([]) == {"samples": 0}


def tree_sample(t: float, browser: float, renderer: float, rss: tuple[int, int]) -> dict:
    return {
        "t": t,
        "cpu": {"browser": browser, "renderer": renderer},
        "rss": {"browser": rss[0] * 1024, "renderer": rss[1] * 1024},
    }


def test_the_tree_sums_the_processes() -> None:
    samples = [
        tree_sample(0, 1.0, 1.0, (90, 200)),
        tree_sample(20, 1.5, 2.5, (92, 260)),
        tree_sample(80, 2.1, 4.9, (94, 300)),
    ]
    out = summarize_tree(samples, skip_s=15)
    assert out["window_s"] == 60.0
    assert out["cpu_pct_by_type"] == {
        "browser": pytest.approx(100 * 0.6 / 60, abs=0.01),
        "renderer": pytest.approx(100 * 2.4 / 60, abs=0.01),
    }
    assert out["cpu_pct"] == pytest.approx(100 * 3.0 / 60, abs=0.01)
    assert (out["rss_start_mib"], out["rss_end_mib"], out["rss_peak_mib"]) == (352, 394, 394)
    assert out["rss_end_by_type_mib"] == {"browser": 94, "renderer": 300}


def test_the_summary_has_the_pss_the_interval_cpu_and_the_memory_at_times() -> None:
    samples = [
        {**process_sample(0, 0.0, 50, 50), "pss_kib": 40 * 1024},
        {**process_sample(10, 1.0, 60, 60), "pss_kib": 45 * 1024},
        {**process_sample(20, 1.2, 70, 80), "pss_kib": 55 * 1024},
        {**process_sample(30, 3.2, 65, 80), "pss_kib": 50 * 1024},
    ]
    out = summarize(samples, skip_s=10, at_s=(15, 30, 600))
    assert out["cpu_series_pct"] == [10.0, 2.0, 20.0]  # the delta of each interval
    assert (out["pss_start_mib"], out["pss_end_mib"], out["pss_peak_mib"]) == (45, 50, 55)
    assert out["pss_series_mib"] == [40, 45, 55, 50]
    # The first sample at or after each time; a time after the run has the explicit
    # value `None` (a run shorter than the mark), not a missing key.
    assert out["at"] == {
        "15": {"rss_mib": 70.0, "pss_mib": 55.0},
        "30": {"rss_mib": 65.0, "pss_mib": 50.0},
        "600": None,
    }
    assert "at" not in summarize(samples, skip_s=10)  # no times asked
    old = summarize([process_sample(0, 0.0, 10, 10), process_sample(4, 2.0, 12, 12)])
    assert "pss_end_mib" not in old and old["cpu_series_pct"] == [50.0]  # samples without PSS


def proc(kind: str, cpu: float, rss_mib: int, pss_mib: int) -> dict:
    return {"type": kind, "cpu": cpu, "rss_kib": rss_mib * 1024, "pss_kib": pss_mib * 1024}


def test_the_tree_has_the_pss_and_the_cpu_of_each_process() -> None:
    def sample(t: float, procs: dict) -> dict:
        kinds = {p["type"] for p in procs.values()}
        return {
            "t": t,
            "cpu": {k: sum(p["cpu"] for p in procs.values() if p["type"] == k) for k in kinds},
            "rss": {k: sum(p["rss_kib"] for p in procs.values() if p["type"] == k) for k in kinds},
            "procs": procs,
        }

    samples = [
        sample(0, {"1": proc("browser", 1.0, 90, 60), "2": proc("renderer", 1.0, 200, 120)}),
        sample(20, {"1": proc("browser", 1.5, 92, 61), "2": proc("renderer", 2.0, 260, 150)}),
        # The process 2 ends after the sample at 20; 3 starts (its CPU counts from its next one).
        sample(40, {"1": proc("browser", 2.5, 94, 62), "3": proc("gpu", 0.5, 100, 70)}),
        sample(60, {"1": proc("browser", 3.0, 94, 62), "3": proc("gpu", 2.5, 110, 72)}),
    ]
    out = summarize_tree(samples, skip_s=15, at_s=(20, 60, 99))
    assert out["window_s"] == 40.0  # from the sample at 20
    assert out["pss_series_mib"] == [180, 211, 132, 134]
    assert (out["pss_start_mib"], out["pss_end_mib"], out["pss_peak_mib"]) == (211, 134, 211)
    # Per interval: only the processes that both samples have.
    assert out["cpu_series_pct"] == [7.5, 5.0, 12.5]  # (0.5+1.0)/20, 1.0/20, (0.5+2.0)/20
    # Per process, from the sample at 20: browser 1.5 s, gpu 2.0 s since it appeared at 40.
    assert out["cpu_pct_by_process"] == {"1": ["browser", 3.75], "3": ["gpu", 5.0]}
    assert out["cpu_pct_procs"] == pytest.approx(8.75)
    assert out["procs_end"] == 2
    assert out["at"]["20"] == {"rss_mib": 260.0 + 92.0, "pss_mib": 211.0}
    assert out["at"]["60"]["pss_mib"] == 134.0 and out["at"]["99"] is None
    # Samples without a table of processes keep the old summary.
    plain = summarize_tree([tree_sample(0, 1, 1, (90, 200)), tree_sample(20, 2, 3, (91, 210))])
    assert "pss_series_mib" not in plain and "cpu_pct_by_process" not in plain


def test_the_pss_of_a_process_is_read_from_smaps_rollup() -> None:
    from swbtools.procfs import pss_kib

    value = pss_kib(os.getpid())
    assert value is not None and 0 < value <= process_rss_kib()
    assert pss_kib(2**22 + 12345) is None  # no such process: not 0


def test_a_sample_without_a_readable_pss_is_left_out_of_the_series_and_the_peak() -> None:
    samples = [
        {**process_sample(0, 0.0, 50, 50), "pss_kib": 40 * 1024},
        {**process_sample(10, 1.0, 60, 60), "pss_kib": None},  # unreadable
        {**process_sample(20, 1.2, 70, 80), "pss_kib": 55 * 1024},
        {**process_sample(30, 3.2, 65, 80), "pss_kib": None},
    ]
    out = summarize(samples, skip_s=10, at_s=(10, 30))
    # No 0 point: the series and the peak have only the readable samples; the end is the
    # last readable one, the start the first readable one from the window start (t = 10).
    assert out["pss_series_mib"] == [40, 55]
    assert (out["pss_start_mib"], out["pss_end_mib"], out["pss_peak_mib"]) == (55, 55, 55)
    assert out["at"]["10"] == {"rss_mib": 60.0, "pss_mib": None}
    assert out["at"]["30"] == {"rss_mib": 65.0, "pss_mib": None}
    none = summarize([{**s, "pss_kib": None} for s in samples], skip_s=10)
    assert "pss_peak_mib" not in none and none["cpu_pct"] > 0
    # A tree sample with one unreadable process has no PSS total (the sum would be low).
    tree = [
        {"t": 0.0, "cpu": {"b": 1.0}, "rss": {"b": 2048}, "procs": {"1": proc("b", 1.0, 2, 2)}},
        {
            "t": 20.0,
            "cpu": {"b": 2.0},
            "rss": {"b": 2048},
            "procs": {"1": {**proc("b", 2.0, 2, 2), "pss_kib": None}},
        },
        {"t": 40.0, "cpu": {"b": 3.0}, "rss": {"b": 2048}, "procs": {"1": proc("b", 3.0, 2, 3)}},
    ]
    out = summarize_tree(tree, skip_s=0)
    assert out["pss_series_mib"] == [2, 3] and out["pss_peak_mib"] == 3.0


def process_rss_kib() -> int:
    from swbtools.procfs import status_kib

    return status_kib(os.getpid(), "VmRSS")


def test_the_sampler_reads_a_running_process() -> None:
    """A child that burns CPU for a moment: the sampler sees CPU time and memory."""
    code = "import time\nt = time.monotonic()\nwhile time.monotonic() - t < 1.0:\n    pass"
    child = subprocess.Popen([sys.executable, "-I", "-c", code])
    sampler = ProcessSampler(child.pid, interval=0.2).start()
    child.wait()
    sampler.stop()
    assert len(sampler.samples) >= 3
    assert max(s["pss_kib"] for s in sampler.samples) > 1000
    cpu = [s["cpu"] for s in sampler.samples]
    assert cpu == sorted(cpu) and cpu[-1] >= 0.5
    assert max(s["rss_kib"] for s in sampler.samples) > 1000


def test_a_sampler_of_a_missing_process_has_no_samples() -> None:
    child = subprocess.Popen([sys.executable, "-I", "-c", "pass"])
    child.wait()
    deadline = time.monotonic() + 5
    while Path(f"/proc/{child.pid}").exists() and time.monotonic() < deadline:
        time.sleep(0.01)
    sampler = ProcessSampler(child.pid, interval=0.05).start()
    sampler.stop()
    assert sampler.samples == []
    assert summarize(sampler.samples) == {"samples": 0}
