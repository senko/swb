"""The raster of a page in bands on several threads, and scaled images that move with a scroll
(M30 step 8a; ADR 0082, ADR 0075). The pages are expensive in every frame, so that the frames after
the first two get threads, and `--bench` draws each of them several times: in full, after scrolls
with the kept pixels, and after the same scrolls in full."""

from swbtools.hostile_cases.core import Page, case, doc, stripes_png

BENCH = ("--bench", "3", "--scale", "2")
"""Three runs of each stage of `--bench` at scale 2."""

SCROLLED = '"scroll_full"'
"""The bench output has the stage of full rasters after the scroll stage."""


@case(
    "40 opacity groups in each other, each as large as the page, with rounded boxes in each (M30 "
    "step 8a, ADR 0082): every band has all the layers open, and the budget for layers is one for "
    "the frame; where the bands need more than it, one thread draws the frame",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=BENCH,
    expect_log=SCROLLED,
)
def raster_bands_nested_layers_over_all_bands() -> Page:
    css = (
        "div{opacity:.97;min-height:2400px;padding:3px}"
        "b{display:inline-block;width:61.3px;height:47.7px;margin:2px;border-radius:13px;"
        "border:2.5px solid #36c;background:#fc8}"
    )
    return Page(doc(("<div>" + "<b></b>" * 40) * 40 + "</div>" * 40, css))


@case(
    "Cheap rows at the top of the page and 120 masked boxes over each other in its last rows (M30 "
    "step 8a, ADR 0082): the budget for masks runs out in one band, and the frame starts again on "
    "one thread, which then draws the next 30 frames alone",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=BENCH,
    expect_log=SCROLLED,
)
def raster_bands_budget_runs_out_in_one_band() -> Page:
    css = (
        "main{height:1100px;overflow:hidden}"
        "u{position:fixed;left:0;bottom:0;width:1200px;height:160px;background:#39c8;"
        "-webkit-mask-image:linear-gradient(90deg,#000,transparent);"
        "mask-image:linear-gradient(90deg,#000,transparent)}"
    )
    body = "<main>" + "<p>text of a cheap row</p>" * 60 + "</main>" + "<u></u>" * 120
    return Page(doc(body, css))


@case(
    "3,000 pictures at 50 scales with fractions, cut by rounded corners and `object-fit`, on a "
    "tall page that scrolls at scale 2 (M30 step 8a, ADR 0075): each picture takes its samples "
    "from its own origin, so its pixels move with the scroll; tiled and pixelated ones are damage",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=BENCH,
    expect_log=SCROLLED,
)
def scroll_shift_3000_scaled_pictures() -> Page:
    parts = []
    for i in range(3_000):
        width, height = 31 + (i * 37 % 50) * 1.3, 27 + (i * 23 % 40) * 1.7
        more = ("", "border-radius:9px", "object-fit:cover", "image-rendering:pixelated")[i % 4]
        parts.append(f"<img src=a.png style='width:{width}px;height:{height}px;{more}'>")
        if i % 50 == 0:
            parts.append("<p style='height:40px;background:url(a.png) 3.3px 0/17.7px 13.1px'></p>")
    return Page(doc("".join(parts)), {"a.png": stripes_png(97, 61)})
