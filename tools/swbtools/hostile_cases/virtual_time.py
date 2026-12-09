"""Virtual time inside a task and the focus fixup rule (M19 step 4a, ADR 0028 section 7
"Virtual time inside a task"; HTML "focus fixup rule"). Under `--virtual-time` page time moves with
the work of the scripts (5 ns for each step of the interpreter's time countdown): a loop that
waits for a time that never comes ends at the 5 s limit of the task like any endless loop, the
time stays finite and monotonic, and a long loop of reads does not overflow. The fixup rule runs
once for each rendering update, not for each change: 100,000 focus changes and hides in a loop
end in time. Each page reports with `console.warn` that its second script ran, after the
first one was ended by the limit."""

from swbtools.hostile_cases.core import Page, case, doc, virtual_run

DONE = "console.warn('vtime done ' + {what});"


@case(
    "`while (performance.now() < 1e12) {}` under virtual time (ADR 0028 section 7): the work "
    "of the loop moves the page time (5 ns a step), 1e12 ms are out of reach, so the task ends at "
    "the 5 s limit of a task; the time is finite, monotonic and the next script runs",
    time_limit_s=20,
    swb_args=virtual_run(500),
    expect_log=("time limit", "vtime done"),
)
def virtual_time_endless_wait() -> Page:
    first = "const t0 = performance.now(); while (performance.now() < 1e12) {}"
    second = "const t = performance.now(), d = Date.now();" + DONE.format(
        what="[Number.isFinite(t), t > 0, Number.isFinite(d)].join()"
    )
    return Page(doc(f"<script>{first}</script><script>{second}</script>"))


@case(
    "A loop of 3 million `performance.now()`, `Date.now()` and `new Date()` calls under virtual "
    "time (ADR 0028 section 7): the time only moves forward and stays below the limit of dates "
    "(8.64e15 ms); no overflow or `NaN`",
    time_limit_s=20,
    swb_args=virtual_run(500),
    expect_log="vtime done",
)
def virtual_time_many_reads() -> Page:
    script = (
        "let last = -1, backwards = 0;"
        "for (let i = 0; i < 3000000; i++) {"
        " const t = performance.now(); if (t < last) backwards++; last = t;"
        " if (i % 3 === 0) Date.now(); if (i % 5 === 0) new Date(); }"
        + DONE.format(what="[Number.isFinite(last), last >= 0, backwards].join()")
    )
    return Page(doc(f"<script>{script}</script>"))


@case(
    "100,000 focus changes with a hide each, and a read of the layout every 1,000 (HTML focus "
    "fixup rule, ADR 0028 section 7): a button is made, focused and hidden in a loop; the loop "
    "ends (or the 5 s limit ends it), and after two rendering updates the focus is on the body, "
    "with no listener work per change beyond the `blur` of each removed button",
    time_limit_s=30,
    swb_args=virtual_run(500),
    expect_log="vtime done",
)
def focus_fixup_100000_changes() -> Page:
    script = (
        "const host = document.getElementById('host'); let blurs = 0;"
        "document.addEventListener('blur', () => { blurs++; }, true);"
        "setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(() => {"
        + DONE.format(what="[document.activeElement.nodeName, blurs > 0].join()")
        + "})), 100);"
        "for (let i = 0; i < 100000; i++) {"
        " host.innerHTML = '<button id=b>b</button>';"
        " const b = document.getElementById('b'); b.focus(); b.style.display = 'none';"
        " if (i % 1000 === 0) void b.offsetWidth; }"
    )
    return Page(doc(f"<div id=host></div><script>{script}</script>"))
