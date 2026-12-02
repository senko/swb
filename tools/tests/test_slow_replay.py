"""`replay --slow` (docs/testing.md, "Slow replay"): the rule text, and late
answers in Chromium. No network."""

import asyncio
import json
from pathlib import Path

import pytest

from swbtools.cli import build_parser
from swbtools.manifest import Fixture
from swbtools.pages import FixtureMeta, write_meta
from swbtools.replay import join_init_scripts, replay, replay_command
from swbtools.routing import Replayer, SlowRule, parse_slow_rule


def test_a_rule_has_a_match_and_numbers():
    rule = parse_slow_rule(r"after=2,delay=300,rate=500000,match=/seg\d+\.m4s")
    assert (rule.after, rule.delay_ms, rule.rate, rule.stall) == (2, 300, 500000, False)
    assert rule.match.search("https://cdn.test/seg12.m4s?sig=1")
    assert not rule.match.search("https://cdn.test/init.mp4")


def test_a_rule_can_stall_and_the_regex_can_have_commas():
    rule = parse_slow_rule("stall,match=a(b,c)")
    assert rule.stall and rule.match.search("ab,c")
    assert rule.delay_for(1000) is None


@pytest.mark.parametrize(
    "text",
    [
        "delay=100",  # no match
        "match=",  # empty match
        "delay=x,match=a",  # not a number
        "speed=5,match=a",  # unknown key
        "rate=0,match=a",  # a rate of 0
        "match=(",  # bad regex
    ],
)
def test_bad_rules(text):
    with pytest.raises(ValueError, match="--slow"):
        parse_slow_rule(text)


EXAMPLES = Path(__file__).resolve().parents[2] / "crates/net/tests/data/slow-rules.json"


def test_the_examples_that_swbs_parser_reads_too():
    """swb's `--replay-slow` (`swb_net::SlowRule::parse`, M15 step 6b) reads the same
    text; its test `the_examples_of_the_replay_tool_read_the_same_way` reads this file."""
    examples = json.loads(EXAMPLES.read_text())
    assert len(examples) >= 8
    for example in examples:
        text = example["text"]
        if "rule" not in example:
            with pytest.raises(ValueError, match="--slow"):
                parse_slow_rule(text)
            continue
        want = example["rule"]
        rule = parse_slow_rule(text)
        assert (rule.after, rule.count, rule.delay_ms, rule.rate, rule.stall) == (
            want["after"],
            want["count"],
            want["delay"],
            want["rate"],
            want["stall"],
        ), text
        for probe in want["urls"]:
            found = rule.match.search(probe["url"]) is not None
            assert found == probe["matches"], (text, probe["url"])


def test_the_delay_is_the_fixed_part_plus_the_size_over_the_rate():
    rule = SlowRule(parse_slow_rule("match=x").match, delay_ms=200, rate=1000)
    assert rule.delay_for(500) == pytest.approx(0.7)
    assert SlowRule(rule.match).delay_for(10**9) == 0.0


def test_the_first_matching_rule_counts_the_request():
    replayer = Replayer(
        Fixture(Path("/nonexistent")),
        (parse_slow_rule("after=1,delay=100,match=seg"), parse_slow_rule("delay=900,match=.")),
    )
    assert replayer._slow_delay("https://a.test/seg1", 10) == (False, 0.0)
    assert replayer._slow_delay("https://a.test/seg2", 10) == (True, 0.1)
    # Not matched by the first rule: the second one applies from the start.
    assert replayer._slow_delay("https://a.test/other", 10) == (True, 0.9)


def test_count_0_makes_no_answer_late():
    replayer = Replayer(
        Fixture(Path("/nonexistent")), (parse_slow_rule("count=0,delay=100,match=seg"),)
    )
    answers = [replayer._slow_delay(f"https://a.test/seg{n}", 10)[0] for n in range(1, 4)]
    assert answers == [False, False, False]


def test_no_answer_is_later_than_one_hour():
    """As swb's parser: `delay` is clamped, and so is `delay` plus the time of `rate`."""
    assert parse_slow_rule("delay=99999999999,match=a").delay_ms == 3_600_000
    rule = parse_slow_rule("delay=3000000,rate=1,match=a")
    assert rule.delay_for(100_000) == 3600.0


def test_count_limits_the_late_answers():
    replayer = Replayer(
        Fixture(Path("/nonexistent")), (parse_slow_rule("after=1,count=2,delay=100,match=seg"),)
    )
    answers = [replayer._slow_delay(f"https://a.test/seg{n}", 10)[0] for n in range(1, 6)]
    assert answers == [False, True, True, False, False]


def test_the_command_line_takes_slow_rules_and_init_eval():
    args = build_parser().parse_args(
        ["replay", "p", "--steps", "s.json", "--record", "1", "--slow", "delay=5,match=a",
         "--slow", "stall,match=b", "--init-eval", "window.x = 1"]
    )  # fmt: skip
    assert args.slow == ["delay=5,match=a", "stall,match=b"]
    assert args.init_eval == ["window.x = 1"]


def test_init_eval_texts_end_before_the_init_script():
    # `window.o = {a: 1}` and then `(() => {...})()` with only a line break
    # between them parse as a call of the object.
    joined = join_init_scripts(["window.o = {a: 1}"], "(() => {})();")
    assert joined == "window.o = {a: 1};\n(() => {})();"
    assert join_init_scripts([], "(() => {})();") == "(() => {})();"
    assert join_init_scripts(["a()", "b()"], "") == "a();\nb();\n"


def test_a_bad_slow_rule_is_an_error_message(tmp_path, caplog):
    steps = tmp_path / "s.json"
    steps.write_text("[]")
    status = replay_command("p", None, steps, "1", None, 50, True, slow=["delay=1"])
    assert status == 2
    assert "match=REGEX is required" in caplog.text


PAGE = b"""<!DOCTYPE html><script>
window.times = {};
const t0 = performance.now();
async function get(name) {
  const start = performance.now() - t0;
  const response = await fetch('/' + name);
  await response.arrayBuffer();
  window.times[name] = [Math.round(start), Math.round(performance.now() - t0)];
}
(async () => {
  await get('a.bin'); await get('seg1.m4s'); await get('seg2.m4s'); await get('seg3.m4s');
  window.done = true;
})();
</script>"""


@pytest.mark.usefixtures("chromium")
def test_late_answers_in_chromium(tmp_path, monkeypatch):
    root = tmp_path / "root"
    fixture = root / "fixtures" / "js" / "page"
    fixture.mkdir(parents=True)
    recorded = Fixture(fixture)
    html = [("content-type", "text/html")]
    recorded.record("GET", "https://fixture.test/", 200, html, PAGE)
    for name in ("a.bin", "seg1.m4s", "seg2.m4s", "seg3.m4s"):
        recorded.record("GET", f"https://fixture.test/{name}", 200, [], b"x" * 20_000)
    recorded.save()
    write_meta(
        fixture,
        FixtureMeta("https://fixture.test/", "2031-05-06T07:08:09Z", (400, 300), "test", True),
    )
    monkeypatch.setenv("SWB_ROOT", str(root))
    rules = [parse_slow_rule("after=1,delay=300,rate=100000,match=seg")]
    steps = [({"wait": 1500},)]
    records, missing, errors = asyncio.run(
        replay("page", "", steps, "JSON.stringify({t: window.times, done: window.done})",
               50, system_fonts=True, slow=rules)
    )  # fmt: skip
    after = records[-1]
    # seg1 is the first matching request: at once. seg2 and seg3 each wait
    # 300 ms + 20000 / 100000 s = 500 ms.
    times = after["t"]
    assert times["seg1.m4s"][1] - times["seg1.m4s"][0] < 250
    for name in ("seg2.m4s", "seg3.m4s"):
        assert 450 <= times[name][1] - times[name][0] < 900
    assert after["done"] is True
    assert (missing, errors) == ([], [])
    assert json.dumps(records)  # records are JSON


class _Recording(Replayer):
    def __init__(self, fixture, slow):
        super().__init__(fixture, slow)
        self.sent: list[str] = []

    async def send(self, method, params):
        self.sent.append(method)


def test_a_stalled_request_gets_no_answer(tmp_path):
    fixture = Fixture(tmp_path)
    fixture.record("GET", "https://a.test/seg.m4s", 200, [], b"x")
    fixture.record("GET", "https://a.test/init.mp4", 200, [], b"y")
    replayer = _Recording(fixture, (parse_slow_rule("stall,match=seg"),))

    async def run():
        def event(url):
            return {"requestId": "r", "request": {"url": url, "method": "GET", "headers": {}}}

        await replayer.handle(event("https://a.test/init.mp4"))
        assert replayer.sent == ["Fetch.fulfillRequest"]
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(replayer.handle(event("https://a.test/seg.m4s")), 0.3)

    asyncio.run(run())
    assert replayer.sent == ["Fetch.fulfillRequest"]
    assert [(url, late) for _, url, late in replayer.served] == [
        ("https://a.test/init.mp4", 0.0),
        ("https://a.test/seg.m4s", None),
    ]
