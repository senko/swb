"""The gap finder: compares the record of the private PipeWire daemon's null sink
with the decoded stream (M16 step 1a, docs/testing.md "Live streams").

Input: the WAV file of `swbtools pw-private record` (32-bit float, stereo, 48 kHz)
and the reference: the same bytes decoded by FFmpeg and resampled to 48 kHz stereo
(`decode_reference`). The output is what swb's audio path did to the stream.

The record is cut into **segments of sound** at its runs of digital silence (every
channel below `threshold` for at least `silent_ms`). Each segment is aligned with the
reference by the normalized cross-correlation of a block of it (1 s; the first block
at the first sound searches the whole reference, the later ones start at the position
where the content should continue and widen the search; music repeats its loops
exactly, so among equal peaks the nearest to the prediction wins). The alignment is
`offset` = record index minus reference index of the same sample. Then:

- **silent runs** between segments: a run that the stream does not have (the
  reference is not quiet there) is a gap. Its `content_ms` says what the content did
  across it: 0 when the content goes on where it stopped (the clock stood still: an
  underrun that inserted silence), negative when the run replaced samples of the stream
  (a buffer that was dropped, the content is lost), positive when it repeats samples.
  A run where the reference is quiet is the stream's own silence and is not listed.
- **jumps** inside a segment (no silence): the alignment changes between two blocks of
  one segment: `skip` (the record goes ahead in the stream: samples were dropped) or
  `repeat` (it goes back).

The first sound and the last bound the report: the lead-in and the tail do not count.
Segments that match nothing are listed in `unmatched`.
"""

import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np

from swbtools.media_gui_hero import read_wav

RATE = 48000
FIRST_BLOCK_S = 1.0
"""The block of a segment's start that is aligned."""
BLOCK_S = 0.5
"""The later blocks of a segment, checked at the alignment that the start gave."""
SEARCH_S = 0.25
"""The first search radius around the predicted position of a segment's start."""
MIN_NCC = 0.5
"""The least normalized correlation that counts as a match."""
CHECK_NCC = 0.8
"""A block of a segment is at the alignment of the segment when it correlates at least
this much there."""
TOLERANCE = 16
"""A change of the offset of at most this many samples (0.33 ms) is not a jump."""
QUIET_RMS = 1e-3
"""The reference is quiet where its RMS is below this."""
MIN_SEGMENT_S = 0.05
"""A segment of sound shorter than this (a ramp between two silent runs) is skipped."""
FADE_S = 0.02
"""The start of a segment after a silent run is skipped by this much (the mixer
fades a source in over 10 ms)."""


class GapError(RuntimeError):
    """The inputs cannot be compared (no sound, nothing matches)."""


@dataclass
class SilentRun:
    """A run of silence in the record that the stream does not have."""

    at_s: float
    length_ms: float
    content_ms: float
    """What the stream's content did across the run: 0 it went on where it stopped;
    negative: that much of it was replaced by the silence; positive: repeated."""

    @property
    def kind(self) -> str:
        """`underrun` (the content goes on), `dropout` (the run replaced content) or
        `repeat`."""
        if abs(self.content_ms) < 1.0:
            return "underrun"
        return "dropout" if self.content_ms < 0 else "repeat"


@dataclass
class Jump:
    """A change of the alignment inside a segment of sound (no silence)."""

    at_s: float
    change_ms: float
    """Negative: the record skips the stream's samples; positive: it repeats some."""
    offset_before_ms: float
    offset_after_ms: float

    @property
    def kind(self) -> str:
        """`skip` or `repeat`."""
        return "skip" if self.change_ms < 0 else "repeat"


@dataclass
class Report:
    """What the gap finder found."""

    record_s: float
    reference_s: float
    first_sound_s: float
    last_sound_s: float
    initial_offset_ms: float
    segments: int = 0
    blocks: int = 0
    matched: int = 0
    unmatched: list[float] = field(default_factory=list)
    """The record times (s) of the segments and blocks that match nothing."""
    silent_runs: list[SilentRun] = field(default_factory=list)
    jumps: list[Jump] = field(default_factory=list)

    @property
    def clean(self) -> bool:
        """No silent run that the stream lacks, no jump, nothing unmatched."""
        return not (self.silent_runs or self.jumps or self.unmatched)

    def as_dict(self) -> dict[str, Any]:
        """A JSON-ready summary."""
        lengths = [r.length_ms for r in self.silent_runs]
        return {
            "record_s": round(self.record_s, 3),
            "reference_s": round(self.reference_s, 3),
            "first_sound_s": round(self.first_sound_s, 3),
            "last_sound_s": round(self.last_sound_s, 3),
            "initial_offset_ms": round(self.initial_offset_ms, 2),
            "segments": self.segments,
            "blocks": self.blocks,
            "matched": self.matched,
            "unmatched_count": len(self.unmatched),
            "unmatched_at_s": [round(t, 2) for t in self.unmatched[:40]],
            "silent_runs": len(self.silent_runs),
            "silent_ms_total": round(sum(lengths), 1),
            "silent_longest_ms": round(max(lengths, default=0.0), 1),
            "silent": [
                {
                    "at_s": round(r.at_s, 3),
                    "length_ms": round(r.length_ms, 1),
                    "content_ms": round(r.content_ms, 1),
                    "kind": r.kind,
                }
                for r in self.silent_runs[:80]
            ],
            "jump_count": len(self.jumps),
            "jumps": [
                {"at_s": round(j.at_s, 3), "kind": j.kind, "change_ms": round(j.change_ms, 2)}
                for j in self.jumps[:60]
            ],
            "clean": self.clean,
        }


def decode_reference(path: Path, rate: int = RATE, repeat: int = 1) -> np.ndarray:
    """The audio of `path` decoded by `ffmpeg` to `rate` Hz stereo 32-bit float
    (frames x 2), repeated `repeat` times (a looped stream). Raises GapError."""
    command = [
        "ffmpeg", "-v", "error", "-i", str(path), "-ac", "2", "-ar", str(rate),
        "-f", "f32le", "-",
    ]  # fmt: skip
    try:
        done = subprocess.run(command, capture_output=True, check=False, timeout=600)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise GapError(f"ffmpeg: {error}") from error
    if done.returncode != 0 or not done.stdout:
        raise GapError(f"ffmpeg failed: {done.stderr.decode(errors='replace')[:200]}")
    samples = np.frombuffer(done.stdout, dtype="<f4")
    samples = samples[: len(samples) // 2 * 2].reshape(-1, 2)
    return np.tile(samples, (repeat, 1)) if repeat > 1 else samples


def _correlate(block: np.ndarray, window: np.ndarray) -> np.ndarray:
    """The normalized correlation (-1..1) of `block` with every position of `window`
    (`len(window) - len(block) + 1` values; empty when the window is shorter)."""
    n, m = len(block), len(window)
    if m < n or n == 0:
        return np.zeros(0)
    size = 1 << (n + m - 1).bit_length()
    block64 = block.astype(np.float64)
    window64 = window.astype(np.float64)
    corr = np.fft.irfft(np.fft.rfft(block64[::-1], size) * np.fft.rfft(window64, size), size)
    corr = corr[n - 1 : m]
    cumulative = np.concatenate(([0.0], np.cumsum(window64 * window64)))
    energy = cumulative[n:] - cumulative[:-n]
    block_energy = max(float(block64 @ block64), 1e-20)
    # A window that is (nearly) silent has no meaningful correlation: its energy is the
    # rounding noise of the running sum, and the quotient would be garbage above 1.
    valid = energy > 1e-4 * block_energy
    norm = np.sqrt(np.where(valid, energy, 1.0) * block_energy)
    return np.where(valid, np.clip(corr / norm, -1.0, 1.0), 0.0)


NEAR_BEST = 0.05
"""A peak counts as a candidate when its correlation is within this of the best."""
RADII_S = (SEARCH_S, 4.0, 30.0)
"""The search radii, in seconds, that `locate` tries one after the other before it
searches the whole reference."""


def _peaks(ncc: np.ndarray) -> list[int]:
    """The indices of the local peaks of `ncc` that are within `NEAR_BEST` of the best
    and above `MIN_NCC`, in order."""
    best = float(ncc.max())
    if best < MIN_NCC:
        return []
    good = np.flatnonzero(ncc >= best - NEAR_BEST)
    clusters = np.split(good, np.flatnonzero(np.diff(good) > 1) + 1)
    return [int(c[np.argmax(ncc[c])]) for c in clusters]


def _locate(
    block: np.ndarray, ref: np.ndarray, predicted: int, radius: int, earliest: bool = False
) -> tuple[int, float] | None:
    """The reference index of the block's first sample within `radius` of `predicted`,
    or None when no position correlates above `MIN_NCC`. Music repeats its loops
    exactly, so several positions can match; among the peaks within `NEAR_BEST` of the
    best the nearest to `predicted` wins (the earliest with `earliest`)."""
    lo = max(0, predicted - radius)
    hi = min(len(ref), predicted + len(block) + radius)
    ncc = _correlate(block, ref[lo:hi])
    if ncc.size == 0:
        return None
    peaks = _peaks(ncc)
    if not peaks:
        return None
    k = peaks[0] if earliest else min(peaks, key=lambda p: abs(lo + p - predicted))
    return lo + k, float(ncc[k])


def locate(
    block: np.ndarray, ref: np.ndarray, predicted: int, rate: int
) -> tuple[int, float] | None:
    """`_locate` with growing radii (`RADII_S`), then over the whole reference."""
    for seconds in RADII_S:
        found = _locate(block, ref, predicted, int(seconds * rate))
        if found is not None:
            return found
    return _locate(block, ref, predicted, len(ref))


def _silent_runs_of(samples: np.ndarray, threshold: float, minimum: int) -> list[tuple[int, int]]:
    """`(start, end)` of the runs of at least `minimum` samples that are below
    `threshold` in every channel."""
    mask = np.abs(samples).max(axis=1) < threshold
    if mask.size == 0:
        return []
    edges = np.diff(np.concatenate(([0], mask.astype(np.int8), [0])))
    starts, ends = np.flatnonzero(edges == 1), np.flatnonzero(edges == -1)
    return [(int(s), int(e)) for s, e in zip(starts, ends, strict=True) if e - s >= minimum]


def _change_point(rec: np.ndarray, ref: np.ndarray, a: int, b: int, o1: int, o2: int) -> int:
    """The index in `[a, b)` where the record leaves offset `o1` for `o2`: the cut that
    minimizes the sum of the absolute errors before it against the first offset and
    after it against the second (a sample outside the reference costs 1)."""
    n = np.arange(a, b)

    def error(offset: int) -> np.ndarray:
        j = n - offset
        ok = (j >= 0) & (j < len(ref))
        out = np.ones(len(n))
        out[ok] = np.abs(rec[n[ok]] - ref[j[ok]])
        return out

    e1, e2 = error(o1), error(o2)
    before = np.concatenate(([0.0], np.cumsum(e1)))
    after = np.concatenate((np.cumsum(e2[::-1])[::-1], [0.0]))
    return a + int(np.argmin(before + after))


def _quiet(ref: np.ndarray, start: int, length: int) -> bool:
    """Whether the reference is quiet over `[start, start + length)` (also outside it)."""
    piece = ref[max(start, 0) : max(start + length, 0)]
    return piece.size == 0 or float(np.sqrt(np.mean(piece**2))) < QUIET_RMS


class _Finder:
    """The state of one comparison."""

    def __init__(
        self, rec: np.ndarray, ref: np.ndarray, rate: int, tolerance: int, report: Report
    ) -> None:
        self.rec, self.ref, self.rate, self.tolerance = rec, ref, rate, tolerance
        self.report = report
        self.offset: int | None = None
        self.prev_end = 0

    def segment(self, a: int, b: int) -> None:
        """Aligns the segment `[a, b)` and checks the rest of it."""
        report, rate = self.report, self.rate
        report.segments += 1
        skip = int(FADE_S * rate) if self.offset is not None and b - a > 4 * rate * FADE_S else 0
        start = a + skip
        block = self.rec[start : min(start + int(FIRST_BLOCK_S * rate), b)]
        report.blocks += 1
        if self.offset is None:
            found = _locate(block, self.ref, 0, len(self.ref), earliest=True)
            quiet = False
            predicted = self.offset
        else:
            run = a - self.prev_end
            quiet = _quiet(self.ref, self.prev_end - self.offset, run)
            predicted = self.offset if quiet else self.offset + run
            found = locate(block, self.ref, start - predicted, rate)
        if found is None:
            report.unmatched.append(a / rate)
            self.offset = predicted
            self.prev_end = b
            return
        report.matched += 1
        new = start - found[0]
        if self.offset is not None:
            self.note_run(a, new, quiet)
        else:
            report.initial_offset_ms = new * 1000 / rate
        self.offset = new
        self.check_rest(start + len(block), b)
        self.prev_end = b

    def note_run(self, a: int, new: int, quiet: bool) -> None:
        """Records the silent run before the segment at `a` (it ends at `a`) when the
        stream does not have it, with what the content did across it."""
        assert self.offset is not None
        run = a - self.prev_end
        inserted = 0 if quiet else run
        content = new - self.offset - inserted
        if quiet and abs(content) <= self.tolerance:
            return  # the stream's own silence
        if abs(content) <= self.tolerance:
            content = 0
        self.report.silent_runs.append(
            SilentRun(self.prev_end / self.rate, run * 1000 / self.rate, content * 1000 / self.rate)
        )

    def check_rest(self, r: int, end: int) -> None:
        """Checks the blocks of a segment after its first one at its alignment."""
        rate, tol, block = self.rate, self.tolerance, int(BLOCK_S * self.rate)
        while end - r >= int(0.1 * rate):
            piece = self.rec[r : min(r + block, end)]
            r += len(piece)
            if self.offset is None:
                return
            self.report.blocks += 1
            expected = r - len(piece) - self.offset
            lo = max(expected - tol, 0)
            ncc = _correlate(piece, self.ref[lo : expected + len(piece) + tol])
            if ncc.size and float(ncc.max()) >= CHECK_NCC:
                self.report.matched += 1
                continue
            found = locate(piece, self.ref, expected, rate)
            if found is None:
                self.report.unmatched.append((r - len(piece)) / rate)
                continue
            self.report.matched += 1
            new = r - len(piece) - found[0]
            if abs(new - self.offset) > tol:
                self.jump(r - len(piece), len(piece), new)
                self.offset = new

    def jump(self, at: int, length: int, new: int) -> None:
        """Records a change of the alignment to `new` found at the block `[at, at + length)`."""
        assert self.offset is not None
        a = max(at - length, 0)
        b = min(at + length, len(self.rec))
        c = _change_point(self.rec, self.ref, a, b, self.offset, new)
        rate = self.rate
        self.report.jumps.append(
            Jump(
                c / rate,
                (new - self.offset) * 1000 / rate,
                self.offset * 1000 / rate,
                new * 1000 / rate,
            )
        )


def find_gaps(
    record: np.ndarray,
    reference: np.ndarray,
    rate: int = RATE,
    silent_ms: float = 2.0,
    threshold: float = 1e-4,
    tolerance: int = TOLERANCE,
) -> Report:
    """Compares the record (frames x channels, float) with the reference (frames x
    2). Raises GapError when the record has no sound or its first segment matches
    nothing."""
    loud = np.flatnonzero(np.abs(record).max(axis=1) >= threshold)
    if loud.size == 0:
        raise GapError("the record has no sound")
    first, last = int(loud[0]), int(loud[-1]) + 1
    rec_mono = record.mean(axis=1).astype(np.float32)
    ref_mono = reference.mean(axis=1).astype(np.float32)
    report = Report(
        record_s=len(record) / rate,
        reference_s=len(reference) / rate,
        first_sound_s=first / rate,
        last_sound_s=(last - 1) / rate,
        initial_offset_ms=0.0,
    )
    runs = _silent_runs_of(record[first:last], threshold, int(silent_ms * rate / 1000))
    segments = []
    position = first
    for s, e in runs:
        if first + s > position:
            segments.append((position, first + s))
        position = first + e
    if last > position:
        segments.append((position, last))
    finder = _Finder(rec_mono, ref_mono, rate, tolerance, report)
    for a, b in segments:
        if b - a < int(MIN_SEGMENT_S * rate) and finder.offset is not None:
            continue  # a ramp between two silent runs
        finder.segment(a, b)
        if finder.offset is None:
            raise GapError("the first segment of the record matches nothing in the reference")
    return report


def audio_gaps(record_wav: Path, reference: Path, repeat: int = 1) -> Report:
    """Reads the record's WAV file, decodes the reference file (any file `ffmpeg`
    reads: the stream's bytes or a WAV) and compares them. Raises GapError."""
    try:
        samples, rate = read_wav(record_wav)
    except (OSError, ValueError) as error:
        raise GapError(f"{record_wav}: {error}") from error
    return find_gaps(samples, decode_reference(reference, rate, repeat), rate)


def format_report(report: Report, name: str = "") -> str:
    """A short text of a report."""
    lines = [
        f"{name}: record {report.record_s:.2f} s, reference {report.reference_s:.2f} s, "
        f"sound from {report.first_sound_s:.3f} s to {report.last_sound_s:.3f} s, "
        f"offset {report.initial_offset_ms:.1f} ms",
        f"  segments {report.segments}, blocks {report.blocks}, matched {report.matched}, "
        f"unmatched {len(report.unmatched)}",
    ]
    for r in report.silent_runs[:30]:
        lines.append(
            f"  {r.kind} at {r.at_s:.3f} s: silent {r.length_ms:.1f} ms, "
            f"content {r.content_ms:+.1f} ms"
        )
    for j in report.jumps[:30]:
        lines.append(f"  {j.kind} at {j.at_s:.3f} s: the record moves by {j.change_ms:+.1f} ms")
    lines.append("  clean" if report.clean else "  NOT clean")
    return "\n".join(lines)
