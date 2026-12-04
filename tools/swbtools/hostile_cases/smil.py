"""SMIL animation of inline SVG, M17 step 3a (ADR 0049 section 9): many animation
elements, tiny and huge times, a script that replaces its SVG in every frame, and the
time control with hostile numbers. Chromium has no limits for these (M17 "Step 1
results", the hostile list); swb runs at most 100,000 animation elements per document,
keeps 10,000 timelines of removed `svg` elements, and computes the place in a repeat with
one remainder."""

import json

from swbtools.hostile_cases.core import Page, case, doc, nest, virtual_run
from swbtools.paths import repo_root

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


# ----- Step 3b: values, structures and mutation (ADR 0049 sections 4 and 9) -----


@case(
    "SMIL: `values` and `keyTimes` of 1,000,000 entries on numbers, colors, dash lists and "
    "paths, and 10,000 additive animations on one attribute (ADR 0049 section 9): a list "
    "past 100,000 entries makes the animation have no effect",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_values_of_a_million_entries() -> Page:
    n = 1_000_000
    numbers = ";".join(str(i % 97) for i in range(n))
    times = ";".join(f"{i / (n - 1):.7f}" for i in range(n))
    colors = ";".join(f"#{i % 4096:03x}" for i in range(150_000))
    dashes = ";".join(f"{i % 9} {i % 5}" for i in range(150_000))
    paths_list = ";".join(f"M0 0 L{i % 50} {i % 30}" for i in range(150_000))
    mid = (
        f"<rect width=10 height=10><animate attributeName=width values='{numbers}' "
        f"keyTimes='{times}' dur=7s repeatCount=indefinite /></rect>"
        f"<rect y=20 width=10 height=10><animate attributeName=fill values='{colors}' "
        "dur=5s repeatCount=indefinite /></rect>"
        f"<line x2=100 stroke=#000><animate attributeName=stroke-dasharray values='{dashes}' "
        "dur=5s repeatCount=indefinite /></line>"
        f"<path d='M0 0 L1 1' stroke=#000><animate attributeName=d values='{paths_list}' "
        "dur=5s repeatCount=indefinite /></path>"
    )
    stack = "".join(
        f"<animate attributeName=height from=0 to={i % 50} dur={i % 7 + 1}s additive=sum "
        "accumulate=sum repeatCount=indefinite />"
        for i in range(10_000)
    )
    return Page(doc(f"<svg width=200 height=200>{mid}<rect id=s x=50 width=5>{stack}</rect></svg>"))


@case(
    "SMIL: a `begin` list of 100,000 entries on one animation, and 1,000 animations with "
    "lists of 1,000 entries each (ADR 0049 section 3: 10,000 intervals per element)",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_begin_list_of_100000() -> Page:
    begins = ";".join(f"{i * 0.01}s" for i in range(100_000))
    many = "".join(
        f"<rect x={i % 100} y={i // 100 * 2} width=1 height=1><animate attributeName=width "
        f"from=1 to=3 dur=0.5s begin='{';'.join(str(j * 0.7 + i * 0.001) for j in range(1000))}' "
        "/></rect>"
        for i in range(1_000)
    )
    first = (
        f"<rect width=10 height=10><animate attributeName=width from=1 to=9 dur=0.005s "
        f"begin='{begins}' end='{begins}' /></rect>"
    )
    return Page(doc(f"<svg width=200 height=200>{first}{many}</svg>"))


@case(
    "SMIL: `d` and `points` animations with 99,000 segments, and path data with garbage "
    "(ADR 0049 section 4): a frame costs a pass over the segments",
    time_limit_s=20,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_paths_of_100000_segments() -> Page:
    count = 99_000
    a = "M0 0 " + " ".join(f"L{i % 90} {(i * 7) % 90}" for i in range(count))
    b = "M0 0 " + " ".join(f"L{(i * 3) % 90} {(i * 11) % 90}" for i in range(count))
    pa = " ".join(f"{i % 90},{(i * 7) % 90}" for i in range(count))
    pb = " ".join(f"{(i * 3) % 90},{(i * 11) % 90}" for i in range(count))
    svg = (
        f"<svg width=100 height=100><path d='{a}' fill=none stroke=#000 stroke-width=.1>"
        f"<animate attributeName=d from='{a}' to='{b}' dur=4s repeatCount=indefinite />"
        "<animate attributeName=d from='M0 0 Q' to='M1e999 5' dur=1s />"
        "<animate attributeName=d values='M0 0 L1 1;M0 0 L1e308 1e308 L-1e308 5;M0 0 Z Z Z' "
        "dur=1s repeatCount=indefinite /></path>"
        f"<polygon points='{pa}' fill=none stroke=#00f stroke-width=.1>"
        f"<animate attributeName=points from='{pa}' to='{pb}' dur=3s repeatCount=indefinite />"
        "<animate attributeName=points from='1 2 3' to='4 5 6 7' dur=1s additive=sum />"
        "</polygon></svg>"
    )
    return Page(doc(svg))


@case(
    "SMIL: 10,000 nested <g> elements each with two additive animateTransform elements "
    "(ADR 0049, ADR 0023): the depth limit of inline SVG holds and the cost of a frame is "
    "bounded",
    time_limit_s=30,
    swb_args=FRAMES,
    expect_log=("groups nested more than", "frame loop ok"),
)
def smil_nested_groups_10000() -> Page:
    inner = nest(
        "<g><animateTransform attributeName=transform type=scale from=1 to=1.0001 dur=7s "
        "additive=sum repeatCount=indefinite /><animateTransform attributeName=transform "
        "type=rotate from='0 100 100' to='360 100 100' dur=9s additive=sum "
        "repeatCount=indefinite />",
        "</g>",
        10_000,
        "<rect x=90 y=90 width=20 height=20 />",
    )
    return Page(doc(f"<svg width=200 height=200>{inner}</svg>"))


@case(
    "SMIL: 5,000 nested <svg> elements, each with a running animation and its own timeline "
    "(ADR 0049 section 2)",
    time_limit_s=30,
    swb_args=FRAMES,
    expect_log="frame loop ok",
)
def smil_nested_svgs_5000() -> Page:
    inner = nest(
        "<svg width=100 height=100><animate attributeName=width from=100 to=90 dur=3s "
        "repeatCount=indefinite /><animate attributeName=viewBox from='0 0 100 100' "
        "to='0 0 -1 0' dur=2s repeatCount=indefinite />",
        "</svg>",
        5_000,
        "<rect width=50 height=50 fill=#00f />",
    )
    return Page(doc(inner))


MUTATION = (
    "<script>const s = document.querySelector('svg'); const a = document.getElementById('a');"
    "{loop}"
    " console.warn('mutated ' + getComputedStyle("
    "document.getElementById('e')).width);</script>"
)
"""A loop that changes the attributes of one animation."""


def sibling_page(loop: str, begin: str = "0s") -> Page:
    """A page with one animation `a` among 10,000 others, and the script `loop`."""
    siblings = "".join(
        f"<rect x={i % 100} y={i // 100 * 2} width=1 height=1><animate attributeName=width "
        f"from=1 to=5 dur={i % 9 + 1}s begin={begin} repeatCount=indefinite /></rect>"
        for i in range(10_000)
    )
    svg = (
        "<svg width=200 height=200><rect id=e width=10 height=10><animate id=a "
        "attributeName=width from=1 to=50 dur=4s repeatCount=indefinite /></rect>"
        f"{siblings}</svg>"
    )
    return Page(doc(svg + MUTATION.replace("{loop}", loop)))


@case(
    "SMIL: setAttribute of `dur`, `begin` and `values` 100,000 times on one animation among "
    "10,000 sibling animations, without a read between (ADR 0049 section 6): the animations "
    "are read once at the next frame, not at each change",
    time_limit_s=30,
    swb_args=RUNNING,
    expect_log="mutated ",
)
def smil_set_attribute_loop() -> Page:
    return sibling_page(
        "for (let i = 0; i < 100000; i++) { a.setAttribute(['dur', 'begin', 'values'][i % 3], "
        "['3s', '-1s', '1;2;3'][i % 3]); }"
    )


@case(
    "SMIL: setAttribute of `dur` and `values` and a style read at each of 3,000 steps on one "
    "animation among 10,000 siblings (ADR 0049 section 6)",
    time_limit_s=40,
    swb_args=RUNNING,
    expect_log="mutated ",
)
def smil_set_attribute_with_reads() -> Page:
    return sibling_page(
        "for (let i = 0; i < 3000; i++) { a.setAttribute(i % 2 ? 'dur' : 'values', "
        "i % 2 ? (i % 7 + 1) + 's' : '1;' + i); "
        "getComputedStyle(document.getElementById('e')).width; }"
    )


@case(
    "SMIL: setAttribute and setCurrentTime() at each of 1,000 steps on one animation among "
    "10,000 siblings that do not run yet (ADR 0049 section 9): a change reads the changed "
    "animation alone",
    time_limit_s=30,
    swb_args=RUNNING,
    expect_log="mutated ",
)
def smil_set_attribute_with_seeks() -> Page:
    return sibling_page(
        "s.pauseAnimations(); for (let i = 0; i < 1000; i++) { a.setAttribute('dur', "
        "(i % 7 + 1) + 's'); s.setCurrentTime(i % 11); "
        "getComputedStyle(document.getElementById('e')).width; }",
        begin="500s",
    )


@case(
    "SMIL: animations inside defs, symbol, marker, mask, pattern, clipPath, a used symbol "
    "with 1,000 copies, a `use` of an animated element, and animations that target "
    "an element that does not exist (ADR 0049)",
    swb_args=RUNNING,
    expect_log="smil ",
)
def smil_resource_structures() -> Page:
    animate = "<animate attributeName=width from=1 to=20 dur=1s repeatCount=indefinite />"
    uses = "".join(f"<use href=#sym x={i % 30 * 6} y={i // 30 * 6} />" for i in range(1_000))
    svg = (
        "<svg width=300 height=300><defs>"
        f"<symbol id=sym><rect width=5 height=5 fill=#00f>{animate}"
        "<animate attributeName=fill values='red;lime;blue' dur=1s repeatCount=indefinite />"
        "</rect></symbol>"
        f"<marker id=m markerWidth=10 markerHeight=10><rect width=5 height=5>{animate}</rect>"
        "</marker>"
        f"<mask id=k><rect width=100 height=100 fill=#fff>{animate}</rect></mask>"
        f"<pattern id=p width=10 height=10 patternUnits=userSpaceOnUse><rect width=5 "
        f"height=5>{animate}</rect></pattern>"
        f"<clipPath id=c><rect width=50 height=50>{animate}</rect></clipPath>"
        f"<rect id=r width=10 height=10>{animate}"
        "<animateTransform attributeName=transform type=scale values='1;0;1' dur=1s "
        "repeatCount=indefinite /></rect></defs>"
        f"{uses}<use href=#r x=50 y=50 /><use href=#r x=70 y=50>{animate}</use>"
        "<path d='M0 0 L50 50' stroke=#000 marker-end='url(#m)' mask='url(#k)' "
        "clip-path='url(#c)' fill='url(#p)' />"
        "<animate href=#nothing attributeName=width from=0 to=1 dur=1s />"
        "<animate href='#sym' attributeName=width from=0 to=1 dur=1s />"
        "<animate href='' attributeName=width from=0 to=1 dur=1s />"
        "</svg>"
    )
    return Page(doc(svg + report("rect", "opacity")))


@case(
    "SMIL: the size of the root svg and its viewBox animated to 0, to negative numbers, to "
    "1e300 and to garbage, singular and huge animateTransform matrices on a group, a "
    "use and a shape, and a radius of NaN and minus 1 (ADR 0049 section 5)",
    swb_args=RUNNING,
    expect_log="smil ",
)
def smil_geometry_extremes() -> Page:
    values = "0;-1;1e300;-1e300;1e308;abc;0"
    transforms = "".join(
        f"<animateTransform attributeName=transform type={t} values='{v}' dur=1s "
        "repeatCount=indefinite additive=sum />"
        for t, v in [
            ("scale", "0;1e300;0 1;1 0;1e-300"),
            ("skewX", "90;89.9999999;-90;1e300"),
            ("skewY", "90;270;1e308"),
            ("rotate", "1e300 1e300 1e300;0 0 0;NaN"),
            ("translate", "1e308 1e308;-1e308 0"),
        ]
    )
    svg = (
        "<svg id=root width=200 height=200 viewBox='0 0 100 100'>"
        f"<animate attributeName=width values='{values}' dur=2s repeatCount=indefinite />"
        f"<animate attributeName=height values='{values}' dur=2s repeatCount=indefinite />"
        "<animate attributeName=viewBox values='0 0 0 0;0 0 -5 -5;0 0 1e300 1e300;"
        "0 0 100 100;1 2 3' dur=2s repeatCount=indefinite />"
        f"<g>{transforms}<rect id=r width=20 height=20>{transforms}"
        f"<animate attributeName=width values='{values}' dur=1s repeatCount=indefinite />"
        "</rect></g>"
        f"<use href=#r x=50>{transforms}<animate attributeName=x values='{values}' dur=1s "
        "repeatCount=indefinite /></use>"
        f"<circle r=5 cx=100 cy=100><animate attributeName=r values='{values};NaN;-1' dur=1s "
        "repeatCount=indefinite /><animate attributeName=cx from=0% to=1e300% dur=1s "
        "repeatCount=indefinite /></circle></svg>"
    )
    return Page(doc(svg + report("rect", "width")))


@case(
    "SMIL: the clock's theme button clicked 1,000 times (update() makes a new SVG with "
    "its animations each time; ADR 0049 sections 2 and 9): the old timelines and animations "
    "are freed or capped. 100,000 clicks take about 10 minutes in swb, with or without the "
    "animation elements (the cost of an update grows with the number of updates: backlog)",
    time_limit_s=30,
    rss_limit_mib=2048,
    swb_args=virtual_run(10_000),
    expect_log="clicked 1000",
)
def smil_clock_theme_button_1000() -> Page:
    probes = repo_root() / "tools/probes"
    html = json.loads((probes / "smil-clock.json").read_text())["cases"][0]["html"]
    script = (
        "<script>const b = document.querySelector('.mode-toggle'); let n = 0;"
        "function batch() { for (let i = 0; i < 200; i++, n++) b.click();"
        " if (n < 1000) setTimeout(batch, 0); else console.warn('clicked ' + n); }"
        "batch();</script>"
    )
    page = html.replace("</body>", script + "</body>")
    return Page(page, {"earth-clock.js": (probes / "earth-clock.js").read_text()})
