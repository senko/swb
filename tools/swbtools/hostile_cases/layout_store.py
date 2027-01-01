"""The results that a layout takes from the layout before (M30 step 7).

The long cases work in several script elements, because each script has a time
limit of its own."""

from swbtools.hostile_cases.core import (
    JS,
    Page,
    case,
    doc,
)


@case(
    "One changed element in each of 100,000 flex containers, three times: no result of a"
    " container is kept, and each layout compares the whole box tree (M30 step 7)",
    time_limit_s=40,
    rss_limit_mib=2048,
    swb_args=JS,
    expect_log="layout-store done",
)
def layout_store_a_change_in_each_of_100000_items() -> Page:
    script = """
const items = document.querySelectorAll('b');
let rounds = 0;
function round() {
  rounds++;
  for (const item of items) item.style.width = rounds + 'px';
  const height = document.body.offsetHeight;
  if (rounds == 3) console.warn('layout-store done ' + (height > 0));
}
"""
    items = "<div><b></b></div>" * 100_000
    return Page(
        doc(
            f"<style>div,b{{display:flex}}</style>{items}<script>{script}</script>"
            + "<script>round();</script>" * 3
        )
    )


@case(
    "400 nested flex containers, with changes at the bottom and at the top in turn: 200"
    " layouts, each with the results of the other end (M30 step 7)",
    time_limit_s=40,
    rss_limit_mib=1024,
    swb_args=JS,
    expect_log="layout-store done",
)
def layout_store_nested_flex_changes_at_both_ends() -> Page:
    script = """
const top_ = document.getElementById('top'), bottom = document.getElementById('bottom');
let height = 0;
for (let i = 0; i < 100; i++) {
  bottom.style.width = (i % 7 + 1) + 'px';
  height += document.body.offsetHeight;
  top_.style.width = (i % 5 + 200) + 'px';
  height += document.body.offsetHeight;
}
console.warn('layout-store done ' + (height > 0));
"""
    nest = "<div><i>a</i>" * 400 + "<b id='bottom'>b</b>" + "</div>" * 400
    return Page(
        doc(
            "<style>div{display:flex}div:nth-child(odd){flex-direction:column}</style>"
            f"<div id='top'>{nest}</div><script>{script}</script>"
        )
    )


@case(
    "3,000 flex items in 400 new widths of their container: each layout has new keys in the"
    " store of every item (M30 step 7)",
    time_limit_s=40,
    rss_limit_mib=1024,
    swb_args=JS,
    expect_log="layout-store done",
)
def layout_store_always_new_sizes() -> Page:
    script = """
const box = document.getElementById('box');
let layouts = 0;
function round() {
  let height = 0;
  for (let i = 0; i < 20; i++) {
    box.style.width = (500 + layouts++ / 4) + 'px';
    height += box.offsetHeight;
  }
  if (layouts == 400) console.warn('layout-store done ' + (height > 0));
}
"""
    items = "<div><p>some words</p></div>" * 3_000
    return Page(
        doc(
            "<style>#box{display:flex;flex-wrap:wrap}#box div{display:flex;width:10%}</style>"
            f"<div id='box'>{items}</div><script>{script}</script>"
            + "<script>round();</script>"
            * 20
        )
    )
