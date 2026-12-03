"""The live streams of the hostile-page set (M16 step 3b1, works item 8).

`hostile.StallServer` calls `serve` for the modes that start with `live-`. Each mode is a
station that misbehaves in one way: a stream far faster than real time, a stream that stops
after its head, garbage between the frames, many streams at once (some silent), a stream
that claims a huge bit rate, a jump of the timestamps, and a stream that ends with a TCP
reset. The bytes come from the committed test streams (`fixtures/media/live-mp3.mp3`, 96
kbit/s, and `live-aac.aac`, 64 kbit/s; the case's directory has them as `a.mp3` and
`a.aac`) and are made without randomness that varies between runs (a seeded generator).
The answer is `HTTP/1.0 200 OK` with no `Content-Length` and no `Accept-Ranges`, as a
station sends it. A write that fails (the client closed the connection) ends the handler.
"""

import functools
import random
import socket
import socketserver
import struct
import time
from pathlib import Path

from swbtools.live_stream import mp3_frame_length, mp3_trim

HOLD_S = 120.0
"""How long a mode that holds the connection open holds it (the cases end earlier)."""

MP3_RATE = 12_000
"""Bytes a second of `live-mp3.mp3` (96 kbit/s)."""

AAC_RATE = 8_000
"""Bytes a second of `live-aac.aac` (64 kbit/s)."""

CHUNK = 16 << 10
"""The size of a write."""

MODES = (
    "live-fast",
    "live-head-only",
    "live-garbage",
    "live-many",
    "live-huge-rate",
    "live-pts-jump",
    "live-reset-end",
)
"""The modes of the server (`StallServer(mode)`)."""

HEAD = {
    ".mp3": "audio/mpeg",
    ".aac": "audio/aac",
    ".ogg": "audio/ogg",
    ".opus": "audio/ogg",
}


def head(path: str) -> bytes:
    """The head of a station's answer for the file `path`."""
    kind = HEAD.get(Path(path).suffix, "audio/mpeg")
    return f"HTTP/1.0 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-cache\r\n\r\n".encode()


def adts_frame_length(header: bytes) -> int | None:
    """The length of an ADTS frame from its header, or None when it is not one."""
    if len(header) < 7 or header[0] != 0xFF or (header[1] & 0xF6) != 0xF0:
        return None
    length = ((header[3] & 3) << 11) | (header[4] << 3) | (header[5] >> 5)
    return length if length >= 7 else None


def frames(data: bytes) -> list[bytes]:
    """The whole frames of an MP3 or ADTS stream, in order. The MP3 run starts where three
    frames follow one another (`mp3_trim`); ADTS starts at byte 0."""
    adts = adts_frame_length(data[:7]) is not None
    start, end = (0, len(data)) if adts else mp3_trim(data)
    out: list[bytes] = []
    position = start
    while position < end:
        window = data[position : position + 7]
        length = adts_frame_length(window) if adts else mp3_frame_length(window)
        if length is None or position + length > end:
            break
        out.append(data[position : position + length])
        position += length
    return out


def with_garbage(data: bytes, every: int = 12, seed: int = 7) -> bytes:
    """`data` with 1 to 400 random bytes between every `every`th frame (the bytes may hold
    the bits of a header: a decoder must resync, fail, or skip, never hang)."""
    rng = random.Random(seed)
    out = bytearray()
    for i, frame in enumerate(frames(data)):
        out += frame
        if i % every == every - 1:
            out += rng.randbytes(rng.randint(1, 400))
    return bytes(out)


def _aac_block(padding: int, rng: random.Random) -> bytes:
    """One AAC LC raw data block of a mono, silent frame (a `single_channel_element` with
    `max_sfb` 0) followed by `padding` bytes in data stream elements of up to 510 bytes (a
    decoder skips them): a valid frame of any size."""
    bits: list[int] = []
    out = bytearray()

    def put(value: int, count: int) -> None:
        bits.extend((value >> shift) & 1 for shift in range(count - 1, -1, -1))

    def align() -> None:
        """Pads the bits to a whole byte and moves them to `out`."""
        bits.extend([0] * (-len(bits) % 8))
        out.extend(
            sum(bit << (7 - i) for i, bit in enumerate(bits[start : start + 8]))
            for start in range(0, len(bits), 8)
        )
        bits.clear()

    put(0, 3)  # ID_SCE
    put(0, 4)  # element_instance_tag
    put(0, 8)  # global_gain
    put(0, 1)  # ics_reserved_bit
    put(0, 2)  # window_sequence: ONLY_LONG_SEQUENCE
    put(0, 1)  # window_shape
    put(0, 6)  # max_sfb: no scale factor band, so no section, scale factor or spectral data
    put(0, 1)  # predictor_data_present
    put(0, 3)  # pulse_data_present, tns_data_present, gain_control_data_present
    tag = 0
    while padding > 0:
        count = min(padding, 510)
        put(4, 3)  # ID_DSE
        put(tag & 15, 4)
        put(1, 1)  # data_byte_align_flag
        if count >= 255:
            put(255, 8)
            put(count - 255, 8)
        else:
            put(count, 8)
        align()
        out.extend(rng.randbytes(count))
        padding -= count
        tag += 1
    put(7, 3)  # ID_END
    align()
    return bytes(out)


@functools.cache
def huge_rate_adts(seconds: int = 12, padding: int = 7_600) -> bytes:
    """Valid ADTS frames (AAC LC, mono, silent) of about 7.7 KB at 96 kHz: 1,024 samples every
    10.7 ms, so the stream is 720 kB/s (5.8 Mbit/s), more than ten times the 1.fm station's
    (32 kB/s). The demuxer measures that rate from the packets, and the window of the byte
    source (2.25 s of media) follows it to 1.6 MB."""
    rng = random.Random(11)
    out = bytearray()
    for _ in range(int(seconds * 96000 / 1024)):
        block = _aac_block(padding, rng)
        length = 7 + len(block)
        header = bytes(
            [
                0xFF,
                0xF1,  # MPEG-4, no CRC
                (1 << 6) | (0 << 2),  # AAC LC, 96 kHz, channel configuration high bit 0
                (1 << 6) | ((length >> 11) & 3),  # channel configuration 1 (mono)
                (length >> 3) & 0xFF,
                ((length & 7) << 5) | 0x1F,
                0xFC,
            ]
        )
        out += header + block
    return bytes(out)


_CRC_TABLE: list[int] = []


def ogg_crc(data: bytes) -> int:
    """The CRC of an Ogg page (polynomial 0x04C11DB7, not reflected, initial value 0, the
    checksum field zero)."""
    if not _CRC_TABLE:
        for n in range(256):
            crc = n << 24
            for _ in range(8):
                crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else crc << 1
                crc &= 0xFFFFFFFF
            _CRC_TABLE.append(crc)
    crc = 0
    for byte in data:
        crc = ((crc << 8) & 0xFFFFFFFF) ^ _CRC_TABLE[((crc >> 24) ^ byte) & 0xFF]
    return crc


def ogg_with_jump(data: bytes, after: int, delta: int) -> bytes:
    """An Ogg file whose granule positions from page number `after` on are `delta` higher
    (a jump of the timestamps: the pages are valid, the times are not continuous). The CRC of
    each changed page is made again."""
    out = bytearray()
    position, index = 0, 0
    while position + 27 <= len(data) and data[position : position + 4] == b"OggS":
        segments = data[position + 26]
        size = 27 + segments + sum(data[position + 27 : position + 27 + segments])
        page = bytearray(data[position : position + size])
        granule = struct.unpack_from("<q", page, 6)[0]
        if index >= after and granule >= 0:
            struct.pack_into("<q", page, 6, granule + delta)
            struct.pack_into("<I", page, 22, 0)
            struct.pack_into("<I", page, 22, ogg_crc(bytes(page)))
        out += page
        position += size
        index += 1
    return bytes(out)


def write_all(sock: socket.socket, data: bytes, rate: float | None, deadline: float) -> bool:
    """Sends `data` in chunks of `CHUNK` bytes at `rate` bytes a second (None: as fast as the
    client reads). False when the client closed the connection or `deadline` passed."""
    for start in range(0, len(data), CHUNK):
        if time.monotonic() > deadline:
            return False
        chunk = data[start : start + CHUNK]
        try:
            sock.sendall(chunk)
        except OSError:
            return False
        if rate:
            time.sleep(len(chunk) / rate)
    return True


def reset(sock: socket.socket) -> None:
    """Closes the connection with a TCP reset (a linger time of 0)."""
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        sock.close()
    except OSError:
        pass


def hold(sock: socket.socket, deadline: float) -> None:
    """Holds the connection open without a byte until `deadline` or until the client closes
    it."""
    sock.settimeout(1.0)
    while time.monotonic() < deadline:
        try:
            if sock.recv(1) == b"":
                return
        except TimeoutError:
            continue
        except OSError:
            return


def serve(
    handler: socketserver.StreamRequestHandler, request: list[str], mode: str, root: Path
) -> None:
    """Answers one request in `mode`. `root` is the case's directory."""
    path = request[0].split(" ")[1].split("?")[0].lstrip("/") if request else ""
    name = Path(path).name
    sock: socket.socket = handler.request
    deadline = time.monotonic() + HOLD_S
    if mode == "live-many":
        serve_many(sock, name, root, deadline)
        return
    if mode == "live-huge-rate":
        data = huge_rate_adts()
        sock.sendall(head("a.aac"))
        write_all(sock, data, 8 * 760_000.0, deadline)
        hold(sock, deadline)
        return
    if mode == "live-pts-jump":
        source = (root / "a.opus").read_bytes()
        data = ogg_with_jump(source, after=3, delta=3_000_000_000)
        sock.sendall(head("a.opus"))
        write_all(sock, data, 4 * 8_000.0, deadline)
        hold(sock, deadline)
        return
    file = root / name
    data = file.read_bytes() if name and file.is_file() else b""
    rate = AAC_RATE if file.suffix == ".aac" else MP3_RATE
    sock.sendall(head(name))
    if mode == "live-head-only":
        # A few KiB (the head of the stream and a few frames), then nothing.
        sock.sendall(data[: 6 << 10])
        hold(sock, deadline)
    elif mode == "live-fast":
        # As fast as the client reads, for ever: the file again and again, which an MP3 or
        # ADTS stream accepts at the joint. (A rate of 50 times the bit rate would add 5 MB in
        # the 10 s of the case; at this speed a byte source without a window fills its cache
        # of 64 MiB in about a second.)
        loop = b"".join(frames(data))
        while write_all(sock, loop, None, deadline):
            pass
    elif mode == "live-garbage":
        loop = with_garbage(data)
        while write_all(sock, loop, 4.0 * rate, deadline):
            pass
        hold(sock, deadline)
    elif mode == "live-reset-end":
        # 12 s of the 96 kbit/s stream at 8 times its rate, then a TCP reset.
        sent = b"".join(frames(data))[: 12 * MP3_RATE]
        write_all(sock, sent, 8.0 * rate, deadline)
        time.sleep(0.5)
        reset(sock)


def serve_many(sock: socket.socket, name: str, root: Path, deadline: float) -> None:
    """One of many streams: `live-N.mp3` is a station (a burst, then the bit rate), and
    `silent-N.mp3` answers the head and sends no byte."""
    data = b"".join(frames((root / "a.mp3").read_bytes()))
    sock.sendall(head(name))
    if name.startswith("silent"):
        hold(sock, deadline)
        return
    if not write_all(sock, data[: 128 << 10], None, deadline):
        return
    position = 128 << 10
    while time.monotonic() < deadline:
        piece = data[position : position + 6_000]
        if not piece:
            position = 0
            continue
        try:
            sock.sendall(piece)
        except OSError:
            return
        position += len(piece)
        time.sleep(0.5)
