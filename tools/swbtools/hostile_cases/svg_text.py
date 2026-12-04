"""SVG text and stroke dashes in inline SVG (ADR 0050)."""

from swbtools.hostile_cases.core import Page, case, doc, nest

# --- SVG text (ADR 0050) -----------------------------------------------------


@case(
    "inline SVG: 100,000 <text> elements, past the limit of 50,000 shapes per document "
    "(ADR 0023, ADR 0050)",
    expect_log="shapes in the document",
)
def svg_text_many_elements() -> Page:
    texts = "".join(
        f"<text x={i % 900} y={20 + i % 700} font-size=9>a</text>" for i in range(100_000)
    )
    return Page(doc(f"<svg width=1000 height=800>{texts}</svg>"))


@case(
    "inline SVG: one <text> of 400,000 characters, past the limit of 50,000 characters of text "
    "per document (ADR 0050)",
    expect_log="characters of text in the document",
)
def svg_text_very_long() -> Page:
    words = "lorem ipsum dolor sit amet " * 15_000
    return Page(
        doc(f"<svg width=1000 height=800><text x=10 y=40 font-size=12>{words}</text></svg>")
    )


@case(
    "inline SVG: text with font sizes of 1e9, 1e30 and 16384 px, filled and stroked, in a "
    "transformed and clipped <svg> (ADR 0050)"
)
def svg_text_huge_font_sizes() -> Page:
    sizes = ["1e9", "1e30", "16384", "100000", "1e-30", "0", "3e38"]
    texts = "".join(
        f"<text x={i * 10} y=400 font-size={size} stroke=red stroke-width=3 "
        "stroke-dasharray='5 3' text-anchor=middle dominant-baseline=middle>Wg</text>"
        for i, size in enumerate(sizes)
    )
    svg = (
        "<svg width=1000 height=800 viewBox='0 0 100 100'>"
        f"<g transform='rotate(20 50 50)'>{texts}</g></svg>"
    )
    return Page(doc(svg))


@case(
    "inline SVG: <text> with position lists of 10,000 entries (the limit) and 12,000 characters, "
    "and 3,000 <tspan> elements with their own lists (ADR 0050)"
)
def svg_text_position_lists() -> Page:
    xs = " ".join(str(i % 900) for i in range(20_000))
    ys = " ".join(str(10 + i % 700) for i in range(10_000))
    text = (
        f"<text x='{xs}' y='{ys}' dx='1 2 3' dy='1 2 3' font-size=10>"
        + "abcdefghij" * 1_200
        + "</text>"
    )
    spans = (
        "<text x=5 y=50 font-size=10>"
        + "".join(f"<tspan x='1 2 3' dy='{i % 5}'>t{i}</tspan>" for i in range(3_000))
        + "</text>"
    )
    return Page(doc(f"<svg width=1000 height=800>{text}{spans}</svg>"))


@case(
    "inline SVG: <tspan> elements nested 400 deep, past the limit of 32 (ADR 0050)",
)
def svg_text_deep_tspans() -> Page:
    inner = nest("<tspan fill=red>", "</tspan>", 400, "deep")
    return Page(doc(f"<svg width=300 height=100><text x=10 y=50>before {inner} after</text></svg>"))


@case(
    "inline SVG: stroked text and lines of 1e6 px with dashes of 0.0001 px, past the limit of "
    "100,000 dashes per stroke (ADR 0023, ADR 0050)",
    expect_log="too many dashes",
)
def svg_text_tiny_dashes() -> Page:
    text = (
        "<text x=10 y=60 font-size=40 fill=none stroke=black stroke-width=2 "
        "stroke-dasharray='0.0001 0.0001'>Dashes " + "W" * 200 + "</text>"
    )
    lines = (
        "<line x1=0 y1=100 x2=1000000 y2=100 stroke=black stroke-width=3 "
        "stroke-dasharray='0.0001 0.0001' />"
        "<circle cx=500 cy=500 r=100000 fill=none stroke=black stroke-width=3 "
        "stroke-dasharray='0.0001 0.0001' />"
    )
    return Page(doc(f"<svg width=1000 height=800>{text}{lines}</svg>"))


@case(
    "inline SVG: 5 <text> elements of 10,000 wide glyphs at 200 px: the outlines run past the "
    "limit of 1,000,000 path segments of one layout (ADR 0050)",
    time_limit_s=10,
)
def svg_text_outline_budget() -> Page:
    texts = "".join(
        f"<text x=0 y={150 * (i + 1)} font-size=200 fill=blue>{'W@g%' * 2_500}</text>"
        for i in range(5)
    )
    return Page(doc(f"<svg width=1000 height=800>{texts}</svg>"))
