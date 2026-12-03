"""Tests of the process samples (CPU and memory of a live run): the summaries of
synthetic samples, the sampler on a real process, and Chromium's tree summary."""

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


def test_the_sampler_reads_a_running_process() -> None:
    """A child that burns CPU for a moment: the sampler sees CPU time and memory."""
    code = "import time\nt = time.monotonic()\nwhile time.monotonic() - t < 1.0:\n    pass"
    child = subprocess.Popen([sys.executable, "-I", "-c", code])
    sampler = ProcessSampler(child.pid, interval=0.2).start()
    child.wait()
    sampler.stop()
    assert len(sampler.samples) >= 3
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
