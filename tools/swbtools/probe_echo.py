"""The `r/` paths of a case with `"cache": true` (M31 step 2): a URL that says how the case
server answers it.

`r/NAME?KEY=VALUE&...`, relative to the case folder. Keys, each percent-encoded:

- `h`: a response header, `Name: value` (repeatable).
- `n`: a header of the 304 answer (repeatable); without `n` a 304 has the headers of `h`
  without `Content-Type`.
- `b`: the body (default `$N`); `$N` is the number of the request of this path, from 1.
- `s`: the status (default 200); `m`: the status for other methods than `GET` and `HEAD`.
- `d`: a delay before the answer, in ms; `dm`: the one for other methods than `GET` and `HEAD`.
- `cut=1`: the `Content-Length` promises 100 bytes more, and the connection closes.
- `k`: any text, to tell URLs apart.

A conditional request gets a 304 if `h` has the `ETag` of its `If-None-Match`, or, without
that header, the `Last-Modified` of its `If-Modified-Since`.

The server of the swb tests answers the same paths (`crates/automation/tests/common/probe_echo.rs`).
"""

from collections.abc import Mapping
from dataclasses import dataclass
from urllib.parse import parse_qsl

PREFIX = "r/"
MAX_DELAY_MS = 5000


@dataclass(frozen=True)
class Answer:
    """What the server sends."""

    status: int
    headers: list[tuple[str, str]]
    body: bytes
    delay_ms: int = 0
    cut: bool = False


def _header(text: str) -> tuple[str, str]:
    name, _, value = text.partition(":")
    return name.strip(), value.strip()


def _value(headers: list[tuple[str, str]], name: str) -> str | None:
    return next((v for n, v in headers if n.lower() == name), None)


def is_confirmed(headers: list[tuple[str, str]], request: Mapping[str, str]) -> bool:
    """True if the condition of a request fits the response `headers`."""
    tag = request.get("If-None-Match")
    if tag is not None:
        return tag == _value(headers, "etag")
    since = request.get("If-Modified-Since")
    return since is not None and since == _value(headers, "last-modified")


def answer(query: str, method: str, request: Mapping[str, str], count: int) -> Answer:
    """The answer to the request number `count` of a path with `query`."""
    pairs = parse_qsl(query, keep_blank_values=True)
    given = dict(pairs)
    headers = [_header(v) for k, v in pairs if k == "h"]
    reads = method in ("GET", "HEAD")
    wait = given.get("d", "0") if reads else given.get("dm", given.get("d", "0"))
    delay = min(int(wait), MAX_DELAY_MS)
    if reads and is_confirmed(headers, request):
        confirming = [_header(v) for k, v in pairs if k == "n"]
        if not confirming:
            confirming = [(n, v) for n, v in headers if n.lower() != "content-type"]
        return Answer(304, confirming, b"", delay)
    status = given.get("s", "200") if reads else given.get("m", given.get("s", "200"))
    body = given.get("b", "$N").replace("$N", str(count)).encode()
    return Answer(int(status), headers, body, delay, given.get("cut") == "1")
