# ADR 0084: Preloads, and the HTTP cache

- Status: accepted (M31 step 1: preloads, and CORS for classic scripts). Step 2 adds the HTTP cache.
- Date: 2027-01-02
- Applies to: `crates/net/src/loader/share.rs`, `crates/net/src/loader.rs`,
  `crates/engine/src/document/preload.rs`, `crates/web/src/scripts.rs`
- Amends: ADR 0034 section 8 (the fetch of a classic script with `crossorigin`), ADR 0066 (the
  entries of preloads)

## Context

Preload links did nothing in swb. Pages that load their sheets with
`<link rel=preload as=style onload="this.rel='stylesheet'">` had no styles, and the fonts and the
main image that a page names in its head loaded late.

A classic script with `crossorigin` was a request without CORS, and the attribute only said that its
errors are not muted. A response that two requests share makes this unsafe: a module that
takes the response of such a script could read a file whose server did not allow it.

The owner of the swb-macos fork (CONTRIBUTORS.md) built preloads and the cache (commits 7097d25b,
f244f73e and 6dba543a, state of 71049cec: `engine/src/document/preload.rs`,
`net/src/loader/share.rs`, its ADR 0172). The structure below comes from there. The behaviour is
measured again in Chromium 148 (`tools/probes/preload-links.json`, 78 cases, three equal runs).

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
runs. Two elements without a preload still make two requests (step 2 decides about that).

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
- Each script or sheet that joins a request which took a preload has a copy of the file, as with a
  request of its own. The limits of such requests hold: 64 scripts are in flight at a time. The
  copies are made one after another.
- Workers have no preloads and take none.
- An unused preload stays for the life of its document, as in Chromium.

### 7. Resource Timing

The preload has the entry (`initiatorType` `link`); the request that takes it has none. A preload in
flight that a render-blocking script or sheet takes becomes `blocking`. A completion tells
in `Timing::follows` which request it followed. The slow replay uses it too: a follower is late until the
time of its leader.

## Alternatives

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

- Of the recorded pages, 7 have preloads (docs/testing.md, "Preload tests"). The fonts and main
  images load earlier; the number of requests grows only by the files that the page preloads and
  never uses, as in Chromium.
- The departures are rows in `crates/automation/tests/preload_probe.rs`, with backlog lines
  ("Preloads, the rest").
- Not done: `Link:` headers, `integrity` (step 4), a preload scanner.
