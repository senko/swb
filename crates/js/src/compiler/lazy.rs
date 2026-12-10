//! Function bodies that compile at their first call (ADR 0054).
//!
//! A compile starts at its root function (the script, the module, or the
//! function of a stub) and descends: [`plan`] decides for each function
//! whether it gets code now ([`Plan::Compile`]), a stub ([`Plan::Stub`]:
//! its parent got code, and nothing requires its code now) or nothing yet
//! ([`Plan::Skip`]: it is inside a stub, or outside the root). A stub
//! keeps what the parse of its text alone needs ([`StubSpec`]); its first
//! call compiles it ([`compile_stub`], called from the VM's call path).

use std::collections::HashMap;
use std::rc::Rc;

use swb_js_syntax::{
    BindingId, BindingKind, ExprKind, FunctionId, FunctionKind, LazyFunction, OuterBinding,
    ScopeKind, Script, Storage,
};
use swb_js_text::{RecursionBudget, String16};

use super::{CResult, CompileError, Session};
use crate::bytecode::{FunctionCode, LazyCode, OuterEntry, PrivateKind};
use crate::error::{Error, ThrowKind};
use crate::heap::{Gc, Heap};

/// A list of this many elements or more (call arguments, an array or
/// object literal) makes its function and the ones around it compile at
/// once: its temporaries could exhaust the registers of a function, an
/// error that must come with the compile of the script (ADR 0054 section
/// 1, rule 7).
const LARGE_LIST: usize = 16_384;

/// A function with more declared registers than this compiles at once
/// (rule 7).
const LARGE_FRAME: u32 = 32_768;

/// A function whose text has this many code units or more compiles with
/// its parent (rule 8): the functions inside it get stubs, so its own code
/// is a small part of its text, and its first call would parse all of the
/// text again.
const LARGE_FUNCTION: u32 = 32_768;

/// What a compile does with a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Its code is made now.
    Compile,
    /// It gets a stub; its code is made at its first call.
    Stub,
    /// Nothing now: it is inside a stub, or not part of this compile.
    Skip,
}

/// A captured binding of a stub before the heap things exist.
#[derive(Clone, Debug)]
pub(crate) struct OuterSpec {
    pub(crate) name: String16,
    pub(crate) kind: BindingKind,
    pub(crate) tdz: bool,
    /// A private environment: (name with `#`, index, kind) of the private
    /// names that the function uses.
    pub(crate) private: Vec<(String16, u32, PrivateKind)>,
}

/// What a stub keeps, before the heap things exist.
#[derive(Clone, Debug)]
pub(crate) struct StubSpec {
    pub(crate) function: LazyFunction,
    pub(crate) outer: Vec<OuterSpec>,
}

/// The outer bindings of a function compiled at its first call: the
/// synthetic bindings of its parse with the stub's entries (for the
/// entries of the stubs inside it).
#[derive(Default)]
pub(crate) struct LazyOuter {
    pub(crate) entries: Vec<OuterSpec>,
    pub(crate) by_binding: HashMap<BindingId, usize>,
}

/// The plan of a compile whose code starts at `root`. With `lazy` false,
/// every function of the root's tree compiles.
pub(crate) fn plan(script: &Script, root: FunctionId, lazy: bool) -> Vec<Plan> {
    let count = script.ast.function_count();
    let mut plan: Vec<Option<Plan>> = vec![None; count];
    if let Some(slot) = plan.get_mut(root.index()) {
        *slot = Some(Plan::Compile);
    }
    // The functions that rules 6 and 7 of ADR 0054 section 1 keep.
    let forced = if lazy {
        let mut forced = called_where_defined(script);
        mark_large_lists(script, &mut forced);
        forced
    } else {
        Vec::new()
    };
    for id in script.ast.function_ids() {
        // Walk up to a function with a plan, then decide on the way down.
        let mut chain = Vec::new();
        let mut current = Some(id);
        let mut above = Plan::Skip;
        while let Some(f) = current {
            if let Some(Some(known)) = plan.get(f.index()) {
                above = *known;
                break;
            }
            chain.push(f);
            current = script.ast.function(f).parent;
        }
        for f in chain.into_iter().rev() {
            let decided = match above {
                Plan::Compile if !lazy || must_compile(script, f, &forced) => Plan::Compile,
                Plan::Compile => Plan::Stub,
                Plan::Stub | Plan::Skip => Plan::Skip,
            };
            if let Some(slot) = plan.get_mut(f.index()) {
                *slot = Some(decided);
            }
            above = decided;
        }
    }
    plan.into_iter().map(|p| p.unwrap_or(Plan::Skip)).collect()
}

/// Marks in `eager` the functions that contain a list of [`LARGE_LIST`]
/// elements or more, with the functions around them (rule 7). The
/// function of a list is the innermost one whose source range has it (a
/// list in the computed key of a method marks the method too, which only
/// compiles it at once).
///
/// The cost is the number of large lists times the number of functions:
/// a list needs 16,384 elements, so a script has at most about 400 of
/// them in 13 MB of source, against about 62,000 functions (25 million
/// span tests at most), and only a script with a large list pays at all.
fn mark_large_lists(script: &Script, eager: &mut [bool]) {
    let ast = &script.ast;
    for e in ast.expr_ids() {
        let large = match ast.expr(e).kind {
            ExprKind::Call { arguments, .. } | ExprKind::New { arguments, .. } => {
                arguments.len() >= LARGE_LIST
            }
            ExprKind::Array(items) => items.len() >= LARGE_LIST,
            ExprKind::Object(properties) => properties.len() >= LARGE_LIST,
            _ => false,
        };
        if !large {
            continue;
        }
        let at = ast.expr(e).span.start;
        let owner = ast
            .function_ids()
            .filter(|&f| {
                let span = ast.function(f).span;
                span.start <= at && at < span.end
            })
            .min_by_key(|&f| {
                let span = ast.function(f).span;
                span.end - span.start
            });
        let mut current = owner;
        while let Some(f) = current {
            if let Some(slot) = eager.get_mut(f.index()) {
                *slot = true;
            }
            current = ast.function(f).parent;
        }
    }
}

/// Per function: whether it is called where it is defined (rule 6): the
/// callee of a call or `new`, also in parentheses or through `.call` and
/// `.apply`; and a function that is an argument of such a call (the
/// factory of the UMD pattern `!function (root, factory) {...}(this,
/// function () {...})`, which the wrapper calls at once: measured on
/// OpenStreetMap's bundle, where three factories of 1.05 M, 150 K and 87 K
/// code units were parsed a second time at their first call).
fn called_where_defined(script: &Script) -> Vec<bool> {
    let ast = &script.ast;
    let unparen = |mut e| {
        while let ExprKind::Paren(inner) = ast.expr(e).kind {
            e = inner;
        }
        e
    };
    let mut called = vec![false; ast.function_count()];
    for e in ast.expr_ids() {
        let (callee, arguments) = match ast.expr(e).kind {
            ExprKind::Call {
                callee, arguments, ..
            }
            | ExprKind::New { callee, arguments } => (unparen(callee), arguments),
            _ => continue,
        };
        let target = match ast.expr(callee).kind {
            ExprKind::Member {
                object, property, ..
            } if script
                .names
                .get(property)
                .is_some_and(|name| name.eq_str("call") || name.eq_str("apply")) =>
            {
                unparen(object)
            }
            _ => callee,
        };
        let ExprKind::Function(f) = ast.expr(target).kind else {
            continue;
        };
        if let Some(slot) = called.get_mut(f.index()) {
            *slot = true;
        }
        for &argument in ast.exprs(arguments) {
            if let ExprKind::Function(g) = ast.expr(unparen(argument)).kind
                && let Some(slot) = called.get_mut(g.index())
            {
                *slot = true;
            }
        }
    }
    called
}

/// Whether a function whose parent gets code must get code now too
/// (ADR 0054 section 1); `forced` has the functions of rules 6 and 7.
fn must_compile(script: &Script, id: FunctionId, forced: &[bool]) -> bool {
    let function = script.ast.function(id);
    let analysis = script.scopes.function(id);
    LazyFunction::of(script, id).is_none()
        || function.span.end.saturating_sub(function.span.start) >= LARGE_FUNCTION
        || analysis.needs_scope_description
        || analysis.register_count > LARGE_FRAME
        || forced.get(id.index()).copied().unwrap_or(false)
        || in_dynamic_or_derived_code(script, function.parent)
        || in_with_body(script, function.scope)
}

/// Whether a function or one around it has a direct `eval` or is a
/// derived constructor.
fn in_dynamic_or_derived_code(script: &Script, mut current: Option<FunctionId>) -> bool {
    while let Some(f) = current {
        let function = script.ast.function(f);
        if function.kind == FunctionKind::DerivedConstructor
            || script.scopes.function(f).has_direct_eval
        {
            return true;
        }
        current = function.parent;
    }
    false
}

/// Whether a scope is inside the body of a `with` statement.
fn in_with_body(script: &Script, scope: swb_js_syntax::ScopeId) -> bool {
    let mut current = script.scopes.scope(scope).parent;
    while let Some(s) = current {
        let entry = script.scopes.scope(s);
        if entry.kind == ScopeKind::With {
            return true;
        }
        current = entry.parent;
    }
    false
}

/// The private name bindings that the code of each stub (and of the
/// functions inside it) uses.
pub(crate) fn private_uses(script: &Script, plan: &[Plan]) -> HashMap<FunctionId, Vec<BindingId>> {
    let mut uses: HashMap<FunctionId, Vec<BindingId>> = HashMap::new();
    for &(reference, binding) in script.scopes.private_references() {
        let scope = script.scopes.reference(reference).scope;
        let mut current = Some(script.scopes.scope(scope).function);
        while let Some(f) = current {
            match plan.get(f.index()) {
                Some(Plan::Stub) => {
                    let list = uses.entry(f).or_default();
                    if !list.contains(&binding) {
                        list.push(binding);
                    }
                    break;
                }
                Some(Plan::Skip) => current = script.ast.function(f).parent,
                _ => break,
            }
        }
    }
    uses
}

/// The entries of a stub: one per capture, in the order of its capture
/// list ([`OuterSpec`]).
pub(crate) fn stub_entries(
    script: &Script,
    session: &Session,
    id: FunctionId,
    uses: &[BindingId],
) -> Vec<OuterSpec> {
    let scopes = &script.scopes;
    let name_text = |name| {
        script
            .names
            .get(name)
            .map(swb_js_text::Str16::to_string16)
            .unwrap_or_default()
    };
    scopes
        .function(id)
        .captures
        .iter()
        .map(|capture| {
            let binding = scopes.binding(capture.binding);
            let private = if binding.kind == BindingKind::PrivateEnvironment {
                uses.iter()
                    .filter(|&&name| {
                        let scope = scopes.binding(name).scope;
                        scopes.private_environment(scope) == Some(capture.binding)
                    })
                    .filter_map(|&name| {
                        let b = scopes.binding(name);
                        let Storage::Private(index) = b.storage else {
                            return None;
                        };
                        let kind = session
                            .private_kinds
                            .get(&name)
                            .copied()
                            .unwrap_or(PrivateKind::Field);
                        Some((name_text(b.name), index, kind))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let outer = session
                .outer
                .as_ref()
                .and_then(|outer| outer.by_binding.get(&capture.binding))
                .and_then(|&index| session.outer.as_ref()?.entries.get(index));
            match outer {
                // A binding of the code around a function compiled at its
                // first call: the dead zone rule of its stub's entry holds
                // for every function inside it.
                Some(entry) => OuterSpec {
                    name: entry.name.clone(),
                    kind: entry.kind,
                    tdz: entry.tdz,
                    private,
                },
                None => OuterSpec {
                    name: name_text(binding.name),
                    kind: binding.kind,
                    tdz: scopes.closure_needs_tdz(&script.ast, id, capture.binding),
                    private,
                },
            }
        })
        .collect()
}

/// The heap form of a stub's part ([`crate::bytecode::LazyCode`]).
pub(crate) fn lazy_code(heap: &mut Heap, spec: &StubSpec) -> CResult<Box<LazyCode>> {
    Ok(Box::new(LazyCode {
        function: spec.function,
        outer: outer_entries(heap, &spec.outer)?,
        body: std::cell::OnceCell::new(),
    }))
}

/// The heap form of a stub's entries.
fn outer_entries(heap: &mut Heap, specs: &[OuterSpec]) -> CResult<Box<[OuterEntry]>> {
    let mut entries = Vec::with_capacity(specs.len());
    for spec in specs {
        let mut private = Vec::with_capacity(spec.private.len());
        for (name, index, kind) in &spec.private {
            private.push((heap.intern(name.as_str16())?, *index, *kind));
        }
        entries.push(OuterEntry {
            name: heap.intern(spec.name.as_str16())?,
            kind: spec.kind,
            tdz: spec.tdz,
            private: private.into(),
        });
    }
    Ok(entries.into())
}

/// The text of a string of the heap.
fn heap_text(heap: &Heap, string: Gc<crate::string::JsString>) -> CResult<String16> {
    let mut text = String16::new();
    heap.push_string(&mut text, string)?;
    Ok(text)
}

/// The entries of a stub as specs and as the parser's input.
fn stub_input(heap: &Heap, code: &FunctionCode) -> CResult<(Vec<OuterSpec>, Vec<OuterBinding>)> {
    let lazy = code
        .lazy
        .as_ref()
        .ok_or(Error::invariant("a compile of code that is not a stub"))?;
    let mut specs = Vec::with_capacity(lazy.outer.len());
    let mut bindings = Vec::with_capacity(lazy.outer.len());
    for entry in &lazy.outer {
        let mut private = Vec::with_capacity(entry.private.len());
        for &(name, index, kind) in &entry.private {
            private.push((heap_text(heap, name)?, index, kind));
        }
        let spec = OuterSpec {
            name: heap_text(heap, entry.name)?,
            kind: entry.kind,
            tdz: entry.tdz,
            private,
        };
        bindings.push(OuterBinding {
            name: spec.name.clone(),
            kind: spec.kind,
            tdz: spec.tdz,
            private: spec
                .private
                .iter()
                .map(|(name, index, _)| (name.clone(), *index))
                .collect(),
        });
        specs.push(spec);
    }
    Ok((specs, bindings))
}

/// A parse failure of a stub's text: the recursion budget is a
/// `RangeError` at the call; anything else is an engine bug (the first
/// parse accepted the text).
fn parse_failure(error: swb_js_syntax::ParseError) -> CompileError {
    match error.kind {
        swb_js_syntax::ErrorKind::Range => CompileError::Script {
            kind: ThrowKind::RangeError,
            message: error.message,
            offset: error.offset,
        },
        swb_js_syntax::ErrorKind::Syntax => {
            log::warn!(
                "JavaScript engine bug: a function does not parse again at its first call: {} at {}",
                error.message,
                error.offset
            );
            CompileError::Heap(Error::invariant("a function that does not parse again"))
        }
    }
}

/// The compile of a stub at its first call (ADR 0054 section 3): parses
/// its text again below its outer bindings, compiles it (with stubs for
/// the functions inside it that can wait) and returns its code; the
/// caller stores it in the stub. The new code objects of the nested
/// functions are not rooted: the caller stores the body before anything
/// can collect. The heap must have room for the parse's bytes; the
/// compile does not collect.
pub(crate) fn compile_stub(
    heap: &mut Heap,
    stub: &Rc<FunctionCode>,
    budget: &mut RecursionBudget,
    imports: bool,
) -> CResult<Rc<FunctionCode>> {
    let function = stub
        .lazy
        .as_ref()
        .map(|lazy| lazy.function)
        .ok_or(Error::invariant("a compile of code that is not a stub"))?;
    let names = (
        heap_text(heap, stub.name)?,
        heap_text(heap, stub.debug_name)?,
    );
    let input = stub_input(heap, stub)?;
    let mut body = stub
        .source
        .text
        .with_slice(function.start as usize, function.end as usize, |text| {
            compile_text(heap, stub, (text, &function), input, names, budget, imports)
        })
        .ok_or(Error::invariant("a stub outside its source"))??;
    if !body_fits_stub(heap, &body, stub) {
        log::warn!(
            "JavaScript engine bug: a function compiled at its first call does not fit its stub"
        );
        return Err(Error::invariant("a function that does not fit its stub").into());
    }
    // The body's capture list as the parse made it is relative to the
    // synthetic code around it; closures take their cells as the stub
    // says (the same bindings, in the same order).
    let fresh = Rc::get_mut(&mut body).ok_or(Error::invariant("a new body that is shared"))?;
    fresh.captures.clone_from(&stub.captures);
    Ok(body)
}

/// Whether a body agrees with its stub on everything that a closure made
/// before the first call copies from the stub (`this_mode`, `length`, the
/// names), that the frame reads from the body (`strict`, `param_count`)
/// and that the capture lists and the source range share.
pub(super) fn body_fits_stub(heap: &Heap, body: &FunctionCode, stub: &FunctionCode) -> bool {
    let same_text = |a, b| match (heap_text(heap, a), heap_text(heap, b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    body.captures.len() == stub.captures.len()
        && body.span == stub.span
        && body.kind == stub.kind
        && body.this_mode == stub.this_mode
        && body.strict == stub.strict
        && body.param_count == stub.param_count
        && body.length == stub.length
        && same_text(body.name, stub.name)
        && same_text(body.debug_name, stub.debug_name)
}

/// [`compile_stub`] of the function's text (from the function's start
/// offset on): the parse, the session with the outer bindings and the
/// stub's names, the compile.
fn compile_text(
    heap: &mut Heap,
    stub: &Rc<FunctionCode>,
    (text, function): (swb_js_text::Str16<'_>, &LazyFunction),
    (specs, bindings): (Vec<OuterSpec>, Vec<OuterBinding>),
    (name, debug_name): (String16, String16),
    budget: &mut RecursionBudget,
    imports: bool,
) -> CResult<Rc<FunctionCode>> {
    let parsed = swb_js_syntax::parse_lazy_function(text, function, &bindings, budget)
        .map_err(parse_failure)?;
    // The compile data counts against the heap limit while it exists
    // (ADR 0026 section 3); a compile does not collect.
    let size = parsed.script.ast.heap_size() + parsed.script.scopes.heap_size();
    heap.check_room(size)?;
    let script = &parsed.script;
    let mut session = Session::new(script, None);
    for &(binding, entry, index) in &parsed.private_bindings {
        if let Some(&(_, _, kind)) = specs.get(entry).and_then(|spec| spec.private.get(index)) {
            session.private_kinds.insert(binding, kind);
        }
    }
    session.outer = Some(LazyOuter {
        by_binding: parsed
            .outer_bindings
            .iter()
            .enumerate()
            .map(|(index, &binding)| (binding, index))
            .collect(),
        entries: specs,
    });
    let root = parsed.function;
    session.inferred_names.insert(root, name);
    if !debug_name.is_empty() {
        session.debug_names.insert(root, debug_name);
    }
    super::compile_stub_functions(
        heap,
        script,
        (text, function.start),
        budget,
        (session, imports),
        (root, &stub.source),
    )
}
