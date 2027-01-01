//! Tests of the short ways of a call (`frames.rs`, `native_loop.rs`,
//! `builtins/leaf.rs`): they take the same steps of the time countdown
//! and reach the limits at the same depth as the general forms. The
//! numbers were measured before the short ways existed (M30 step 2); the
//! work meter, the virtual clock and the time limit count these steps.

#![allow(clippy::unwrap_used)]

use crate::runtime::{Runtime, RuntimeConfig};
use crate::value::Value;

/// What the scripts of both tests call.
const PRELUDE: &str = r"
    var o = { m: function () { return 1; }, get g() { return 1; }, set s(v) {} };
    var f = function (a) { return a; }, b0 = f.bind(null), b2 = f.bind(null, 1, 2), bb = b2.bind(null, 3);
    var A = [1, 2, 3, 4], T = new Uint8Array(A), M = new Map([[1, 2]]), S = new Set([1]), t = 'abc';
    var args = function () { return arguments.length; }, rest = function (...r) { return r.length; };
    function P() {} class C { constructor() {} } class D extends C { constructor() { super(); } }
";

/// The steps of the countdown that `body` takes the second time.
fn steps(rt: &mut Runtime, body: &str) -> u32 {
    let function = rt.eval(&format!("(function () {{ {body}; }})")).unwrap();
    rt.call(function, Value::Undefined, &[]).unwrap();
    rt.vm.countdown.set(5_000);
    rt.call(function, Value::Undefined, &[]).unwrap();
    5_000 - rt.vm.countdown.get()
}

#[test]
fn steps_of_the_countdown() {
    let mut rt = Runtime::new(RuntimeConfig::default()).unwrap();
    rt.eval(PRELUDE).unwrap();
    let empty = steps(&mut rt, "");
    let cases = [
        ("f(1)", 1),
        ("o.m()", 1),
        ("o.g", 1),
        ("o.s = 1", 1),
        ("new P", 1),
        ("new C", 1),
        ("new D", 2),
        ("f.call(null, 1, 2)", 4),
        ("f.call()", 2),
        ("f.call.call(f, null, 1)", 6),
        ("f.apply(null, A)", 10),
        ("b0(1)", 5),
        ("b2()", 7),
        ("b2(1, 2)", 11),
        ("bb()", 10),
        ("args(1, 2)", 1),
        ("rest(1, 2)", 3),
        ("rest(...A)", 13),
        ("Math.floor(1.5)", 0),
        ("Math.max(1, 2, 3)", 3),
        ("Math.max.call(null, 1, 2)", 5),
        ("t.charCodeAt(1)", 0),
        ("String.fromCharCode(65)", 1),
        ("[].push(1, 2)", 2),
        ("[1].pop()", 0),
        ("M.get(1); M.set(1, 2); S.has(1)", 0),
        ("Array.isArray(A)", 0),
        ("A.forEach(f)", 9),
        ("A.map(f)", 9),
        ("A.filter(f)", 9),
        ("A.some(function () { return false; })", 9),
        ("A.reduce(f)", 7),
        ("A.reduce(f, 0)", 9),
        ("A.findLast(function () {})", 9),
        ("A.forEach(b0)", 41),
        ("A.map(Math.sqrt)", 5),
        ("T.forEach(f)", 9),
        ("T.map(f)", 9),
        ("A.slice().sort(function (a, b) { return a - b; })", 19),
        ("t.replace(/b/, f)", 8),
    ];
    let measured: Vec<(&str, u32)> = cases
        .iter()
        .map(|&(body, _)| (body, steps(&mut rt, body) - empty))
        .collect();
    assert_eq!(measured, cases);
}

/// The number of calls of `f` by each way until the frame limit (100) or
/// the limit of the value stack.
#[test]
fn depth_at_the_limits() {
    let depth = |config: RuntimeConfig, body: &str| {
        let mut rt = Runtime::new(config).unwrap();
        rt.eval(PRELUDE).unwrap();
        let source = format!(
            "var n = 0, text = ''; {body}; try {{ run(); }} catch (e) {{ text = e.message; }} \
             if (text !== 'Maximum call stack size exceeded') throw text; n"
        );
        match rt.eval(&source) {
            Ok(Value::Int(n)) => n,
            other => panic!("{body}: {other:?}"),
        }
    };
    let ways = [
        ("function run() { n++; run(); }", 99, 497),
        (
            "var p = { m() { n++; this.m(); } }, run = () => p.m()",
            98,
            330,
        ),
        (
            "var p = { get g() { n++; return this.g; } }, run = () => p.g",
            98,
            248,
        ),
        (
            "var p = { set s(v) { n++; this.s = v; } }, run = () => { p.s = 1; }",
            98,
            198,
        ),
        (
            "function R() { n++; new R(); } var run = () => new R()",
            98,
            496,
        ),
        // (166 before: the arguments of `call` had a second copy.)
        ("function run() { n++; run.call(null, 1); }", 99, 331),
        ("function run() { n++; run.apply(null, A); }", 99, 166),
        (
            "var run = function () { n++; run(); }.bind(null, 1)",
            99,
            247,
        ),
        ("function run() { n++; A.forEach(run); }", 99, 91),
        ("function run() { n++; A.sort(run); }", 99, 124),
        ("function run() { n++; T.map(run); }", 99, 91),
        ("function run(...r) { n++; run(1, 2); }", 99, 330),
    ];
    let measured = ways.map(|(body, _, _)| {
        let frames = RuntimeConfig {
            frame_limit: 100,
            ..RuntimeConfig::default()
        };
        let stack = RuntimeConfig {
            stack_limit: 1000,
            ..RuntimeConfig::default()
        };
        (body, depth(frames, body), depth(stack, body))
    });
    assert_eq!(measured, ways);
}
