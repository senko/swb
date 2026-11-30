"""The test streams of Media Source Extensions (M15 step 1b).

`generate.py` calls `make` for the names that start with `mse/` (the committed
streams in `fixtures/media/mse/`) and `local/` (a large noise stream for the
quota probes, not committed: `out/media-local/`). The module needs the ffmpeg
CLI with libx264 and the native AAC encoder, and only the standard library.

A stream is an init segment (`ftyp` + `moov`) and media segments of about 1 s
(`moof` + `mdat` each), cut from a fragmented MP4 that ffmpeg wrote (one
`moof` per key frame; the audio-only file one per second). Content as in the
other test media: `testsrc2` (time and frame number in the picture, 25 fps)
and a stereo pair of sines (440 Hz left, 660 Hz right, AAC-LC 48 kHz). Video
is H.264 High with B-frames (`avc1.64001e`), time scale 90000; audio time
scale 48000. Names (a segment is `NAME-N.m4s`, N from 0; the init segment
`NAME-init.mp4`):

- `v`: video only, 320 x 240, 4 s. `a`: audio only, 4 s. `av`: both, 4 s.
- `vb`: video only at 480 x 360, 4 s (the second rendition: a switch needs
  its init segment).
- `start10`: both, 2 s, from 10 s (the first time stamps are 10 s).
- `v-gap-2.m4s`, `v-gap-3.m4s`: the segments 2 and 3 of `v` with `tfdt` 0.48 s
  later (a gap of 12 frames before segment 2; the init segment is `v-init`).
- `v-1-noise.m4s` (random bytes in the middle of the `mdat`),
  `v-1-truncated.m4s` (the `mdat` cut in half), `v-1-badsize.m4s` (the `moof`
  claims more bytes than the file has): corrupt versions of `v-1`.
- `hls-video-*` and `hls-audio-*`: the layout of Mux's HLS streams (separate
  video and audio renditions, `ftyp` brands `iso6 mp42 avc1 dash hlsf`,
  segments without `styp` whose `moof` starts with two `uuid` boxes) with
  their playlists (`hls-master.m3u8`, `hls-video.m3u8`, `hls-audio.m3u8`).
"""

from __future__ import annotations

import random
import struct
import subprocess
import sys
from pathlib import Path

import mp4info

W, H, FPS = 320, 240, 25
VIDEO_SCALE = 90000
FRAMES_GAP = 12
"""The gap of `v-gap-*`, in frames."""
SCALES = {1: VIDEO_SCALE, 2: 48000}
"""The time scale of track 1 and 2 in the muxed files (video, audio)."""
START = 10
"""The first time of `start10`, in seconds."""

FRAGMENTED = ["-movflags", "+frag_keyframe+empty_moov+default_base_moof"]
FRAGMENTED_AUDIO = ["-movflags", "+empty_moov+default_base_moof", "-frag_duration", "1000000"]
H264 = [
    "-c:v",
    "libx264",
    "-preset",
    "medium",
    "-crf",
    "30",
    "-pix_fmt",
    "yuv420p",
    "-profile:v",
    "high",
    "-level",
    "3.0",
    "-bf",
    "2",
    "-g",
    "1000",
    "-sc_threshold",
    "0",
    "-force_key_frames",
    "expr:gte(t,n_forced*1)",
    "-video_track_timescale",
    str(VIDEO_SCALE),
]
AAC = ["-c:a", "aac", "-b:a", "64k", "-ar", "48000"]
BITEXACT = [
    "-fflags",
    "+bitexact",
    "-flags:v",
    "+bitexact",
    "-flags:a",
    "+bitexact",
    "-map_metadata",
    "-1",
]


def video_input(dur: float, size: tuple[int, int] = (W, H)) -> list[str]:
    return ["-f", "lavfi", "-i", f"testsrc2=size={size[0]}x{size[1]}:rate={FPS}:duration={dur}"]


def audio_graph(dur: float) -> str:
    return (
        f"sine=frequency=440:sample_rate=48000:duration={dur}[l];"
        f"sine=frequency=660:sample_rate=48000:duration={dur}[r];"
        "[l][r]amerge=inputs=2[a]"
    )


def sources() -> dict[str, list[str]]:
    """The ffmpeg arguments of each source file (a fragmented MP4)."""
    return {
        "v": [*video_input(4), *H264, "-an", *FRAGMENTED],
        "a": [
            "-filter_complex",
            audio_graph(4),
            "-map",
            "[a]",
            *AAC,
            *FRAGMENTED_AUDIO,
        ],
        "av": [
            *video_input(4),
            "-filter_complex",
            audio_graph(4),
            "-map",
            "0:v",
            "-map",
            "[a]",
            *H264,
            *AAC,
            *FRAGMENTED,
        ],
        "vb": [*video_input(4, (480, 360)), *H264, "-an", *FRAGMENTED],
        "start10": [
            *video_input(2),
            "-filter_complex",
            audio_graph(2),
            "-map",
            "0:v",
            "-map",
            "[a]",
            *H264,
            *AAC,
            *FRAGMENTED,
        ],
    }


def local_sources() -> dict[str, list[str]]:
    """The sources of the large noise streams (not committed). Video: 640 x 360
    noise at a high quality, a key frame per second, about 1 MB a second.
    Audio: noise, AAC at 256 kbit/s."""
    noise = "nullsrc=size=640x360:rate=25:duration=4,geq=lum='random(1)*255':cb=128:cr=128"
    return {
        "mse-noise-v": [
            "-f",
            "lavfi",
            "-i",
            noise,
            *H264[:4],
            "-crf",
            "14",
            *H264[6:],
            "-an",
            *FRAGMENTED,
        ],
        "mse-noise-a": [
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=sample_rate=48000:amplitude=0.3:duration=4:seed=7",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "256k",
            "-ar",
            "48000",
            *FRAGMENTED_AUDIO,
        ],
    }


# --- Boxes ---------------------------------------------------------------------


def box(kind: bytes, payload: bytes) -> bytes:
    return struct.pack(">I4s", 8 + len(payload), kind) + payload


def split_fragments(data: bytes) -> tuple[bytes, list[bytes]]:
    """The init segment (`ftyp` + `moov`) and the media segments (each `moof`
    with the `mdat` that follows; `mfra` and other boxes are dropped)."""
    boxes = mp4info.parse_boxes(data)
    init = b"".join(data[b.start : b.start + b.size] for b in boxes if b.name in ("ftyp", "moov"))
    segments = []
    for index, b in enumerate(boxes):
        if b.name == "moof" and index + 1 < len(boxes) and boxes[index + 1].name == "mdat":
            end = boxes[index + 1].start + boxes[index + 1].size
            segments.append(data[b.start : end])
    return init, segments


def _find(boxes: list[mp4info.Box], *path: str) -> mp4info.Box:
    for kind in path:
        boxes = [b for b in boxes if b.name == kind]
        if not boxes:
            raise ValueError(f"no {kind} box")
        found = boxes[0]
        boxes = found.children
    return found


def shift_tfdt(segment: bytes, seconds: float) -> bytes:
    """The segment with the `tfdt` of each track later by `seconds`
    (`SCALES` gives the time scale of each track)."""
    out = bytearray(segment)
    moof = _find(mp4info.parse_boxes(segment), "moof")
    for traf in (b for b in moof.children if b.name == "traf"):
        track = struct.unpack_from(">I", segment, _find(traf.children, "tfhd").start + 12)[0]
        tfdt = _find(traf.children, "tfdt")
        at = tfdt.start + tfdt.header
        fmt = ">Q" if segment[at] == 1 else ">I"
        (value,) = struct.unpack_from(fmt, segment, at + 4)
        struct.pack_into(fmt, out, at + 4, value + round(seconds * SCALES[track]))
    return bytes(out)


def add_uuid_boxes(segment: bytes, sizes: tuple[int, ...] = (792, 76)) -> bytes:
    """The segment with `uuid` boxes of the given sizes at the start of the
    `moof` (Mux's segments have two), and the `moof` size and the data offset
    of the `trun` changed to match."""
    boxes = mp4info.parse_boxes(segment)
    moof = _find(boxes, "moof")
    trun = _find(boxes, "moof", "traf", "trun")
    extra = b"".join(box(b"uuid", bytes(16) + bytes(size - 24)) for size in sizes)
    out = bytearray(segment)
    at = trun.start + trun.header
    flags = struct.unpack_from(">I", segment, at)[0] & 0xFFFFFF
    if not flags & 1:
        raise ValueError("the trun has no data offset")
    (offset,) = struct.unpack_from(">i", segment, at + 8)
    struct.pack_into(">i", out, at + 8, offset + len(extra))
    struct.pack_into(">I", out, moof.start, moof.size + len(extra))
    inner = moof.start + moof.header
    return bytes(out[:inner]) + extra + bytes(out[inner:])


def mux_init(init: bytes) -> bytes:
    """The init segment with the `ftyp` of Mux's streams."""
    first = mp4info.parse_boxes(init)[0]
    brands = [b"iso6", b"mp42", b"avc1", b"dash", b"hlsf"]
    ftyp = box(b"ftyp", b"iso6" + struct.pack(">I", 0) + b"".join(brands))
    return ftyp + init[first.start + first.size :]


def noise_in_mdat(segment: bytes) -> bytes:
    """The segment with 1500 random bytes (fixed seed) in the middle of the `mdat`."""
    mdat = _find(mp4info.parse_boxes(segment), "mdat")
    middle = mdat.start + mdat.size // 2
    return segment[:middle] + random.Random(21).randbytes(1500) + segment[middle + 1500 :]


def truncate_mdat(segment: bytes) -> bytes:
    """The segment cut in the middle of its `mdat`."""
    mdat = _find(mp4info.parse_boxes(segment), "mdat")
    return segment[: mdat.start + mdat.size // 2]


def bad_moof_size(segment: bytes) -> bytes:
    """The segment with a `moof` that claims 16 MB."""
    return struct.pack(">I", 16 << 20) + segment[4:]


def hls_playlists() -> dict[str, str]:
    """The playlists of the HLS-style layout: a master with an audio group and
    the two rendition playlists (4 segments of 1 s; relative URIs)."""

    def rendition(prefix: str) -> str:
        lines = [
            "#EXTM3U",
            "#EXT-X-VERSION:7",
            "#EXT-X-TARGETDURATION:1",
            f'#EXT-X-MAP:URI="{prefix}-init.mp4"',
            "#EXT-X-PLAYLIST-TYPE:VOD",
        ]
        for i in range(4):
            lines += ["#EXTINF:1,", f"{prefix}-{i}.m4s"]
        lines.append("#EXT-X-ENDLIST")
        return "\n".join(lines) + "\n"

    master = "\n".join(
        [
            "#EXTM3U",
            "#EXT-X-VERSION:5",
            "#EXT-X-INDEPENDENT-SEGMENTS",
            '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio-0",NAME="Default",CHANNELS="2",'
            'AUTOSELECT=YES,DEFAULT=YES,LANGUAGE="und",URI="hls-audio.m3u8"',
            '#EXT-X-STREAM-INF:BANDWIDTH=400000,CODECS="mp4a.40.2,avc1.64001e",'
            'AUDIO="audio-0",RESOLUTION=320x240',
            "hls-video.m3u8",
            "",
        ]
    )
    return {
        "hls-master.m3u8": master,
        "hls-video.m3u8": rendition("hls-video"),
        "hls-audio.m3u8": rendition("hls-audio"),
    }


# --- The output files ----------------------------------------------------------


def outputs(split: dict[str, tuple[bytes, list[bytes]]]) -> dict[str, bytes]:
    """The committed files of `fixtures/media/mse/` (name to bytes) from the
    split sources."""
    files: dict[str, bytes] = {}
    for name in ("v", "a", "av", "vb", "start10"):
        init, segments = split[name]
        files[f"{name}-init.mp4"] = init
        for i, segment in enumerate(segments):
            files[f"{name}-{i}.m4s"] = shift_tfdt(segment, START) if name == "start10" else segment
    _, v = split["v"]
    files["v-gap-2.m4s"] = shift_tfdt(v[2], FRAMES_GAP / FPS)
    files["v-gap-3.m4s"] = shift_tfdt(v[3], FRAMES_GAP / FPS)
    files["v-1-noise.m4s"] = noise_in_mdat(v[1])
    files["v-1-truncated.m4s"] = truncate_mdat(v[1])
    files["v-1-badsize.m4s"] = bad_moof_size(v[1])
    for label, source in (("video", "v"), ("audio", "a")):
        init, segments = split[source]
        files[f"hls-{label}-init.mp4"] = mux_init(init)
        for i, segment in enumerate(segments):
            files[f"hls-{label}-{i}.m4s"] = add_uuid_boxes(segment)
    for name, text in hls_playlists().items():
        files[name] = text.encode()
    return files


def local_outputs(split: dict[str, tuple[bytes, list[bytes]]]) -> dict[str, bytes]:
    """The files of `out/media-local/` (not committed)."""
    files = {}
    for name, (init, segments) in split.items():
        files[f"{name}-init.mp4"] = init
        for i, segment in enumerate(segments):
            files[f"{name}-{i}.m4s"] = segment
    return files


def names() -> list[str]:
    """The names of the committed files, relative to `fixtures/media/`."""
    shape = []
    for name in ("v", "a", "av", "vb", "start10"):
        shape.append(f"{name}-init.mp4")
        shape += [f"{name}-{i}.m4s" for i in range(2 if name == "start10" else 4)]
    shape += ["v-gap-2.m4s", "v-gap-3.m4s", "v-1-noise.m4s", "v-1-truncated.m4s", "v-1-badsize.m4s"]
    for label in ("video", "audio"):
        shape.append(f"hls-{label}-init.mp4")
        shape += [f"hls-{label}-{i}.m4s" for i in range(4)]
    shape += list(hls_playlists())
    return [f"mse/{n}" for n in shape]


def local_names() -> list[str]:
    return [
        f"local/{n}"
        for stream in ("mse-noise-v", "mse-noise-a")
        for n in [f"{stream}-init.mp4", *[f"{stream}-{i}.m4s" for i in range(4)]]
    ]


def run_sources(
    ffmpeg: str, table: dict[str, list[str]], scratch: Path
) -> dict[str, tuple[bytes, list[bytes]]]:
    """Runs ffmpeg for each source in `scratch` and splits the result."""
    scratch.mkdir(parents=True, exist_ok=True)
    split = {}
    for name, args in table.items():
        target = scratch / f".src-{name}.mp4"
        cmd = [ffmpeg, "-hide_banner", "-loglevel", "error", "-y", *args, *BITEXACT, str(target)]
        print(" ".join(cmd), file=sys.stderr)
        subprocess.run(cmd, check=True)
        split[name] = split_fragments(target.read_bytes())
        target.unlink()
    return split


def make(ffmpeg: str, mse_dir: Path, local_dir: Path, wanted: list[str]) -> int:
    """Writes the files of `wanted` (names from `names` and `local_names`) and
    returns their total size."""
    total = 0
    scratch = mse_dir / ".scratch"
    try:
        for group, directory, table, build in (
            ("mse/", mse_dir, sources(), outputs),
            ("local/", local_dir, local_sources(), local_outputs),
        ):
            want = [n.removeprefix(group) for n in wanted if n.startswith(group)]
            if not want:
                continue
            files = build(run_sources(ffmpeg, table, scratch))
            directory.mkdir(parents=True, exist_ok=True)
            for name in want:
                (directory / name).write_bytes(files[name])
                print(f"{group}{name}  {len(files[name])} bytes")
                total += len(files[name])
    finally:
        if scratch.is_dir():
            for leftover in scratch.iterdir():
                leftover.unlink()
            scratch.rmdir()
    return total
