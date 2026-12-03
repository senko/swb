"""Runs the live-stream probe cases on swb (M16 step 3a, docs/testing.md "Live streams in swb")
and compares them with Chromium's committed answers (`live_compare`).

The cases (`tools/probes/live-audio.json`) wait with timers against the live server's clock
(`liveRun(30000)`: until 30 s after the click) and read what the server saw, so swb must run
them in real time: the clock of `swb --headless` is real unless `--virtual-time` is given, and
the case's `--timeout` is its `js_timeout_s` (the answer of `--eval` waits for the promise that
long). Chromium is not started: the answers come from the file.
"""

import json
import logging
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

from swbtools import paths
from swbtools.live_compare import (
    ANSWERS_FILE,
    CaseReport,
    compare_case,
    load_answers,
)
from swbtools.probe import (
    JS_OPTION,
    JS_TIMEOUT_S,
    STEPS_OPTION,
    ProbeError,
    eval_arguments,
    parse_swb_value,
    run_swb,
)
from swbtools.probe_cases import Case, read_cases, select_cases
from swbtools.probe_server import CaseServer, _serve_case

log = logging.getLogger(__name__)

CASES_FILE = "tools/probes/live-audio.json"
"""The cases, from the repository root."""


def swb_arguments(case: Case) -> list[str]:
    """The options of swb's run of a live case: JavaScript, the steps without the shots, the
    `js` queries as `--eval` and the page timeout (`js_timeout_s`, the longest a query waits).
    No `--virtual-time`: the clock is real."""
    extra = [JS_OPTION, "--timeout", str(case.js_timeout_s or JS_TIMEOUT_S)]
    steps = [step for step in case.steps if "shot" not in step]
    if steps:
        extra.append(f"{STEPS_OPTION}={json.dumps(steps)}")
    return [*extra, *eval_arguments(case.queries)]


def swb_value(case: Case, answers: list[str]) -> dict[str, Any]:
    """The value of the case's first `js` query from the `--eval` answer lines."""
    if not answers:
        raise ProbeError("swb printed no answer")
    text = parse_swb_value(answers[0])
    if text.startswith(("error:", "invalid answer")):
        raise ProbeError(f"case {case.name!r}: {text}")
    value = json.loads(text)
    if not isinstance(value, dict):
        raise ProbeError(f"case {case.name!r}: the value is not an object: {text[:80]}")
    return value


def run_case(
    binary: Path, case: Case, number: int, directory: Path, server: CaseServer
) -> dict[str, Any]:
    """Runs one case on swb in real time and returns its value."""
    path, url = _serve_case(case, number, directory, server)
    run = run_swb(binary, path, case.viewport, directory, False, swb_arguments(case), url)
    return swb_value(case, run.stdout)


def run_cases(
    binary: Path, cases: list[Case], directory: Path, jobs: int = 1
) -> list[tuple[str, dict[str, Any] | str]]:
    """Runs the cases, `jobs` at a time; the value of each, or the error text."""
    directory.mkdir(parents=True, exist_ok=True)
    server = CaseServer(directory)

    def one(item: tuple[int, Case]) -> tuple[str, dict[str, Any] | str]:
        number, case = item
        try:
            return case.name, run_case(binary, case, number, directory, server)
        except ProbeError as error:
            return case.name, str(error)

    try:
        with ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
            return list(pool.map(one, enumerate(cases, 1)))
    finally:
        server.close()


def compare_cases(
    binary: Path,
    names: list[str],
    answers_path: Path | None = None,
    jobs: int = 1,
    out: Path | None = None,
) -> list[CaseReport]:
    """Runs the cases (all of the file when `names` is empty) on swb and compares them with
    the committed answers. `out` is a directory for swb's raw values (one JSON file each)."""
    root = paths.repo_root()
    cases = select_cases(read_cases(root / CASES_FILE), names)
    answers = load_answers(answers_path or root / ANSWERS_FILE)["cases"]
    work = out or root / "out" / "live-cases"
    results = run_cases(binary, cases, work / "run", jobs)
    reports = []
    for name, value in results:
        report = CaseReport(name)
        if isinstance(value, str):
            report.error = value
        elif name not in answers:
            report.error = "no answer of Chromium's for the case"
        else:
            (work / f"{name}.swb.json").write_text(json.dumps(value), encoding="utf-8")
            report = compare_case(name, answers[name], value)
        reports.append(report)
    return reports
