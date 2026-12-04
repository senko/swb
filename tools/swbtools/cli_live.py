"""The live stream commands of `swbtools` (M16; docs/testing.md, 'Live streams'):
`live-record`, `live-describe`, `live-serve`, `live-headless`, `live-chromium`,
`live-analyze`, `live-answers`, `live-cases` and `audio-gaps`, and the options
of a live delivery plan that `media-gui` shares."""

import argparse
import asyncio
import contextlib
import json
import logging
import signal
import threading
from pathlib import Path

from swbtools import paths, swb
from swbtools.audio_gaps import GapError, audio_gaps, format_report
from swbtools.live_audio import QUIET_EVENTS, analyze, event_lines, probe_values, run_headless
from swbtools.live_cases import compare_cases
from swbtools.live_compare import (
    ANSWERS_FILE,
    build_answers,
    format_reports,
    load_answers,
    write_answers,
)
from swbtools.live_cpu import chromium_run
from swbtools.live_stream import (
    LiveServer,
    Plan,
    RecordError,
    describe,
    load_recording,
    load_stream,
    record_stream,
)
from swbtools.media_gui import find_binary as media_gui_binary

log = logging.getLogger("swbtools")

# The subparsers of `argparse.ArgumentParser.add_subparsers`.
Commands = argparse._SubParsersAction


def cmd_live_record(args: argparse.Namespace) -> int:
    out = Path(args.out)
    try:
        recording = record_stream(args.url, args.seconds, out)
    except RecordError as error:
        log.error("%s", error)
        return 1
    print(json.dumps(describe(recording), indent=2))
    return 0


def cmd_live_describe(args: argparse.Namespace) -> int:
    try:
        print(json.dumps(describe(load_recording(Path(args.recording))), indent=2))
    except RecordError as error:
        log.error("%s", error)
        return 2
    return 0


def cmd_live_chromium(args: argparse.Namespace) -> int:
    try:
        recording = load_stream(Path(args.recording), args.burst_s)
    except RecordError as error:
        log.error("%s", error)
        return 2
    result = asyncio.run(
        chromium_run(recording, plan_from_args(args), args.seconds, args.out_dir, args.idle_s)
    )
    print(json.dumps(result, indent=2))
    return 0


def cmd_live_analyze(args: argparse.Namespace) -> int:
    try:
        values = probe_values(Path(args.probe_json).read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        log.error("%s: %s", args.probe_json, error)
        return 2
    names = args.case or list(values)
    unknown = [name for name in names if name not in values]
    if unknown:
        log.error("no live marks for the case %r (known: %s)", unknown[0], ", ".join(values))
        return 2
    for name in names:
        value = values[name]
        marks = value["m"]
        seconds = (value.get("end") or 0) / 1000
        print(f"== {name}")
        print(json.dumps({**analyze(marks, seconds), "server": value.get("log")}, indent=1))
        if args.events:
            print("\n".join(event_lines(marks, () if args.all_events else QUIET_EVENTS)))
    return 0


def cmd_live_answers(args: argparse.Namespace) -> int:
    try:
        texts = [Path(f).read_text(encoding="utf-8") for f in args.runs]
        answers = build_answers(texts, args.source or "; ".join(Path(f).name for f in args.runs))
    except (OSError, ValueError, KeyError) as error:
        log.error("%s", error)
        return 2
    out = Path(args.out) if args.out else paths.repo_root() / ANSWERS_FILE
    if args.merge and out.exists():
        # The cases of these runs replace those of the file; the others stay.
        kept = load_answers(out)
        kept["cases"].update(answers["cases"])
        answers = {**kept, "runs": max(kept["runs"], answers["runs"])}
    write_answers(out, answers)
    print(f"{len(answers['cases'])} cases from {len(texts)} runs written to {out}")
    return 0


def cmd_live_cases(args: argparse.Namespace) -> int:
    binary = swb.find_swb(args.swb)
    if binary is None:
        log.error("no swb binary: build one (release, with --features media) or give --swb")
        return 2
    try:
        reports = compare_cases(
            binary, args.case or [], args.answers, args.jobs, Path(args.out) if args.out else None
        )
    except (OSError, ValueError) as error:
        log.error("%s", error)
        return 2
    print(format_reports(reports, args.verbose))
    return 1 if any(r.failed for r in reports) else 0


def cmd_audio_gaps(args: argparse.Namespace) -> int:
    try:
        report = audio_gaps(Path(args.record), Path(args.reference), args.repeat)
    except GapError as error:
        log.error("%s", error)
        return 2
    print(json.dumps(report.as_dict(), indent=2) if args.json else format_report(report))
    return 0 if report.clean else 1


def parse_pause(text: str) -> tuple[float, float]:
    """`AT:SECONDS` of `--pause`."""
    at, _, length = text.partition(":")
    try:
        return float(at), float(length)
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r}: expected AT:SECONDS") from None


def add_plan_arguments(p: argparse.ArgumentParser) -> None:
    """The options of a live delivery plan (`live_stream.Plan`)."""
    p.add_argument(
        "--no-burst",
        action="store_true",
        help="the bit rate from the start, not the recorded burst",
    )
    p.add_argument(
        "--initial-s",
        type=float,
        default=0.0,
        help="with --no-burst: seconds of audio sent at time 0 (default 0: one chunk)",
    )
    p.add_argument(
        "--rate",
        type=float,
        default=1.0,
        help="link speed factor: below 1 every time stretches (default 1)",
    )
    p.add_argument(
        "--pause",
        type=parse_pause,
        action="append",
        default=[],
        metavar="AT:SECONDS",
        help="from time AT (seconds after the head) nothing is sent for SECONDS (repeatable)",
    )
    p.add_argument(
        "--catch-up",
        action="store_true",
        help="a pause sends the delayed data at its end at once and later data keeps its time "
        "(a stalled network); else the later times move by the pause (a stalled source)",
    )
    p.add_argument(
        "--loop", action="store_true", help="send the body again after its end (MP3: whole frames)"
    )
    p.add_argument(
        "--close-at",
        type=float,
        help="stop sending at this time and close the connection (the end of a stream)",
    )
    p.add_argument(
        "--reset", action="store_true", help="with --close-at: close with a TCP reset (a lost link)"
    )
    p.add_argument(
        "--silent", action="store_true", help="send the head and no body byte (a dead server)"
    )
    p.add_argument(
        "--burst-s",
        type=float,
        default=20.0,
        help="when the stream is a plain audio file, not a recording: the seconds of audio "
        "in the burst (default 20); the bit rate comes from the file",
    )


def plan_from_args(args: argparse.Namespace) -> Plan:
    """The `Plan` of the options that `add_plan_arguments` added."""
    return Plan(
        burst=not args.no_burst,
        initial_s=args.initial_s,
        rate=args.rate,
        pauses=tuple(args.pause),
        catch_up=args.catch_up,
        loop=args.loop,
        close_at=args.close_at,
        reset=args.reset,
        silent=args.silent,
    )


def cmd_live_headless(args: argparse.Namespace) -> int:
    binary = media_gui_binary(args.swb)
    if binary is None:
        log.error("swb binary not found; build it (`just build-media`) or pass --swb PATH")
        return 1
    try:
        recording = load_stream(Path(args.recording), args.burst_s)
    except RecordError as error:
        log.error("%s", error)
        return 2
    result = run_headless(
        binary, recording, plan_from_args(args), args.seconds, args.out_dir, args.name, args.url
    )
    print(json.dumps(result, indent=2))
    return 0


def cmd_live_serve(args: argparse.Namespace) -> int:
    try:
        recording = load_stream(Path(args.recording), args.burst_s)
    except RecordError as error:
        log.error("%s", error)
        return 2
    plan = plan_from_args(args)
    server = LiveServer(recording, plan, port=args.port)
    done = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: done.set())
    with server:
        print(server.url, flush=True)
        with contextlib.suppress(KeyboardInterrupt):
            done.wait(args.seconds or None)
    return 0


def _add_live_record(commands: Commands) -> None:
    p = commands.add_parser(
        "live-record",
        help="record a live HTTP stream: the head, the body and the arrival time of each read",
        description=(
            "Records SECONDS of a live HTTP(S) stream (an Icecast or Shoutcast station) into "
            "the directory OUT: head.json (the status line and headers), body.bin and "
            "timeline.json (the seconds since the head and the bytes received, per read), and "
            "prints the facts (ffprobe, the burst). Never commit the recording "
            "(docs/testing.md, 'Live streams')."
        ),
    )
    p.add_argument("url", metavar="URL")
    p.add_argument("--seconds", type=float, default=600.0, help="how long (default 600)")
    p.add_argument(
        "--out",
        default=str(paths.js_fixtures_dir() / "onefm-live"),
        help="the recording directory (default fixtures/js/onefm-live)",
    )
    p.set_defaults(func=cmd_live_record)


def _add_live_describe(commands: Commands) -> None:
    p = commands.add_parser(
        "live-describe",
        help="print the facts of a recording of live-record (ffprobe, the burst)",
    )
    p.add_argument("recording", metavar="DIR")
    p.set_defaults(func=cmd_live_describe)


def _add_live_serve(commands: Commands) -> None:
    p = commands.add_parser(
        "live-serve",
        help="serve a recording as a live HTTP stream on 127.0.0.1",
        description=(
            "Serves the recording DIR as the server did: the recorded head (HTTP/1.0 200, no "
            "Content-Length, the same answer to a Range request), the burst and the recorded "
            "arrival times, then the end by close. Options change the delivery: no burst, a "
            "slower link, network pauses, a loop. Prints the URL; runs until SIGTERM or "
            "--seconds."
        ),
    )
    p.add_argument("recording", metavar="DIR")
    p.add_argument("--port", type=int, default=0, help="the port (default: a free one)")
    p.add_argument("--seconds", type=float, default=0.0, help="stop after this long (0: never)")
    add_plan_arguments(p)
    p.set_defaults(func=cmd_live_serve)


def _add_live_headless(commands: Commands) -> None:
    p = commands.add_parser(
        "live-headless",
        help="play a recording as a live stream in swb headless (real time) and measure it",
        description=(
            "Starts the live server for the recording DIR (the plan options as for live-serve) "
            "and runs the release media binary `--headless --js` in real time on a page that "
            "does what the 1.fm page does (`new Audio(url)`, `volume`, `play()`), for SECONDS. "
            "Prints the media events with times, the media time against the wall clock, the "
            "stalls and the buffered end. The output is silent (headless never opens PipeWire)."
        ),
    )
    p.add_argument("recording", metavar="DIR")
    p.add_argument("--seconds", type=float, default=120.0, help="how long (default 120)")
    p.add_argument("--swb", type=Path, help="path of the swb binary (a release build with media)")
    p.add_argument(
        "--out-dir",
        type=Path,
        default=paths.repo_root() / "out" / "live",
        help="where the page, the log and the marks go (default out/live)",
    )
    p.add_argument("--name", default="live", help="the name of the run's files")
    p.add_argument("--url", help="play this URL (the real stream: network) instead of the server")
    add_plan_arguments(p)
    p.set_defaults(func=cmd_live_headless)


def _add_live_chromium(commands: Commands) -> None:
    p = commands.add_parser(
        "live-chromium",
        help="play a recording or an audio file as a live stream in Chromium and measure it",
        description=(
            "Starts the live server for RECORDING (a recording directory or a plain audio file; "
            "the plan options as for live-serve) and plays it in Chromium (muted) on a page "
            "that does what the 1.fm page does, for SECONDS after a click. Prints the time to "
            "the first `playing`, the events, the media time against the wall clock, and the "
            "CPU and the resident memory of Chromium's process tree: of the idle page before "
            "the click and every few seconds during the run (docs/testing.md, 'Live streams')."
        ),
    )
    p.add_argument("recording", metavar="RECORDING")
    p.add_argument("--seconds", type=float, default=300.0, help="how long (default 300)")
    p.add_argument("--idle-s", type=float, default=20.0, help="the idle page's seconds (20)")
    p.add_argument(
        "--out-dir",
        type=Path,
        default=paths.repo_root() / "out" / "live",
        help="where the page and the marks go (default out/live)",
    )
    add_plan_arguments(p)
    p.set_defaults(func=cmd_live_chromium)


def _add_live_analyze(commands: Commands) -> None:
    p = commands.add_parser(
        "live-analyze",
        help="analyze the output of `probe --json tools/probes/live-audio.json`",
        description=(
            "Prints, for each live case of the probe output, the analysis of its marks "
            "(the first time of each event, the media time against the wall clock, the "
            "stalls, readyState, networkState, buffered, duration, seekable: the same "
            "numbers as live-headless) and the server's view (bytes sent, late sends, how "
            "the connection ended); with --events the events with their states."
        ),
    )
    p.add_argument("probe_json", metavar="PROBE_JSON")
    p.add_argument("--case", action="append", help="only this case (repeatable)")
    p.add_argument("--events", action="store_true", help="list the events with their states")
    p.add_argument("--all-events", action="store_true", help="with --events: `progress` too")
    p.set_defaults(func=cmd_live_analyze)


def _add_live_answers(commands: Commands) -> None:
    p = commands.add_parser(
        "live-answers",
        help="make the committed answers of Chromium to the live probe cases from probe runs",
        description=(
            "Reads the outputs of `swbtools probe tools/probes/live-audio.json --json` (several "
            "runs of the same cases) and writes tools/probes/live-audio-chromium.json: for each "
            "case the events in order (the median time of the runs, the least and the greatest), "
            "the states at each event, the end state, the buffered range ahead of the position, "
            "the server's view and the values that the case measures itself."
        ),
    )
    p.add_argument("runs", nargs="+", metavar="PROBE_JSON")
    p.add_argument("--out", help=f"the answers file (default {ANSWERS_FILE})")
    p.add_argument("--source", help="the text of the file's `source` field")
    p.add_argument(
        "--merge",
        action="store_true",
        help="add the cases of these runs to the answers file (replacing those of the same "
        "name) instead of writing the file anew: for cases that were run later",
    )
    p.set_defaults(func=cmd_live_answers)


def _add_live_cases(commands: Commands) -> None:
    p = commands.add_parser(
        "live-cases",
        help="run the live probe cases on swb (real time) and compare with Chromium's answers",
        description=(
            "Runs the cases of tools/probes/live-audio.json and live-forms.json on the swb "
            "binary (headless, JavaScript, real time: the cases wait with timers against the "
            "live server's clock; Chromium is not started) and compares each with the committed "
            f"answers ({ANSWERS_FILE}, live-forms-chromium.json): the events and their order, "
            "the times (50 ms), readyState, "
            "networkState, duration, seekable and buffered at each event (0.05 s), the end "
            "state, the server's view and the case's own values. A difference that "
            "live_compare.DEPARTURES lists does not fail the run. Exit 1 on an unlisted "
            "difference. The whole file takes about 17 minutes in one job."
        ),
    )
    p.add_argument("--case", action="append", default=[], help="only this case (repeatable)")
    p.add_argument("--swb", type=Path, help="path of the swb binary (default: $SWB, target/)")
    p.add_argument("--answers", type=Path, help=f"the answers file (default {ANSWERS_FILE})")
    p.add_argument("--jobs", type=int, default=1, help="cases to run at a time (default 1)")
    p.add_argument("--out", help="the directory of swb's raw values (default out/live-cases)")
    p.add_argument("--verbose", action="store_true", help="also list the checks that agree")
    p.set_defaults(func=cmd_live_cases)


def _add_audio_gaps(commands: Commands) -> None:
    p = commands.add_parser(
        "audio-gaps",
        help="find underruns and jumps in the record of the private daemon's null sink",
        description=(
            "Compares RECORD (the WAV of `pw-private record`) with REFERENCE (the stream's "
            "bytes or a WAV: decoded by ffmpeg to 48 kHz stereo) and reports the silent runs "
            "that the stream does not have (underruns) and the changes of the alignment "
            "(jumps: later = silence or a repeat, earlier = skipped samples). Exit 1 when "
            "the record is not clean (docs/testing.md, 'Live streams')."
        ),
    )
    p.add_argument("record", metavar="RECORD")
    p.add_argument("reference", metavar="REFERENCE")
    p.add_argument("--repeat", type=int, default=1, help="the reference repeated (a looped stream)")
    p.add_argument("--json", action="store_true", help="print the report as JSON")
    p.set_defaults(func=cmd_audio_gaps)


def add_live_commands(commands: Commands) -> None:
    """Adds the live stream commands to the subparsers `commands`, in the
    order of `swbtools --help`."""
    _add_live_record(commands)
    _add_live_describe(commands)
    _add_live_serve(commands)
    _add_live_headless(commands)
    _add_live_chromium(commands)
    _add_live_analyze(commands)
    _add_live_answers(commands)
    _add_live_cases(commands)
    _add_audio_gaps(commands)
