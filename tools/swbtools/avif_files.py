"""Reads and writes AVIF containers (ISO/IEC 14496-12 boxes, HEIF items) for the tests of
swb's AVIF decoder (ADR 0055).

`read_items` takes the items of a file that an encoder made (their types, properties and
data); `build` writes a file from items. The AV1 data is never changed: the tests make
variants of the container (transformations, grids, alpha images, malformed files) around
the data of real encoder output. See docs/testing.md, "AVIF images (M20 step 4a)".
"""

import struct
from dataclasses import dataclass, field
from pathlib import Path


def box(kind: bytes, payload: bytes = b"") -> bytes:
    """A box: the 32-bit size, the type and the payload."""
    return struct.pack(">I", len(payload) + 8) + kind + payload


def full_box(kind: bytes, version: int, payload: bytes = b"", flags: int = 0) -> bytes:
    """A full box: a box that starts with a version and 24 bits of flags."""
    return box(kind, struct.pack(">I", version << 24 | flags) + payload)


def ispe(width: int, height: int) -> bytes:
    """The property `ispe` (image spatial extents)."""
    return full_box(b"ispe", 0, struct.pack(">II", width, height))


def irot(quarter_turns: int) -> bytes:
    """The property `irot` (rotation, anticlockwise)."""
    return box(b"irot", bytes([quarter_turns]))


def imir(axis: int) -> bytes:
    """The property `imir` (Chromium reverses the rows for 0 and the columns for 1)."""
    return box(b"imir", bytes([axis]))


def clap(
    width: tuple[int, int], height: tuple[int, int], x: tuple[int, int], y: tuple[int, int]
) -> bytes:
    """The property `clap` (clean aperture): four fractions (numerator, denominator); the
    offsets are signed."""
    values = struct.pack(">II", *width) + struct.pack(">II", *height)
    values += struct.pack(">iIiI", x[0], x[1], y[0], y[1])
    return box(b"clap", values)


def auxc(urn: str) -> bytes:
    """The property `auxC` (the type of an auxiliary image)."""
    return full_box(b"auxC", 0, urn.encode() + b"\0")


ALPHA_URN = "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"


def grid_payload(rows: int, columns: int, width: int, height: int) -> bytes:
    """The data of a `grid` item with 16-bit sizes (ISO/IEC 23008-12 section 6.6.2.3)."""
    return struct.pack(">BBBBHH", 0, 0, rows - 1, columns - 1, width, height)


ESSENTIAL = (b"av1C", b"irot", b"imir", b"clap")
"""The properties that `build` marks as essential, as encoders do."""


@dataclass
class Item:
    """An item of the file: its type, data and properties (raw property boxes, in the order
    of their association)."""

    id: int
    kind: bytes
    data: bytes
    props: list[bytes] = field(default_factory=list)
    hidden: bool = False
    """Set the flag `hidden` of the item entry (not an image of its own: a tile)."""


def _children(data: bytes) -> list[tuple[bytes, bytes]]:
    """The (type, payload) of the boxes in `data` (plain boxes of a well-formed file)."""
    out = []
    at = 0
    while at + 8 <= len(data):
        size, kind = struct.unpack(">I4s", data[at : at + 8])
        size = size or len(data) - at
        out.append((kind, data[at + 8 : at + size]))
        at += size
    return out


def read_items(path: Path) -> tuple[list[Item], list[tuple[bytes, int, list[int]]]]:
    """The items of an encoder's file and its item references (type, from, to)."""
    data = path.read_bytes()
    meta = dict(_children(data))[b"meta"][4:]
    parts = dict(_children(meta))
    kinds = {}
    for kind, payload in _children(parts[b"iinf"][6:]):
        if kind == b"infe":
            item_id, _, item_type = struct.unpack(">HH4s", payload[4:12])
            kinds[item_id] = item_type
    # iloc version 0 or 1 with 4-byte or 0-byte fields, one extent per item.
    iloc = parts[b"iloc"]
    version = iloc[0]
    offset_size, length_size = iloc[4] >> 4, iloc[4] & 15
    base_size = iloc[5] >> 4
    count = struct.unpack(">H", iloc[6:8])[0]
    at = 8
    ranges = {}
    for _ in range(count):
        item_id = struct.unpack(">H", iloc[at : at + 2])[0]
        at += 2 + (2 if version else 0) + 2
        base = int.from_bytes(iloc[at : at + base_size], "big")
        at += base_size
        extents = struct.unpack(">H", iloc[at : at + 2])[0]
        at += 2
        assert extents == 1, "one extent per item"
        offset = base + int.from_bytes(iloc[at : at + offset_size], "big")
        at += offset_size
        length = int.from_bytes(iloc[at : at + length_size], "big")
        at += length_size
        ranges[item_id] = data[offset : offset + length] if length else data[offset:]
    iprp = dict(_children(parts[b"iprp"]))
    properties = [kind_payload for kind_payload in _children(iprp[b"ipco"])]
    ipma = iprp[b"ipma"]
    wide = ipma[3] & 1
    associations = {}
    at = 8
    for _ in range(struct.unpack(">I", ipma[4:8])[0]):
        item_id = struct.unpack(">H", ipma[at : at + 2])[0]
        n = ipma[at + 2]
        at += 3
        indexes = []
        for _ in range(n):
            if wide:
                indexes.append(struct.unpack(">H", ipma[at : at + 2])[0] & 0x7FFF)
                at += 2
            else:
                indexes.append(ipma[at] & 0x7F)
                at += 1
        associations[item_id] = indexes
    items = []
    for item_id, kind in kinds.items():
        props = [box(*properties[i - 1]) for i in associations.get(item_id, []) if i]
        items.append(Item(item_id, kind, ranges[item_id], props))
    refs = []
    if b"iref" in parts:
        for kind, payload in _children(parts[b"iref"][4:]):
            from_id, n = struct.unpack(">HH", payload[:4])
            refs.append((kind, from_id, list(struct.unpack(f">{n}H", payload[4 : 4 + 2 * n]))))
    return items, refs


def build(
    items: list[Item],
    primary: int,
    refs: list[tuple[bytes, int, list[int]]] = (),
    brands: tuple[bytes, ...] = (b"avif", b"mif1", b"miaf"),
    extents: dict[int, tuple[int, int]] | None = None,
) -> bytes:
    """A file with `items` (the first brand is the major brand). The data of the items is
    in one `mdat` box, in the order of the items. `extents` gives the (offset, length) that
    `iloc` states for an item ID instead of the true ones (a malformed file)."""
    ftyp = box(b"ftyp", brands[0] + bytes(4) + b"".join(brands))
    hdlr = full_box(b"hdlr", 0, bytes(4) + b"pict" + bytes(12) + b"\0")
    pitm = full_box(b"pitm", 0, struct.pack(">H", primary))
    infes = b"".join(
        full_box(
            b"infe",
            2,
            struct.pack(">HH4s", item.id, 0, item.kind) + b"\0",
            flags=1 if item.hidden else 0,
        )
        for item in items
    )
    iinf = full_box(b"iinf", 0, struct.pack(">H", len(items)) + infes)
    ref_boxes = b"".join(
        box(kind, struct.pack(">HH", from_id, len(to)) + struct.pack(f">{len(to)}H", *to))
        for kind, from_id, to in refs
    )
    iref = full_box(b"iref", 0, ref_boxes) if refs else b""
    unique: list[bytes] = []
    for item in items:
        for prop in item.props:
            if prop not in unique:
                unique.append(prop)
    ipco = box(b"ipco", b"".join(unique))
    entries = b""
    for item in items:
        indexes = bytes(
            unique.index(p) + 1 | (0x80 if p[4:8] in ESSENTIAL else 0) for p in item.props
        )
        entries += struct.pack(">HB", item.id, len(indexes)) + indexes
    ipma = full_box(b"ipma", 0, struct.pack(">I", len(items)) + entries)
    iprp = box(b"iprp", ipco + ipma)

    def iloc(mdat_start: int) -> bytes:
        body = bytes([0x44, 0x00]) + struct.pack(">H", len(items))
        at = mdat_start
        for item in items:
            offset, length = (extents or {}).get(item.id, (at, len(item.data)))
            body += struct.pack(">HHH", item.id, 0, 1) + struct.pack(">II", offset, length)
            at += len(item.data)
        return full_box(b"iloc", 0, body)

    meta_size = len(ftyp) + 12 + len(hdlr) + len(pitm) + len(iloc(0)) + len(iinf) + len(iref)
    meta_size += len(iprp)
    mdat_start = meta_size + 8
    meta = full_box(b"meta", 0, hdlr + pitm + iloc(mdat_start) + iinf + iref + iprp)
    mdat = box(b"mdat", b"".join(item.data for item in items))
    return ftyp + meta + mdat
