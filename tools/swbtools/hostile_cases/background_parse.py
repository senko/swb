"""Scripts that are parsed on other threads (ADR 0081; M30 step 5), in real time against the local
server of mode `large_scripts` (`serve_large_script`; the path decides):

- one script of 60 MiB, which the page parses itself (the background parse takes at most 16 MiB),
  beside small scripts;
- 1,000 scripts of 128 KiB at once: the results that wait stay below the bound, the page takes the
  rest;
- scripts that nest 300,000 levels deep: each thread finds the recursion limit;
- a page that leaves while 200 large scripts are parsed or wait;
- 16 sheets for print with six million values each, and 60 preloaded modules that are about 100
  times larger as a tree: nothing uses them, so their parsed forms do not pile up.

The page finds the port in the text `__PORT__`.
"""

import functools
import socketserver

from swbtools.hostile_cases.core import MIB, Page, case, doc, real_run

SERVER = "http://127.0.0.1:__PORT__/"


@functools.cache
def _functions(size: int) -> bytes:
    """A function expression whose body has about `size` bytes of small functions."""
    one = b"var f = function (a, b) { if (a > b) { return a * 2 + b; } return g(a, [b, 'x']); };\n"
    return b"(function (g) {\n" + one * (size // len(one)) + b"total++; })(null);\n"


@functools.cache
def _nest(depth: int) -> bytes:
    return b"total += 1000000; var deep = " + b"[" * depth + b"]" * depth + b";"


@functools.cache
def _arrows(size: int) -> bytes:
    """A module that exports a list of about `size` bytes of the shortest functions."""
    return b"export default [" + b"_=>1," * (size // 5) + b"];"


@functools.cache
def _values(size: int) -> bytes:
    """A sheet of one declaration with about `size` bytes of numbers of one digit."""
    return b"a { --b: " + b"1 " * (size // 2) + b"}"


def serve_large_script(handler: socketserver.StreamRequestHandler, request: list[str]) -> None:
    """The answers of the mode `large_scripts`: `/huge`, `/large`, `/arrows`, `/values` and `/deep`
    with any query."""
    path = request[0].split(" ")[1] if request else ""
    kind = "text/javascript"
    if path.startswith("/huge"):
        body = _functions(60 * MIB)
    elif path.startswith("/large"):
        body = _functions(MIB // 8)
    elif path.startswith("/arrows"):
        body = _arrows(MIB // 2)
    elif path.startswith("/values"):
        body = _values(6 * MIB)
        kind = "text/css"
    else:
        body = _nest(300_000)
    head = (
        f"HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n"
        "Access-Control-Allow-Origin: *\r\n"
        f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n"
    )
    handler.wfile.write(head.encode("latin-1"))
    handler.wfile.write(body)


def _page(scripts: str, end: str) -> Page:
    return Page(doc(f"<script>var total = 0;</script>{scripts}<script>{end}</script>"))


REPORT = "addEventListener('load', () => console.warn('total ' + total));"


@case(
    "A script of 60 MiB of functions between two small ones: no background parse (the limit is "
    "16 MiB), so no thread is busy with it; the page meets the heap limit when it runs it, as "
    "before",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=real_run(1000),
    server="large_scripts",
    expect_log="the heap limit was exceeded",
)
def background_parse_huge_script() -> Page:
    return _page(
        f"<script defer src='{SERVER}large?1'></script><script defer src='{SERVER}huge'></script>"
        f"<script defer src='{SERVER}large?2'></script>",
        REPORT,
    )


@case(
    "1,000 deferred scripts of 128 KiB at once: three threads parse them, the results that wait "
    "stay below 128 MiB, the page parses what no thread has begun; all run in order",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=real_run(1000),
    server="large_scripts",
    expect_log="total 1000",
)
def background_parse_thousand_scripts() -> Page:
    scripts = "".join(f"<script defer src='{SERVER}large?{i}'></script>" for i in range(1000))
    return _page(scripts, REPORT)


@case(
    "20 scripts and 20 modules with 300,000 nested brackets each: the threads meet the recursion "
    "limit, the page meets it again, each script is a `RangeError` and the page goes on",
    time_limit_s=20,
    rss_limit_mib=1024,
    swb_args=real_run(1000),
    server="large_scripts",
    expect_log=("Maximum call stack size exceeded", "total 1"),
)
def background_parse_deep_nest() -> Page:
    scripts = "".join(
        f"<script defer src='{SERVER}deep?{i}'></script>"
        f"<script defer type=module src='{SERVER}deep?m{i}'></script>"
        for i in range(20)
    )
    return _page(f"{scripts}<script defer src='{SERVER}large'></script>", REPORT)


@case(
    "A page with 200 deferred scripts of 128 KiB that leaves for the next such page, 20 times: "
    "the parses of the pages that have gone are dropped, and the last page loads",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=real_run(8000),
    server="large_scripts",
    expect_log="visit 20",
)
def background_parse_leaving_page() -> Page:
    scripts = "".join(f"<script defer src='{SERVER}large?{i}'></script>" for i in range(200))
    return _page(
        scripts,
        "const visit = Number(location.hash.slice(1)) || 0;"
        " if (visit < 20) setTimeout(() => {"
        " location.href = location.pathname + '?' + (visit + 1) + '#' + (visit + 1); }, 50);"
        " else addEventListener('load', () => console.warn('visit ' + visit + ' ' + total));",
    )


@case(
    "16 sheets with `media=print` of 6 MiB, each token a value of 48 bytes: the page does not use "
    "them, so no thread parses them (300 MiB for each one)",
    time_limit_s=30,
    rss_limit_mib=900,
    swb_args=real_run(2000),
    server="large_scripts",
    expect_log="total 0",
)
def background_parse_print_sheets() -> Page:
    links = "".join(
        f"<link rel=stylesheet media=print href='{SERVER}values?{i}'>" for i in range(16)
    )
    return _page(links, REPORT)


@case(
    "60 `modulepreload` links whose modules nobody imports, 0.5 MiB each and 60 to 100 MiB as a "
    "tree: the results stay below the bound and go after 10 s, and a script that comes later runs",
    time_limit_s=40,
    rss_limit_mib=650,
    swb_args=real_run(14_000),
    server="large_scripts",
    expect_log="total 1",
)
def background_parse_unused_modules() -> Page:
    links = "".join(f"<link rel=modulepreload href='{SERVER}arrows?{i}'>" for i in range(60))
    return _page(
        links,
        "setTimeout(() => { const late = document.createElement('script');"
        f" late.src = '{SERVER}large'; late.onload = () => console.warn('total ' + total);"
        " document.head.append(late); }, 12_000);",
    )
