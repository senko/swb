#!/usr/bin/env python3
"""Lists the ISO BMFF boxes of a file and the time stamps of its packets.

Used for the test streams of Media Source Extensions (`fixtures/media/mse/`,
docs/testing.md, "Media Source Extensions test streams"): which boxes a
segment has (`styp`, `sidx`, `moof`, `mdat`, ...), the time scales, the
`tfdt` of each fragment, the sample durations and flags of each `trun`.

    python3 tools/media/mp4info.py [--packets | --summary] [--init INIT] FILE...

Without options each file gets a tree of its boxes with the fields that matter
for Media Source Extensions. `--summary` prints one line per file: its size,
its top-level boxes and the time range of each stream. `--packets` also runs `ffprobe -show_packets`
(in seconds, rounded to the microsecond), after the concatenation of `INIT`
and the file when `--init` is given (a media segment alone has no stream
information). Only the standard library is used.
"""

from __future__ import annotations

import argparse
import json
import shutil
import struct
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

CONTAINERS = {b"moov", b"trak", b"mdia", b"minf", b"stbl", b"mvex", b"moof", b"traf", b"edts"}
"""The boxes whose payload is a list of boxes (the ones that this tool opens)."""


@dataclass
class Box:
    """One box: its four-character type, the offset of its first byte, its
    size (header included) and its children (for `CONTAINERS`)."""

    kind: bytes
    start: int
    size: int
    header: int
    children: list[Box] = field(default_factory=list)

    @property
    def name(self) -> str:
        return self.kind.decode("latin-1")

    def payload(self, data: bytes) -> bytes:
        return data[self.start + self.header : self.start + self.size]


def parse_boxes(data: bytes, start: int = 0, end: int | None = None) -> list[Box]:
    """The boxes between `start` and `end`. A box that does not fit in the
    range ends the list (its size is cut to the range, as a truncated file)."""
    end = len(data) if end is None else end
    boxes = []
    at = start
    while at + 8 <= end:
        size, kind = struct.unpack_from(">I4s", data, at)
        header = 8
        if size == 1 and at + 16 <= end:
            (size,) = struct.unpack_from(">Q", data, at + 8)
            header = 16
        elif size == 0:
            size = end - at
        if size < header:
            break
        size = min(size, end - at)
        box = Box(kind, at, size, header)
        if kind in CONTAINERS:
            box.children = parse_boxes(data, at + header, at + size)
        boxes.append(box)
        at += size
    return boxes


def _full(payload: bytes) -> tuple[int, int, bytes]:
    """The version and flags of a full box, and the rest."""
    word = struct.unpack_from(">I", payload)[0]
    return word >> 24, word & 0xFFFFFF, payload[4:]


def describe(box: Box, data: bytes) -> str:
    """The fields of a box that Media Source Extensions cares about."""
    p = box.payload(data)
    try:
        return _describe(box.kind, p)
    except struct.error:
        return "(truncated)"


def _describe(kind: bytes, p: bytes) -> str:
    if kind in (b"ftyp", b"styp"):
        major, minor = struct.unpack_from(">4sI", p)
        compat = [p[i : i + 4].decode("latin-1") for i in range(8, len(p) - 3, 4)]
        return f"major={major.decode('latin-1')} minor={minor} compatible={'+'.join(compat)}"
    if kind == b"mvhd":
        version, _, rest = _full(p)
        if version == 1:
            _, _, scale, duration = struct.unpack_from(">QQIQ", rest)
        else:
            _, _, scale, duration = struct.unpack_from(">IIII", rest)
        return f"timescale={scale} duration={duration}"
    if kind == b"mdhd":
        version, _, rest = _full(p)
        if version == 1:
            _, _, scale, duration = struct.unpack_from(">QQIQ", rest)
        else:
            _, _, scale, duration = struct.unpack_from(">IIII", rest)
        return f"timescale={scale} duration={duration}"
    if kind == b"tkhd":
        version, _, rest = _full(p)
        skip = 32 if version == 1 else 20
        (track,) = struct.unpack_from(">I", rest, 16 if version == 1 else 8)
        width, height = struct.unpack_from(">II", rest, skip + 52)
        return f"track={track} size={width >> 16}x{height >> 16}"
    if kind == b"hdlr":
        _, _, rest = _full(p)
        return f"type={rest[4:8].decode('latin-1')}"
    if kind == b"trex":
        _, _, rest = _full(p)
        track, _, duration, size, flags = struct.unpack_from(">IIIII", rest)
        return f"track={track} default_duration={duration} default_size={size} flags={flags:#x}"
    if kind == b"mfhd":
        _, _, rest = _full(p)
        return f"sequence={struct.unpack_from('>I', rest)[0]}"
    if kind == b"tfhd":
        _, flags, rest = _full(p)
        (track,) = struct.unpack_from(">I", rest)
        parts = [f"track={track}", f"flags={flags:#x}"]
        at = 4
        for bit, label, width in (
            (0x1, "base_offset", 8),
            (0x2, "sample_description", 4),
            (0x8, "default_duration", 4),
            (0x10, "default_size", 4),
            (0x20, "default_flags", 4),
        ):
            if flags & bit:
                value = int.from_bytes(rest[at : at + width], "big")
                parts.append(
                    f"{label}={value:#x}" if label == "default_flags" else f"{label}={value}"
                )
                at += width
        if flags & 0x20000:
            parts.append("default_base_is_moof")
        return " ".join(parts)
    if kind == b"tfdt":
        version, _, rest = _full(p)
        value = struct.unpack_from(">Q" if version == 1 else ">I", rest)[0]
        return f"base_media_decode_time={value}"
    if kind == b"trun":
        return _describe_trun(p)
    if kind == b"sidx":
        version, _, rest = _full(p)
        track, scale = struct.unpack_from(">II", rest)
        if version == 1:
            earliest, offset = struct.unpack_from(">QQ", rest, 8)
            at = 24
        else:
            earliest, offset = struct.unpack_from(">II", rest, 8)
            at = 16
        _, count = struct.unpack_from(">HH", rest, at)
        return (
            f"track={track} timescale={scale} earliest={earliest}"
            f" first_offset={offset} refs={count}"
        )
    if kind == b"emsg":
        return f"{len(p)} bytes"
    if kind == b"mdat":
        return f"{len(p)} bytes"
    return ""


def _describe_trun(p: bytes) -> str:
    _, flags, rest = _full(p)
    (count,) = struct.unpack_from(">I", rest)
    at = 4
    parts = [f"samples={count}"]
    if flags & 0x1:
        parts.append(f"data_offset={struct.unpack_from('>i', rest, at)[0]}")
        at += 4
    first_flags = None
    if flags & 0x4:
        first_flags = struct.unpack_from(">I", rest, at)[0]
        parts.append(f"first_sample_flags={first_flags:#x}")
        at += 4
    fields = [bit for bit in (0x100, 0x200, 0x400, 0x800) if flags & bit]
    durations, sizes, offsets = [], [], []
    for _ in range(count):
        for bit in fields:
            value = struct.unpack_from(">i" if bit == 0x800 else ">I", rest, at)[0]
            at += 4
            {0x100: durations, 0x200: sizes, 0x400: [], 0x800: offsets}[bit].append(value)
    if durations:
        parts.append(f"duration_sum={sum(durations)} durations={_runs(durations)}")
    if sizes:
        parts.append(f"size_sum={sum(sizes)}")
    if offsets:
        parts.append(f"cts_offsets={_runs(offsets, 6)}")
    return " ".join(parts)


def _runs(values: list[int], limit: int = 4) -> str:
    """`value*count` runs of a list, at most `limit` of them."""
    runs: list[list[int]] = []
    for value in values:
        if runs and runs[-1][0] == value:
            runs[-1][1] += 1
        else:
            runs.append([value, 1])
    shown = [f"{v}*{n}" if n > 1 else str(v) for v, n in runs[:limit]]
    return ",".join(shown) + (",..." if len(runs) > limit else "")


def tree(data: bytes, boxes: list[Box] | None = None, depth: int = 0) -> list[str]:
    """Lines of the box tree: indent, type, size and fields."""
    lines = []
    for box in parse_boxes(data) if boxes is None else boxes:
        text = describe(box, data)
        lines.append(f"{'  ' * depth}{box.name} {box.size}" + (f" {text}" if text else ""))
        lines.extend(tree(data, box.children, depth + 1))
    return lines


def top_level(data: bytes) -> list[str]:
    """The types of the top-level boxes, in order (`['ftyp', 'moov']`)."""
    return [box.name for box in parse_boxes(data)]


def packets(path: Path, init: Path | None = None) -> list[dict[str, str]]:
    """The packets of `path` (after `init`, when given) from `ffprobe
    -show_packets`, as dicts of the CSV fields, times in seconds."""
    ffprobe = shutil.which("ffprobe") or "ffprobe"
    with tempfile.TemporaryDirectory(prefix="mp4info-") as scratch:
        target = path
        if init is not None:
            target = Path(scratch) / "joined.mp4"
            target.write_bytes(init.read_bytes() + path.read_bytes())
        command = [
            ffprobe,
            "-v",
            "error",
            "-show_entries",
            "packet=stream_index,pts_time,dts_time,duration_time,size,flags",
            "-of",
            "json",
            str(target),
        ]
        out = subprocess.run(command, check=True, capture_output=True, text=True).stdout
    return json.loads(out).get("packets", [])


def format_packet(packet: dict[str, str]) -> str:
    """One line for a packet of `packets` (a missing field is `N/A`)."""
    fields = ("stream_index", "pts_time", "dts_time", "duration_time", "size", "flags")
    return "packet " + " ".join(f"{f}={packet.get(f, 'N/A')}" for f in fields)


def stream_ranges(items: list[dict[str, str]]) -> dict[str, tuple[float, float, int]]:
    """Per stream index: the first presentation time, the end of the last
    packet (time + duration) and the packet count, from `packets` items."""
    ranges: dict[str, tuple[float, float, int]] = {}
    for item in items:
        if "pts_time" not in item:
            continue
        start = float(item["pts_time"])
        end = start + float(item.get("duration_time", 0))
        lo, hi, count = ranges.get(item["stream_index"], (start, end, 0))
        ranges[item["stream_index"]] = (min(lo, start), max(hi, end), count + 1)
    return ranges


def summary(path: Path, init: Path | None) -> str:
    """One line: the name, the size, the top-level boxes and per stream the
    presentation time range and packet count (docs/testing.md, the table of
    the test streams)."""
    data = path.read_bytes()
    parts = [f"{path.name} {len(data)} {'+'.join(top_level(data))}"]
    for stream, (lo, hi, count) in sorted(stream_ranges(packets(path, init)).items()):
        parts.append(f"s{stream} {lo:.3f}-{hi:.3f} ({count})")
    return "  ".join(parts)


def main() -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("files", nargs="+", type=Path)
    ap.add_argument("--packets", action="store_true", help="also list the packets (ffprobe)")
    ap.add_argument("--summary", action="store_true", help="one line per file instead of the tree")
    ap.add_argument("--init", type=Path, help="the init segment to put before each file")
    ns = ap.parse_args()
    for path in ns.files:
        if ns.summary:
            print(summary(path, ns.init))
            continue
        print(f"== {path}")
        print("\n".join(tree(path.read_bytes())))
        if ns.packets:
            for packet in packets(path, ns.init):
                print(format_packet(packet))
    return 0


if __name__ == "__main__":
    sys.exit(main())
