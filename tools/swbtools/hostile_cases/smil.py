"""SMIL animation of inline SVG, M17 step 3a (ADR 0049 section 9): many animation
elements, tiny and huge times, a script that replaces its SVG in every frame, and the
time control with hostile numbers. Chromium has no limits for these (M17 "Step 1
results", the hostile list); swb runs at most 100,000 animation elements per document,
keeps 10,000 timelines of removed `svg` elements, and computes the place in a repeat with
one remainder."""

from swbtools.hostile_cases.core import Page, case, doc, nest, virtual_run

RUNNING = virtual_run(3000)
"""Scripts and 3 s of virtual time."""

FRAMES = ("--js", "--frame-loop-ms", "2000")
"""Scripts and 2 s of the window's frame loop in real time (painted frames)."""

REPORT = (
    "<script>setTimeout(() => {{ const s = document.querySelector('svg');"
    " console.warn('smil ' + s.getCurrentTime() + ' ' + getComputedStyle("
    "document.querySelector('{target}')).{prop}); }}, 1500);</script>"
)
"""A script that reads the time and an animated value after 1.5 s."""


def report(target: str, prop: str) -> str:
    return REPORT.format(target=target, prop=prop)


@case(
    "SMIL: 10,000 <animate> elements on one attribute of one element (ADR 0049 section 9): "
    "one value per attribute wins, each frame costs one pass over the animations",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_10000_animations_on_one_attribute() -> Page:
    animations = "".join(
        f"<animate attributeName=stroke-dashoffset from={i} to=0 dur={i % 7 + 1}s "
        f"begin=-{i % 13}s repeatCount=indefinite />"
        for i in range(10_000)
    )
    svg = (
        "<svg width=400 height=400><circle id=c cx=200 cy=200 r=150 fill=none stroke=#000 "
        f"stroke-width=4 stroke-dasharray=942>{animations}</circle></svg>"
    )
    return Page(doc(svg))


@case(
    "SMIL: 100,500 <animate> elements made by innerHTML, past the limit of 100,000 animation "
    "elements per document (ADR 0049 section 9)",
    time_limit_s=30,
    rss_limit_mib=2048,
    swb_args=RUNNING,
    expect_log=("more than 100000 animation elements", "smil "),
)
def smil_100500_animations_by_innerhtml() -> Page:
    script = (
        "<div id=host></div><script>"
        "const parts = ['<svg width=300 height=300>'];"
        "for (let i = 0; i < 100500; i++) parts.push('<rect x=' + (i % 300) + ' y=' + "
        "(i % 290) + ' width=2 height=2><animate attributeName=width from=1 to=10 dur=' + "
        "(1 + i % 5) + 's repeatCount=indefinite /></rect>');"
        "parts.push('</svg>');"
        "document.getElementById('host').innerHTML = parts.join('');"
        "</script>"
    )
    return Page(doc(script + report("rect", "opacity")))


@case(
    "SMIL: durations of 1 ns, 1 µs and 1e-300 s that repeat for ever, and repeat counts of "
    "1e308 (ADR 0049 section 3): the place in a repeat is one remainder, not a loop",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_tiny_durations_repeating() -> Page:
    durations = ["0.000000001s", "0.000001s", "0." + "0" * 299 + "1s", "1ms"]
    rects = "".join(
        f"<rect x={i * 50} y=10 width=40 height=40><animate attributeName=width from=0 to=40 "
        f"dur={d} repeatCount=indefinite /><animate attributeName=height from=0 to=40 dur={d} "
        "repeatCount=1e308 /></rect>"
        for i, d in enumerate(durations)
    )
    return Page(doc(f"<svg width=300 height=100>{rects}</svg>"))


@case(
    "SMIL: begin of minus 10^308 s, 10^300 s and the float limit, NaN and Infinity as times, "
    "and setCurrentTime() with 1e300, -1e300 and 3e38 (ADR 0049 section 3)",
    swb_args=RUNNING,
    expect_log="smil ",
)
def smil_hostile_times() -> Page:
    huge = "9" * 308
    begins = [f"-{huge}s", f"{huge}s", "-86400000000.123s", "NaN", "INF", "-INF", "1e300s"]
    rects = "".join(
        f"<rect x={i * 20} y=10 width=10 height=10><animate attributeName=height from=0 "
        f"to=50 dur=5s begin='{b}' repeatCount=indefinite repeatDur='1e300s' /></rect>"
        for i, b in enumerate(begins)
    )
    seeks = (
        "<script>const s = document.querySelector('svg'); s.pauseAnimations();"
        "for (const t of [1e300, -1e300, 3e38, 1.79e308, 0.5]) {"
        " try { s.setCurrentTime(t); } catch (e) {} getComputedStyle(s.firstChild).height; }"
        "s.unpauseAnimations();</script>"
    )
    return Page(doc(f"<svg width=300 height=100>{rects}</svg>" + seeks + report("rect", "height")))


@case(
    "SMIL: a script that replaces its animated SVG with innerHTML in every frame (the clock's "
    "update(), ADR 0049 section 2) 25,000 times: about 10,000 timelines of removed svg "
    "elements are kept",
    time_limit_s=30,
    swb_args=virtual_run(500_000),
    expect_log="frames 25000",
)
def smil_svg_replaced_every_frame() -> Page:
    svg = (
        "<svg width=200 height=200><circle cx=100 cy=100 r=80 fill=none stroke=#000 "
        "stroke-dasharray=503 stroke-dashoffset=503><animate attributeName=stroke-dashoffset "
        "from=503 to=0 dur=60s begin=-` + n + `s repeatCount=indefinite /></circle><g>"
        '<animateTransform attributeName=transform type=rotate from="0 100 100" '
        'to="360 100 100" dur=10s repeatCount=indefinite /><line x1=100 y1=20 x2=100 '
        "y2=40 stroke=#000 /></g></svg>"
    )
    script = (
        "<div id=host></div><script>let n = 0;"
        "function step() { document.getElementById('host').innerHTML = `" + svg + "`; n++;"
        " document.querySelector('svg').getCurrentTime();"
        " if (n < 25000) requestAnimationFrame(step); else console.warn('frames ' + n); }"
        "requestAnimationFrame(step);</script>"
    )
    return Page(doc(script))


@case(
    "SMIL: 10,000 <svg> elements with one running animation each: 10,000 timelines "
    "(ADR 0049 section 9)",
    time_limit_s=30,
    rss_limit_mib=2048,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_10000_svgs() -> Page:
    svgs = "".join(
        "<svg width=10 height=10><rect width=10 height=10><animate attributeName=opacity "
        f"from=1 to=0 dur={i % 9 + 1}s repeatCount=indefinite /></rect></svg>"
        for i in range(10_000)
    )
    return Page(doc(svgs))


@case(
    "SMIL: 2,000 nested <g> elements each with an animateTransform, past the limit of 64 "
    "nested groups that inline SVG draws (ADR 0023, ADR 0049)",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log=("groups nested more than", "frame loop ok"),
)
def smil_nested_groups_animated() -> Page:
    inner = nest(
        "<g><animateTransform attributeName=transform type=rotate from='0 100 100' "
        "to='1e300 100 100' dur=7s repeatCount=indefinite />",
        "</g>",
        2_000,
        "<rect x=90 y=90 width=20 height=20 />",
    )
    return Page(doc(f"<svg width=200 height=200>{inner}</svg>"))


@case(
    "SMIL: animations of an attribute of the svg itself, of elements in defs, clipPath and "
    "foreignObject, animate inside animate, and an href to itself and to an ancestor "
    "(ADR 0049)",
    swb_args=RUNNING,
    expect_log="smil ",
)
def smil_odd_structures() -> Page:
    svg = (
        "<svg width=200 height=200><animate attributeName=width from=100 to=300 dur=2s "
        "repeatCount=indefinite /><defs><rect id=d width=5 height=5><animate "
        "attributeName=width from=0 to=50 dur=1s /></rect></defs><clipPath id=c><rect width=50 "
        "height=50><animate attributeName=height from=0 to=200 dur=1s /></rect></clipPath>"
        "<g clip-path='url(#c)'><animate id=self href=#self attributeName=x from=0 to=5 "
        "dur=1s /><rect id=r width=100 height=100><animate attributeName=width from=1 to=9 "
        "dur=1s><animate attributeName=dur from=1 to=2 dur=1s /></animate>"
        "<animate href=#r attributeName=height from=1 to=9 dur=1s /></rect></g>"
        "<foreignObject width=100 height=100><div>x<svg><rect><animate attributeName=width "
        "from=0 to=9 dur=1s /></rect></svg></div></foreignObject></svg>"
    )
    return Page(doc(svg + report("rect", "opacity")))
