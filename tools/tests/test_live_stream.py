"""Tests of the live stream recorder and server (localhost only, no network)."""

import itertools
import socket
import threading
import time
from pathlib import Path

import pytest

from swbtools.live_stream import (
    LiveServer,
    Plan,
    RecordError,
    Recording,
    apply_pauses,
    body_slice,
    burst,
    describe,
    lead_seconds,
    load_recording,
    mp3_frame_length,
    mp3_trim,
    record_stream,
    save_recording,
    schedule,
    steady_rate,
)

KB = 1024


def make_recording(tmp_path: Path, size: int = 100 * KB, burst_kb: int = 40) -> Recording:
    """A recording of `size` bytes: `burst_kb` KiB in 4 reads within 0.4 s, then 10 KiB
    every 0.5 s (20 KiB a second)."""
    body = bytes(i % 251 for i in range(size))
    (tmp_path / "body.bin").write_bytes(body)
    timeline: list[tuple[float, int]] = []
    total = 0
    for i in range(4):
        total += burst_kb * KB // 4
        timeline.append((round(0.1 * i, 3), total))
    t = 0.5
    while total < size:
        total = min(size, total + 10 * KB)
        timeline.append((round(t + 0.4, 3), total))
        t += 0.5
    recording = Recording(
        tmp_path,
        "http://example.test/s",
        "GET /s HTTP/1.1\r\n\r\n",
        "HTTP/1.0 200 OK",
        [("Content-Type", "audio/mpeg"), ("icy-name", "Test")],
        timeline,
    )
    save_recording(recording)
    return recording


def test_steady_rate_is_the_second_half(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    assert steady_rate(rec.timeline) == pytest.approx(20 * KB, rel=0.1)
    assert steady_rate([]) == 0.0
    assert steady_rate([(0.0, 5)]) == 0.0


def test_the_recording_round_trips(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    again = load_recording(tmp_path)
    assert again.timeline == rec.timeline
    assert again.headers == rec.headers
    assert again.status_line == "HTTP/1.0 200 OK"
    assert again.head_bytes() == (
        b"HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\nicy-name: Test\r\n\r\n"
    )
    assert again.size == 100 * KB
    with pytest.raises(RecordError):
        load_recording(tmp_path / "missing")


def test_the_recorded_schedule_is_the_timeline(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    plan = list(schedule(rec))
    assert [(round(due, 3), end) for due, _, end in plan] == [(t, b) for t, b in rec.timeline]
    assert [start for _, start, _ in plan] == [0, *(end for _, _, end in plan[:-1])]


def test_no_burst_sends_the_bit_rate_from_the_start(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    plan = list(schedule(rec, Plan(burst=False, chunk=10 * KB, steady=20 * KB)))
    assert plan[0] == (0.0, 0, 10 * KB)
    assert [round(due, 2) for due, _, _ in plan[:4]] == [0.0, 0.5, 1.0, 1.5]
    assert plan[-1][2] == rec.size
    # The data is never early: by time t at most rate * t + the first chunk.
    for due, _, end in plan:
        assert end <= 20 * KB * due + 10 * KB + 1


def test_no_burst_with_an_initial_lead(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    plan = list(schedule(rec, Plan(burst=False, initial_s=2.0, chunk=10 * KB, steady=20 * KB)))
    assert plan[0] == (0.0, 0, 40 * KB)  # 2 s at 20 KiB/s
    assert plan[1][0] == pytest.approx(0.5)


def test_a_slow_link_stretches_the_times(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    base = list(schedule(rec))
    slow = list(schedule(rec, Plan(rate=0.5)))
    assert [round(d, 3) for d, _, _ in slow] == [round(d * 2, 3) for d, _, _ in base]


def test_a_pause_shifts_the_later_deliveries(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    base = list(schedule(rec))
    paused = list(schedule(rec, Plan(pauses=((2.0, 5.0),))))
    for (d0, _, e0), (d1, _, e1) in zip(base, paused, strict=True):
        assert e0 == e1
        assert d1 == pytest.approx(d0 + (5.0 if d0 >= 2.0 else 0.0))
    assert not any(2.0 < d < 7.0 for d, _, _ in paused)


def test_a_catch_up_pause_sends_the_delayed_data_at_its_end(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    base = list(schedule(rec))
    paused = list(schedule(rec, Plan(pauses=((2.0, 5.0),), catch_up=True)))
    for (d0, _, _), (d1, _, _) in zip(base, paused, strict=True):
        if d0 < 2.0 or d0 >= 7.0:
            assert d1 == pytest.approx(d0)
        else:
            assert d1 == pytest.approx(7.0)


def test_apply_pauses_in_output_time() -> None:
    pauses = ((1.0, 2.0), (4.0, 1.0))
    assert apply_pauses(0.5, pauses, False) == 0.5
    assert apply_pauses(1.0, pauses, False) == 3.0
    # 2.0 moves to 4.0 by the first pause, which is at the second one: it moves again.
    assert apply_pauses(2.0, pauses, False) == 5.0
    assert apply_pauses(1.5, pauses, True) == 3.0  # catch up: due in the first pause
    assert apply_pauses(3.5, pauses, True) == 3.5


def test_deliveries_never_go_back_in_time(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    for plan in (Plan(pauses=((0.3, 2.0),), catch_up=True), Plan(rate=3.0), Plan(burst=False)):
        dues = [due for due, _, _ in schedule(rec, plan)]
        assert dues == sorted(dues)


def test_loop_continues_at_the_steady_rate(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    steady = steady_rate(rec.timeline)
    plan = list(itertools.islice(schedule(rec, Plan(loop=True)), 40))
    ends = [end for _, _, end in plan]
    assert ends == sorted(ends)
    assert max(ends) > rec.size  # the offsets count on past the body
    last_first_pass = next(d for d, _, e in plan if e == rec.size)
    later = [(d, e) for d, _, e in plan if e > rec.size]
    # After the body's end the data goes at the steady rate: no later burst.
    for d, e in later:
        assert e - rec.size <= steady * (d - last_first_pass) + 16 * KB + 1


def test_body_slice_wraps_around_the_body() -> None:
    data = bytes(range(10))
    assert body_slice(data, 0, 4) == bytes([0, 1, 2, 3])
    assert body_slice(data, 8, 14) == bytes([8, 9, 0, 1, 2, 3])
    assert body_slice(data, 18, 30) == bytes([8, 9, *range(10)])
    assert body_slice(b"", 0, 5) == b""


def test_burst_and_lead_from_the_timeline(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    facts = burst(rec.timeline, steady_rate(rec.timeline))
    assert facts["burst_bytes"] == 40 * KB
    assert facts["burst_seconds_of_audio"] == pytest.approx(2.0, rel=0.15)
    assert lead_seconds(rec, 0.35, 20 * KB) == pytest.approx(2.0 - 0.35)
    assert lead_seconds(rec, 5.0, 20 * KB) == pytest.approx(
        next(b for t, b in reversed(rec.timeline) if t <= 5.0) / (20 * KB) - 5.0
    )


def mp3_frames(count: int, bitrate_index: int = 13) -> bytes:
    """`count` MPEG-1 Layer III frames of 44.1 kHz, 256 kbit/s (no padding): a
    header and zero bytes (the finder reads headers only)."""
    header = bytes([0xFF, 0xFB, bitrate_index << 4, 0x00])
    length = mp3_frame_length(header)
    assert length == 835
    return b"".join(header + bytes(length - 4) for _ in range(count))


def test_mp3_trim_finds_whole_frames() -> None:
    frames = mp3_frames(6)
    assert mp3_frame_length(frames[:4]) == 835
    assert mp3_frame_length(b"\x00\x00\x00\x00") is None
    assert mp3_trim(frames) == (0, 6 * 835)
    # Garbage in front, a cut frame at the end.
    data = b"\x12\x34\x56" + frames + frames[:300]
    assert mp3_trim(data) == (3, 3 + 6 * 835)
    assert mp3_trim(b"not an mp3 stream at all") == (0, len(b"not an mp3 stream at all"))


def read_response(port: int, request: bytes = b"GET /x HTTP/1.1\r\n\r\n") -> tuple[bytes, float]:
    """Connects, sends the request, reads to the close. Returns the bytes and the time."""
    start = time.monotonic()
    with socket.create_connection(("127.0.0.1", port), timeout=10) as sock:
        sock.sendall(request)
        data = b""
        while chunk := sock.recv(65536):
            data += chunk
    return data, time.monotonic() - start


def fast_recording(tmp_path: Path) -> Recording:
    """A small recording whose timeline takes 0.6 s: 8 KiB at once, then 2 KiB every 0.1 s."""
    body = bytes(i % 253 for i in range(20 * KB))
    (tmp_path / "body.bin").write_bytes(body)
    timeline = [(0.0, 8 * KB)] + [(0.1 * k, 8 * KB + 2 * KB * k) for k in range(1, 7)]
    recording = Recording(
        tmp_path,
        "http://example.test/s",
        "",
        "HTTP/1.0 200 OK",
        [("Content-Type", "audio/mpeg"), ("Accept-Ranges", "none")],
        timeline,
    )
    save_recording(recording)
    return recording


def test_the_server_sends_the_head_the_body_and_closes(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    with LiveServer(rec) as server:
        data, elapsed = read_response(server.port)
        # A `Range` request gets the same answer (200, the whole stream).
        ranged, _ = read_response(server.port, b"GET /x HTTP/1.1\r\nRange: bytes=0-\r\n\r\n")
    head, _, body = data.partition(b"\r\n\r\n")
    assert head.startswith(b"HTTP/1.0 200 OK\r\n")
    assert b"Content-Length" not in head and b"Accept-Ranges: none" in head
    assert body == rec.body.read_bytes()[: len(body)] and len(body) == 20 * KB
    assert 0.5 < elapsed < 3.0  # the timeline takes 0.6 s
    assert ranged.partition(b"\r\n\r\n")[2] == body
    assert [c.closed_by for c in server.connections] == ["end", "end"]
    assert server.connections[0].sent[-1][1] == 20 * KB
    assert "Range" in server.connections[1].request


def test_the_server_honours_the_burst_and_its_absence(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    with LiveServer(rec, Plan(burst=False, chunk=2 * KB, steady=20 * KB)) as server:
        _, elapsed = read_response(server.port)
        sent = server.connections[0].sent
    assert sent[0][1] == 2 * KB and sent[0][0] < 0.1
    assert elapsed > 0.8  # 18 KiB more at 20 KiB/s


def test_the_server_pauses(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    with LiveServer(rec, Plan(pauses=((0.2, 0.6),))) as server:
        _, elapsed = read_response(server.port)
        sent = server.connections[0].sent
    assert elapsed >= 1.1
    assert not any(0.25 < t < 0.75 for t, _ in sent)


def test_the_server_loops_until_the_client_goes(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    with LiveServer(rec, Plan(loop=True), loop_whole_frames=False) as server:
        with socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock:
            sock.sendall(b"GET /x HTTP/1.1\r\n\r\n")
            received = 0
            deadline = time.monotonic() + 5.0
            while received < 40 * KB and time.monotonic() < deadline:
                received += len(sock.recv(65536))
        assert received >= 40 * KB  # more than the 20 KiB body
        for _ in range(100):
            if server.connections[0].closed_by:
                break
            threading.Event().wait(0.05)
    assert server.connections[0].closed_by in ("client", "stop")


def test_the_server_takes_a_slow_request_head(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    with (
        LiveServer(rec) as server,
        socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock,
    ):
        sock.sendall(b"GET /x HTTP/1.1\r\n")
        threading.Event().wait(0.2)
        sock.sendall(b"\r\n")
        assert sock.recv(64).startswith(b"HTTP/1.0 200 OK")


def test_record_stream_records_a_local_stream(tmp_path: Path) -> None:
    """The recorder against the live server: the head, the body and a timeline that
    follows the server's."""
    (tmp_path / "source").mkdir()
    source = fast_recording(tmp_path / "source")
    with LiveServer(source) as server:
        recorded = record_stream(server.url, 3.0, tmp_path / "copy")
    assert recorded.status_line == "HTTP/1.0 200 OK"
    assert ("Accept-Ranges", "none") in recorded.headers
    assert recorded.size == 20 * KB
    assert recorded.body.read_bytes() == source.body.read_bytes()
    assert recorded.timeline[-1][0] == pytest.approx(0.6, abs=0.35)
    assert "Range: bytes=0-" in recorded.request
    assert load_recording(tmp_path / "copy").timeline == recorded.timeline


def test_the_recorder_refuses_bad_urls(tmp_path: Path) -> None:
    with pytest.raises(RecordError):
        record_stream("ftp://example.test/x", 1.0, tmp_path / "x")
    with pytest.raises(RecordError):
        record_stream("http://127.0.0.1:1/x", 1.0, tmp_path / "y")


def test_describe_lists_the_facts(tmp_path: Path) -> None:
    rec = make_recording(tmp_path)
    facts = describe(rec)
    assert facts["status_line"] == "HTTP/1.0 200 OK"
    assert facts["bytes"] == 100 * KB
    assert facts["received_by"]["0.5s"] == 40 * KB
    assert facts["burst_bytes"] == 40 * KB
    assert isinstance(facts["ffprobe"], dict)
