//! The call paths of the interpreter (ADR 0026 sections 5 and 15, M7
//! 13b): the frame setup of script calls, the binding of `this`, the
//! arguments objects (made from a template after the first one of a
//! realm), native calls and their errors. Every case runs normally and in
//! the GC stress mode. The expected outputs come from Node.js 22 and 26 (a
//! black box), with `print` for `console.log`.

mod common;

use common::{
    assert_clean, check_cases, check_script_cases, on_big_stack, run_in, runtime_with_tests,
};
use swb_js::{PropertyDescriptor, Runtime, RuntimeConfig};

/// The first arguments object of a realm gives the template of the later
/// ones (sloppy and strict); changes to the first object do not reach
/// them.
#[test]
fn arguments_objects_after_the_first_of_a_realm() {
    check_cases(ARGUMENTS_TEMPLATES);
}

/// Mapped arguments alias their parameters both ways (also after `delete`
/// and `defineProperty`, with repeated names and missing arguments);
/// unmapped and strict ones do not.
#[test]
fn mapped_and_unmapped_arguments() {
    check_cases(MAPPED);
}

/// Iteration, keys, identity, `callee`, many arguments, nested functions
/// and arrows.
#[test]
fn arguments_object_contents() {
    check_cases(CONTENTS);
}

/// `OrdinaryCallBindThis` (§10.2.1.2) for sloppy, strict and arrow
/// functions.
#[test]
fn this_binding() {
    check_cases(THIS);
}

/// Missing and extra arguments, `call`, `apply`, `bind`, `new.target`,
/// class constructors without `new`, deep recursion and its `RangeError`,
/// the messages of calls of values that are not functions, natives.
#[test]
fn call_paths() {
    check_cases(CALLS);
}

/// Generators and async functions that use `arguments` and suspend.
#[test]
fn generators_and_async_functions() {
    check_cases(SUSPENDING);
}

/// Every way of a call (M30 step 3): a callee that changes at one site,
/// arguments and `this`, `call`, `apply` and bound functions, accessors,
/// constructors, the built-in functions with a leaf
/// (`builtins/leaf.rs`) with each kind of argument, callbacks that change
/// their array and every kind of result, comparators and stack texts.
#[test]
fn every_way_of_a_call() {
    check_script_cases(&[(
        include_str!("data/call_paths.js"),
        include_str!("data/call_paths.expected"),
    )]);
}

/// Recursion to the limit through each way of a call gives the same
/// `RangeError`. The stress mode has a low limit: each of its collections
/// marks the whole stack.
#[test]
fn recursion_to_the_limit() {
    for (stress, frame_limit) in [(false, RuntimeConfig::default().frame_limit), (true, 100)] {
        let out = on_big_stack(move || {
            let mut config = RuntimeConfig {
                frame_limit,
                ..RuntimeConfig::default()
            };
            config.heap.stress = stress;
            let mut rt = runtime_with_tests(config);
            let out = run_in(&mut rt, include_str!("data/call_limits.js"));
            assert_clean(&rt);
            out
        });
        let expected = include_str!("data/call_limits.expected");
        assert_eq!(out.trim_end(), expected.trim_end(), "stress: {stress}");
    }
}

/// A hot site that calls functions of two realms in turns: the globals,
/// the `this` of sloppy functions, the prototypes of `new`, the results
/// and the errors of the built-in functions belong to the realm of the
/// callee.
#[test]
fn calls_across_realms() {
    for stress in [false, true] {
        let mut config = RuntimeConfig::default();
        config.heap.stress = stress;
        let mut rt = Runtime::new(config).expect("a runtime");
        let other = rt.create_realm().expect("a second realm");
        for realm in [0, other] {
            rt.eval_named_at(realm, REALM_SETUP, "", (0, 0), None)
                .expect("the setup");
        }
        rt.eval_named_at(other, "var name = 'other';", "", (0, 0), None)
            .expect("the setup");
        let global = rt.global(0).expect("a global");
        let second = rt.global(other).expect("a global");
        let key = rt.key_from_str("other").expect("a key");
        let property = PropertyDescriptor::data(second.into(), true, true, true);
        rt.define_property(global, key, property)
            .expect("a property");
        for (source, expected) in REALM_CASES {
            let value = rt.eval(source).expect(source);
            let text = rt.to_rust_string(value).expect("a text");
            assert_eq!(text, *expected, "{source} (stress: {stress})");
        }
    }
}

const REALM_SETUP: &str = r"
var name = 'first';
function plain() { return name; }
function sloppy() { return this.name; }
function args() { return Object.getPrototypeOf(arguments) === Object.prototype && arguments.length; }
function rest(...r) { return r instanceof Array; }
function Old() { this.x = 1; }
var Base = class { constructor() { this.y = 2; } };
var Derived = class extends Base { constructor() { super(); this.z = 3; } };
function bare() {}
bare.prototype = null;
var bound = sloppy.bind(undefined);
var o = { get g() { return name; }, set s(v) { this.seen = name + v; }, sloppy };
function caught(f) { try { f(); return 'none'; } catch (e) { return e instanceof TypeError; } }
";

/// The expected texts come from the specification; Node.js 26 gives the
/// same with a context of `node:vm` as the second realm.
const REALM_CASES: &[(&str, &str)] = &[
    (
        "function turns(f) { var w = [this, other, this, other], r = []; for (var i = 0; i < 4; i++) r.push(f(w[i])); return r.join(); }
         turns(w => w.plain())",
        "first,other,first,other",
    ),
    (
        "turns(w => { var f = w.sloppy; return f(); })",
        "first,other,first,other",
    ),
    ("turns(w => w.sloppy())", "first,other,first,other"),
    (
        "turns(w => w.sloppy.call(null) + w.sloppy.call(o))",
        "firstundefined,otherundefined,firstundefined,otherundefined",
    ),
    ("turns(w => w.bound())", "first,other,first,other"),
    ("turns(w => w.args(1, 2))", "2,2,2,2"),
    ("turns(w => w.rest(1))", "true,true,true,true"),
    (
        "turns(w => { w.o.s = 1; return w.o.g + w.o.seen; })",
        "firstfirst1,otherother1,firstfirst1,otherother1",
    ),
    (
        "turns(w => { var f = new w.Old, d = new w.Derived, b = new w.bare;
           return [f instanceof w.Old, d instanceof w.Base, d.y + d.z,
                   Object.getPrototypeOf(b) === w.Object.prototype].join('|'); })",
        "true|true|5|true,true|true|5|true,true|true|5|true,true|true|5|true",
    ),
    // The callbacks of the built-in functions of one realm with the
    // functions of the other.
    (
        "turns(w => [1, 2].map(w.sloppy).join('|'))",
        "first|first,other|other,first|first,other|other",
    ),
    (
        "turns(w => { var r = w.Array.prototype.map.call([1], sloppy); return r[0] + (r instanceof w.Array); })",
        "firsttrue,firsttrue,firsttrue,firsttrue",
    ),
    (
        "turns(w => w.Float64Array.of(1, 2).map(() => w.plain().length) instanceof w.Float64Array)",
        "true,true,true,true",
    ),
    // The errors of built-in functions, with and without a leaf.
    (
        "turns(w => w.caught(() => w.Math.floor(Symbol())) + '|' + caught(() => w.Math.max(1, 1n)))",
        "true|true,true|false,true|true,true|false",
    ),
    (
        "turns(w => caught(() => w.Map.prototype.get.call({}, 1)))",
        "true,false,true,false",
    ),
    (
        "turns(w => w.caught(w.Base))",
        "true,true,true,true",
    ),
    (
        "turns(w => w.String.prototype.charCodeAt.call('abc', 1) + w.Math.imul(2, 3))",
        "104,104,104,104",
    ),
];

const ARGUMENTS_TEMPLATES: &[(&str, &str)] = &[(
    r"function first(a, b) { arguments.length = 7; arguments.extra = 1; delete arguments.callee; arguments[0] = 'x'; return a; }
function later(a, b) { return [arguments.length, typeof arguments.extra, typeof arguments.callee, arguments[0], a, Object.getOwnPropertyNames(arguments).join()].join(' '); }
print(first(1, 2), later(3), later(4, 5, 6));
function strictFirst() { 'use strict'; arguments.length = 0; return Object.getOwnPropertyNames(arguments).join(); }
function strictLater(a) { 'use strict'; var d = Object.getOwnPropertyDescriptor(arguments, 'callee'); return [arguments.length, typeof d.get, d.get === d.set, d.enumerable, d.configurable, Object.getOwnPropertyNames(arguments).join()].join(' '); }
print(strictFirst(1, 2), strictLater(), strictLater(1, 2, 3));",
    r"x 1 undefined function 3 3 0,length,callee 3 undefined function 4 4 0,1,2,length,callee
0,1,length,callee 0 function true false false length,callee 3 function true false false 0,1,2,length,callee",
)];

const MAPPED: &[(&str, &str)] = &[(
    r"function m(a, b) { arguments[0] = 10; b = 20; var r = [a, arguments[1], arguments.length]; arguments[2] = 30; return r.concat(arguments[2], arguments.length).join(); }
print(m(1, 2), m(1), m(1, 2, 3, 4));
function md(a) { delete arguments[0]; arguments[0] = 5; return a + ',' + arguments[0]; }
print(md(1), md(2));
function mdef(a) { Object.defineProperty(arguments, '0', { value: 7, writable: false }); a = 8; return a + ',' + arguments[0]; }
print(mdef(1), mdef(2));
function dup(a, a) { arguments[1] = 9; return a + ',' + arguments[0] + ',' + arguments[1]; }
print(dup(1, 2), dup(1));
function unm(a = 0, b) { arguments[0] = 99; return a + ',' + arguments[0] + ',' + arguments.length; }
print(unm(1, 2), unm());
function sm(a) { 'use strict'; arguments[0] = 99; a = 5; return a + ',' + arguments[0]; }
print(sm(1), sm(2));",
    r"10,20,2,30,2 10,,1,30,1 10,20,4,30,4
1,5 2,5
8,7 8,7
9,1,9 undefined,1,9
1,99,2 0,99,0
5,99 5,99",
)];

const CONTENTS: &[(&str, &str)] = &[(
    r"function it() { return [...arguments].join('-') + ' ' + Array.prototype.slice.call(arguments, 1).join('-'); }
print(it(1, 2, 3), it(), it('a'));
function keys() { var k = []; for (var p in arguments) k.push(p); return k.join() + ' ' + JSON.stringify(arguments) + ' ' + Object.keys(arguments).length; }
print(keys(1, 2), keys());
function same() { return arguments === arguments; }
function distinct() { return arguments; }
print(same(), distinct(1) !== distinct(1), Object.getPrototypeOf(distinct()) === Object.prototype, Object.prototype.toString.call(distinct()));
function callee() { return arguments.callee === callee; }
print(callee(), callee(1, 2));
function many() { return arguments.length + ':' + arguments[arguments.length - 1]; }
var big = []; for (var i = 0; i < 1000; i++) big.push(i);
print(many.apply(null, big), many.apply(null, []), many(...big.slice(0, 3)));
function nested() { var outer = arguments; return (function () { return outer.length + arguments.length; })(1, 2, 3); }
print(nested(1), nested());
function arrow() { return (() => arguments[0] + arguments.length)(); }
print(arrow(5, 6), arrow());",
    r#"1-2-3 2-3   a 
0,1 {"0":1,"1":2} 2  {} 0
true true true [object Arguments]
true true
1000:999 0:undefined 3:2
4 3
7 NaN"#,
)];

const THIS: &[(&str, &str)] = &[(
    r"function sloppy() { return typeof this + ':' + (this === globalThis); }
function strict() { 'use strict'; return typeof this + ':' + String(this); }
print(sloppy(), sloppy.call(undefined), sloppy.call(null), sloppy.call(1), sloppy.call('s'), sloppy.call({}));
print(strict(), strict.call(undefined), strict.call(null), strict.call(1), strict.call('s'));
var o = { f: sloppy, g: strict, h: () => typeof this };
print(o.f(), o.g(), o.h(), (0, o.f)(), (0, o.g)());
Number.prototype.self = function () { return typeof this; }; Boolean.prototype.s2 = function () { 'use strict'; return typeof this; };
print((5).self(), true.s2());",
    r"object:true object:true object:true object:false object:false object:false
undefined:undefined undefined:undefined object:null number:1 string:s
object:false object:[object Object] object object:true undefined:undefined
object boolean",
)];

const CALLS: &[(&str, &str)] = &[(
    r"function count(a, b, c) { return [a, b, c].join(); }
print(count(), count(1), count(1, 2, 3, 4), count.call(null, 1, 2), count.apply(null, [1, 2, 3]), count.bind(null, 1)(2));
function nt() { return new.target === nt; }
print(nt(), new nt() instanceof nt, Reflect.construct(nt, []) instanceof nt);
class K { constructor(x) { this.x = x; } }
try { K(1); } catch (e) { print(e.constructor.name, e.message); }
try { (class {})(); } catch (e) { print(e.message); }
function rec(n) { return n === 0 ? 0 : 1 + rec(n - 1); }
print(rec(5000));
try { (function deep() { deep(); })(); } catch (e) { print(e.constructor.name, e.message); }
function thrower() { throw new Error('boom'); }
function mid() { return thrower(); }
try { mid(); } catch (e) { print(e.message, e.stack.split('\n').length > 2); }
var notf = 1;
try { notf(); } catch (e) { print(e.message); }
try { new count.bind()(); print('ok'); } catch (e) { print(e.message); }
try { new Math.abs(); } catch (e) { print(e.message); }
print([1, 2, 3].map(function (x) { return x * this.k; }, { k: 2 }).join());
print(Date.now() > 0, typeof Date.now(), Math.max(1, 5, 3), 'abc'.slice(1), [1].push(2, 3));",
    r",, 1,, 1,2,3 1,2, 1,2,3 1,2,
false true true
TypeError Class constructor K cannot be invoked without 'new'
Class constructors cannot be invoked without 'new'
5000
RangeError Maximum call stack size exceeded
boom true
notf is not a function
count.bind is not a constructor
Math.abs is not a constructor
2,4,6
true number 5 bc 3",
)];

const SUSPENDING: &[(&str, &str)] = &[(
    r"function* gen(a) { var x = yield a + arguments.length; yield x * 2; return arguments[0]; }
var g = gen(3, 4);
print(JSON.stringify(g.next()), JSON.stringify(g.next(5)), JSON.stringify(g.next()), JSON.stringify(g.next()));
async function af(a) { await null; return a + arguments.length; }
af(1, 2).then(v => print('async', v));
function wrap(x) { return af(x); }
wrap(10).then(v => print('wrapped', v));
undefined;",
    r#"{"value":5,"done":false} {"value":10,"done":false} {"value":3,"done":true} {"done":true}
async 3
wrapped 11"#,
)];
