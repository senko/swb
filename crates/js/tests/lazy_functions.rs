//! Functions that compile at their first call (ADR 0054): each case runs
//! with stubs and with every function compiled at once, each with and
//! without the GC stress mode; the four outputs must be the same and the
//! expected one (results, errors, messages, positions, stack traces,
//! `Function.prototype.toString`). Each risk of ADR 0054 section 3 has a
//! function that runs only later, from another closure, after a
//! collection.

mod common;

use common::{on_big_stack, run_in_named, runtime_with_tests};
use swb_js::{HeapConfig, Runtime, RuntimeConfig};

/// Runs `source` (named `t.js`) in a new runtime.
fn run_mode(source: &str, lazy: bool, stress: bool) -> String {
    let source = source.to_owned();
    on_big_stack(move || {
        let mut rt = runtime_with_tests(RuntimeConfig {
            heap: HeapConfig {
                stress,
                ..HeapConfig::default()
            },
            lazy_functions: lazy,
            ..RuntimeConfig::default()
        });
        let out = run_in_named(&mut rt, &source, "t.js");
        assert_eq!(rt.heap().stats().total_stale_roots, 0, "stale roots");
        common::assert_clean(&rt);
        out
    })
}

/// Runs each case in the four modes; reports every mismatch at once.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for &(source, expected) in cases {
        for lazy in [true, false] {
            for stress in [false, true] {
                let actual = run_mode(source, lazy, stress);
                if actual.trim_end() != expected.trim_end() {
                    failures.push(format!(
                        "--- {source}\n(lazy: {lazy}, stress: {stress})\nexpected:\n{expected}\nactual:\n{actual}\n"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn functions_run_later_from_other_closures_and_after_a_collection() {
    check(&[
        (
            "function make() {
               let n = 0;
               const inc = () => ++n;
               function get() { return n; }
               return [inc, get, x => n += x];
             }
             const [inc, get, add] = make();
             gc();
             inc(); inc(); add(5);
             const more = make();
             more[0]();
             gc();
             print(get(), more[1](), inc.name, add.length);",
            "7 1 inc 1",
        ),
        (
            // Many closures of one stub: the ones made before and after its
            // first call share the compiled code.
            "const fs = [];
             for (let i = 0; i < 5; i++) fs.push(() => i * 10);
             print(fs[3]());
             fs.push(() => 'late');
             gc();
             print(fs.map(f => f()).join(','));",
            "30\n0,10,20,30,40,late",
        ),
        (
            // A recursive first call; the call through `call`, `apply`,
            // `Reflect`, a bound function, a native that calls back and a
            // deferred call.
            "function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); }
             function sum(a, b) { return this.k + a + b; }
             function twice(x) { return x * 2; }
             function deferred(a, b) { print('deferred', a, b); }
             print(fact(10));
             print(sum.call({ k: 1 }, 2, 3), sum.apply({ k: 1 }, [2, 3]), Reflect.apply(sum, { k: 1 }, [2, 3]));
             print(sum.bind({ k: 10 }, 1)(1), callTwice(twice, 4));
             later(deferred, 1, 2);
             class P { constructor(v) { this.v = v; } }
             function Q(v) { this.v = v; }
             print(Reflect.construct(Q, [5]).v, new Q(6).v);",
            "3628800\n6 6 6\n12 16\ndeferred 1 2\n5 6",
        ),
        (
            // Native loops, promise jobs, getters and setters.
            "const arr = [3, 1, 2];
             print(arr.map(x => x * 2).join(), [...arr].sort((a, b) => a - b).join(),
                   arr.filter(function (x) { return x > 1; }).length,
                   'a-b'.replace(/-/, () => '+'));
             const o = { _v: 1, get v() { return this._v; }, set v(x) { this._v = x * 3; } };
             o.v = 2; print(o.v, Object.getOwnPropertyDescriptor(o, 'v').get.call({ _v: 9 }));
             Promise.resolve(4).then(v => print('then', v));
             void 0;",
            "6,2,4 1,2,3 2 a+b\n6 9\nthen 4",
        ),
    ]);
}

#[test]
fn generators_async_functions_and_classes_compile_at_their_first_call() {
    check(&[
        (
            "function* g(a, b = a + 1) { yield a; yield b; return arguments.length; }
             const it = g(1);
             gc();
             print([...it].join(), [...g(5, 7)].join());
             async function af(x) { await null; return x + 1; }
             af(1).then(v => print('async', v));
             async function* ag() { yield 1; yield 2; }
             (async () => { for await (const v of ag()) print('ag', v); })();
             void 0;",
            "1,2 5,7\nasync 2\nag 1\nag 2",
        ),
        (
            "class A {
               #x = 1;
               static #count = 0;
               #inc() { return ++this.#x; }
               get #double() { return this.#x * 2; }
               constructor() { A.#count++; }
               bump() { const f = () => this.#inc(); f(); return this.#double; }
               static count() { return A.#count; }
               has(o) { return #x in o; }
               method() { return 'A'; }
             }
             class B extends A {
               constructor() { super(); this.arrow = () => super.method() + new.target.name; }
               method() { return 'B' + super.method(); }
               static make() { return new this(); }
             }
             const b = B.make();
             gc();
             print(b.bump(), b.bump(), A.count(), b.has(b), b.has({}), b.method(), b.arrow());",
            "4 6 1 true false BA AB",
        ),
        (
            "const obj = {
               __proto__: { hi() { return 'proto'; } },
               hi() { return 'own+' + super.hi(); },
               get later() { return () => super.hi(); },
             };
             print(obj.hi(), obj.later());
             function nt() { return (() => new.target === nt)(); }
             print(new nt() instanceof nt, nt());
             function mapped(a) { const f = () => { arguments[0] = 9; return a; }; return f(); }
             function unmapped(a) { 'use strict'; const f = () => { arguments[0] = 9; return a; }; return f(); }
             print(mapped(1), unmapped(1));",
            "own+proto proto\ntrue false\n9 1",
        ),
    ]);
}

#[test]
fn errors_positions_and_source_text_are_those_of_the_eager_compile() {
    check(&[
        (
            "function late() {\n  const g = () => y;\n  try { g(); } catch (e) { print(e.name, e.message); }\n  let y = 2;\n  return g();\n}\nprint(late());\n\
             const c = 1;\nfunction assign() { c = 2; }\ntry { assign(); } catch (e) { print(e.name, e.message); }",
            "ReferenceError Cannot access 'y' before initialization\n2\nTypeError Assignment to constant variable.",
        ),
        (
            "function outer() {\n  function inner(o) {\n    return o.missing.deep;\n  }\n  return inner;\n}\n\
             try { outer()({}); } catch (e) { print(e.stack); }\n\
             function caller(x) { return x.notAFunction(1); }\n\
             try { caller({}); } catch (e) { print(e.message); }",
            "TypeError: Cannot read properties of undefined (reading 'deep')\n    at inner (t.js:3:22)\n    at t.js:7:14\nx.notAFunction is not a function",
        ),
        (
            "function add(a, b) { return a + b; }\nconst arrow = (x) =>\n  x * 2;\nclass K { m(p = 1) { return p; } static get s() { return 1; } }\n\
             print(add.toString()); print(arrow.toString()); print(K.prototype.m.toString());\n\
             print(Object.getOwnPropertyDescriptor(K, 's').get.toString());\n\
             add(1, 2); arrow(1); new K().m(); K.s;\n\
             print(add.toString() + '|' + arrow.toString() + '|' + K.prototype.m.toString());",
            "function add(a, b) { return a + b; }\n(x) =>\n  x * 2\nm(p = 1) { return p; }\nget s() { return 1; }\nfunction add(a, b) { return a + b; }|(x) =>\n  x * 2|m(p = 1) { return p; }",
        ),
        (
            // A function with a few wide units in its text (the
            // mostly-Latin-1 form of the kept source) and in its names.
            "function quote() { return '\u{2019}' + (() => '\u{e9}')(); }\nfunction \u{3B1}(\u{3B2}) { return () => \u{3B2}; }\n\
             print(quote(), \u{3B1}(3)(), \u{3B1}.name, quote.toString());\n\
             function bad() {\n  return '\u{2019}'.x.y;\n}\ntry { bad(); } catch (e) { print(e.stack.split('\\n')[1]); }",
            "\u{2019}\u{e9} 3 \u{3B1} function quote() { return '\u{2019}' + (() => '\u{e9}')(); }\n    at bad (t.js:5:16)",
        ),
    ]);
}

#[test]
fn modules_compile_their_functions_at_the_first_call() {
    for lazy in [true, false] {
        for stress in [false, true] {
            let out = on_big_stack(move || {
                let mut rt = runtime_with_tests(RuntimeConfig {
                    heap: HeapConfig {
                        stress,
                        ..HeapConfig::default()
                    },
                    lazy_functions: lazy,
                    ..RuntimeConfig::default()
                });
                let source = "export let count = 0;
                    export function bump() { count++; return () => count; }
                    const read = bump();
                    gc();
                    print(read(), typeof this, (() => typeof this)());
                    export default async function () { await null; print('default'); }";
                common::eval_module(&mut rt, 0, source, ("m.js", (0, 0))).expect("the module runs");
                rt.host_data_mut::<common::Output>()
                    .map(|output| output.take())
            });
            assert_eq!(
                out,
                Some(vec!["1 undefined undefined".to_owned()]),
                "lazy {lazy}, stress {stress}"
            );
        }
    }
}

#[test]
fn a_first_call_deep_in_native_reentry_can_run_out_of_recursion_budget() {
    // ADR 0054 section 3: the second parse charges the shared budget from
    // the depth of the call. A function that nests 1,000 levels parses with
    // its script, but not under 200 native re-entries (`String` of an
    // object calls its `toString` through Rust recursion); the call throws
    // the `RangeError` of a stack overflow, and the function still runs
    // later. While the runtime has the tree of the script (ADR 0081), there
    // is no second parse, and the call runs as in an eager compile.
    let depth = 1000;
    let body = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let declarations = format!(
        "function deep() {{ return {body}; }}
         function r(n) {{ return n ? String({{ toString() {{ return r(n - 1); }} }}) : deep().length; }}"
    );
    let calls = "try { r(200); print('no error'); } catch (e) { print(e.name); }
         print(Array.isArray(deep()));";
    for (lazy, keep, expected) in [
        (true, true, "no error\ntrue"),
        (true, false, "RangeError\ntrue"),
        (false, true, "no error\ntrue"),
    ] {
        let declarations = declarations.clone();
        let out = on_big_stack(move || {
            let mut rt = runtime_with_tests(RuntimeConfig {
                lazy_functions: lazy,
                ..RuntimeConfig::default()
            });
            run_in_named(&mut rt, &declarations, "t.js");
            if !keep {
                rt.drop_kept_syntax_trees();
            }
            run_in_named(&mut rt, calls, "t.js")
        });
        assert_eq!(out, expected, "lazy: {lazy}, keep: {keep}");
    }
}

#[test]
fn a_first_call_near_the_heap_limit_ends_the_same_way_with_and_without_the_tree() {
    // The compile at a first call needs room for the tree of its function (ADR 0026 section 3),
    // also when the tree is there already (ADR 0081 section 5).
    // Live data may fill nine tenths of the heap, so the tree of the function is larger than the rest.
    const LIMIT: usize = 4 << 20;
    let declaration = format!(
        "function f() {{ {} return 7; }}",
        "a = b + 1;".repeat(3_000)
    );
    let run = |fill: usize, keep: bool| {
        let declaration = declaration.clone();
        on_big_stack(move || {
            let mut rt = Runtime::new(RuntimeConfig {
                heap: HeapConfig {
                    limit: LIMIT,
                    ..HeapConfig::default()
                },
                ..RuntimeConfig::default()
            })
            .expect("a runtime");
            rt.eval("var b = 1, a;").expect("the variables");
            rt.eval(&declaration).expect("the declaration runs");
            if !keep {
                rt.drop_kept_syntax_trees();
            }
            let fill = format!("var o = []; for (let i = 0; i < {fill}; i++) o.push({{ i }});");
            if rt.eval(&fill).is_err() {
                return "no room for the objects".to_owned();
            }
            match rt.eval("f()") {
                Ok(value) => rt.display(value),
                Err(error) => format!("{error:?}"),
            }
        })
    };
    let mut results = Vec::new();
    for fill in (5_000..30_000).step_by(500) {
        let with_tree = run(fill, true);
        assert_eq!(with_tree, run(fill, false), "{fill} objects");
        results.push(with_tree);
    }
    assert_eq!(results.first().map(String::as_str), Some("7"));
    assert!(
        results.iter().any(|r| r.contains("HeapLimit")),
        "{results:?}"
    );
}
