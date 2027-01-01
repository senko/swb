"""`swbtools web-calls`: the time of one call of built-in and browser members.

The page `web_calls.html` runs a loop over each member (`node.firstChild`,
`element.getAttribute(s)`, `Math.hypot(x, y)`, ...) five times and keeps the
best time. The tool loads it in one or more swb binaries in turns and prints
the best time of each member in ns, with the time of the empty loop
(docs/performance.md, "Cheaper calls of native functions (M30 step 3b)").
"""

import json
import logging
import os
import re
import shutil
import subprocess
from pathlib import Path

from swbtools import leftovers, swb

log = logging.getLogger(__name__)

PAGE = Path(__file__).with_name("web_calls.html")

TIMEOUT_S = 120.0
"""The tool kills swb after this time."""

SCRIPT_LIMITS = "60000,90000"
"""The loops are one long task: the limits of a page would stop them."""

RESULT = re.compile(r"WEB-CALLS (\{.*?\})")


def parse_output(text: str) -> dict[str, float]:
    """The ns per call of each member, from swb's log; empty without a result."""
    match = RESULT.search(text)
    return json.loads(match[1]) if match else {}


def best_of(runs: list[dict[str, float]]) -> dict[str, float]:
    """The least time of each member over all runs."""
    best: dict[str, float] = {}
    for run in runs:
        for name, ns in run.items():
            best[name] = min(ns, best.get(name, ns))
    return best


def table(names: list[str], results: list[dict[str, float]]) -> str:
    """A Markdown table with one column for each binary and, for more than
    one, the ratio of the last to the first."""
    ratio = len(results) > 1
    head = ["Member (ns)", *names, *(["ratio"] if ratio else [])]
    lines = ["| " + " | ".join(head) + " |", "|---|" + "---:|" * (len(head) - 1)]
    for member, first in results[0].items():
        cells = [f"{r[member]:.0f}" if member in r else "-" for r in results]
        if ratio:
            last = results[-1].get(member)
            cells.append(f"{last / first:.2f}" if last is not None and first > 0 else "-")
        lines.append(f"| `{member}` | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def run_page(binary: Path, cores: str | None) -> dict[str, float]:
    """One load of the page in `binary`; empty when it gave no result."""
    command = [
        *(["taskset", "-c", cores] if cores else []),
        str(binary),
        "--headless",
        "--js",
        "--script-limits",
        SCRIPT_LIMITS,
        "--dump-boxes",
        os.devnull,
        PAGE.as_uri(),
    ]
    try:
        result = subprocess.run(
            command,
            env=dict(os.environ, RUST_LOG="warn"),
            capture_output=True,
            text=True,
            check=False,
            timeout=TIMEOUT_S,
        )
    except subprocess.TimeoutExpired:
        log.error("%s did not end within %.0f s", binary, TIMEOUT_S)
        return {}
    numbers = parse_output(result.stdout + result.stderr)
    if not numbers:
        log.error("%s gave no result (exit code %d)", binary, result.returncode)
    return numbers


def web_calls(binaries: list[Path], cores: str | None, runs: int) -> int:
    """Measures every binary `runs` times, in turns, and prints the table."""
    if cores and shutil.which("taskset") is None:
        log.error("--cores needs taskset")
        return 1
    given = [swb.find_swb(binary) for binary in binaries or [None]]
    found = [binary for binary in given if binary is not None]
    if len(found) < len(given):
        log.error("swb binary not found; build it (`just build`) or pass --swb PATH")
        return 1
    leftovers.guard()
    numbers: list[list[dict[str, float]]] = [[] for _ in found]
    for _ in range(runs):
        for binary, times in zip(found, numbers, strict=True):
            times.append(run_page(binary, cores))
    results = [best_of(times) for times in numbers]
    if not all(results):
        return 1
    print(table([binary.name for binary in found], results))
    return 0
