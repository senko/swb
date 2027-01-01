//! Tests of the instructions that the compiler chooses (ADR 0026, amendment
//! of M30 step 2): constants inside the instruction, results written where
//! they go, one instruction for a comparison and its jump, loops with the
//! test at the bottom. The tests in `tests/operands.rs` compare the results
//! of this code with Node.js.

use std::rc::Rc;

use crate::bytecode::{Constant, FunctionCode, Insn, OperandKind};
use crate::runtime::{Goal, Runtime, RuntimeConfig};

/// The code of the first function of `source`, and the names of its
/// instructions, each with `/k` if it holds a constant; without the
/// `ReturnUndefined` at the end of every function.
fn function(source: &str) -> (Rc<FunctionCode>, String) {
    let mut rt = Runtime::new(RuntimeConfig {
        lazy_functions: false,
        ..RuntimeConfig::default()
    })
    .expect("a runtime");
    let text = swb_js_text::String16::from(source);
    let (_, _, script) = rt
        .parse_and_compile(text.as_str16(), "t.js", (0, 0), Goal::Script)
        .expect("the test script compiles");
    let code = script
        .constants
        .iter()
        .find_map(|constant| match constant {
            Constant::Function(_, code) => Some(Rc::clone(code)),
            _ => None,
        })
        .expect("a function in the test script");
    let (last, body) = code.insns.split_last().expect("an instruction");
    assert!(matches!(last, Insn::ReturnUndefined), "{last:?}");
    let names = body
        .iter()
        .map(|insn| {
            let text = format!("{insn:?}");
            let name = text.split([' ', '{']).next().unwrap_or_default();
            let constant = text.contains(": k");
            format!("{name}{}", if constant { "/k" } else { "" })
        })
        .collect::<Vec<_>>()
        .join(" ");
    (code, names)
}

/// Checks the instructions of each function body (with the parameters `a`,
/// `b` and `o`).
#[track_caller]
fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let (_, actual) = function(&format!("function f(a, b, o) {{ {body} }}"));
        assert_eq!(&actual, expected, "{body}");
    }
}

#[test]
fn constants_are_operands() {
    check(&[
        ("return a + 1", "Add/k Return"),
        ("return a - 0.5", "Sub/k Return"),
        ("return a + 'x'", "Add/k Return"),
        ("return a === undefined", "StrictEq/k Return"),
        ("return a == null", "Eq/k Return"),
        ("return a & -1", "BitAnd/k Return"),
        ("return a[0]", "GetIndex/k Return"),
        ("o[0] = a; return", "SetIndex/k ReturnUndefined"),
        // A literal on the left is exchanged if nobody can see it.
        ("return 2 * a", "Mul/k Return"),
        ("return 2 > a", "Lt/k Return"),
        ("return 2 - a", "Int Sub Return"),
        ("return 'x' + a", "Const Add Return"),
        // These instructions have no constant operand.
        ("return a in 5", "Int In Return"),
        ("return a instanceof 5", "Int InstanceOf Return"),
        // A `BigInt` literal is a heap value, not an operand.
        ("return a + 1n", "Const Add Return"),
        ("return void 0", "Undefined Return"),
        ("return !0", "Bool Return"),
        // A local with this name is a local.
        ("var undefined = a; return b == undefined", "Move Eq Return"),
    ]);
}

#[test]
fn results_go_to_their_destination() {
    check(&[
        ("a = a + b; return a", "Add Return"),
        ("var c = a * b; return c", "Mul Return"),
        ("a = b ? 1 : 2; return a", "JumpIfFalse Int Jump Int Return"),
        ("a = b(); return a", "Move CallPlain Return"),
        ("a = new b(o); return a", "Move Move New Return"),
        // The object of a method call is read once, into `this`.
        ("return o.m(1)", "GetMethod Int Call Return"),
        ("o.x = a", "SetNamed"),
        // A literal for a local goes through a temporary: its parts can
        // read the local.
        ("a = [a]; return a", "NewArray Push Move Return"),
        ("return [a]", "NewArray Push Return"),
        ("return b ? 1 : 2", "JumpIfFalse Int Return Int Return"),
        ("b && o.m()", "JumpIfFalse GetMethod Call"),
    ]);
}

#[test]
fn conditions_are_one_instruction() {
    check(&[
        ("if (a < b) o.x = a", "JumpLt SetNamed"),
        ("if (a === 1) o.x = a", "JumpStrictEq/k SetNamed"),
        ("if (a != null) o.x = a", "JumpEq/k SetNamed"),
        (
            "if (typeof a == 'string') o.x = a",
            "Typeof JumpStrictEq/k SetNamed",
        ),
        ("if (!a) o.x = a", "JumpIfTrue SetNamed"),
        ("if (!(a || b)) o.x = a", "JumpIfTrue JumpIfTrue SetNamed"),
        (
            "if (a && b || o) o.x = a",
            "JumpIfFalse JumpIfTrue JumpIfFalse SetNamed",
        ),
        (
            "switch (a) { case 1: return; case 'x': return 2 }",
            "Move JumpStrictEq/k JumpStrictEq/k Jump ReturnUndefined Int Return",
        ),
        ("if (0) o.x = a", "Jump SetNamed"),
        ("if (1) o.x = a", "SetNamed"),
    ]);
    // `when` and the offset: the jump leaves if the condition is false.
    let (code, _) = function("function f(a, b, o) { if (a !== 1) o.x = a; }");
    let Insn::JumpStrictEq {
        when: true,
        a: 0,
        b,
        offset: 2,
    } = code.insns[0]
    else {
        panic!("{:?}", code.insns[0]);
    };
    assert!(matches!(b.kind(), OperandKind::Constant(_)));
}

#[test]
fn loops_test_at_the_bottom() {
    check(&[
        ("while (a < b) a++", "JumpLt Inc JumpLt LoopEnd"),
        (
            "for (; a < b && o; a++);",
            "JumpLt JumpIfFalse Inc JumpLt JumpIfTrue LoopEnd",
        ),
        ("do a++; while (a < b)", "Inc JumpLt"),
        // A test with a call, and no test, stay at the top.
        ("while (o.m()) a++", "GetMethod Call JumpIfFalse Inc Jump"),
        ("for (;;) a++;", "Inc Jump"),
        ("while (true) a++", "Inc Jump"),
    ]);
}
