//! Tests of the SMIL animations of a document: timelines, the reading of
//! animation elements, the values and what a refresh reports.

use std::fmt::Write as _;

use swb_dom::{Document, NodeId, parse_html};

use super::*;

/// The document of `html` with its SMIL state, its `svg` and animation
/// elements noted as the engine's drain notes them.
fn fixture(html: &str) -> (Document, SmilDocument) {
    let doc = parse_html(html);
    let mut smil = SmilDocument::default();
    let nodes: Vec<NodeId> = doc
        .descendants(NodeId::DOCUMENT)
        .filter(|&n| doc.element(n).is_some_and(is_smil_element))
        .collect();
    for node in nodes {
        smil.note(&doc, node);
    }
    (doc, smil)
}

fn id(doc: &Document, id: &str) -> NodeId {
    doc.element_by_id(id).expect("the element exists")
}

fn shown(_: NodeId) -> bool {
    true
}

/// The value of the property or attribute `name` of `node`.
fn value(smil: &SmilDocument, node: NodeId, name: &str) -> Option<String> {
    let v = smil.values(node)?;
    v.properties
        .iter()
        .chain(&v.attributes)
        .find(|(n, _)| &**n == name)
        .map(|(_, v)| v.clone())
}

const CLOCK: &str = "<svg id=s width=500 height=500>\
    <circle id=c cx=250 cy=250 r=85 stroke-dasharray=534.07 stroke-dashoffset=534.07>\
    <animate attributeName=stroke-dashoffset from=534.07 to=0 dur=60s begin=-30.250s \
    repeatCount=indefinite /></circle>\
    <g id=g><animateTransform attributeName=transform type=rotate from='180 250 250' \
    to='540 250 250' dur=86400s begin=-46770.250s repeatCount=indefinite />\
    <line x1=250 y1=110 x2=250 y2=96 /></g></svg>";

#[test]
fn the_clock_at_a_time() {
    let (doc, mut smil) = fixture(CLOCK);
    let s = id(&doc, "s");
    // Started at page time 1000 ms; paused at 61 s.
    let changes = smil.refresh(&doc, 1000.0, &shown, true);
    assert_eq!(changes.restyle.len(), 2);
    assert!(!changes.relayout);
    smil.pause(s, 1000.0);
    smil.set_current_time(s, 61.0, 1000.0);
    smil.refresh(&doc, 2000.0, &shown, true);
    let offset: f64 = value(&smil, id(&doc, "c"), "stroke-dashoffset")
        .unwrap()
        .parse()
        .unwrap();
    assert!((offset - 255.909).abs() < 1e-3, "{offset}");
    let matrix = value(&smil, id(&doc, "g"), "transform").unwrap();
    assert!(matrix.starts_with("matrix(0.9653"), "{matrix}");
    assert_eq!(smil.current_time(s, 5000.0), 61.0);
    assert!(smil.paused(s));
}

#[test]
fn timelines_start_and_run() {
    let (doc, mut smil) = fixture(CLOCK);
    let s = id(&doc, "s");
    assert_eq!(smil.current_time(s, 500.0), 0.0);
    smil.refresh(&doc, 1000.0, &shown, true);
    assert_eq!(smil.current_time(s, 1000.0), 0.0);
    assert_eq!(smil.current_time(s, 1500.0), 0.5);
    smil.pause(s, 1500.0);
    assert_eq!(smil.current_time(s, 9000.0), 0.5);
    smil.unpause(s, 9000.0);
    assert_eq!(smil.current_time(s, 9500.0), 1.0);
    smil.set_current_time(s, -3.0, 9500.0);
    assert_eq!(smil.current_time(s, 9500.0), 0.0);
    // A 32-bit float, as Chromium's.
    smil.set_current_time(s, 123_456.79, 9500.0);
    assert_eq!(smil.current_time(s, 9500.0), 123_456.79_f32);
}

#[test]
fn a_negative_begin_that_ended_before_zero_shows_nothing() {
    let (doc, mut smil) = fixture(
        "<svg><rect id=r width=20><animate attributeName=width from=20 to=120 dur=5s \
         begin=-6s fill=freeze /></rect></svg>",
    );
    smil.refresh(&doc, 0.0, &shown, true);
    assert!(!smil.has_animations());
    assert!(smil.values(id(&doc, "r")).is_none());
}

#[test]
fn geometry_needs_layout_and_properties_a_restyle() {
    let (doc, mut smil) = fixture(
        "<svg><circle id=c r=5><animate attributeName=r from=5 to=15 dur=4s />\
         <animate attributeName=opacity from=1 to=0 dur=4s /></circle></svg>",
    );
    let changes = smil.refresh(&doc, 0.0, &shown, true);
    assert!(changes.relayout);
    assert_eq!(changes.restyle, vec![id(&doc, "c")]);
    assert_eq!(value(&smil, id(&doc, "c"), "r").as_deref(), Some("5"));
    let changes = smil.refresh(&doc, 2000.0, &shown, true);
    assert!(changes.relayout);
    assert_eq!(value(&smil, id(&doc, "c"), "r").as_deref(), Some("10"));
    assert_eq!(
        value(&smil, id(&doc, "c"), "opacity").as_deref(),
        Some("0.5")
    );
    // No time passed: nothing to do.
    assert_eq!(
        smil.refresh(&doc, 2000.0, &shown, true),
        SmilChanges::default()
    );
    // After the end the values go and the elements are restyled.
    let changes = smil.refresh(&doc, 5000.0, &shown, true);
    assert!(changes.relayout);
    assert!(smil.values(id(&doc, "c")).is_none());
}

#[test]
fn the_later_begin_wins() {
    let (doc, mut smil) = fixture(
        "<svg><rect id=r><animate attributeName=width from=20 to=120 dur=4s fill=freeze />\
         <animate attributeName=width from=50 to=60 dur=2s begin=1s fill=freeze /></rect></svg>",
    );
    let r = id(&doc, "r");
    smil.refresh(&doc, 0.0, &shown, true);
    smil.refresh(&doc, 500.0, &shown, true);
    assert_eq!(value(&smil, r, "width").as_deref(), Some("32.5"));
    smil.refresh(&doc, 2000.0, &shown, true);
    assert_eq!(value(&smil, r, "width").as_deref(), Some("55"));
    smil.refresh(&doc, 9000.0, &shown, true);
    assert_eq!(value(&smil, r, "width").as_deref(), Some("60"));
}

#[test]
fn targets_and_attributes() {
    let (doc, mut smil) = fixture(
        "<svg><rect id=r /><animate href=#r attributeName=x from=0 to=10 dur=1s />\
         <rect id=q><set attributeName=id to=zzz dur=1s />\
         <animate attributeName=width from=abc to=5 dur=1s />\
         <animateTransform attributeName=transform type=matrix from='1 0 0 1 0 0' \
         to='1 0 0 1 5 0' dur=1s /></rect></svg>\
         <div><animate attributeName=width from=0 to=5 dur=1s /></div>",
    );
    smil.refresh(&doc, 0.0, &shown, true);
    smil.refresh(&doc, 500.0, &shown, true);
    assert_eq!(value(&smil, id(&doc, "r"), "x").as_deref(), Some("5"));
    assert!(smil.values(id(&doc, "q")).is_none());
}

#[test]
fn frames_only_while_an_animation_runs() {
    let (doc, mut smil) = fixture(
        "<svg id=s><rect><animate attributeName=width from=0 to=5 dur=1s begin=2s />\
         </rect></svg>",
    );
    // Before the first refresh: a rebuild waits.
    assert_eq!(smil.next_time(false), Some(0.0));
    smil.refresh(&doc, 0.0, &shown, true);
    assert_eq!(smil.next_time(false), None);
    assert_eq!(smil.next_time(true), Some(2000.0));
    smil.refresh(&doc, 2500.0, &shown, true);
    assert_eq!(smil.next_time(true), Some(2500.0));
    smil.refresh(&doc, 3500.0, &shown, true);
    assert_eq!(smil.next_time(true), None);
    // A hidden `svg` needs no frames.
    let (doc, mut smil) =
        fixture("<svg id=s><rect><animate attributeName=width from=0 to=5 dur=1s /></rect></svg>");
    smil.refresh(&doc, 0.0, &|_| false, true);
    assert_eq!(smil.next_time(true), None);
    // A paused timeline neither.
    smil.pause(id(&doc, "s"), 0.0);
    smil.refresh(&doc, 0.0, &shown, true);
    assert_eq!(smil.next_time(true), None);
}

#[test]
fn nested_svgs_have_their_own_timelines() {
    let (doc, mut smil) = fixture(
        "<svg id=o><svg id=i><rect id=e><animate attributeName=width from=10 to=50 \
         dur=10s fill=freeze /></rect></svg></svg>",
    );
    let (o, i) = (id(&doc, "o"), id(&doc, "i"));
    smil.refresh(&doc, 0.0, &shown, true);
    smil.pause(o, 0.0);
    smil.set_current_time(o, 5.0, 0.0);
    smil.refresh(&doc, 0.0, &shown, true);
    assert_eq!(value(&smil, id(&doc, "e"), "width").as_deref(), Some("10"));
    smil.pause(i, 0.0);
    smil.set_current_time(i, 8.0, 0.0);
    smil.refresh(&doc, 0.0, &shown, true);
    assert_eq!(value(&smil, id(&doc, "e"), "width").as_deref(), Some("42"));
}

#[test]
fn many_animations_and_hostile_times() {
    let mut animations = String::new();
    for i in 0..10_000 {
        let _ = write!(
            animations,
            "<animate attributeName=width from={i} to=5 dur=0.000000001s \
             repeatCount=indefinite />"
        );
    }
    let html = format!("<svg id=s><rect id=r>{animations}</rect></svg>");
    let (doc, mut smil) = fixture(&html);
    let started = std::time::Instant::now();
    for frame in 0..10 {
        smil.refresh(&doc, 1e12 + f64::from(frame) * 16.0, &shown, true);
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(smil.values(id(&doc, "r")).is_some());
    let s = id(&doc, "s");
    smil.set_current_time(s, f32::MAX, 0.0);
    smil.refresh(&doc, 0.0, &shown, true);
    smil.set_current_time(s, f32::NAN, 0.0);
    assert_eq!(smil.current_time(s, 0.0), 0.0);
}

/// The value of `name` of the element `target` at the timeline time `t`
/// (seconds) of a document that starts its timeline at page time 0.
fn at(html: &str, target: &str, name: &str, t: f64) -> Option<String> {
    let (doc, mut smil) = fixture(html);
    smil.refresh(&doc, 0.0, &shown, true);
    smil.refresh(&doc, t * 1000.0, &shown, true);
    value(&smil, id(&doc, target), name)
}

#[test]
fn additive_animations_add_to_the_value_under_them() {
    // Two additive animations and the attribute: 20 + 35 + 50 (measured:
    // `additive-two-animations-sum`, 105 at 2 s).
    let html = "<svg><rect id=e width=20><animate attributeName=width from=10 to=60 dur=4s \
                additive=sum /><animate attributeName=width from=0 to=100 dur=4s additive=sum />\
                </rect></svg>";
    assert_eq!(at(html, "e", "width", 2.0).as_deref(), Some("105"));
    // A `set` above an additive animation replaces the sum; below it, it is
    // the value that the animation adds to.
    let html = "<svg><rect id=e width=20><set attributeName=width to=100 dur=3s />\
                <animate attributeName=width from=0 to=40 begin=1s dur=4s additive=sum />\
                </rect></svg>";
    assert_eq!(at(html, "e", "width", 2.0).as_deref(), Some("110"));
    assert_eq!(at(html, "e", "width", 0.5).as_deref(), Some("100"));
    // An animation that does not add replaces the ones under it.
    let html = "<svg><rect id=e width=20><animate attributeName=width from=0 to=40 dur=4s \
                additive=sum /><animate attributeName=width from=5 to=5 dur=4s /></rect></svg>";
    assert_eq!(at(html, "e", "width", 2.0).as_deref(), Some("5"));
}

#[test]
fn accumulation_and_transform_sums() {
    let html = "<svg><rect id=e width=20><animate attributeName=width from=20 to=60 dur=4s \
                repeatCount=3 accumulate=sum fill=freeze /></rect></svg>";
    assert_eq!(at(html, "e", "width", 6.0).as_deref(), Some("100"));
    assert_eq!(at(html, "e", "width", 20.0).as_deref(), Some("180"));
    let html = "<svg><rect id=e transform='translate(0 30)'><animateTransform \
                attributeName=transform type=translate from='0 0' to='100 0' dur=4s \
                additive=sum /></rect></svg>";
    assert_eq!(
        at(html, "e", "transform", 2.0).as_deref(),
        Some("matrix(1 0 0 1 50 30)")
    );
}

#[test]
fn values_by_shape() {
    let colors = "<svg><rect id=e fill=#00f><animate attributeName=fill from=red to=blue \
                  dur=4s /></rect></svg>";
    assert_eq!(
        at(colors, "e", "fill", 2.0).as_deref(),
        Some("rgba(128, 0, 128, 1)")
    );
    let dashes = "<svg><line id=e><animate attributeName=stroke-dasharray from='0 20' \
                  to='20 0' dur=4s /></line></svg>";
    assert_eq!(
        at(dashes, "e", "stroke-dasharray", 1.0).as_deref(),
        Some("5, 15")
    );
    let path = "<svg><path id=e d='M0 0 L10 0'><animate attributeName=d from='M0 0 L10 0' \
                to='m0 0 l30 0' dur=4s /></path></svg>";
    assert_eq!(at(path, "e", "d", 2.0).as_deref(), Some("M 0 0 L 20 0"));
    // Conditional processing attributes: no effect.
    let language = "<svg><rect id=e width=20><animate attributeName=width from=20 to=70 \
                    dur=4s systemLanguage=en /></rect></svg>";
    assert_eq!(at(language, "e", "width", 2.0), None);
}
