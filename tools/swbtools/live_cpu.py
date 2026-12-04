"""Chromium's CPU and memory on a live audio stream (M16 step 1b, docs/testing.md "Live
streams"): `chromium_run` plays the page of `live_audio.page_html` against the live server
(muted: the headless shell has `--mute-audio`), samples the CPU time and the resident
memory of all of Chromium's processes (CDP `SystemInfo.getProcessInfo`,
`/proc/PID/status`, `/proc/PID/smaps_rollup`; `process_table`) before the click (the idle
page) and during the run, and gives the time from the click to the first `playing` through
the analysis of the page's marks. The numbers are those of `procsample.summarize_tree`
(resident memory, PSS, the CPU of the tree and of each process); swb's come from
`procsample.ProcessSampler`.
"""

import asyncio
import json
import logging
import time
from pathlib import Path
from typing import Any

from swbtools import browser, live_audio
from swbtools.live_stream import LiveServer, Plan, Recording
from swbtools.procfs import pss_kib, status_kib
from swbtools.procsample import AT_S, INTERVAL_S, summarize_tree

log = logging.getLogger(__name__)


async def chromium_run(
    recording: Recording,
    plan: Plan,
    seconds: float,
    work: Path,
    idle_s: float = 20.0,
    interval: float = INTERVAL_S,
    url: str | None = None,
) -> dict[str, Any]:
    """Plays the page of `live_audio.page_html` in Chromium against the live server for
    `seconds` after a click and measures the process tree: the CPU and the memory of the
    idle page for `idle_s` seconds before the click, then every `interval` seconds during
    the run. The result has the analysis of the marks (`live_audio.analyze`), the idle and
    the playing numbers, and the server's view. `url` replaces the local server (network;
    only when the notes allow it)."""
    work.mkdir(parents=True, exist_ok=True)
    server = None if url is not None else LiveServer(recording, plan).start()
    result: dict[str, Any] = {"seconds": seconds, "plan": plan.__dict__}
    try:
        stream = url if url is not None else server.url  # type: ignore[union-attr]
        page_file = work / "live-chromium.html"
        page_file.write_text(live_audio.page_html(stream, click=True), encoding="utf-8")
        # Offline when the local server serves the stream; a `url` is the real network.
        async with browser.session((400, 200), False, javascript=True, offline=url is None) as (
            chromium,
            _,
            page,
        ):
            await page.goto(page_file.as_uri(), wait_until="load")
            cdp = await chromium.new_browser_cdp_session()
            idle = await sample_tree(cdp, idle_s, interval)
            await page.mouse.click(40, 20)  # the button: the user's activation
            started = time.monotonic()
            playing = await sample_tree(cdp, seconds, interval)
            result["wall_s"] = round(time.monotonic() - started, 1)
            marks = live_audio.read_marks(await page.evaluate("JSON.stringify(window.__m)"))
    finally:
        if server is not None:
            server.stop()
    (work / "live-chromium.marks.json").write_text(json.dumps(marks), encoding="utf-8")
    result.update(live_audio.analyze(marks, seconds))
    result["idle"] = summarize_tree(idle, skip_s=min(5.0, idle_s / 2))
    result["playing"] = summarize_tree(playing, at_s=AT_S)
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
    return result


async def process_table(cdp: Any) -> dict[str, dict[str, Any]]:
    """The processes of Chromium by id (a string): `type`, `cpu` (seconds, cumulative, from
    CDP `SystemInfo.getProcessInfo`), `rss_kib` (`VmRSS`) and `pss_kib` (`Pss` of
    `smaps_rollup`; `None` when it cannot be read: the process has gone). One CDP call, so
    the numbers of a sample belong together."""
    info = await cdp.send("SystemInfo.getProcessInfo")
    table: dict[str, dict[str, Any]] = {}
    for process in info["processInfo"]:
        pid = int(process["id"])
        table[str(pid)] = {
            "type": process["type"],
            "cpu": float(process["cpuTime"]),
            "rss_kib": status_kib(pid, "VmRSS"),
            "pss_kib": pss_kib(pid),
        }
    return table


async def sample_tree(cdp: Any, seconds: float, interval: float) -> list[dict[str, Any]]:
    """Samples the CPU time and the resident memory of Chromium's processes by type every
    `interval` seconds for `seconds`: dicts for `summarize_tree`."""
    samples = []
    end = time.monotonic() + seconds
    while True:
        procs = await process_table(cdp)
        cpu: dict[str, float] = {}
        rss: dict[str, int] = {}
        for proc in procs.values():
            cpu[proc["type"]] = cpu.get(proc["type"], 0.0) + proc["cpu"]
            rss[proc["type"]] = rss.get(proc["type"], 0) + proc["rss_kib"]
        samples.append({"t": time.monotonic(), "cpu": cpu, "rss": rss, "procs": procs})
        remaining = end - time.monotonic()
        if remaining <= 0:
            return samples
        await asyncio.sleep(min(interval, remaining))
