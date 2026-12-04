"""Test of the Chromium run of the live budgets: a short run against the local live
server (Chromium, no network)."""

import asyncio
from pathlib import Path

from swbtools import paths
from swbtools.live_cpu import chromium_run
from swbtools.live_stream import Plan, file_recording


def test_chromium_plays_a_live_stream_and_the_run_measures_it(tmp_path: Path) -> None:
    stream = paths.repo_root() / "fixtures" / "media" / "live-mp3.mp3"
    recording = file_recording(stream, burst_s=5.0, bit_rate=12000.0)
    result = asyncio.run(
        chromium_run(recording, Plan(loop=True), 6.0, tmp_path, idle_s=2.0, interval=1.0)
    )
    assert result["first_event_ms"]["playing"] < 3000
    assert result["stall_count"] == 0 and 0.95 < result["ct_rate"] < 1.05
    assert result["duration"] == "Infinity"
    playing = result["playing"]
    assert playing["samples"] >= 5 and playing["rss_end_mib"] > 50
    assert set(playing["cpu_pct_by_type"]) >= {"browser", "renderer"}
    # M16 step 3c: the proportional set size (below the resident size: shared pages count
    # once over the processes) and the CPU of each process, from one table per sample.
    assert 50 < playing["pss_end_mib"] <= playing["rss_end_mib"]
    assert {kind for kind, _ in playing["cpu_pct_by_process"].values()} >= {"browser", "renderer"}
    assert len(playing["cpu_series_pct"]) == playing["samples"] - 1
    assert playing["procs_end"] >= 2
    assert result["idle"]["rss_end_mib"] > 50
    assert (
        result["server"][0]["closed_by"] in ("client", "stop") and not result["server"][0]["late"]
    )
    assert (tmp_path / "live-chromium.marks.json").is_file()
