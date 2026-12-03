"""`swbtools replay NAME`: Chromium records of a JavaScript fixture after steps.

Replays `fixtures/js/NAME` in Chromium with the setup of `reference --js`
(every request answered from the fixture, JavaScript on, the page clock
starting at the `captured` time of the fixture, the settle of
`load_settled_js`; the global options `--no-shared-worker` and `--no-intl`
apply). Then it runs a setup script, evaluates the record expression, and
for each step group runs the steps and evaluates the expression again. The
records are the values of the expression, in a JSON list: one after the load
and one after each group. The integration tests of the M8 targets compare
swb's records of the same steps with this file
(`crates/automation/tests/data/*-chromium.json`, docs/testing.md,
"Automation tests").

The steps are those of `swb --steps` and of the probe tool's `steps` key
(`probe.run_steps` sends them to Chromium; there is one implementation of
the step format in Python).

Pixels (M8 feature 12c): `--screenshots DIR` saves a screenshot of the
viewport after the load and after each group (`NNN-NAME.png`, for looking at
the page). `--pixels FILE` names points and the groups after which to read
them, `{"groups": ["theme night"], "points": {"wordmark": [x, y]}}` (`"load"`
is the state after the load); `--pixels-out FILE` then gets
`{"theme night": {"wordmark": [r, g, b]}}`, the colors of the viewport
screenshot at the points. The numbers go into the tests of the targets, so
that no image is committed.

`--init-script FILE` (M9 feature 15a) is a script that runs in every frame
before the page's own scripts (Playwright's `add_init_script`: the page, its
frames and the documents that a navigation makes), for a wrapper of an API that
the page calls during the load. `--console-out FILE` writes the console of
all frames, every type, one line each (`type  url:line  text`; an uncaught
exception is a line `exception  :0  message`), so that the
output of the wrapper is readable; the file also has the messages up to a step that
fails, and is empty for an empty console. The setup script of `--setup` still runs
after the load.

`--init-eval JS` (M15 step 1a, repeatable) is a script text that runs before
the file of `--init-script` (and alone without it): an option for a script, for
example `--init-eval 'window.__PLAYER_OPTS = {nocodecs: true}'`.

`--slow RULE` (M15 step 1a, repeatable) makes the answers to some requests
late, for a page that reacts to slow data (a video player's spinner and its
choice of rendition). A rule is
`after=N,count=N,delay=MS,rate=BYTES,stall,match=REGEX`: the requests whose URL
matches REGEX count; the first `after` are served at once; the next `count` (all
the rest without it) get their answer `delay` ms late plus `body size / rate`
seconds, or never with `stall`; the ones after that are served at once. The
first matching rule applies. Each answer is one piece.
The log (`-v`) has a `slow` line per late answer.

`--missing-out FILE` (M12) writes the URLs that the fixture lacked since the
record before, for the load and for each group:
`[{"label": "load" or the group name, "missing": [...]}, ...]`.

`--chromium-arg ARG` (M12, repeatable) adds a flag to Chromium's launch, for
example `--chromium-arg=--disable-3d-apis` (a Chromium without WebGL; use the
`=` form for a value that starts with `--`).

`--animations on` (M13 feature 6) leaves the page's CSS animations and
transitions on: no kill sheet after the load, screenshots with Playwright's
`animations: "allow"` (the default `off` injects the sheet and uses
`"disabled"`, which finishes finite animations). The records and screenshots
then depend on the time; a test seeks the animations (`pause()` and
`currentTime`) in its setup script and steps.
"""

import asyncio
import io
import json
import logging
import re
from collections.abc import Awaitable, Callable, Sequence
from pathlib import Path
from typing import Any

from PIL import Image
from playwright.async_api import Page

from swbtools import browser, paths
from swbtools.manifest import Fixture
from swbtools.pages import read_meta
from swbtools.probe import run_steps
from swbtools.probe_cases import ProbeError, parse_steps
from swbtools.reference import load_settled_js, parse_captured
from swbtools.routing import Replayer, SlowRule, parse_slow_rule

log = logging.getLogger(__name__)

DEFAULT_PAUSE_MS = 300
"""Pause after each step. The records of the Craigslist test were made with
it (docs/testing.md): the page's own handlers and timers run before the
next input, as they do while swb's `--steps` runs the due tasks."""

REPLAY_TIMEOUT_S = 600
"""The limit of one replay. Without it a step that waits on a page that never
answers would block the command (`page.evaluate` has no timeout)."""


def read_step_groups(path: Path) -> list[tuple[str, tuple[dict[str, Any], ...]]]:
    """Reads a steps file: a JSON list of step groups. A group is a list of
    steps, or an object `{"name": ..., "steps": [...]}` (the name is for
    people; a record is written for each group). Returns the name of each
    group (`group N` for a group without a name) and its steps."""
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, list):
        raise ProbeError(f"{path}: the steps file is a list of groups")
    groups = []
    for number, item in enumerate(data, 1):
        steps = item.get("steps") if isinstance(item, dict) else item
        name = item.get("name") if isinstance(item, dict) else None
        name = name if isinstance(name, str) and name else f"group {number}"
        groups.append((name, parse_steps(steps, f"{path}, group {number}")))
    return groups


def read_groups(path: Path) -> list[tuple[dict[str, Any], ...]]:
    """The steps of each group of a steps file (see `read_step_groups`)."""
    return [steps for _, steps in read_step_groups(path)]


def read_group_names(path: Path) -> list[str]:
    """The names of the groups of a steps file, in order."""
    return [name for name, _ in read_step_groups(path)]


Observer = Callable[[str, Page], Awaitable[None]]
"""Called with the label (`load` or the name of a group) and the page after
each record."""


def read_pixel_points(path: Path) -> tuple[list[str], dict[str, tuple[int, int]]]:
    """Reads a `--pixels` file: the labels to sample after and the named
    points (x, y in viewport px)."""
    data = json.loads(path.read_text(encoding="utf-8"))
    groups = data.get("groups")
    points = data.get("points")
    if not (isinstance(groups, list) and all(isinstance(g, str) for g in groups)):
        raise ProbeError(f"{path}: groups must be a list of group names")
    ok = isinstance(points, dict) and all(
        isinstance(p, list) and len(p) == 2 and all(isinstance(v, int) for v in p)
        for p in points.values()
    )
    if not ok:
        raise ProbeError(f"{path}: points must map names to [x, y] integers")
    return groups, {name: (p[0], p[1]) for name, p in points.items()}


def sample_pixels(png: bytes, points: dict[str, tuple[int, int]]) -> dict[str, list[int]]:
    """The color of the screenshot `png` at each named point; a point
    outside the image is an error."""
    with Image.open(io.BytesIO(png)) as image:
        rgb = image.convert("RGB")
        out = {}
        for name, (x, y) in points.items():
            if not (0 <= x < rgb.width and 0 <= y < rgb.height):
                raise ProbeError(f"point {name!r} ({x}, {y}) is outside the {rgb.size} screenshot")
            out[name] = list(rgb.getpixel((x, y)))  # type: ignore[arg-type]
        return out


def pixel_observer(
    names: list[str],
    screenshots: Path | None,
    wanted: list[str],
    points: dict[str, tuple[int, int]],
    samples: dict[str, dict[str, list[int]]],
    animations: bool = False,
) -> Observer:
    """An observer that saves screenshots into `screenshots` and reads the
    `points` after the groups in `wanted` into `samples`. `names` are the
    group names in order. With `animations` the screenshots leave the page's
    animations as they are (Playwright's `animations: "allow"`; "disabled"
    finishes the finite ones)."""
    labels = ["load", *names]
    count = 0

    async def observe(label: str, page: Page) -> None:
        nonlocal count
        index = count
        count += 1
        if screenshots is None and label not in wanted:
            return
        png = await page.screenshot(animations="allow" if animations else "disabled", caret="hide")
        if screenshots is not None:
            screenshots.mkdir(parents=True, exist_ok=True)
            slug = re.sub(r"[^a-z0-9]+", "-", labels[index].lower()).strip("-")
            (screenshots / f"{index:03d}-{slug}.png").write_bytes(png)
        if label in wanted:
            samples[label] = sample_pixels(png, points)

    return observe


async def evaluate_record(page: Page, expression: str) -> Any:
    """Evaluates the record expression. A string value is the JSON text of
    the record (as `window.__s()` of the tests returns it) and is parsed."""
    value = await page.evaluate(expression)
    return json.loads(value) if isinstance(value, str) else value


async def replay(
    name: str,
    setup: str,
    groups: list[tuple[dict[str, Any], ...]],
    record: str,
    pause_ms: int = DEFAULT_PAUSE_MS,
    system_fonts: bool = False,
    observer: Observer | None = None,
    names: list[str] | None = None,
    init_script: str = "",
    console: list[str] | None = None,
    missing_by_group: list[list[str]] | None = None,
    chromium_args: Sequence[str] = (),
    animations: bool = False,
    slow: Sequence[SlowRule] = (),
    live_routes: Sequence[tuple[re.Pattern[str], str]] = (),
) -> tuple[list[Any], list[str], list[str]]:
    """Replays the fixture `name` and returns the records, the requested
    URLs that the fixture does not have, and the console errors and
    uncaught exceptions of the page. `observer` is called after each
    record with the label: `load`, or the name of the group from `names`
    (`group N` without names). `init_script` runs in all frames before their
    scripts; every console message of every frame goes to `console`.
    `missing_by_group` gets one list per record (after the load, then after
    each group): the URLs that the fixture lacked since the record before.
    `chromium_args` are added to Chromium's command line. With `animations`
    the page's animations and transitions stay on (the default injects the
    kill sheet of `browser.stop_animations` after the load); `observer`
    takes the screenshots accordingly. `slow` rules make some answers late
    (`routing.SlowRule`); `live_routes` send the requests that match a
    pattern to a URL (`parse_live_route`)."""
    directory = paths.js_fixture_dir(name)
    meta = read_meta(directory)
    replayer = Replayer(Fixture(directory), tuple(slow), tuple(live_routes))
    if live_routes:
        chromium_args = [*chromium_args, browser.disable_features("LocalNetworkAccessChecks")]
    errors: list[str] = []
    records: list[Any] = []
    reported = 0

    def mark() -> None:
        nonlocal reported
        if missing_by_group is not None:
            missing_by_group.append(sorted(set(replayer.missing[reported:])))
        reported = len(replayer.missing)

    async with browser.session(
        meta.viewport,
        system_fonts,
        javascript=True,
        extra_args=chromium_args,
        start_time=parse_captured(meta.captured),
    ) as (_, context, page):
        await replayer.attach(context, page)
        if init_script:
            await context.add_init_script(script=init_script)
        if console is not None:
            # One line per message: a line feed in the text is written as `\n`.
            page.on(
                "console",
                lambda message: console.append(
                    f"{message.type}  {message.location.get('url', '')}:"
                    f"{message.location.get('lineNumber', 0)}  "
                    + message.text.replace("\\", "\\\\").replace("\n", "\\n")
                ),
            )
        page.on(
            "console",
            lambda message: (
                errors.append(f"console.{message.type}: {message.text}")
                if message.type == "error"
                and not message.text.startswith("Failed to load resource")
                else None
            ),
        )
        page.on("pageerror", lambda error: errors.append(f"exception: {error}"))
        if console is not None:
            # An uncaught exception is no console message in Playwright; the
            # file has it as a line of type `exception` (no URL).
            page.on(
                "pageerror",
                lambda error: console.append(
                    "exception  :0  " + str(error).replace("\\", "\\\\").replace("\n", "\\n")
                ),
            )
        await load_settled_js(page, meta.url, animations)
        if setup:
            await page.evaluate(setup)
        records.append(await evaluate_record(page, record))
        mark()
        if observer is not None:
            await observer("load", page)
        for number, steps in enumerate(groups, 1):
            await run_steps(page, steps, pause_ms)
            records.append(await evaluate_record(page, record))
            mark()
            if observer is not None:
                await observer(names[number - 1] if names else f"group {number}", page)
    return records, sorted(set(replayer.missing)), errors


def parse_live_route(text: str) -> tuple[re.Pattern[str], str]:
    """Parses `REGEX=URL` of `--live-route`: the URL starts at the first `=http`.
    Raises `ValueError` for a text without it or a bad expression."""
    pattern, sep, rest = text.partition("=http")
    if not sep or not pattern:
        raise ValueError(f"--live-route {text!r}: expected REGEX=http://HOST:PORT/PATH")
    try:
        return re.compile(pattern), "http" + rest
    except re.error as error:
        raise ValueError(f"--live-route {text!r}: bad regular expression: {error}") from error


def join_init_scripts(init_eval: Sequence[str], init_text: str) -> str:
    """The texts of `--init-eval`, then the `--init-script` file, as one script.

    The separator is a semicolon and a line break: a statement such as
    `window.x = {a: 1}` followed by a file that starts with `(() => {` would
    otherwise parse as a call of the object."""
    return ";\n".join([*init_eval, init_text]) if init_eval else init_text


def replay_command(
    name: str,
    setup: Path | None,
    steps: Path,
    record: str,
    out: Path | None,
    pause_ms: int,
    system_fonts: bool,
    screenshots: Path | None = None,
    pixels: Path | None = None,
    pixels_out: Path | None = None,
    init_script: Path | None = None,
    console_out: Path | None = None,
    missing_out: Path | None = None,
    chromium_args: Sequence[str] = (),
    animations: bool = False,
    slow: Sequence[str] = (),
    init_eval: Sequence[str] = (),
    live_route: Sequence[str] = (),
) -> int:
    """Runs `replay` and writes the records (JSON, indent 1) to `out` or
    stdout. Logs the missing URLs and the page's errors. With `pixels` and
    `pixels_out` it also writes the colors at the points; `screenshots`
    saves the screenshots; `init_script` and `console_out` are described in
    the module comment; `missing_out` gets the URLs that the fixture lacks
    per record (`[{"label": "load", "missing": [...]}, ...]`); `chromium_args`
    are flags for Chromium's launch (`--chromium-arg`); `animations` is
    `--animations on` (see `replay`); `slow` are the texts of the `--slow`
    rules, `init_eval` the scripts of `--init-eval` and `live_route` the texts
    of the `--live-route` options."""
    named = read_step_groups(steps)
    groups = [group for _, group in named]
    names = [name for name, _ in named]
    setup_text = setup.read_text(encoding="utf-8") if setup else ""
    if (pixels is None) != (pixels_out is None):
        log.error("--pixels and --pixels-out go together")
        return 2
    if init_script is not None and not init_script.is_file():
        log.error("--init-script: no such file: %s", init_script)
        return 2
    init_text = join_init_scripts(
        init_eval, init_script.read_text(encoding="utf-8") if init_script else ""
    )
    try:
        slow_rules = [parse_slow_rule(text) for text in slow]
        live_routes = [parse_live_route(text) for text in live_route]
    except ValueError as error:
        log.error("%s", error)
        return 2
    console: list[str] | None = [] if console_out is not None else None
    by_group: list[list[str]] | None = [] if missing_out is not None else None
    samples: dict[str, dict[str, list[int]]] = {}
    observer = None
    if pixels is not None or screenshots is not None:
        wanted, points = read_pixel_points(pixels) if pixels is not None else ([], {})
        unknown = [w for w in wanted if w != "load" and w not in names]
        if unknown:
            log.error("--pixels: no group named %r in %s", unknown[0], steps)
            return 2
        # The samples are keyed by the name: a repeated name (or a group
        # named "load") would overwrite another sample.
        repeated = [w for w in dict.fromkeys(wanted) if ["load", *names].count(w) > 1]
        if repeated:
            log.error("--pixels: %r names more than one group in %s", repeated[0], steps)
            return 2
        observer = pixel_observer(names, screenshots, wanted, points, samples, animations)
    try:
        records, missing, errors = asyncio.run(
            asyncio.wait_for(
                replay(
                    name,
                    setup_text,
                    groups,
                    record,
                    pause_ms,
                    system_fonts,
                    observer,
                    names,
                    init_text,
                    console,
                    by_group,
                    chromium_args,
                    animations,
                    slow_rules,
                    live_routes,
                ),
                REPLAY_TIMEOUT_S,
            )
        )
    except TimeoutError:
        log.error("%s: the replay took more than %d s", name, REPLAY_TIMEOUT_S)
        return 1
    finally:
        # The messages up to a failure or a timeout are the evidence for it.
        if console_out is not None and console is not None:
            console_out.parent.mkdir(parents=True, exist_ok=True)
            console_out.write_text("".join(f"{line}\n" for line in console), encoding="utf-8")
    for url in missing:
        log.warning("%s: not in fixture: %s", name, url)
    for error in errors:
        log.warning("%s: %s", name, error)
    if missing_out is not None and by_group is not None:
        labels = ["load", *names]
        rows = [
            {"label": label, "missing": urls} for label, urls in zip(labels, by_group, strict=False)
        ]
        missing_out.parent.mkdir(parents=True, exist_ok=True)
        missing_out.write_text(json.dumps(rows, indent=1) + "\n", encoding="utf-8")
    if pixels_out is not None:
        pixels_out.parent.mkdir(parents=True, exist_ok=True)
        pixels_out.write_text(json.dumps(samples, indent=1) + "\n", encoding="utf-8")
    text = json.dumps(records, indent=1)
    if out is None:
        print(text)
    else:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(text, encoding="utf-8")
        print(
            f"{name}: {len(records)} records written to {out} "
            f"({len(missing)} URLs not in fixture, {len(errors)} errors)"
        )
    return 0
