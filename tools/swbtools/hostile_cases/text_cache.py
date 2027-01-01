"""The cache of shaped text (M30 step 6): text that is new every time."""

from swbtools.hostile_cases.core import (
    JS,
    Page,
    case,
    doc,
    virtual_run,
)


@case(
    "Endless new text: 6,000 layouts of a new paragraph of 2,000 characters, about 300 MB of"
    " shaped text without the bound of 4 MiB (M30 step 6)",
    time_limit_s=40,
    rss_limit_mib=250,
    swb_args=JS,
    expect_log="text-cache done",
)
def text_always_new() -> Page:
    script = """
const filler = 'abcdefgh '.repeat(220);
const box = document.getElementById('box');
let height = 0;
for (let i = 0; i < 6000; i++) {
  box.textContent = i + ' ' + filler;
  height += box.offsetHeight;
}
console.warn('text-cache done ' + (height > 0));
"""
    return Page(doc(f"<p id='box'></p><script>{script}</script>"))


@case(
    "A font-family list of 5,000 missing names on 300 elements, laid out 7 times: the query is"
    " too large for the cache of query results and is not copied (M30 step 6)",
    time_limit_s=30,
    swb_args=virtual_run(100),
    expect_log="text-cache families done",
)
def text_many_families() -> Page:
    script = """
const names = Array.from({length: 5000}, (_, i) => 'missing' + i);
document.body.style.fontFamily = names.join(',') + ',serif';
let layouts = 0;
let width = 900;
function layout() {
  document.body.style.width = width-- + 'px';
  if (document.body.offsetHeight > 0 && ++layouts === 7) {
    console.warn('text-cache families done');
    return;
  }
  setTimeout(layout, 0);
}
layout();
"""
    rows = "<div>one <span>two</span> <b>three</b></div>" * 300
    return Page(doc(f"{rows}<script>{script}</script>"))
