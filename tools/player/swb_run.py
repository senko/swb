"""`tools/player/swb_run.py`: the player log runs of `swbtools replay`, in swb (M15 step 3c).

Runs a scenario of `tools/player/steps/` (the groups of Playwright-style steps that
`swbtools replay --steps` takes) in `swb --headless --js --replay` with
`--init-script tools/player/player-log.js`, and writes the records in the format that
`tools/player/plog.py` reads (the same `--record` expression as the Chromium runs: the state
after the load and after each group, the log at the end). The media build is needed
(`cargo build --release -p swb --features media`).

    python3 tools/player/swb_run.py run SCENARIO --out RUN.json [--real] [--extras A,B,...]
        [--fixture NAME] [--swb PATH] [--settle-ms N] [--rust-log SPEC] [--err-out FILE]
        [--slow RULE]...
    python3 tools/player/swb_run.py steps SCENARIO [--extras A,B,...]
    python3 tools/player/swb_run.py steps-data --out FILE
    python3 tools/player/swb_run.py group-steps-data --out FILE
    python3 tools/player/swb_run.py extras SCENARIO CHROMIUM_RUN.json
    ... run and steps also take --extras-after (the extras wait at the end of their group); an
    extra `B/A` waits B seconds before the group and A after it (M15 step 6b)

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
    groups: list[dict[str, Any]],
    extras: "list[float | tuple[float, float]] | None" = None,
    record: bool = True,
    after: bool = False,
) -> list[dict[str, Any]]:
    """The flat list of steps of the step groups (see the module comment). With `record` a
    `record` step comes after the load and after each group. With `after` the extras (positive
    only) wait at the end of their group, before its record, not before the group: Chromium's
    harness takes its real time after the steps of the key scenarios (M15 step 6a). An extra
    that is a pair `(before, after)` (`--extras` text `B/A`, M15 step 6b) waits before the group
    and after it: Playwright's calls before a click in the group take real time that moves the
    click (the quality menu: the playhead at the click of the item), the calls after it move the
    end of the group."""
    extras = extras or []
    out: list[dict[str, Any]] = [{"record": RECORD}] if record else []
    for number, group in enumerate(groups):
        extra = extras[number] if number < len(extras) else 0.0
        if isinstance(extra, tuple):
            early, late = extra
        else:
            early, late = (0.0, extra) if after else (extra, 0.0)
        if early > 0:
            out.append({"wait": round(early * 1000)})
        elif early < 0:
            longest = [s for s in out if s.get("wait", 0) >= abs(early) * 1000 + 100]
            if not longest:
                raise ValueError(f"group {number}: no wait to shorten by {-early} s")
            longest[-1]["wait"] -= round(-early * 1000)
        if late < 0:
            raise ValueError(f"group {number}: a negative extra cannot come after the group")
        for step in group["steps"]:
            match = HAS_TEXT.match(step["click"]) if isinstance(step.get("click"), str) else None
            if match:
                out.extend(has_text_steps(*match.groups()))
            else:
                out.append(dict(step))
        if late > 0:
            out.append({"wait": round(late * 1000)})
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


def parse_extras(text: str | None) -> "list[float | tuple[float, float]]":
    """`--extras 0,2.5,-1,1.96/1.86` (`B/A`: seconds to wait before and after the group)."""
    if not text:
        return []
    out: list[float | tuple[float, float]] = []
    for item in text.split(","):
        before, slash, late = item.partition("/")
        out.append((float(before), float(late)) if slash else float(before))
    return out


def extras_of(groups: list[dict[str, Any]], records: list[dict[str, Any]]) -> list[float]:
    """The `--extras` that make swb's groups as long as the ones of a Chromium run (M15 step 6a):
    for each group the time between the page's two records (`__pstate().t`) minus the waits of
    its steps, in seconds (Playwright's calls take real time that swb's virtual clock does not).
    Never negative: a group that was shorter than its waits keeps them."""
    out = []
    for number, group in enumerate(groups):
        taken = records[number + 1]["state"]["t"] - records[number]["state"]["t"]
        waits = sum(s.get("wait", 0) for s in group["steps"])
        out.append(max(0.0, round((taken - waits) / 1000, 2)))
    return out


def run(args: argparse.Namespace) -> int:
    """`run`: one scenario in swb."""
    fixture = ROOT / "fixtures" / "js" / args.fixture
    steps = flatten(load_groups(args.scenario), parse_extras(args.extras), after=args.extras_after)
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
    for rule in args.slow:
        command.extend(["--replay-slow", rule])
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


#: The `--extras-after` of the scenarios of the input tests (M15 step 6a; `extras` of the first
#: nopip Chromium run of each, `out/m15-f6a/chromium-SCENARIO-nopip-1.json`). The first group
#: of `keys` is set by hand: Playwright's real time before the click does not play the video.
GROUP_EXTRAS: dict[str, str] = {
    "keys": "1.2,0.64,0.63,0.63,0.62,0.62,0.62,0.62,0.62,0.63,0.62,0.61,0.62,0.62,0.62,0.62,"
    "0.62,0.62,0.63,0.62,0.61,0.61,0.62,0.61,0.61,1.22,0.95,0.93",
    "autohide": "1.33,0.62,0.61,0.31,0.92,0.31,0.62,0.31,0.62,0.62,0.62,0.92",
    "seek": "1.31,0.62,3.1,0.62,0.62,0.62,1.53",
    "menus": "0.62,0.72,0.67,0.66,0.66,0.66,0.62,0.66,1.54",
    # M15 step 6b (`out/m15-f6b/chromium-SCENARIO-nopip-1.json`). As for `keys`, the first group's
    # value is set by hand: of the 1.3 s that `extras` gives, Playwright's calls before the click
    # take about 0.7 s and the video does not play (the playhead at the end of the group was 2.53 s
    # after a wait of 2 s in `slow`, 3.55 s after a wait of 3 s in `quality`). The groups of
    # `quality` have the form `B/A`: before the group Playwright's calls up to the click on the
    # item (the click on the item came 3.46 s into the group in Chromium, 1.5 s in the steps), after
    # it the rest of `extras`' value. The `B` values come from `python3 tools/player/swb_run.py`
    # `extras` and the click times of the run (`input` events with `click`).
    "quality": "0.63,1.96/1.86,1.99/1.85,1.95/2.68,1.99/1.85,0.61",
    "slow": "0.6,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.31,0.61",
    # M15 step 7b2 (`out/m15-f7b2/chromium-SCENARIO-nopip-1.json`; the first group of `digits` and
    # `time` set by hand as for `keys`: Playwright's calls before the click do not play the video).
    "digits": "1.2,0.61,0.62,0.61,0.61,0.61,0.61,0.61,0.61,0.62,0.92",
    "time": "0.6,0.31,0.31,0.31,0.31,0.31,0.31,0.67,0.61",
    "fullscreen-exit": "0.62,0.69,0.64,0.92,0.65,0.65,0.92",
    "volume": "0.62,0.69,0.66,3.08,0.96",
}

#: The scenarios of the input tests, and of the slow replay and the quality menu (step 6b), and
#: of the exit test (step 7b2: the digits, the time display, the fullscreen button's exit).
GROUP_SCENARIOS = (
    "keys",
    "autohide",
    "seek",
    "menus",
    "slow",
    "quality",
    "digits",
    "time",
    "fullscreen-exit",
    "volume",
)


def group_steps() -> dict[str, list[dict[str, Any]]]:
    """The step groups of the input tests (`data/videojs-player-groups-steps.json`): for each
    scenario a list of `{name, steps}` with the extras of `GROUP_EXTRAS` as a wait at the end of
    each group and the `:has-text()` clicks converted."""
    out = {}
    for name in GROUP_SCENARIOS:
        extras = parse_extras(GROUP_EXTRAS.get(name))
        groups = load_groups(name)
        out[name] = [
            {
                "name": group["name"],
                "steps": flatten([group], extras[number : number + 1], record=False, after=True),
            }
            for number, group in enumerate(groups)
        ]
    return out


def main(argv: list[str]) -> int:
    """The command line."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("run", "steps"):
        sub = commands.add_parser(name)
        sub.add_argument("scenario")
        sub.add_argument("--extras", help="seconds to wait before each group")
        sub.add_argument(
            "--extras-after",
            action="store_true",
            help="the extras wait at the end of each group (before its record)",
        )
    runner = commands.choices["run"]
    runner.add_argument("--out", required=True)
    runner.add_argument("--real", action="store_true", help="the page clock runs in real time")
    runner.add_argument(
        "--slow",
        action="append",
        default=[],
        metavar="RULE",
        help="a slow replay rule (swb `--replay-slow`, the text of `swbtools replay --slow`); "
        "repeatable. The delays count in page time (virtual clock) or real time (--real)",
    )
    runner.add_argument("--fixture", default="videojs-player")
    runner.add_argument("--swb", type=Path, default=ROOT / "target" / "release" / "swb")
    runner.add_argument("--settle-ms", type=int, default=2000)
    runner.add_argument("--timeout", type=int, default=900)
    runner.add_argument("--rust-log", help="RUST_LOG for swb (`warn,task-time=debug`)")
    runner.add_argument("--err-out", help="write swb's standard error here")
    data = commands.add_parser("steps-data")
    data.add_argument("--out", required=True)
    group_data = commands.add_parser("group-steps-data")
    group_data.add_argument("--out", required=True)
    extras = commands.add_parser(
        "extras", help="the --extras that match the group lengths of a Chromium run"
    )
    extras.add_argument("scenario")
    extras.add_argument("run", help="the records of a Chromium run of the scenario")
    args = parser.parse_args(argv[1:])
    if args.command == "extras":
        records = json.loads(Path(args.run).read_text(encoding="utf-8"))
        print(",".join(str(x) for x in extras_of(load_groups(args.scenario), records)))
        return 0
    if args.command == "steps":
        groups = load_groups(args.scenario)
        steps = flatten(groups, parse_extras(args.extras), record=False, after=args.extras_after)
        print(json.dumps(steps))
        return 0
    if args.command == "group-steps-data":
        Path(args.out).write_text(json.dumps(group_steps(), indent=1) + "\n", encoding="utf-8")
        return 0
    if args.command == "steps-data":
        Path(args.out).write_text(json.dumps(exit_test_steps(), indent=1) + "\n", encoding="utf-8")
        return 0
    return run(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
