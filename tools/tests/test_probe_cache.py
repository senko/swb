"""The probe cases with `cache` (M31 step 2): the URLs that say how the server answers, and the
server of such a case."""

import http.client
import json
from urllib.parse import urlencode, urlsplit

import pytest

from swbtools.probe_cases import ProbeError, parse_cases
from swbtools.probe_echo import answer
from swbtools.probe_server import CaseServer, serve_case


def _query(*pairs: tuple[str, str]) -> str:
    return urlencode(pairs)


def test_an_url_says_the_answer():
    query = _query(("h", "X-A: 1"), ("h", "X-A:2"), ("s", "404"), ("b", "n$N"), ("d", "7"))
    given = answer(query, "GET", {}, 3)
    assert (given.status, given.body, given.delay_ms, given.cut) == (404, b"n3", 7, False)
    assert given.headers == [("X-A", "1"), ("X-A", "2")]
    assert answer("", "GET", {}, 2).body == b"2"
    assert answer(_query(("d", "999999")), "GET", {}, 1).delay_ms == 5000
    other = answer(_query(("s", "200"), ("m", "500"), ("d", "9"), ("dm", "1")), "POST", {}, 1)
    assert (other.status, other.delay_ms) == (500, 1)


@pytest.mark.parametrize(
    ("request_headers", "status"),
    [
        ({"If-None-Match": '"t"'}, 304),
        ({"If-None-Match": '"z"'}, 200),
        ({"If-Modified-Since": "then"}, 304),
        ({"If-Modified-Since": "now"}, 200),
        ({"If-None-Match": '"z"', "If-Modified-Since": "then"}, 200),
        ({}, 200),
    ],
)
def test_a_condition_that_fits_gets_a_304(request_headers, status):
    query = _query(("h", 'ETag: "t"'), ("h", "Last-Modified: then"), ("h", "Content-Type: a/b"))
    given = answer(query, "GET", request_headers, 1)
    assert given.status == status
    assert (len(given.headers) == 2) == (status == 304)
    # Another method has no condition, and `n` names the headers of the 304.
    assert answer(query, "POST", request_headers, 1).status == 200
    if status == 304:
        named = answer(query + "&" + _query(("n", "X-B: 1")), "GET", request_headers, 1)
        assert named.headers == [("X-B", "1")]


def _cases(**case):
    file = {
        "javascript": True,
        "cache": True,
        "resources": {"__lib.js": {"text": "1"}},
        "cases": [{"name": "c", "html": "x", "measure": [{"js": "1"}], **case}],
    }
    return parse_cases(json.dumps(file))


def test_the_keys_of_a_file_belong_to_its_cases():
    (case,) = _cases(resources={"a.txt": {"text": "a"}}, steps=[{"goto": "u"}, {"reload": True}])
    assert case.cache
    assert [r.name for r in case.resources] == ["__lib.js", "a.txt"]
    with pytest.raises(ProbeError, match='goto needs "window": true'):
        _cases(cache=False, steps=[{"goto": "u"}])
    with pytest.raises(ProbeError, match="xkey"):
        _cases(steps=[{"xkey": "F5"}])


def test_the_server_of_a_case_with_cache(tmp_path):
    headers = {"ETag": '"t"', "Cache-Control": "max-age=9"}
    (case,) = _cases(resources={"a.html": {"text": "page", "headers": headers}})
    server = CaseServer(tmp_path)
    try:
        _page, url = serve_case(case, 3, tmp_path, server)
        parts = urlsplit(url)

        def call(path, request_headers=None):
            connection = http.client.HTTPConnection(parts.hostname, parts.port)
            connection.request("GET", f"/case-3/{path}", None, request_headers or {})
            response = connection.getresponse()
            body = response.read().decode()
            result = (response.status, response.getheader("Cache-Control"), body)
            connection.close()
            return result

        assert call("case-3.html") == (200, "no-store", "x")
        assert call("a.html") == (200, "max-age=9", "page")
        assert call("a.html", {"If-None-Match": '"t"'}) == (304, "max-age=9", "")
        assert call("r/b.txt?h=Cache-Control:%20private") == (200, "private", "1")
        assert call("r/b.txt", {"Cache-Control": "no-cache"}) == (200, None, "2")
        assert call("gone")[:2] == (404, "no-store")
        assert call("__lib.js")[0] == 200
        # The pages are in the log and do not clear it; names with `__` and the page of the
        # case are not.
        log = json.loads(call("__log")[2])
        names = ["a.html", "a.html", "r/b.txt", "r/b.txt", "gone"]
        assert [entry["path"] for entry in log] == names
        assert log[1]["headers"]["if-none-match"] == '"t"'
        assert log[3]["headers"]["cache-control"] == "no-cache"
    finally:
        server.close()
