"""The time limits of scripts with the browser's own values (M30 step 1, ADR 0028 section 16):
30 s for a task and 30 s of the budget of long tasks. All other cases run with shorter ones
(`hostile.SCRIPT_LIMITS`)."""

from swbtools.hostile_cases.core import Page, case, doc

LOOP = "for (;;) {}"


@case(
    "An endless loop in an inline script and a timer with an endless loop behind it, with "
    "JavaScript on and the browser's limits: the script ends at the 30 s of a task, the "
    "timer gets what is left of the budget and the scripts of the document stop (ADR 0028 "
    "section 16)",
    time_limit_s=35,
    expect_log=("the time limit was exceeded", "long-task budget"),
    swb_args=("--js", "--settle-ms", "500"),
    browser_limits=True,
)
def limits_inline_endless_loop_js_on() -> Page:
    script = f"<script>setTimeout(() => {{ {LOOP} }}, 0); {LOOP}</script>"
    return Page(doc("<p>text</p>" + script))


@case(
    "A chain of timers with endless loops, with JavaScript on, in real time and the browser's "
    "limits: the first uses 30 s, the next what is left of the budget, and the scripts of the "
    "document stop (ADR 0028 section 16)",
    time_limit_s=40,
    expect_log="long-task budget",
    swb_args=("--js", "--settle-ms", "33000"),
    browser_limits=True,
)
def limits_timer_chain_endless_js_on() -> Page:
    script = f"<script>function f() {{ setTimeout(f, 0); {LOOP} }} setTimeout(f, 1000);</script>"
    return Page(doc("<p>text</p>" + script))


@case(
    "An endless loop in every animation frame callback, with JavaScript on, in real time and "
    "the browser's limits: the first runs for the 30 s of a task, the next for what is left of "
    "the budget and of the 5 s of a frame, and the scripts of the document stop (ADR 0028 "
    "section 16)",
    time_limit_s=40,
    expect_log="long-task budget",
    swb_args=("--js", "--settle-ms", "33000"),
    browser_limits=True,
)
def limits_raf_endless_js_on() -> Page:
    script = (
        f"<script>function f() {{ requestAnimationFrame(f); {LOOP} }} "
        "requestAnimationFrame(f);</script>"
    )
    return Page(doc("<p>text</p>" + script))
