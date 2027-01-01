//! The engine oracle of the targeted restyle for query containers and for
//! inheritance (ADR 0041, amendment of M30 step 8b): seeded random changes of
//! container types, names and sizes, of custom properties and inherited values
//! high in the tree, of classes and attributes, and insertions and removals
//! below containers, with shadow trees, slots, `use` elements, transitions and
//! animations. With the check mode on, every targeted restyle is compared with a
//! full one, and a difference panics. `restyle_oracle.rs` and
//! `crates/automation/tests/restyle_oracle_dom.rs` do the same on the page
//! fixtures. The check mode exists only with debug assertions.

#![cfg(debug_assertions)]
// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use swb_engine::{Page, Size, Url};

mod common;
use common::{CASE_PAGE, OnePage, new_page, on_page_threads, render_viewport, value};

const VIEW: Size = Size::new(900.0, 700.0);

/// Rules that read the parent in every way, and containers with readers of
/// every kind.
const PAGE: &str = r#"<!doctype html><style>
@property --len { syntax: '<length>'; inherits: true; initial-value: 3px }
@property --own { syntax: '<color>'; inherits: false; initial-value: lime }
body { margin: 4px; font: 14px sans-serif; --a: 1px; --b: red }
@keyframes k { from { color: red; width: 10px } to { color: inherit; width: 2em } }
@keyframes v { from { --a: 1px; opacity: inherit } to { --a: 9px } }
.q { container-type: inline-size } .qs { container-type: size; height: 90px } .qn { container: side / inline-size } .qo { container-name: side }
@container (min-width: 300px) { .r { color: green; padding: 2px } .p::before { content: "wide"; color: blue } }
@container side (width > 200px) { .r { margin-left: 2em } .q { --b: blue } }
@container (height > 50px) { .r { border: 1px solid } .c { container-type: inline-size } }
@container (min-width: 20em) { .p { font-size: 1.2em } }
@container not (min-width: 300px) { .d { display: flex } .p::marker { color: red } }
.u { width: 20cqw; --len: 2cqi } .u::after { content: "u"; margin-left: 5cqmax }
.i { border: inherit; padding: inherit; display: inherit } .e { padding: 0.5em; font-size: 0.9em } .l { line-height: 1.5; height: 2lh }
.v { margin-left: var(--a); color: var(--b) } .w { --a: 5px } .x { --b: var(--c, orange); --a: calc(var(--len) * 2) } .y { --len: 2em }
.o { background: var(--own) } .z { --own: teal } .s { user-select: none } .b { font-weight: bolder } .cc { border: 1px solid currentcolor }
.n { display: none } .f { display: flex } .g { display: contents } .li { display: list-item; counter-increment: c } .li::before { content: counter(c) }
.t { transition: color 50ms, margin 30ms } .a { animation: k 300ms infinite alternate } .av { animation: v 200ms infinite }
.big { font-size: 20px } .red { color: red } .rtl { direction: rtl; text-align: end } .narrow { width: 180px } .pre { white-space: pre; letter-spacing: 1px }
.big .deep { color: navy } .red > .deep { text-indent: 3px } .in::after { content: "!"; color: inherit; border-color: inherit }
.red + .b .deep { letter-spacing: 2px } .v ~ .f > :first-child { text-indent: 1px } .li + * .u { word-spacing: 2px } .e ~ [title] .r { color: olive }
:is(.red, .pre) + :is(.f, li, [title]) :is(span, .v) { word-spacing: 1px } :is(.deep, [title]) { text-indent: 2px } [title] ~ .g > b { color: teal }
:where([data-k], .pre) { tab-size: 3 } .q:has(> .red) + div .v { text-transform: uppercase } .r + .r { text-indent: 4px } div:first-child > p:last-child { color: gray }
</style><div id=root>
<div class="q n0"><div><p class="r p">one</p><div><span class="v u">two</span><i class=e>three <b class=b>four</b></i></div></div><div class="d li">five</div></div>
<div class="qn"><div class="qs"><div class="c"><p class="r in">six</p><p class="l cc">seven</p></div></div><p class="r u">eight</p></div>
<div class="x"><div class="v"><div><div class="v t"><em class=e>nine</em></div></div><div class="w"><p class=v>ten</p></div></div><div class="o z"><div class=o>11</div></div></div>
<div class="s"><div class="i"><div class="i e">12</div></div><div class="f"><span class=i>13</span><span class="g"><b class="cc deep">14</b></span></div></div>
<ol class="q"><li class="p r">15<ul><li class="p v">16</li></ul></li><li class=li>17</li></ol>
<div class="q"><svg width=40 height=20><defs><g id=sym><rect class="r v" width=9 height=9 /></g></defs><use href=#sym class="red" /><use href=#sym /><use href=#alt /></svg></div>
<div class="a"><p class="v deep">18</p></div><div class="av"><div><p class="v">19</p></div></div>
<div class="q" id=host><p class="r v" slot=s>slotted</p><p class="u">default</p></div>
<div id=host2><span class="r v">light</span></div>
<details open class="q"><summary class=r>sum</summary><p class="r u">content</p></details>
</div><script>
let seed = 1;
const below = n => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) % n; };
const pick = list => list[below(list.length)];
const root = document.getElementById('root');
const shared = '@container (min-width: 250px) { .r, ::slotted(.r) { color: purple } } .v { margin-left: var(--a) } .u { width: 10cqw }';
document.getElementById('host').attachShadow({mode: 'open'}).innerHTML =
  `<style>${shared} .box { container-type: inline-size; --b: teal } :host(.big) .box { container-type: normal }</style>` +
  '<div class=box><slot name=s></slot><p class="r v">in</p></div><div><slot></slot></div>';
document.getElementById('host2').attachShadow({mode: 'open'}).innerHTML =
  `<style>${shared} :host { --a: 7px } :host(.red) { container-type: inline-size }</style><div class="r">shadow <slot></slot></div><p class="u v">end</p>`;
const pristine = root.cloneNode(true);
const styles = ['container-type:inline-size', 'container-type:size;height:80px', 'container-type:normal', 'container-name:side', 'width:150px', 'width:350px',
  'width:60%', '--a:3px', '--a:4px', '--b:green', '--c:pink', '--b:inherit', '--a:10cqw', '--len:1em', '--own:red', 'color:blue', 'color:inherit', 'font-size:17px',
  'font-size:2em', 'font-weight:bold', 'line-height:2', 'display:none', 'display:inline', 'display:flex', 'display:block', 'display:contents',
  'user-select:all', 'padding:1em', 'border:2px solid blue', 'margin-left:5px', 'visibility:hidden', 'text-align:right', 'direction:rtl',
  'opacity:0.5', 'width:30cqw', 'color:var(--b)', 'transition:color 40ms', 'position:absolute', 'list-style-type:none', 'cursor:pointer', ''];
const classes = ['q', 'qs', 'qn', 'qo', 'r', 'p', 'd', 'u', 'i', 'e', 'l', 'v', 'w', 'x', 'y', 'o', 'z', 's', 'b', 'cc', 'n', 'f', 'g', 'li', 't', 'a', 'av',
  'big', 'red', 'rtl', 'narrow', 'pre', 'deep', 'in', 'c'];
function one() {
  const all = [...root.querySelectorAll('*')];
  if (all.length < 30) { root.replaceChildren(...pristine.cloneNode(true).childNodes); return; }
  // High elements often: their changes reach many others.
  const e = pick([pick(all), pick(all), pick([...root.children]), root, document.body]);
  const inner = [...document.getElementById('host')?.shadowRoot?.querySelectorAll('*') ?? [], ...document.getElementById('host2')?.shadowRoot?.querySelectorAll('*') ?? []];
  const find = s => { const all = root.querySelectorAll(s); return all.length ? pick([...all]) : null; };
  switch (below(18)) {
    case 0: case 1: case 2: e.style.cssText = pick(styles) + ';' + pick(styles); break;
    case 3: e.removeAttribute('style'); break;
    case 4: case 5: case 6: e.classList.toggle(pick(classes)); break;
    case 7: if (e != root && e != document.body) e.remove(); break;
    case 8: if (all.length < 300 && e != root && e != document.body) e.after(e.cloneNode(true)); break;
    case 9: { const to = pick(all); if (e != root && e != document.body && !e.contains(to)) to.prepend(e); break; }
    case 10: { const s = root.querySelector('[slot]') ?? root.querySelector('#host > *'); if (s) s.slot = s.slot ? '' : 's'; break; }
    case 11: if (inner.length) { const s = pick(inner); if (s.localName != 'style') s.style.cssText = pick(styles); } break;
    case 12: if (inner.length) { const s = pick(inner); if (s.localName != 'style') s.classList.toggle(pick(classes)); } break;
    case 13: { const d = root.querySelector('details'); if (d) d.open = !d.open; else e.style.setProperty('--' + pick('abc'), pick(['1px', 'red', ''])); break; }
    case 14: { const name = pick(['title', 'data-k']); e.toggleAttribute(name); break; }
    case 15: find('use')?.setAttribute('href', pick(['#sym', '#alt', '#none'])); break;
    case 16: { const g = find('defs > g'); if (!g) break;
      switch (below(5)) {
        case 0: g.id = pick(['sym', 'alt']); break;
        case 1: if (g.childElementCount < 4) g.append((g.firstElementChild ?? root.querySelector('use')).cloneNode(true)); break;
        case 2: g.lastElementChild?.remove(); break;
        case 3: g.firstElementChild?.classList.toggle(pick(classes)); break;
        case 4: { const copy = g.cloneNode(true); copy.id = pick(['sym', 'alt']); if (g.parentNode.childElementCount < 4) g.before(copy); else g.remove(); }
      } break; }
    case 17: { const sheet = document.getElementById('late'); if (sheet) { sheet.remove(); break; }
      const s = document.createElement('style'); s.id = 'late'; document.head.append(s);
      s.textContent = pick(['.v + .v em { color: lime }', '[data-k] ~ div .r { text-indent: 5px }', '@container (width > 99px) { .l { color: aqua } }']); break; }
  }
}
// Sometimes several changes with a forced style or layout between them.
function change(s) { seed = s; const n = 1 + below(3);
  for (let i = 0; i < n; i++) { one(); const k = below(6); if (k == 0) root.getBoundingClientRect(); if (k == 1) getComputedStyle(pick([root, ...root.querySelectorAll('*')])).color; }
  return root.childElementCount; }
</script>"#;

/// Loads the page and makes `steps` changes; each one is followed by a frame.
/// Returns the targeted and the full restyles. Every other seed has no
/// animations and no transitions: then the check also compares what the styles
/// read of the containers.
fn session(seed: u32, steps: u32) -> (u32, u32) {
    let html = if seed.is_multiple_of(2) {
        PAGE.replace("animation: ", "x: ")
            .replace("transition", "x-transition")
    } else {
        PAGE.to_owned()
    };
    let mut page = new_page(Arc::new(OnePage::new(&html)), 1, VIEW);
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
    let counts = page.flush_counters();
    let targeted = counts.dom_restyles.targeted + counts.container_restyles.targeted;
    let full = counts.style_runs
        - targeted
        - counts.state_restyles.targeted
        - counts.state_restyles.nothing
        - counts.dom_restyles.nothing
        - counts.container_restyles.nothing;
    (targeted, full)
}

/// A change that no script makes, in some of the steps.
fn from_the_browser(page: &mut Page, number: u32) {
    let (x, y) = ((number % 890) as f32, (number / 7 % 690) as f32);
    match number % 7 {
        0 => page.set_viewport(Size::new(300.0 + x, 300.0 + y), 1.0),
        1 => page.set_viewport(VIEW, 1.0),
        2 => {
            page.mouse_move(x, y);
        }
        _ => {}
    }
}

#[test]
fn restyles_of_containers_and_inherited_values_equal_full_restyles() {
    swb_engine::set_restyle_check(true);
    // `SWB_ORACLE_SEEDS=FIRST..LAST`: other seeds, for a long run by hand.
    let seeds = std::env::var("SWB_ORACLE_SEEDS").ok().and_then(|text| {
        let (first, last) = text.split_once("..")?;
        Some(first.parse().ok()?..=last.parse().ok()?)
    });
    let runs = on_page_threads(
        seeds
            .unwrap_or(1..=8)
            .map(|seed: u32| move || session(seed, 60)),
    );
    let (targeted, full) = runs
        .into_iter()
        .fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
    eprintln!("{targeted} targeted, {full} full restyles");
    assert!(targeted > 400 && targeted > 2 * full, "{targeted} {full}");
}
