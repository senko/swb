"""AVIF images (M20 step 4a, ADR 0055): truncated, huge and malformed files. swb refuses an
image of more than 16,384 px per side or 16 Mi pixels (4096 x 4096: the decode of detailed
content costs 0.37 s per megapixel on the page thread) from its container, before the AV1
decoder allocates anything; the AV1 frame must not be larger than `ispe` says; a grid has
at most 1,024 tiles, its tiles' pixels count against a budget (one for the color image, one
for the alpha image) and a tile that starts outside the output is never decoded; an item
with more than one AV1 frame never reaches the decoder; box sizes, counts and
offsets are checked against the file; boxes are not read recursively. The cases are built
from the AV1 data of the test files in `crates/paint/tests/data/` (`swbtools.avif_files`).
Each page shows its files with `<img>`; the file that it should have decoded is a
reference (`ok.avif`)."""

import struct

from swbtools import avif_files as af
from swbtools.hostile_cases.core import Page, case, doc
from swbtools.paths import repo_root

DATA = "crates/paint/tests/data"


def read(name: str) -> bytes:
    """A file of the test data."""
    return (repo_root() / DATA / name).read_bytes()


def items(name: str) -> tuple[list[af.Item], list[tuple[bytes, int, list[int]]]]:
    """The items and references of a test file."""
    return af.read_items(repo_root() / DATA / name)


def page(files: dict[str, bytes]) -> Page:
    """A page that shows each file as an image (and a good one for reference)."""
    shown = {"ok.avif": read("avif/8bit-420-limited-709.avif"), **files}
    body = "".join(f"<img src='{name}' width=47 height=33>" for name in shown)
    return Page(doc(body), shown)


def with_ispe(name: str, width: int, height: int) -> bytes:
    """The single image of a test file with another `ispe`."""
    (item, *_), _ = items(name)
    item.props = [af.ispe(width, height) if p[4:8] == b"ispe" else p for p in item.props]
    return af.build([item], 1)


@case(
    "AVIF files cut at 50 places along their length (every prefix of a file is a broken image)",
    expect_log="AVIF",
)
def avif_truncated() -> Page:
    data = read("avif/12bit-420-alpha.avif")
    files = {f"cut{n}.avif": data[: len(data) * n // 50] for n in range(1, 50)}
    return page(files)


@case(
    "AVIF with ispe of 65535 x 65535 and of 16385 x 1 (limit 16,384 px per side, 64 Mi pixels), "
    "before the decoder allocates anything",
    expect_log="image too large",
)
def avif_ispe_huge() -> Page:
    return page(
        {
            "huge.avif": with_ispe("avif/8bit-444-full-601.avif", 65535, 65535),
            "wide.avif": with_ispe("avif/8bit-444-full-601.avif", 16385, 1),
            "zero.avif": with_ispe("avif/8bit-444-full-601.avif", 0, 0),
        }
    )


@case(
    "AVIF with ispe of 1 x 1 around an 8192 x 8192 AV1 frame (the decoder refuses a frame "
    "larger than ispe), and the 8192 x 8192 image itself (64 Mi pixels: over the 16 Mi pixels "
    "of AVIF, refused from the container)",
    expect_log=("AV1 decoder", "image too large"),
)
def avif_small_ispe_large_frame() -> Page:
    big = "avif-hostile/flat-8192x8192.avif"
    return page({"lie.avif": with_ispe(big, 1, 1), "big.avif": read(big)})


@case(
    "AVIF with a box size larger than the file, a box smaller than its header, and a "
    "64-bit size of 2^64 - 1",
    expect_log="invalid AVIF file",
)
def avif_bad_box_sizes() -> Page:
    data = read("avif/8bit-444-full-601.avif")
    meta = data.index(b"meta") - 4
    larger = data[:meta] + struct.pack(">I", 0x7FFFFFFF) + data[meta + 4 :]
    smaller = data[:meta] + struct.pack(">I", 3) + data[meta + 4 :]
    huge64 = data[:meta] + struct.pack(">I4sQ", 1, b"meta", 2**64 - 1) + data[meta + 8 :]
    return page({"larger.avif": larger, "smaller.avif": smaller, "huge64.avif": huge64})


@case(
    "AVIF grids of 32 x 32 and 255 x 255 tiles (limit 1,024 tiles) and one of 2 x 2 tiles that "
    "refer to 1,000 more (the item references must match the grid)",
    time_limit_s=30,
    expect_log="grid",
)
def avif_grid_many_tiles() -> Page:
    (tile, *_), _ = items("avif/grid-tile-0.avif")
    tile.id = 2

    def grid(rows: int, columns: int, refs: int) -> bytes:
        payload = af.grid_payload(rows, columns, 64 * columns, 64 * rows)
        grid_item = af.Item(1, b"grid", payload, [af.ispe(64 * columns, 64 * rows)])
        return af.build([grid_item, tile], 1, [(b"dimg", 1, [2] * refs)])

    return page(
        {
            "g32.avif": grid(32, 32, 1024),
            "g255.avif": grid(255, 255, 255 * 255),
            "g2.avif": grid(2, 2, 1004),
        }
    )


@case(
    "AVIF with boxes nested 100,000 deep inside unknown boxes and inside meta (the parser reads "
    "a fixed set of levels and never recurses)",
)
def avif_deep_nesting() -> Page:
    deep = af.box(b"free")
    for _ in range(100_000):
        deep = af.box(b"free", deep)
    data = read("avif/8bit-444-full-601.avif")
    ok = data.index(b"mdat") - 4
    in_top = data[:ok] + deep + data[ok:]
    # The same inside `meta`: a new first child and a new last property.
    (item, *_), _ = items("avif/8bit-444-full-601.avif")
    item.props.append(af.box(b"zzzz", deep))
    in_property = af.build([item], 1)
    return page({"top.avif": in_top, "property.avif": in_property})


@case(
    "AVIF whose alpha image has another size than the color image, one whose alpha item is the "
    "primary item, and one that refers to itself as its alpha image",
    expect_log="alpha image has another size",
)
def avif_alpha_other_size() -> Page:
    its, refs = items("avif/12bit-420-alpha.avif")
    other = []
    for item in its:
        copy = af.Item(item.id, item.kind, item.data, list(item.props))
        if item.id == 2:
            copy.props = [af.ispe(20, 20) if p[4:8] == b"ispe" else p for p in copy.props]
        other.append(copy)
    swapped = af.build(its, 2, refs)
    selfref = af.build(its, 1, [*refs, (b"auxl", 1, [1])])
    return page(
        {
            "other.avif": af.build(other, 1, refs),
            "swapped.avif": swapped,
            "selfref.avif": selfref,
        }
    )


@case(
    "AVIF with iloc extents past the end of the file, with an offset of 2^32 - 1 and a length "
    "of 2^32 - 1, with a length that reaches the end, and an item without data",
    expect_log="extent",
)
def avif_iloc_extents() -> Page:
    (item, *_), _ = items("avif/8bit-444-full-601.avif")
    size = len(item.data)
    files = {
        "past.avif": af.build([item], 1, extents={1: (10**6, size)}),
        "max.avif": af.build([item], 1, extents={1: (0xFFFFFFFF, 0xFFFFFFFF)}),
        "length.avif": af.build([item], 1, extents={1: (0, 0xFFFFFFFF)}),
        "toend.avif": af.build([item], 1, extents={1: (100, 0)}),
        "empty.avif": af.build([af.Item(1, b"av01", b"", item.props)], 1),
    }
    return page(files)


@case(
    "AVIF with 20 bytes of the AV1 data damaged in 100 files (the decoder must end each with an "
    "error or a picture)",
    time_limit_s=20,
)
def avif_damaged_av1() -> Page:
    (item, *_), _ = items("avif/8bit-420-limited-709.avif")
    files = {}
    seed = 12345
    for n in range(100):
        data = bytearray(item.data)
        for _ in range(20):
            seed = (seed * 6364136223846793005 + 1442695040888963407) % 2**64
            data[(seed >> 33) % len(data)] = (seed >> 20) & 0xFF
        files[f"d{n}.avif"] = af.build([af.Item(1, b"av01", bytes(data), item.props)], 1)
    return page(files)


@case(
    "AVIF 1 x 2 grid of two 4096 x 4096 tiles whose output is 4096 x 4096: the second tile "
    "starts outside the output, so the file is refused before any tile decodes (the decode "
    "of one such tile takes 0.1 s even when flat, 8 s when detailed)",
    expect_log="a grid tile lies outside the image",
)
def avif_grid_tile_outside() -> Page:
    (tile, *_), _ = items("avif-hostile/flat-4096x4096.avif")
    tiles = []
    for i in range(2):
        copy = af.Item(2 + i, tile.kind, tile.data, list(tile.props))
        tiles.append(copy)
    grid = af.Item(1, b"grid", af.grid_payload(1, 2, 4096, 4096), [af.ispe(4096, 4096)])
    return page({"outside.avif": af.build([grid, *tiles], 1, [(b"dimg", 1, [2, 3])])})


@case(
    "AVIF items with two AV1 frames (one is shown, the decoder would decode both), with a "
    "frame header and a frame, and with a tile list OBU: refused before the decoder sees them",
    expect_log="more than one frame",
)
def avif_two_frames() -> Page:
    (item, *_), _ = items("avif/8bit-420-limited-709.avif")

    def with_data(data: bytes) -> bytes:
        return af.build([af.Item(1, b"av01", data, item.props)], 1)

    tile_list = bytes([8 << 3 | 0x02, 1, 0])
    return page(
        {
            "two.avif": with_data(item.data + item.data),
            "many.avif": with_data(item.data * 50),
            "tile-list.avif": with_data(tile_list + item.data),
        }
    )
