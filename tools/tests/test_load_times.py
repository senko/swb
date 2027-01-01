"""`swbtools load-times`: the parser of swb's log and the table."""

from swbtools import load_times
from swbtools.load_times import Load, LogNumbers, parse_log

LOG = """\
[2027-01-01T10:00:00Z DEBUG task-time] https://x.test/a.js: 120.500 ms
[2027-01-01T10:00:00Z DEBUG task-time]   the body 119.000 ms, the microtasks 1.000 ms, the rest 0.500 ms
[2027-01-01T10:00:00Z DEBUG task-time]   the task collected garbage 2 time(s), the last pause 10.00 ms, live 5 KiB
[2027-01-01T10:00:00Z DEBUG task-time]   the long-task budget: level 0.700 s of 30 s
[2027-01-01T10:00:00Z DEBUG task-time] the focus fixup: 4.000 ms
[2027-01-01T10:00:00Z DEBUG task-time] a timer: 1700.000 ms
[2027-01-01T10:00:00Z DEBUG task-time]   the long-task budget: level 1.900 s of 30 s
[2027-01-01T10:00:00Z DEBUG task-time] garbage collection after a task: 3.00 ms, heap 12 KiB
[2027-01-01T10:00:00Z DEBUG swb_engine::document::pipeline] layout: 1.5s
[2027-01-01T10:00:00Z DEBUG swb_engine::document::pipeline] layout: 900µs
[2027-01-01T10:00:00Z DEBUG swb_engine::document::pipeline] style: 2.5ms
[2027-01-01T10:00:00Z DEBUG swb_engine::document::pipeline] style: full restyle after DOM changes
[2027-01-01T10:00:00Z WARN  console] a timer: terminated: the time limit was exceeded
[2027-01-01T10:00:00Z WARN  swb_web::runtime] the scripts of the document stop: the level of its long-task budget is 30.0 s of 30 s
"""  # noqa: E501


def test_the_log_gives_the_tasks_the_pipeline_and_the_collections():
    n = parse_log(LOG)
    assert (n.tasks, n.longest_name, n.longest_ms) == (3, "a timer", 1700.0)
    assert n.task_ms == 1824.5
    # Also a task whose name starts with "the "; the parts of a task are no tasks.
    assert (n.long_tasks, n.long_ms) == (2, 1820.5)
    assert (n.layouts, n.layout_ms) == (2, 1500.9)
    assert (n.styles, n.style_ms) == (1, 2.5)
    assert (n.collections, n.gc_ms) == (3, 23.0)
    assert n.budget_s == 1.9
    assert len(n.limits) == 2


def test_a_log_without_tasks_gives_zeros():
    assert parse_log("") == LogNumbers()


def test_the_best_run_is_the_fastest_that_succeeded():
    runs = iter([Load(1, 1.0, 1, 1, LogNumbers()), Load(0, 3.0, 1, 1, LogNumbers()),
                 Load(0, 2.0, 1, 1, LogNumbers())])  # fmt: skip
    best = load_times.best_load(["swb"], 3, lambda _: next(runs))
    assert (best.returncode, best.wall_s) == (0, 2.0)


def test_the_table_has_a_row_and_the_warnings():
    load = Load(0, 1.25, 1.0, 64.0, parse_log(LOG))
    header, _, row = load_times.table({"x": load}).splitlines()
    assert len(header.split(" | ")) == len(row.split(" | "))
    assert "| x | 1.25 | 1.00 | 1700 | a timer | 1.82 |" in row
    assert "the time limit was exceeded" in row


def test_the_command_pins_the_cores_and_sets_the_settle_time(tmp_path):
    command = load_times.command_for(tmp_path / "swb", "senko-rts", "14", 200, tmp_path / "b")
    assert command[:3] == ["taskset", "-c", "14"]
    assert command[command.index("--settle-ms") + 1] == "200"
    assert command[command.index("--replay") + 1].endswith("senko-rts")
