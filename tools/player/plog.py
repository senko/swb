"""Reads the records of a player log run (M15 step 1a, docs/testing.md "The
videojs.org player"): `swbtools replay ... --init-script tools/player/player-log.js
--record "JSON.stringify({state: JSON.parse(window.__pstate()), len: window.__plog.length,
dump: window.__finalDump ? JSON.parse(window.__plogDump()) : null})"` writes a list of
records; the last one has `dump` (the log) when the steps end with
`{"eval": "window.__finalDump = true"}`.

    python3 tools/player/plog.py show RUN.json [--kinds a,b] [--skip a,b] [--from T] [--to T]
    python3 tools/player/plog.py states RUN.json
    python3 tools/player/plog.py same [--loose] RUN.json RUN.json...
    python3 tools/player/plog.py expect RUN.json [RUN.json...]
    python3 tools/player/plog.py data DIR [--also DIR ...] --out FILE
    python3 tools/player/plog.py thumbs RUN.json
    python3 tools/player/plog.py fullscreen RUN.json
    python3 tools/player/plog.py groups RUN.json [--media] [--out FILE]
    python3 tools/player/plog.py moments RUN.json [--out FILE]

`show` prints the log in order (time in ms of the page, kind, fields); `states` the
`__pstate()` record after the load and after each step group; `same` compares the
runs without times: the calls and the events in order (the exact `currentTime`
of a seek, the throttled events, the blob URLs, the input events, the feature
reads and the attribute changes, whose order between timers varies, do not
count). It prints the first difference. `expect` prints, as JSON, what the exit test of M15
step 3c compares (`expected`): the data of
`crates/automation/tests/data/videojs-player-chromium.json`.
"""

import argparse
import itertools
import json
import re
import sys
from pathlib import Path
from typing import Any

THROTTLED = {"timeupdate", "progress", "stalled", "suspend"}
NOISE_FIELDS = {
    "t",
    "where",
    "later",
    "ct",
    "buf",
    "bufBefore",
    "vp",
    "rect",
    "dur",
    "ts",
    "url",
    "head",
    "blobHead",
    "reads",
}


def load(path: Path) -> list[dict[str, Any]]:
    """The records of a run."""
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, list) or not data:
        raise ValueError(f"{path}: not a list of records")
    return data


def log_of(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The log of the last record (an empty list if the run has no dump)."""
    dump = records[-1].get("dump")
    return dump["log"] if dump else []


def show_lines(
    log: list[dict[str, Any]],
    kinds: set[str] | None = None,
    skip: frozenset[str] = frozenset(),
    start: float = float("-inf"),
    end: float = float("inf"),
) -> list[str]:
    """One line per entry: the time, the kind and the other fields as JSON."""
    out = []
    for entry in log:
        if (kinds and entry["k"] not in kinds) or entry["k"] in skip:
            continue
        if not start <= entry["t"] <= end:
            continue
        rest = {k: v for k, v in entry.items() if k not in ("t", "k")}
        out.append(f"{entry['t']:9.1f} {entry['k']:9} {json.dumps(rest, ensure_ascii=False)[:420]}")
    return out


def reduce(log: list[dict[str, Any]], loose: bool = False) -> list[str]:
    """The entries of a log without what changes from run to run (times, the
    exact seek targets, blob URLs, throttled events), one JSON text each. With `loose` (the
    scenarios of M15 step 6a, whose real time moves the playhead from run to run) the
    `cuechange` events and the targets of `currentTime` writes are left out too."""
    out = []
    for entry in log:
        if entry["k"] in ("input", "feature", "attr") or entry.get("ev") in THROTTLED:
            continue
        if loose and entry.get("ev") == "cuechange":
            continue
        kept = {k: v for k, v in entry.items() if k not in NOISE_FIELDS}
        if isinstance(kept.get("v"), str) and kept["v"].startswith("blob:"):
            kept["v"] = "blob:"
        if kept.get("p") == "currentTime":
            kept["v"] = 0 if loose else round(float(kept.get("v", 0)) * 2) / 2
        out.append(json.dumps(kept, sort_keys=True))
    return out


def first_difference(a: list[str], b: list[str]) -> str | None:
    """A description of the first entry where `a` and `b` differ, or None."""
    for number, (x, y) in enumerate(zip(a, b, strict=False)):
        if x != y:
            return f"entry {number}:\n  {x[:300]}\n  {y[:300]}"
    if len(a) != len(b):
        return f"one run is a prefix of the other ({len(a)} and {len(b)} entries)"
    return None


def buffer_kinds(log: list[dict[str, Any]]) -> dict[str, str]:
    """The kind (`video`, `audio`) of each source buffer of `log` by its object name `sb#N`, in
    the order of the `addSourceBuffer` calls."""
    kinds: dict[str, str] = {}
    for entry in log:
        if entry["k"] == "call" and entry.get("m") == "addSourceBuffer":
            kinds[f"sb#{len(kinds) + 1}"] = entry["a"][0].split("/")[0]
    return kinds


def source_call(entry: dict[str, Any], kinds: dict[str, str]) -> tuple[str, str, Any] | None:
    """Classifies a log entry that is a call or an event of the media source or of one of its
    buffers: `(what, part, detail)` with `part` `video`, `audio` or `source`; `what` is
    `append` (`detail`: the bytes), `remove` (`(start, end)`), `endOfStream`, `duration` (the
    value written) or `event` (the name). `None` for any other entry. The reducers `expected`,
    `expected_of` and `moments` format the result (and the Rust ones in
    `crates/automation/tests/common/player.rs` do the same, in `buffer_kinds` and `buffer_of`)."""
    kind, name = entry["k"], entry.get("m") or entry.get("ev")
    if kind == "call" and entry.get("o") in kinds:
        part = kinds[entry["o"]]
        if name == "appendBuffer":
            return ("append", part, entry["bytes"])
        if name == "remove":
            return ("remove", part, (entry["a"][0], entry["a"][1]))
        return None
    if kind == "call" and name == "endOfStream":
        return ("endOfStream", "source", None)
    if kind == "set" and entry.get("p") == "duration":
        return ("duration", "source", entry["v"])
    if kind == "ms-ev":
        return ("event", "source", name)
    return None


def expected(log: list[dict[str, Any]]) -> dict[str, Any]:
    """What `crates/automation/tests/videojs_player.rs` compares of a run: the events of the
    page's `video` in order (`NAME rs=N WxH`, without the throttled events), the playhead at
    each `resize`, the calls on each source buffer (`append BYTES`, `remove START END`), and the
    source's `duration` writes, `endOfStream()` calls and events. Each part keeps its own order,
    so that the order between the two buffers (a matter of timing) does not count."""
    out: dict[str, Any] = {"element": [], "resize": [], **expected_of(log, buffer_kinds(log))}
    for entry in log:
        name = entry.get("m") or entry.get("ev")
        if entry["k"] == "media-ev" and entry["o"] == "video#1" and name not in THROTTLED:
            out["element"].append(f"{name} rs={entry['rs']} {entry['vw']}x{entry['vh']}")
            if name == "resize":
                out["resize"].append([entry["vw"], entry["vh"], round(entry["ct"], 2)])
    return out


def thumbnails(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """What the exit test compares of the timeline preview after each step group of the
    scenario `hover-timeline` (M15 step 4b): the popup `div.media-slider-thumbnail` (its
    rectangle and opacity), the `transform` of `img.media-slider-thumbnail-image`, the label
    of the time slider, and the preview's `data-*` attributes. The record after the load
    (the first) is not a group's."""
    out = []
    for record in records[1:]:
        state = record["state"]
        thumb = state.get("thumb") or {}
        image = state.get("thumbImg") or {}
        preview = state.get("preview") or {}
        out.append(
            {
                "popup": thumb.get("r"),
                "opacity": thumb.get("op"),
                "transform": image.get("tr"),
                "image": [image.get("w"), image.get("h"), image.get("nw"), image.get("nh")],
                "label": state.get("timeValue"),
                "preview": preview.get("data"),
            }
        )
    return out


def fullscreen_groups(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """What the exit test compares of the scenario `fullscreen` (M15 step 5) after each step
    group: the fullscreen element and the `data-*` attributes of the skin (`__pstate()`), and
    the Fullscreen API's calls and events of the group in order (`requestFullscreen`,
    `requestFullscreen resolved`, `fullscreenchange ELEMENT`, `exitFullscreen`, ...), with the
    changes of the fullscreen button's `data-fullscreen` and `aria-label`. The log's own second
    sample of an event (`later`) and the time stamps are left out. The record after the load
    (the first) is not a group's."""
    log = log_of(records)
    out = []
    for before, record in itertools.pairwise(records):
        events = []
        for entry in log[before["len"] : record["len"]]:
            if entry["k"] == "fs" and "later" not in entry:
                name = entry.get("m") or entry.get("ev")
                target = entry.get("target") or entry.get("on")
                events.append(f"{name} {target}" if target else name)
            elif (
                entry["k"] == "attr"
                and "media-fullscreen-button" in entry["el"]
                and entry["name"] in ("aria-label", "data-fullscreen")
            ):
                events.append(f"attr {entry['name']}={_attr_text(entry['v'])}")
        state = record["state"]
        out.append({"fsEl": state["fsEl"], "skin": state["skin"], "events": events})
    return out


#: Attribute changes that follow the time of the video, not the group: left out of `groups`.
TIMED_ATTRS = ("remaining-time-value", "current-time-value", "duration-value")


def _attr_text(value: Any) -> str:
    """The text of the value of an `attr` entry in `ELEMENT NAME=VALUE` (`None` for a removed
    attribute). The Rust reducers have it as `attr_text` in `tests/common/player.rs`."""
    return str(value)


def _no_id(description: str) -> str:
    """An element description (`tag#id.class.class`) without its id."""
    return re.sub(r"#[^.=\s]+", "", description)


def _round(value: Any, digits: int) -> Any:
    return round(value, digits) if isinstance(value, float) else value


def player_groups(records: list[dict[str, Any]], media: bool = False) -> list[dict[str, Any]]:
    """What the exit tests of M15 step 6a compare of the scenarios `keys`, `autohide`, `seek` and
    `menus` after each step group (the record after the load, the first, is not a group's). With
    `media` (the scenarios `slow` and `quality`, M15 step 6b) each group also has `media`, the
    calls on the source and its buffers in the group (`media_calls`), and `buffering`, the
    spinner's `data-visible` and opacity at the end of the group:

    - `video`: `paused`, `ended`, `muted`, `volume`, `rate`, `seeking` and `readyState` of the
      page's video at the end of the group;
    - `ct`: its `currentTime`; `ctAtInput`: that time taken back to the first input event of the
      group (minus the time since, while it plays: Playwright's calls take real time that swb's
      do not, so the playheads of the two differ by the extra time); `jump`: `ctAtInput` minus
      where the previous group's playhead was at the input (a seek of 10 s gives 10);
    - `events`: the page's video's events of the group in order (the throttled ones left out;
      `resize` only in a group with a seek, where its place among `seeking` and `seeked`
      counts: in another group it comes when the playhead passes 3.96 s, where the stream goes
      to 720p, and the group of that depends on the real time of the run); `resizes`: the
      sizes of all the `resize` events of the group; `seekTargets`: the values that the page
      wrote to `currentTime` (to 0.1 s);
    - `attrs`: the attribute changes of the player in the group, as `ELEMENT NAME=VALUE`, each
      once and sorted (the labels that follow the time left out);
    - `userActive`: the changes of `data-user-active`, `[ELEMENT, VALUE, MS SINCE THE LAST
      INPUT]` (the controls hide 2 s after it and come back within a few ms of the next one);
    - the other fields of `__pstate()` that describe the screen: `skin`, `controls` (its
      opacity and visibility), `volSlider`, `menu`, `popovers`, `expanded`, `pressed`,
      `active`, `dialogs` and `fsEl`."""
    log = log_of(records)
    out = []
    for before, record in itertools.pairwise(records):
        part = log[before["len"] : record["len"]]
        state, last = record["state"], before["state"]
        inputs = [e for e in part if e["k"] == "input"]
        started = inputs[0]["t"] if inputs else last["t"]
        video_events = [
            e
            for e in part
            if e["k"] == "media-ev" and e["o"] == "video#1" and e["ev"] not in THROTTLED
        ]
        seeks = any(e["ev"] == "seeking" for e in video_events)
        events = [e["ev"] for e in video_events if seeks or e["ev"] != "resize"]
        resizes = [[e["vw"], e["vh"]] for e in video_events if e["ev"] == "resize"]
        targets = [
            round(float(e["v"]), 1) for e in part if e["k"] == "set" and e.get("p") == "currentTime"
        ]
        attrs: set[str] = set()
        active: list[list[Any]] = []
        for e in part:
            if e["k"] != "attr":
                continue
            if e["name"] == "data-user-active":
                before_input = [i["t"] for i in log if i["k"] == "input" and i["t"] <= e["t"]]
                since = e["t"] - before_input[-1] if before_input else None
                item = [e["el"], e["v"], None if since is None else round(since)]
                if item[:2] not in [a[:2] for a in active]:
                    active.append(item)
            elif e["name"] != "data-swbpick" and not any(e["el"].endswith(s) for s in TIMED_ATTRS):
                attrs.add(f"{_no_id(e['el'])} {e['name']}={_attr_text(e['v'])}")
        video, was = state["video"], last["video"]
        playing = not video["paused"]
        at_input = video["ct"] - ((state["t"] - started) / 1000 if playing else 0)
        was_at_input = was["ct"] + ((started - last["t"]) / 1000 if not was["paused"] else 0)
        controls = state["controls"] or {}
        slider = state["volSlider"]
        extra: dict[str, Any] = {}
        if media:
            spinner = state["buffering"] or {}
            extra = {
                "media": media_calls(log, part),
                "buffering": [spinner.get("data"), spinner.get("op"), spinner.get("vis")],
                "size": [video["vw"], video["vh"]],
            }
        out.append(
            {
                **extra,
                "video": {
                    "paused": video["paused"],
                    "ended": video["ended"],
                    "muted": video["muted"],
                    "volume": _round(video["vol"], 4),
                    "rate": video["rate"],
                    "seeking": video["seeking"],
                    "readyState": video["rs"],
                },
                "ct": video["ct"],
                "ctAtInput": round(at_input, 3),
                "jump": round(at_input - was_at_input, 3),
                "events": events,
                "resizes": resizes,
                "seekTargets": targets,
                "attrs": sorted(attrs),
                "userActive": active,
                "skin": state["skin"],
                "controls": [controls.get("op"), controls.get("vis")],
                "volSlider": slider and [slider["op"], slider["vis"], slider["disp"]],
                # The rendition that "Auto" has chosen at that moment is hls.js's own timing.
                "menu": [re.sub(r"Auto \(\d+p\)", "Auto (?p)", m) for m in state["menu"]],
                # The generated ids (`#base-ui-_r47R_d_`) are left out.
                "popovers": [_no_id(e) for e in state["popovers"]],
                "expanded": [_no_id(e) for e in state["expanded"]],
                "pressed": [_no_id(e) for e in state["pressed"]],
                "active": _no_id(state["active"]),
                "dialogs": state["dialogs"],
                "fsEl": state["fsEl"],
            }
        )
    return out


#: The events of the page's video that `moments` keeps (the playback states).
MOMENT_EVENTS = (
    "playing",
    "waiting",
    "canplay",
    "canplaythrough",
    "seeking",
    "seeked",
    "pause",
    "play",
    "ended",
    "resize",
    "emptied",
    "error",
)


def media_calls(log: list[dict[str, Any]], part: list[dict[str, Any]]) -> dict[str, list[str]]:
    """The calls on the source and its buffers in `part` of `log` (a step group), in the form
    that `expected` gives for a whole run: `video` and `audio` (`append BYTES`, `remove START
    END`) and `source` (`duration N`, `endOfStream`, `sourceopen`, `sourceended`,
    `sourceclose`), each in its own order. The kind of a buffer comes from the `addSourceBuffer`
    calls of the whole `log`."""
    return expected_of(part, buffer_kinds(log))


def expected_of(part: list[dict[str, Any]], kinds: dict[str, str]) -> dict[str, list[str]]:
    """`media_calls` for `part` with the buffer kinds known."""
    out: dict[str, list[str]] = {"video": [], "audio": [], "source": []}
    for entry in part:
        call = source_call(entry, kinds)
        if call is None:
            continue
        what, buffer, detail = call
        if what == "append":
            text = f"append {detail}"
        elif what == "remove":
            text = f"remove {detail[0]:.3f} {detail[1]:.3f}"
        elif what == "duration":
            text = f"duration {detail}"
        else:
            text = detail if what == "event" else what
        out[buffer].append(text)
    return out


def moments(records: list[dict[str, Any]]) -> dict[str, Any]:
    """The timeline that the hero tests of the slow replay compare (M15 step 6b): the times in
    ms of page time since the first click (the click on the play button: the load's real time
    differs between the runs and between the browsers, the click does not), as `[dt, ...]`
    lists in the order of the log.

    - `events`: the page's video's playback events (`MOMENT_EVENTS`) as `[name, dt, ct,
      readyState, "WxH"]`;
    - `spinner`: the changes of `data-visible` of `div.media-buffering-indicator`, `["on" or
      "off", dt]`;
    - `appends`: for `video` and `audio`, `[bytes, dt]`; `removes`: `[buffer, start, end, dt]`;
    - `source`: the source's calls and events, `[name, dt]`;
    - `resizes`: `[width, height, ct]` of the `resize` events;
    - `requests`: the media requests of the resource timing, `[url tail, start, end]` in ms since
      the click (the delays of the slow replay)."""
    log = log_of(records)
    clicks = [e["t"] for e in log if e["k"] == "input" and e.get("ev") == "click"]
    if not clicks:
        raise ValueError("the run has no click")
    click = clicks[0]
    kinds = buffer_kinds(log)
    out: dict[str, Any] = {
        "events": [],
        "spinner": [],
        "appends": {"video": [], "audio": []},
        "removes": [],
        "source": [],
        "resizes": [],
        "requests": [],
    }
    for entry in log:
        kind, name = entry["k"], entry.get("m") or entry.get("ev")
        dt = round(entry["t"] - click)
        call = source_call(entry, kinds)
        if call is not None:
            what, buffer, detail = call
            if what == "append":
                out["appends"][buffer].append([detail, dt])
            elif what == "remove":
                out["removes"].append([buffer, round(detail[0], 3), round(detail[1], 3), dt])
            elif what == "duration":
                out["source"].append([f"duration {detail}", dt])
            else:
                out["source"].append([detail if what == "event" else what, dt])
        elif kind == "media-ev" and entry["o"] == "video#1" and name in MOMENT_EVENTS:
            size = f"{entry['vw']}x{entry['vh']}"
            out["events"].append([name, dt, round(entry["ct"], 3), entry["rs"], size])
            if name == "resize":
                out["resizes"].append([entry["vw"], entry["vh"], round(entry["ct"], 2)])
        elif (
            kind == "attr"
            and entry["name"] == "data-visible"
            and entry["el"] == "div.media-buffering-indicator"
        ):
            out["spinner"].append(["on" if entry["v"] is not None else "off", dt])
    resources = (records[-1].get("dump") or {}).get("resources", [])
    for r in resources:
        if "m4s" in r["u"] or r["u"].endswith(".mp4"):
            out["requests"].append([r["u"][-12:], round(r["s"] - click), round(r["re"] - click)])
    return out


def state_lines(records: list[dict[str, Any]]) -> list[str]:
    """One line per `__pstate()` record."""
    out = []
    for record in records:
        state = record["state"]
        video = state["video"] or {}
        out.append(
            f"t={state['t']:9.1f} ct={video.get('ct')} paused={video.get('paused')} "
            f"ended={video.get('ended')} rs={video.get('rs')} {video.get('vw')}x{video.get('vh')} "
            f"muted={video.get('muted')} vol={video.get('vol')} rate={video.get('rate')} "
            f"skin={state['skin']} fs={state['fsEl']}"
        )
    return out


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    show = commands.add_parser("show", help="the log in order")
    show.add_argument("run", type=Path)
    show.add_argument("--kinds", help="only these kinds (comma-separated)")
    show.add_argument("--skip", help="not these kinds (comma-separated)")
    show.add_argument("--from", dest="start", type=float, default=float("-inf"))
    show.add_argument("--to", dest="end", type=float, default=float("inf"))
    states = commands.add_parser("states", help="the state records")
    states.add_argument("run", type=Path)
    same = commands.add_parser("same", help="compare runs without times")
    same.add_argument("runs", type=Path, nargs="+")
    same.add_argument(
        "--loose",
        action="store_true",
        help="also ignore the cuechange events and the targets of currentTime writes",
    )
    expect = commands.add_parser("expect", help="the data of the exit test, as JSON")
    expect.add_argument("runs", type=Path, nargs="+")
    data = commands.add_parser(
        "data", help="the data file of the exit test from DIR/chromium-SCENARIO-1.json"
    )
    data.add_argument("directory", type=Path)
    data.add_argument(
        "--also",
        type=Path,
        action="append",
        default=[],
        help="another directory with runs of the scenarios that DIR lacks (repeatable)",
    )
    data.add_argument("--out", type=Path, required=True)
    thumbs = commands.add_parser(
        "thumbs", help="the timeline preview after each group of a hover-timeline run, as JSON"
    )
    thumbs.add_argument("run", type=Path)
    fullscreen = commands.add_parser(
        "fullscreen", help="the fullscreen API's calls, events and states after each group, as JSON"
    )
    fullscreen.add_argument("run", type=Path)
    groups = commands.add_parser(
        "groups",
        help="the state, events and attribute changes after each group of a run of keys, "
        "autohide, seek or menus, as JSON",
    )
    groups.add_argument("run", type=Path)
    groups.add_argument("--out", type=Path, help="write the JSON here (a test's data file)")
    groups.add_argument(
        "--media",
        action="store_true",
        help="also the calls on the source, the spinner and the frame size (slow, quality)",
    )
    moment = commands.add_parser(
        "moments", help="the timeline of a run since its first click, as JSON (slow replay)"
    )
    moment.add_argument("run", type=Path)
    moment.add_argument("--out", type=Path, help="write the JSON here (a test's data file)")
    return parser


EXIT_TEST_SCENARIOS = ("idle", "play-end", "quality", "hover-timeline")


def main(argv: list[str]) -> int:
    parser = _parser()
    args = parser.parse_args(argv[1:])
    if args.command == "same":
        if len(args.runs) < 2:
            parser.error("same needs at least two runs")
        runs = [reduce(log_of(load(path)), args.loose) for path in args.runs]
        status = 0
        for path, run in zip(args.runs[1:], runs[1:], strict=True):
            difference = first_difference(runs[0], run)
            print(f"{path.name}: {'equal' if difference is None else 'differs at ' + difference}")
            status |= difference is not None
        return status
    if args.command == "data":
        data = {}
        for name in EXIT_TEST_SCENARIOS:
            for directory in [args.directory, *args.also]:
                path = directory / f"chromium-{name}-1.json"
                if path.exists():
                    data[name] = expected(log_of(load(path)))
                    break
            else:
                parser.error(f"no chromium-{name}-1.json in the directories")
        args.out.write_text(json.dumps(data, indent=1) + "\n", encoding="utf-8")
        return 0
    if args.command == "thumbs":
        print(json.dumps(thumbnails(load(args.run)), indent=1))
        return 0
    if args.command == "fullscreen":
        print(json.dumps(fullscreen_groups(load(args.run)), indent=1))
        return 0
    if args.command in ("groups", "moments"):
        records = load(args.run)
        result = (
            player_groups(records, args.media) if args.command == "groups" else moments(records)
        )
        text = json.dumps(result, indent=1)
        if args.out:
            args.out.write_text(text + "\n", encoding="utf-8")
        else:
            print(text)
        return 0
    if args.command == "expect":
        results = [expected(log_of(load(path))) for path in args.runs]
        for path, result in zip(args.runs[1:], results[1:], strict=True):
            if result != results[0]:
                print(f"{path.name} differs from {args.runs[0].name}", file=sys.stderr)
        print(json.dumps(results[0], indent=1))
        return 0
    records = load(args.run)
    if args.command == "states":
        print("\n".join(state_lines(records)))
        return 0
    kinds = set(args.kinds.split(",")) if args.kinds else None
    skip = frozenset(args.skip.split(",")) if args.skip else frozenset()
    print("\n".join(show_lines(log_of(records), kinds, skip, args.start, args.end)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
