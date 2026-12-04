"""Chromium's budgets while the hero of videojs.org plays (M15 step 1a,
docs/player-diagnosis.md section "Budgets").

Replays `fixtures/js/videojs-player` in Chromium at 1280 x 720 with JavaScript
on (every request is answered from the fixture, the stream comes at once),
with the player log of `player-log.js` (option `frames`), and measures:

- the time from the navigation to `loadedmetadata`, `loadeddata` and `canplay`
  (a paused video presents no frame in the headless shell: its first
  `requestVideoFrameCallback` comes after `play()`, so the first picture is
  the poster);
- the time from the click on play to `playing` and to the first presented
  frame after it (`requestVideoFrameCallback`);
- four phases of `--seconds` each (as `swbtools media-cpu`: CPU by process
  type as a share of one core, resident memory of the processes, media time
  against wall time, `getVideoPlaybackQuality()` frames and dropped frames):
  loaded (the page before play: its own animations and timers), playing
  (after a warm-up), paused and ended;
- the time of two seeks (a click on the timeline while playing and while
  paused): from the click to `seeked` and to the first presented frame.

Run it from the repository root:
`uv run --project tools python tools/player/player_budget.py --runs 3`.
Chromium runs with `--mute-audio` (Playwright's default); nothing plays
aloud.
"""

import argparse
import asyncio
import json
import statistics
import sys
from pathlib import Path
from typing import Any

from swbtools import browser, paths
from swbtools.manifest import Fixture
from swbtools.media_cpu import cpu_seconds, measure_phase
from swbtools.pages import read_meta
from swbtools.reference import parse_captured
from swbtools.replay import join_init_scripts
from swbtools.routing import Replayer

HERE = Path(__file__).resolve().parent
EVENT_TIMEOUT_MS = 30_000

# The geometry of the hero at 1280 x 720 is read from the page; the time
# slider and the play button are found by their classes.
PLAY = ".media-play-button:visible >> nth=0"
SLIDER = ".media-time-slider"


async def _log(page: Any) -> list[dict[str, Any]]:
    return json.loads(await page.evaluate("JSON.stringify(window.__plog)"))


def _first(log: list[dict[str, Any]], kind: str, since: float = 0.0, **match: Any) -> float | None:
    """The time of the first entry of `kind` after `since` whose fields equal
    `match`."""
    for entry in log:
        if (
            entry["k"] == kind
            and entry["t"] >= since
            and all(entry.get(k) == v for k, v in match.items())
        ):
            return entry["t"]
    return None


async def _wait_for(page: Any, kind: str, since: float, **match: Any) -> float:
    """Waits until the log has an entry (see `_first`); returns its time."""
    deadline = EVENT_TIMEOUT_MS / 100
    for _ in range(int(deadline)):
        found = _first(await _log(page), kind, since, **match)
        if found is not None:
            return found
        await page.wait_for_timeout(100)
    raise TimeoutError(f"no {kind} {match} in {EVENT_TIMEOUT_MS} ms")


async def _click_time(page: Any, target: Any) -> float:
    """Clicks (the mouse moves there first) and returns the page time of the
    `click` event in the log."""
    before = await page.evaluate("performance.now()")
    if isinstance(target, str):
        await page.locator(target).first.click()
    else:
        await page.mouse.click(*target)
    return await _wait_for(page, "input", before, ev="click")


async def measure_once(viewport: tuple[int, int], seconds: float) -> dict[str, Any]:
    directory = paths.js_fixture_dir("videojs-player")
    meta = read_meta(directory)
    replayer = Replayer(Fixture(directory))
    init = join_init_scripts(
        ["window.__PLAYER_OPTS = {frames: true}"], (HERE / "player-log.js").read_text("utf-8")
    )
    result: dict[str, Any] = {"window": list(viewport)}
    async with browser.session(
        viewport, False, javascript=True, start_time=parse_captured(meta.captured), offline=True
    ) as (chromium, context, page):
        await replayer.attach(context, page)
        await context.add_init_script(script=init)
        await page.goto(meta.url, wait_until="load", timeout=60_000)
        canplay = await _wait_for(page, "media-ev", 0, ev="canplay")
        log = await _log(page)
        result["navigation_to_ms"] = {
            "loadedmetadata": _first(log, "media-ev", ev="loadedmetadata"),
            "loadeddata": _first(log, "media-ev", ev="loadeddata"),
            "canplay": canplay,
        }
        await page.wait_for_timeout(1500)  # the page settles, as in a replay
        await page.evaluate("window.v = document.querySelector('video')")
        cdp = await chromium.new_browser_cdp_session()
        result["loaded"] = await measure_phase(page, cdp, seconds)  # before play: the page alone
        await page.mouse.move(640, 300)  # the controls show on a pointer move
        await page.wait_for_timeout(300)
        click = await _click_time(page, PLAY)
        playing = await _wait_for(page, "media-ev", click, ev="playing")
        first = await _wait_for(page, "frame", click, after="playing")
        result["play_ms"] = {"click_to_playing": playing - click, "click_to_frame": first - click}
        await page.wait_for_timeout(3000)  # warm-up
        result["playing"] = await measure_phase(page, cdp, seconds)
        result["playing"]["video"] = await page.evaluate("v.videoWidth + 'x' + v.videoHeight")
        # A seek by a click on the timeline while playing.
        box = await page.locator(SLIDER).first.bounding_box()
        x, y = box["x"] + box["width"] * 0.3, box["y"] + box["height"] / 2
        click = await _click_time(page, (x, y))
        seeked = await _wait_for(page, "media-ev", click, ev="seeked")
        frame = await _wait_for(page, "frame", seeked, after="seeked")
        result["seek_playing_ms"] = {
            "click_to_seeked": seeked - click,
            "click_to_frame": frame - click,
        }
        await page.wait_for_timeout(1500)
        await page.mouse.move(640, 300)
        await page.wait_for_timeout(300)
        click = await _click_time(page, PLAY)  # pause
        await page.wait_for_timeout(1500)
        result["paused"] = await measure_phase(page, cdp, seconds)
        x = box["x"] + box["width"] * 0.6
        click = await _click_time(page, (x, y))
        seeked = await _wait_for(page, "media-ev", click, ev="seeked")
        # No frame callback while paused (see the module comment): `seeked` only.
        result["seek_paused_ms"] = {"click_to_seeked": seeked - click}
        await page.evaluate("(() => { v.currentTime = v.duration - 0.05; v.play(); })()")
        await page.evaluate(
            "new Promise(r => v.ended ? r() : v.addEventListener('ended', r, {once: true}))"
        )
        await page.wait_for_timeout(1500)
        result["ended"] = await measure_phase(page, cdp, seconds)
        final = await _log(page)
        result["resize_events"] = sum(
            1 for e in final if e["k"] == "media-ev" and e.get("ev") == "resize"
        )
        cpu, _ = await cpu_seconds(cdp)
        result["process_types"] = sorted(cpu)
        result["missing"] = sorted(set(replayer.missing))
    return result


def _median(values: list[float]) -> float:
    return round(statistics.median(values), 1)


def summary(runs: list[dict[str, Any]]) -> dict[str, Any]:
    """The median of each number over the runs, and the worst for the CPU."""
    out: dict[str, Any] = {}
    for phase in ("loaded", "playing", "paused", "ended"):
        out[phase] = {
            "cpu_total_median": _median([r[phase]["cpu_total"] for r in runs]),
            "cpu_total_max": max(r[phase]["cpu_total"] for r in runs),
            "rss_total_mib_median": _median([r[phase]["rss_total_mib"] for r in runs]),
            "rss_total_mib_max": max(r[phase]["rss_total_mib"] for r in runs),
            "frames": [r[phase]["frames"] for r in runs],
            "dropped": [r[phase]["dropped"] for r in runs],
        }
    out["playing"]["by_type"] = {
        kind: _median([r["playing"]["cpu_percent_of_one_core"].get(kind, 0.0) for r in runs])
        for kind in sorted({k for r in runs for k in r["playing"]["cpu_percent_of_one_core"]})
    }
    out["playing"]["video"] = [r["playing"]["video"] for r in runs]
    for key in ("navigation_to_ms", "play_ms", "seek_playing_ms", "seek_paused_ms"):
        out[key] = {name: _median([r[key][name] for r in runs]) for name in runs[0][key]}
        out[key + "_max"] = {
            name: round(max(r[key][name] for r in runs), 1) for name in runs[0][key]
        }
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--seconds", type=float, default=20.0, help="length of each phase")
    parser.add_argument("--window", default="1280x720")
    parser.add_argument("--out", type=Path, default=Path("out/player-budget.json"))
    args = parser.parse_args()
    width, height = (int(v) for v in args.window.split("x"))
    runs = []
    for number in range(args.runs):
        run = asyncio.run(measure_once((width, height), args.seconds))
        print(f"run {number + 1}: {json.dumps(run)}", file=sys.stderr)
        runs.append(run)
    report = {"runs": runs, "summary": summary(runs)}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=1) + "\n", encoding="utf-8")
    print(json.dumps(report["summary"], indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
