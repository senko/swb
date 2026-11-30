"""`capture --hls-all` (docs/testing.md, "Capture a whole HLS stream"): the
URIs of a playlist, and a capture of a local site whose playlists and
segments are signed per visit. No network."""

import asyncio
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import ClassVar

import pytest

from swbtools import cli
from swbtools.capture import chromium_pass
from swbtools.hls import fetch_playlist_uris, is_playlist, playlist_uris
from swbtools.manifest import Fixture

MASTER = """#EXTM3U
#EXT-X-VERSION:5
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="Default",URI="audio/rendition.m3u8?s=1"
#EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO="a"
video/rendition.m3u8?s=1
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=100,URI="iframes.m3u8"
"""

MEDIA = """#EXTM3U
#EXT-X-TARGETDURATION:4
#EXT-X-KEY:METHOD=AES-128,URI="https://keys.test/k1",IV=0x01
#EXT-X-MAP:URI="init.m4s#frag"
#EXTINF:4,
0.m4s
#EXTINF:4,
../shared/1.m4s?x=2
#EXTINF:4,
data:text/plain;base64,AAAA
#EXTINF:4,
0.m4s
#EXT-X-ENDLIST
"""


def test_playlist_detection():
    assert is_playlist(b"#EXTM3U\n#EXT-X-VERSION:3\n")
    assert is_playlist(b"\xef\xbb\xbf\n #EXTM3U\n")
    assert not is_playlist(b"<!doctype html>")
    assert not is_playlist(b"")
    assert not is_playlist(b"#EXTM3U" + b"x" * 5_000_000)


def test_master_playlist_uris():
    base = "https://cdn.test/v/master.m3u8?sig=a"
    assert playlist_uris(MASTER, base) == [
        "https://cdn.test/v/audio/rendition.m3u8?s=1",
        "https://cdn.test/v/video/rendition.m3u8?s=1",
        "https://cdn.test/v/iframes.m3u8",
    ]


def test_media_playlist_uris():
    base = "https://cdn.test/v/video/rendition.m3u8"
    assert playlist_uris(MEDIA, base) == [
        "https://keys.test/k1",
        "https://cdn.test/v/video/init.m4s",
        "https://cdn.test/v/video/0.m4s",
        "https://cdn.test/v/shared/1.m4s?x=2",
    ]


def test_a_key_with_method_none_is_not_fetched():
    text = '#EXTM3U\n#EXT-X-KEY:METHOD=NONE,URI="k"\nseg.ts\n'
    assert playlist_uris(text, "https://a.test/p.m3u8") == ["https://a.test/seg.ts"]


class _FakeRecorder:
    """The part of `routing.Recorder` that `fetch_playlist_uris` uses: a
    fixture and `fetch_record`, which serves `site` (URL to body; a URL that
    is not in it fails) and counts the requests."""

    def __init__(self, fixture: Fixture, site: dict[str, str]) -> None:
        self.fixture = fixture
        self.site = site
        self.requests: list[str] = []

    async def fetch_record(self, url: str, method: str, headers: dict[str, str]):
        self.requests.append(url)
        if url not in self.site:
            return None
        return self.fixture.record(method, url, 200, [], self.site[url].encode())


def _recorder(tmp_path, recorded: dict[str, str], site: dict[str, str]) -> _FakeRecorder:
    fixture = Fixture(tmp_path)
    for url, body in recorded.items():
        fixture.record("GET", url, 200, [], body.encode())
    return _FakeRecorder(fixture, site)


def test_the_fetches_stop_at_the_limit(tmp_path):
    segments = "".join(f"#EXTINF:4,\n{i}.m4s\n" for i in range(10))
    recorder = _recorder(tmp_path, {"https://a.test/p.m3u8": "#EXTM3U\n" + segments}, {})
    fetched, failed = asyncio.run(fetch_playlist_uris(recorder, "https://a.test/", max_uris=3))
    assert (fetched, len(failed), len(recorder.requests)) == ([], 3, 3)


def test_a_cycle_of_playlists_ends(tmp_path):
    a = "https://a.test/a.m3u8"
    b = "https://a.test/b.m3u8"
    recorder = _recorder(
        tmp_path,
        {a: "#EXTM3U\nb.m3u8\n"},
        {b: "#EXTM3U\na.m3u8\nb.m3u8\n#EXTINF:4,\ns.m4s\n", "https://a.test/s.m4s": "x"},
    )
    fetched, failed = asyncio.run(fetch_playlist_uris(recorder, "https://a.test/"))
    assert fetched == [b, "https://a.test/s.m4s"]
    assert failed == []
    assert recorder.requests == fetched


def test_a_uri_with_byte_ranges_is_fetched_once(tmp_path):
    text = "#EXTM3U\n" + "".join(
        f"#EXT-X-BYTERANGE:100@{100 * i}\n#EXTINF:4,\nall.mp4\n" for i in range(5)
    )
    recorder = _recorder(
        tmp_path, {"https://a.test/p.m3u8": text}, {"https://a.test/all.mp4": "x" * 500}
    )
    fetched, _ = asyncio.run(fetch_playlist_uris(recorder, "https://a.test/"))
    assert fetched == ["https://a.test/all.mp4"]
    assert recorder.requests == fetched


def test_a_failed_fetch_is_not_tried_again(tmp_path):
    recorder = _recorder(tmp_path, {"https://a.test/p.m3u8": "#EXTM3U\ngone.m4s\n"}, {})
    fetched, failed = asyncio.run(fetch_playlist_uris(recorder, "https://a.test/"))
    assert (fetched, failed) == ([], ["https://a.test/gone.m4s"])
    assert recorder.requests == failed


def test_hls_all_needs_javascript():
    args = cli.build_parser().parse_args(["capture", "https://a.test/", "a", "--hls-all"])
    assert args.hls_all is True
    assert cli.cmd_capture(args) == 2


class _Site(BaseHTTPRequestHandler):
    """A page that fetches only the master playlist. The playlists and the
    segments carry the number of the visit (`v`); the server accepts only the
    segments of the latest visit."""

    visits: ClassVar[list[int]] = []
    seen: ClassVar[list[str]] = []

    def _send(self, status: int, body: bytes, kind: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        self.seen.append(self.path)
        path, _, query = self.path.partition("?")
        visit = query.removeprefix("v=")
        if path == "/":
            page = b"<!doctype html><script>fetch('/master.m3u8').then(r => r.text())</script>"
            self.visits.append(len(self.visits) + 1)
            self._send(200, page, "text/html")
        elif path == "/master.m3u8":
            v = len(self.visits)
            text = f"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.m3u8?v={v}\n"
            self._send(200, text.encode(), "application/vnd.apple.mpegurl")
        elif path == "/low.m3u8" and visit == str(len(self.visits)):
            text = f'#EXTM3U\n#EXT-X-MAP:URI="init.mp4?v={visit}"\n#EXTINF:4,\ns0.m4s?v={visit}\n'
            self._send(200, text.encode(), "application/vnd.apple.mpegurl")
        elif path in ("/init.mp4", "/s0.m4s") and visit == str(len(self.visits)):
            self._send(200, b"\x00\x01" + path.encode(), "video/mp4")
        else:
            self._send(403, b"old signature", "text/plain")

    def log_message(self, format: str, *args: object) -> None:
        pass


@pytest.fixture
def site() -> Iterator[tuple[str, list[str]]]:
    seen: list[str] = []
    handler = type("Site", (_Site,), {"seen": seen, "visits": []})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}", seen
    server.shutdown()


@pytest.mark.usefixtures("chromium")
def test_the_capture_fetches_the_uris_of_the_playlists(tmp_path, site):
    base, seen = site
    fixture = Fixture(tmp_path)
    asyncio.run(chromium_pass(fixture, f"{base}/", False, True, javascript=True, hls_all=True))
    urls = {entry.url.removeprefix(base) for entry in fixture.entries.values()}
    # The page asked for the master playlist only; the rest comes from it.
    assert urls == {
        "/",
        "/master.m3u8",
        "/low.m3u8?v=1",
        "/init.mp4?v=1",
        "/s0.m4s?v=1",
    }
    assert {entry.status for entry in fixture.entries.values()} == {200}
    assert seen.count("/master.m3u8") == 1


@pytest.mark.usefixtures("chromium")
def test_without_the_option_only_the_pages_requests_are_recorded(tmp_path, site):
    base, _ = site
    fixture = Fixture(tmp_path)
    asyncio.run(chromium_pass(fixture, f"{base}/", False, True, javascript=True))
    assert {entry.url.removeprefix(base) for entry in fixture.entries.values()} == {
        "/",
        "/master.m3u8",
    }
