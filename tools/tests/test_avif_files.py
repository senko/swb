"""Tests of the AVIF container writer and reader (`swbtools.avif_files`, ADR 0055)."""

import struct
from pathlib import Path

from swbtools import avif_files as af

DATA = Path(__file__).resolve().parents[2] / "crates/paint/tests/data/avif"


def test_a_file_survives_a_read_and_a_write(tmp_path: Path) -> None:
    items, refs = af.read_items(DATA / "8bit-444-full-601.avif")
    path = tmp_path / "again.avif"
    path.write_bytes(af.build(items, 1, refs))
    again, _ = af.read_items(path)
    assert [i.data for i in again] == [i.data for i in items]
    assert [i.kind for i in again] == [b"av01"]
    assert [i.props for i in again] == [i.props for i in items]


def test_alpha_references_survive(tmp_path: Path) -> None:
    items, refs = af.read_items(DATA / "12bit-420-alpha.avif")
    assert (b"auxl", 2, [1]) in refs
    path = tmp_path / "alpha.avif"
    path.write_bytes(af.build(items, 1, refs))
    again, refs_again = af.read_items(path)
    assert refs_again == refs
    assert len(again) == 2


def test_extents_can_lie(tmp_path: Path) -> None:
    items, _ = af.read_items(DATA / "8bit-444-full-601.avif")
    data = af.build(items, 1, extents={1: (0xFFFFFFFF, 7)})
    assert struct.pack(">II", 0xFFFFFFFF, 7) in data


def test_transformative_properties_are_essential(tmp_path: Path) -> None:
    items, _ = af.read_items(DATA / "8bit-444-full-601.avif")
    items[0].props.append(af.irot(1))
    data = af.build(items, 1)
    ipma = data.index(b"ipma")
    # item_ID 1, then the associations: av1C and irot with the essential bit.
    body = data[ipma + 12 :]
    count = body[2]
    indexes = body[3 : 3 + count]
    assert sum(1 for i in indexes if i & 0x80) == 2
