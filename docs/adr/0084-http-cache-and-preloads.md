# ADR 0084: Preloads, and the HTTP cache

- Status: accepted (M31 step 1: preloads, and CORS for classic scripts; step 2: the HTTP cache,
  prefetches, and downloads that elements share without a preload)
- Date: 2027-01-02
- Applies to: `crates/net/src/loader/share.rs`, `crates/net/src/loader.rs`,
  `crates/engine/src/document/preload.rs`, `crates/web/src/scripts.rs`; `crates/net/src/cache/`,
  `crates/net/src/cached.rs`, `crates/engine/src/document/prefetch.rs`, `crates/swb/src/gui/mod.rs`
- Amends: ADR 0034 section 8 (the fetch of a classic script with `crossorigin`), ADR 0066 (the
  entries of preloads)

## Context

Preload links did nothing in swb. Pages that load their sheets with
`<link rel=preload as=style onload="this.rel='stylesheet'">` had no styles, and the fonts and the
main image that a page names in its head loaded late.

A classic script with `crossorigin` was a request without CORS, and the attribute only said that its
errors are not muted. A response that two requests share makes this unsafe: a module that
takes the response of such a script could read a file whose server did not allow it.

swb had no HTTP cache: each click on a site loaded all its files again.

The owner of the swb-macos fork (CONTRIBUTORS.md) built preloads and the cache (commits 7097d25b,
f244f73e and 6dba543a, state of 71049cec: `engine/src/document/preload.rs`,
`net/src/loader/share.rs`, `net/src/cache/`, `net/src/network/cached.rs`, its ADR 0172). The
structure below comes from there. The behaviour is measured again in Chromium 148
(`tools/probes/preload-links.json`, 78 cases; `http-cache.json`, 87 cases;
`http-cache-partitions.json`, 13 cases; three equal runs each).

## Decision

### 1. What a preload link does

A `link` with `rel=preload` starts a request when it is inserted, for its `as` (`style`, `script`,
`font`, `image`, `fetch`, `track`), with its `crossorigin`, `referrerpolicy`, `imagesrcset` and
`imagesizes`. An unknown or a missing `as`, a `type` that swb cannot use, a `media` that does not match, and
an empty or an invalid `href` do nothing and fire nothing. A URL that the document may not load fires
`error` without a request. `fetchpriority` is reflected and has no effect: the loader has no
priorities.

- **Events.** `load` or `error`. A script, a sheet and a font fail with a status from 400. An image
  counts by its data: the network thread looks at its header, and decodes nothing. A file for
  `fetch()` and a track fail only without a response.
- **The window's `load`** does not wait for preloads. The loops of the page do (a headless run sees
  the events).
- **Changes.** Another `rel`, `as`, `href` or `type`, and a `media` attribute that begins to
  match, process the link again. `crossorigin`, `imagesrcset`, `imagesizes` and another viewport do
  not. A link that changes or leaves before the answer ends its preload, and the loader cancels the
  request, unless another link or a request waits for it. After the answer the response stays.
- **Without JavaScript** preloads work, except `as=script` (measured; docs/ground-rules.md: what
  works without JavaScript in Chromium works in swb). `modulepreload` does not.

### 2. Who takes the response

A document has one preload for each URL (without the fragment) and destination. Another link for the
same two joins it, also with another `crossorigin` (as Chromium). The next request of
the document with the same URL, destination, mode and credentials takes the response: a script, a
module, a style sheet, an image of an element or a style, a web font, `fetch()` and an asynchronous
`XMLHttpRequest`. It takes it once, also in flight, and also if it is `no-store`. The
request after it goes to the network. A synchronous `XMLHttpRequest`, media elements, workers and
frames take nothing.

Scripts, sheets, images and fonts in flight are shared in two more cases (measured): with a preload
link that comes after the request, and with more requests while the one that took a preload in flight
runs. Two elements without a preload share too if there is an HTTP cache (section 11).

A failed preload also answers its request, with the failure.

### 3. The loader decides

`SharedDownload` joins requests in the loader. One request leads and a worker fetches it. The others
follow: they use no worker, wait in the `SharedDownload`, and complete with ids of their own. The
document chooses which requests could share. The loader refuses what does not agree, and then
fetches the request as any other:

| Check | Where |
|---|---|
| The document (the client of the loader), the URL, the destination, the mode, the credentials, the origin, the site for cookies | `SharedDownload::join` (`Terms`) |
| `GET` without a body; no event stream; no Blob; not `no-cors` with a redirect mode other than `follow` | `Request::can_follow` |
| A response of another origin for a request that needs a CORS preflight (its headers) | `Outcome::serves` |
| The leader was cancelled, had no memory left or panicked: this says nothing about the follower | `Outcome::serves` |
| The redirect mode `error` or `manual` after a redirect: an error, or an opaque redirect; its own fragment | `with_redirect_mode` |
| The filter of what a script may see (opaque, CORS, `Set-Cookie`) | `filtered`, for each follower |

The checks of the response itself (CORS, redirects, the tainting) ran for the leader with the same
terms, so they are those of the follower. So nobody reads a response through a preload that it could
not have read with a request of its own. What can differ is the referrer: a follower with another
`referrerpolicy` takes the response (as Chromium).

The preflight row is a departure. Chromium gives a cross-origin `fetch()` with a header
of its own the response of the preload, without a preflight. The Fetch standard does not ("consume a
preloaded resource" is only for requests without such headers), and it costs one request.

### 4. CORS for classic scripts

`<script crossorigin>` is a request of the mode `cors` with the credentials `same-origin`, or
`include` for `use-credentials`. Without the header of the server the script fails. The attribute
counts when the script is prepared; a later change counts neither for the fetch nor for the base of
`import()`.

With it, a request of the mode `cors` that an element, a style sheet or a module graph makes sends
`Origin` to its own origin too, as Chromium does and the standard does not.

Images and style sheets keep their requests without CORS until step 3. A preload for them with
`crossorigin` is a CORS request already, so `<img crossorigin>` does not take it until then.

### 5. Scripts and sheets on other threads

The preload does not parse: it does not know whether the text is a module, nor the
encoding of the document that applies. The request that takes the response has its handler
(`Request::on_arrival`, ADR 0081) and gets it as if the response had just arrived, so there is one
parse, on another thread, under the limits there. If the response is there already, the page's thread
decodes the text (it does not go through a worker of the loader, which a slow server could hold).

### 6. Limits

- A document has at most 4,096 preloads that are in flight or that nobody took. A link past that
  gets `error` and makes no request. So the page sees that the preload did not happen, and the
  element that needs the file loads it.
- The responses that nobody took share 64 MiB (`Loader::preload_budget`) for all documents of a page:
  a thousand frames have no more than one document. Each preload counts 1 KiB and twice its URL
  before it starts. The network thread reserves the bytes when the response is complete, so a page in
  a long task cannot collect more. A response that does not fit is dropped: its link gets
  `load`, and the request that needs the file goes to the network.
- A further link costs no copy of the file. The links for one file wait for one request: the preload,
  or, if an element loads the file already, one preload that follows the element's request and
  whose completion has no body. At most 32,768 links of a document wait at a time; the others get
  `error`. (An event past the 65,536 that can wait for the scripts is lost, as for images.)
- Scripts and sheets that join a request share the bytes and the text of the file (section 9). The
  limits of requests hold: 64 scripts are in flight at a time.
- Workers have no preloads and take none.
- An unused preload stays for the life of its document, as in Chromium.

### 7. Resource Timing

The preload has the entry (`initiatorType` `link`); the request that takes it has none. A preload in
flight that a render-blocking script or sheet takes becomes `blocking`. A completion tells
in `Timing::follows` which request it followed. The slow replay uses it too: a follower is late until the
time of its leader.

### 8. The place of the HTTP cache

`CachingFetcher` is a fetcher before another one. It sees one request and its response, below the
redirects, the CORS check, the tainting, the filters, the fetch metadata and the checks for mixed
content. So a stored response passes each of these again, for each request, and each hop of a redirect
is stored by itself. Cookies are stored from the answer of the network alone; the cache keeps no
`Set-Cookie`. A hit takes the same way through a worker of the loader as any response: nothing
completes inside the call that made the request, and the page's thread never waits for the cache.

Only the window has a cache (`crates/swb/src/gui`). Headless runs, replays, recordings, benches,
automation and tests have none, unless they ask for it (the hidden option `--http-cache`, or a
`CachingFetcher` around any fetcher, also around a replay). Without a cache no request, event or order
changes: `Fetcher::http_cache` tells the page whether there is one, and prefetches, the sharing of
section 11 and the way back to the result of a form look at it.

### 9. Key, rules and limits

The key has these parts, and nothing is found with another one:

| Part | Why |
|---|---|
| The site of the top-level document, and the site of the frame if it is another one | No site learns from the cache what the user did on another one |
| The URL without its fragment | |
| Whether the request carries credentials | A response for a user does not answer a request without cookies, nor the other way |
| The `SameSite` context of the request (as for cookies) | A document that another site asks for, and a frame below a frame of another site, have no `SameSite=Strict` cookies; they get no response that those made, and give none |
| The document of a frame, or not | As Chromium |
| The number of a form submission | Its result answers the history alone |

Outside are documents with an opaque origin, `data:` workers, media elements (they have a cache of
blocks), event streams, `Range` requests, `OPTIONS`, and the requests of the browser itself. Workers
have the part of their document. Chromium separates by site only with features that Chrome turns on for its
users; the tests of Chromium run without them. So the cases of `http-cache-partitions.json` are
measured with these features.

swb is stricter than Chromium in one place: a frame of site A below a frame of site B in a page of
site A. Chromium gives it the part of the page (case `partitions-nested`: a `fetch()` with and
without credentials, and the document of the frame, in both orders). In swb its requests have another
`SameSite` context, so it shares with other documents like it, not with the page. The `SameSite` context
is also in the key of a request without credentials: one rule for all requests.

`submission` is for the answer to the form alone. After a redirect, also a 307 or 308 that sends the
form on, the response is stored like any other: the history entry of such a document keeps no form (ADR
0013), so nothing else could find it, and an unsafe method could not remove it. The way back after a
303 takes the document from the cache, as in Chromium. After a 307 it is a `GET` (Chromium's history keeps the
`POST`; backlog).

The rules are those of RFC 9111 for a private cache (`cache/policy.rs`, all measured):

- *Stored*: each status except 205, 206, 304, 401, 407 and 416, unless `no-store`. What has no lifetime is
  not fresh, but the history and `force-cache` take it. Not stored: a body that ended early, was damaged or
  was not read to its end, and one that costs over 16 MiB.
- *Freshness*: `max-age`, else `Expires`, else a tenth of the age since `Last-Modified` (200 and 203), else
  for ever for 300, 301, 308 and 410. A directive in another form than the plain one
  (`max-age="5"`, `no-cache="x"`) has no effect. Times that make no sense have defined results:
  numbers stop at the largest value, and a date that is none counts as missing (in `Expires`: as expired).
- *`Vary`*: one response for a key. Another value of a named header asks the server, with the `ETag` but
  without the time of the stored response.
- *304*: it updates the headers, except those of the body, the `ETag`, and some that Chromium keeps.
- *Unsafe methods*: a success removes all responses for the URL in the partition, and what is in flight for it
  then is not stored. Of two requests at once the later one counts. (Chromium lets `PUT` change
  nothing; the RFC does not.)
- *The caller*: a request with a condition of its own gets the 304 itself and stores nothing. `no-cache` and
  `max-age=0` in a request go to the server; its `no-store` has no effect.
- *`only-if-cached`* never goes to the server: with a condition or `no-cache` of its own it fails, also
  if there is a stored response.

Limits: 128 MiB, the least recently used first. Each response has a cost of about 1 KiB besides its body
(measured: 115,904 responses of one byte take 131 MiB), so many tiny ones have a limit too. The limit of
16 MiB for one response is for its whole cost, also after a 304 added headers. The copies
of bodies that pages read in parts share 32 MiB (the allocated bytes count); a body past that goes to the page and not to the cache.

*One copy of a body.* `Response::body` is a `Body`, whose clones share the bytes: the cache, a preload and
all requests that follow a download have one copy. Who needs bytes of its own makes the copy then. The
scripts and sheets that are made of one body share their decoded text as well (`Body::text`). 60 scripts with
one file of 8 MiB take 105 MiB; with a text for each script they took 515.

### 10. Navigation

| Action | The document | Its subresources until `load` |
|---|---|---|
| A link, the address field, `location`, also to the same URL | normal rules | normal rules |
| `location.reload()`, F5, Ctrl+R, the button | validated | normal rules |
| Ctrl+Shift+R, Shift+F5, Ctrl+F5 | around the cache | around the cache |
| Back, forward | from the cache, also if stale | from the cache, also if stale |

The mode belongs to the document (`DocumentState::cache_mode`), not to the page or the loader. So a navigation
in between, or a stop, ends it without more code, and `fetch()` with a mode of its own keeps that. It ends after
the handlers of the `load` event. Frames that the page loads take the mode of their parent; what the user
asks for in a frame does not. The page gets the key first and can prevent all of these reloads.

A reload while the way back or forward is pending repeats it at its place in the history, with the
rules of the reload.

Back to the result of a form shows it from the cache. If it is not there (`no-store`), the page that asks
for a reload comes, as before (ADR 0013): a form is never sent again without the user.

`location` set to the URL of the document keeps its history entry, but it is no reload: its
`performance.navigation.type` is 0 now, also without a cache (it was 1).

### 11. Prefetches and shared downloads

With a cache only:

- `<link rel=prefetch>` requests its file, with `Sec-Purpose: prefetch`, and gets `load` or `error` (a status
  from 400). The response goes to the cache and nowhere else. Prefetches start after the `load` of their
  document, two at a time, because the loader has no priorities (Chromium starts them earlier with a low one).
  A document has at most 4,096 files and 16,384 links whose event is to come; another link gets `error`.
- Scripts and style sheets of a document that want the same file at the same time share one download, as in
  Chromium, also if it may not be stored. It is the `SharedDownload` of section 3, with the same checks.
  Two calls of `fetch()`, two frames, or a script with `crossorigin` beside one without make two requests.

### 12. Timing

A response of the cache has `deliveryType` `cache`, the `transferSize` 0 and no `nextHopProtocol`; a validated
one the `transferSize` 300. The other sizes and the status are those of the response. Only who may see
the details of a response (the TAO check, which runs again on the stored headers) sees that it came from the
cache.

## Alternatives

- **The cache above the redirects and the checks**, with filtered responses: a second place that has to repeat each
  check, and mistakes there leak data between origins.
- **The cache in the network fetcher** (the fork). Then it cannot stand before recorded responses, and a test
  needs a server.
- **Responses without cookies answer both credentials modes** (the fork, and Chromium without its features).
  It saves a few requests for fonts and modules of other origins, and needs a second rule about what counts as
  personal.
- **A second request for a file waits for the first one** (Chromium). It saves the request if the response is fresh. But
  a thread of the loader would wait for another one, which a slow reader can hold: this needs a limit of time
  and readers that share a body in flight. In the backlog.
- **Several responses for a URL with `Vary`**: allowed by the RFC; Chromium keeps one.

- **A preloaded image goes into the document's table of images.** Then an `<img>` finds it without
  sharing. But it would be decoded although nothing shows it, and the table has no limit for what nobody
  uses.
- **The document keeps the responses** and answers requests itself. Each kind of request would need
  its own path for a response without a request, with its own copy of the checks.
- **The preload parses scripts ahead.** A result that no page takes goes after 10 s (ADR 0081), and a
  wrong guess (module or not) parses twice.
- **`crossorigin` without effect for the preloads of images and sheets until step 3.** One
  download instead of two for such pages until then, but a preload without the header of the server
  would get `load`, and step 3 would have to undo it.

## Consequences

- A second visit asks the server only for what is not fresh. The recordings in `fixtures/` do not have the headers
  that say so (only the type and the `Location`), so they cannot show how much that is.
- The cache ends with the window. Nothing of it goes to the disk (docs/ground-rules.md).
- Of the recorded pages, 7 have preloads (docs/testing.md, "Preload tests"). The fonts and main
  images load earlier; the number of requests grows only by the files that the page preloads and
  never uses, as in Chromium.
- The departures are rows in `crates/automation/tests/preload_probe.rs`, with backlog lines
  ("Preloads, the rest"), and for the cache in `http_cache_probe.rs` ("The HTTP cache, the rest").
- Not done: `stale-while-revalidate`, `Range` requests from stored responses, `Link:` headers, `integrity` (step 4), a preload scanner.
