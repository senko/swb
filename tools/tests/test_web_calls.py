"""web-calls: the parts that need no swb binary."""

from pathlib import Path

from swbtools.web_calls import PAGE, best_of, parse_output, table, web_calls


def test_parse_output_reads_the_line_of_the_page():
    log = '[WARN] console] WEB-CALLS {"node.firstChild":31.5,"a(s)":120}\nother\n'
    assert parse_output(log) == {"node.firstChild": 31.5, "a(s)": 120}
    assert parse_output("nothing") == {}


def test_the_best_run_counts_and_the_ratio_is_last_to_first():
    old = best_of([{"a": 20.0, "b": 9.0}, {"a": 30.0, "b": 8.0}, {}])
    assert old == {"a": 20.0, "b": 8.0}
    text = table(["old", "new"], [old, {"a": 10.0}])
    assert "| Member (ns) | old | new | ratio |" in text
    assert "| `a` | 20 | 10 | 0.50 |" in text
    assert "| `b` | 8 | - | - |" in text
    assert "ratio" not in table(["old"], [old])


def test_a_missing_binary_is_an_error(tmp_path: Path):
    assert PAGE.is_file()
    assert web_calls([tmp_path / "swb"], None, 1) == 1
