//! The operands, the fused jumps and the direct destinations of compiled
//! code (ADR 0026, amendment of M30 step 2): what a script sees of them,
//! compared with Node.js 22. `data/operand_cases.js` runs every operator
//! with every pair of 35 operands in every form that the compiler has;
//! `data/operand_positions.js` has the error positions, the order of
//! evaluation, `valueOf`, getters and setters with side effects, a local
//! that keeps its value when its assignment throws, elements of arrays and
//! typed arrays, and completion values. (To make the expected text: run the
//! scripts with Node.js and `globalThis.print = (...a) =>
//! console.log(a.map(String).join(" "))`.)

mod common;

use common::{check_script_cases, run_script};

const CASES: &str = include_str!("data/operand_cases.js");

/// Every operator with every pair of operands: the forms agree with each
/// other, and the results with those of Node.js (a hash for each operator).
#[test]
fn operators_in_every_form() {
    let expected = include_str!("data/operand_cases.expected");
    assert_eq!(run_script(CASES, false).trim_end(), expected.trim_end());
}

/// The same with fewer operands in the GC stress mode: the forms agree.
#[test]
fn operators_in_the_stress_mode() {
    let out = run_script(&format!("var FEW = true; {CASES}"), true);
    assert!(out.ends_with("different: 0"), "{out}");
}

/// Error positions, the order of evaluation, side effects and completion
/// values.
#[test]
fn positions_and_side_effects() {
    check_script_cases(&[(
        include_str!("data/operand_positions.js"),
        include_str!("data/operand_positions.expected"),
    )]);
}
