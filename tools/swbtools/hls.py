"""HLS playlists in a capture: the URIs that a playlist lists.

`capture --hls-all` (M15 step 1a) makes the capture fetch, after the page's
own requests and the steps, every URI that the recorded playlists list, in
the same browser context. The URIs of a video on a CDN are signed per visit
(Mux: `signature` and `expires` in the query), so a fixture that has the
playlists of one visit and the segments of another visit would not replay:
the segments must come from the visit of the playlists. The page itself
fetches only what its player needs (one rendition, the first segments).

The playlist syntax is RFC 8216 <https://www.rfc-editor.org/rfc/rfc8216>:
a line that is not blank and does not start with `#` is a URI (a segment or,
in a master playlist, a media playlist); the tags with an attribute list can
have a `URI="..."` attribute.
"""

import logging
import re
from urllib.parse import urljoin

from swbtools.manifest import Entry, Fixture, body_path
from swbtools.routing import Recorder

log = logging.getLogger(__name__)

_URI_TAGS = (
    "#EXT-X-MAP:",
    "#EXT-X-MEDIA:",
    "#EXT-X-I-FRAME-STREAM-INF:",
    "#EXT-X-KEY:",
    "#EXT-X-SESSION-KEY:",
    "#EXT-X-PART:",
    "#EXT-X-PRELOAD-HINT:",
    "#EXT-X-RENDITION-REPORT:",
    "#EXT-X-SESSION-DATA:",
)
"""Tags whose attribute list can have a `URI` (RFC 8216 section 4.3 and its
second edition, draft-pantos-hls-rfc8216bis)."""

_URI_ATTRIBUTE = re.compile(r'(?:^|[:,])URI="([^"]*)"')

MAX_PLAYLIST_BYTES = 4_000_000
"""A response above this size is not a playlist (it is not parsed)."""

MAX_URIS = 5000
"""The most URIs that one capture fetches from the playlists: a hostile or
endless playlist does not make the tool download for ever."""


def is_playlist(body: bytes) -> bool:
    """True if `body` is an HLS playlist: it starts with `#EXTM3U` (after an
    optional byte order mark and blank space)."""
    if len(body) > MAX_PLAYLIST_BYTES:
        return False
    return body.lstrip(b"\xef\xbb\xbf \t\r\n").startswith(b"#EXTM3U")


def playlist_uris(text: str, base_url: str) -> list[str]:
    """The absolute URIs that the playlist `text` (at `base_url`) lists, in
    order, without repeats: the lines that are URIs, and the `URI`
    attributes of the tags of `_URI_TAGS`. A `data:` URI and a key with
    `METHOD=NONE` are left out. A fragment is dropped."""
    found: dict[str, None] = {}  # an ordered set
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith("#"):
            if not line.startswith(_URI_TAGS):
                continue
            if "METHOD=NONE" in line and line.startswith(("#EXT-X-KEY:", "#EXT-X-SESSION-KEY:")):
                continue
            match = _URI_ATTRIBUTE.search(line)
            if match is None or not match.group(1):
                continue
            line = match.group(1)
        if line.startswith("data:"):
            continue
        url = urljoin(base_url, line).split("#", 1)[0]
        if url.startswith(("http://", "https://")):
            found[url] = None
    return list(found)


def _new_playlists(fixture: Fixture, checked: set[tuple[str, str, str]]) -> list[tuple[Entry, str]]:
    """The recorded `GET` responses with status 200 that are playlists and
    are not in `checked`, with their text. Every entry it looks at goes into
    `checked`, so each body is read at most once per capture; a body above
    `MAX_PLAYLIST_BYTES` is not read."""
    out = []
    for key, entry in list(fixture.entries.items()):
        if key in checked:
            continue
        checked.add(key)
        if entry.method != "GET" or entry.status != 200:
            continue
        path = body_path(fixture.path, entry.body)
        try:
            if path.stat().st_size > MAX_PLAYLIST_BYTES:
                continue
            body = path.read_bytes()
        except OSError:
            continue
        if is_playlist(body):
            out.append((entry, body.decode("utf-8", errors="replace")))
    return out


async def fetch_playlist_uris(
    recorder: Recorder, referer: str, max_uris: int = MAX_URIS
) -> tuple[list[str], list[str]]:
    """Fetches every URI that the playlists of the fixture list and that the
    fixture does not have, and every URI that the new playlists list in
    turn, in the browser context of `recorder` (the cookies of the visit).
    A request carries `Referer` and `Origin` of the page at `referer`, as the
    page's own requests. Returns the URLs fetched and the URLs that failed.
    At most `max_uris` fetches."""
    origin = "/".join(referer.split("/", 3)[:3])
    headers = {"referer": referer, "origin": origin}
    fetched: list[str] = []
    failed: list[str] = []
    checked: set[tuple[str, str, str]] = set()
    while True:
        pending: dict[str, None] = {}  # an ordered set
        for entry, text in _new_playlists(recorder.fixture, checked):
            for uri in playlist_uris(text, entry.url):
                if recorder.fixture.get(uri) is None:
                    pending[uri] = None
        if not pending:
            break
        for uri in pending:
            if len(fetched) + len(failed) >= max_uris:
                log.warning("limit of %d playlist URIs reached", max_uris)
                return fetched, failed
            entry = await recorder.fetch_record(uri, "GET", headers)
            (fetched if entry is not None and 200 <= entry.status < 300 else failed).append(uri)
    return fetched, failed
