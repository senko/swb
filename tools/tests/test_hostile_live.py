"""The hostile live stations (M16 step 3b1): the streams that they make and how they end.
Localhost only; no swb, no network."""

import socket
import struct

import pytest

from swbtools import hostile, hostile_live, paths
from swbtools.hostile_cases import CASES


@pytest.fixture(scope="module")
def mp3() -> bytes:
    return (paths.repo_root() / "fixtures/media/live-mp3.mp3").read_bytes()


@pytest.fixture(scope="module")
def aac() -> bytes:
    return (paths.repo_root() / "fixtures/media/live-aac.aac").read_bytes()


def test_the_frames_of_the_test_streams_are_found(mp3, aac):
    mp3_frames = hostile_live.frames(mp3)
    assert len(mp3_frames) > 2000
    assert all(hostile_live.mp3_frame_length(f[:4]) == len(f) for f in mp3_frames)
    aac_frames = hostile_live.frames(aac)
    assert len(aac_frames) > 2000
    assert all(hostile_live.adts_frame_length(f[:7]) == len(f) for f in aac_frames)


def test_garbage_goes_between_frames_and_is_the_same_every_time(mp3, aac):
    for data in (mp3, aac):
        clean = b"".join(hostile_live.frames(data))
        dirty = hostile_live.with_garbage(data)
        assert dirty == hostile_live.with_garbage(data)
        assert len(dirty) > len(clean) + 100
        # The first 12 frames are intact: the garbage comes after them.
        assert dirty.startswith(b"".join(hostile_live.frames(data)[:12]))


def test_the_huge_rate_stream_is_made_of_valid_adts_frames():
    data = hostile_live.huge_rate_adts(1)
    position, count = 0, 0
    while position < len(data):
        length = hostile_live.adts_frame_length(data[position : position + 7])
        assert length is not None and 7_000 < length <= 8_191
        position += length
        count += 1
    assert position == len(data)
    # 1,024 samples at 96 kHz: 93.75 frames a second.
    assert count == int(96000 / 1024)


def _pages(data: bytes) -> list[tuple[int, bytes]]:
    pages, position = [], 0
    while position < len(data):
        assert data[position : position + 4] == b"OggS"
        segments = data[position + 26]
        size = 27 + segments + sum(data[position + 27 : position + 27 + segments])
        pages.append(
            (struct.unpack_from("<q", data, position + 6)[0], data[position : position + size])
        )
        position += size
    return pages


def test_the_ogg_checksum_is_the_one_of_the_pages_of_a_real_file():
    data = (paths.repo_root() / "fixtures/media/ogg-opus.opus").read_bytes()
    for _, page in _pages(data):
        stored = struct.unpack_from("<I", page, 22)[0]
        assert hostile_live.ogg_crc(page[:22] + bytes(4) + page[26:]) == stored


def test_a_jump_of_the_granule_positions_keeps_valid_pages():
    data = (paths.repo_root() / "fixtures/media/ogg-opus.opus").read_bytes()
    before = _pages(data)
    jumped = _pages(hostile_live.ogg_with_jump(data, after=3, delta=3_000_000_000))
    assert len(jumped) == len(before) > 3
    for index, ((old, _), (new, page)) in enumerate(zip(before, jumped, strict=True)):
        expected = old + 3_000_000_000 if index >= 3 and old >= 0 else old
        assert new == expected, index
        stored = struct.unpack_from("<I", page, 22)[0]
        assert hostile_live.ogg_crc(page[:22] + bytes(4) + page[26:]) == stored, index


def _read(port: int, path: str, wait_s: float, limit: int = 1 << 24) -> tuple[bytes, str]:
    """What a client gets from `path` in `wait_s`, and how it ended: `timeout` (open),
    `closed` (orderly) or `reset`."""
    data = b""
    with socket.create_connection(("127.0.0.1", port)) as connection:
        connection.sendall(f"GET /{path} HTTP/1.1\r\nHost: x\r\n\r\n".encode())
        connection.settimeout(wait_s)
        try:
            while chunk := connection.recv(1 << 16):
                data += chunk
                if len(data) > limit:
                    return data, "limit"
        except TimeoutError:
            return data, "timeout"
        except ConnectionResetError:
            return data, "reset"
    return data, "closed"


def test_the_stations_answer_as_a_station_does(tmp_path, monkeypatch):
    monkeypatch.setattr(hostile_live, "HOLD_S", 1.0)
    media = paths.repo_root() / "fixtures/media"
    for name, source in (
        ("a.mp3", "live-mp3.mp3"),
        ("a.aac", "live-aac.aac"),
        ("a.opus", "ogg-opus.opus"),
    ):
        (tmp_path / name).write_bytes((media / source).read_bytes())
    servers = {mode: hostile.StallServer(mode, tmp_path) for mode in hostile_live.MODES}
    try:
        # The head of a station: no length, no ranges.
        data, how = _read(servers["live-head-only"].port, "a.mp3", 0.5)
        head, _, body = data.partition(b"\r\n\r\n")
        assert head.startswith(b"HTTP/1.0 200 OK") and b"Content-Length" not in head
        assert b"Accept-Ranges" not in head
        # Only the head and a few KiB, the connection open.
        assert how == "timeout" and len(body) == 6 << 10
        # Faster than real time: the server fills the socket buffers and blocks (the client
        # reads 4 MiB in a fraction of a second, 330 s of audio at 96 kbit/s).
        data, how = _read(servers["live-fast"].port, "a.mp3", 5, limit=4 << 20)
        assert how == "limit" and len(data) > 4 << 20
        # A reset is a reset, not a close.
        data, how = _read(servers["live-reset-end"].port, "a.mp3", 5)
        assert how == "reset"
        # Many: a station sends a burst, a silent one only its head.
        # (A station sends 6,000 bytes every 0.5 s after its burst: the client gives up
        # after 0.3 s without a byte.)
        data, how = _read(servers["live-many"].port, "live-3.mp3", 0.3)
        assert how == "timeout" and len(data.partition(b"\r\n\r\n")[2]) >= 128 << 10
        data, how = _read(servers["live-many"].port, "silent-3.mp3", 0.5)
        assert how == "timeout" and data.endswith(b"\r\n\r\n")
        # Garbage, a huge rate and a jump send bytes.
        for mode, path in (
            ("live-garbage", "a.mp3"),
            ("live-garbage", "a.aac"),
            ("live-huge-rate", "a.aac"),
            ("live-pts-jump", "a.opus"),
        ):
            data, _ = _read(servers[mode].port, path, 0.5, limit=1 << 16)
            assert len(data.partition(b"\r\n\r\n")[2]) > 1000, (mode, path)
    finally:
        for server in servers.values():
            server.close()


def test_the_live_cases_are_in_the_set_with_a_memory_bound():
    live = [case for case in CASES if case.server in hostile_live.MODES]
    assert {case.server for case in live} == set(hostile_live.MODES)
    assert len(live) >= 8
    for case in live:
        assert case.media_only and case.expect_log, case.name
        # The page and the pipeline of one element take about 100 MiB: the bounds are close.
        assert case.rss_limit_mib <= 400, case.name
