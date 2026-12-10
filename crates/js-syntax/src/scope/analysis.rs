//! The scope analysis (ADR 0026 section 3): runs after the parse over the
//! whole function nest of a script.
//!
//! 1. Annex B.3.2: the var bindings of block-level functions in sloppy
//!    mode code ([`super::block_functions`]); the dynamic environments of
//!    `with` bodies and sloppy direct eval, and the implicit bindings that
//!    eval code may use ([`super::dynamic`]).
//! 2. Resolves each identifier occurrence by walking its scope chain
//!    (`ResolveBinding`, §9.4.2). `this`, `new.target`, `arguments`, the
//!    home object (`super`) and the active function (`%function`)
//!    resolve to implicit bindings of the nearest non-arrow function
//!    (§10.2.11), which are created on first use. Private names (`#x`)
//!    resolve like other names to their bindings in the class body
//!    scopes; the occurrence then uses the private environment binding
//!    of that scope, and the private name is recorded beside it
//!    ([`super::ScopeTree::private_name`]). The walk counts the dynamic
//!    environments that it passes before the binding
//!    ([`super::DynamicLookup`]).
//! 3. Marks bindings that an inner function uses as captured, and adds
//!    the binding to the captures of every function between the use and
//!    the declaration (flat closures). Module code receives its imports
//!    as captures.
//! 4. Assigns storage: script-level declarations are global and accessed
//!    by name; other bindings get a register of their function's frame,
//!    and captured ones hold a cell there. Registers of sibling blocks are
//!    reused. The var-scoped declarations of sloppy eval code belong to
//!    the caller or the global object.
//! 5. Fills in the resolution of each occurrence and the temporal dead
//!    zone checks.
//!
//! The analysis works on the tables that the parser recorded; it does
//! not walk the tree, so it uses no recursion.
//!
//! Costs: the resolution of a name is cached per (scope, name), so a
//! repeated name in a scope costs one lookup. A name that is new in its
//! scope walks the scope chain, at most the number of enclosing scopes;
//! so the worst case is (distinct (scope, name) pairs) x (depth). The
//! capture lists are bounded by [`Limits`].

use crate::ast::{Ast, BindingId, FunctionId, FunctionKind, List, PatternKind, RefId, ScopeId};
use crate::error::ParseError;
use crate::interner::{NameId, names};
use crate::messages;

use super::dynamic::{self, is_dynamic_name};
use super::{
    BindingKind, Capture, CaptureSource, CodeKind, FunctionScope, IdMap, Resolution, ScopeKind,
    ScopeTree, Storage, block_functions, key,
};

/// The resource limits of the analysis. Tests use small values.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// The most capture entries in all functions of a script. A flat
    /// closure copies a captured variable into every function between the
    /// declaration and the use, so deep nesting multiplies the entries;
    /// about 60 bytes each, 2^20 entries are about 60 MB. Real scripts
    /// have far fewer. Past it: `RangeError`.
    pub(crate) total_captures: usize,
    /// The most captures of one function: the operand width. Past it:
    /// `RangeError`.
    pub(crate) function_captures: usize,
    /// The most registers for the declared bindings (and parameters) of
    /// one function. ADR 0026 allows 65,535 registers in all; the
    /// compiler needs the rest for temporaries, so the analysis keeps a
    /// reserve of [`TEMPORARIES_RESERVE`]. The compiler checks the total
    /// register count again and fails with the same message.
    pub(crate) declared_registers: u32,
}

/// Registers that the analysis leaves to the compiler's temporaries.
pub(crate) const TEMPORARIES_RESERVE: u32 = 1024;

impl Limits {
    /// The limits of a script.
    pub(crate) const DEFAULT: Limits = Limits {
        total_captures: 1 << 20,
        function_captures: 65_535,
        declared_registers: 65_535 - TEMPORARIES_RESERVE,
    };
}

/// The outer bindings of a function parsed alone at its first call (ADR
/// 0054): synthetic bindings of a synthetic function around it, which
/// stand for the cells that its closures capture.
pub(crate) struct Seed<'a> {
    /// The function.
    pub(crate) function: FunctionId,
    /// The synthetic function around it, which declares the bindings.
    pub(crate) owner: FunctionId,
    /// The bindings in the order of the function's capture list, each with
    /// whether a load from the function checks its dead zone.
    pub(crate) bindings: &'a [(BindingId, bool)],
    /// The synthetic private names with their index in their environment.
    pub(crate) private: &'a [(BindingId, u32)],
}

/// Runs the analysis on the tables of a parsed script.
pub(crate) fn analyze(ast: &Ast, tree: &mut ScopeTree, limits: &Limits) -> Result<(), ParseError> {
    analyze_seeded(ast, tree, limits, None)
}

/// [`analyze`] of a function parsed alone (`seed`): the function's capture
/// list starts with the seed's bindings in their order, so that capture
/// `i` is the cell that closures made before the parse hold at `i`; the
/// references to them get the seed's dead zone checks, and the private
/// names their indices.
pub(crate) fn analyze_seeded(
    ast: &Ast,
    tree: &mut ScopeTree,
    limits: &Limits,
    seed: Option<&Seed<'_>>,
) -> Result<(), ParseError> {
    mark_var_arguments(ast, tree);
    block_functions::hoist_block_functions(ast, tree);
    dynamic::add_eval_references(ast, tree);
    dynamic::create_dynamic_envs(ast, tree);
    add_private_environments(tree);
    dynamic::add_eval_outer_references(ast, tree, limits.total_captures)?;
    let top_strict = ast
        .function_ids()
        .next()
        .is_some_and(|f| ast.function(f).strict);
    let eval_vars = eval_var_storage(tree.code, top_strict);
    let mut resolver = Resolver {
        captures: IdMap::default(),
        total: 0,
        counts: Vec::new(),
        limits: *limits,
        eval_vars,
    };
    if let Some(seed) = seed {
        for &(binding, _) in seed.bindings {
            if let Some(b) = tree.binding_mut(binding) {
                b.captured = true;
            }
            let chain = Chain {
                user: seed.function,
                owner: Some(seed.owner),
                binding,
            };
            let total = &mut resolver.total;
            add_capture_chain(ast, tree, &mut resolver.captures, chain, total, limits)?;
        }
    }
    let all = tree.references.len();
    resolver.resolve_references(ast, tree, 0..all)?;
    let counts = std::mem::take(&mut resolver.counts);
    let first_new = dynamic::record_lookups(tree, &counts);
    let all = tree.references.len();
    resolver.resolve_references(ast, tree, first_new..all)?;
    tree.private_refs.sort_unstable_by_key(|&(r, _)| r);
    dynamic::finish_outer_links(tree);
    // A direct `eval` in the module function can name any import: the
    // function receives the cell of each one (its scope description lists
    // them).
    if let Some(top) = ast.function_ids().next()
        && tree.function(top).has_direct_eval
    {
        for binding in tree.import_bindings.clone() {
            let scope = tree.binding(binding).scope;
            resolver.capture(ast, tree, scope, binding)?;
        }
    }
    let captures = resolver.captures;
    mark_direct_eval(ast, tree);
    mark_mapped_arguments(ast, tree);
    group_by_scope(tree);
    assign_storage(ast, tree, limits, eval_vars)?;
    finish_references(ast, tree, &captures);
    finish_captures(ast, tree, &captures);
    mark_needs_tdz(tree);
    if let Some(seed) = seed {
        apply_seed(tree, seed);
    }
    Ok(())
}

/// The dead zone checks of the references to a seed's bindings, and the
/// indices of its private names (see [`analyze_seeded`]).
fn apply_seed(tree: &mut ScopeTree, seed: &Seed<'_>) {
    let checks: std::collections::HashMap<BindingId, bool> =
        seed.bindings.iter().copied().collect();
    for reference in &mut tree.references {
        if reference.dead {
            continue;
        }
        if let Some(&check) = reference.binding.and_then(|b| checks.get(&b)) {
            reference.tdz_check = check && !reference.declaration;
        }
    }
    for &(binding, index) in seed.private {
        if let Some(b) = tree.binding_mut(binding) {
            b.storage = Storage::Private(index);
        }
    }
}

/// Whether a load of `binding` in the function `user`, which is not the
/// function that declares it, checks the temporal dead zone (memo 2.4,
/// ADR 0026 section 3, "Temporal dead zone"): the same answer for every
/// such load in `user` and in the functions inside it.
pub(crate) fn closure_needs_tdz(
    ast: &Ast,
    tree: &ScopeTree,
    user: FunctionId,
    binding: BindingId,
) -> bool {
    let b = tree.binding(binding);
    let owner = tree.scope(b.scope).function;
    has_tdz(b) && !initialized_for_closure(ast, tree, b, user, owner)
}

/// Whether a binding is initialized when any load in `user` (a function
/// inside its declaring function `owner`) runs.
fn initialized_for_closure(
    ast: &Ast,
    tree: &ScopeTree,
    binding: &super::Binding,
    user: FunctionId,
    owner: FunctionId,
) -> bool {
    after_init(tree, binding)
        && matches!(binding.storage, Storage::Register(_) | Storage::Cell(_))
        && created_after(ast, user, owner, binding.init_end)
}

/// Whether a binding can be known to be initialized after its declarator:
/// not one of a `switch` scope (the clauses share one scope, and a clause
/// can run without the clauses before it), not an import (its cell belongs
/// to another module, which may not have initialized it yet).
fn after_init(tree: &ScopeTree, binding: &super::Binding) -> bool {
    tree.scope(binding.scope).kind != ScopeKind::Switch && binding.kind != BindingKind::Import
}

/// The map key of a capture: (function, binding).
fn capture_key(function: FunctionId, binding: BindingId) -> u64 {
    ((function.index() as u64) << 32) | binding.index() as u64
}

/// A `var arguments` in a non-arrow function is the binding of the
/// arguments object (§10.2.11 steps 15 to 22: the object is needed unless
/// a parameter, a function declaration or a lexical declaration has the
/// name). In a function with parameter expressions, a `var arguments` of
/// the body is a binding of its own that starts with the object, which
/// the function then creates.
fn mark_var_arguments(ast: &Ast, tree: &mut ScopeTree) {
    for id in ast.function_ids() {
        let function = ast.function(id);
        if !function.kind.has_own_this()
            || matches!(function.kind, FunctionKind::Script | FunctionKind::Module)
        {
            continue;
        }
        if function.body_scope != function.scope {
            let in_body = tree.declared_in(function.body_scope, names::ARGUMENTS);
            if in_body.is_some_and(|b| tree.binding(b).kind == BindingKind::Var)
                && tree.declared_in(function.scope, names::ARGUMENTS).is_none()
            {
                implicit_binding(tree, id, function.scope, BindingKind::Arguments);
            }
            continue;
        }
        let Some(binding) = tree.declared_in(function.scope, names::ARGUMENTS) else {
            continue;
        };
        if tree.binding(binding).kind == BindingKind::Var {
            if let Some(b) = tree.binding_mut(binding) {
                b.kind = BindingKind::Arguments;
            }
            if let Some(f) = tree.function_mut(id) {
                f.arguments_binding = Some(binding);
            }
        }
    }
}

/// Gives each class body scope with private names its private
/// environment binding (see the module documentation of [`super`]).
fn add_private_environments(tree: &mut ScopeTree) {
    for index in 0..tree.bindings.len() {
        let binding = tree.binding(BindingId::from_index(index));
        if binding.kind != BindingKind::PrivateName {
            continue;
        }
        let scope = binding.scope;
        if tree.private_environment(scope).is_none() {
            let start = tree.scope(scope).start;
            tree.new_binding(
                scope,
                names::PRIVATE_ENV,
                BindingKind::PrivateEnvironment,
                start,
            );
        }
    }
}

/// The state of steps 2 and 3.
struct Resolver {
    /// The capture index of each (function, binding).
    captures: IdMap<u32>,
    /// The capture entries of the script so far.
    total: usize,
    /// The references with a dynamic lookup, with their counts.
    counts: Vec<(RefId, u32)>,
    limits: Limits,
    /// The storage of the var-scoped declarations of sloppy eval code.
    eval_vars: Option<Storage>,
}

impl Resolver {
    /// Steps 2 and 3 for the references in `range`: the binding of each
    /// occurrence, its dynamic count, and the captures.
    fn resolve_references(
        &mut self,
        ast: &Ast,
        tree: &mut ScopeTree,
        range: std::ops::Range<usize>,
    ) -> Result<(), ParseError> {
        let mut cache: IdMap<(Option<BindingId>, u32)> = IdMap::default();
        for index in range {
            let Some(&reference) = tree.references.get(index) else {
                break;
            };
            if reference.dead {
                continue;
            }
            let start = tree.resolve_start(RefId::from_index(index));
            let cache_key = key(start, reference.name);
            let (resolved, count) = if let Some(&cached) = cache.get(&cache_key) {
                cached
            } else {
                let found = resolve(ast, tree, start, reference.name);
                cache.insert(cache_key, found);
                found
            };
            if count > 0 {
                self.counts.push((RefId::from_index(index), count));
            }
            let Some(mut binding) = resolved else {
                continue;
            };
            // A private name resolves to the private environment of its
            // class; the name is an index into it.
            if tree.binding(binding).kind == BindingKind::PrivateName {
                let scope = tree.binding(binding).scope;
                let Some(env) = tree.private_environment(scope) else {
                    continue;
                };
                tree.private_refs.push((RefId::from_index(index), binding));
                binding = env;
            }
            if let Some(r) = tree.references.get_mut(index) {
                r.binding = Some(binding);
            }
            self.capture(ast, tree, reference.scope, binding)?;
        }
        Ok(())
    }

    /// Adds the captures for a use of `binding` in `scope`: a binding of
    /// another function, or an import (which the module function itself
    /// receives as a capture).
    fn capture(
        &mut self,
        ast: &Ast,
        tree: &mut ScopeTree,
        scope: ScopeId,
        binding: BindingId,
    ) -> Result<(), ParseError> {
        if is_global(tree, binding) || self.outside_frame(tree, binding) {
            return Ok(());
        }
        let entry = *tree.binding(binding);
        let user = tree.scope(scope).function;
        let owner = tree.scope(entry.scope).function;
        let owner = match entry.kind {
            BindingKind::Import => None,
            _ if user == owner => return Ok(()),
            _ => Some(owner),
        };
        if let Some(b) = tree.binding_mut(binding) {
            b.captured = true;
        }
        let chain = Chain {
            user,
            owner,
            binding,
        };
        let total = &mut self.total;
        add_capture_chain(ast, tree, &mut self.captures, chain, total, &self.limits)
    }

    /// Whether a binding lives outside the frames of this code: a
    /// var-scoped declaration of sloppy eval code.
    fn outside_frame(&self, tree: &ScopeTree, binding: BindingId) -> bool {
        let binding = tree.binding(binding);
        self.eval_vars.is_some()
            && tree.scope(binding.scope).kind == ScopeKind::Eval
            && is_var_scoped(binding.kind)
    }
}

/// The binding that `name` resolves to from `scope` (`None` for a global
/// or unresolvable name), and the number of dynamic environments that the
/// walk passed before it.
fn resolve(
    ast: &Ast,
    tree: &mut ScopeTree,
    scope: ScopeId,
    name: NameId,
) -> (Option<BindingId>, u32) {
    let dynamic = is_dynamic_name(name);
    let mut count = 0;
    let mut current = scope;
    loop {
        let entry = tree.scope(current);
        if entry.binding_count > 0
            && let Some(binding) = tree.declared_in(current, name)
        {
            // Private names are not identifiers: no object environment
            // has them (§9.1.1.2).
            let private = tree.binding(binding).kind == BindingKind::PrivateName;
            return (Some(binding), if private { 0 } else { count });
        }
        if matches!(
            entry.kind,
            ScopeKind::Function | ScopeKind::Script | ScopeKind::Module | ScopeKind::Eval
        ) {
            let function = entry.function;
            let kind = ast.function(function).kind;
            if kind.has_own_this()
                && let Some(implicit) = implicit_kind(kind, name)
            {
                let binding = implicit_binding(tree, function, current, implicit);
                return (Some(binding), count);
            }
        }
        if dynamic && entry.dynamic_env.is_some() {
            count += 1;
        }
        match entry.parent {
            Some(parent) => current = parent,
            None => return (None, count),
        }
    }
}

/// The implicit binding that `name` names in a non-arrow function of
/// `kind`, if any. The parser allows `super` and `new.target` only where
/// the function has them.
fn implicit_kind(kind: FunctionKind, name: NameId) -> Option<BindingKind> {
    let script = matches!(kind, FunctionKind::Script | FunctionKind::Module);
    Some(match name {
        names::THIS => BindingKind::This,
        names::NEW_TARGET if !script => BindingKind::NewTarget,
        names::ARGUMENTS if !script => BindingKind::Arguments,
        names::SUPER if !script => BindingKind::HomeObject,
        names::ACTIVE_FUNCTION if !script => BindingKind::ActiveFunction,
        _ => return None,
    })
}

/// The slot of an implicit binding of `kind` in a function's record.
fn implicit_slot(f: &mut FunctionScope, kind: BindingKind) -> &mut Option<BindingId> {
    match kind {
        BindingKind::This => &mut f.this_binding,
        BindingKind::NewTarget => &mut f.new_target_binding,
        BindingKind::HomeObject => &mut f.home_object_binding,
        BindingKind::ActiveFunction => &mut f.active_function_binding,
        _ => &mut f.arguments_binding,
    }
}

/// An implicit binding of a function (`this`, `new.target`, `arguments`,
/// the home object, the active function), created on first use.
fn implicit_binding(
    tree: &mut ScopeTree,
    function: FunctionId,
    scope: ScopeId,
    kind: BindingKind,
) -> BindingId {
    let existing = tree
        .function_mut(function)
        .and_then(|f| *implicit_slot(f, kind));
    if let Some(binding) = existing {
        return binding;
    }
    let name = match kind {
        BindingKind::This => names::THIS,
        BindingKind::NewTarget => names::NEW_TARGET,
        BindingKind::HomeObject => names::SUPER,
        BindingKind::ActiveFunction => names::ACTIVE_FUNCTION,
        _ => names::ARGUMENTS,
    };
    let offset = tree.scope(scope).start;
    let binding = tree.new_binding(scope, name, kind, offset);
    if let Some(f) = tree.function_mut(function) {
        *implicit_slot(f, kind) = Some(binding);
    }
    binding
}

/// Whether a binding is a global binding: a declaration at the top level
/// of the script (not the implicit `this`).
fn is_global(tree: &ScopeTree, binding: BindingId) -> bool {
    let binding = tree.binding(binding);
    binding.kind != BindingKind::This && tree.scope(binding.scope).kind == ScopeKind::Script
}

/// The storage of the var-scoped declarations of eval code (§19.2.1.3):
/// the caller's variable environment in sloppy direct eval code, the
/// global object in sloppy indirect eval code, the eval code's own frame
/// in strict eval code (`None`).
fn eval_var_storage(code: CodeKind, strict: bool) -> Option<Storage> {
    match code {
        _ if strict => None,
        CodeKind::DirectEval => Some(Storage::Caller),
        CodeKind::IndirectEval => Some(Storage::Global),
        CodeKind::Script | CodeKind::Module => None,
    }
}

/// Whether a binding kind is var-scoped (for the top scope of eval code).
fn is_var_scoped(kind: BindingKind) -> bool {
    matches!(
        kind,
        BindingKind::Var | BindingKind::Function | BindingKind::BlockFunctionVar
    )
}

/// Whether a binding has a temporal dead zone: `let`, `const`, and the
/// parameters of a function with parameter expressions.
fn has_tdz(binding: &super::Binding) -> bool {
    binding.kind.is_lexical()
        || (binding.kind == BindingKind::Parameter && binding.init_end > binding.offset)
}

/// A captured binding: used in `user`, declared in `owner` (`None` for an
/// import, which the module function captures too).
#[derive(Clone, Copy)]
struct Chain {
    user: FunctionId,
    owner: Option<FunctionId>,
    binding: BindingId,
}

/// Adds the binding to the captures of `user` and of every function
/// between `user` and `owner`. `total` counts the entries of the script.
fn add_capture_chain(
    ast: &Ast,
    tree: &mut ScopeTree,
    captures: &mut IdMap<u32>,
    chain: Chain,
    total: &mut usize,
    limits: &Limits,
) -> Result<(), ParseError> {
    let mut function = chain.user;
    while Some(function) != chain.owner {
        let key = capture_key(function, chain.binding);
        if captures.contains_key(&key) {
            // The functions above have it too.
            return Ok(());
        }
        let offset = ast.function(function).span.start;
        let Some(f) = tree.function_mut(function) else {
            return Ok(());
        };
        *total += 1;
        if *total > limits.total_captures || f.captures.len() >= limits.function_captures {
            return Err(ParseError::range(offset, messages::TOO_MANY_CAPTURES));
        }
        captures.insert(key, f.captures.len() as u32);
        f.captures.push(Capture {
            binding: chain.binding,
            source: CaptureSource::ParentCapture(0),
        });
        match ast.function(function).parent {
            Some(parent) => function = parent,
            None => return Ok(()),
        }
    }
    Ok(())
}

/// A sloppy-mode non-arrow function with simple parameters and an
/// `arguments` binding has a mapped arguments object (§10.4.4): it
/// aliases the parameters, so every parameter is a cell that the object
/// can hold. Strict functions and functions with non-simple parameters
/// get an unmapped object and keep registers.
fn mark_mapped_arguments(ast: &Ast, tree: &mut ScopeTree) {
    for id in ast.function_ids() {
        let function = ast.function(id);
        let simple = ast
            .patterns(function.params)
            .iter()
            .all(|&p| matches!(ast.pattern(p).kind, PatternKind::Identifier(_)));
        let mapped = function.kind.has_own_this()
            && !function.strict
            && simple
            && tree.function(id).arguments_binding.is_some();
        if let Some(f) = tree.function_mut(id) {
            f.mapped_arguments = mapped;
        }
    }
}

/// A function with a direct `eval` and all functions around it keep a
/// scope description; their bindings become cells.
fn mark_direct_eval(ast: &Ast, tree: &mut ScopeTree) {
    for id in ast.function_ids() {
        if !tree.function(id).has_direct_eval {
            continue;
        }
        let mut function = Some(id);
        while let Some(current) = function {
            let Some(f) = tree.function_mut(current) else {
                break;
            };
            if f.needs_scope_description {
                break;
            }
            f.needs_scope_description = true;
            function = ast.function(current).parent;
        }
    }
}

/// Fills [`super::Scope::bindings`] and [`super::Scope::functions`]: the
/// bindings and the function declarations of each scope, in order.
fn group_by_scope(tree: &mut ScopeTree) {
    let scope_count = tree.scopes.len();
    let mut counts = vec![0usize; scope_count + 1];
    for binding in &tree.bindings {
        if let Some(c) = counts.get_mut(binding.scope.index() + 1) {
            *c += 1;
        }
    }
    let starts = prefix_sums(&mut counts);
    let mut order = vec![BindingId::from_index(0); tree.bindings.len()];
    let mut fill = starts.clone();
    for (index, binding) in tree.bindings.iter().enumerate() {
        if let Some(slot) = fill.get_mut(binding.scope.index())
            && let Some(entry) = order.get_mut(*slot)
        {
            *entry = BindingId::from_index(index);
            *slot += 1;
        }
    }
    for (index, scope) in tree.scopes.iter_mut().enumerate() {
        let start = starts.get(index).copied().unwrap_or(0);
        let end = starts.get(index + 1).copied().unwrap_or(start);
        scope.bindings = List::new(start, end - start);
    }
    tree.scope_bindings = order;

    // Function declarations: a stable sort by scope keeps source order.
    let mut decls = std::mem::take(&mut tree.function_decls);
    decls.sort_by_key(|&(scope, _)| scope.index());
    let mut start = 0;
    while let Some(&(scope, _)) = decls.get(start) {
        let end = decls
            .iter()
            .skip(start)
            .position(|&(s, _)| s != scope)
            .map_or(decls.len(), |n| start + n);
        if let Some(entry) = tree.scopes.get_mut(scope.index()) {
            entry.functions = List::new(start, end - start);
        }
        start = end;
    }
    tree.scope_functions = decls.iter().map(|&(_, f)| f).collect();
    tree.function_decls = decls;
}

/// Turns counts at `1..` into start offsets; returns the starts per index.
fn prefix_sums(counts: &mut [usize]) -> Vec<usize> {
    let mut total = 0;
    for count in counts.iter_mut() {
        total += *count;
        *count = total;
    }
    counts.to_vec()
}

/// Step 3: registers and cells, by a depth-first walk over the scope
/// tree with an explicit stack. Registers of a block are free again after
/// the block, so sibling blocks share them.
fn assign_storage(
    ast: &Ast,
    tree: &mut ScopeTree,
    limits: &Limits,
    eval_vars: Option<Storage>,
) -> Result<(), ParseError> {
    let children = scope_children(tree);
    let function_count = tree.functions.len();
    let mut next: Vec<u32> = vec![0; function_count];
    for (index, f) in tree.functions.iter_mut().enumerate() {
        let count = f.argument_registers;
        if count > limits.declared_registers {
            return Err(ParseError::syntax(0, messages::TOO_MANY_VARIABLES));
        }
        if let Some(n) = next.get_mut(index) {
            *n = count;
        }
        f.register_count = count;
        for (position, &binding) in f.params.iter().enumerate() {
            if let Some(b) = tree.bindings.get_mut(binding.index()) {
                b.storage = Storage::Register(position as u16);
            }
        }
    }
    share_argument_registers(ast, tree);
    let Some(root) = (!tree.scopes.is_empty()).then(|| ScopeId::from_index(0)) else {
        return Ok(());
    };
    // (scope, next child, the function's next register before the scope)
    let mut stack: Vec<(ScopeId, usize, u32)> = Vec::new();
    let saved = enter_scope(tree, root, &mut next, limits, eval_vars)?;
    stack.push((root, 0, saved));
    while let Some(top) = stack.last_mut() {
        let (scope, cursor, saved) = *top;
        let child = children
            .get(scope.index())
            .and_then(|list| list.get(cursor))
            .copied();
        if let Some(child) = child {
            top.1 += 1;
            let saved = enter_scope(tree, child, &mut next, limits, eval_vars)?;
            stack.push((child, 0, saved));
        } else {
            let function = tree.scope(scope).function;
            if let Some(n) = next.get_mut(function.index()) {
                *n = saved;
            }
            stack.pop();
        }
    }
    Ok(())
}

/// In a non-simple parameter list, a parameter that is a whole element
/// (`a`, `a = 1`, `...a`) and lives in a register takes the register of
/// its argument, so the list needs one register per element (not one for
/// the argument and one for the binding). The binding has no
/// uninitialized marker then: every reference with a TDZ check runs
/// before the element (an earlier element or its own default; closures
/// capture, so their bindings are cells), and the compiler makes such a
/// load or store throw without a test.
fn share_argument_registers(ast: &Ast, tree: &mut ScopeTree) {
    for id in ast.function_ids() {
        let f = tree.function(id);
        if !f.params.is_empty() || f.needs_scope_description {
            continue;
        }
        let function = ast.function(id);
        for (position, &element) in ast.patterns(function.params).iter().enumerate() {
            let target = match ast.pattern(element).kind {
                PatternKind::Default { target, .. } | PatternKind::Rest(target) => target,
                _ => element,
            };
            let PatternKind::Identifier(ident) = ast.pattern(target).kind else {
                continue;
            };
            let Some(binding) = tree.reference(ident.reference).binding else {
                continue;
            };
            let b = tree.binding(binding);
            if b.kind != BindingKind::Parameter || b.captured || b.scope != function.scope {
                continue;
            }
            if let (Ok(register), Some(b)) = (u16::try_from(position), tree.binding_mut(binding)) {
                b.storage = Storage::Register(register);
            }
        }
    }
}

/// The child scopes of each scope.
fn scope_children(tree: &ScopeTree) -> Vec<Vec<ScopeId>> {
    let mut children = vec![Vec::new(); tree.scopes.len()];
    for (index, scope) in tree.scopes.iter().enumerate() {
        if let Some(parent) = scope.parent
            && let Some(list) = children.get_mut(parent.index())
        {
            list.push(ScopeId::from_index(index));
        }
    }
    children
}

/// Assigns the storage of a scope's bindings. Returns the function's next
/// register before the scope, to restore when the scope ends.
fn enter_scope(
    tree: &mut ScopeTree,
    scope: ScopeId,
    next: &mut [u32],
    limits: &Limits,
    eval_vars: Option<Storage>,
) -> Result<u32, ParseError> {
    let entry = tree.scope(scope);
    let function = entry.function;
    let kind = entry.kind;
    let is_root = entry
        .parent
        .is_none_or(|parent| tree.scope(parent).function != function);
    let start = entry.start;
    let all_cells = tree.function(function).needs_scope_description;
    let params = tree.function(function).argument_registers;
    let mapped = tree.function(function).mapped_arguments;
    let slot = next
        .get_mut(function.index())
        .expect("one counter per function");
    let saved = *slot;
    if is_root {
        *slot = params;
    }
    let mut register = *slot;
    let mut has_cells = false;
    let mut per_iteration = false;
    let mut private_names = 0;
    let bindings: Vec<BindingId> = tree.bindings_of(scope).to_vec();
    for id in bindings {
        let binding = tree.binding(id);
        if binding.kind == BindingKind::PrivateName {
            if let Some(b) = tree.binding_mut(id) {
                b.storage = Storage::Private(private_names);
            }
            private_names += 1;
            continue;
        }
        let is_param = binding.kind == BindingKind::Parameter;
        let cell = binding.captured || all_cells || (mapped && is_param);
        let outside = match kind {
            ScopeKind::Script if binding.kind != BindingKind::This => Some(Storage::Global),
            ScopeKind::Eval if is_var_scoped(binding.kind) => eval_vars,
            ScopeKind::Module if binding.kind == BindingKind::Import => Some(Storage::Import),
            _ => None,
        };
        let storage = if let Some(storage) = outside {
            storage
        } else if binding.kind == BindingKind::Parameter && binding.storage != Storage::Unassigned {
            match binding.storage {
                Storage::Register(r) if cell => Storage::Cell(r),
                other => other,
            }
        } else {
            if register >= limits.declared_registers {
                return Err(ParseError::syntax(start, messages::TOO_MANY_VARIABLES));
            }
            let r = u16::try_from(register)
                .map_err(|_| ParseError::syntax(start, messages::TOO_MANY_VARIABLES))?;
            register += 1;
            if cell {
                Storage::Cell(r)
            } else {
                Storage::Register(r)
            }
        };
        if matches!(storage, Storage::Cell(_)) {
            has_cells = true;
            per_iteration |= (kind == ScopeKind::For && binding.kind == BindingKind::Let)
                || (kind == ScopeKind::ForInOf && binding.kind.is_lexical());
        }
        if let Some(b) = tree.binding_mut(id) {
            b.storage = storage;
        }
    }
    *slot = register;
    if let Some(f) = tree.function_mut(function) {
        f.register_count = f.register_count.max(register);
    }
    if let Some(s) = tree.scope_mut(scope) {
        s.has_cells = has_cells;
        s.per_iteration = per_iteration;
    }
    Ok(saved)
}

/// Step 4: the resolution and TDZ check of each occurrence.
fn finish_references(ast: &Ast, tree: &mut ScopeTree, captures: &IdMap<u32>) {
    for index in 0..tree.references.len() {
        let Some(&reference) = tree.references.get(index) else {
            break;
        };
        if reference.dead {
            continue;
        }
        let user = tree.scope(reference.scope).function;
        let (resolution, tdz_check) = match reference.binding {
            None if tree.code == CodeKind::DirectEval => (Resolution::Caller, false),
            None => (Resolution::Global, false),
            Some(id) => {
                let binding = tree.binding(id);
                let owner = tree.scope(binding.scope).function;
                let captured = || {
                    captures
                        .get(&capture_key(user, id))
                        .map_or(Resolution::Global, |&i| Resolution::Capture(i))
                };
                let resolution = match binding.storage {
                    Storage::Global | Storage::Unassigned => Resolution::Global,
                    // Occurrences of private names resolve to the private
                    // environment instead.
                    Storage::Private(_) => Resolution::Unresolved,
                    Storage::Caller => Resolution::Caller,
                    Storage::Import => captured(),
                    _ if user != owner => captured(),
                    Storage::Register(r) => Resolution::Register(r),
                    Storage::Cell(r) => Resolution::Cell(r),
                };
                // A load in the same function after the declarator has run
                // needs no check (memo 2.4); see `after_init` and
                // `initialized_for_closure`.
                let initialized = if user == owner {
                    after_init(tree, binding) && reference.offset >= binding.init_end
                } else {
                    initialized_for_closure(ast, tree, binding, user, owner)
                };
                let tdz = has_tdz(binding) && !reference.declaration && !initialized;
                (resolution, tdz)
            }
        };
        if let Some(r) = tree.references.get_mut(index) {
            r.resolution = resolution;
            r.tdz_check = tdz_check;
        }
    }
}

/// Whether the closure that contains `user` (the function between `user`
/// and `owner` that `owner` creates) is created after the offset `init_end`
/// of the declarator in `owner`: it is an expression, not a declaration
/// (declarations are created when the scope is entered), and it starts
/// after the declarator, so its creation runs after the initialization
/// and so does every call of `user`.
fn created_after(ast: &Ast, user: FunctionId, owner: FunctionId, init_end: u32) -> bool {
    let mut function = user;
    loop {
        let f = ast.function(function);
        match f.parent {
            Some(parent) if parent == owner => {
                return !f.is_declaration && f.span.start >= init_end;
            }
            Some(parent) => function = parent,
            None => return false,
        }
    }
}

/// Sets [`super::Binding::needs_tdz`]: lexical bindings with a checked
/// reference, bindings that closures can read, and bindings of functions
/// with a direct `eval`.
fn mark_needs_tdz(tree: &mut ScopeTree) {
    let checked: Vec<BindingId> = tree
        .references
        .iter()
        .filter(|r| r.tdz_check)
        .filter_map(|r| r.binding)
        .collect();
    for id in checked {
        if let Some(b) = tree.binding_mut(id) {
            b.needs_tdz = true;
        }
    }
    for index in 0..tree.bindings.len() {
        let id = BindingId::from_index(index);
        let binding = tree.binding(id);
        if !has_tdz(binding)
            || matches!(
                binding.storage,
                Storage::Global | Storage::Caller | Storage::Import
            )
        {
            continue;
        }
        let function = tree.scope(binding.scope).function;
        if (binding.captured || tree.function(function).needs_scope_description)
            && let Some(b) = tree.binding_mut(id)
        {
            b.needs_tdz = true;
        }
    }
}

/// Fills [`Capture::source`]: from the parent's register or the parent's
/// own captures; in the module function, an import's cell from the
/// linker.
fn finish_captures(ast: &Ast, tree: &mut ScopeTree, captures: &IdMap<u32>) {
    let imports: std::collections::HashMap<BindingId, u32> = tree
        .import_bindings
        .iter()
        .enumerate()
        .map(|(index, &binding)| (binding, index as u32))
        .collect();
    for function in ast.function_ids() {
        let parent = ast.function(function).parent;
        let list = tree.function(function).captures.clone();
        let sources: Vec<CaptureSource> = list
            .iter()
            .map(|capture| {
                let binding = tree.binding(capture.binding);
                let Some(parent) = parent else {
                    let index = imports.get(&capture.binding).copied().unwrap_or(0);
                    return CaptureSource::Import(index);
                };
                if tree.scope(binding.scope).function == parent
                    && binding.kind != BindingKind::Import
                {
                    let register = match binding.storage {
                        Storage::Cell(r) | Storage::Register(r) => r,
                        _ => 0,
                    };
                    CaptureSource::ParentRegister(register)
                } else {
                    let index = captures
                        .get(&capture_key(parent, capture.binding))
                        .copied()
                        .unwrap_or(0);
                    CaptureSource::ParentCapture(index)
                }
            })
            .collect();
        if let Some(f) = tree.function_mut(function) {
            for (capture, source) in f.captures.iter_mut().zip(sources) {
                capture.source = source;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::key;

    #[test]
    fn capture_keys_differ_by_function_and_binding() {
        let a = capture_key(FunctionId::from_index(1), BindingId::from_index(2));
        let b = capture_key(FunctionId::from_index(2), BindingId::from_index(1));
        assert_ne!(a, b);
        assert_ne!(
            key(ScopeId::from_index(1), names::THIS),
            key(ScopeId::from_index(0), names::THIS)
        );
    }
}
