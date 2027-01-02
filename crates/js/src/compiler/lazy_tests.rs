//! Tests of the stubs and the compile at the first call (ADR 0054): a
//! script compiled with stubs, whose stubs are then all compiled, gives the
//! same code as the script compiled at once (`lazy_check.rs`); the plan
//! keeps the functions that ADR 0054 section 1 names; a stub is small.

use std::fmt::Write;
use std::rc::Rc;

use super::ParsedScript;
use super::lazy::{Planned, plan};
use super::lazy_check::{compile_all_stubs, fingerprint};
use crate::bytecode::{Constant, FunctionCode};
use crate::runtime::{Goal, Runtime, RuntimeConfig};

/// A runtime of the tests, with or without stubs.
fn runtime(lazy: bool) -> Runtime {
    Runtime::new(RuntimeConfig {
        lazy_functions: lazy,
        ..RuntimeConfig::default()
    })
    .expect("a runtime")
}

/// Compiles `source` and returns its code.
fn compile(rt: &mut Runtime, source: &str, goal: Goal) -> Rc<FunctionCode> {
    let (_, _, code) = rt
        .parse_and_compile((source, None), "t.js", (0, 0), goal)
        .expect("the test script compiles");
    code
}

/// The code of `source` compiled at once, and compiled with stubs that
/// are then all compiled, from the kept tree or (`second_parse`) from
/// their text; with the number of stubs.
fn both(source: &str, goal: Goal, second_parse: bool) -> (String, String, usize) {
    let mut eager = runtime(false);
    let code = compile(&mut eager, source, goal);
    let expected = fingerprint(&eager.heap, &code);
    let mut lazy = runtime(true);
    let code = compile(&mut lazy, source, goal);
    assert!(lazy.kept_tree_bytes() > 0);
    if second_parse {
        lazy.drop_kept_syntax_trees();
        assert_eq!(lazy.kept_tree_bytes(), 0);
    }
    let stubs =
        compile_all_stubs(&mut lazy.heap, &mut lazy.budget, &code).expect("the stubs compile");
    let actual = fingerprint(&lazy.heap, &code);
    (expected, actual, stubs)
}

/// The scripts of the equivalence test: every form of function, the
/// bindings that closures capture, and the things that a function parsed
/// alone must see as its first parse did.
const SCRIPTS: &[&str] = &[
    // Declarations, expressions, arrows, recursion through the name.
    "function add(a, b) { return a + b; }
     var f = function named(n) { return n ? named(n - 1) : 0; };
     const g = (x, ...rest) => x + rest.length;
     let h = async x => await x;
     var k = async function* (a = 1, { b } = {}) { yield a + b; };",
    // Captures of every depth, `let` in loops, TDZ before and after.
    "function outer(p) {
       let a = 1; const b = 2; var c = 3;
       function inner() { return a + b + c + p; }
       const late = () => z;
       let z = 4;
       for (let i = 0; i < 3; i++) { setTimeout(() => i + a); }
       switch (p) { case 1: let s = 1; break; default: (() => s)(); }
       return [inner, late, () => function deep() { return a + z + p; }];
     }",
    // Classes: private names of every kind, `super`, `this`, `arguments`,
    // `new.target`, static blocks, fields with arrows.
    "class A {
       #x = 1; static #s = 2; #m() { return this.#x; }
       get #g() { return 3; } set #g(v) {}
       static #sm() { return A.#s; }
       f = () => this.#x + arguments0;
       static { this.t = () => A.#sm(); }
       method(a) { const k = () => this.#m() + this.#g + super.toString + new.target; return k; }
       static sm() { return () => A.#s; }
       get v() { return this.#x; } set v(n) { this.#x = n; }
       *gen() { yield this.#x; }
       async am() { return #x in this; }
       ['comp' + 1](q) { return q; }
     }
     class B extends A { constructor() { super(); this.q = () => super.method; } m2() { return super.v; } }
     var arguments0 = 0;",
    // Object literal methods and accessors with `super`.
    "var o = { __proto__: { p: 1 }, m() { return super.p; }, get g() { return () => super.p; }, set s(v) {},
       *gen() { yield* [1]; }, async *ag() {}, ['k' + 1]: function () {}, arrow: () => this };",
    // Sloppy `arguments` (mapped), Annex B block functions, labels, `with`
    // and direct `eval` (both make the functions around them eager).
    "function mapped(a, b) { return () => arguments[0] + a; }
     function blocks() { { function inBlock() { return 1; } } return inBlock(); }
     function withBody(o) { with (o) { return () => x; } }
     function evals(s) { var v = 1; return function () { return eval(s); }; }
     function labelled() { outer: for (;;) { inner: for (;;) { break outer; } } return () => 1; }",
    // Strict code, default parameters that capture, templates, regular
    // expressions, BigInt, optional chains, spread, IIFEs.
    "'use strict';
     function strict(a = () => b, b = 2) { return a(); }
     const tag = (s, ...v) => s.raw.join('|') + v;
     function literals() { return [tag`a${1}b`, /x+/gu, 10n ** 20n, a?.b?.(), [...arguments]]; }
     (function () { var iife = 1; return () => iife; })();
     !function () { return 2; }();
     (() => { return 3; })();
     (function () {}).call(this);",
    // Positions: errors and calls whose messages name the callee.
    "function thrower(o) {
       const inner = () => o.missing.deep;
       return inner();
     }
     function caller(x) { return x.notAFunction(1, 2); }",
    // `in` in a `for` head, arrow bodies that end at a comment.
    "for (var f = (a) => (a in {}); false;) {}
     var g = x => x /* comment */;
     var h = (x) =>
       x;",
    // A text with a few wide units (the mostly-Latin-1 form of the kept
    // source), and wide names.
    "function quote() { return '\u{2019}' + (() => '\u{1F600}')(); }
     function \u{3B1}\u{3B2}(\u{3B3}) { return () => \u{3B3}; }",
];

#[test]
fn stubs_compile_to_the_code_of_the_eager_compile() {
    let mut failures = Vec::new();
    for (index, source) in SCRIPTS.iter().enumerate() {
        for second_parse in [false, true] {
            let (expected, actual, stubs) = both(source, Goal::Script, second_parse);
            assert!(stubs > 0, "script {index} made no stub");
            if let Some(difference) = super::lazy_check::first_difference(&expected, &actual) {
                failures.push(format!("--- script {index} {second_parse}\n{difference}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn stubs_of_a_module_compile_to_the_code_of_the_eager_compile() {
    let source = "import { x } from 'm';
         export let y = 1;
         export function f() { return x + y; }
         const g = async () => { await null; return f(); };
         export default function () { return () => g; }";
    for second_parse in [false, true] {
        let (expected, actual, stubs) = both(source, Goal::Module, second_parse);
        assert!(stubs > 0);
        assert_eq!(expected, actual);
    }
}

#[test]
fn the_fingerprint_prints_every_kind_of_constant() {
    let mut rt = runtime(false);
    let code = compile(
        &mut rt,
        "var a = [12345678901234567890n, 1.5, t`x${1}\\u0041\\u{`, /ab+/gi];",
        Goal::Script,
    );
    let text = fingerprint(&rt.heap, &code);
    for expected in [
        "bigint Some(\"12345678901234567890\")",
        "Double(1.5)",
        "(Some(\"x\"), \"x\")",
        "(None, \"\\\\u0041\\\\u{\")",
        "regexp \"ab+\" Flags(6)",
    ] {
        assert!(text.contains(expected), "{expected} not in\n{text}");
    }
}

/// The first function of the code of `source`, compiled with or without
/// stubs in the runtime `rt`.
fn first_function(rt: &mut Runtime, lazy: bool, source: &str) -> Rc<FunctionCode> {
    rt.vm.lazy_functions = lazy;
    let code = compile(rt, source, Goal::Script);
    code.constants
        .iter()
        .find_map(|c| match c {
            Constant::Function(_, child) => Some(Rc::clone(child)),
            _ => None,
        })
        .expect("the script has a function")
}

#[test]
fn a_body_that_does_not_fit_its_stub_is_an_internal_error() {
    let mut rt = runtime(true);
    let stub = first_function(&mut rt, true, "function f(a,b) {            }");
    assert!(stub.lazy.is_some());
    // The same text compiled at once fits.
    let same = first_function(&mut rt, false, "function f(a,b) {            }");
    assert!(super::lazy::body_fits_stub(&rt.heap, &same, &stub));
    // Texts of the same length with another name, parameter count, length
    // or strictness do not.
    for other in [
        "function g(a,b) {            }",
        "function f(a, ) {            }",
        "function f(a=1) {            }",
        "function f(a,b) {'use strict'}",
    ] {
        let body = first_function(&mut rt, false, other);
        assert_eq!(body.span, stub.span, "{other}");
        assert!(
            !super::lazy::body_fits_stub(&rt.heap, &body, &stub),
            "{other}"
        );
    }
}

/// What a compile does with a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Compile,
    Stub,
    /// Nothing: it is inside a stub.
    Skip,
}

/// The plan of `source`'s functions, in order (the script first).
fn plan_of(source: &str) -> Vec<Plan> {
    let text = swb_js_text::String16::from(source);
    let mut budget = swb_js_text::RecursionBudget::default();
    let script = swb_js_syntax::parse_script(text.as_str16(), &mut budget).expect("parses");
    let parsed = ParsedScript::new(script, true);
    let mut plans = vec![Plan::Skip; parsed.script.ast.function_count()];
    for Planned { id, stub, .. } in plan(&parsed.script, &parsed.facts, parsed.script.top, true) {
        plans[id.index()] = if stub { Plan::Stub } else { Plan::Compile };
    }
    plans
}

#[test]
fn the_plan_keeps_the_functions_that_must_compile_at_once() {
    use Plan::{Compile, Skip, Stub};
    // A function that waits, and nothing inside it.
    assert_eq!(
        plan_of("function f() { return () => 1; }"),
        [Compile, Stub, Skip]
    );
    // Called where it is defined (rule 6).
    assert_eq!(
        plan_of("(function () { return () => 1; })(); !function () {}(); (() => 0).call();"),
        [Compile, Compile, Stub, Compile, Compile]
    );
    // The factory of the UMD pattern: an argument of a call of a function
    // defined there; the argument of another call waits.
    assert_eq!(
        plan_of(
            "!function (r, f) { f(); }(this, function () { return () => 1; }); g(function () {});"
        ),
        [Compile, Compile, Compile, Stub, Stub]
    );
    // A direct `eval` in it or around it, a `with` body (rules 3 and 4).
    assert_eq!(
        plan_of("function f() { eval('1'); return () => 1; } function g() { function h() {} }"),
        [Compile, Compile, Compile, Stub, Skip]
    );
    assert_eq!(
        plan_of("function f(o) { with (o) { return () => x; } }"),
        [Compile, Stub, Skip]
    );
    assert_eq!(
        plan_of("(function (o) { with (o) { var g = () => x; } return g; })()"),
        [Compile, Compile, Compile]
    );
    // Classes: constructors and initializers with their class; methods wait;
    // everything in a derived constructor compiles (rule 5).
    let plan = plan_of(
        "class A extends Object { constructor() { super(); this.f = () => 1; } m() {} x = 1; }",
    );
    assert!(!plan.contains(&Skip), "{plan:?}");
    assert_eq!(plan.iter().filter(|&&p| p == Stub).count(), 1, "{plan:?}");
    // A function of 32,768 code units or more compiles with its parent
    // (rule 8); the functions inside it wait.
    let long = format!(
        "function big() {{ var s = '{}'; return () => s; }} function small() {{}}",
        "x".repeat(32_768)
    );
    assert_eq!(plan_of(&long), [Compile, Compile, Stub, Stub]);
    // A large list makes its function and the ones around it compile at
    // once (rule 7).
    let args = vec!["0"; 16_384].join(",");
    let source = format!(
        "function f() {{ function g() {{ h({args}); }} function i() {{}} }} function h() {{}}"
    );
    assert_eq!(plan_of(&source), [Compile, Compile, Compile, Stub, Stub]);
}

#[test]
fn a_stub_is_smaller_than_its_code() {
    let body = "var s = 0; for (let i = 0; i < 10; i++) { s += i * 2 + Math.max(i, 3); } return s;";
    let mut source = String::new();
    for i in 0..200 {
        let _ = writeln!(source, "function f{i}() {{ {body} }}");
    }
    let mut sizes = Vec::new();
    for lazy in [false, true] {
        let mut rt = runtime(lazy);
        let code = compile(&mut rt, &source, Goal::Script);
        let mut total = 0;
        for constant in &code.constants {
            if let Constant::Function(_, child) = constant {
                total += size_of::<FunctionCode>() + child.heap_size();
            }
        }
        sizes.push(total);
    }
    let (eager, lazy) = (sizes[0], sizes[1]);
    assert!(lazy * 2 < eager, "stubs {lazy} bytes, code {eager} bytes");
}
