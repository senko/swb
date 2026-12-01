"""`tools/player/swb_run.py`: the player log runs of `swbtools replay`, in swb (M15 step 3c).

Runs a scenario of `tools/player/steps/` (the groups of Playwright-style steps that
`swbtools replay --steps` takes) in `swb --headless --js --replay` with
`--init-script tools/player/player-log.js`, and writes the records in the format that
`tools/player/plog.py` reads (the same `--record` expression as the Chromium runs: the state
after the load and after each group, the log at the end). The media build is needed
(`cargo build --release -p swb --features media`).

    python3 tools/player/swb_run.py run SCENARIO --out RUN.json [--real] [--extras A,B,...]
        [--fixture NAME] [--swb PATH] [--settle-ms N] [--rust-log SPEC] [--err-out FILE]
    python3 tools/player/swb_run.py steps SCENARIO [--extras A,B,...]
    python3 tools/player/swb_run.py steps-data --out FILE

`run` uses the virtual page clock (waits cost nothing) unless `--real` is given; the media
pipelines run in real time in both modes. `steps` prints the flat list of steps that
`swb --steps` takes, without the records; `steps-data` writes the steps of the three scenarios of
the tests in `crates/automation/tests/videojs_player.rs` (`data/videojs-player-steps.json`).

The steps differ from Chromium's runs in two ways. (1) swb's step selectors take CSS, `:visible`
and `>> nth=N` only, so a `:has-text('X')` click becomes an `eval` that marks the first match
and a click on the mark. (2) Playwright's calls take real time that the page's clock runs
through (a click on a menu item is some hundred ms after the one before it), and swb's steps
take none; `--extras` lists, for each group, the seconds to wait before it (a negative value
shortens the longest wait of the group before it) so that a click comes at the playhead that
the Chromium run had. `tools/player/steps/quality.json` with `--extras 0,2.56,3.96,3.8,11.6`
makes the clicks of the Chromium runs: playheads 7.1, 15.6 and 24.0 s.
"""

import argparse
import json
import os
import re
import resource
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]

# The record of the Chromium runs (docs/testing.md "The videojs.org player").
RECORD = (
    "JSON.stringify({state: JSON.parse(window.__pstate()), len: window.__plog.length, "
    "dump: window.__finalDump ? JSON.parse(window.__plogDump()) : null})"
)

# Playwright's `:has-text('X')` at the end of a selector.
HAS_TEXT = re.compile(r"^(.*?):has-text\('([^']*)'\)$")
MARK = "[data-swbpick]"


def has_text_steps(css: str, text: str) -> list[dict[str, Any]]:
    """The steps that click the first match of `css:has-text('text')`: an `eval` that marks
    it and a click on the mark."""
    script = (
        "(() => { for (const e of document.querySelectorAll('[data-swbpick]'))"
        " e.removeAttribute('data-swbpick');"
        f" const t = {json.dumps(text)};"
        f" const c = [...document.querySelectorAll({json.dumps(css)})]"
        ".filter(e => e.textContent.includes(t));"
        " if (!c.length) throw new Error('no match for ' + t);"
        " c[0].setAttribute('data-swbpick', '1'); return c.length; })()"
    )
    return [{"eval": script}, {"click": MARK}]


def flatten(
    groups: list[dict[str, Any]], extras: list[float] | None = None, record: bool = True
) -> list[dict[str, Any]]:
    """The flat list of steps of the step groups (see the module comment). With `record` a
    `record` step comes after the load and after each group."""
    extras = extras or []
    out: list[dict[str, Any]] = [{"record": RECORD}] if record else []
    for number, group in enumerate(groups):
        extra = extras[number] if number < len(extras) else 0.0
        if extra > 0:
            out.append({"wait": round(extra * 1000)})
        elif extra < 0:
            longest = [s for s in out if s.get("wait", 0) >= abs(extra) * 1000 + 100]
            if not longest:
                raise ValueError(f"group {number}: no wait to shorten by {-extra} s")
            longest[-1]["wait"] -= round(-extra * 1000)
        for step in group["steps"]:
            match = HAS_TEXT.match(step["click"]) if isinstance(step.get("click"), str) else None
            if match:
                out.extend(has_text_steps(*match.groups()))
            else:
                out.append(dict(step))
        if record:
            out.append({"record": RECORD})
    return out


def records_of(stdout: str) -> list[Any]:
    """The records that the `record` steps printed: lines `{"value": "<JSON text>"}`."""
    records = []
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            answer = json.loads(line)
        except ValueError:
            continue
        value = answer.get("value")
        if isinstance(value, str):
            try:
                records.append(json.loads(value))
            except ValueError:
                continue
    return records


def capture_time(fixture: Path) -> int:
    """The `captured` time of the fixture in milliseconds since the epoch."""
    text = json.loads((fixture / "fixture.json").read_text(encoding="utf-8"))["captured"]
    return round(datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp() * 1000)


def load_groups(scenario: str) -> list[dict[str, Any]]:
    """The step groups of `tools/player/steps/SCENARIO.json`."""
    path = ROOT / "tools" / "player" / "steps" / f"{scenario}.json"
    return json.loads(path.read_text(encoding="utf-8"))


def parse_extras(text: str | None) -> list[float]:
    """`--extras 0,2.5,-1`."""
    return [float(x) for x in text.split(",")] if text else []


def run(args: argparse.Namespace) -> int:
    """`run`: one scenario in swb."""
    fixture = ROOT / "fixtures" / "js" / args.fixture
    steps = flatten(load_groups(args.scenario), parse_extras(args.extras))
    command = [
        str(args.swb),
        "--headless",
        "--js",
        "--animations",
        "on",
        "--now",
        str(capture_time(fixture)),
        "--settle-ms",
        str(args.settle_ms),
        "--replay",
        str(fixture),
        "--init-script",
        str(ROOT / "tools" / "player" / "player-log.js"),
        "--steps",
        json.dumps(steps),
    ]
    if not args.real:
        command.append("--virtual-time")
    command.append("https://videojs.org/")
    env = None
    if args.rust_log:
        env = {**os.environ, "RUST_LOG": args.rust_log}
    done = subprocess.run(
        command, capture_output=True, text=True, timeout=args.timeout, check=False, env=env
    )
    if args.err_out:
        Path(args.err_out).write_text(done.stderr, encoding="utf-8")
    records = records_of(done.stdout)
    Path(args.out).write_text(json.dumps(records), encoding="utf-8")
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss >> 10
    print(
        f"swb exit {done.returncode}; {len(records)} records -> {args.out}; "
        f"peak resident memory {peak} MiB"
    )
    if done.returncode:
        print(done.stderr[-2000:], file=sys.stderr)
    return done.returncode


#: The `--extras` of the scenarios that the exit test runs (Chromium's first runs).
TEST_EXTRAS = {"quality": "0,2.56,3.96,3.8,11.6"}


def exit_test_steps() -> dict[str, list[dict[str, Any]]]:
    """The steps of the scenarios of `crates/automation/tests/videojs_player.rs`
    (`data/videojs-player-steps.json`), without records."""
    return {
        name: flatten(load_groups(name), parse_extras(TEST_EXTRAS.get(name)), record=False)
        for name in ("idle", "play-end", "quality")
    }


def main(argv: list[str]) -> int:
    """The command line."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("run", "steps"):
        sub = commands.add_parser(name)
        sub.add_argument("scenario")
        sub.add_argument("--extras", help="seconds to wait before each group")
    runner = commands.choices["run"]
    runner.add_argument("--out", required=True)
    runner.add_argument("--real", action="store_true", help="the page clock runs in real time")
    runner.add_argument("--fixture", default="videojs-player")
    runner.add_argument("--swb", type=Path, default=ROOT / "target" / "release" / "swb")
    runner.add_argument("--settle-ms", type=int, default=2000)
    runner.add_argument("--timeout", type=int, default=900)
    runner.add_argument("--rust-log", help="RUST_LOG for swb (`warn,task-time=debug`)")
    runner.add_argument("--err-out", help="write swb's standard error here")
    data = commands.add_parser("steps-data")
    data.add_argument("--out", required=True)
    args = parser.parse_args(argv[1:])
    if args.command == "steps":
        groups = load_groups(args.scenario)
        print(json.dumps(flatten(groups, parse_extras(args.extras), record=False)))
        return 0
    if args.command == "steps-data":
        Path(args.out).write_text(json.dumps(exit_test_steps(), indent=1) + "\n", encoding="utf-8")
        return 0
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
