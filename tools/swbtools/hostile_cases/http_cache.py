"""The HTTP cache (ADR 0084; M31 step 2), in real time with `--http-cache` against the local server
of mode `http_cache` (`serve_http_cache`; the path decides). A page from a file has an opaque origin
and no part of the cache, so each case goes to its page on the server (`PAGES`):

- 40 responses of 15 MiB: the cache holds 128 MiB of them;
- 20 bodies of 15 MiB that the page reads in parts at the same time: their copies share 32 MiB;
- 8,000 responses of one byte, asked for twice (`swb-net` has the test with 100,000);
- a `Vary` with 8,000 names, for 400 files that are asked for twice;
- 300 redirects that are stored and lead to themselves;
- 60 scripts with one file of 8 MiB at the same time: one download and one copy of the file;
- a page that reloads itself for ever.
"""

import socketserver
import time

from swbtools.hostile_cases.core import MIB, Page, case, doc, real_run

_GET = """
const get = async (url, options) => (await (await fetch(url, options)).text()).length;
const all = async (count, each, lanes = 6) => {
  let next = 0;
  const lane = async () => { while (next < count) await each(next++); };
  await Promise.all(Array.from({ length: lanes }, lane));
};
"""

PAGES = {
    "large": "(async () => { let sum = 0;"
    " await all(40, async (i) => { const n = await get('/big?' + i); sum += n; }, 2);"
    " const last = await get('/big?39', { cache: 'only-if-cached', mode: 'same-origin' });"
    " const old = await get('/big?0', { cache: 'only-if-cached', mode: 'same-origin' })"
    ".catch((e) => e.name); console.warn(`large ${(sum + last) >> 20} ${old}`); })();",
    "parts": "(async () => { const readers = await Promise.all(Array.from({ length: 20 },"
    " async (_, i) => (await fetch('/big?p' + i)).body.getReader())); let sum = 0;"
    " for (let open = readers; open.length;) { const parts = await Promise.all("
    "open.map((r) => r.read())); parts.forEach((p) => { sum += p.value?.length ?? 0; });"
    " open = open.filter((_, i) => !parts[i].done); }"
    " console.warn(`parts ${sum >> 20}`); })();",
    "tiny": "(async () => { let sum = 0; for (let n = 0; n < 2; n++)"
    " await all(8000, async (i) => { const n = await get('/tiny?' + i); sum += n; });"
    " console.warn(`tiny ${sum}`); })();",
    "vary": "(async () => { let sum = 0; for (let round = 0; round < 2; round++)"
    " await all(400, async (i) => { const n = await get('/vary?' + i,"
    " { headers: { 'x-7999': '1', 'x-a': '' + round } }); sum += n; });"
    " console.warn(`vary ${sum}`); })();",
    "loops": "(async () => { let errors = 0; for (let n = 0; n < 5; n++)"
    " await all(300, (i) => get('/loop?' + i).catch(() => { errors += 1; }));"
    " console.warn(`loops ${errors}`); })();",
    "scripts": "let loaded = 0; for (let i = 0; i < 60; i++) {"
    " const script = document.createElement('script'); script.src = '/script';"
    " script.onload = () => { loaded += 1; if (loaded === 60) console.warn('scripts 60'); };"
    " document.head.append(script); }",
    "reload": "const n = +(sessionStorage.n || 0) + 1; sessionStorage.n = n;"
    " if (n === 100) console.warn('reload 100');"
    " onload = () => setTimeout(() => location.reload());",
}


def serve_http_cache(handler: socketserver.StreamRequestHandler, request: list[str]) -> None:
    """The answers of the mode `http_cache`: `/page/NAME` is a page of `PAGES`, `/big` has 15 MiB,
    `/vary` has a `Vary` with 8,000 names, `/loop` redirects to itself, `/script` has 8 MiB after
    one second; any other path has one byte. All are fresh for 1,000 s."""
    path = request[0].split(" ")[1] if request else ""
    status, kind, more, body = "200 OK", "text/plain", "", b"x"
    if path.startswith("/page/"):
        kind = "text/html"
        script = PAGES.get(path.removeprefix("/page/"), "")
        body = doc(f"<p>page</p><script>{_GET}{script}</script>").encode()
    elif path.startswith("/big"):
        body = b"x" * (15 * MIB)
    elif path.startswith("/vary"):
        more = "Vary: " + ",".join(f"x-{n}" for n in range(8000)) + "\r\n"
    elif path.startswith("/loop"):
        status, more = "301 Moved Permanently", f"Location: {path}\r\n"
    elif path.startswith("/script"):
        time.sleep(1)
        kind, body = "text/javascript", b"/*" + b"x" * (8 * MIB) + b"*/"
    head = (
        f"HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nCache-Control: max-age=1000\r\n{more}"
        f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n"
    )
    handler.wfile.write(head.encode("latin-1"))
    handler.wfile.write(body)


def _run(settle_ms: int) -> tuple[str, ...]:
    return (*real_run(settle_ms), "--http-cache")


def _page(name: str) -> Page:
    return Page(doc(f"<script>location = 'http://127.0.0.1:__PORT__/page/{name}';</script>"))


@case(
    "40 responses of 15 MiB in the HTTP cache: it holds 128 MiB, the last one is there and the "
    "first one went",
    time_limit_s=40,
    rss_limit_mib=700,
    swb_args=_run(15_000),
    server="http_cache",
    expect_log="large 615 TypeError",
)
def http_cache_large_bodies() -> Page:
    return _page("large")


@case(
    "20 bodies of 15 MiB for the HTTP cache that the page reads in parts at the same time: the "
    "copies share 32 MiB, and the page gets every byte",
    time_limit_s=40,
    rss_limit_mib=700,
    swb_args=_run(15_000),
    server="http_cache",
    expect_log="parts 300",
)
def http_cache_bodies_in_parts() -> Page:
    return _page("parts")


@case(
    "8,000 responses of one byte for the HTTP cache, asked for twice",
    time_limit_s=40,
    rss_limit_mib=400,
    swb_args=_run(20_000),
    server="http_cache",
    expect_log="tiny 16000",
)
def http_cache_tiny_responses() -> Page:
    return _page("tiny")


@case(
    "400 responses with a `Vary` of 8,000 names, asked for twice with other headers: a lookup "
    "costs no more than the headers of the response",
    time_limit_s=40,
    rss_limit_mib=500,
    swb_args=_run(15_000),
    server="http_cache",
    expect_log="vary 800",
)
def http_cache_long_vary() -> Page:
    return _page("vary")


@case(
    "300 redirects that the HTTP cache stores and that lead to themselves, each followed 5 times: "
    "each ends after 20 redirects",
    time_limit_s=30,
    rss_limit_mib=400,
    swb_args=_run(10_000),
    server="http_cache",
    expect_log="loops 1500",
)
def http_cache_redirect_loops() -> Page:
    return _page("loops")


@case(
    "60 scripts with one file of 8 MiB at the same time, with the HTTP cache: one download and one "
    "copy of the file",
    time_limit_s=30,
    rss_limit_mib=800,
    swb_args=_run(8000),
    server="http_cache",
    expect_log="scripts 60",
)
def http_cache_shared_scripts() -> Page:
    return _page("scripts")


@case(
    "A page that reloads itself for ever, with the HTTP cache: 100 reloads, and the memory does "
    "not grow",
    time_limit_s=30,
    rss_limit_mib=400,
    swb_args=_run(8000),
    server="http_cache",
    expect_log="reload 100",
)
def http_cache_endless_reload() -> Page:
    return _page("reload")
