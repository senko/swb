"""`link rel=preload` (ADR 0084; M31 step 1), in real time against the local server of mode
`preloads` (`serve_preload`; the path decides):

- 20,000 links: the document takes 4,096 preloads, the others get `error`;
- 200 responses of 8 MiB that nobody takes, which arrive while the page is in a long task, and 300
  in 100 frames: 64 MiB of them stay for the whole page;
- 300 preloads that redirect in a loop;
- three elements with a file of 8 MiB in flight and 10,000 links for each file: one copy for all
  links;
- 200,000 links for one file that does not come, added and removed 5 times;
- a link that gets another `href` at each `error`, for ever, and one that gets another `href` every
  few milliseconds while the server does not answer: the page goes on, and nothing piles up.

The page finds the port in the text `__PORT__`.
"""

import socketserver
import time

from swbtools.hostile_cases.core import MIB, Page, case, doc, real_run

SERVER = "http://127.0.0.1:__PORT__/"

LINK = """
const counts = { load: 0, error: 0 };
function preload(href, doc = document) {
  const link = doc.createElement('link');
  Object.assign(link, { rel: 'preload', as: 'fetch', crossOrigin: '', href });
  link.onload = link.onerror = (e) => { counts[e.type] += 1; report(); };
  doc.head.append(link);
  return link;
}
"""


def serve_preload(handler: socketserver.StreamRequestHandler, request: list[str]) -> None:
    """The answers of the mode `preloads`: `/body` has 8 MiB, `/loop` redirects to itself,
    `/slow` has 8 MiB after 2 s, `/never` holds the connection, `/gone` is refused
    by CORS; any other path has one byte."""
    path = request[0].split(" ")[1] if request else ""
    status, more = "200 OK", "Access-Control-Allow-Origin: *\r\n"
    body = b"x"
    if path.startswith("/body"):
        body = b"x" * (8 * MIB)
    elif path.startswith("/slow"):
        time.sleep(2)
        body = b"/*" + b"x" * (8 * MIB) + b"*/"
    elif path.startswith("/loop"):
        status = "302 Found"
        more += f"Location: {path}\r\n"
    elif path.startswith("/never"):
        time.sleep(3600)
    elif path.startswith("/gone"):
        more = ""
    head = (
        f"HTTP/1.1 {status}\r\nContent-Type: text/plain\r\n{more}"
        f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n"
    )
    handler.wfile.write(head.encode("latin-1"))
    handler.wfile.write(body)


def _page(script: str, body: str = "") -> Page:
    return Page(doc(f"{body}<script>{LINK}{script}</script>"))


def _reports(total: int) -> str:
    """Logs the numbers of events when `total` links have theirs."""
    return (
        "function report() {"
        f" if (counts.load + counts.error === {total})"
        " console.warn(`load ${counts.load} error ${counts.error}`); }"
    )


@case(
    "20,000 preload links with different URLs: 4,096 requests, `error` for the rest",
    time_limit_s=30,
    rss_limit_mib=700,
    swb_args=real_run(12_000),
    server="preloads",
    expect_log="load 4096 error 15904",
)
def preload_links_thousands() -> Page:
    return _page(
        f"{_reports(20_000)} for (let i = 0; i < 20000; i++) preload('{SERVER}small?' + i);"
    )


@case(
    "200 preloads of 8 MiB that nobody takes, and a task of 3 s in which they arrive: 64 MiB of "
    "them stay, each link gets `load`",
    time_limit_s=30,
    rss_limit_mib=600,
    swb_args=real_run(10_000),
    server="preloads",
    expect_log="load 200 error 0",
)
def preload_links_large_bodies() -> Page:
    return _page(
        f"{_reports(200)} for (let i = 0; i < 200; i++) preload('{SERVER}body?' + i);"
        " document.body.offsetWidth;"
        " const end = performance.now() + 3000; while (performance.now() < end);"
    )


@case(
    "100 frames with 3 preloads of 8 MiB each that nobody takes: the documents of a page share "
    "the 64 MiB",
    time_limit_s=30,
    rss_limit_mib=700,
    swb_args=real_run(10_000),
    server="preloads",
    expect_log="load 300 error 0",
)
def preload_links_frames() -> Page:
    return _page(
        f"{_reports(300)} for (const frame of document.querySelectorAll('iframe'))"
        f" for (let i = 0; i < 3; i++) preload('{SERVER}body?' + i, frame.contentDocument);",
        "<iframe></iframe>" * 100,
    )


@case(
    "An image, a script and a style sheet of 8 MiB in flight, and 10,000 preload links for each of "
    "them: the links of a file wait for one request and cost no copy of it",
    time_limit_s=30,
    rss_limit_mib=400,
    swb_args=real_run(8000),
    server="preloads",
    expect_log="load 20000 error 10000",
)
def preload_links_join_elements() -> Page:
    return _page(
        f"{_reports(30_000)}"
        " const add = (tag, attributes) => document.head.append("
        "Object.assign(document.createElement(tag), attributes));"
        f" add('img', {{ src: '{SERVER}slow?image' }});"
        f" add('script', {{ src: '{SERVER}slow?script' }});"
        f" add('link', {{ rel: 'stylesheet', href: '{SERVER}slow?style' }});"
        " document.body.offsetWidth;"
        " for (const as of ['image', 'script', 'style']) for (let i = 0; i < 10000; i++) {"
        " const link = document.createElement('link');"
        f" Object.assign(link, {{ rel: 'preload', as, href: '{SERVER}slow?' + as }});"
        " link.onload = link.onerror = (e) => { counts[e.type] += 1; report(); };"
        " document.head.append(link); }"
    )


@case(
    "200,000 preload links for one file that does not come, added and removed 5 times: the time "
    "grows with their number, not with its square",
    time_limit_s=20,
    rss_limit_mib=1024,
    swb_args=real_run(8000),
    server="preloads",
    expect_log="removed 5",
)
def preload_links_many_removed() -> Page:
    return _page(
        "function report() {} const box = document.createElement('div');"
        " document.body.append(box); let n = 0;"
        " const channel = new MessageChannel(); channel.port1.onmessage = () => {"
        f" box.innerHTML = \"<link rel=preload as=fetch href='{SERVER}never'>\".repeat(200000);"
        " document.body.offsetWidth; box.textContent = ''; document.body.offsetWidth; n += 1;"
        " if (n < 5) channel.port2.postMessage(0); else console.warn('removed ' + n); };"
        " channel.port2.postMessage(0);"
    )


@case(
    "300 preloads that redirect in a loop: each ends after 20 redirects with `error`",
    time_limit_s=30,
    rss_limit_mib=400,
    swb_args=real_run(10_000),
    server="preloads",
    expect_log="load 0 error 300",
)
def preload_links_redirect_loops() -> Page:
    return _page(f"{_reports(300)} for (let i = 0; i < 300; i++) preload('{SERVER}loop?' + i);")


@case(
    "A link whose `error` handler gives it another `href` that fails too, for ever: the timers of "
    "the page go on, and its memory does not grow",
    time_limit_s=20,
    rss_limit_mib=400,
    swb_args=real_run(6000),
    server="preloads",
    expect_log="tick 20",
)
def preload_links_endless_errors() -> Page:
    return _page(
        "let n = 0; let ticks = 0; function report() {}"
        f" const link = preload('{SERVER}gone?0');"
        f" link.onerror = () => {{ n += 1; link.href = '{SERVER}gone?' + n; }};"
        " setInterval(() => { ticks += 1;"
        " if (ticks === 20 && n > 20) console.warn('tick ' + ticks); }, 200);"
    )


@case(
    "A link that gets another `href` 2,000 times while the server does not answer: the requests "
    "before are cancelled, so the table of preloads stays empty",
    time_limit_s=20,
    rss_limit_mib=400,
    swb_args=real_run(6000),
    server="preloads",
    expect_log="changed 2000",
)
def preload_links_changing() -> Page:
    return _page(
        f"function report() {{}} const link = preload('{SERVER}never?0'); let n = 0;"
        " const channel = new MessageChannel();"
        " channel.port1.onmessage = () => { n += 1;"
        f" link.href = '{SERVER}never?' + n; document.body.offsetWidth;"
        " if (n < 2000) channel.port2.postMessage(0); else console.warn('changed ' + n); };"
        " channel.port2.postMessage(0);"
    )
