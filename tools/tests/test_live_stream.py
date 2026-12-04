"""Tests of the live stream recorder and server (localhost only, no network)."""

import itertools
import shutil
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
    audio_seconds,
    body_slice,
    burst,
    describe,
    file_recording,
    lead_seconds,
    load_recording,
    load_stream,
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


# ----- Streams from plain files (M16 step 1b) -----

MEDIA = Path(__file__).resolve().parents[2] / "fixtures" / "media"
needs_ffprobe = pytest.mark.skipif(shutil.which("ffprobe") is None, reason="needs ffprobe")


def test_the_live_test_streams_are_small_whole_frame_files() -> None:
    mp3 = (MEDIA / "live-mp3.mp3").read_bytes()
    aac = (MEDIA / "live-aac.aac").read_bytes()
    assert len(mp3) < 1_000_000 and len(aac) < 1_000_000
    assert mp3[:2] == b"\xff\xfb"  # no ID3 tag, no Xing frame: a station's stream
    assert mp3_trim(mp3)[0] == 0
    assert mp3_trim(mp3)[1] == len(mp3)  # the file ends at a frame boundary
    assert aac[0] == 0xFF and aac[1] & 0xF0 == 0xF0  # an ADTS sync word


def test_a_file_stream_has_a_burst_then_the_bit_rate() -> None:
    rec = file_recording(MEDIA / "live-mp3.mp3", burst_s=20.0, bit_rate=12000)
    assert rec.status_line == "HTTP/1.0 200 OK"
    assert ("Content-Type", "audio/mpeg") in rec.headers
    assert not any(name.lower() == "content-length" for name, _ in rec.headers)
    assert rec.size == (MEDIA / "live-mp3.mp3").stat().st_size
    assert rec.timeline[-1][1] == rec.size and rec.chunk == 6000  # half a second of audio
    times = [t for t, _ in rec.timeline]
    assert times == sorted(times)
    facts = burst(rec.timeline, rec.steady)
    assert facts["burst_bytes"] == 240_000 and facts["burst_arrival_s"] < 0.3
    # After the burst: the bit rate. 20 s of audio ahead at 0.3 s, still 20 s at 30 s.
    assert lead_seconds(rec, 0.3, 12000) == pytest.approx(20.0 - 0.3, abs=0.6)
    assert lead_seconds(rec, 30.0, 12000) == pytest.approx(20.0, abs=0.6)
    assert steady_rate(rec.timeline) == pytest.approx(12000, rel=0.02)


def test_a_file_stream_without_a_burst_or_with_a_short_burst() -> None:
    path = MEDIA / "live-mp3.mp3"
    none = file_recording(path, burst_s=0.0, bit_rate=12000)
    assert none.timeline[0] == (0.5, 6000)  # the first chunk after half a second
    plan = list(schedule(none, Plan(burst=False, initial_s=2.0)))
    assert plan[0][2] == 24000 and plan[0][0] == 0.0  # 2 s of audio at once
    assert plan[1][0] == pytest.approx(0.5)  # then a chunk every half second
    cut = file_recording(path, burst_s=1000.0, bit_rate=12000)
    assert cut.timeline[-1][1] == cut.size  # a burst longer than the file: all of it at once
    assert cut.timeline[-1][0] < 1.0


@needs_ffprobe
def test_the_bit_rate_comes_from_the_file() -> None:
    mp3 = file_recording(MEDIA / "live-mp3.mp3")
    assert mp3.steady == pytest.approx(12000, rel=0.01)  # 96 kbit/s
    aac = file_recording(MEDIA / "live-aac.aac")
    assert ("Content-Type", "audio/aac") in aac.headers
    assert aac.steady == pytest.approx(8575, rel=0.02)  # 514,698 bytes in 60.02 s
    assert audio_seconds(MEDIA / "live-mp3.mp3") == pytest.approx(60.03, abs=0.05)


def test_file_recording_refuses_bad_files(tmp_path: Path) -> None:
    with pytest.raises(RecordError):
        file_recording(tmp_path / "missing.mp3", bit_rate=1000)
    (tmp_path / "empty.mp3").write_bytes(b"")
    with pytest.raises(RecordError):
        file_recording(tmp_path / "empty.mp3", bit_rate=1000)


def test_a_file_stream_plan_options_apply() -> None:
    rec = file_recording(MEDIA / "live-aac.aac", burst_s=10.0, bit_rate=8575)
    slow = list(schedule(rec, Plan(rate=0.5)))
    base = list(schedule(rec))
    assert [round(d, 3) for d, _, _ in slow] == [round(d * 2, 3) for d, _, _ in base]
    paused = list(schedule(rec, Plan(pauses=((5.0, 40.0),))))
    assert not any(5.0 < d < 45.0 for d, _, _ in paused)
    assert list(schedule(rec, Plan(silent=True))) == []
    looped = list(itertools.islice(schedule(rec, Plan(loop=True)), len(base) + 5))
    assert looped[-1][2] > rec.size


def test_the_tools_take_a_recording_directory_or_a_file(tmp_path: Path) -> None:
    from swbtools.cli import build_parser, plan_from_args

    rec = make_recording(tmp_path)
    assert load_stream(tmp_path).timeline == rec.timeline
    assert load_stream(MEDIA / "live-aac.aac", burst_s=5.0).body == MEDIA / "live-aac.aac"
    parser = build_parser()
    args = parser.parse_args(
        ["live-serve", str(MEDIA / "live-mp3.mp3"), "--close-at", "12", "--reset", "--burst-s", "7"]
    )
    assert plan_from_args(args) == Plan(close_at=12.0, reset=True)
    assert args.burst_s == 7.0
    args = parser.parse_args(["live-headless", str(MEDIA / "live-mp3.mp3"), "--silent"])
    assert plan_from_args(args).silent and args.burst_s == 20.0


def serve_small(tmp_path: Path, plan: Plan) -> LiveServer:
    return LiveServer(fast_recording(tmp_path), plan)


def test_the_server_ends_the_stream_at_close_at(tmp_path: Path) -> None:
    with serve_small(tmp_path, Plan(close_at=0.25)) as server:
        data, elapsed = read_response(server.port)
        connection = server.connections[0]
    assert 0.2 < elapsed < 1.0
    assert connection.closed_by == "end"
    assert connection.sent[-1][0] < 0.25 and connection.sent[-1][1] < 20 * KB
    assert len(data.partition(b"\r\n\r\n")[2]) == connection.sent[-1][1]


def test_the_server_resets_the_connection(tmp_path: Path) -> None:
    with serve_small(tmp_path, Plan(close_at=0.25, reset=True)) as server:
        with socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock:
            sock.sendall(b"GET /x HTTP/1.1\r\n\r\n")
            with pytest.raises(ConnectionResetError):
                while sock.recv(65536):
                    pass
        connection = server.connections[0]
    assert connection.closed_by == "reset"


def test_a_silent_server_sends_the_head_and_nothing_else(tmp_path: Path) -> None:
    with serve_small(tmp_path, Plan(silent=True)) as server:
        with socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock:
            sock.sendall(b"GET /x HTTP/1.1\r\n\r\n")
            head = sock.recv(4096)
            assert head.endswith(b"\r\n\r\n") and head.startswith(b"HTTP/1.0 200 OK")
            sock.settimeout(0.5)
            with pytest.raises(TimeoutError):
                sock.recv(4096)  # no body byte, no close
        for _ in range(100):  # the client left: the server notices in a wait
            if server.connections[0].closed_by:
                break
            threading.Event().wait(0.05)
        assert server.connections[0].closed_by == "client"
        assert server.connections[0].sent == []


def test_a_client_that_does_not_read_shows_as_a_send_in_progress(tmp_path: Path) -> None:
    """The send that waits for the client has no `late` entry until it ends; the
    connection says that it is in progress (the probe's `blocked_s`)."""
    server = LiveServer(fast_recording(tmp_path), Plan(loop=True, rate=1000), listen=False)
    near, far = socket.socketpair()
    near.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
    far.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
    thread = threading.Thread(target=server.respond, args=(near, "GET /x HTTP/1.1\r\n\r\n"))
    thread.start()
    connection = None
    for _ in range(100):
        threading.Event().wait(0.05)
        connection = server.connections[0] if server.connections else None
        since = connection.sending_since if connection is not None else None
        if since is not None and time.monotonic() - since > 0.3:
            break
    assert connection is not None and connection.sending_since is not None
    assert time.monotonic() - connection.sending_since > 0.3 and connection.late == []
    far.close()  # the client goes away: the blocked send fails and the answer ends
    thread.join(10)
    near.close()
    assert connection.closed_by == "client" and connection.sending_since is None
    assert connection.ended is not None
    server.stop()


def test_respond_answers_on_a_given_socket(tmp_path: Path) -> None:
    """The probe tool's server hands over the socket of its own request handler."""
    server = LiveServer(fast_recording(tmp_path), Plan(), listen=False)
    assert server.port == 0
    near, far = socket.socketpair()
    with near, far:
        thread = threading.Thread(target=server.respond, args=(near, "GET /x HTTP/1.1\r\n\r\n"))
        thread.start()
        data = b""
        while chunk := far.recv(65536):
            data += chunk
        thread.join()
    assert data.startswith(b"HTTP/1.0 200 OK") and len(data.partition(b"\r\n\r\n")[2]) == 20 * KB
    assert server.connections[0].closed_by == "end"
    server.stop()


# ----- The forms of the response head (M16 step 3b2) -----


def form_head_text(form: str, **options: object) -> str:
    rec = file_recording(MEDIA / "live-mp3.mp3", bit_rate=12000, form=form, **options)  # type: ignore[arg-type]
    return rec.head_bytes().decode("latin-1")


def test_the_shoutcast_form_has_an_icy_status_line_and_bare_colons() -> None:
    text = form_head_text("icy")
    lines = text.split("\r\n")
    assert lines[0] == "ICY 200 OK" and text.endswith("\r\n\r\n")
    assert "icy-name:swb test stream" in lines and "icy-br:96" in lines
    assert "content-type:audio/mpeg" in lines  # lower case, no space after the colon
    assert not any(line.lower().startswith(("connection", "accept-ranges")) for line in lines)
    # The variant with `\n` only (a test of the reader's tolerance).
    lf = form_head_text("icy-lf")
    assert "\r" not in lf and lf.startswith("ICY 200 OK\nicy-notice1:") and lf.endswith("\n\n")


def test_the_icecast_forms_have_the_headers_of_the_servers() -> None:
    two = form_head_text("icecast2")
    assert two.startswith("HTTP/1.0 200 OK\r\n")
    for line in (
        "Server: Icecast 2.4.4",
        "Cache-Control: no-cache, no-store",
        "Pragma: no-cache",
        "Access-Control-Allow-Origin: *",
        "icy-genre: Test",
    ):
        assert line in two.split("\r\n")
    assert any(line.startswith("Expires: ") for line in two.split("\r\n"))
    chunked = form_head_text("chunked")
    assert chunked.startswith("HTTP/1.1 200 OK\r\n") and "Transfer-Encoding: chunked" in chunked
    close = form_head_text("close11")
    assert close.startswith("HTTP/1.1 200 OK\r\n") and "Connection: close" in close
    assert "Content-Length" not in close and "Transfer-Encoding" not in close


def test_the_content_type_the_length_and_the_range_claim_are_options() -> None:
    assert "Content-Type" not in form_head_text("http10", content_type="")
    assert "Content-Type: audio/mp3\r\n" in form_head_text("http10", content_type="audio/mp3")
    assert "Content-Length: 2147483647\r\n" in form_head_text("close11", length=2147483647)
    size = (MEDIA / "live-mp3.mp3").stat().st_size
    assert f"Content-Length: {size}\r\n" in form_head_text("http10", length="real")
    assert "Accept-Ranges: bytes\r\n" in form_head_text("http10", accept_ranges="bytes")
    assert "Accept-Ranges: none\r\n" in form_head_text("http10")
    with pytest.raises(RecordError):
        form_head_text("nonsense")


def dechunk(data: bytes) -> tuple[bytes, bool]:
    """The body of a chunked message and whether it ended with the chunk of size 0."""
    body = b""
    while data:
        size_line, _, data = data.partition(b"\r\n")
        size = int(size_line, 16)
        if size == 0:
            return body, data == b"\r\n"
        body += data[:size]
        assert data[size : size + 2] == b"\r\n"
        data = data[size + 2 :]
    return body, False


def test_a_chunked_stream_frames_each_send_and_ends_with_the_last_chunk(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    chunked = Recording(
        rec.directory,
        rec.url,
        rec.request,
        "HTTP/1.1 200 OK",
        [("Transfer-Encoding", "chunked")],
        rec.timeline,
        chunked=True,
    )
    with LiveServer(chunked) as server:
        data, _ = read_response(server.port)
    head, _, rest = data.partition(b"\r\n\r\n")
    assert head.startswith(b"HTTP/1.1 200 OK")
    body, complete = dechunk(rest)
    assert body == rec.body.read_bytes() and complete
    # One chunk per send: the first is the 8 KiB of the burst.
    assert rest.startswith(b"2000\r\n")
    assert server.connections[0].sent[-1][1] == 20 * KB


def test_a_reset_chunked_stream_has_no_last_chunk(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    chunked = Recording(
        rec.directory,
        rec.url,
        rec.request,
        "HTTP/1.1 200 OK",
        [("Transfer-Encoding", "chunked")],
        rec.timeline,
        chunked=True,
    )
    with (
        LiveServer(chunked, Plan(close_at=0.25, reset=True)) as server,
        socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock,
    ):
        sock.sendall(b"GET /x HTTP/1.1\r\n\r\n")
        with pytest.raises(ConnectionResetError):
            while sock.recv(65536):
                pass


def test_the_shoutcast_head_is_sent_as_it_is_written(tmp_path: Path) -> None:
    rec = fast_recording(tmp_path)
    icy = Recording(
        rec.directory,
        rec.url,
        rec.request,
        "ICY 200 OK",
        [("icy-name", "x"), ("content-type", "audio/mpeg")],
        rec.timeline,
        line_end="\n",
        colon=":",
    )
    with LiveServer(icy) as server:
        data, _ = read_response(server.port)
    assert data.startswith(b"ICY 200 OK\nicy-name:x\ncontent-type:audio/mpeg\n\n")
    assert data.partition(b"\n\n")[2] == rec.body.read_bytes()
