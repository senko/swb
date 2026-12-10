"""Makes the container variants of the AVIF test files and the probe cases that read all of
them in Chromium (ADR 0055; docs/testing.md, "AVIF images (M20 step 4a)").

    uv run --project tools python tools/make_avif_cases.py

The files that encoders made are in `crates/paint/tests/data/avif/`: the names with a
bit depth first (`8bit-420-limited-709.avif`), `blocks-*` and `grid-tile-*`. The script
writes the variants next to them (`variant-*`: transformations, a grid, alpha with
`prem`, the brand `avis`, malformed files whose answer Chromium decides) around the AV1
data of the bases, and `tools/probes/avif-images.json`: one case per file, which draws
the file (as a `data:` URL) on a canvas and returns its pixels. For the answers
(`crates/paint/tests/data/avif-chromium.json`), run `swbtools probe --json --compact
tools/probes/avif-images.json > out/avif-chromium.json`, then

    uv run --project tools python tools/make_avif_cases.py answers out/avif-chromium.json \\
        crates/paint/tests/data/avif-chromium.json
"""

import base64
import json
import struct
import sys
from pathlib import Path

from swbtools import avif_files as af

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "crates/paint/tests/data/avif"
PROBE = ROOT / "tools/probes/avif-images.json"
SELECTION = ROOT / "tools/probes/avif-selection.json"

BASE = "8bit-444-full-601.avif"
"""The source of the transformation variants: 47 x 33, four colored rectangles, a circle and
a bar, so that every rotation and mirror is visible."""


def one_item(name: str) -> af.Item:
    """The color item of a file with one image."""
    items, _ = af.read_items(DATA / name)
    return items[0]


def transformed(*props: bytes) -> bytes:
    """The base image with extra properties, in this order, after its own."""
    item = one_item(BASE)
    item.props = [*item.props, *props]
    return af.build([item], 1)


def grid(tile_props: list[bytes] | None = None, width: int = 120, height: int = 100) -> bytes:
    """A 2 x 2 grid of the four tiles `grid-tile-N.avif` (64 x 64 each: Chromium decodes no
    grid of smaller tiles), cut to the size."""
    items = []
    for i in range(4):
        tile = one_item(f"grid-tile-{i}.avif")
        tile.id = 2 + i
        items.append(tile)
    grid_item = af.Item(1, b"grid", af.grid_payload(2, 2, width, height), [af.ispe(width, height)])
    grid_item.props += tile_props or []
    return af.build([grid_item, *items], 1, [(b"dimg", 1, [2, 3, 4, 5])])


def with_colr(name: str, matrix: int, full_range: bool) -> bytes:
    """A file with the `colr` (nclx) property of the item replaced: the primaries and the
    transfer of BT.709 (1 and 13 unspecified as the encoder wrote them), `matrix`, and the
    range flag. The AV1 sequence header keeps its own matrix and range."""
    item = one_item(name)
    nclx = af.box(b"colr", b"nclx" + struct.pack(">HHHB", 1, 2, matrix, 0x80 if full_range else 0))
    item.props = [nclx if p[4:8] == b"colr" else p for p in item.props]
    return af.build([item], 1)


def grid_outside() -> bytes:
    """A 2 x 1 grid of 64 x 64 tiles whose output is 64 x 64: the second tile lies outside."""
    items = []
    for i in range(2):
        tile = one_item(f"grid-tile-{i}.avif")
        tile.id = 2 + i
        items.append(tile)
    grid_item = af.Item(1, b"grid", af.grid_payload(1, 2, 64, 64), [af.ispe(64, 64)])
    return af.build([grid_item, *items], 1, [(b"dimg", 1, [2, 3])])


def variants() -> dict[str, bytes]:
    """The variant files by name."""
    out = {
        "variant-irot-1.avif": transformed(af.irot(1)),
        "variant-irot-2.avif": transformed(af.irot(2)),
        "variant-irot-3.avif": transformed(af.irot(3)),
        "variant-imir-0.avif": transformed(af.imir(0)),
        "variant-imir-1.avif": transformed(af.imir(1)),
        "variant-clap-center.avif": transformed(af.clap((29, 1), (21, 1), (0, 1), (0, 1))),
        "variant-clap-offset.avif": transformed(af.clap((29, 1), (21, 1), (-5, 1), (3, 1))),
        "variant-clap-fraction.avif": transformed(af.clap((58, 2), (42, 2), (10, 2), (0, 1))),
        "variant-clap-half-pixel.avif": transformed(af.clap((30, 1), (20, 1), (0, 1), (0, 1))),
        "variant-clap-outside.avif": transformed(af.clap((60, 1), (20, 1), (0, 1), (0, 1))),
        "variant-irot-1-imir-0.avif": transformed(af.irot(1), af.imir(0)),
        "variant-imir-0-irot-1.avif": transformed(af.imir(0), af.irot(1)),
        "variant-clap-irot-1.avif": transformed(
            af.clap((29, 1), (21, 1), (-5, 1), (3, 1)), af.irot(1)
        ),
        "variant-irot-1-clap.avif": transformed(
            af.irot(1), af.clap((21, 1), (29, 1), (0, 1), (0, 1))
        ),
        "variant-grid-2x2.avif": grid(),
        "variant-grid-2x2-irot-1.avif": grid([af.irot(1)]),
        "variant-grid-exact.avif": grid(width=128, height=128),
        "variant-grid-too-large.avif": grid(width=140, height=128),
    }
    # `colr` disagrees with the AV1 sequence header (limited, BT.709 there).
    limited = "8bit-420-limited-709.avif"
    out["variant-colr-full-seq-limited.avif"] = with_colr(limited, 1, True)
    out["variant-colr-matrix-601-seq-709.avif"] = with_colr(limited, 6, False)
    # ... and the other way (full range, BT.601 there).
    full = "8bit-420-full-601.avif"
    out["variant-colr-limited-seq-full.avif"] = with_colr(full, 6, False)
    out["variant-colr-matrix-709-seq-601.avif"] = with_colr(full, 1, True)
    # The identity matrix with a 4:2:0 picture.
    out["variant-identity-420.avif"] = with_colr(limited, 0, False)
    out["variant-identity-420-full.avif"] = with_colr(full, 0, True)
    out["variant-grid-tile-outside.avif"] = grid_outside()
    # The same image with the brand `avis` as the major brand.
    item = one_item(BASE)
    out["variant-brand-avis.avif"] = af.build(
        [item], 1, brands=(b"avis", b"avif", b"mif1", b"miaf")
    )
    # An alpha image whose color is premultiplied (a `prem` reference).
    items, refs = af.read_items(DATA / "12bit-420-alpha.avif")
    out["variant-alpha-prem.avif"] = af.build(items, 1, [*refs, (b"prem", 1, [2])])
    # The size of `ispe` is not the size of the AV1 image.
    item = one_item(BASE)
    item.props = [af.ispe(40, 30) if p[4:8] == b"ispe" else p for p in item.props]
    out["variant-ispe-mismatch.avif"] = af.build([item], 1)
    # No `pitm`: the first item is used or the file is refused.
    item = one_item(BASE)
    data = af.build([item], 1)
    start = data.index(b"pitm") - 4
    pitm = struct.unpack(">I", data[start : start + 4])[0]
    out["variant-no-pitm.avif"] = (
        data[:start] + af.box(b"free", bytes(pitm - 8)) + data[start + pitm :]
    )
    return out


def probe_case(name: str, data: bytes) -> dict:
    """A case that decodes `data` in the page and returns the size and the RGBA bytes."""
    text = base64.b64encode(data).decode()
    script = (
        "window.R=new Promise(res=>{const i=new Image();i.onload=()=>{"
        "const c=document.createElement('canvas');c.width=i.naturalWidth;c.height=i.naturalHeight;"
        "const x=c.getContext('2d');x.drawImage(i,0,0);"
        "const d=x.getImageData(0,0,c.width,c.height).data;let s='';"
        "for(let k=0;k<d.length;k++)s+=(d[k]<16?'0':'')+d[k].toString(16);"
        "res({w:c.width,h:c.height,d:s})};i.onerror=()=>res('error');"
        f"i.src='data:image/avif;base64,{text}'}});"
    )
    return {
        "name": name.removesuffix(".avif"),
        "html": f"<!DOCTYPE html><script>{script}</script>",
        "measure": [{"js": "R"}],
        "javascript": True,
    }


BLUE_PNG = (
    "iVBORw0KGgoAAAANSUhEUgAAAC8AAAAhAQMAAABz42CfAAAAIGNIUk0AAHomAACAhAAA+gAAAIDoAAB1MAAA6mAAAD"
    "qYAAAXcJy6UTwAAAAGUExURQAA/////3vcmSwAAAABYktHRAH/Ai3eAAAAB3RJTUUH6gwKDSEGvGK8pAAAAAxJREFUCN"
    "djYBgRAAAA5wABuToYSQAAACV0RVh0ZGF0ZTpjcmVhdGUAMjAyNi0xMi0xMFQxMzozMzowNiswMDowMNnYrwYAAAAl"
    "dEVYdGRhdGU6bW9kaWZ5ADIwMjYtMTItMTBUMTM6MzM6MDYrMDA6MDCohRe6AAAAKHRFWHRkYXRlOnRpbWVzdGFtcA"
    "AyMDI2LTEyLTEwVDEzOjMzOjA2KzAwOjAw/5A2ZQAAAABJRU5ErkJggg=="
)
"""A 47 x 33 blue PNG (`magick -size 47x33 xc:'#0000ff'`): what a page shows when it does
not take the AVIF source."""


def selection_cases() -> dict:
    """The cases of `tools/probes/avif-selection.json`: the `Accept` header of an image
    request, and the selection of AVIF by `<picture>` and `image-set()`."""
    avif = "data:image/avif;base64," + base64.b64encode((DATA / BASE).read_bytes()).decode()
    png = "data:image/png;base64," + BLUE_PNG
    # The top left pixel of the AVIF is red, the PNG is blue everywhere.
    return {
        "viewport": [400, 300],
        "cases": [
            {
                "name": "accept-header-of-an-image",
                "html": "<!DOCTYPE html><img src=a.png>",
                "resources": {"a.png": {"text": "x", "content_type": "image/png"}},
                "measure": [
                    {
                        "js": "fetch('__log').then(r=>r.json())"
                        ".then(l=>l.filter(e=>e.path=='a.png').map(e=>e.headers.accept))"
                    }
                ],
                "javascript": True,
            },
            {
                "name": "picture-source-type-avif",
                "html": (
                    "<!DOCTYPE html><picture><source type='image/avif' "
                    f"srcset='{avif}'><img id=i src='{png}'></picture>"
                ),
                "measure": [
                    {
                        "js": "new Promise(r=>{const i=document.getElementById('i');"
                        "const f=()=>r({src:i.currentSrc.slice(0,15),w:i.naturalWidth});"
                        "i.complete?f():i.onload=f})"
                    },
                    {"pixels": "#i", "points": [[2, 2], [30, 25]]},
                ],
                "javascript": True,
            },
            {
                "name": "image-set-type-avif",
                "html": (
                    "<!DOCTYPE html><style>body{margin:0;background:#fff}"
                    "#a{width:47px;height:33px;background-image:image-set("
                    f"url({avif}) type('image/avif') 1x, url({png}) type('image/png') 1x)}}"
                    "</style><div id=a></div>"
                ),
                "measure": [{"pixels": "#a", "points": [[2, 2], [30, 25]]}],
            },
            {
                # swb ignores `type()` (it takes the first 1x candidate): this case differs.
                "name": "image-set-type-unsupported-first",
                "html": (
                    "<!DOCTYPE html><style>body{margin:0;background:#fff}"
                    "#b{width:47px;height:33px;background-image:image-set("
                    f"url({png}) type('image/jxl') 1x, url({avif}) 1x)}}"
                    "</style><div id=b></div>"
                ),
                "measure": [{"pixels": "#b", "points": [[2, 2], [30, 25]]}],
            },
        ],
    }


def run_length(rgba_hex: str) -> str:
    """The pixels as `rrggbbaa` words, a run of equal words as `word*count`."""
    words = [rgba_hex[i : i + 8] for i in range(0, len(rgba_hex), 8)]
    out = []
    i = 0
    while i < len(words):
        n = 1
        while i + n < len(words) and words[i + n] == words[i]:
            n += 1
        out.append(words[i] if n == 1 else f"{words[i]}*{n}")
        i += n
    return " ".join(out)


def answers(source: Path, target: Path) -> None:
    """Writes Chromium's answers (the output of `swbtools probe --json --compact`) as
    `{name: {"w", "h", "d"} or "error"}`, the pixels run-length coded."""
    out = {}
    for case in json.loads(source.read_text())["cases"]:
        value = case["results"][0]["value"]
        out[case["name"]] = (
            {"w": value["w"], "h": value["h"], "d": run_length(value["d"])}
            if isinstance(value, dict)
            else value
        )
    target.write_text(json.dumps(out, separators=(",", ":")) + "\n")


def main() -> None:
    """Writes the variants and the probe file; with `answers SOURCE TARGET`, the answers
    file."""
    if sys.argv[1:2] == ["answers"]:
        answers(Path(sys.argv[2]), Path(sys.argv[3]))
        return
    for name, data in variants().items():
        (DATA / name).write_bytes(data)
    cases = [probe_case(p.name, p.read_bytes()) for p in sorted(DATA.glob("*.avif"))]
    cases = [c for c in cases if not c["name"].startswith("grid-tile-")]
    PROBE.write_text(json.dumps({"viewport": [400, 300], "cases": cases}, indent=1) + "\n")
    SELECTION.write_text(json.dumps(selection_cases(), indent=1) + "\n")


if __name__ == "__main__":
    main()
