"""`replay --live-route` (M16 step 1b, docs/testing.md "Live streams"): a request that
the fixture does not have goes to the live server. No network."""

import asyncio
import json
from pathlib import Path

import pytest

from swbtools.cli import build_parser
from swbtools.live_stream import LiveServer, Plan, file_recording
from swbtools.manifest import Fixture
from swbtools.pages import FixtureMeta, write_meta
from swbtools.replay import parse_live_route, replay, replay_command
from swbtools.routing import Replayer

STREAM = Path(__file__).resolve().parents[2] / "fixtures" / "media" / "live-mp3.mp3"


def test_a_route_is_a_regex_and_a_url() -> None:
    pattern, target = parse_live_route(r"strm\d+\.1\.fm/=http://127.0.0.1:5000/stream?a=1")
    assert pattern.search("https://strm112.1.fm/chilloutlounge_mobile_mp3")
    assert target == "http://127.0.0.1:5000/stream?a=1"
    for bad in ("no-url", "=http://x/", "(=http://x/"):
        with pytest.raises(ValueError, match="--live-route"):
            parse_live_route(bad)


def test_the_extra_disabled_feature_keeps_the_settings_list() -> None:
    from swbtools import browser

    switch = browser.disable_features("LocalNetworkAccessChecks")
    base = next(a for a in browser.CHROMIUM_ARGS if a.startswith("--disable-features="))
    assert switch.startswith(base + ",") and switch.endswith(",LocalNetworkAccessChecks")
    assert switch.count("--disable-features=") == 1


def test_the_command_line_takes_routes_and_a_bad_one_is_an_error(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    args = build_parser().parse_args(
        ["replay", "p", "--steps", "s.json", "--record", "1", "--live-route", "a=http://h/"]
    )
    assert args.live_route == ["a=http://h/"]
    steps = tmp_path / "s.json"
    steps.write_text("[]")
    assert replay_command("p", None, steps, "1", None, 50, True, live_route=["x"]) == 2
    assert "--live-route" in caplog.text


class Recording(Replayer):
    def __init__(self, fixture: Fixture, routes: tuple) -> None:
        super().__init__(fixture, routes=routes)
        self.sent: list[tuple[str, dict]] = []

    async def send(self, method: str, params: dict) -> None:
        self.sent.append((method, params))


def test_a_matching_request_is_continued_to_the_target(tmp_path: Path) -> None:
    fixture = Fixture(tmp_path)
    fixture.record("GET", "https://a.test/page", 200, [], b"x")
    replayer = Recording(fixture, (parse_live_route("strm.*mp3=http://127.0.0.1:9/s"),))

    def event(url: str) -> dict:
        return {"requestId": "r", "request": {"url": url, "method": "GET", "headers": {}}}

    asyncio.run(replayer.handle(event("https://strm112.1.fm/x_mp3")))
    asyncio.run(replayer.handle(event("https://a.test/page")))
    assert replayer.sent[0] == (
        "Fetch.continueRequest",
        {"requestId": "r", "url": "http://127.0.0.1:9/s"},
    )
    assert replayer.sent[1][0] == "Fetch.fulfillRequest"  # the page itself is from the fixture
    assert [(u, t) for _, u, t in replayer.routed] == [
        ("https://strm112.1.fm/x_mp3", "http://127.0.0.1:9/s")
    ]
    assert replayer.missing == []


PAGE = b"""<!DOCTYPE html><script>
// An audio element needs no CORS headers, as on the 1.fm page.
const a = new Audio();
a.preload = 'auto';
a.src = 'https://strm.test/live.mp3';
window.result = () => ({rs: a.readyState, duration: String(a.duration), error: a.error});
</script>"""


@pytest.mark.usefixtures("chromium")
def test_the_page_reads_the_live_stream_through_the_route(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "root"
    fixture = root / "fixtures" / "js" / "page"
    fixture.mkdir(parents=True)
    recorded = Fixture(fixture)
    recorded.record("GET", "https://fixture.test/", 200, [("content-type", "text/html")], PAGE)
    recorded.save()
    write_meta(
        fixture,
        FixtureMeta("https://fixture.test/", "2031-05-06T07:08:09Z", (400, 300), "test", True),
    )
    monkeypatch.setenv("SWB_ROOT", str(root))
    small = tmp_path / "s.mp3"
    small.write_bytes(STREAM.read_bytes()[:24000])
    with LiveServer(file_recording(small, 2.0, 12000.0), Plan(rate=4)) as server:
        route = parse_live_route(f"strm\\.test/={server.url}")
        records, missing, errors = asyncio.run(
            replay("page", "", [({"wait": 1500},)], "JSON.stringify(window.result())",
                   50, system_fonts=True, live_routes=[route])
        )  # fmt: skip
        connections = server.connections
    # The stream ended after 2 s of audio, so the element knows its duration.
    assert (missing, errors) == ([], [])
    assert records[-1]["rs"] == 4 and records[-1]["error"] is None
    assert 1.5 < float(records[-1]["duration"]) < 2.5
    assert len(connections) == 1 and connections[0].sent
    assert json.dumps(records)
