//! The check of the compile at the first call (ADR 0054): a script
//! compiled with stubs, whose stubs are then all compiled, must give the
//! same code as the script compiled at once, function by function
//! (instructions, constants, sites, line table, handlers, captures, names,
//! spans). The tests and `swb-js bench-compile --check-lazy` use it.

use std::fmt::Write;
use std::rc::Rc;

use swb_js_text::RecursionBudget;

use super::CResult;
use crate::bytecode::{Constant, FunctionCode};
use crate::heap::Heap;
use crate::string::PropertyKey;
use crate::value::Value;

/// Compiles every stub below `code` (in its constants and in the bodies of
/// the stubs), as first calls would. Returns the number of stubs. Does not
/// collect.
pub(crate) fn compile_all_stubs(
    heap: &mut Heap,
    budget: &mut RecursionBudget,
    code: &Rc<FunctionCode>,
) -> CResult<usize> {
    let mut count = 0;
    let mut work = vec![Rc::clone(code)];
    while let Some(code) = work.pop() {
        if let Some(lazy) = &code.lazy
            && lazy.body.get().is_none()
        {
            let body = super::lazy::compile_stub(heap, &code, budget, true)?;
            if lazy.body.set(body).is_err() {
                return Err(crate::error::Error::invariant("a stub compiled twice").into());
            }
            count += 1;
        }
        let code = code.current();
        for constant in &code.constants {
            if let Constant::Function(_, child) = constant {
                work.push(Rc::clone(child));
            }
        }
    }
    Ok(count)
}

fn key_text(heap: &Heap, key: PropertyKey) -> String {
    match key {
        PropertyKey::String(s) => heap.string_lossy(s, usize::MAX),
        PropertyKey::Index(i) => i.to_string(),
        PropertyKey::Symbol(_) => "@symbol".to_owned(),
    }
}

/// All of a function's code and of its nested functions (the bodies of
/// compiled stubs) as text, one function after the other.
pub(crate) fn fingerprint(heap: &Heap, code: &Rc<FunctionCode>) -> String {
    let mut out = String::new();
    let mut work = vec![Rc::clone(code)];
    while let Some(code) = work.pop() {
        let code = code.current();
        write_code(heap, &code, &mut out);
        let mut children: Vec<_> = code
            .constants
            .iter()
            .filter_map(|c| match c {
                Constant::Function(_, child) => Some(Rc::clone(child)),
                _ => None,
            })
            .collect();
        children.reverse();
        work.extend(children);
    }
    out
}

fn write_code(heap: &Heap, code: &FunctionCode, out: &mut String) {
    let text = |s| heap.string_lossy(s, usize::MAX);
    let _ = writeln!(
        out,
        "function {:?} ({:?}) {:?} span {:?} registers {} params {} length {} this {:?} strict {} {:?} extra {} stub {}",
        text(code.name),
        text(code.debug_name),
        code.kind,
        code.span,
        code.register_count,
        code.param_count,
        code.length,
        code.this_mode,
        code.strict,
        code.strict_ranges,
        code.entry.keeps_arguments(),
        code.lazy.is_some(),
    );
    let _ = writeln!(out, "  captures {:?}", code.captures);
    let _ = writeln!(out, "  lines {:?}", code.lines);
    let _ = writeln!(out, "  handlers {:?}", code.handlers);
    let _ = writeln!(out, "  call names {:?}", code.call_names);
    let _ = writeln!(out, "  globals {:?}", code.globals);
    let keys: Vec<String> = code.sites.iter().map(|&k| key_text(heap, k)).collect();
    let _ = writeln!(out, "  sites {keys:?}");
    for insn in &code.insns {
        let _ = writeln!(out, "  {insn:?}");
    }
    for constant in &code.constants {
        let _ = match constant {
            Constant::Value(Value::String(s)) => writeln!(out, "  const {:?}", text(*s)),
            Constant::Value(Value::BigInt(n)) => {
                let digits = heap
                    .bigint(*n)
                    .ok()
                    .and_then(|v| swb_js_text::bigint::to_string_radix(v, 10).ok())
                    .map(|d| d.into_iter().map(char::from).collect::<String>());
                writeln!(out, "  const bigint {digits:?}")
            }
            // Numbers, booleans, `null` and `undefined` print as they are
            // (no other value is a constant).
            Constant::Value(value) => writeln!(out, "  const {value:?}"),
            Constant::Function(_, child) => writeln!(out, "  function {:?}", child.span),
            Constant::Template(parts) => {
                let list: Vec<(Option<String>, String)> = parts
                    .iter()
                    .map(|p| (p.cooked.map(text), text(p.raw)))
                    .collect();
                writeln!(out, "  template {list:?}")
            }
            Constant::PrivateNames(names) => {
                let list: Vec<String> = names
                    .names
                    .iter()
                    .map(|n| format!("{} {:?} {}", text(n.description), n.kind, n.is_static))
                    .collect();
                writeln!(out, "  private {} {list:?}", text(names.class_name))
            }
            Constant::RegExp(literal) => writeln!(
                out,
                "  regexp {:?} {:?}",
                text(literal.source),
                literal.flags
            ),
        };
    }
}

/// The first line where two fingerprints differ, with the lines before it
/// (for a report).
pub(crate) fn first_difference(expected: &str, actual: &str) -> Option<String> {
    let (a, b): (Vec<&str>, Vec<&str>) = (expected.lines().collect(), actual.lines().collect());
    let at = a
        .iter()
        .zip(&b)
        .position(|(x, y)| x != y)
        .or_else(|| (a.len() != b.len()).then_some(a.len().min(b.len())))?;
    let from = at.saturating_sub(3);
    let show = |lines: &[&str]| {
        lines
            .get(from..(at + 1).min(lines.len()))
            .unwrap_or(&[])
            .join("\n")
    };
    Some(format!("expected:\n{}\nactual:\n{}", show(&a), show(&b)))
}
