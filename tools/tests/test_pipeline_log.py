"""The stage lines of the engine's log, as its source writes them, against the
two tools that count layouts and restyles with them."""

import re

import pytest

from swbtools import gui_latency, load_times, paths

SOURCE = paths.repo_root() / "crates/engine/src/document/pipeline.rs"


@pytest.mark.parametrize("stage", ["style", "layout"])
def test_tools_read_the_stage_lines_of_the_engine(stage: str) -> None:
    macro = re.compile(rf'log::debug!\("({stage}: [^"]*)", self\.timings\.{stage}\)')
    formats = macro.findall(SOURCE.read_text())
    assert formats, f"the engine logs no time of the stage {stage}"
    for text in formats:
        line = f"[2027-01-01T10:00:00Z DEBUG swb_engine::document::pipeline] {text}\n"
        line = line.replace("{:?}", "22.5ms")
        assert gui_latency.parse_stage(line) == (stage, 22.5)
        numbers = load_times.parse_log(line)
        assert getattr(numbers, f"{stage}s") == 1
        assert getattr(numbers, f"{stage}_ms") == 22.5
