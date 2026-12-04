"""The Chromium data for the test of the 1.fm station page (M16 step 3c, works item 1; `fixtures/js/
onefm-chilloutlounge`; the test is `crates/automation/tests/onefm.rs`). Run from the repository
root:

    uv --directory tools run python onefm_records.py records [--runs 3] [--work DIR]
        [--out FILE] [--recording FILE]

`records` serves a stream on a local port (the committed test stream `fixtures/media/live-mp3.mp3`
as a live stream: 60 s of audio in the burst, so that the whole file arrives at once, as in the
test), runs `swbtools replay onefm-chilloutlounge` in Chromium `--runs` times with the stream
routed to the server (`--live-route`; Chromium offline otherwise), `tools/probes/onefm-states.js`
as the init script and the groups of `tools/probes/onefm-steps.json` (a click on play, stop, play
again, stop again), and writes `crates/automation/tests/data/onefm-chromium.json`:

- `view`: the first view's landmarks (`window.__ofm.view()`: title, element count, the hero's state,
  rectangles), equal in all runs;
- `phases`: per phase the events of the hero and of the media elements in order, each with the
  least and the greatest time in ms after the click over the runs (the sequences must be equal);
- `pixels`: `[x, y, r, g, b]` points of the screenshots of the first run (the first view, and the
  state after the click on play, with the hero's stop icon and the player bar), whose 7 x 7 square
  is one color.

The data come from `swbtools replay` of the fixture; the test compares swb's run of the same steps
(docs/testing.md "Live streams in swb").
"""

import argparse
import json
import sys
import tempfile
from pathlib import Path
from typing import Any

from PIL import Image

from swbtools import live_stream
from swbtools.replay import replay_command

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = "onefm-chilloutlounge"
STEPS = ROOT / "tools" / "probes" / "onefm-steps.json"
SCRIPT = ROOT / "tools" / "probes" / "onefm-states.js"
STREAM = ROOT / "fixtures" / "media" / "live-mp3.mp3"
DATA = ROOT / "crates" / "automation" / "tests" / "data" / "onefm-chromium.json"
ROUTE = r"strm\d+\.1\.fm/="

FLAT_RADIUS = 3
"""The half size of the square around a point that must be one color."""
FLAT_LEVELS = 2
"""The most that a channel may differ inside that square."""


def parse_record(record: Any) -> dict[str, Any]:
    """A record of `swbtools replay` (the JSON text of `window.__ofm.dump()` or its value)."""
    return json.loads(record) if isinstance(record, str) else record


def reduce_runs(runs: list[list[Any]]) -> dict[str, Any]:
    """The data of the runs (each the list of records of one replay: after the load and after
    each group). Raises `ValueError` when the first views or the event sequences of a phase
    differ between the runs."""
    firsts = [parse_record(run[0]) for run in runs]
    lasts = [parse_record(run[-1]) for run in runs]
    for number, first in enumerate(firsts[1:], 2):
        if first["view"] != firsts[0]["view"]:
            raise ValueError(f"the first view of run {number} differs from run 1")
    phases: dict[str, list[list[Any]]] = {}
    for name in lasts[0]["phases"]:
        per_run = [last["phases"][name] for last in lasts]
        sequences = [[event["ev"] for event in events] for events in per_run]
        if any(sequence != sequences[0] for sequence in sequences[1:]):
            raise ValueError(f"the events of {name!r} differ between the runs: {sequences}")
        phases[name] = [
            [
                event,
                min(events[i]["t"] for events in per_run),
                max(events[i]["t"] for events in per_run),
            ]
            for i, event in enumerate(sequences[0])
        ]
    return {"view": firsts[0]["view"], "elements": lasts[0]["elements"], "phases": phases}


def flat(image: Image.Image, x: int, y: int, radius: int = FLAT_RADIUS) -> bool:
    """True if the square of half size `radius` around (x, y) is one color within `FLAT_LEVELS`
    (and inside the image)."""
    if not (radius <= x < image.width - radius and radius <= y < image.height - radius):
        return False
    base = image.getpixel((x, y))
    for dy in range(-radius, radius + 1):
        for dx in range(-radius, radius + 1):
            pixel = image.getpixel((x + dx, y + dy))
            if any(abs(a - b) > FLAT_LEVELS for a, b in zip(pixel, base, strict=True)):  # type: ignore[arg-type]
                return False
    return True


def pick_points(load: Image.Image, play: Image.Image) -> dict[str, list[list[int]]]:
    """The pixel points of the two states, `[x, y, r, g, b]`. `load`: a grid of 120 x 72 px of
    the first view's screenshot where the square is flat. `play`: the points of the same grid
    and of a finer one (6 px, a 5 x 5 square) over the hero's button (294..379 x 318..403) where
    the colors of the two screenshots differ and the square is flat in the second (the stop
    icon, the player bar at the bottom)."""
    load, play = load.convert("RGB"), play.convert("RGB")
    first = [
        [x, y, *load.getpixel((x, y))]  # type: ignore[misc]
        for y in range(8, load.height - 8, 72)
        for x in range(8, load.width - 8, 120)
        if flat(load, x, y)
    ]
    grid = {
        (x, y, FLAT_RADIUS)
        for y in range(8, play.height - 8, 72)
        for x in range(8, play.width - 8, 120)
    }
    grid |= {(x, y, 2) for y in range(318, 404, 6) for x in range(294, 380, 6)}
    second = [
        [x, y, *play.getpixel((x, y))]  # type: ignore[misc]
        for x, y, radius in sorted(grid, key=lambda p: (p[1], p[0]))
        if load.getpixel((x, y)) != play.getpixel((x, y)) and flat(play, x, y, radius)
    ]
    return {"load": first, "play": second}


def records(runs: int, work: Path, out: Path, recording: Path) -> int:
    """Runs the replays and writes the data file."""
    work.mkdir(parents=True, exist_ok=True)
    stream = live_stream.file_recording(recording, burst_s=60.0, bit_rate=None)
    results: list[list[Any]] = []
    with live_stream.LiveServer(stream) as server:
        for number in range(1, runs + 1):
            record = work / f"chromium-{number}.json"
            shots = work / "shots" if number == 1 else None
            status = replay_command(
                FIXTURE,
                None,
                STEPS,
                "window.__ofm.dump()",
                record,
                300,
                False,
                screenshots=shots,
                init_script=SCRIPT,
                live_route=[f"{ROUTE}{server.url}"],
            )
            if status != 0:
                return status
            results.append(json.loads(record.read_text(encoding="utf-8")))
    try:
        data = reduce_runs(results)
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1
    with (
        Image.open(work / "shots" / "000-load.png") as load,
        Image.open(work / "shots" / "001-play.png") as play,
    ):
        data["pixels"] = pick_points(load, play)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(data, separators=(",", ":")) + "\n", encoding="utf-8")
    print(
        f"{out}: {len(data['phases'])} phases, {len(data['view']['rects'])} rectangles, "
        f"{len(data['pixels']['load'])} + {len(data['pixels']['play'])} pixel points"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    p = commands.add_parser("records", help="Chromium's data for crates/automation/tests/onefm.rs")
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--work", type=Path, default=None)
    p.add_argument("--out", type=Path, default=DATA)
    p.add_argument("--recording", type=Path, default=STREAM)
    args = parser.parse_args()
    if args.work is not None:
        return records(args.runs, args.work, args.out, args.recording)
    with tempfile.TemporaryDirectory(prefix="onefm-") as tmp:
        return records(args.runs, Path(tmp), args.out, args.recording)


if __name__ == "__main__":
    sys.exit(main())
