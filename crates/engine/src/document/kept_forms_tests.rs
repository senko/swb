//! Tests of the drain that keeps the states of the form controls
//! (`changes.rs`, `forms/changes.rs`): which changes keep them, and that the
//! kept states are those of a rebuild.

use swb_dom::{CustomElementState, Document, DomError, NodeId, local_name};

use super::DocumentState;
use super::tests::{attach, element, html_name, url, walked};

/// A change of the document by a test.
type Edit = fn(&mut Document) -> Result<(), DomError>;

const PAGE: &str = "<form id=f><input id=text value=v><input id=box type=checkbox checked>\
    <input id=r1 type=radio name=r checked><input id=r2 type=radio name=r>\
    <textarea id=area>t</textarea><select id=sel><option id=o1>one<option id=o2>two</select>\
    <fieldset id=fs disabled><button id=b>b</button></fieldset></form>\
    <div id=d><p id=p>x</p></div><div id=e></div><x-a id=x></x-a>";

fn id(dom: &Document, name: &str) -> NodeId {
    dom.element_by_id(name).unwrap()
}

/// The element `name` with `markup` as its new last children.
fn append(dom: &mut Document, name: &str, markup: &str) -> Result<(), DomError> {
    let parent = id(dom, name);
    let fragment = swb_dom::parse_fragment(dom, parent, markup).unwrap();
    dom.append_child(parent, fragment)
}

/// Makes the change and drains it: true if the states were kept. Either way
/// they are those of a rebuild then.
fn kept(doc: &mut DocumentState, edit: Edit) -> bool {
    doc.refresh_forms();
    edit(&mut doc.dom).unwrap();
    doc.process_changes();
    let kept = doc.forms.is_current(doc.dom.generation());
    doc.refresh_forms();
    let forms = doc.forms.value();
    assert_eq!(forms.rebuild_difference(&doc.dom, &doc.seeds), None);
    assert_eq!(
        *doc.states.controls,
        forms.element_states(&doc.dom, &doc.indeterminate, &doc.validity)
    );
    kept
}

/// Runs each change on a new document.
fn check(html: &str, expected: bool, edits: &[(&str, Edit)]) {
    for (name, edit) in edits {
        let mut doc = walked(html, &url());
        assert_eq!(kept(&mut doc, *edit), expected, "{name}");
    }
}

#[test]
fn changes_that_do_not_concern_the_controls_keep_their_states() {
    let edits: &[(&str, Edit)] = &[
        ("class", |d| d.set_attr(id(d, "text"), "class", "c")),
        ("aria", |d| d.set_attr(id(d, "box"), "aria-label", "c")),
        ("data", |d| d.set_attr(id(d, "f"), "data-x", "c")),
        ("another element", |d| d.set_attr(id(d, "d"), "name", "c")),
        ("id", |d| d.set_attr(id(d, "p"), "id", "f")),
        ("id of a control", |d| d.set_attr(id(d, "text"), "id", "t")),
        ("text", |d| {
            let text = d.children(id(d, "p")).next().unwrap();
            d.set_data(text, "y")
        }),
        ("option text", |d| {
            let text = d.children(id(d, "o1")).next().unwrap();
            d.set_data(text, "")
        }),
        ("insertion", |d| append(d, "d", "<div id=n><b>n</b></div>")),
        ("insertion in a form", |d| append(d, "f", "<b>n</b>")),
        ("removal", |d| {
            d.remove(id(d, "d"));
            Ok(())
        }),
        ("shadow root", |d| {
            let (host, init) = (
                id(d, "e"),
                swb_dom::ShadowRootInit {
                    mode: swb_dom::ShadowRootMode::Open,
                    slot_assignment: swb_dom::SlotAssignment::Named,
                    delegates_focus: false,
                    clonable: false,
                    serializable: false,
                },
            );
            d.attach_shadow(host, init, false).unwrap();
            Ok(())
        }),
        ("defined element", |d| {
            d.set_custom_element_state(id(d, "x"), CustomElementState::Custom, None);
            Ok(())
        }),
    ];
    check(PAGE, true, edits);
}

#[test]
fn changes_that_concern_the_controls_rebuild_their_states() {
    let edits: &[(&str, Edit)] = &[
        ("value", |d| d.set_attr(id(d, "text"), "value", "w")),
        ("type", |d| d.set_attr(id(d, "text"), "type", "checkbox")),
        ("required", |d| d.set_attr(id(d, "text"), "required", "")),
        ("placeholder", |d| {
            d.set_attr(id(d, "text"), "placeholder", "p")
        }),
        ("name", |d| d.set_attr(id(d, "r2"), "name", "q")),
        ("multiple", |d| d.set_attr(id(d, "sel"), "multiple", "")),
        ("option value", |d| d.set_attr(id(d, "o1"), "value", "")),
        ("form", |d| d.set_attr(id(d, "text"), "form", "g")),
        ("enabled fieldset", |d| {
            d.remove_attr(id(d, "fs"), "disabled");
            Ok(())
        }),
        ("text of a text area", |d| {
            let text = d.children(id(d, "area")).next().unwrap();
            d.set_data(text, "y")
        }),
        ("new text in a text area", |d| {
            let text = d.create_text("z")?;
            d.append_child(id(d, "area"), text)
        }),
        ("insertion", |d| append(d, "d", "<div><input></div>")),
        ("new option", |d| append(d, "sel", "<option selected>3")),
        ("new legend", |d| {
            append(d, "fs", "<legend><input></legend>")
        }),
        ("removal", |d| {
            d.remove(id(d, "f"));
            Ok(())
        }),
        ("move", |d| d.append_child(id(d, "d"), id(d, "r1"))),
        ("removal from a removed form", |d| {
            d.remove(id(d, "text"));
            d.remove(id(d, "f"));
            Ok(())
        }),
        ("removal into a detached element", |d| {
            // The control leaves the removed subtree before the drain.
            let (form, text) = (id(d, "f"), id(d, "text"));
            d.remove(form);
            let div = d.create_element(html_name(local_name!("div")), Vec::new())?;
            d.append_child(div, text)
        }),
        ("another arena", |d| {
            let form = id(d, "f");
            d.remove(form);
            drop(d.take_subtree(form));
            Ok(())
        }),
        ("form-associated element", |d| {
            d.set_form_associated(id(d, "x"), true);
            Ok(())
        }),
    ];
    check(PAGE, false, edits);
}

/// With a control that names its form, the ids of all elements matter.
#[test]
fn ids_concern_the_controls_while_one_names_its_form() {
    let html = "<div id=d></div><p id=p></p><form id=f></form><input id=i form=f>";
    let edits: &[(&str, Edit)] = &[
        ("another id", |d| d.set_attr(id(d, "p"), "id", "f")),
        ("the id of the form", |d| d.set_attr(id(d, "f"), "id", "g")),
        ("insertion", |d| append(d, "d", "<b><i id=f></i></b>")),
        ("removal", |d| {
            d.remove(id(d, "p"));
            Ok(())
        }),
    ];
    check(html, false, edits);
    check(html, true, &[("no id", |d| append(d, "d", "<b>n</b>"))]);
}

/// The text of an option decides whether a `required` select has a value, and
/// the text below an element in a text area counts for its value.
#[test]
fn texts_concern_a_required_select_and_a_text_area_with_elements() {
    let edit: Edit = |d| {
        let b = d.element_by_id("b").unwrap();
        let text = d.children(b).next().unwrap();
        d.set_data(text, "")
    };
    let select = "<select required><option value=''>-<option id=b selected>b</select>";
    check(select, false, &[("required select", edit)]);
    let mut doc = walked("<textarea id=area></textarea>", &url());
    let insert: Edit = |d| {
        let b = d.create_element(html_name(local_name!("b")), Vec::new())?;
        d.set_attr(b, "id", "b")?;
        let text = d.create_text("x")?;
        d.append_child(b, text)?;
        d.append_child(id(d, "area"), b)
    };
    assert!(!kept(&mut doc, insert));
    assert!(!kept(&mut doc, edit));
}

/// The states keep what the user and scripts did over changes that do not
/// concern them, and a written control is taken in by a rebuild.
#[test]
fn kept_states_keep_the_values_of_scripts() {
    let class: Edit = |d| d.set_attr(id(d, "d"), "class", "c");
    let mut doc = walked(PAGE, &url());
    let text = element(&doc, "text");
    assert!(kept(&mut doc, class));
    doc.script_set_control_value(text, "written");
    assert!(doc.controls_stale);
    doc.dom.set_attr(text, "class", "d").unwrap();
    doc.process_changes();
    assert!(!doc.forms.is_current(doc.dom.generation()));
    assert!(kept(&mut doc, class));
    assert_eq!(doc.script_control_value(text).as_deref(), Some("written"));
    // A control in a shadow tree counts as one in the document.
    let root = attach(&mut doc, "e", "<div><input value=s></div>");
    assert!(kept(&mut doc, class));
    let input = doc.dom.descendants(root).nth(2).unwrap();
    assert_eq!(doc.script_control_value(input).as_deref(), Some("s"));
    assert!(doc.forms.value().get(input).is_some());
}

/// A change after the last drain that no journal entry tells of, and states
/// that are older than the last drain, are not confirmed.
#[test]
fn states_older_than_the_last_drain_are_rebuilt() {
    let mut doc = walked(PAGE, &url());
    let text = element(&doc, "text");
    doc.change_dom(|d| d.set_attr(text, "class", "a")).unwrap();
    doc.dom.set_attr(text, "value", "w").unwrap();
    doc.process_changes();
    doc.dom.set_attr(text, "class", "b").unwrap();
    doc.process_changes();
    assert!(!doc.forms.is_current(doc.dom.generation()));
    assert_eq!(doc.script_control_value(text).as_deref(), Some("w"));
}
