"""What a targeted restyle leaves alone (M30 step 8b; ADR 0041 and 0042): custom
properties that change for a whole document, query containers that change, and style sheets
that come one at a time.

The long cases work in several script elements, because each script has a time
limit of its own."""

from swbtools.hostile_cases.core import (
    JS,
    Page,
    case,
    doc,
)

ROUNDS = 10


def rounds(setup: str, change: str) -> str:
    """Script elements that run `change` (the number of the round is `n`) and read a
    size after it, so that the document is styled, `ROUNDS` times; the last one logs."""
    return (
        f"<script>let n = 0, sum = 0;\n{setup}\n"
        f"function round() {{ n++; {change}\n"
        "  sum += document.body.offsetHeight;\n"
        f"  if (n == {ROUNDS}) console.warn('restyle-scope done ' + (sum > 0)); }}</script>"
        + "<script>round();</script>"
        * ROUNDS
    )


@case(
    "A custom property on the root of 100,000 elements with a new value in each of 10 rounds;"
    " every tenth element reads it (M30 step 8b)",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=JS,
    expect_log="restyle-scope done",
)
def restyle_custom_property_of_100000_elements() -> Page:
    items = ("<p>" + "<b></b>" * 8 + "<i></i></p>") * 10_000
    script = rounds(
        "const root = document.documentElement;",
        "root.style.setProperty('--x', n + 'px');",
    )
    return Page(doc(f"<style>i{{width:var(--x)}}</style>{items}{script}"))


@case(
    "1,000 nested query containers that all change their type in each of 10 rounds, with a"
    " query and a container unit in each (M30 step 8b)",
    time_limit_s=40,
    rss_limit_mib=1024,
    swb_args=JS,
    expect_log="restyle-scope done",
)
def restyle_1000_nested_containers_change_their_type() -> Page:
    nest = "<div><p>a</p>" * 1_000 + "" + "</div>" * 1_000
    script = rounds(
        "const all = document.querySelectorAll('div');",
        "for (const e of all) e.className = n % 3 ? 'c' + n % 3 : '';",
    )
    return Page(
        doc(
            "<style>div{container-type:inline-size}.c1{container-type:size}"
            ".c2{container-type:normal}p{width:1cqw}"
            f"@container (width > 100px){{p{{color:red}}}}</style>{nest}{script}"
        )
    )


@case(
    "2,000 query containers with 20 readers each, which get another name and width in each of"
    " 10 rounds (M30 step 8b)",
    time_limit_s=40,
    rss_limit_mib=1024,
    swb_args=JS,
    expect_log="restyle-scope done",
)
def restyle_2000_containers_with_20_readers() -> Page:
    items = ("<div>" + "<i></i>" * 20 + "</div>") * 2_000
    script = rounds(
        "const all = document.querySelectorAll('div');",
        "for (const e of all) e.className = n % 2 ? 'n' : '';"
        " document.body.style.width = (400 + n) + 'px';",
    )
    return Page(
        doc(
            "<style>div{container:a / inline-size}.n{container-name:b}i{width:3cqw}"
            "@container b (width > 100px){i{color:red}}"
            f"@container a (width > 405px){{i{{color:blue}}}}</style>{items}"
            f"{script}"
        )
    )


@case(
    "300 style sheets of 100 rules, one at a time with a restyle after each: each adds its"
    " selectors to the index of the ones before (M30 step 8b)",
    time_limit_s=40,
    rss_limit_mib=1024,
    swb_args=JS,
    expect_log="restyle-scope done",
)
def restyle_after_each_of_300_style_sheets() -> Page:
    script = rounds(
        "const all = document.querySelectorAll('div'); let sheets = 0;",
        """for (let i = 0; i < 30; i++) {
  const style = document.createElement('style');
  let text = '';
  for (let j = 0; j < 100; j++) text += `.a${sheets} .b${j}:hover ~ .c${j} { color: red } `;
  style.textContent = text;
  document.head.append(style);
  sum += document.body.offsetHeight;
  all[sheets].className = 'a' + sheets++;
  sum += document.body.offsetHeight;
}""",
    )
    items = "<div><p class='b1'></p><p class='c1'></p></div>" * 400
    return Page(doc(f"{items}{script}"))
