//! What a targeted restyle leaves alone (M30 step 8b; ADR 0041 and 0042,
//! amendments of that step): the numbers of restyled elements after changes of
//! inherited values, custom properties, siblings and `use` originals. Each
//! result is also compared with a full restyle.

use swb_css::MediaEnvironment;
use swb_dom::{Document, parse_html};

use super::dom_tests::dom_change;
use super::targeted::Restyle;
use super::test_util::*;
use super::*;

/// The elements that setting the attribute `name` of `#id` restyles.
fn after(html: &str, css: &str, (id, name, value): (&str, &str, &str)) -> usize {
    let (result, _, _) = dom_change(html, css, |doc| {
        let target = node(doc, id);
        doc.set_attr(target, name, value).expect("an attribute");
    });
    restyled(&result)
}

const TREE: &str = "<!DOCTYPE html><body><div id=p class=p><div id=a class=a><b id=b class=b>b</b>\
    <i id=i class=i>i</i></div><p id=q class=q>q</p></div></body>";

#[test]
fn only_what_children_take_restyles_them() {
    // (Each time the element itself is one of them.)
    for (style, css, count) in [
        ("margin-left: 3px", "", 1),
        ("background: red", "", 1),
        ("color: red", "", 5),
        ("margin-left: 3px", ".a { margin-left: inherit }", 2),
        ("margin-left: 3px", ".a, .b { margin-left: inherit }", 3),
        // The box of the parent decides about that of the child.
        ("display: flex", "", 3),
        ("user-select: none", "", 5),
    ] {
        assert_eq!(
            after(TREE, css, ("p", "style", style)),
            count,
            "{style}, {css}"
        );
    }
}

/// An element whose rules read no `var()` takes the new map without a match.
#[test]
fn custom_properties_restyle_their_readers() {
    for (css, count) in [
        ("", 1),
        (".b { color: var(--x) }", 2),
        (".b { color: var(--y, red) }", 2),
        (".a { --z: 1 }", 2),
        (".a { --x: 1 } .b { width: var(--x) }", 2),
        (".b::before { content: var(--x) }", 2),
        // `#b` takes the color that its parent reads, and so does `#i`.
        (".a { color: var(--x) }", 4),
        ("@property --x { syntax: '*'; inherits: false }", 1),
    ] {
        let count_of = |value| after(TREE, css, ("p", "style", value));
        assert_eq!(count_of("--x: blue"), count, "{css}");
    }
}

#[test]
fn a_custom_property_reaches_every_map() {
    let (_, map, doc) = dom_change(TREE, "", |doc| {
        let p = node(doc, "p");
        doc.set_attr(p, "style", "--x: 7").expect("a style");
    });
    for id in ["p", "a", "b", "i", "q"] {
        let style = map.get(node(&doc, id)).expect("a style");
        let custom = style.custom_properties.as_ref().expect("a map");
        assert!(custom.get("--x").is_some(), "{id}");
    }
    let body = map.get(node(&doc, "p")).expect("a style");
    let child = map.get(node(&doc, "b")).expect("a style");
    let of = |s: &ComputedStyle| s.custom_properties.as_ref().map(Arc::as_ptr);
    assert_eq!(of(body), of(child), "one map for all");
}

/// A selector with a sibling before the last step down reaches only below the
/// siblings that it names.
#[test]
fn siblings_on_the_way_bound_the_reach() {
    let html = "<!DOCTYPE html><body><input id=c class=c><div id=x class=x><b>1</b><b>2</b></div>\
                <div id=y class=y><b>3</b><b>4</b></div><div class=x><b>5</b></div></body>";
    let css = ".c[data-on] ~ .x b { color: red }";
    assert_eq!(after(html, css, ("c", "data-on", "")), 4);
    let css = ".c[data-on] ~ * b { color: red }";
    assert_eq!(after(html, css, ("c", "data-on", "")), 6);
    // (A subject without a key: the sibling itself is restyled too.)
    let css = ".c[data-on] ~ :is(.y, .z) :first-child { color: red }";
    assert_eq!(after(html, css, ("c", "data-on", "")), 4);
}

/// The ordinal of a list item that is a `details` element stays when its
/// pseudo-elements are styled again without a pass over the counters.
#[test]
fn a_details_list_item_keeps_its_number() {
    let html = "<!DOCTYPE html><ol><li>1<li>2</li><details id=d class=d>x</details></ol>";
    let css = ".d { display: list-item } .d.e { color: red }";
    let (result, map, doc) = dom_change(html, css, |doc| {
        let d = node(doc, "d");
        doc.set_attr(d, "class", "d e").expect("a class");
    });
    assert!(restyled(&result) >= 1);
    assert_eq!(map.list_item_ordinal(node(&doc, "d")), Some(3));
}

/// True if the restyle kept the boxes of the page (it made no new instances).
fn keeps_boxes(result: &Restyle) -> bool {
    matches!(
        result,
        Restyle::Done { paint: Some(_), .. } | Restyle::Done { changed: false, .. }
    )
}

/// The copies of `use` are made again if their original changes, also below
/// `display: none`, and stay for other changes.
#[test]
fn use_instances_stay_for_other_changes() {
    let html = "<!DOCTYPE html><div id=h class=h><svg><defs><g id=g><rect id=r class=r /></g></defs>\
                </svg></div><svg><use id=u href=#g /></svg><p id=q class=q>q</p>\
                <div class=h><b id=b>b</b></div>";
    let css = ".h { display: none } .on { color: red; fill: red }";
    let set = |id: &'static str| {
        move |doc: &mut Document| {
            let target = node(doc, id);
            doc.set_attr(target, "class", "on").expect("a class");
        }
    };
    let (result, map, doc) = dom_change(html, css, set("r"));
    assert!(!keeps_boxes(&result));
    let instance = map
        .use_instance(None, node(&doc, "u"))
        .expect("an instance");
    let copy = map
        .style_in(Some(instance), node(&doc, "r"))
        .expect("a style");
    let initial = ComputedStyle::initial();
    assert_ne!(copy.fill, initial.fill, "the copy has the new fill");
    for id in ["q", "b"] {
        assert!(keeps_boxes(&dom_change(html, css, set(id)).0), "{id}");
    }
}

/// `passes_same_longhands` says what `inherit_from` does, and that `auto` as
/// `user-select` takes `none` and `all` from the parent.
#[test]
fn what_a_style_passes_on() {
    let doc = parse_html("<!DOCTYPE html><div id=p>p</div>");
    let env = MediaEnvironment::default();
    let style = |declaration: &str| {
        let st = stylist(&doc, &format!("#p {{ {declaration} }}"));
        let styles = compute_element_styles(
            &doc,
            &st,
            &env,
            &ElementStates::default(),
            &base(),
            node(&doc, "p"),
        );
        Arc::clone(&styles.last().expect("a style").1)
    };
    let plain = style("");
    let (mut passed, mut kept) = (0, 0);
    for declaration in [
        "color: red",
        "font-size: 20px",
        "font-family: serif",
        "font-weight: 700",
        "font-style: italic",
        "font-stretch: 75%",
        "font-variant-caps: small-caps",
        "font-feature-settings: 'liga' 0",
        "font-kerning: none",
        "line-height: 2",
        "letter-spacing: 2px",
        "word-spacing: 2px",
        "text-align: center",
        "text-align-last: center",
        "text-indent: 3px",
        "text-transform: uppercase",
        "text-shadow: 1px 1px red",
        "text-rendering: optimizeSpeed",
        "white-space: pre",
        "word-break: break-all",
        "overflow-wrap: anywhere",
        "hyphens: none",
        "tab-size: 3",
        "direction: rtl",
        "writing-mode: vertical-rl",
        "visibility: hidden",
        "cursor: pointer",
        "pointer-events: none",
        "user-select: none",
        "user-select: all",
        "user-select: text",
        "caret-color: red",
        "scrollbar-color: red blue",
        "accent-color: red",
        "color-scheme: dark",
        "quotes: 'a' 'b'",
        "list-style-type: square",
        "list-style-position: inside",
        "border-collapse: collapse",
        "border-spacing: 3px",
        "caption-side: bottom",
        "empty-cells: hide",
        "fill: red",
        "stroke: red",
        "stroke-width: 3px",
        "image-rendering: pixelated",
        "-webkit-text-fill-color: red",
        "-webkit-text-stroke: 1px red",
        "margin: 3px",
        "display: flex",
        "opacity: 0.5",
        "width: 3px",
        "background: red",
        "transition: color 1s",
        "container-type: inline-size",
    ] {
        let style = style(declaration);
        let same = ComputedStyle::inherit_from(&style) == ComputedStyle::inherit_from(&plain)
            && !matches!(declaration, "user-select: none" | "user-select: all");
        assert_eq!(plain.passes_same_longhands(&style), same, "{declaration}");
        *(if same { &mut kept } else { &mut passed }) += 1;
    }
    assert!(passed > 30 && kept > 5, "{passed} {kept}");
}
