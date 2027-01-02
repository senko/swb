//! Tests of the style of one element on demand (ADR 0028 section 9): a chain
//! that starts at an ancestor with a current style gives the styles of a
//! chain from the root, after changes of each kind.

use std::sync::Arc;

use swb_dom::{Document, DomError, NodeId};

use super::DocumentState;
use super::tests::{attach, element, url, walked};

/// Queries the style of every element, in tree order and then in reverse,
/// and compares each with a chain that takes no known style. Elements inside
/// `display: none` are included: the styles of the document do not have them.
fn check(doc: &mut DocumentState, what: &str) {
    doc.process_changes();
    let elements: Vec<NodeId> = doc
        .dom
        .shadow_including_descendants(NodeId::DOCUMENT)
        .filter(|&n| doc.dom.element(n).is_some())
        .collect();
    for &node in elements.iter().chain(elements.iter().rev()) {
        let got = doc.query_element_style(node).expect("a style");
        let env = doc.media_environment();
        let full = swb_style::compute_element_styles_animated(
            &doc.dom,
            doc.stylist.as_ref().expect("a stylist"),
            &env,
            &doc.states,
            doc.base_url.value(),
            node,
            &doc.container_sizes,
            Some(&doc.animations),
            |_| None,
        );
        assert_eq!(full.computed_from, 0);
        let (last, expected) = full.chain.last().expect("the element");
        assert_eq!(*last, node);
        let name = doc.dom.element(node).and_then(|e| e.id()).unwrap_or("-");
        assert!(*got == **expected, "{what}: #{name}");
    }
}

const PAGE: &str = "<!doctype html><style id=css>\
    .gone { display: none } .gone .y { color: red; line-height: 2rem }\
    .on { font-size: 30px; --v: 4px } .on b { padding: var(--v) }\
    p:nth-child(2) { margin: 1em } div:has(> i) { color: blue }\
    p:empty { width: 5em } #c { container-type: inline-size; width: 300px }\
    @container (min-width: 200px) { .in { color: green } }\
    :focus { color: lime } p:focus-within b { color: teal }\
    .contents { display: contents; color: navy }\
    </style>\
    <div id=a class=gone><p id=p1>x</p><p id=p2 class=y>y<b id=b>z</b></p></div>\
    <div id=c><div id=in class=in><div class=gone><b id=deep class=in>d</b></div></div></div>\
    <div id=w class=contents><div id=v class=gone><p id=f tabindex=0>f<b id=g>g</b></p></div></div>\
    <div id=h><b id=slotted>s</b></div>";

type Edit = fn(&mut Document) -> Result<(), DomError>;

fn id(dom: &Document, name: &str) -> NodeId {
    dom.element_by_id(name).unwrap()
}

#[test]
fn chains_from_known_ancestors_equal_full_chains() {
    let edits: &[(&str, Edit)] = &[
        ("class of the element", |d| {
            d.set_attr(id(d, "b"), "class", "on")
        }),
        ("class of an ancestor", |d| {
            d.set_attr(id(d, "p2"), "class", "on")
        }),
        ("class of the root", |d| {
            let root = d.document_element().unwrap();
            d.set_attr(root, "class", "on")
        }),
        ("shown", |d| d.set_attr(id(d, "a"), "class", "")),
        ("hidden again", |d| {
            d.set_attr(id(d, "a"), "class", "gone on")
        }),
        ("style attribute", |d| {
            d.set_attr(id(d, "a"), "style", "font-size: 9px; --v: 2px")
        }),
        ("text", |d| {
            let text = d.children(id(d, "p1")).next().unwrap();
            d.remove(text);
            Ok(())
        }),
        ("insertion", |d| {
            let parent = id(d, "a");
            let new = swb_dom::parse_fragment(d, parent, "<p id=n>n<b>m</b></p>").unwrap();
            let first = d.children(parent).next();
            d.insert_before(parent, new, first)
        }),
        ("insertion for :has", |d| {
            let parent = id(d, "a");
            let new = swb_dom::parse_fragment(d, parent, "<i>i</i>").unwrap();
            d.append_child(parent, new)
        }),
        ("removal", |d| {
            d.remove(id(d, "n"));
            Ok(())
        }),
        ("container", |d| {
            d.set_attr(id(d, "c"), "style", "width: 100px")
        }),
        ("sheet", |d| {
            let text = d.children(id(d, "css")).next().unwrap();
            d.set_data(
                text,
                ".gone { display: none } .gone b { color: gray } .on { top: 1px }",
            )
        }),
    ];
    // Once with current styles before each change, once with styles that are
    // pending all the time.
    for current in [true, false] {
        let mut doc = walked(PAGE, &url());
        attach(
            &mut doc,
            "h",
            "<div class=gone hidden><slot></slot><b class=on>t</b></div>",
        );
        check(&mut doc, "start");
        for (name, edit) in edits {
            if current {
                doc.update_style();
                check(&mut doc, name);
            }
            edit(&mut doc.dom).unwrap();
            check(&mut doc, name);
        }
    }
}

#[test]
fn chains_follow_the_focus_and_the_container_sizes() {
    let mut doc = walked(PAGE, &url());
    let mut fonts = swb_text::FontContext::for_tests();
    doc.update_layout(&mut fonts);
    check(&mut doc, "after a layout");
    let f = element(&doc, "f");
    doc.update_states(|s| s.focus = Some(f));
    check(&mut doc, "focus");
    doc.update_states(|s| s.focus = None);
    check(&mut doc, "no focus");
    let c = element(&doc, "c");
    doc.change_dom(|d| d.set_attr(c, "style", "width: 100px"))
        .unwrap();
    doc.update_layout(&mut fonts);
    check(&mut doc, "a smaller container");
}

/// With current styles, a query of an element below `display: none` cascades
/// only the elements that the restyle gave no style, each once.
#[test]
fn a_chain_cascades_only_elements_without_a_current_style() {
    let html = "<style>.gone { display: none }</style><div><div><div class=gone id=top>\
                <div><b id=b>b</b><i id=i>i</i></div></div></div></div>";
    let mut doc = walked(html, &url());
    doc.update_style();
    let top = element(&doc, "top");
    let known = Arc::clone(doc.styles().unwrap().get(top).unwrap());
    let (b, i) = (element(&doc, "b"), element(&doc, "i"));
    doc.query_element_style(b).unwrap();
    assert_eq!(doc.element_styles.len(), 2);
    doc.query_element_style(i).unwrap();
    assert_eq!(doc.element_styles.len(), 3);
    assert!(Arc::ptr_eq(&known, &doc.query_element_style(top).unwrap()));
    // No restyle runs for many such queries.
    let runs = doc.flushes.style_runs;
    let many = "<p>x</p>".repeat(600);
    doc.change_dom(|d| {
        let new = swb_dom::parse_fragment(d, top, &many).unwrap();
        d.append_child(top, new)
    })
    .unwrap();
    doc.update_style();
    for p in doc.dom.element_children(top).collect::<Vec<_>>() {
        doc.query_element_style(p).unwrap();
    }
    assert_eq!(doc.flushes.style_runs, runs + 1);
}
