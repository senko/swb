"""`swbtools load-times`: the cost of the load of the JavaScript fixtures.

For each fixture, swb loads the page as `compare --js` does (test fonts, the
fixture's clock in virtual time, then the event loop for the settle time),
best of N runs by wall time. The numbers come from swb's log (the targets
`task-time` and `swb_engine::document::pipeline`) and from the kernel: wall
time, CPU time (user and system), the longest task, the tasks of 50 ms and
more, layouts and style computations, collections, the highest level of the
budget of long tasks, the peak resident memory and a warning when a script
limit acted (docs/performance.md, "M30: the base").
"""

import json
import logging
import os
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from collections.abc import Callable
from dataclasses import asdict, dataclass, field
from pathlib import Path

from swbtools import leftovers, swb
from swbtools.compare import swb_js_options
from swbtools.pages import list_js_fixtures, read_meta
from swbtools.paths import fixture_directory

log = logging.getLogger(__name__)

RUST_LOG = "warn,task-time=debug,swb_engine::document::pipeline=debug"
"""The log that the numbers come from. The logging costs time."""

LONG_TASK_MS = 50.0
"""The tasks of this time and more are summed (the Long Tasks API's threshold)."""

TIMEOUT_S = 200.0
"""The tool kills swb after this time."""

LIMIT_WARNINGS = (
    "the time limit was exceeded",
    "the scripts of the document stop",
    "the scripts of the page's frames stop",
    "reached the heap limit",
)
"""Parts of the warnings of swb that say a script limit acted."""

# The name of a task starts without a space: the lines of one task's parts
# ("  the body 1 ms, ...") start with spaces and are not tasks. Names such as
# "the focus fixup" are tasks.
TASK = re.compile(r"task-time\] (\S.*?): ([\d.]+) ms$", re.M)
BUDGET = re.compile(r"the long-task budget: level ([\d.]+) s of ")
PIPELINE = re.compile(r"\] (layout|style): ([\d.]+)(ns|µs|ms|s)$", re.M)
GC_IN_TASK = re.compile(r"the task collected garbage (\d+) time\(s\), the last pause ([\d.]+) ms")
GC_AFTER_TASK = re.compile(r"garbage collection after a task: ([\d.]+) ms")
UNIT_MS = {"ns": 1e-6, "µs": 1e-3, "ms": 1.0, "s": 1000.0}


@dataclass(frozen=True)
class LogNumbers:
    """What swb's log says about a load."""

    tasks: int = 0
    task_ms: float = 0.0
    longest_ms: float = 0.0
    longest_name: str = ""
    long_tasks: int = 0
    long_ms: float = 0.0
    """The sum of the tasks of `LONG_TASK_MS` and more."""
    layouts: int = 0
    layout_ms: float = 0.0
    styles: int = 0
    style_ms: float = 0.0
    collections: int = 0
    gc_ms: float = 0.0
    """The pauses, estimated: the last pause of a task times its collections."""
    budget_s: float = 0.0
    """The highest level of the budget of long tasks."""
    limits: tuple[str, ...] = field(default=())
    """The warnings of limits that acted, without repeats."""


def parse_log(text: str) -> LogNumbers:
    """Reads the numbers from the log of one load."""
    tasks = [(float(m[2]), m[1]) for m in TASK.finditer(text)]
    longest_ms, longest_name = max(tasks, default=(0.0, ""))
    long = [ms for ms, _ in tasks if ms >= LONG_TASK_MS]
    pipeline: dict[str, list[float]] = {"layout": [], "style": []}
    for m in PIPELINE.finditer(text):
        pipeline[m[1]].append(float(m[2]) * UNIT_MS[m[3]])
    in_tasks = [(int(m[1]), float(m[2])) for m in GC_IN_TASK.finditer(text)]
    after = [float(m[1]) for m in GC_AFTER_TASK.finditer(text)]
    limits: list[str] = []
    for line in text.splitlines():
        if " WARN " in line:
            message = line.split("] ", 1)[-1]
            if any(part in message for part in LIMIT_WARNINGS) and message not in limits:
                limits.append(message)
    return LogNumbers(
        tasks=len(tasks),
        task_ms=sum(ms for ms, _ in tasks),
        longest_ms=longest_ms,
        longest_name=longest_name,
        long_tasks=len(long),
        long_ms=sum(long),
        layouts=len(pipeline["layout"]),
        layout_ms=sum(pipeline["layout"]),
        styles=len(pipeline["style"]),
        style_ms=sum(pipeline["style"]),
        collections=sum(n for n, _ in in_tasks) + len(after),
        gc_ms=sum(n * ms for n, ms in in_tasks) + sum(after),
        budget_s=max((float(m[1]) for m in BUDGET.finditer(text)), default=0.0),
        limits=tuple(limits),
    )


@dataclass(frozen=True)
class Load:
    """One run of swb on a fixture."""

    returncode: int
    wall_s: float
    cpu_s: float
    peak_mib: float
    """From `ru_maxrss` of the child: at least the memory of this process."""
    numbers: LogNumbers


def command_for(
    binary: Path, name: str, cores: str | None, settle_ms: int | None, boxes: Path
) -> list[str]:
    """The command line of the load of the JavaScript fixture `name`."""
    directory = fixture_directory(name, True)
    meta = read_meta(directory)
    options = swb_js_options(True, meta.captured)
    if settle_ms is not None:
        if "--settle-ms" in options:
            options[options.index("--settle-ms") + 1] = str(settle_ms)
        else:
            options += ["--settle-ms", str(settle_ms)]
    width, height = meta.viewport
    pin = ["taskset", "-c", cores] if cores else []
    return [
        *pin,
        str(binary),
        "--headless",
        "--replay",
        str(directory),
        "--test-fonts",
        "--size",
        f"{width}x{height}",
        *options,
        "--dump-boxes",
        str(boxes),
        meta.url,
    ]


def measure(command: list[str]) -> Load:
    """Runs `command` and returns its time, CPU time, memory and the numbers of its log.
    The tool kills the process after `TIMEOUT_S`."""
    env = dict(os.environ, RUST_LOG=RUST_LOG)
    leftovers.guard()
    with tempfile.TemporaryFile() as output:
        start = time.monotonic()
        process = subprocess.Popen(
            command,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=output,
            stdin=subprocess.DEVNULL,
            start_new_session=True,
        )
        watchdog = threading.Timer(TIMEOUT_S, os.killpg, (process.pid, signal.SIGKILL))
        watchdog.start()
        try:
            _, status, usage = os.wait4(process.pid, 0)
        except BaseException:
            os.killpg(process.pid, signal.SIGKILL)
            os.waitpid(process.pid, 0)
            raise
        finally:
            watchdog.cancel()
        wall = time.monotonic() - start
        process.returncode = os.waitstatus_to_exitcode(status)
        output.seek(0)
        text = output.read().decode("utf-8", errors="replace")
    return Load(
        process.returncode,
        wall,
        usage.ru_utime + usage.ru_stime,
        usage.ru_maxrss / 1024,
        parse_log(text),
    )


def best_load(
    command: list[str], runs: int, measure: Callable[[list[str]], Load] = measure
) -> Load:
    """The run with the least wall time of `runs`; a run that failed only if all did."""
    loads = [measure(command) for _ in range(runs)]
    return min(loads, key=lambda load: (load.returncode != 0, load.wall_s))


COLUMNS = (
    "Fixture",
    "Wall s",
    "CPU s",
    "Longest task ms",
    "name",
    "Tasks >= 50 ms s",
    "Layouts",
    "Layout ms",
    "Styles",
    "Style ms",
    "GCs",
    "GC ms",
    "Budget s",
    "Peak MiB",
    "Warnings",
)


def table(results: dict[str, Load]) -> str:
    """The results as a Markdown table, one row per fixture."""
    lines = ["| " + " | ".join(COLUMNS) + " |", "|" + "---|" * len(COLUMNS)]
    for name, load in results.items():
        n = load.numbers
        warnings = [f"exit {load.returncode}"] if load.returncode != 0 else []
        warnings += n.limits
        cells = [
            name,
            f"{load.wall_s:.2f}",
            f"{load.cpu_s:.2f}",
            f"{n.longest_ms:.0f}",
            n.longest_name.replace("|", "\\|")[:60],
            f"{n.long_ms / 1000:.2f}",
            str(n.layouts),
            f"{n.layout_ms:.0f}",
            str(n.styles),
            f"{n.style_ms:.0f}",
            str(n.collections),
            f"{n.gc_ms:.0f}",
            f"{n.budget_s:.1f}",
            f"{load.peak_mib:.0f}",
            "; ".join(warnings).replace("|", "\\|") or "-",
        ]
        lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def load_times(
    names: list[str],
    cores: str | None,
    runs: int,
    binary: Path | None,
    settle_ms: int | None,
    as_json: bool,
) -> int:
    """Measures the fixtures (all if `names` is empty) and prints the table or JSON."""
    found = swb.find_swb(binary)
    if found is None:
        log.error("swb binary not found; build it (`just build`) or pass --swb PATH")
        return 1
    if cores and shutil.which("taskset") is None:
        log.error("--cores needs taskset")
        return 1
    known = list_js_fixtures()
    unknown = [name for name in names if name not in known]
    if unknown:
        log.error("unknown JavaScript fixture: %s", ", ".join(unknown))
        return 2
    results: dict[str, Load] = {}
    with tempfile.TemporaryDirectory() as scratch:
        for name in names or known:
            command = command_for(found, name, cores, settle_ms, Path(scratch) / "boxes.json")
            log.info("%s: %d run(s)", name, runs)
            results[name] = best_load(command, runs)
    if as_json:
        print(json.dumps({name: asdict(load) for name, load in results.items()}, indent=2))
    else:
        print(table(results))
    return 1 if any(load.returncode != 0 for load in results.values()) else 0
