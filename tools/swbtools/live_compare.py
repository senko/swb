"""Chromium's answers to the live-stream probe cases, and the comparison of swb's runs with
them (M16 step 3a, docs/testing.md "Live streams in swb").

`tools/probes/live-audio.json` has the cases (the 1.fm page's sequence against the local live
server); `tools/probes/live-audio-chromium.json` has Chromium's answers to them: the events in
order with their times, `readyState`, `networkState`, `duration`, `seekable` and `buffered` at
each event, the end state, the server's view and the values that a case measures itself (a
seek, `volume`). `build_answers` makes that file from runs of `swbtools probe ... --json`
(`live-answers`); `compare_case` compares one swb run with it (`live-cases`, `probe
--with-swb`).

The tolerances are those of the diagnosis (docs/live-audio-diagnosis.md 9.10): 50 ms for the
times of events and 0.05 s for `buffered` ahead of the media time. Chromium's three runs of every
case (the committed answers; the diagnosis made six) had the same events in the same order; the
times differ by 1 to 32 ms between the runs.
`DEPARTURES` lists what swb does differently and why: a difference that is listed does not fail
the comparison, one that is not does.
"""

import difflib
import json
import math
import statistics
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from swbtools.live_audio import analyze

TOLERANCE_MS = 50.0
"""The largest difference of the time of an event, in ms after the click."""
PRECLICK_TOLERANCE_MS = 200.0
"""The tolerance of the time of an event before the click (see `_time_tolerance`)."""
TOLERANCE_BUFFERED_S = 0.05
"""The largest difference of the range that `buffered` has ahead of the media time."""
TOLERANCE_POSITION_S = 0.15
"""The largest difference of a media time that a case reads at an event or after a wait."""
LEAD_MORE_S = 0.85
"""The bounded departure of the lead of `buffered` (`_BACKLOG`): how much further ahead of the
position swb's range may end than Chromium's. The demuxer's backlog (2 s of packets) and the
ring (1 s) count as buffered in swb, so in the steady state swb's lead is 0.45 to 0.65 s more
(2.78 to 2.99 s against 2.28 to 2.36 s), and at the events where the case reads `buffered`
0.7 to 0.78 s more (the measured greatest: 0.78 s, in `preload-auto-before-click`). A lead
of more than 0.85 s more fails; so does any lead below Chromium's by more than `LEAD_LESS_S`
(see `LEAD_LESS_AT`)."""
LEAD_LESS_S = 0.05
"""How much less ahead swb's `buffered` may end than Chromium's (the tolerance of the lead),
for the events not in `LEAD_LESS_AT` and for the least lead of the steady state."""
LEAD_LESS_AT = {"canplaythrough": 1.4}
"""The events at which swb's lead may be less by more: at the first `canplaythrough` (the byte
source's window is full) the demuxer's backlog has not filled yet, so swb's lead is 1.0 to
2.0 s where Chromium's is 2.25 to 2.35 s (the measured least: 1.33 s less, in `slow-link`;
0.3 s less in `burst`)."""
TRUNCATE_AFTER = {"slow-link": "playing"}
"""Cases whose events are compared (order, times, states, `buffered`) only up to the first
event of this name: what follows is the stalls of a link that is slower than the media, which
swb and Chromium do at other times and in other numbers (`_SLOW_LINK`); the stalls are compared
as a count (`stats`) and the end state still has to agree."""
LEAD_COMPARED_S = 1.5
"""At an event where Chromium has this much `buffered` ahead (the loader has read its window),
swb's lead is compared; before that Chromium's grows within a millisecond (0.65 s, 0.81 s,
0.86 s at `loadeddata`, `canplay` and `playing`), which no comparison can follow."""
RATE_TOLERANCE = 0.02
"""The largest difference of the rate of the media time against the wall clock."""
STEADY_AFTER_MS = 1000
"""The samples that count as steady start this long after the first `playing`."""
QUIET_EVENTS = ("progress", "suspend")
"""The events that come in numbers that depend on the reads of the network: the comparison
checks their presence and the time of the first of each, not their count."""
ANSWERS_FILE = "tools/probes/live-audio-chromium.json"
"""Where the committed answers are, from the repository root."""
FORMS_ANSWERS_FILE = "tools/probes/live-forms-chromium.json"
"""The answers to the cases of `tools/probes/live-forms.json` (the stream forms, M16 step 3b2)."""
ANSWERS_FILES = (ANSWERS_FILE, FORMS_ANSWERS_FILE)
"""Every file of answers; `live-cases` reads all of them."""

# `(case, check)` -> why swb differs from Chromium. Checks: `events`, `event-times`, `states`,
# `buffered` (the structure: empty or not, the number of ranges, their starts), `buffered-lead`
# (the end of the range at the events), `buffered-ahead` (the lead while playing), `stats`,
# `end`, `server`, `extra`, `quiet`. A listed difference is reported with its reason and does
# not fail the run. There is no wildcard: the lead of `buffered` is the bounded departure of
# `LEAD_MORE_S` and `LEAD_LESS_AT` (the demuxer's backlog of 2 s and the ring of 1 s count as
# buffered in swb: step 2a), the structure of `buffered` has no departure.
_SLOW_LINK = (
    "step 2e: after each stall swb resumes with a lead of 250 ms that doubles (500 ms, 1 s) "
    "where Chromium's grows from 0.5 to 3.3 s: swb stalls 12 times in 80 s, Chromium 5 times, "
    "at other times and positions"
)
_NO_BURST = (
    "step 2c: swb hands out the bytes as they arrive, so it opens the stream when the demuxer "
    "has enough (12 kB: 1.0 s) where Chromium waits for its first 32 KiB block (2.5 s), and it "
    "plays on without a stall where Chromium stalls (its block is longer than its window of "
    "2.3 s below 114 kbit/s); Chromium's first `progress` comes at 350 ms, before the "
    "metadata, swb's with the first idle network (never when the link is slower than the "
    "media)"
)
_PAUSE_40 = (
    "step 2c: Chromium's `waiting` comes at the end of its whole 32 KiB blocks (27.3 s of the "
    "30 s sent), swb plays to the end of the bytes that arrived (29.4 s): `waiting` and "
    "`stalled` come 2.2 s later and the position is 2.2 s further; after the catch-up swb is "
    "that much ahead and reaches the end of the 60 s file inside the 80 s of the case"
)
_RESET = (
    "step 3b1: a reset is a wait as in Chromium (`waiting`, `stalled`, no `ended`, no `error`: "
    "the `events` and `end` checks agree), but Chromium's `waiting` comes at the end of its "
    "whole 32 KiB blocks (29.93 s of the 31.5 s sent; the 17,556 bytes of the partial block are "
    "never played) and swb plays the partial block (31.48 s): `waiting` and `stalled` come "
    "1.5 s later, the position is 1.5 s further, and the rate of the media time is 0.52 against "
    "0.50 (the same partial block as `pause-40-*`, step 2c)"
)
_CLOSE = (
    "step 2b: `durationchange` comes when the demuxer has read the last packet, 3 s before the "
    "end (backlog and ring), Chromium's 2.3 s before it; the duration is the end of the last "
    "packet (60.029 s, 31.504 s), Chromium's is FFmpeg's estimate (60.003 s, 31.478 s)"
)
_FAST_LOADER = (
    "Chromium's loader had filled its window before the first frame (the server sends 8 and "
    "50 times the bit rate): `loadeddata` has `readyState` 4 and `networkState` 1; in swb the "
    "edge of the idle network (`suspend`, `canplaythrough`) comes right after the first data"
)
DEPARTURES: dict[tuple[str, str], str] = {
    ("no-burst", "events"): _NO_BURST,
    ("no-burst", "event-times"): _NO_BURST,
    ("no-burst", "quiet"): _NO_BURST,
    ("no-burst", "stats"): _NO_BURST,
    ("no-burst-aac", "events"): _NO_BURST,
    ("no-burst-aac", "event-times"): _NO_BURST,
    ("no-burst-aac", "quiet"): _NO_BURST,
    ("no-burst-lead-2s", "events"): _NO_BURST,
    ("no-burst-lead-2s", "event-times"): _NO_BURST,
    ("no-burst-lead-2s", "quiet"): _NO_BURST,
    ("no-burst-lead-2s", "stats"): _NO_BURST,
    ("pause-40-shift", "event-times"): _PAUSE_40,
    ("pause-40-shift", "stats"): _PAUSE_40,
    ("pause-40-catchup", "events"): _PAUSE_40,
    ("pause-40-catchup", "event-times"): _PAUSE_40,
    ("pause-40-catchup", "end"): _PAUSE_40,
    ("pause-40-catchup", "stats"): _PAUSE_40,
    # `slow-link`: the events up to the first `playing` are compared (`TRUNCATE_AFTER`); the
    # rest is the stalls.
    ("slow-link", "quiet"): (
        "the first `progress` and `suspend` come 67 to 71 ms earlier than Chromium's (78 to "
        "82 ms, 149 ms: the first piece of the slow link); the cause is not known, the "
        "difference is not the stalls"
    ),
    ("slow-link", "stats"): _SLOW_LINK,
    ("slow-link", "buffered-ahead"): (
        "the least lead while playing is 0.0 to 0.01 s, Chromium's 0.07 s: both run dry at "
        "each stall of the slow link (`stats`); the greatest lead and the other checks hold"
    ),
    ("lost-connection", "event-times"): _RESET,
    ("lost-connection", "stats"): _RESET,
    (
        "lost-connection",
        "server",
    ): (
        "swb does not reconnect: Chromium asks again with `Range: bytes=N-` (4 requests in 60 s), "
        "a station answers 200 from its live edge and Chromium does not use the answer, so a "
        "reconnect gives the reader nothing (9.5; step 2c)"
    ),
    ("end-by-close", "event-times"): _CLOSE,
    ("end-by-close", "end"): _CLOSE,
    ("close-early", "event-times"): _CLOSE,
    ("close-early", "end"): _CLOSE,
    ("loadedmetadata-threshold", "extra"): (
        "step 2c: swb opens a stream with 30,000 bytes (the demuxer has enough; Chromium waits "
        "for its first 32 KiB block); its `buffered` is what the demuxer read (1.46 s), "
        "Chromium's is its window of 2.25 s"
    ),
    ("seek", "buffered-lead"): (
        "the case seeks to the middle of `buffered` (3.63 s of 7.26 s in Chromium, 4.01 s of "
        "8.02 s in swb): after the seek the lead is 1.15 s more in swb (10.03 s, 8.88 s), the "
        "0.76 s of the backlog and the ring and the 0.38 s of the later target"
    ),
    ("seek", "buffered-ahead"): (
        "the greatest lead while playing after the seek is 9.8 s, Chromium's 8.74 s (1.06 s "
        "more): the same two differences as `buffered-lead`; the least lead holds"
    ),
    ("seek", "end"): "networkState after a seek (see `STATE_DEPARTURES`)",
    ("preload-metadata", "end"): (
        "after `play()` of an element that waited idle for 6 s Chromium's loader fetches again "
        "(`networkState` 2 at the end); swb's byte source stays idle until its reader needs bytes"
    ),
    ("preload-auto-before-click", "end"): "networkState after `play()` (see preload-metadata)",
}

# `(case, field)` -> why swb's end state differs in that field only (`end.FIELD`).
END_DEPARTURES: dict[tuple[str, str], str] = {
    ("slow-link", "rs"): (
        "the run ends at a time of its own, in or out of a stall of the slow link (`stats`): "
        "the end `readyState` is 2 or 3 in any run of swb (3 in one, 2 in the next); "
        "Chromium's runs ended at 3"
    ),
}

_CATCH_UP = (
    "the catch-up sends the data of the whole pause at once: Chromium's loader fills its "
    "window before `canplay` (`readyState` 4, `networkState` 1 at `canplay` and `playing`). In "
    "swb the resume sees the window full in some runs (the same as Chromium) and not in "
    "others (`readyState` 3, `networkState` 2, the edge of the idle network follows): 2 of 3 "
    "runs here agreed; a race between the demux thread and the byte source (not fixed)"
)
_SEEK_NS = (
    "after a seek Chromium's loader fetches again and `networkState` stays 2 for the rest of "
    "the run (swb: 1, its byte source is idle)"
)
# `(case, field)` -> why swb's `states` differ from Chromium's in that field only. The other
# fields of the case are still compared at every event; a listed difference is reported as its
# own line (`states.FIELD`) and does not fail the run. Fields: `rs` (readyState), `ns`
# (networkState), `d` (duration), `sk` (seekable), `er` (error), `ct` (currentTime).
STATE_DEPARTURES: dict[tuple[str, str], str] = {
    ("pause-40-shift", "ct"): _PAUSE_40,
    ("pause-40-catchup", "ct"): _PAUSE_40,
    ("pause-40-catchup", "rs"): _CATCH_UP,
    ("pause-40-catchup", "ns"): _CATCH_UP,
    ("end-by-close", "d"): _CLOSE,
    ("end-by-close", "ct"): _CLOSE,
    ("close-early", "d"): _CLOSE,
    ("close-early", "ct"): _CLOSE,
    ("lost-connection", "ct"): _RESET,
    ("read-ahead", "rs"): _FAST_LOADER,
    ("read-ahead", "ns"): _FAST_LOADER,
    ("read-ahead-fast", "rs"): _FAST_LOADER,
    ("read-ahead-fast", "ns"): _FAST_LOADER,
    ("seek", "ns"): _SEEK_NS,
    ("seek", "ct"): (
        "`seeking`'s `currentTime` is the target that the case takes from the length of "
        "`buffered` (3.63 s of 7.26 s in Chromium; swb's 8.02 s gives 4.01 s)"
    ),
}

# --- The stream forms (M16 step 3b2, `tools/probes/live-forms.json`) ---------------------
# Chromium plays every form as the plain stream: the content type is not used (any type, none,
# a wrong one), a redirect is followed with the same `Range` header, a chunked body and a
# close-delimited HTTP/1.1 body are the stream. swb agrees on all of them but the cases below.
_ICY_START = (
    "step 3b2: Chromium starts a Shoutcast (`ICY 200 OK`) MP3 stream 20 to 40 ms later than the "
    "same stream with an HTTP status line (`loadeddata` at 61 to 80 ms, `progress` and `suspend` "
    "at 104 ms; the AAC stream at 38 to 46 ms, within the tolerance); the cause is not known. "
    "swb starts as it does for the other forms"
)
_ICY_NO_BURST = (
    "step 3b2: with no burst Chromium opens an ICY stream at 5,013 ms (it waits for 64 KiB; the "
    "plain stream: 32 KiB, 2,507 ms, and then it stalls) and keeps 2.3 s ahead, with no stall in "
    "20 s; swb opens when the demuxer has enough (1,001 ms, step 2c) and has 0.9 to 1.0 s ahead, "
    "because the link gives the bit rate and there are no more bytes to hold"
)
_CHUNKED_END = (
    "step 3b2: the end of a chunked stream (the chunk of size 0) is the end of the plain one: "
    "`durationchange` 0.5 to 0.8 s before Chromium's and the duration of the last packet (see "
    "`_CLOSE`); with the server at 4 times the bit rate Chromium's loader has filled its window "
    "at the first frame (`readyState` 4, `networkState` 1 as in `_FAST_LOADER`; its lead at "
    "`canplaythrough` is 1.51 s, swb's 3.02 s) and both run dry at the end (the least lead "
    "0.03 s in swb, 0.09 s in Chromium)"
)
_LENGTH_LIE = (
    "step 3b2: a `Content-Length` that the server does not reach, on a response without `Accept-"
    "Ranges: bytes`. Chromium takes the length for the size of the file and estimates the duration "
    "from it and the bit rate (2147483647 bytes: 178,956.97 s at 96 kbit/s; 54,000,000: 4,500 s), "
    "`seekable` is `[0, 0]`, `networkState` stays 2 and `progress` comes with every read; it "
    "keeps the live window (2.3 s ahead). swb reads such a response as a live stream: `duration` "
    "`Infinity`, `seekable` `[0, Infinity)`, `readyState` 3 at the first data, `suspend` at the "
    "window. Both play it at rate 1.000. A page that wants a station plays it the same"
)
_LENGTH_END = (
    _LENGTH_LIE
    + "; the server closes the connection at the end of the file with the length unmet: both "
    "wait (`waiting`, `stalled`, no `error`, no `ended`); Chromium asks again 6 times with "
    "`Range: bytes=720353-`, the server answers 200 from byte 0, and Chromium's `buffered` grows "
    "to 49.9 s ahead of the position (it uses the answer); its `waiting` comes 2.6 s earlier "
    "(whole 32 KiB blocks, as in `_RESET`); swb does not reconnect"
)
_CLAIM_AND_LENGTH = (
    "step 3b2: `Accept-Ranges: bytes` with a `Content-Length` (here the real size, or a lie) on a "
    "server that answers 200 from byte 0 to every `Range` request and sends a burst of 20 s of "
    "media and then the stream at the bit rate. Chromium opens it at once with one request "
    "(`durationchange` at 36 to 39 ms, `duration` from the length, `seekable` `[0, duration]`). "
    "swb makes it a seekable resource of that size that ignores `Range` (feature 6a, measured for "
    "files). The MP3 demuxer seeks to the last 128 bytes 100 ms after the open (the probe of an "
    "ID3v1 tag: the debug log shows `seek to size-128` with the reader at byte 6,000), and the "
    "byte source cannot reach that byte in a short time at the stream's pace. It fails the seek "
    "(the demuxer opens without the tag; one request, as Chromium) but only after a sample of "
    "the server's rate: 2 s from the seek, whose second half is after the burst. So swb opens "
    "2.0 s after the click (`durationchange` 1.97 s later than Chromium, the first `progress` "
    "with it), and `buffered` then holds the burst and the 2 s after it"
)
_CLAIM_LEAD_REAL = (
    _CLAIM_AND_LENGTH
    + "; Chromium has 3.0 s ahead at its `canplay` and 19.6 s while it plays (the burst), swb "
    "21.5 s at its open and 21.5 to 21.8 s while it plays (the extra 2 s is the delay)"
)
_CLAIM_LEAD_LIE = (
    _CLAIM_AND_LENGTH
    + "; with the lie of 54,000,000 bytes Chromium keeps 2.3 s ahead while it plays (the "
    "window of a stream, as in `length-54m-mp3`), swb 20.5 to 21.8 s: a resource with a "
    "known size has no window (step 3a), and the burst is in its cache; the cause of Chromium's "
    "window here, and of its 19.6 s with the real length, is not known"
)
for _case in (
    "length-int-max-mp3",
    "length-54m-mp3",
    "length-int-max-aac",
    "length-54m-aac",
    "length-54m-mp3-end",
):
    reason = _LENGTH_END if _case.endswith("-end") else _LENGTH_LIE
    DEPARTURES[(_case, "quiet")] = reason
    for _field in ("d", "sk", "rs", "ns"):
        STATE_DEPARTURES[(_case, _field)] = reason
    for _field in ("d", "sk", "ns"):
        END_DEPARTURES[(_case, _field)] = reason
for _case, _reason in (
    ("length-54m-mp3-end", _LENGTH_END),
    ("chunked-mp3-lost", _RESET),
    ("chunked-mp3-end", _CHUNKED_END),
):
    DEPARTURES[(_case, "event-times")] = _reason
    DEPARTURES[(_case, "stats")] = _reason
for _case in ("length-54m-mp3-end", "chunked-mp3-lost"):
    DEPARTURES[(_case, "server")] = (
        "swb does not reconnect (Chromium asks again with `Range: bytes=N-`; see `lost-connection`)"
    )
DEPARTURES.update(
    {
        ("length-54m-mp3-end", "buffered-lead"): _LENGTH_END,
        ("length-54m-mp3-end", "buffered-ahead"): _LENGTH_END,
        ("chunked-mp3-end", "buffered-ahead"): _CHUNKED_END,
        ("chunked-mp3-end", "buffered-lead"): _CHUNKED_END,
        ("chunked-mp3-end", "end"): _CHUNKED_END,
        ("icy-mp3", "event-times"): _ICY_START,
        ("icy-mp3", "quiet"): _ICY_START,
        ("icy-lf-mp3", "event-times"): _ICY_START,
        ("icy-lf-mp3", "quiet"): _ICY_START,
        ("icy-mp3-no-burst", "event-times"): _ICY_NO_BURST,
        ("icy-mp3-no-burst", "quiet"): _ICY_NO_BURST,
        ("icy-mp3-no-burst", "buffered-ahead"): _ICY_NO_BURST,
        ("chunked-mp3-no-burst", "events"): _NO_BURST,
        ("chunked-mp3-no-burst", "event-times"): _NO_BURST,
        ("chunked-mp3-no-burst", "quiet"): _NO_BURST,
        ("ranges-claimed-seek", "stats"): (
            "the rate of the media time includes the jump of the seek past `buffered`, whose "
            "target follows the length of `buffered` (see `seek`)"
        ),
    }
)
for _case, _lead in (
    ("length-54m-ranges-mp3", _CLAIM_LEAD_LIE),
    ("ranges-claimed-length-mp3", _CLAIM_LEAD_REAL),
):
    for _key in ("event-times", "quiet"):
        DEPARTURES[(_case, _key)] = _CLAIM_AND_LENGTH
    DEPARTURES[(_case, "buffered-ahead")] = _lead
DEPARTURES[("length-54m-ranges-mp3", "buffered")] = _CLAIM_AND_LENGTH
DEPARTURES[("ranges-claimed-length-mp3", "buffered-lead")] = _CLAIM_LEAD_REAL
STATE_DEPARTURES.update(
    {
        ("chunked-mp3-lost", "ct"): _RESET,
        ("length-54m-mp3-end", "ct"): _LENGTH_END,
        ("chunked-mp3-end", "d"): _CLOSE,
        ("chunked-mp3-end", "ct"): _CLOSE,
        ("chunked-mp3-end", "rs"): _CHUNKED_END,
        ("chunked-mp3-end", "ns"): _CHUNKED_END,
        ("ranges-claimed-seek", "ns"): _SEEK_NS,
        ("ranges-claimed-seek", "ct"): (
            "`seeking`'s `currentTime` is the target that the case takes from the length of "
            "`buffered` (57.29 s in Chromium, 58.02 s in swb: see `seek`)"
        ),
    }
)
END_DEPARTURES[("ranges-claimed-seek", "ns")] = _SEEK_NS


@dataclass
class Check:
    """One comparison of a case: `ok` when swb is within the tolerance (or the difference is
    a departure: then `reason` says why)."""

    key: str
    ok: bool
    detail: str
    reason: str | None = None

    @property
    def failed(self) -> bool:
        return not self.ok and self.reason is None


@dataclass
class CaseReport:
    """The checks of one case."""

    name: str
    checks: list[Check] = field(default_factory=list)
    error: str | None = None

    @property
    def failed(self) -> bool:
        return self.error is not None or any(c.failed for c in self.checks)


# --- Making the answers ----------------------------------------------------------------


def _number(value: Any) -> Any:
    """`Infinity` and `NaN` are `None` (JSON has neither; Chromium's runs have `null`)."""
    if isinstance(value, float) and (math.isinf(value) or math.isnan(value)):
        return None
    return value


def _ranges(ranges: Any) -> list[list[float | None]]:
    return [[_number(a), _number(b)] for a, b in ranges or []]


def _round(value: Any, digits: int = 3) -> Any:
    return round(value, digits) if isinstance(value, float) else value


def _state(e: dict[str, Any]) -> dict[str, Any]:
    """The state of the element at an event or a sample, in the compact form."""
    state = {
        "ct": _round(e.get("ct")),
        "rs": e.get("rs"),
        "ns": e.get("ns"),
        "d": e.get("d"),
        "sk": _ranges(e.get("sk")),
        "b": [[_round(a), _round(b)] for a, b in _ranges(e.get("b"))],
    }
    if e.get("er") is not None:
        state["er"] = e["er"]
    return state


def _end_state(e: dict[str, Any]) -> dict[str, Any]:
    state = _state(e)
    for key in ("p", "e", "v", "mu"):
        if key in e:
            state[key] = e[key]
    return state


def compact_events(marks: dict[str, Any]) -> list[dict[str, Any]]:
    """The events of a run, in the compact form: the name, the tag of the element (the cases
    with two elements), the time in ms after the click, and the state."""
    t0 = marks.get("t0") or 0
    events: list[dict[str, Any]] = []
    first: dict[tuple[str, str], dict[str, Any]] = {}
    for e in marks.get("ev") or []:
        item = {"e": e.get("e2", "?"), "t": round(e["t"] - t0)}
        if e.get("tag"):
            item["tag"] = e["tag"]
        item.update(_state(e))
        if item["e"] in QUIET_EVENTS:
            # `progress` and `suspend` come in numbers that follow the network's reads: the
            # first of each is kept, with the count.
            key = (item["e"], item.get("tag", ""))
            if key in first:
                first[key]["n"] += 1
                continue
            item["n"] = 1
            first[key] = item
        events.append(item)
    return events


def steady_ahead(marks: dict[str, Any]) -> dict[str, float] | None:
    """The least and the greatest range that `buffered` has ahead of the media time, over the
    samples from `STEADY_AFTER_MS` after the first `playing` to the end of a run that plays."""
    events = marks.get("ev") or []
    playing = [e["t"] for e in events if e.get("e2") == "playing"]
    if not playing:
        return None
    from_t = playing[0] + STEADY_AFTER_MS
    ahead = [
        s["b"][-1][1] - s["ct"]
        for s in marks.get("s") or []
        if s["t"] >= from_t and not s["p"] and s["rs"] >= 3 and s["b"] and s["b"][-1][1] >= s["ct"]
    ]
    if not ahead:
        return None
    return {"min": round(min(ahead), 2), "max": round(max(ahead), 2)}


def normalise_extra(extra: dict[str, Any]) -> dict[str, Any]:
    """The case's own values in a form that does not depend on the length of `buffered` (the
    `seek` case aims at the middle of it): a seek is its offset from the target and the
    distance that the position moved in the 3 s after it."""
    seeks = extra.get("seeks")
    if isinstance(seeks, list):
        extra["seeks"] = [
            {
                "label": s["label"],
                "threw": s.get("threw"),
                "set_offset": round(s["ct_after_set"] - s["to"], 2),
                "moved_in_3s": round(s["ct_after_3s"] - s["ct_after_set"], 1),
            }
            for s in seeks
        ]
    at = extra.get("buffered_at_seeks")
    if isinstance(at, dict):
        extra["buffered_at_seeks"] = {"start": at.get("start")}
    return extra


def compact_case(value: dict[str, Any]) -> dict[str, Any]:
    """The answer of one run of a case (`liveRun`'s value: the marks, the server's view, and
    the case's own fields)."""
    marks = value["m"]
    t0 = marks.get("t0") or 0
    samples = marks.get("s") or []
    stats = analyze(marks, (value.get("end") or 0) / 1000)
    answer: dict[str, Any] = {"play": marks.get("play"), "events": compact_events(marks)}
    resolved = [m for m in marks.get("marks") or [] if m.get("label") == "play resolved"]
    if resolved:
        answer["play_resolved_ms"] = round(resolved[0]["t"] - t0)
    if samples:
        answer["end"] = _end_state(samples[-1])
    ahead = steady_ahead(marks)
    if ahead:
        answer["steady_ahead"] = ahead
    answer["stats"] = {
        key: stats[key]
        for key in ("ct_rate", "stall_count", "stall_total_ms", "waiting_at_ms")
        if key in stats
    }
    extra = {k: v for k, v in value.items() if k not in ("m", "log", "end")}
    if extra:
        answer["extra"] = normalise_extra(extra)
    answer["server"] = [
        {
            "path": e.get("path"),
            "range": e.get("range"),
            "closed_by": e.get("closed_by"),
            "sent": e.get("sent"),
            "at": e.get("at"),
        }
        for e in value.get("log") or []
    ]
    return answer


def merge_runs(runs: list[dict[str, Any]]) -> dict[str, Any]:
    """One answer from the compact answers of several runs of a case: the first run's, with
    the median time of each event (`t`) and the least and the greatest (`t_min`, `t_max`),
    when the runs have the same events in the same order."""
    first = runs[0]
    names = [[(e["e"], e.get("tag")) for e in r["events"]] for r in runs]
    merged = json.loads(json.dumps(first))
    if len(runs) > 1 and all(n == names[0] for n in names):
        for i, event in enumerate(merged["events"]):
            times = [r["events"][i]["t"] for r in runs]
            event["t"] = round(statistics.median(times))
            event["t_min"], event["t_max"] = min(times), max(times)
        merged["runs"] = len(runs)
    else:
        merged["runs"] = 1
        merged["note"] = "the events differ between runs; the first run's"
    return merged


def run_values(text: str) -> dict[str, dict[str, Any]]:
    """The first `js` value with marks of each case in the JSON that `swbtools probe --json`
    printed (`live_audio.probe_values` without its filter on the `m` of the value): a case that
    measures its own fields (`loadedmetadata-threshold`) has none."""
    data = json.loads(text)
    values: dict[str, dict[str, Any]] = {}
    for case in data.get("cases", []):
        for row in case.get("results", []):
            if row.get("kind") == "js" and isinstance(row.get("value"), dict):
                values[case["name"]] = row["value"]
                break
    return values


def compact_value(value: dict[str, Any]) -> dict[str, Any]:
    """The answer of one run: with marks the full compact form, else the fields of the case."""
    if isinstance(value.get("m"), dict):
        return compact_case(value)
    answer = {k: v for k, v in value.items() if k != "log"}
    answer["server"] = [
        {"path": e.get("path"), "range": e.get("range"), "closed_by": e.get("closed_by")}
        for e in value.get("log") or []
    ]
    return {"extra": answer, "events": [], "server": answer.pop("server")}


def build_answers(texts: list[str], source: str) -> dict[str, Any]:
    """The answers file from the outputs of several runs of the same cases."""
    runs = [run_values(t) for t in texts]
    names = [n for n in runs[0] if all(n in r for r in runs)]
    cases = {}
    for name in names:
        cases[name] = merge_runs([compact_value(r[name]) for r in runs])
    return {
        "source": source,
        "runs": len(texts),
        "tolerance": {"event_ms": TOLERANCE_MS, "buffered_s": TOLERANCE_BUFFERED_S},
        "cases": cases,
    }


def write_answers(path: Path, answers: dict[str, Any]) -> None:
    """Writes the answers, one event to a line."""
    lines = ["{"]
    for key in ("source", "runs", "tolerance"):
        lines.append(f"  {json.dumps(key)}: {json.dumps(answers[key])},")
    lines.append('  "cases": {')
    names = list(answers["cases"])
    for n, name in enumerate(names):
        case = answers["cases"][name]
        lines.append(f"    {json.dumps(name)}: {{")
        keys = list(case)
        for k, key in enumerate(keys):
            comma = "," if k < len(keys) - 1 else ""
            if key == "events":
                lines.append('      "events": [')
                for i, event in enumerate(case["events"]):
                    tail = "," if i < len(case["events"]) - 1 else ""
                    lines.append(f"        {json.dumps(event, separators=(', ', ': '))}{tail}")
                lines.append(f"      ]{comma}")
            else:
                lines.append(f"      {json.dumps(key)}: {json.dumps(case[key])}{comma}")
        lines.append("    }" + ("," if n < len(names) - 1 else ""))
    lines.append("  }")
    lines.append("}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def load_answers(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


# --- Comparing -------------------------------------------------------------------------


def _check(report: CaseReport, key: str, ok: bool, detail: str) -> None:
    reason = None if ok else DEPARTURES.get((report.name, key)) or DEPARTURES.get(("*", key))
    report.checks.append(Check(key, ok, detail, reason))


def _time_tolerance(event: dict[str, Any]) -> float:
    """The tolerance of the time of Chromium's `event`: 50 ms, and for an event before the
    click (the cases that make the element 6 s before it) 200 ms, because the time from the
    page's load to the click is the harness's (Playwright adds 50 to 140 ms to the wait)."""
    return TOLERANCE_MS if event["t"] >= 0 else PRECLICK_TOLERANCE_MS


def _loud(events: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [e for e in events if e["e"] not in QUIET_EVENTS]


def _until(events: list[dict[str, Any]], name: str) -> list[dict[str, Any]]:
    """The events up to and with the first one named `name` (all of them when there is none)."""
    for i, e in enumerate(events):
        if e["e"] == name:
            return events[: i + 1]
    return events


def _label(e: dict[str, Any]) -> str:
    return f"{e.get('tag', '')}:{e['e']}" if e.get("tag") else e["e"]


def _align(
    chromium: list[dict[str, Any]], swb: list[dict[str, Any]]
) -> tuple[list[tuple[dict[str, Any], dict[str, Any]]], list[str]]:
    """The events that both have (aligned by their order) and the differences in the sequence."""
    a = [_label(e) for e in chromium]
    b = [_label(e) for e in swb]
    matcher = difflib.SequenceMatcher(a=a, b=b, autojunk=False)
    pairs = []
    differences = []
    for op, i1, i2, j1, j2 in matcher.get_opcodes():
        if op == "equal":
            pairs.extend(zip(chromium[i1:i2], swb[j1:j2], strict=True))
        else:
            where = f"after {a[i1 - 1]}" if i1 else "at the start"
            differences.append(
                f"{where}: Chromium {' '.join(a[i1:i2]) or '-'}, swb {' '.join(b[j1:j2]) or '-'}"
            )
    return pairs, differences


def _ahead(e: dict[str, Any]) -> float | None:
    return e["b"][-1][1] - e["ct"] if e.get("b") and e["b"][-1][1] is not None else None


def _compare_events(report: CaseReport, answer: dict[str, Any], swb: dict[str, Any]) -> None:
    chromium = _loud(answer["events"])
    ours = _loud(swb["events"])
    stop = TRUNCATE_AFTER.get(report.name)
    if stop is not None:
        chromium, ours = _until(chromium, stop), _until(ours, stop)
    pairs, differences = _align(chromium, ours)
    _check(
        report,
        "events",
        not differences,
        "the same events in the same order"
        if not differences
        else "; ".join(differences[:6]) + (" ..." if len(differences) > 6 else ""),
    )
    worst = max(
        pairs, key=lambda p: abs(p[1]["t"] - p[0]["t"]) - _time_tolerance(p[0]), default=None
    )
    if worst is not None:
        delta = worst[1]["t"] - worst[0]["t"]
        _check(
            report,
            "event-times",
            abs(delta) <= _time_tolerance(worst[0]),
            f"largest difference {delta:+d} ms at {_label(worst[0])} "
            f"(Chromium {worst[0]['t']} ms, swb {worst[1]['t']} ms)",
        )
    bad = []
    listed: dict[str, list[str]] = {}
    for c, s in pairs:
        differences = [
            (key, f"{_label(c)} {key}: Chromium {c.get(key)}, swb {s.get(key)}")
            for key in ("rs", "ns", "d", "sk", "er")
            if c.get(key) != s.get(key)
        ]
        if abs((c["ct"] or 0) - (s["ct"] or 0)) > TOLERANCE_POSITION_S:
            differences.append(
                ("ct", f"{_label(c)} currentTime: Chromium {c['ct']}, swb {s['ct']}")
            )
        for key, text in differences:
            if (report.name, key) in STATE_DEPARTURES:
                listed.setdefault(key, []).append(text)
            else:
                bad.append(text)
    _check(
        report,
        "states",
        not bad,
        "readyState, networkState, duration, seekable and currentTime agree at every event"
        if not bad and not listed
        else "; ".join(bad[:6]) + (f" (+{len(bad) - 6} more)" if len(bad) > 6 else "")
        if bad
        else "all fields agree at every event but the listed ones",
    )
    for key, texts in listed.items():
        report.checks.append(
            Check(
                f"states.{key}",
                False,
                "; ".join(texts[:4]) + (f" (+{len(texts) - 4} more)" if len(texts) > 4 else ""),
                STATE_DEPARTURES[(report.name, key)],
            )
        )
    bad = []
    for c, s in pairs:
        if (c["b"] == []) != (s["b"] == []) or len(c["b"]) != len(s["b"]):
            bad.append(f"{_label(c)}: Chromium {c['b']}, swb {s['b']}")
        elif any(
            x[0] is None or y[0] is None or abs(x[0] - y[0]) > TOLERANCE_BUFFERED_S
            for x, y in zip(c["b"], s["b"], strict=True)
        ):
            bad.append(f"{_label(c)}: a range starts elsewhere: Chromium {c['b']}, swb {s['b']}")
    _check(
        report,
        "buffered",
        not bad,
        "buffered is empty where Chromium's is, has the same number of ranges and the same starts"
        if not bad
        else "; ".join(bad[:5]) + (f" (+{len(bad) - 5} more)" if len(bad) > 5 else ""),
    )
    bad = []
    for c, s in pairs:
        ca, sa = _ahead(c), _ahead(s)
        if ca is None or sa is None or ca < LEAD_COMPARED_S:
            continue
        if not -LEAD_LESS_AT.get(c["e"], LEAD_LESS_S) <= sa - ca <= LEAD_MORE_S:
            bad.append(f"{_label(c)}: {ca:.2f} s ahead in Chromium, {sa:.2f} s in swb")
    _check(
        report,
        "buffered-lead",
        not bad,
        f"where Chromium has {LEAD_COMPARED_S} s or more ahead, swb's lead is at most "
        f"{LEAD_MORE_S} s more and {LEAD_LESS_S} s less"
        if not bad
        else "; ".join(bad[:5]) + (f" (+{len(bad) - 5} more)" if len(bad) > 5 else ""),
    )
    _compare_quiet(report, answer["events"], swb["events"])


def _compare_quiet(
    report: CaseReport, chromium: list[dict[str, Any]], swb: list[dict[str, Any]]
) -> None:
    bad = []
    for name in QUIET_EVENTS:
        c = [e for e in chromium if e["e"] == name]
        s = [e for e in swb if e["e"] == name]
        if bool(c) != bool(s):
            bad.append(f"{name}: Chromium {len(c)}, swb {len(s)}")
        elif c and abs(c[0]["t"] - s[0]["t"]) > _time_tolerance(c[0]):
            bad.append(f"first {name}: Chromium {c[0]['t']} ms, swb {s[0]['t']} ms")
    _check(
        report,
        "quiet",
        not bad,
        "progress and suspend: present as in Chromium, the first at the same time"
        if not bad
        else "; ".join(bad),
    )


def _compare_end(report: CaseReport, answer: dict[str, Any], swb: dict[str, Any]) -> None:
    c, s = answer.get("end"), swb.get("end")
    if c is None or s is None:
        return
    bad = []
    for key in ("rs", "ns", "d", "sk", "p", "e", "er"):
        if c.get(key) != s.get(key):
            text = f"{key}: Chromium {c.get(key)}, swb {s.get(key)}"
            reason = END_DEPARTURES.get((report.name, key))
            if reason:
                report.checks.append(Check(f"end.{key}", False, text, reason))
            else:
                bad.append(text)
    _check(
        report,
        "end",
        not bad,
        "the end state agrees (readyState, networkState, duration, seekable, paused, ended)"
        if not bad
        else "; ".join(bad),
    )
    ca, sa = answer.get("steady_ahead"), swb.get("steady_ahead")
    if ca and sa:
        ok = sa["min"] >= ca["min"] - LEAD_LESS_S and sa["max"] <= ca["max"] + LEAD_MORE_S
        _check(
            report,
            "buffered-ahead",
            ok,
            f"buffered ahead of the position while playing: Chromium {ca['min']} to "
            f"{ca['max']} s, swb {sa['min']} to {sa['max']} s (allowed: at most {LEAD_LESS_S} "
            f"s less at the least, {LEAD_MORE_S} s more at the greatest)",
        )
    cs, ss = answer.get("stats", {}), swb.get("stats", {})
    bad = []
    c_rate, s_rate = cs.get("ct_rate"), ss.get("ct_rate")
    if c_rate is not None and s_rate is not None and abs(c_rate - s_rate) > RATE_TOLERANCE:
        bad.append(f"ct_rate: Chromium {c_rate}, swb {s_rate}")
    if cs.get("stall_count") != ss.get("stall_count"):
        bad.append(f"stalls: Chromium {cs.get('stall_count')}, swb {ss.get('stall_count')}")
    _check(
        report,
        "stats",
        not bad,
        f"media time rate {ss.get('ct_rate')}, {ss.get('stall_count')} stalls (as Chromium)"
        if not bad
        else "; ".join(bad),
    )


def _diff_value(path: str, c: Any, s: Any, out: list[str]) -> None:
    """The differences of two measured values (nested): numbers by the tolerance of their
    name, the rest exactly."""
    if isinstance(c, dict) and isinstance(s, dict):
        for key in sorted(set(c) | set(s)):
            if key in ("at", "seconds", "log"):
                continue
            _diff_value(f"{path}.{key}", c.get(key), s.get(key), out)
    elif isinstance(c, list) and isinstance(s, list) and len(c) == len(s):
        for i, (x, y) in enumerate(zip(c, s, strict=True)):
            _diff_value(f"{path}[{i}]", x, y, out)
    elif isinstance(c, (int, float)) and isinstance(s, (int, float)):
        name = path.rsplit(".", 1)[-1]
        if name.startswith(("loadedmetadata", "loadeddata", "canplay")) or name.endswith("_ms"):
            tolerance = TOLERANCE_MS
        elif name.startswith("buffered") or name == "buffered":
            tolerance = TOLERANCE_BUFFERED_S
        else:
            tolerance = TOLERANCE_POSITION_S
        if abs(c - s) > tolerance:
            out.append(f"{path}: Chromium {c}, swb {s}")
    elif isinstance(c, str) and isinstance(s, str) and c.endswith(".html") and s.endswith(".html"):
        return  # the page's own URL: the number of the case folder differs
    elif c != s:
        out.append(f"{path}: Chromium {c}, swb {s}")


def _compare_extra(report: CaseReport, answer: dict[str, Any], swb: dict[str, Any]) -> None:
    if "extra" not in answer:
        return
    bad: list[str] = []
    _diff_value("", answer["extra"], swb.get("extra", {}), bad)
    _check(
        report,
        "extra",
        not bad,
        "the values that the case measures agree"
        if not bad
        else "; ".join(bad[:8]) + (f" (+{len(bad) - 8} more)" if len(bad) > 8 else ""),
    )


def _compare_server(report: CaseReport, answer: dict[str, Any], swb: dict[str, Any]) -> None:
    # Requests that start together (the five streams of `loadedmetadata-threshold`) arrive in
    # any order: they are compared in the order of their path and range.
    order = lambda e: (e.get("path") or "", e.get("range") or "")  # noqa: E731
    c = sorted(answer.get("server", []), key=order)
    s = sorted(swb.get("server", []), key=order)
    bad = []
    if len(c) != len(s):
        bad.append(f"requests: Chromium {len(c)}, swb {len(s)}")
    for i, (x, y) in enumerate(zip(c, s, strict=False)):
        for key in ("path", "range", "closed_by"):
            # `end` (the stream ran out) and an open connection differ by when the case
            # stopped looking, not by what the client did.
            a, b = (
                (x.get(key), y.get(key))
                if key != "closed_by"
                else (
                    x.get(key) or "end",
                    y.get(key) or "end",
                )
            )
            if a != b:
                bad.append(f"request {i + 1} {key}: Chromium {x.get(key)!r}, swb {y.get(key)!r}")
    _check(
        report,
        "server",
        not bad,
        f"{len(s)} request(s), the same Range headers and endings as Chromium"
        if not bad
        else "; ".join(bad[:6]),
    )


def compare_case(name: str, answer: dict[str, Any], value: dict[str, Any]) -> CaseReport:
    """Compares one swb run of a case (the `liveRun` value) with Chromium's answer."""
    report = CaseReport(name)
    swb = compact_value(value)
    if answer.get("play") != swb.get("play"):
        _check(
            report, "end", False, f"play(): Chromium {answer.get('play')}, swb {swb.get('play')}"
        )
    if answer.get("events") or swb.get("events"):
        _compare_events(report, answer, swb)
    _compare_end(report, answer, swb)
    _compare_extra(report, answer, swb)
    _compare_server(report, answer, swb)
    return report


def format_reports(reports: list[CaseReport], verbose: bool = False) -> str:
    """A text table: one line per check that differs (or all with `verbose`)."""
    lines = []
    for report in reports:
        status = "FAIL" if report.failed else "ok"
        lines.append(f"== {report.name}: {status}")
        if report.error:
            lines.append(f"   error: {report.error}")
        for c in report.checks:
            if c.ok and not verbose:
                continue
            mark = "  " if c.ok else ("! " if c.reason is None else "~ ")
            lines.append(f"   {mark}{c.key}: {c.detail}")
            if c.reason:
                lines.append(f"      departure: {c.reason}")
    return "\n".join(lines)
