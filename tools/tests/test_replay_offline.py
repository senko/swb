"""`replay` keeps Chromium offline also for WebSockets (M16 step 3c, docs/testing.md
"Replay offline"): a page's `WebSocket` to a host name or to an address does not leave
the machine, and one to the loopback (a local server) works. The test needs no network:
the hosts are the reserved `.test` name and the documentation address 192.0.2.1, and a
server on 127.0.0.1 counts what arrives."""

import asyncio
import json
import re
import threading
from pathlib import Path

import pytest
from websockets.sync.server import ServerConnection, serve

from swbtools import browser
from swbtools.manifest import Fixture
from swbtools.pages import FixtureMeta, write_meta
from swbtools.replay import parse_live_route, replay

# The page opens each socket and reports `open`, or `closed` with the time that it took.
PAGE = """<!DOCTYPE html><script>
window.results = {};
function open(name, url) {
  const t0 = performance.now();
  try {
    const ws = new WebSocket(url);
    ws.onopen = () => { window.results[name] = {state: 'open'}; ws.close(); };
    ws.onclose = (e) => {
      window.results[name] ??= {state: 'closed', code: e.code,
                                ms: Math.round(performance.now() - t0)};
    };
  } catch (e) { window.results[name] = {state: 'throw', name: e.name}; }
}
%OPENS%
</script>"""


def make_fixture(root: Path, opens: str) -> None:
    fixture = root / "fixtures" / "js" / "page"
    fixture.mkdir(parents=True)
    recorded = Fixture(fixture)
    # A loopback page: no public-to-private check applies to its sockets.
    body = PAGE.replace("%OPENS%", opens).encode()
    recorded.record("GET", "http://127.0.0.1:8/", 200, [("content-type", "text/html")], body)
    recorded.save()
    write_meta(
        fixture,
        FixtureMeta("http://127.0.0.1:8/", "2031-05-06T07:08:09Z", (400, 300), "test", True),
    )


def test_the_offline_switches_name_the_resolver_the_proxy_and_the_loopback() -> None:
    args = browser.OFFLINE_ARGS
    rules = next(a for a in args if a.startswith("--host-resolver-rules="))
    assert "MAP * ~NOTFOUND" in rules and "EXCLUDE 127.0.0.1" in rules
    assert "--proxy-server=http://127.0.0.1:9" in args
    assert any(a.startswith("--proxy-bypass-list=") and "127.0.0.1" in a for a in args)


def test_chromium_args_add_the_offline_switches_only_when_asked() -> None:
    plain = browser.chromium_args(["--x"])
    assert plain == [*browser.CHROMIUM_ARGS, "--x"]
    offline = browser.chromium_args(["--x"], offline=True)
    assert offline == [*browser.CHROMIUM_ARGS, *browser.OFFLINE_ARGS, "--x"]
    assert browser.chromium_args(offline=True)[-len(browser.OFFLINE_ARGS) :] == browser.OFFLINE_ARGS


def _session_calls(source: str) -> list[str]:
    """The text of each `browser.session(...)` call in `source` (up to its closing
    parenthesis)."""
    calls = []
    for match in re.finditer(r"browser\.session\(", source):
        depth, end = 1, match.end()
        while depth and end < len(source):
            depth += {"(": 1, ")": -1}.get(source[end], 0)
            end += 1
        calls.append(source[match.start() : end])
    return calls


def test_every_chromium_run_on_a_replay_is_offline() -> None:
    # A module that attaches a `Replayer` to its page must start Chromium offline in
    # every `browser.session` call. `capture` is the network on purpose: it has no
    # `Replayer` for its first load.
    tools = Path(__file__).resolve().parents[1]
    checked = 0
    for path in [*(tools / "swbtools").glob("*.py"), *(tools / "player").glob("*.py")]:
        source = path.read_text(encoding="utf-8")
        if "Replayer(" not in source or path.name == "routing.py":
            continue
        for call in _session_calls(source):
            checked += 1
            assert "offline=" in call, f"{path.name}: {call}"
    assert checked >= 10


@pytest.mark.usefixtures("chromium")
def test_a_websocket_of_a_replayed_page_does_not_leave_the_machine(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen: list[str] = []

    def handler(connection: ServerConnection) -> None:
        seen.append(connection.request.path if connection.request else "")

    # The server listens on every loopback address (127.0.0.2 reaches it too): a request
    # to an address that the rules do not except would arrive, which shows that the rules
    # act. A server of the machine's own address is the nearest thing to the network.
    with serve(handler, "0.0.0.0", 0) as server:
        port = server.socket.getsockname()[1]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        make_fixture(
            tmp_path,
            f"open('name', 'ws://socket.example.test:{port}/x');"
            f"open('literal', 'ws://192.0.2.1:{port}/x');"
            f"open('address', 'ws://127.0.0.2:{port}/address');"
            f"open('secure', 'wss://socket.example.test/x');"
            f"open('local', 'ws://127.0.0.1:{port}/local');",
        )
        monkeypatch.setenv("SWB_ROOT", str(tmp_path))
        # A live route (that matches nothing) turns the local network checks off, as it
        # does when the live server is used: a replayed page counts as public.
        route = parse_live_route("nothing-matches=http://127.0.0.1:9/")
        records, _, _ = asyncio.run(
            replay("page", "", [({"wait": 2500},)], "JSON.stringify(window.results)",
                   50, system_fonts=True, live_routes=[route])
        )  # fmt: skip
        server.shutdown()
    results = records[-1]
    assert results["local"] == {"state": "open"}
    for name in ("name", "literal", "address", "secure"):
        # A host that the rules do not except fails at once (a blackholed address would
        # take the connection timeout, minutes) and the server saw no such request:
        # `address` (127.0.0.2) reaches the server without the switches.
        assert results[name]["state"] == "closed", (name, results)
        assert results[name]["code"] == 1006 and results[name]["ms"] < 2000, (name, results)
    assert seen == ["/local"], json.dumps(seen)
