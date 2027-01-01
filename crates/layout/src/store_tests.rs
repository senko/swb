//! Tests of the layout with a store (`store.rs`, ADR 0080): each layout of a
//! changed document is compared with a full layout in every field, and the
//! counts of the store show that it computed only what changed. The oracle
//! makes random changes, with fixed seeds, on pages with every layout mode.

use swb_dom::{Document, NodeId, parse_html};
use swb_style::StyleMap;
use swb_text::FontContext;

use crate::box_tree::{IndependentBox, Part, walk};
use crate::test_support::{TestControls, styles_at};
use crate::{
    FragmentTree, LayoutInput, LayoutStore, NoReplacedSizes, Size, StoreStats, layout,
    layout_with_store,
};

/// A document that is laid out again after changes.
struct Page {
    doc: Document,
    styles: Option<StyleMap>,
    fonts: FontContext,
    store: LayoutStore,
    viewport: Size,
    scale: f32,
}

impl Page {
    fn new(html: &str) -> Self {
        let mut page = Page {
            doc: parse_html(html),
            styles: None,
            fonts: FontContext::for_tests(),
            store: LayoutStore::default(),
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        };
        page.store.keep_small = true;
        let stats = page.update();
        assert_eq!((stats.reused, stats.repeated), (0, false));
        page
    }

    fn node(&self, id: &str) -> NodeId {
        self.doc.element_by_id(id).expect("the element")
    }

    fn style(&mut self, id: &str, style: &str) {
        let node = self.node(id);
        self.doc.set_attr(node, "style", style).expect("an element");
    }

    /// Lays the document out with the store and without, and compares.
    fn try_update(&mut self) -> Result<StoreStats, String> {
        let styles = styles_at(&self.doc, self.scale, self.viewport, self.styles.as_ref());
        let input = LayoutInput {
            document: &self.doc,
            styles: &styles,
            viewport: self.viewport,
            scale: self.scale,
            replaced: &NoReplacedSizes,
            controls: &TestControls(&self.doc),
            smil: None,
        };
        let tree: FragmentTree = layout_with_store(&input, &mut self.fonts, &mut self.store);
        let full = layout(&input, &mut self.fonts);
        let difference = tree.first_layout_difference(&full);
        self.styles = Some(styles);
        match difference {
            None => Ok(self.store.stats()),
            Some(difference) => Err(difference),
        }
    }

    fn update(&mut self) -> StoreStats {
        self.try_update().expect("the layout equals a full layout")
    }
}

const FLEX: &str = "<!DOCTYPE html><body><div style='display:flex'>\
    <div id=a><p id=p>one</p></div><div id=b><p>two</p></div>\
    <div id=c><div style='display:flex'><div id=d>three</div><div>four</div></div></div></div>";

#[test]
fn an_unchanged_document_computes_nothing() {
    let mut page = Page::new(FLEX);
    let stats = page.update();
    assert_eq!((stats.reused, stats.computed), (1, 0));
}

#[test]
fn a_change_computes_the_boxes_around_it_only() {
    let mut page = Page::new(FLEX);
    let full = page.store.stats().computed;
    page.style("d", "padding: 3px");
    let changed = page.update();
    assert!(changed.reused > 0);
    // The other items of both containers keep their results.
    page.style("p", "padding: 3px");
    let outer = page.update();
    assert!(outer.computed < changed.computed, "{outer:?} {changed:?}");
    assert!(changed.computed < full, "{changed:?} {full}");
}

#[test]
fn a_moved_or_new_sibling_leaves_the_results_of_the_others() {
    let items = "<div><p>item</p></div>".repeat(50);
    let mut page = Page::new(&format!(
        "<!DOCTYPE html><body><div id=f style='display:flex; flex-wrap:wrap'>\
         <div id=first>first</div>{items}<div id=last>last</div></div>"
    ));
    let (flex, first, last) = (page.node("f"), page.node("first"), page.node("last"));
    page.doc
        .insert_before(flex, last, Some(first))
        .expect("moves");
    let stats = page.update();
    assert!(stats.computed < 12, "{stats:?}");
    page.doc.remove(first);
    let stats = page.update();
    assert!(stats.computed < 12, "{stats:?}");
}

#[test]
fn a_change_of_a_global_forgets_the_last_layout() {
    let mut page = Page::new(FLEX);
    page.scale = 1.5;
    assert_eq!(page.update().reused, 0);
    assert!(page.update().reused > 0);
    page.fonts
        .set_web_fonts(vec![swb_text::WebFontFace::default()]);
    assert_eq!(page.update().reused, 0);
    page.doc.quirks_mode = swb_dom::QuirksMode::Quirks;
    assert_eq!(page.update().reused, 0);
    page.store.clear();
    assert_eq!(page.update().reused, 0);
}

#[test]
fn a_viewport_change_keeps_what_does_not_depend_on_it() {
    let mut page = Page::new(
        "<!DOCTYPE html><body><div style='width:300px'><div style='display:flex'>\
         <div>a</div><div>b</div></div></div>",
    );
    page.viewport = Size::new(700.0, 500.0);
    let stats = page.update();
    assert!(stats.reused > 0 && stats.computed > 0, "{stats:?}");
}

#[test]
fn content_sizes_follow_the_height_that_percentages_resolve_against() {
    let mut page = Page::new(
        "<!DOCTYPE html><body><div id=f style='display:flex;height:40px'>\
         <div style='height:100%'>\
         <svg viewBox='0 0 3 1' style='height:100%'></svg></div><div>b</div></div>",
    );
    for height in [80, 40, 20] {
        page.style("f", &format!("display:flex;height:{height}px"));
        page.update();
    }
}

/// The results in the boxes between two layouts: of the boxes with a small
/// layout around them, and of the others (the most of one box).
fn kept(page: &Page) -> (usize, usize) {
    let (mut inside, mut most) = (0, 0);
    let root = page.store.boxes.as_ref().and_then(|b| b.root.as_ref());
    let root = root.expect("the last box tree");
    let each_box = |ib: &IndependentBox, in_small: bool| {
        let (layouts, sizes, lasting) = ib.cache.counts();
        assert!(layouts <= 4 && sizes <= 2 && lasting, "{layouts} {sizes}");
        if in_small {
            inside += layouts + sizes;
        } else {
            most = most.max(layouts);
        }
        in_small || ib.cache.is_small()
    };
    walk(Part::Box(root), false, each_box, |_, _| {});
    (inside, most)
}

#[test]
fn few_results_stay_between_two_layouts() {
    // Each position beside the floats gives another width of the box.
    let floats = "<div style='float:left;clear:left;height:9px;width:5%'></div>\
        <div style='float:left;clear:left;height:9px;width:10%'></div>"
        .repeat(10);
    let words = "<p>word word</p>".repeat(40);
    let mut page = Page::new(&format!(
        "<!DOCTYPE html><body>{floats}<div style='overflow:hidden;min-width:700px'>{words}</div>\
         <div style='columns:2'><div style='display:flex'>{words}</div></div>\
         <div id=f style='display:flex'><div><div style='display:flex'><b>a</b><b>b</b></div>\
         </div><div>{words}</div></div>"
    ));
    page.store.keep_small = false;
    for width in [800, 500, 300] {
        page.style("f", &format!("display:flex;width:{width}px"));
        assert!(page.update().reused > 0 || width == 800);
        let (inside, most) = kept(&page);
        assert_eq!(inside, 0);
        assert!(most > 0);
    }
}

/// Changes that no style shows: the box tree has them.
#[test]
fn a_change_of_an_attribute_or_a_text_drops_the_results_of_its_box() {
    let html = "<body><table><tr><td id=cell>a</td></tr><tr><td>b</td><td>c</td></tr></table>\
        <table><tr><td id=quirk width=5>some long text</td></tr></table>\
        <ol id=list><li id=item>one</li><li>two</li></ol>\
        <input id=field value=x><textarea id=area>t</textarea>\
        <svg id=svg width=50 height=50><rect id=rect width=5 height=5 /></svg>\
        <canvas id=canvas width=20 height=20></canvas><p id=p>ab<b>c</b></p><details id=details>\
        <summary>s</summary>t</details><div id=div>x</div>";
    let attributes = [
        ("cell", "colspan", "2"),
        ("cell", "rowspan", "2"),
        ("quirk", "nowrap", ""),
        ("list", "start", "1000"),
        ("item", "value", "55555"),
        ("field", "value", "y"),
        ("field", "size", "3"),
        ("field", "checked", ""),
        ("area", "rows", "5"),
        ("svg", "viewBox", "0 0 10 10"),
        ("rect", "height", "7"),
        ("canvas", "width", "31"),
        ("details", "open", ""),
        ("div", "title", "none"),
    ];
    for doctype in ["", "<!DOCTYPE html>"] {
        let mut page = Page::new(&format!("{doctype}{html}"));
        for (id, name, value) in attributes {
            let node = page.node(id);
            page.doc.set_attr(node, name, value).expect("an element");
            page.update();
        }
        // The same text in other nodes.
        let bold = page.doc.children(page.node("p")).last().expect("a child");
        let text = page.doc.children(page.node("p")).next().expect("a child");
        let inner = page.doc.children(bold).next().expect("a child");
        page.doc.set_data(text, "a").expect("a text");
        page.doc.set_data(inner, "bc").expect("a text");
        page.update();
        let stats = page.update();
        assert_eq!(stats.computed, 0);
    }
}

/// Tables with 1.1 million collapsed borders each: the limit of a pass is two
/// million. The first table of the document takes them.
#[test]
fn a_pass_that_reaches_a_limit_uses_no_results_and_leaves_none() {
    let columns = "<col span=1000 style='border:1px solid'>".repeat(5);
    let rows = "<tr><td>x</td></tr>".repeat(109);
    let mut page = Page::new(&format!(
        "<!DOCTYPE html><body><p id=p>x</p>\
         <table id=t style='border-collapse:collapse; table-layout:fixed; width:1px'>\
         {columns}{rows}</table>"
    ));
    assert!(page.update().reused > 0);
    let (body, table) = (page.doc.body().expect("body"), page.node("t"));
    let copy = page.doc.clone_node(table, NodeId::DOCUMENT, true);
    let copy = copy.expect("copies").root;
    page.doc
        .insert_before(body, copy, Some(table))
        .expect("inserts");
    // The results of the second table are those of a table within the limit.
    assert!(page.update().repeated);
    for _ in 0..2 {
        let stats = page.update();
        assert_eq!((stats.reused, stats.repeated), (0, false));
    }
    page.doc.remove(copy);
    assert_eq!(page.update().reused, 0);
    assert!(page.update().reused > 0);
}

/// Pseudo-random numbers (xorshift) with a fixed seed.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % (n.max(1) as u64)).expect("below n")
    }

    fn pick<'a, T: ?Sized>(&mut self, list: &[&'a T]) -> &'a T {
        list[self.below(list.len())]
    }
}

/// A part with each layout mode. The items have texts, so that sizes depend on
/// the content.
const PARTS: [&str; 16] = [
    "<div class=s><p>A paragraph of text with <b>bold</b> and <i>italic</i> words.</p>\
     <p>Another <span>one <span>nested</span></span>.</p></div>",
    "<div class=s><div style='float:left;width:60px;height:50px'>f</div>\
     <div style='float:right;width:30%'>g h i</div><p>Text beside the floats, \
     which is long enough to go around them.</p><div style='overflow:hidden'>root</div>\
     <div style='clear:both'>clear</div></div>",
    "<div class=s style='display:flex'><div>one</div><div style='flex:1'><p>two words</p></div>\
     <div><div style='display:flex;flex-direction:column'><div>x</div><div>y z</div></div></div></div>",
    "<div class=s style='display:flex;flex-wrap:wrap;height:120px'><div style='height:50%'>a\
     </div><div style='width:50%'>b c d</div>text<div style='align-self:end'>e</div></div>",
    "<div class=s style='display:grid;grid-template-columns:1fr auto 2fr;gap:5px'><div>a b c</div>\
     <div style='grid-row:span 2'>d</div><div>e f</div><div style='height:100%'><p>g</p></div></div>",
    "<table class=s><caption>cap tion</caption><colgroup><col style='width:30%'><col></colgroup>\
     <tr><td>a</td><td rowspan=2>b <b>c</b></td></tr><tr><td><table><tr><td>in</td></tr></table>\
     </td></tr><tbody style='height:60px'><tr><th colspan=2>head</th></tr></tbody></table>",
    "<table class=s style='border-collapse:collapse'><tr><td style='border:1px solid'>a</td>\
     <td style='border:4px solid red'>b</td></tr><tr><td>c</td><td style='height:50%'>\
     <div style='height:100%'>d</div></td></tr></table>",
    "<div class=s style='columns:3;column-gap:10px'><p>Text in columns, which breaks in the \
     middle of this paragraph.</p><div style='column-span:all'>spanner</div><p>And more text \
     in columns after the spanner.</p><div style='display:flex'><div>f</div></div></div>",
    "<div class=s style='position:relative'><div style='position:absolute;right:5px;top:10%'>abs \
     <div style='position:absolute;left:100%'>in</div></div><p>text <span style='position:relative'>\
     r<span style='position:absolute;top:4px'>s</span></span></p>\
     <div style='position:fixed;bottom:0;right:0'>fixed</div>\
     <div style='position:sticky;top:0'>sticky</div></div>",
    "<div class=s><details open><summary>Sum</summary><p>content <i>x</i></p>\
     <div style='position:absolute'>a</div></details><details><summary>T</summary>hid den\
     <div style='display:flex'><p>y</p></div></details></div>",
    "<div class=s>Field <input value=text> <input type=checkbox> <button>Press <b>me</b></button>\
     <select><option>one<option>two long</select> <textarea>some text</textarea></div>",
    "<div class=s>Icon <svg width=20 height=20 viewBox='0 0 10 10'><rect width=5 height=5 \
     fill=red /><text x=1 y=5>t</text></svg> and <span style='display:inline-block;width:30%'>\
     inline block</span> <img width=20 height=10> <span style='display:contents'>con <b>t</b>\
     <p>ents</p></span></div>",
    "<ul class=s><li>one</li><li style='list-style-position:inside'>two<ul><li>three</li></ul></li>\
     <li style='display:flex;list-style:square'><p>x</p></li></ul>",
    "<div class=s><div style='display:-webkit-box;-webkit-box-orient:vertical;overflow:hidden;\
     -webkit-line-clamp:2'><p>Lines that the clamp cuts after the second one, if the box is \
     narrow enough for that.</p><p>more</p></div><div style='aspect-ratio:3;width:30%'>ratio \
     </div><div style='container-type:inline-size'>contained</div>\
     <div style='display:flex;flex-direction:column;height:80px'><div style='flex:1;min-height:0;\
     overflow:auto'><p>s</p><p>s</p><p>s</p><p>s</p></div></div></div>",
    "<div class=s style='display:flex;height:40px'><div style='height:50%'><svg viewBox='0 0 3 1' \
     style='height:100%'></svg></div><div style='display:flex'><div><canvas width=30 height=10 \
     style='height:100%'></canvas></div></div><div style='float:left;height:100%'><div \
     style='height:50%'><canvas width=9 height=3 style='height:100%'></canvas></div></div></div>",
    "<div class=s style='width:max-content'><div style='display:flex'><table><tr><td \
     style='width:80%'>a</td><td>b c</td></tr></table></div><table style='width:fit-content'><tr>\
     <td style='width:30%'>d</td><td><div style='float:left'>e</div><div style='float:left'>f g \
     </div></td></tr></table><ol start=5><li value=99>h</li></ol></div>",
];

const STYLES: [&str; 52] = [
    "display:flex",
    "display:inline-flex",
    "display:flex;flex-direction:column;height:90px",
    "display:grid",
    "display:grid;grid-template-columns:1fr 1fr;justify-items:center",
    "display:block",
    "display:inline",
    "display:inline-block",
    "display:flow-root",
    "display:contents",
    "display:none",
    "display:table",
    "display:table-cell",
    "display:table-row",
    "display:list-item",
    "float:left",
    "float:right;margin:4px",
    "clear:both",
    "position:absolute",
    "position:absolute;left:10%;top:5px;width:50%",
    "position:absolute;inset:0",
    "position:relative",
    "position:relative;top:10%;left:3px",
    "position:fixed;top:1px",
    "position:sticky;top:0",
    "columns:2",
    "columns:2;height:60px",
    "column-span:all",
    "width:50%",
    "width:min-content",
    "width:120px",
    "height:50%",
    "height:44.5px",
    "min-height:60px",
    "max-width:80px",
    "overflow:hidden",
    "overflow:auto;height:30px",
    "margin:10px 0 -5px",
    "margin:auto",
    "padding:5%",
    "border:3px solid",
    "aspect-ratio:2",
    "color:blue",
    "font-size:20px",
    "text-align:center",
    "white-space:nowrap;text-overflow:ellipsis;overflow:hidden",
    "flex:2",
    "order:-1;align-self:center",
    "contain:size;width:30px",
    "transform:translate(5px)",
    "vertical-align:top",
    "direction:rtl",
];

const TEXTS: [&str; 6] = [
    "",
    "x",
    "word",
    "some more words",
    "a text that is long enough for several lines in most of the boxes of the page",
    " ",
];

/// Makes one random change. Returns what it did.
fn change(page: &mut Page, random: &mut Random) -> String {
    let doc = &mut page.doc;
    let body = doc.body().expect("body");
    let all: Vec<NodeId> = doc.descendants(body).skip(1).collect();
    let elements: Vec<NodeId> = all
        .iter()
        .copied()
        .filter(|&n| doc.element(n).is_some())
        .collect();
    let texts: Vec<NodeId> = all
        .iter()
        .copied()
        .filter(|&n| doc.element(n).is_none())
        .collect();
    let Some(&node) = elements.get(random.below(elements.len())) else {
        return "nothing".to_owned();
    };
    match random.below(14) {
        0..=4 => {
            let style = [random.pick(&STYLES), random.pick(&STYLES)].join(";");
            doc.set_attr(node, "style", &style).expect("an element");
            format!("style of {node:?}: {style}")
        }
        5 => {
            doc.remove_attr(node, "style");
            format!("no style of {node:?}")
        }
        6 | 7 => {
            let Some(&text) = texts.get(random.below(texts.len())) else {
                return "nothing".to_owned();
            };
            let data = random.pick(&TEXTS);
            doc.set_data(text, data).expect("a text");
            format!("text of {text:?}: {data}")
        }
        8 if all.len() < 400 => {
            let copy = doc
                .clone_node(node, NodeId::DOCUMENT, true)
                .expect("copies");
            let target = elements[random.below(elements.len())];
            let parent = doc.parent(target).expect("in the body");
            doc.insert_before(parent, copy.root, Some(target))
                .expect("inserts");
            format!("copy of {node:?} before {target:?}")
        }
        8 | 9 => {
            doc.remove(node);
            format!("removal of {node:?}")
        }
        10 => {
            let parent = elements[random.below(elements.len())];
            match doc.append_child(parent, node) {
                Ok(()) => format!("{node:?} moves into {parent:?}"),
                Err(_) => "nothing".to_owned(),
            }
        }
        11 => {
            let (name, value) = *random.pick(&[
                &("value", "another value"),
                &("open", ""),
                &("checked", ""),
                &("colspan", "2"),
                &("class", "k"),
                &("class", "s"),
                &("width", "33"),
                &("viewBox", "0 0 20 5"),
            ]);
            if doc.element(node).is_some_and(|e| e.has_attr(name)) {
                doc.remove_attr(node, name);
            } else {
                doc.set_attr(node, name, value).expect("an element");
            }
            format!("{name} of {node:?}")
        }
        12 => {
            let widths = [800.0, 500.0, 333.3];
            page.viewport.width = widths[random.below(widths.len())];
            format!("the viewport: {:?}", page.viewport)
        }
        _ => {
            let scales = [1.0, 1.0, 1.25, 2.0];
            page.scale = scales[random.below(scales.len())];
            format!("the scale: {}", page.scale)
        }
    }
}

const CSS: &str = "body { margin: 4px } .k { padding: 2px; color: green } \
    .k > * { margin-top: 3px } .s { margin: 6px 0 } .s:empty { height: 5px } \
    .k::before { content: 'before '; } .s::after { content: ''; display: block; clear: both }";

/// Runs `steps` random changes on a page with the parts `parts`.
fn run_oracle(seed: u64, steps: usize, doctype: &str) -> StoreStats {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut html = format!("{doctype}<style>{CSS}</style><body>");
    for _ in 0..4 {
        html.push_str(random.pick(&PARTS));
    }
    let mut page = Page::new(&html);
    // Every second page drops the results in small boxes, as
    // documents do.
    page.store.keep_small = seed.is_multiple_of(2);
    let mut log = Vec::new();
    let mut total = StoreStats::default();
    for step in 0..steps {
        log.push(change(&mut page, &mut random));
        if random.below(4) == 0 {
            log.push(change(&mut page, &mut random));
        }
        match page.try_update() {
            Ok(stats) => {
                total.reused += stats.reused;
                total.computed += stats.computed;
            }
            Err(difference) => panic!(
                "seed {seed}, step {step}: {difference}\n{}\nof {html}",
                log.join("\n")
            ),
        }
    }
    total
}

#[test]
fn random_changes_give_the_result_of_a_full_layout() {
    let mut reused = 0;
    for seed in 0..60 {
        reused += run_oracle(seed, 40, "<!DOCTYPE html>").reused;
    }
    assert!(reused > 20_000, "{reused}");
}

#[test]
fn random_changes_give_the_result_of_a_full_layout_in_quirks_mode() {
    for seed in 100..115 {
        run_oracle(seed, 40, "");
    }
}
