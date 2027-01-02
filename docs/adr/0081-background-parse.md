# ADR 0081: Scripts and style sheets are parsed on other threads

- Status: accepted (M30 step 5: external classic scripts, modules, external style sheets; the
  trees of scripts stay for the first calls)
- Date: 2027-01-01
- Applies to: `crates/js`, `crates/web`, `crates/engine`, `crates/net`, `crates/style`
- Amends: ADR 0026 section 3 (where the parse runs, how long a tree lives), ADR 0029 (jemalloc has
  one arena), ADR 0054 sections 3 and 5 (a first call does not always parse)

## Context

The page's thread parsed every script at the moment when it ran it, and every function that ran
later a second time at its first call (ADR 0054). Measured in the instructions of a whole load:

| Share of the load | BBC | GitHub | YouTube |
|-------------------|----:|-------:|--------:|
| first parses and compiles | 4.4 % | 12.7 % | 5.8 % |
| compiles at first calls | 6.2 % | 15.9 % | 3.4 % |
| of these, the second parses | 4.0 % | 10.9 % | 1.9 % |

The parse needs only the text: the tree has no handle of the heap, and the code generation makes
its strings and functions as plain data before the heap sees them. The same is true for style
sheets: 97 % of the time between the text and the rule index is the parse of the text, and a
`Stylesheet` of `swb-css` has no `Rc`.

## Decision

### 1. The page decides, another thread computes

A script goes through the same steps as before, in the same order, on the page's thread. Only one
computation moves: text → tree and instructions (`PreparedScript`), text → `Stylesheet`. The page
asks for the result at the place where it computed it before, and one of three things holds:

- it is finished: the page takes it;
- it is in work: the page waits;
- it has not started: the page removes it from the queue and does the work itself.

So no event, error, message or order of scripts depends on the threads. The virtual clock does not
either: a parse at the start of a script charged nothing to it, and a wait charges nothing.

The page waits for work that runs, and does not parse beside it: the rest of a parse that runs is
at most the whole parse.

### 2. When the work starts

When the response is complete. The network thread that read it calls a function of the request
(`Request::on_arrival`, `net/src/arrival.rs`) before it hands the response over. The function
decodes the text (the encoding is known then: BOM, `charset` of the header, else that of the
document, or UTF-8 for a module), and queues the parse. So the parse goes on while the page's thread is
in a long task. It starts nothing for an error status, for a script with a MIME type that the page
will refuse, for a style sheet whose `media` does not match (the page does not parse it either,
unless a script reads it), and for a document that has gone. The page makes these checks again
itself.

Inline scripts, scripts of workers, `eval`, event handler attributes and texts below 8 KiB or
above 16 MiB are parsed where they were.

### 3. The results are equal by construction

`PreparedScript` comes from the same function that the runtime calls for a script without one. What
the result depends on besides the text is in `PrepareSettings`: script or module, whether `import()`
compiles, whether functions can wait for their first call, and the recursion budget at the start of
the parse. The runtime compares them with its own state and computes again if they differ, for
example in a script that starts deep in another one.

A parse or compile that the recursion limit stopped is not used: the page computes again, and its
own result counts. The threads have the stack of a page's thread (16 MiB), so the budget holds
there.

The atoms and the code objects are made on the page's thread, in the order of the compile.

### 4. The threads

`web/src/background.rs`, a small general pool (`Background`, `Pending`): any function that gives a
value that can move between threads.

- At most 3 threads for all pages of the process, and one less than there are processors. With one
  processor nothing starts, and the page works as before.
- A thread ends after 2 s without work.
- First in, first out.
- Work starts only if its estimate fits, with the results that no page has taken and the estimates
  of those in work, into 128 MiB. Larger work runs alone. The pages take the rest from the queue.
- A result waits for its page for 10 s, then it goes, and the page does the work itself if it ever
  needs it. One thread stays until the last result is taken or gone. So a module that is
  preloaded and never imported, or a sheet whose `media` changed, holds nothing for longer.
- A dropped `BackgroundResult` takes its work out of the queue, or drops its result. The work itself does
  not stop; the limit of 16 MiB of text bounds it to about a second.
- A panic ends the work only. A script whose parse panicked counts as one that did not load (its
  `error` event fires); a sheet is empty. A warning goes to the log.

What counts. A style sheet counts with a bound of its parsed form from a pass over its text
(`parsed_bytes_bound`: 64 bytes for each token, 256 more for what can start a declaration, a rule, a
selector, a function or an attribute), before and after the parse. For 15 hostile texts it is 1.05
to 8 times the memory that the sheet takes, for the sheets of the fixtures 1.4 to 2 times. A script
counts with 20 bytes for each byte of text while it is in work, and with the sizes of its parts
after that. The text of a page takes 16 to 20; a list of arrow functions of five characters takes
120 to 190. So three hostile scripts in work, 6.4 MiB of text together, can take about 1.2 GiB until
they are finished; each of them takes that much in the page too, when it runs.

The bound is for the process, so a page with many results that it does not take holds back the
parses of other pages for up to 10 s each time. They parse their scripts themselves then, as with
one processor.

### 5. Trees stay for the first calls

A runtime keeps the tree of each script that it compiled, and a first call takes its function from
there. Limits: 12 MiB of trees for a runtime (about 1 MiB of script text), the oldest go first; 32 MiB
for all runtimes of the process, since a page can make a thousand frames and many workers: a runtime
that finds no room keeps no tree. All trees of a runtime go 10 s after its last script, or when a
worker has nothing to do. Afterwards a first call parses the text of the
function again, as before. The code is the same in both cases (`bench-compile --check-lazy` compares
it for every function of the fixtures).

A tree that stays loses first what only the parse and the scope analysis need: the tables that find
names, the sets of the parser, and the spare room of the arenas (`Script::trim`). That is a quarter
of its bytes (GitHub 16.1 → 12.6 bytes for each code unit, Ars Technica 13.0 → 9.6), for 2 to 8 ms
over all scripts of a page.

The limit is a choice between memory and time. With 32 MiB, loads on one core take 3 to 5 % less time
(GitHub, Ars Technica, OpenStreetMap, Video.js), and the peak is 15 to 25 MB higher on each of these
pages. With 12 MiB no measured page is more than 10 % above the base of M30
(`docs/performance.md`, "M30 step 5"). The main script of YouTube (11 MB) has a tree of about 170 MiB
and never stays; its second parses are 1.9 % of the load.

The trees do not count in the script heap, since the collector cannot free them. A first call checks
that the heap has room for the tree of its function (22 bytes for each code unit, the mean of the
fixtures) whether it parses or not, so a script near the heap limit ends in the same way with and
without the tree. Before, the check used the size of the tree after the second parse. The clock still
counts the units of the function.

### 6. The sheets

A prepared sheet goes through `StyleSheet::parsed_in`. Sheets in `style` elements, sheets of
`@import` rules, and sheets that scripts make are parsed by the
page.

### 7. One arena for the allocator

jemalloc gives each thread an arena, up to four for each processor, and an arena keeps the memory
that its threads freed for up to 10 s. Each parse on another thread left its garbage in an arena that
the page's thread does not use. That was the largest part of the additional memory (GitHub: 48 of 89
MB at the peak; `docs/performance.md`, "M30 step 5"). `.cargo/config.toml` now builds jemalloc with
`narenas:1`: freed memory serves all threads. The cost would be waits for the lock of the arena; 6
and 16 workers that make objects, arrays and JSON texts all the time take the same time with 1, 2, 4
and 48 to 80 arenas, because small blocks come from the cache of each thread.

## Alternatives

- **The page parses beside a parse that runs**, and takes the first result. Rejected: more CPU time
  on machines with few cores, for a gain only when the thread had just started.
- **A second attempt at better rules for what compiles at once** (ADR 0054 section 1). The functions
  that run during a load have no form that the parser could see: with the trees the question is
  gone for most scripts.
- **Facts of nested functions that the first parse records**, so that the second parse skips their
  bodies. Still possible for YouTube; the gain is below 2 % of its load.
- **Parse while the bytes arrive.** The lexer needs the whole text, and the encoding can change the
  text until the end. The gain is the time between the first and the last byte.

## Consequences

- Loads take 9 to 22 % less time with 4 processors on pages with much script text except YouTube
  (1 %), and 3 to 22 % less on one core (there from the trees and the cheaper lexer;
  `docs/performance.md`, "M30 step 5"). The longest tasks of GitHub and Ars Technica are about 10 %
  shorter.
- A page whose parser waits for one large script gains little: the response of a replay is there at
  once, and the page waits for the parse. A preload scanner would start the request earlier
  (backlog).
- Memory: with 4 processors the peak of a load is 9 to 62 % below that of the base of M30 on the 8
  measured pages (GitHub 343 → 287 MB): because of the one arena, on BBC and Craigslist mostly
  because of the steps before this one. With one processor no work goes to another thread, and the
  trees that stay add up to 16 MB: at most 10 % above that base (Wikipedia 101 → 111 MB, Video.js
  139 → 151 MB).
- Departure from ADR 0054 section 3: a first call with a tree needs less recursion budget than a
  second parse. A function deep in native re-entry, whose second parse gave `RangeError`, now runs,
  as it does when all code is compiled at once. So such an edge case can depend on the time.
- Hostile pages: a script of 60 MiB, 1,000 large scripts at once, deep nesting, a page that leaves
  while its scripts are parsed, 16 large sheets for print, 60 preloaded modules that nothing imports
  (`hostile_cases/background_parse.py`).
