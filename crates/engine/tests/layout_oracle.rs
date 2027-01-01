//! The engine oracle of the layout with a store (ADR 0080 section 9): with the
//! check mode on, every layout that used results of the layout before is
//! compared with a full layout in every field of every fragment, and a
//! difference panics. Seeded random changes come from a script (styles,
//! classes, attributes, texts, children, form values, slots, scroll offsets)
//! and from the browser (the viewport, the scale, the zoom, the pointer, keys).
//! `crates/layout/src/store_tests.rs` has the oracle of the layout alone.
//! The check mode exists only with debug assertions.

#![cfg(debug_assertions)]
// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use swb_engine::{Key, Modifiers, MouseButton, Page, Size, Url};

mod common;
use common::{CASE_PAGE, OnePage, new_page, on_page_threads, render_viewport, value};

const VIEW: Size = Size::new(900.0, 700.0);

/// Every layout mode of the scope, and what makes it depend on more than its
/// own style: percentages, containers, slots, controls, replaced sizes.
const PAGE: &str = r#"<!doctype html><style>
body { margin: 4px; font: 14px sans-serif }
.r { display: flex; gap: 4px } .r > .g { flex: 1 1 0 }
.w .r { flex-wrap: wrap } .o > * { outline: 1px solid red }
.big { font-size: 20px } .pad > div { padding: 2px 5% }
.q { container-type: inline-size } .q .in { width: 50% }
@container (min-width: 300px) { .q .in { display: flex; width: 80% } }
.half { height: 50% } .n:nth-child(odd) { margin-left: 3px }
.hide { display: none } .c::before { content: "b " ; } .hv:hover { padding: 6px }
@media (max-width: 800px) { .r { flex-direction: column } }
</style><div id=root>
<div class="r n"><div class="g hv"><p>one two three</p></div><div class=g><div class=r><i>x</i><b>y z</b></div></div><div>end</div></div>
<div class="n" style="display:grid;grid-template-columns:1fr auto 2fr;gap:3px"><div>a b</div><div style="grid-row:span 2">c</div><div class=half>d</div><div><p>e f</p></div></div>
<div class="n"><div style="float:left;width:30%">float</div><div style="float:right" class=c>right</div><p>A text beside the floats which needs more than one line in a narrow window.</p><div style="overflow:hidden">root</div></div>
<table class="n"><caption>cap</caption><tr><td>a</td><td rowspan=2 class=c>b b b</td></tr><tr><td><div class=r><p>in</p><p>cell</p></div></td></tr></table>
<table class="n" style="border-collapse:collapse"><tr><td style="border:2px solid">a</td><td>b</td></tr></table>
<div class="n" style="columns:3"><p>Some text in columns that breaks somewhere in its middle part.</p><div style="column-span:all">all</div><div class=r><p>u</p><p>v</p></div></div>
<div class="n" style="position:relative"><div style="position:absolute;right:0;top:10%;width:20%" class=hv>abs <b style="position:absolute;left:50%">in</b></div><p>static</p><div style="position:sticky;top:0">sticky</div><div style="position:fixed;bottom:0;right:0">fixed</div></div>
<details class="n" open><summary>sum</summary><p>content</p></details>
<div class="n">A <input id=field value=text> <textarea id=area>t</textarea> <select id=select><option>a<option>b longer</select> <button class=hv>press</button> <input type=checkbox id=check><progress value=0.5></progress></div>
<div class="n">B <svg width=30 height=20 viewBox="0 0 30 20"><rect width=10 height=10 /><text y=12>t</text></svg> <canvas width=20 height=10></canvas> <img style="width:30px;height:20px"> <span style="display:inline-block;width:30%">ib</span> <span style="display:contents">c <b>d</b></span></div>
<ol class="n"><li>one</li><li value=40>two<ul><li>three</li></ul></li></ol>
<div class="n q"><div class="in c"><p>in a container</p><p>q</p></div></div>
<div class="n" style="display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden;width:120px"><p>Lines that the clamp cuts after the second one of them all.</p><p>m</p></div>
<div class="n" style="aspect-ratio:4;width:30%">ratio</div>
<div class="n" style="display:flex;flex-direction:column;height:90px"><div style="flex:1;min-height:0;overflow:auto"><p>s</p><p>s</p><p>s</p><p>s</p><p>s</p></div></div>
<div class="n" id=host><span slot=s>slotted</span><p>default</p></div>
<div class="n" id=host2><span>light</span></div>
</div><script>
let seed = 1;
const below = n => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) % n; };
const pick = list => list[below(list.length)];
const root = document.getElementById('root');
const byId = id => document.getElementById(id);
document.getElementById('host').attachShadow({mode: 'open'}).innerHTML =
  '<style>.f{display:flex}::slotted(span){padding:3px}</style><div class=f><slot name=s></slot><div><slot></slot></div></div>';
document.getElementById('host2').attachShadow({mode: 'open'}).innerHTML =
  '<style>:host(.big){display:flex}</style><div>shadow <slot></slot></div><p>end</p>';
const pristine = root.cloneNode(true);
const styles = ['display:flex', 'display:grid', 'display:block', 'display:inline-block', 'display:none', 'display:contents',
  'display:table', 'float:left', 'position:absolute', 'position:absolute;inset:0;margin:auto;width:40%', 'position:relative;top:10%',
  'position:sticky;top:3px', 'position:fixed;left:2px', 'width:50%', 'width:130px', 'height:50%', 'height:61.5px', 'min-height:40px',
  'overflow:auto;height:30px', 'overflow:hidden', 'columns:2', 'margin:5px auto', 'padding:4%', 'border:2px solid', 'font-size:18px',
  'color:red', 'background:lime', 'visibility:hidden', 'transform:translate(4px)', 'aspect-ratio:2', 'container-type:inline-size',
  'order:-1', 'flex:2', 'width:30cqw', 'height:10vh', 'width:20vw', 'zoom:1.2', 'opacity:0.5', 'line-height:2', 'text-align:right', ''];
const classes = ['r', 'g', 'w', 'o', 'big', 'pad', 'q', 'in', 'half', 'n', 'hide', 'c', 'hv'];
const texts = ['', 'x', 'two words', 'a longer text that takes some lines in a narrow box of the page', ' '];
function one() {
  const all = [...root.querySelectorAll('*')];
  if (all.length < 20) { root.replaceChildren(...pristine.cloneNode(true).childNodes); return; }
  const e = pick(all);
  switch (below(18)) {
    case 0: case 1: case 2: e.style.cssText = pick(styles) + ';' + pick(styles); break;
    case 3: e.removeAttribute('style'); break;
    case 4: case 5: case 6: e.classList.toggle(pick(classes)); break;
    case 7: case 8: { const t = [...e.childNodes].find(n => n.nodeType == 3); if (t) t.data = pick(texts); else e.append(pick(texts)); break; }
    case 9: e.remove(); break;
    case 10: if (all.length < 300) e.after(e.cloneNode(true)); break;
    case 11: { const to = pick(all); if (!e.contains(to)) to.prepend(e); break; }
    case 12: { const c = pick([...root.querySelectorAll('input, textarea, select')]); if (!c) break;
      if (c.type == 'checkbox') c.checked = !c.checked; else if (c.localName == 'select') c.selectedIndex ^= 1; else c.value = pick(texts); break; }
    case 13: { const d = root.querySelector('details'); if (d) d.open = !d.open; break; }
    case 14: { const s = root.querySelector('[slot]') ?? root.querySelector('#host > *'); if (s) s.slot = s.slot ? '' : 's'; break; }
    case 15: { const s = root.querySelector('svg, canvas, img, td, li'); if (!s) break;
      s.setAttribute(pick(['width', 'height', 'colspan', 'value', 'viewBox']), pick(['3', '40', '0 0 9 9', '-7'])); break; }
    case 16: e.scrollTop = below(40); break;
    case 17: { const s = byId('host2')?.shadowRoot?.querySelector('p'); if (s) s.textContent = pick(texts); break; }
  }
}
// Sometimes several changes with a forced layout between them.
function change(s) { seed = s; const n = 1 + below(3); for (let i = 0; i < n; i++) { one(); if (below(3) == 0) root.getBoundingClientRect(); } return root.offsetHeight; }
</script>"#;

/// Loads the page and makes `steps` changes; each one is followed by a frame.
fn session(seed: u32, steps: u32) -> u32 {
    let mut page = new_page(Arc::new(OnePage::new(PAGE)), 1, VIEW);
    page.set_javascript(true);
    page.navigate(Url::parse(CASE_PAGE).unwrap());
    assert!(page.wait_until_loaded(Duration::from_secs(10)));
    render_viewport(&mut page);
    for step in 0..steps {
        let number = seed * 7919 + step * 104_729 + 1;
        eprintln!("seed {seed} step {step}");
        value(&mut page, &format!("change({number})"));
        from_the_browser(&mut page, number);
        render_viewport(&mut page);
    }
    page.flush_counters().layout_runs
}

/// A change that no script makes, in some of the steps.
fn from_the_browser(page: &mut Page, number: u32) {
    let (x, y) = ((number % 890) as f32, (number / 7 % 690) as f32);
    match number % 11 {
        0 => page.set_viewport(Size::new(500.0 + x, 300.0 + y), 1.0),
        1 => page.set_viewport(VIEW, if number.is_multiple_of(2) { 1.0 } else { 1.5 }),
        2 => {
            page.set_zoom(if number.is_multiple_of(3) { 1.25 } else { 1.0 });
        }
        3 | 4 => {
            page.mouse_move(x, y);
        }
        5 => {
            page.mouse_down(x, y, MouseButton::Primary, Modifiers::NONE, 1);
            page.mouse_up(x, y, MouseButton::Primary);
        }
        6 | 7 => {
            value(page, "byId('field')?.focus(); 1");
            page.key_down(&Key::Character("k".into()), Modifiers::NONE);
            page.key_up(&Key::Character("k".into()), Modifiers::NONE);
        }
        _ => {}
    }
}

#[test]
fn layouts_after_random_changes_equal_full_layouts() {
    swb_engine::set_restyle_check(true);
    let runs = on_page_threads((1..=8).map(|seed| move || session(seed, 60)));
    assert!(runs.into_iter().all(|layouts| layouts > 60));
    assert!(swb_engine::layout_checks() > 300);
}
