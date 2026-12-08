"""Canvas 2D, M18 step 2a (ADR 0051 section 7): huge canvases, many canvases, huge
`getImageData`, a million `fillRect` calls, deep `save` stacks, NaN and infinite
arguments, `width` set in a loop. swb keeps a bitmap only up to 32,767 px per side and
64 Mi pixels, and all canvases of a document up to 512 MiB; a canvas past a limit has no
bitmap (it draws nothing, reads back transparent black and paints transparent). The save
stack keeps 262,144 states. The draws of one task do at most 2^28 pixels of work; past it
they do nothing. Each page reports with `console.warn` that its script
reached its end."""

from swbtools.hostile_cases.core import JS, Page, case, doc

DONE = "console.warn('canvas done ' + {what});"


def script(body: str, what: str = "1") -> str:
    """A page that runs `body` with the 2D context `ctx` of a 300 x 150 canvas and
    reports its end."""
    return doc(
        "<canvas id=c></canvas><script>"
        "const cv = document.getElementById('c'), ctx = cv.getContext('2d');"
        f"{body}{DONE.format(what=what)}</script>"
    )


@case(
    "Canvas 2D: canvases of 100,000 x 100,000, 32,768 x 1 and 20,000 x 20,000 px, past the "
    "limits of 32,767 px per side and 64 Mi pixels (ADR 0051): no bitmap, draws do nothing",
    swb_args=JS,
    expect_log=("larger than swb allows", "canvas done"),
)
def canvas_huge() -> Page:
    body = (
        "const r = [];"
        "for (const [w, h] of [[100000, 100000], [32768, 1], [20000, 20000]]) {"
        " const c = document.createElement('canvas'); c.width = w; c.height = h;"
        " const x = c.getContext('2d'); x.fillStyle = '#f00'; x.fillRect(0, 0, w, h);"
        " r.push(x.getImageData(0, 0, 1, 1).data.join(','));"
        " document.body.append(c); }"
    )
    return Page(script(body, "r.join(' ')"))


@case(
    "Canvas 2D: 2,000 canvases of 1,024 x 1,024 px (8 GiB of bitmaps), past the document's "
    "budget of 512 MiB (ADR 0051): the canvases past it have no bitmap",
    time_limit_s=20,
    swb_args=JS,
    expect_log=("hold too much memory", "canvas done"),
)
def canvas_many() -> Page:
    body = (
        "let n = 0;"
        "for (let i = 0; i < 2000; i++) {"
        " const c = document.createElement('canvas'); c.width = 1024; c.height = 1024;"
        " const x = c.getContext('2d'); x.fillStyle = '#0f0'; x.fillRect(0, 0, 4, 4);"
        " if (x.getImageData(0, 0, 1, 1).data[3]) n++; }"
    )
    return Page(script(body, "n"))


@case(
    "Canvas 2D: getImageData of 50,000 x 50,000, 2^31 - 1 x 2 and -1e9 x 1e9 px (ADR 0051): "
    "a RangeError before any allocation, no hang",
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_huge_get_image_data() -> Page:
    body = (
        "const r = [];"
        "for (const [w, h] of [[50000, 50000], [2147483647, 2], [-1e9, 1e9], [4096, 4096]]) {"
        " try { r.push(ctx.getImageData(0, 0, w, h).data.length); }"
        " catch (e) { r.push(e.name); } }"
        "try { ctx.createImageData(100000, 100000); } catch (e) { r.push(e.name); }"
    )
    return Page(script(body, "r.join(' ')"))


@case(
    "Canvas 2D: a million fillRect calls, each after a fillStyle set (the racing game's "
    "loading makes 3.4 million; ADR 0051 section 8)",
    time_limit_s=30,
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_million_fill_rects() -> Page:
    body = (
        "cv.width = 480; cv.height = 300;"
        "const colors = ['#ff0000', '#00ff00', '#0000ff', 'rgba(1,2,3,0.5)', '#123'];"
        "for (let i = 0; i < 1000000; i++) {"
        " ctx.fillStyle = colors[i % 5]; ctx.fillRect(i % 480, (i / 480 | 0) % 300, 1, 1); }"
    )
    return Page(script(body))


@case(
    "Canvas 2D: 1,000,000 save() calls, past the save stack of 262,144 states (ADR 0051), "
    "then as many restore() calls",
    time_limit_s=20,
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_deep_save_stack() -> Page:
    body = (
        "for (let i = 0; i < 1000000; i++) { ctx.save(); ctx.translate(1, 1); }"
        "for (let i = 0; i < 1000001; i++) ctx.restore();"
        "ctx.fillRect(0, 0, 10, 10);"
    )
    return Page(script(body, "ctx.getTransform().e"))


@case(
    "Canvas 2D: NaN, infinite and huge arguments in every call of the 2D context "
    "(ADR 0051): nothing drawn, no exception but the standard's",
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_nan_and_infinite_arguments() -> Page:
    body = (
        "const bad = [NaN, Infinity, -Infinity, 1e308, -1e308, 1e-308, 2 ** 53, -0];"
        "let errors = 0;"
        "for (const a of bad) for (const b of bad) {"
        " ctx.fillRect(a, b, a, b); ctx.clearRect(b, a, b, a);"
        " ctx.translate(a, b); ctx.scale(a, b); ctx.rotate(a);"
        " ctx.transform(a, b, a, b, a, b); ctx.setTransform(a, b, b, a, a, b);"
        " ctx.setTransform({a: a, d: b, e: a}); ctx.globalAlpha = a;"
        " ctx.fillRect(0, 0, 300, 150); ctx.resetTransform();"
        " try { ctx.getImageData(a, b, 2, 2); } catch (e) { errors++; }"
        " try { ctx.putImageData(ctx.createImageData(2, 2), a, b); } catch (e) { errors++; }"
        " try { ctx.createImageData(a, b); } catch (e) { errors++; } }"
        "ctx.setTransform(1e308, 1e308, -1e308, 1e308, 1e308, -1e308);"
        "ctx.fillRect(0, 0, 1e308, 1e308); ctx.clearRect(-1e308, -1e308, 1e308, 1e308);"
    )
    return Page(script(body, "errors"))


@case(
    "Canvas 2D: width and height set 100,000 times in a loop between 1 and 4,096 px, with a "
    "fill after each (each set clears the bitmap and resets the state; ADR 0051)",
    time_limit_s=30,
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_width_in_a_loop() -> Page:
    body = (
        "for (let i = 0; i < 100000; i++) {"
        " cv.width = 1 + (i * 37) % 4096; cv.height = 1 + (i * 11) % 64;"
        " ctx.fillRect(0, 0, 10, 10); cv.setAttribute('height', 'x'); }"
    )
    return Page(script(body, "cv.width + 'x' + cv.height"))


@case(
    "Canvas 2D: 20,000 `copy` and `source-in` fills of one pixel on an 8,192 x 8,192 canvas in one "
    "task (an operation that is not bounded by the source clears the bitmap outside the shape: "
    "0.49 s per call before the work budget of 2^28 pixels per task; ADR 0051 section 7)",
    time_limit_s=30,
    swb_args=JS,
    expect_log=("did more than", "canvas done"),
)
def canvas_copy_loop() -> Page:
    body = (
        "cv.width = 8192; cv.height = 8192; ctx.fillStyle = '#f00';"
        "for (let i = 0; i < 20000; i++) {"
        " ctx.globalCompositeOperation = i % 2 ? 'copy' : 'source-in';"
        " ctx.fillRect(i % 8192, 0, 1, 1); }"
    )
    return Page(script(body))


@case(
    "Canvas 2D: 20,000 rotated fills of a rectangle that covers an 8,192 x 8,192 canvas in one "
    "task (a coverage map of up to 64 MiB and a per-pixel pass for each; work budget of 2^28 "
    "pixels per task, ADR 0051 section 7)",
    time_limit_s=30,
    swb_args=JS,
    expect_log=("did more than", "canvas done"),
)
def canvas_rotated_fill_loop() -> Page:
    body = (
        "cv.width = 8192; cv.height = 8192; ctx.fillStyle = 'rgba(255,0,0,0.5)';"
        "ctx.translate(4096, 4096);"
        "for (let i = 0; i < 20000; i++) {"
        " ctx.rotate(0.001 * i); ctx.fillRect(-6000, -6000, 12000, 12000); }"
    )
    return Page(script(body))


@case(
    "Canvas 2D: a transform that overflows (translate(1e308) twice, scale(-1e150)), then fills "
    "and clears under it (ADR 0051 section 5): nothing drawn",
    swb_args=JS,
    expect_log="canvas done",
)
def canvas_overflowing_transform() -> Page:
    body = (
        "ctx.fillStyle = '#f00'; ctx.translate(1e308, 1e308); ctx.translate(1e308, 1e308);"
        "ctx.scale(-1e150, -1e150); ctx.fillRect(1e160, 1e160, 1, 1);"
        "ctx.fillRect(0, 0, 300, 150); ctx.clearRect(0, 0, 300, 150);"
        "ctx.setTransform(1, 0, 0, 1, 0, 0);"
    )
    return Page(script(body, "ctx.getImageData(0, 0, 1, 1).data.join(',')"))


@case(
    "Canvas 2D: a 4,096 x 4,096 canvas scaled to the window with image-rendering: pixelated, "
    "redrawn 20 times with composite operations and rotations (ADR 0051)",
    time_limit_s=30,
    swb_args=("--js", "--frame-loop-ms", "5000"),
    expect_log="canvas done",
)
def canvas_big_redrawn() -> Page:
    body = (
        "cv.width = 4096; cv.height = 4096;"
        "cv.style.cssText = 'width: 100vw; height: 100vh; image-rendering: pixelated';"
        "const ops = ['source-over', 'lighter', 'multiply', 'copy', 'source-in', 'hue'];"
        "let n = 0;"
        "function frame() { ctx.globalCompositeOperation = ops[n % ops.length];"
        " ctx.save(); ctx.rotate(n / 10); ctx.fillStyle = 'rgba(' + n % 255 + ',90,20,0.5)';"
        " ctx.fillRect(-2048, -2048, 4096, 4096); ctx.restore();"
        " if (++n < 20) requestAnimationFrame(frame); else console.warn('canvas done ' + n); }"
        "requestAnimationFrame(frame);"
    )
    return Page(
        doc(
            "<canvas id=c></canvas><script>"
            "const cv = document.getElementById('c'), ctx = cv.getContext('2d');"
            f"{body}</script>"
        )
    )
