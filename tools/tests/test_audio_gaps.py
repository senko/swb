"""Tests of the gap finder on synthetic audio (no network)."""

import json
import shutil
import struct
from pathlib import Path

import numpy as np
import pytest

from swbtools.audio_gaps import GapError, audio_gaps, find_gaps, format_report

RATE = 48000


def noise(seconds: float, seed: int = 1) -> np.ndarray:
    """Stereo noise with a slow envelope: no repeats, no silence."""
    n = int(seconds * RATE)
    rng = np.random.default_rng(seed)
    envelope = 0.3 + 0.2 * np.sin(np.arange(n) * 2 * np.pi / (RATE * 1.7))
    return (rng.standard_normal((n, 2)) * envelope[:, None] * 0.5).astype(np.float32)


def silence(seconds: float) -> np.ndarray:
    return np.zeros((int(seconds * RATE), 2), dtype=np.float32)


def seg(ref: np.ndarray, a: float, b: float) -> np.ndarray:
    return ref[int(a * RATE) : int(b * RATE)]


def write_wav(path: Path, samples: np.ndarray) -> None:
    """A 32-bit float stereo WAV file."""
    data = samples.astype("<f4").tobytes()
    fmt = struct.pack("<HHIIHH", 3, 2, RATE, RATE * 8, 8, 32)
    body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data))
    path.write_bytes(b"RIFF" + struct.pack("<I", len(body) + len(data)) + body + data)


def test_a_clean_record_is_clean() -> None:
    ref = noise(12)
    record = np.concatenate([silence(1.3), seg(ref, 0, 10), silence(1.0)])
    report = find_gaps(record, ref)
    assert report.clean, format_report(report)
    assert report.jumps == [] and report.silent_runs == []
    assert report.initial_offset_ms == pytest.approx(1300, abs=0.1)
    assert report.first_sound_s == pytest.approx(1.3, abs=0.001)
    assert report.segments == 1


def test_an_underrun_is_a_silent_run_where_the_content_goes_on() -> None:
    ref = noise(20)
    record = np.concatenate([silence(1.0), seg(ref, 0, 6), silence(0.3), seg(ref, 6, 15)])
    report = find_gaps(record, ref)
    assert report.jumps == []
    assert len(report.silent_runs) == 1
    run = report.silent_runs[0]
    assert run.at_s == pytest.approx(7.0, abs=0.001)
    assert run.length_ms == pytest.approx(300, abs=0.1)
    assert run.content_ms == 0
    assert run.kind == "underrun"


def test_samples_replaced_by_silence_are_a_dropout() -> None:
    """The record has zeros for 12 ms where the stream has sound, and the sound goes on
    at its place (a buffer that did not come, the clock went on)."""
    ref = noise(12)
    record = np.concatenate([silence(0.5), seg(ref, 0, 10)])
    start = int(5.5 * RATE)
    record[start : start + int(0.012 * RATE)] = 0.0
    report = find_gaps(record, ref)
    assert report.jumps == []
    assert len(report.silent_runs) == 1
    run = report.silent_runs[0]
    assert run.at_s == pytest.approx(5.5, abs=0.001)
    assert run.length_ms == pytest.approx(12.0, abs=0.1)
    assert run.content_ms == pytest.approx(-12.0, abs=0.1)
    assert run.kind == "dropout"


def test_skipped_samples_are_a_skip_without_silence() -> None:
    ref = noise(20)
    record = np.concatenate([silence(0.5), seg(ref, 0, 5), seg(ref, 5.2, 12)])
    report = find_gaps(record, ref)
    assert report.silent_runs == []
    assert len(report.jumps) == 1
    jump = report.jumps[0]
    assert jump.kind == "skip"
    assert jump.change_ms == pytest.approx(-200, abs=1)
    assert jump.at_s == pytest.approx(5.5, abs=0.003)  # the change point is exact


def test_repeated_samples_are_a_repeat_without_silence() -> None:
    ref = noise(20)
    record = np.concatenate([silence(0.5), seg(ref, 0, 5), seg(ref, 4.9, 12)])
    report = find_gaps(record, ref)
    assert [j.kind for j in report.jumps] == ["repeat"]
    assert report.jumps[0].change_ms == pytest.approx(100, abs=1)


def test_a_silent_run_that_also_skips_content_says_both() -> None:
    ref = noise(20)
    record = np.concatenate([silence(0.5), seg(ref, 0, 5), silence(0.4), seg(ref, 5.25, 12)])
    run = find_gaps(record, ref).silent_runs[0]
    assert run.length_ms == pytest.approx(400, abs=0.1)
    assert run.content_ms == pytest.approx(-250, abs=1)  # 250 ms of the stream are lost
    assert run.kind == "dropout"


def test_silence_that_the_stream_has_is_not_a_gap() -> None:
    ref = noise(12)
    ref[int(4 * RATE) : int(4.5 * RATE)] = 0.0  # the stream is silent for 0.5 s
    record = np.concatenate([silence(0.7), ref[: 10 * RATE]])
    report = find_gaps(record, ref)
    assert report.silent_runs == []
    assert report.clean, format_report(report)
    assert report.segments == 2


def test_a_gap_longer_than_the_search_radius_is_found() -> None:
    ref = noise(40)
    record = np.concatenate([silence(0.5), seg(ref, 0, 6), silence(5.0), seg(ref, 6, 20)])
    report = find_gaps(record, ref)
    assert [r.kind for r in report.silent_runs] == ["underrun"]
    assert report.silent_runs[0].length_ms == pytest.approx(5000, abs=0.1)


def test_music_that_repeats_its_loops_exactly_gives_the_nearest_alignment() -> None:
    """The reference is a 3 s loop played ten times (electronic music repeats exactly):
    a 1 s underrun is a silent run of 1000 ms where the content goes on, not a jump of
    a loop length."""
    ref = np.tile(noise(3.0), (10, 1))
    record = np.concatenate([silence(0.5), seg(ref, 0, 7), silence(1.0), seg(ref, 7, 16)])
    report = find_gaps(record, ref)
    assert report.jumps == []
    assert [r.kind for r in report.silent_runs] == ["underrun"]
    assert report.silent_runs[0].length_ms == pytest.approx(1000, abs=0.1)
    assert report.initial_offset_ms == pytest.approx(500, abs=0.1)  # the earliest loop


def test_a_stuttering_record_is_a_series_of_underruns() -> None:
    """One second of sound and one of silence, as swb played the live stream."""
    ref = noise(30)
    parts = [silence(0.5)]
    for i in range(6):
        parts += [seg(ref, i, i + 1), silence(1.0)]
    report = find_gaps(np.concatenate(parts), ref)
    assert report.jumps == []
    assert [r.kind for r in report.silent_runs] == ["underrun"] * 5
    assert all(abs(r.length_ms - 1000) < 0.1 for r in report.silent_runs)
    assert report.segments == 6


def test_the_tail_and_the_lead_in_do_not_count() -> None:
    ref = noise(10)
    record = np.concatenate([silence(3.0), seg(ref, 0, 8), silence(4.0)])
    report = find_gaps(record, ref)
    assert report.clean
    assert report.last_sound_s == pytest.approx(11.0, abs=0.01)


def test_a_record_without_sound_is_an_error() -> None:
    with pytest.raises(GapError):
        find_gaps(silence(3.0), noise(3.0))


def test_a_record_that_matches_nothing_is_an_error() -> None:
    with pytest.raises(GapError):
        find_gaps(noise(3.0, seed=7), noise(5.0, seed=8))


def test_unrelated_sound_is_listed_as_unmatched() -> None:
    ref = noise(20)
    other = noise(1.0, seed=99)
    record = np.concatenate(
        [silence(0.5), seg(ref, 0, 4), silence(0.1), other, silence(0.1), seg(ref, 5, 12)]
    )
    report = find_gaps(record, ref)
    assert report.unmatched == [pytest.approx(4.6, abs=0.01)]
    assert not report.clean


@pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="ffmpeg is not installed")
def test_audio_gaps_reads_the_wav_and_decodes_the_reference_file(tmp_path: Path) -> None:
    ref = noise(8)
    reference = tmp_path / "ref.wav"
    write_wav(reference, ref)
    record = tmp_path / "record.wav"
    write_wav(record, np.concatenate([silence(0.4), seg(ref, 0, 3), silence(0.1), seg(ref, 3, 7)]))
    report = audio_gaps(record, reference)
    assert [r.kind for r in report.silent_runs] == ["underrun"]
    assert report.silent_runs[0].length_ms == pytest.approx(100, abs=0.1)
    assert audio_gaps(record, reference, repeat=2).silent_runs  # the repeat only lengthens it


def test_as_dict_is_json_ready() -> None:
    ref = noise(12)
    record = np.concatenate([silence(1.0), seg(ref, 0, 4), silence(0.2), seg(ref, 4, 9)])
    data = find_gaps(record, ref).as_dict()
    assert json.loads(json.dumps(data))["silent"][0]["kind"] == "underrun"
    assert data["clean"] is False
    assert data["silent_longest_ms"] == pytest.approx(200, abs=0.1)
