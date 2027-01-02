//! The bytecode compiler (ADR 0026 sections 3 and 4): from the AST and the
//! results of the scope analysis of `js-syntax` to code objects.
//!
//! Each function compiles on its own ([`function::FunctionCompiler`]) into
//! a [`Builder`]: instructions, a constant pool with texts and numbers,
//! property sites, the line table. Nothing touches the heap while the
//! functions compile. Then [`materialize`] creates the heap things, the
//! innermost functions first so that a parent's constant pool can refer
//! to its children's code objects, in a no-GC region (ADR 0026 section 3:
//! a collection cannot run during a compile). The verifier
//! (`bytecode/verify.rs`) checks each function before its code object
//! exists.
//!
//! The `impl` of [`function::FunctionCompiler`] is in several files:
//! `function.rs` (setup, registers, emission, scopes), `statement.rs`,
//! `expr.rs` (with `assign.rs` and `call.rs`), `pattern.rs`, `params.rs`,
//! `iterate.rs`, `class.rs`, `dynamic.rs`, `eval.rs` and `positions.rs`.
//!
//! Register allocation: the parameters and local bindings have the
//! registers of the scope analysis; temporaries are allocated above them
//! in stack order while the compiler walks the tree. The total is checked
//! against the operand width (65,535).
//!
//! Recursion: the compiler recurses over the tree and charges the shared
//! recursion budget per level; left-associative chains of binary and
//! logical operators are compiled in a loop.

mod assign;
mod bigint;
mod call;
mod class;
mod debug_names;
mod dynamic;
pub(crate) mod eval;
mod expr;
mod function;
mod iterate;
pub(crate) mod lazy;
pub(crate) mod lazy_check;
#[cfg(test)]
mod lazy_tests;
#[cfg(test)]
mod operand_tests;
mod params;
mod pattern;
mod positions;
mod statement;
mod support;

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use swb_js_syntax::{BindingId, CaptureSource, ClassId, FunctionId, Script};
use swb_js_text::{KeyedMap, RecursionBudget, Str16, String16};

use crate::bytecode::{
    CodeKind, CodeObject, Constant, EntryNeeds, FunctionCode, GlobalDecl, Insn, PrivateKind,
    PrivateNameSpec, PrivateNames, TemplatePart, ThisMode, verify,
};
use crate::error::{Error, ThrowKind};
use crate::heap::{Gc, Generic, Heap};
use crate::string::PropertyKey;
use crate::value::Value;

/// A compile failure.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CompileError {
    /// An error that the script sees: `SyntaxError` or `RangeError`.
    Script {
        kind: ThrowKind,
        message: Cow<'static, str>,
        offset: u32,
    },
    /// A failure of the heap (limit, out of memory) or an engine bug.
    Heap(Error),
}

impl CompileError {
    /// A `SyntaxError` at `offset`.
    pub(crate) fn syntax(offset: u32, message: impl Into<Cow<'static, str>>) -> Self {
        CompileError::Script {
            kind: ThrowKind::SyntaxError,
            message: message.into(),
            offset,
        }
    }

    /// A `RangeError` at `offset`.
    pub(crate) fn range(offset: u32, message: impl Into<Cow<'static, str>>) -> Self {
        CompileError::Script {
            kind: ThrowKind::RangeError,
            message: message.into(),
            offset,
        }
    }

    /// The error for a construct that the compiler does not support:
    /// `SyntaxError` "not supported yet (construct)".
    pub(crate) fn unsupported(offset: u32, construct: &str) -> Self {
        CompileError::syntax(
            offset,
            format!("{} ({construct})", swb_js_syntax::messages::NOT_SUPPORTED),
        )
    }
}

impl From<Error> for CompileError {
    fn from(error: Error) -> Self {
        CompileError::Heap(error)
    }
}

pub(crate) type CResult<T> = Result<T, CompileError>;

/// A constant before the heap things exist.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConstSpec {
    String(String16),
    Number(f64),
    Undefined,
    Null,
    Boolean(bool),
    Function(FunctionId),
    /// The code of the default constructor of a class (made by the
    /// compiler, [`Session::default_constructors`]).
    DefaultConstructor(ClassId),
    /// The (cooked, raw) strings of a tagged template's parts.
    Template(Vec<(Option<String16>, String16)>),
    /// The private names of a class body (see
    /// [`crate::bytecode::PrivateNames`]): (name, kind, static).
    PrivateNames {
        class_name: String16,
        names: Vec<(String16, PrivateKind, bool)>,
    },
    /// A regular expression literal: the pattern text and the flags.
    RegExp(String16, swb_js_regexp::Flags),
    /// A `BigInt` literal: the digits with the radix prefix, and whether
    /// the value is negated (`-1n` is one constant).
    BigInt(String16, bool),
}

/// The compiled form of one function before materialization.
#[derive(Debug)]
pub(crate) struct Builder {
    pub(crate) insns: Vec<Insn>,
    pub(crate) constants: Vec<ConstSpec>,
    /// The key texts of the sites, each once.
    pub(crate) site_keys: Vec<String16>,
    /// Per site, the index of its key in `site_keys`.
    pub(crate) sites: Vec<u32>,
    pub(crate) captures: Vec<CaptureSource>,
    pub(crate) globals: Vec<GlobalDecl>,
    pub(crate) register_count: u32,
    pub(crate) param_count: u32,
    pub(crate) length: u32,
    pub(crate) kind: CodeKind,
    pub(crate) this_mode: ThisMode,
    pub(crate) strict: bool,
    /// See [`crate::bytecode::FunctionCode::strict_ranges`].
    pub(crate) strict_ranges: Vec<(u32, u32)>,
    pub(crate) keeps_extra_args: bool,
    pub(crate) name: Option<String16>,
    pub(crate) lines: Vec<(u32, u32)>,
    pub(crate) call_names: Vec<(u32, u32)>,
    /// The exception handlers, sorted.
    pub(crate) handlers: Vec<crate::bytecode::Handler>,
    /// The range of the function in the source.
    pub(crate) span: (u32, u32),
    /// The scope description of a function with a direct `eval`.
    pub(crate) eval: Option<eval::EvalSpec>,
    /// A stub (ADR 0054): what the compile at its first call needs.
    pub(crate) lazy: Option<lazy::StubSpec>,
}

/// What the compile of every function of a script needs to know of the whole script, collected
/// once from its tree. Plain data: another thread can make it (ADR 0081), and it stays with a kept
/// tree for the functions that compile at their first call ([`ParsedScript`]).
#[derive(Debug, Default)]
pub(crate) struct ScriptFacts {
    /// The class of each constructor and field initializer function.
    pub(crate) function_classes: KeyedMap<FunctionId, ClassId>,
    /// The kind of each private name binding (for Chromium's positions).
    pub(crate) private_kinds: KeyedMap<BindingId, PrivateKind>,
    /// The private name bindings that an expression uses (`o.#x`,
    /// `#x in o`), for V8's name of an anonymous class.
    pub(crate) used_private_names: std::collections::HashSet<BindingId>,
    /// The scopes of each function with a direct `eval`.
    pub(crate) eval_scopes: KeyedMap<FunctionId, Vec<swb_js_syntax::ScopeId>>,
    /// Module code: the index in the module's environment of each
    /// exported binding ([`module_environment`]).
    pub(crate) module_cells: KeyedMap<BindingId, u32>,
    /// The functions directly inside each function.
    pub(crate) children: lazy::Children,
    /// Per function: whether the rules 6 and 7 of ADR 0054 section 1 compile it with its parent.
    /// Empty for a compile without stubs.
    pub(crate) forced: Vec<bool>,
    /// The private names that the code of each function uses, without the functions inside it.
    pub(crate) private_uses: KeyedMap<FunctionId, Vec<BindingId>>,
}

impl ScriptFacts {
    /// The facts of a script; with `lazy` also those that decide about the stubs.
    pub(crate) fn new(script: &Script, lazy: bool) -> Self {
        let mut facts = ScriptFacts {
            eval_scopes: Session::eval_scopes(script),
            module_cells: module_environment(script)
                .into_iter()
                .enumerate()
                .map(|(index, binding)| (binding, index as u32))
                .collect(),
            children: lazy::Children::of(script),
            ..ScriptFacts::default()
        };
        for id in script.ast.class_ids() {
            let class = script.ast.class(id);
            for function in [class.constructor, class.instance_init, class.static_init]
                .into_iter()
                .flatten()
            {
                facts.function_classes.insert(function, id);
            }
            for element in script.ast.class_elements(class.elements) {
                let swb_js_syntax::ClassKey::Private(ident) = element.key else {
                    continue;
                };
                if let Some(binding) = script.scopes.private_name(ident.reference) {
                    let kind = match element.kind {
                        swb_js_syntax::ClassElementKind::Field => PrivateKind::Field,
                        swb_js_syntax::ClassElementKind::Method => PrivateKind::Method,
                        _ => PrivateKind::Accessor,
                    };
                    facts.private_kinds.insert(binding, kind);
                }
            }
        }
        for &(reference, binding) in script.scopes.private_references() {
            if !script.scopes.reference(reference).declaration {
                facts.used_private_names.insert(binding);
            }
        }
        if lazy {
            facts.forced = lazy::forced(script);
            facts.private_uses = lazy::private_uses(script);
        }
        facts
    }
}

/// A parsed script with its facts: what the compile of each of its functions reads. A runtime
/// keeps it for a short time for the functions that compile at their first call
/// (`vm/kept_trees.rs`).
#[derive(Debug)]
pub(crate) struct ParsedScript {
    pub(crate) script: Script,
    pub(crate) facts: Arc<ScriptFacts>,
}

impl ParsedScript {
    /// The facts of `script` added to it.
    pub(crate) fn new(script: Script, lazy: bool) -> Self {
        let facts = Arc::new(ScriptFacts::new(&script, lazy));
        ParsedScript { script, facts }
    }

    /// The bytes of the tree and the scopes, which count against the heap limit during a compile.
    pub(crate) fn heap_size(&self) -> usize {
        self.script.ast.heap_size() + self.script.scopes.heap_size()
    }
}

/// State shared by the functions of one compile: the names that
/// `NamedEvaluation` gives anonymous functions (§8.4.5).
#[derive(Default)]
pub(crate) struct Session {
    pub(crate) facts: Arc<ScriptFacts>,
    pub(crate) inferred_names: KeyedMap<FunctionId, String16>,
    /// The names that Chromium shows in stack traces for anonymous
    /// functions assigned to members (`a.b = function () {}` gives
    /// `a.b`); they do not change the `name` property.
    pub(crate) debug_names: KeyedMap<FunctionId, String16>,
    /// The names that `NamedEvaluation` gives anonymous classes.
    pub(crate) class_names: KeyedMap<ClassId, String16>,
    /// The code of the default constructors (classes without a
    /// `constructor` method).
    pub(crate) default_constructors: KeyedMap<ClassId, Builder>,
    /// Eval code: the captures of the caller's cells.
    pub(crate) caller: Option<eval::CallerPlan>,
    /// The compile of a stub at its first call from its text: its outer
    /// bindings (ADR 0054).
    pub(crate) outer: Option<lazy::LazyOuter>,
}

impl Session {
    /// The session of a compile of functions of the script with `facts`.
    pub(crate) fn new(facts: &Arc<ScriptFacts>) -> Self {
        Session {
            facts: Arc::clone(facts),
            ..Session::default()
        }
    }
}

/// The compiled functions of one compile before the heap things exist: plain data, so that another
/// thread can make it (ADR 0081).
#[derive(Debug)]
pub(crate) struct Compiled {
    /// Each function with its depth below the compile's root, in the order of the ids.
    functions: Vec<(FunctionId, u32, Builder)>,
    defaults: KeyedMap<ClassId, Builder>,
    inferred_names: KeyedMap<FunctionId, String16>,
    debug_names: KeyedMap<FunctionId, String16>,
}

impl Compiled {
    /// About how many bytes the functions take.
    pub(crate) fn heap_size(&self) -> usize {
        self.functions
            .iter()
            .map(|(_, _, builder)| {
                size_of::<(FunctionId, u32, Builder)>()
                    + builder.insns.capacity() * size_of::<Insn>()
                    + builder.constants.capacity() * size_of::<ConstSpec>()
                    + builder.site_keys.capacity() * size_of::<String16>()
                    + builder.lines.capacity() * size_of::<(u32, u32)>()
            })
            .sum()
    }
}

/// The environment of a module (ADR 0034 section 2): the bindings that
/// its local export entries name, each once, in the order of their first
/// entry. Each is a cell of the module function, which the linker makes
/// and gives to the importing modules; [`crate::bytecode::Insn::ModuleCell`]
/// puts it into the binding's register. A re-exported namespace import is
/// not part of it (its cell is the namespace cell of the imported module).
/// Empty for a script.
pub(crate) fn module_environment(script: &Script) -> Vec<BindingId> {
    let Some(record) = &script.module else {
        return Vec::new();
    };
    let scope = script.ast.function(script.top).scope;
    let by_name: HashMap<swb_js_syntax::NameId, BindingId> = script
        .scopes
        .bindings_of(scope)
        .iter()
        .map(|&binding| (script.scopes.binding(binding).name, binding))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut cells = Vec::new();
    for entry in &record.local_exports {
        let Some(&binding) = entry.local_name.and_then(|name| by_name.get(&name)) else {
            continue;
        };
        if script.scopes.binding(binding).kind == swb_js_syntax::BindingKind::Import {
            continue;
        }
        if seen.insert(binding) {
            cells.push(binding);
        }
    }
    cells
}

/// Statistics of compiled code (for measurements).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompileStats {
    /// Functions, including the script.
    pub functions: usize,
    /// Instructions of all functions.
    pub instructions: usize,
    /// The size of one instruction in bytes.
    pub instruction_size: usize,
    /// Constant pool entries.
    pub constants: usize,
    /// Property sites.
    pub sites: usize,
    /// Line table entries.
    pub lines: usize,
    /// The bytes of all code objects (records, instructions and tables).
    pub bytes: usize,
    /// The bytes that the kept source text of the script occupies.
    pub source_bytes: usize,
}

impl CompileStats {
    /// The statistics of a script's code and all nested functions.
    pub(crate) fn of(code: &Rc<FunctionCode>) -> CompileStats {
        let mut stats = CompileStats {
            instruction_size: size_of::<Insn>(),
            source_bytes: code.source.text.byte_size(),
            ..CompileStats::default()
        };
        let mut work = vec![Rc::clone(code)];
        while let Some(code) = work.pop() {
            stats.functions += 1;
            stats.instructions += code.insns.len();
            stats.constants += code.constants.len();
            stats.sites += code.sites.len();
            stats.lines += code.lines.len();
            stats.bytes += size_of::<FunctionCode>() + code.heap_size();
            for constant in &code.constants {
                if let Constant::Function(_, child) = constant {
                    work.push(Rc::clone(child));
                }
            }
        }
        stats
    }
}

/// What a compile may do besides the code of every function.
#[derive(Clone, Copy)]
pub(crate) struct CompileMode {
    /// Whether the runtime has module hooks: without them, `import()` and
    /// `import.meta` are refused (`support.rs`).
    pub(crate) imports: bool,
    /// Whether the functions that can wait get stubs and compile at their
    /// first call (ADR 0054).
    pub(crate) lazy: bool,
}

/// Compiles the functions of a parsed script or module, without the heap ([`finish_script`] makes
/// the code objects). `text` is the source of the script.
pub(crate) fn compile_parsed(
    parsed: &ParsedScript,
    text: Str16<'_>,
    budget: RecursionBudget,
    mode: CompileMode,
) -> CResult<Compiled> {
    let mut budget = budget;
    compile_functions(parsed, text, &mut budget, (None, mode.imports), mode.lazy)
}

/// Makes the code objects of a compiled script or module (`top` is its top-level function).
/// Returns the script's code object (not rooted: the caller runs it or roots it before the next
/// safepoint) and its code.
pub(crate) fn finish_script(
    heap: &mut Heap,
    compiled: Compiled,
    source: &Rc<crate::bytecode::Source>,
    top: FunctionId,
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    materialize(heap, compiled, source, top)
}

/// Compiles eval code (§19.2.1.1 `PerformEval`): its top-level function
/// is eval code (`CodeKind::Eval`); direct eval code reaches the bindings
/// of its caller through `input.caller` (`compiler/eval.rs`). `origin`
/// names the call in stack traces. The code object is not rooted.
pub(crate) fn compile_eval(
    heap: &mut Heap,
    script: Script,
    (source, origin): (Str16<'_>, Rc<str>),
    budget: &mut RecursionBudget,
    (input, imports): (eval::EvalInput, bool),
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    let shared = Rc::new(crate::bytecode::Source::eval_code(source, origin));
    let top = script.top;
    compile_at_once(
        heap,
        script,
        (source, &shared),
        budget,
        (input, imports),
        top,
    )
}

/// Compiles the source of a `Function` constructor call (parsed by
/// `swb_js_syntax::parse_dynamic_function`) and returns the code of the
/// function that it makes (`Script::dynamic_function`; not rooted). The
/// script around the function is global code without declarations, so the
/// function captures nothing; its code object is garbage after the call.
pub(crate) fn compile_dynamic_function(
    heap: &mut Heap,
    script: Script,
    (source, origin): (Str16<'_>, Rc<str>),
    budget: &mut RecursionBudget,
    imports: bool,
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    let function = script
        .dynamic_function
        .ok_or(CompileError::Heap(Error::invariant(
            "a Function constructor source without its function",
        )))?;
    let shared = Rc::new(crate::bytecode::Source::dynamic_function(source, origin));
    let input = eval::EvalInput::default();
    compile_at_once(
        heap,
        script,
        (source, &shared),
        budget,
        (input, imports),
        function,
    )
}

/// Compiles the source of an event handler (parsed by
/// `swb_js_syntax::parse_event_handler`, `host/handler.rs`) and returns
/// the code of its function (not rooted), named `name`. The function's
/// free names are dynamic references through the records of an
/// environment chain, its only capture (the first capture of the eval
/// code around it, `EvalSlot::Capture(0)`), then global names.
pub(crate) fn compile_event_handler(
    heap: &mut Heap,
    script: Script,
    (source, script_name): (Str16<'_>, Rc<str>),
    name: String16,
    budget: &mut RecursionBudget,
    imports: bool,
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    let function = script
        .dynamic_function
        .ok_or(CompileError::Heap(Error::invariant(
            "an event handler source without its function",
        )))?;
    let mut text = crate::bytecode::Source::new(source, script_name);
    text.dynamic_function = true;
    // The body starts on the second line of the source; browsers count
    // the lines of a handler from its body.
    text.start = (u32::MAX, 0);
    let shared = Rc::new(text);
    let input = eval::EvalInput {
        caller: Some(eval::EvalCaller {
            record: Some(crate::bytecode::EvalSlot::Capture(0)),
            ..eval::EvalCaller::default()
        }),
        function_name: Some(name),
        ..eval::EvalInput::default()
    };
    compile_at_once(
        heap,
        script,
        (source, &shared),
        budget,
        (input, imports),
        function,
    )
}

/// Compiles every function of a source that runs now (eval code and functions from strings) and
/// makes its code objects; returns the one of `result`.
fn compile_at_once(
    heap: &mut Heap,
    script: Script,
    (text, source): (Str16<'_>, &Rc<crate::bytecode::Source>),
    budget: &mut RecursionBudget,
    (input, imports): (eval::EvalInput, bool),
    result: FunctionId,
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    let initial = *budget;
    let parsed = ParsedScript::new(script, false);
    let compiled = compile_functions(&parsed, text, budget, (Some(input), imports), false);
    *budget = initial;
    materialize(heap, compiled?, source, result)
}

/// Compiles the functions of the script: all of them, or with `lazy` the
/// ones that cannot wait (ADR 0054). Without `imports` (a runtime without
/// module hooks), `import()` and `import.meta` are refused.
fn compile_functions(
    parsed: &ParsedScript,
    text: Str16<'_>,
    budget: &mut RecursionBudget,
    (input, imports): (Option<eval::EvalInput>, bool),
    lazy: bool,
) -> CResult<Compiled> {
    let script = &parsed.script;
    if !imports && let Some((offset, construct)) = support::first_unsupported(script) {
        return Err(CompileError::unsupported(offset, construct));
    }
    if let Some(offset) = bigint::first_oversized(script) {
        return Err(CompileError::syntax(offset, bigint::TOO_LARGE));
    }
    let mut session = Session::new(&parsed.facts);
    session.caller = input.map(|input| eval::CallerPlan::new(script, input));
    if session.caller.as_ref().is_some_and(|plan| plan.overflow) {
        return Err(CompileError::range(
            0,
            swb_js_syntax::messages::TOO_MANY_CAPTURES,
        ));
    }
    compile_planned(script, (text, 0), budget, session, script.top, lazy)
}

/// Compiles the functions of the tree of `root` that [`lazy::plan`] gives
/// code, and makes the stubs; `text` is the source from its offset `base`
/// on.
fn compile_planned<'a>(
    script: &'a Script,
    text: (Str16<'a>, u32),
    budget: &mut RecursionBudget,
    mut session: Session,
    root: FunctionId,
    lazy: bool,
) -> CResult<Compiled> {
    let facts = Arc::clone(&session.facts);
    let plan = lazy::plan(script, &facts, root, lazy);
    let mut functions = Vec::with_capacity(plan.len());
    for lazy::Planned { id, depth, stub } in plan {
        let builder = if stub {
            let function = swb_js_syntax::LazyFunction::of(script, id)
                .ok_or(Error::invariant("a stub of a function that cannot wait"))?;
            let uses = lazy::private_uses_inside(script, &facts, id);
            let spec = lazy::StubSpec {
                function,
                // The id names the function in the tree of the whole script only.
                id: session.outer.is_none().then_some(id),
                outer: lazy::stub_entries(script, &session, id, &uses),
            };
            function::FunctionCompiler::new(script, id, &mut session, budget, text).stub(spec)
        } else {
            function::FunctionCompiler::new(script, id, &mut session, budget, text).compile()?
        };
        functions.push((id, depth, builder));
    }
    Ok(Compiled {
        functions,
        defaults: session.default_constructors,
        inferred_names: session.inferred_names,
        debug_names: session.debug_names,
    })
}

/// Compiles the function of a stub at its first call (`compiler/lazy.rs`): the code of `root` and
/// of the functions inside it that cannot wait, stubs for the others. `script` is the tree of the
/// whole script or of the function alone, `text` the function's text.
pub(crate) fn compile_stub_functions(
    heap: &mut Heap,
    script: &Script,
    text: (Str16<'_>, u32),
    budget: &mut RecursionBudget,
    session: Session,
    (root, source): (FunctionId, &Rc<crate::bytecode::Source>),
) -> CResult<Rc<FunctionCode>> {
    let initial = *budget;
    let compiled = compile_planned(script, text, budget, session, root, true);
    *budget = initial;
    let (_, body) = finish_all(heap, compiled?, source, Some(root))?;
    body.ok_or(CompileError::Heap(Error::invariant("the stub has no body")))
}

/// The code objects made so far: by function, and the default
/// constructors by class.
struct Done {
    functions: KeyedMap<FunctionId, (Gc<Generic>, Rc<FunctionCode>)>,
    defaults: KeyedMap<ClassId, (Gc<Generic>, Rc<FunctionCode>)>,
}

/// Creates the code objects in the heap, innermost functions first, in a
/// no-GC region. Returns the code of `result` (the script, or the function
/// of a `Function` constructor source).
fn materialize(
    heap: &mut Heap,
    compiled: Compiled,
    source: &Rc<crate::bytecode::Source>,
    result: FunctionId,
) -> CResult<(Gc<Generic>, Rc<FunctionCode>)> {
    let (mut done, _) = finish_all(heap, compiled, source, None)?;
    done.functions
        .remove(&result)
        .ok_or(CompileError::Heap(Error::invariant(
            "the script has no code",
        )))
}

/// Makes the code of the compiled functions, innermost first,
/// and their code objects, except for `body_of`: the code of that
/// function is returned, without an object (the stub has one).
fn finish_all(
    heap: &mut Heap,
    compiled: Compiled,
    source: &Rc<crate::bytecode::Source>,
    body_of: Option<FunctionId>,
) -> CResult<(Done, Option<Rc<FunctionCode>>)> {
    let Compiled {
        mut functions,
        defaults,
        mut inferred_names,
        mut debug_names,
    } = compiled;
    functions.sort_by_key(|&(_, depth, _)| std::cmp::Reverse(depth));
    let saved = heap.no_gc_depth();
    heap.enter_no_gc();
    let mut done = Done {
        functions: KeyedMap::default(),
        defaults: KeyedMap::default(),
    };
    done.functions.reserve(functions.len());
    let result = (|| {
        let mut body = None;
        // The default constructors have no nested functions.
        for (class, builder) in defaults {
            let code = Rc::new(finish_code(heap, builder, (None, None), &done, source)?);
            let handle = heap.alloc_generic(CodeObject::new(Rc::clone(&code)))?;
            done.defaults.insert(class, (handle, code));
        }
        for (id, _, builder) in functions {
            let names = (inferred_names.remove(&id), debug_names.remove(&id));
            let code = Rc::new(finish_code(heap, builder, names, &done, source)?);
            if body_of == Some(id) {
                body = Some(code);
                continue;
            }
            let handle = heap.alloc_generic(CodeObject::new(Rc::clone(&code)))?;
            done.functions.insert(id, (handle, code));
        }
        Ok(body)
    })();
    heap.restore_no_gc_depth(saved);
    result.map(|body| (done, body))
}

/// The constant of a regular expression literal: the pattern as an atom;
/// the program is compiled at the first evaluation.
fn regexp_constant(
    heap: &mut Heap,
    pattern: &String16,
    flags: swb_js_regexp::Flags,
) -> CResult<Constant> {
    Ok(Constant::RegExp(Box::new(crate::bytecode::RegExpLiteral {
        source: heap.intern(pattern.as_str16())?,
        flags,
        program: std::cell::RefCell::new(None),
    })))
}

/// The constant of a `BigInt` literal: the value on the heap, which the
/// code object keeps alive (it traces its constants). The size was checked
/// before the compile (`bigint::first_oversized`).
fn bigint_constant(heap: &mut Heap, text: &String16, negative: bool) -> CResult<Constant> {
    use swb_js_text::bigint::BigIntError;
    let value = bigint::literal_value(text).and_then(|value| {
        if negative {
            swb_js_text::bigint::neg(&value)
        } else {
            Ok(value)
        }
    });
    let value = value.map_err(|error| match error {
        BigIntError::OutOfMemory => {
            CompileError::Heap(crate::error::Termination::OutOfMemory.into())
        }
        _ => CompileError::Heap(Error::invariant(
            "a BigInt literal that the size check passed",
        )),
    })?;
    Ok(Constant::Value(Value::BigInt(heap.alloc_bigint(value)?)))
}

/// The keys of a builder's sites (each key text becomes a key once).
fn site_keys(heap: &mut Heap, builder: &Builder) -> CResult<Box<[PropertyKey]>> {
    let mut keys = Vec::with_capacity(builder.site_keys.len());
    for text in &builder.site_keys {
        keys.push(heap.key_from_str16(text.as_str16())?);
    }
    Ok(builder
        .sites
        .iter()
        .map(|&key| keys.get(key as usize).copied())
        .collect::<Option<Box<[PropertyKey]>>>()
        .ok_or(Error::invariant("a site without a key"))?)
}

/// The strings of a tagged template.
fn template_constant(heap: &mut Heap, parts: &[(Option<String16>, String16)]) -> CResult<Constant> {
    let mut atoms = Vec::with_capacity(parts.len());
    for (cooked, raw) in parts {
        let cooked = match cooked {
            Some(text) => Some(heap.intern(text.as_str16())?),
            None => None,
        };
        let raw = heap.intern(raw.as_str16())?;
        atoms.push(TemplatePart { cooked, raw });
    }
    Ok(Constant::Template(atoms.into()))
}

/// Turns a builder into code: atoms for the texts, code objects for the
/// nested functions, keys for the sites; then verifies it.
fn finish_code(
    heap: &mut Heap,
    builder: Builder,
    (inferred_name, debug_name): (Option<String16>, Option<String16>),
    done: &Done,
    source: &Rc<crate::bytecode::Source>,
) -> CResult<FunctionCode> {
    let mut constants = Vec::with_capacity(builder.constants.len());
    for constant in &builder.constants {
        constants.push(match constant {
            ConstSpec::String(text) => {
                Constant::Value(Value::String(heap.intern(text.as_str16())?))
            }
            ConstSpec::Number(x) => Constant::Value(Value::number(*x)),
            ConstSpec::Undefined => Constant::Value(Value::Undefined),
            ConstSpec::Null => Constant::Value(Value::Null),
            ConstSpec::Boolean(value) => Constant::Value(Value::Bool(*value)),
            ConstSpec::BigInt(text, negative) => bigint_constant(heap, text, *negative)?,
            ConstSpec::Function(child) => {
                let (handle, code) = done
                    .functions
                    .get(child)
                    .cloned()
                    .ok_or(Error::invariant("a nested function without code"))?;
                Constant::Function(handle, code)
            }
            ConstSpec::DefaultConstructor(class) => {
                let (handle, code) = done
                    .defaults
                    .get(class)
                    .cloned()
                    .ok_or(Error::invariant("a default constructor without code"))?;
                Constant::Function(handle, code)
            }
            ConstSpec::Template(parts) => template_constant(heap, parts)?,
            ConstSpec::PrivateNames { class_name, names } => {
                let mut specs = Vec::with_capacity(names.len());
                for (name, kind, is_static) in names {
                    specs.push(PrivateNameSpec {
                        description: heap.intern(name.as_str16())?,
                        kind: *kind,
                        is_static: *is_static,
                    });
                }
                Constant::PrivateNames(Box::new(PrivateNames {
                    class_name: heap.intern(class_name.as_str16())?,
                    names: specs.into(),
                }))
            }
            ConstSpec::RegExp(pattern, flags) => regexp_constant(heap, pattern, *flags)?,
        });
    }
    let sites = site_keys(heap, &builder)?;
    let name_text = builder.name.or(inferred_name).unwrap_or_default();
    let name = heap.intern(name_text.as_str16())?;
    let debug_name = heap.intern(debug_name.unwrap_or_default().as_str16())?;
    let code = FunctionCode {
        insns: builder.insns.into(),
        constants: constants.into(),
        sites,
        caches: std::cell::OnceCell::new(),
        instances: crate::bytecode::InstanceSize::default(),
        captures: builder.captures.into(),
        globals: builder.globals.into(),
        register_count: builder.register_count,
        param_count: builder.param_count,
        length: builder.length,
        kind: builder.kind,
        this_mode: builder.this_mode,
        strict: builder.strict,
        strict_ranges: builder.strict_ranges.into(),
        entry: EntryNeeds::new(
            builder.kind,
            builder.lazy.is_some(),
            builder.keeps_extra_args,
        ),
        name,
        debug_name,
        lines: builder.lines.into(),
        handlers: builder.handlers.into(),
        call_names: builder.call_names.into(),
        source: Rc::clone(source),
        span: builder.span,
        eval: match builder.eval {
            Some(spec) => Some(Box::new(eval::materialize_eval(heap, spec)?)),
            None => None,
        },
        lazy: builder
            .lazy
            .as_ref()
            .map(|spec| lazy::lazy_code(heap, spec))
            .transpose()?,
    };
    // A stub has no code to verify; its body is verified when it exists.
    if let Some(failure) = code.lazy.is_none().then(|| verify(&code).err()).flatten() {
        log::warn!(
            "JavaScript compiler bug: the verifier rejected instruction {} ({}): {:?}",
            failure.pc,
            failure.message,
            code.insns.get(failure.pc)
        );
        return Err(Error::invariant("the bytecode verifier rejected the code").into());
    }
    Ok(code)
}
