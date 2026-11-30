"""Tests of the Media Source Extensions test streams (tools/media/mp4info.py,
tools/media/mse_streams.py and the committed files in fixtures/media/mse/)."""

import shutil
import struct
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
MEDIA = ROOT / "tools" / "media"
STREAMS = ROOT / "fixtures" / "media" / "mse"
sys.path.insert(0, str(MEDIA))

import mp4info  # noqa: E402
import mse_streams  # noqa: E402


def box(kind: bytes, payload: bytes = b"") -> bytes:
    return struct.pack(">I4s", 8 + len(payload), kind) + payload


def full(kind: bytes, version: int, flags: int, payload: bytes) -> bytes:
    return box(kind, struct.pack(">I", version << 24 | flags) + payload)


def moof_with_tfdt(track: int, base: int, version: int = 1) -> bytes:
    tfhd = full(b"tfhd", 0, 0x20000, struct.pack(">I", track))
    fmt = ">Q" if version == 1 else ">I"
    tfdt = full(b"tfdt", version, 0, struct.pack(fmt, base))
    # One sample, with a data offset: flags 0x1 (data offset) and 0x100 (duration).
    trun = full(b"trun", 0, 0x101, struct.pack(">IiI", 1, 0, 3600))
    traf = box(b"traf", tfhd + tfdt + trun)
    return box(b"moof", full(b"mfhd", 0, 0, struct.pack(">I", 1)) + traf)


def test_parse_boxes_nested_and_truncated():
    data = box(b"ftyp", b"iso5" + bytes(4)) + moof_with_tfdt(1, 0) + box(b"mdat", b"x" * 10)
    boxes = mp4info.parse_boxes(data)
    assert [b.name for b in boxes] == ["ftyp", "moof", "mdat"]
    assert [c.name for c in boxes[1].children] == ["mfhd", "traf"]
    assert [c.name for c in boxes[1].children[1].children] == ["tfhd", "tfdt", "trun"]
    cut = mp4info.parse_boxes(data[:-4])
    assert cut[-1].name == "mdat"
    assert cut[-1].start + cut[-1].size == len(data) - 4
    assert mp4info.parse_boxes(b"\x00\x00\x00") == []


def test_parse_boxes_ignores_a_size_below_the_header():
    assert mp4info.parse_boxes(struct.pack(">I4s", 3, b"free") + bytes(8)) == []


def test_describe_tfdt_and_trun():
    lines = mp4info.tree(moof_with_tfdt(2, 123456))
    text = "\n".join(lines)
    assert "tfhd" in text and "track=2" in text
    assert "base_media_decode_time=123456" in text
    assert "samples=1" in text and "duration_sum=3600" in text


def test_shift_tfdt_moves_every_track():
    segment = moof_with_tfdt(1, 90000) + box(b"mdat", b"x")
    shifted = mse_streams.shift_tfdt(segment, 0.5)
    assert "base_media_decode_time=135000" in "\n".join(mp4info.tree(shifted))
    v0 = moof_with_tfdt(1, 5, version=0) + box(b"mdat")
    assert "base_media_decode_time=45005" in "\n".join(
        mp4info.tree(mse_streams.shift_tfdt(v0, 0.5))
    )


def test_add_uuid_boxes_keeps_the_data_offset_consistent():
    moof = moof_with_tfdt(1, 0)
    # The data offset of the trun is the size of the moof plus the mdat header.
    fixed = bytearray(moof)
    trun = mse_streams._find(mp4info.parse_boxes(bytes(fixed)), "moof", "traf", "trun")
    struct.pack_into(">i", fixed, trun.start + trun.header + 8, len(moof) + 8)
    segment = bytes(fixed) + box(b"mdat", b"payload")
    out = mse_streams.add_uuid_boxes(segment)
    boxes = mp4info.parse_boxes(out)
    assert [b.name for b in boxes] == ["moof", "mdat"]
    assert [c.name for c in boxes[0].children][:3] == ["uuid", "uuid", "mfhd"]
    new_trun = mse_streams._find(boxes, "moof", "traf", "trun")
    (offset,) = struct.unpack_from(">i", out, new_trun.start + new_trun.header + 8)
    assert offset == boxes[0].size + 8


def test_split_fragments_separates_init_and_segments():
    data = (
        box(b"ftyp", b"iso5" + bytes(4))
        + box(b"moov", box(b"mvhd", bytes(100)))
        + moof_with_tfdt(1, 0)
        + box(b"mdat", b"a")
        + moof_with_tfdt(1, 90000)
        + box(b"mdat", b"b")
        + box(b"mfra", bytes(8))
    )
    init, segments = mse_streams.split_fragments(data)
    assert mp4info.top_level(init) == ["ftyp", "moov"]
    assert len(segments) == 2
    assert all(mp4info.top_level(s) == ["moof", "mdat"] for s in segments)


def test_corrupt_variants_have_the_defects_that_they_name():
    segment = moof_with_tfdt(1, 0) + box(b"mdat", bytes(range(200)) * 20)
    noisy = mse_streams.noise_in_mdat(segment)
    assert len(noisy) == len(segment) and noisy != segment
    assert noisy[:200] == segment[:200]
    cut = mse_streams.truncate_mdat(segment)
    assert len(cut) < len(segment)
    assert mp4info.parse_boxes(cut)[-1].size < mp4info.parse_boxes(segment)[-1].size
    assert struct.unpack_from(">I", mse_streams.bad_moof_size(segment))[0] == 16 << 20


def test_names_match_the_committed_files():
    committed = {f"mse/{p.name}" for p in STREAMS.iterdir()}
    assert committed == set(mse_streams.names())


def segments(stream: str) -> list[Path]:
    return sorted(STREAMS.glob(f"{stream}-[0-9].m4s"))


@pytest.mark.parametrize("stream", ["v", "a", "av", "vb", "start10", "hls-video", "hls-audio"])
def test_committed_streams_are_init_plus_media_segments(stream):
    init = (STREAMS / f"{stream}-init.mp4").read_bytes()
    assert mp4info.top_level(init) == ["ftyp", "moov"]
    files = segments(stream)
    assert len(files) == (2 if stream == "start10" else 4)
    for path in files:
        data = path.read_bytes()
        # No styp, as in Mux's segments: a moof and the mdat that it describes.
        assert mp4info.top_level(data) == ["moof", "mdat"]
        boxes = mp4info.parse_boxes(data)
        trun = mse_streams._find(boxes, "moof", "traf", "trun")
        (offset,) = struct.unpack_from(">i", data, trun.start + trun.header + 8)
        assert offset == boxes[0].size + 8, "default-base-is-moof data offset"


def test_hls_layout_has_uuid_boxes_and_mux_brands():
    init = (STREAMS / "hls-video-init.mp4").read_bytes()
    assert "compatible=iso6+mp42+avc1+dash+hlsf" in mp4info.tree(init)[0]
    moof = mp4info.parse_boxes((STREAMS / "hls-video-0.m4s").read_bytes())[0]
    assert [c.name for c in moof.children][:3] == ["uuid", "uuid", "mfhd"]
    master = (STREAMS / "hls-master.m3u8").read_text()
    assert 'CODECS="mp4a.40.2,avc1.64001e"' in master and "hls-video.m3u8" in master


def test_gap_and_start_streams_have_the_times_they_name():
    base = mp4info.parse_boxes((STREAMS / "v-2.m4s").read_bytes())
    gap = (STREAMS / "v-gap-2.m4s").read_bytes()

    def tfdt(data: bytes) -> int:
        text = "\n".join(mp4info.tree(data))
        return int(text.split("base_media_decode_time=")[1].split()[0])

    assert base  # parsed
    assert tfdt(gap) - tfdt((STREAMS / "v-2.m4s").read_bytes()) == 12 * 90000 // 25
    assert tfdt((STREAMS / "start10-0.m4s").read_bytes()) == 10 * 90000


def test_the_committed_streams_stay_small():
    total = sum(p.stat().st_size for p in STREAMS.iterdir())
    assert total < 1_500_000


@pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="ffmpeg is not installed")
def test_generator_makes_the_same_structure(tmp_path):
    """One stream through the real ffmpeg: the same boxes as the committed file
    (the bytes can differ with the x264 version and thread count)."""
    sys.path.insert(0, str(MEDIA))
    import generate

    out = tmp_path / "out"
    total = mse_streams.make(
        shutil.which("ffmpeg") or "ffmpeg",
        out / "mse",
        tmp_path / "local",
        ["mse/a-init.mp4", "mse/a-0.m4s"],
    )
    assert total > 0 and generate  # the module imports
    made = (out / "mse" / "a-0.m4s").read_bytes()
    assert mp4info.top_level(made) == ["moof", "mdat"]
    assert mp4info.top_level((out / "mse" / "a-init.mp4").read_bytes()) == ["ftyp", "moov"]
    assert not list((out / "mse").glob(".scratch*")), "the scratch directory is removed"
