//! Expressions: values into registers, effects, conditions.
//!
//! `expr(e, dst)` writes the value of `e` into `dst`, or returns a
//! register that holds it: a new temporary, or the register of a local
//! binding without a copy. Such a register is only used where no later
//! operand can assign the local (`expr_stable`). A local's register is a
//! direct destination only for expressions that write their destination
//! once, after reading all operands (`writes_target_last`).

use swb_js_syntax::{
    BinaryOp, BindingKind, ExprId, ExprKind, Ident, List, LogicalOp, PropertyKey as AstKey,
    PropertyKind, RefId, Resolution, UnaryOp, names,
};
use swb_js_text::String16;

use super::call::{CallArgs, CallKind};
use super::function::{EXPR_WEIGHT, FunctionCompiler};
use super::{CResult, ConstSpec};
use crate::bytecode::{
    CodeKind, ITER_ARRAY_SPREAD, Insn, NAME_PREFIX_GET, NAME_PREFIX_NONE, NAME_PREFIX_SET, Operand,
    OperandKind, Reg,
};
use crate::value::Value;
use crate::vm::number::number_to_string;

/// How many nodes `may_write_locals` looks at before it gives up.
const SCAN_LIMIT: usize = 32;

/// The deepest callee that error messages render.
pub(super) const RENDER_DEPTH: u32 = 8;

impl FunctionCompiler<'_> {
    /// The expression without parentheses.
    pub(super) fn unparen(&self, mut e: ExprId) -> ExprId {
        while let ExprKind::Paren(inner) = self.ast.expr(e).kind {
            e = inner;
        }
        e
    }

    /// Compiles `e`; the value is in `dst` (if given) or in the returned
    /// register.
    pub(super) fn expr(&mut self, e: ExprId, dst: Option<Reg>) -> CResult<Reg> {
        self.enter(EXPR_WEIGHT)?;
        let node = *self.ast.expr(e);
        // The instructions of this node map to its start; the parent's
        // position comes back when the node is done.
        let outer = std::mem::replace(&mut self.position, node.span.start);
        let result = self.expr_kind(e, node.kind, dst)?;
        self.position = outer;
        self.leave(EXPR_WEIGHT);
        Ok(result)
    }

    #[allow(clippy::too_many_lines)]
    fn expr_kind(&mut self, e: ExprId, kind: ExprKind, dst: Option<Reg>) -> CResult<Reg> {
        match kind {
            ExprKind::Identifier(ident) => self.load_ref(ident.reference, dst),
            ExprKind::This(reference) | ExprKind::NewTarget(reference) => {
                self.load_ref(reference, dst)
            }
            ExprKind::Null => {
                let t = self.target(dst)?;
                self.emit(Insn::Null { dst: t });
                Ok(t)
            }
            ExprKind::Boolean(value) => {
                let t = self.target(dst)?;
                self.emit(Insn::Bool { dst: t, value });
                Ok(t)
            }
            ExprKind::Number(value) => {
                let t = self.target(dst)?;
                self.load_number(value, t);
                Ok(t)
            }
            ExprKind::String(id) => {
                let t = self.target(dst)?;
                let index = self.string_const(self.ast.string(id).clone());
                self.emit(Insn::Const { dst: t, index });
                Ok(t)
            }
            ExprKind::BigInt(digits) => {
                let t = self.target(dst)?;
                self.load_bigint(digits, false, t);
                Ok(t)
            }
            ExprKind::Template(id) => self.template(id, dst),
            ExprKind::RegExp { pattern, flags } => {
                let t = self.target(dst)?;
                let text = self.ast.string(pattern).clone();
                let index = self.push_constant(ConstSpec::RegExp(text, flags));
                self.emit(Insn::NewRegExp { dst: t, index });
                Ok(t)
            }
            ExprKind::Array(elements) => self.array(elements, dst),
            ExprKind::Hole => Err(Self::internal("a hole outside an array literal")),
            ExprKind::Object(properties) => self.object(properties, dst),
            ExprKind::Function(function) => {
                let t = self.target(dst)?;
                let index = self.function_const(function);
                self.emit(Insn::Closure { dst: t, index });
                Ok(t)
            }
            ExprKind::Paren(inner) => self.expr(inner, dst),
            ExprKind::Unary { op, argument } => self.unary(op, argument, dst),
            ExprKind::Update { op, prefix, target } => self.update(op, prefix, target, dst, false),
            ExprKind::Binary { .. } => self.binary(e, dst),
            ExprKind::Logical { op, .. } => self.logical(e, op, dst),
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let t = self.target(dst)?;
                let exits = self.branch(test, false)?;
                self.expr(consequent, Some(t))?;
                let skip = self.emit(Insn::Jump { offset: 0 });
                for exit in exits {
                    self.patch_here(exit);
                }
                self.expr(alternate, Some(t))?;
                self.patch_here(skip);
                Ok(t)
            }
            ExprKind::Assign { op, target, value } => self.assign(op, target, value, dst),
            ExprKind::Sequence(list) => {
                let items = self.ast.exprs(list);
                let Some((&last, rest)) = items.split_last() else {
                    return Err(Self::internal("an empty sequence"));
                };
                for &item in rest {
                    self.effect(item)?;
                }
                self.expr(last, dst)
            }
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let t = self.target(dst)?;
                let mark = self.mark();
                let obj = self.expr(object, None)?;
                if optional {
                    self.chain_jump(obj)?;
                }
                let site = self.site(self.name_text(property));
                self.position = self.read_position(e);
                self.emit(Insn::GetNamed { dst: t, obj, site });
                self.release(mark);
                Ok(t)
            }
            ExprKind::Index {
                object,
                index,
                optional,
            } => {
                let t = self.target(dst)?;
                let mark = self.mark();
                if let Some(text) = self.site_key(index) {
                    let obj = self.expr(object, None)?;
                    if optional {
                        self.chain_jump(obj)?;
                    }
                    let site = self.site(text);
                    self.position = self.bracket_position(e);
                    self.emit(Insn::GetNamed { dst: t, obj, site });
                } else {
                    let obj = self.expr_stable(object, &[index])?;
                    if optional {
                        self.chain_jump(obj)?;
                    }
                    let key = self.operand(index)?;
                    self.position = self.bracket_position(e);
                    self.emit(Insn::GetIndex { dst: t, obj, key });
                }
                self.release(mark);
                Ok(t)
            }
            ExprKind::PrivateMember {
                object,
                name,
                optional,
            } => {
                let t = self.target(dst)?;
                let mark = self.mark();
                let obj = self.expr(object, None)?;
                if optional {
                    self.chain_jump(obj)?;
                }
                let key = self.private_key(name)?;
                self.position = self.private_read_position(e);
                self.emit_get(t, obj, key);
                self.release(mark);
                Ok(t)
            }
            ExprKind::PrivateIn { name, object } => {
                let t = self.target(dst)?;
                let mark = self.mark();
                let obj = self.expr(object, None)?;
                let KeyReg::Private { env, index } = self.private_key(name)? else {
                    return Err(Self::internal("a private key that is not private"));
                };
                // Chromium's position: the `in`.
                let name_end =
                    self.reference(name.reference).offset + self.name_text(name.name).len() as u32;
                self.position = self.token_position(name_end);
                self.emit(Insn::HasPrivate {
                    dst: t,
                    obj,
                    env,
                    index,
                });
                self.release(mark);
                Ok(t)
            }
            ExprKind::Call {
                callee,
                arguments,
                optional,
            } => self.call(
                callee,
                CallArgs::List(arguments),
                dst,
                CallKind::Call { optional },
            ),
            ExprKind::New { callee, arguments } => {
                self.call(callee, CallArgs::List(arguments), dst, CallKind::New)
            }
            ExprKind::TaggedTemplate { tag, template } => self.call(
                tag,
                CallArgs::Template(template),
                dst,
                CallKind::Call { optional: false },
            ),
            ExprKind::OptionalChain(inner) => self.optional_chain(inner, dst),
            ExprKind::Spread(_) => Err(Self::internal("a spread outside a list")),
            ExprKind::Class(class) => self.class_definition(class, dst, None),
            ExprKind::SuperMember { .. } | ExprKind::SuperIndex { .. } => self.super_load(e, dst),
            ExprKind::SuperCall(call) => self.super_call(call, dst),
            ExprKind::ImportCall { specifier, options } => {
                self.import_call(e, specifier, options, dst)
            }
            ExprKind::ImportMeta => {
                let t = self.target(dst)?;
                self.emit(Insn::ImportMeta { dst: t });
                Ok(t)
            }
            ExprKind::Await(argument) => self.await_expr(argument, dst),
            ExprKind::Yield {
                argument: Some(argument),
                delegate: true,
            } => self.yield_star(argument, self.ast.expr(e).span.start, dst),
            ExprKind::Yield { argument, .. } => {
                // `t` receives the sent value, `t + 1` the resume mode.
                let t = self.temps(2)?;
                match argument {
                    Some(argument) => {
                        self.expr(argument, Some(t))?;
                    }
                    None => {
                        self.emit(Insn::Undefined { dst: t });
                    }
                }
                if self.kind == CodeKind::AsyncGenerator {
                    // §27.6.3.8 via `Yield`: `AsyncGeneratorYield(?
                    // Await(value))`; the value of a return request is
                    // awaited before the resumption.
                    self.emit_await(t);
                    self.emit(Insn::AsyncYield { reg: t });
                } else {
                    self.emit(Insn::Yield { reg: t });
                }
                // `next` skips the return path; `throw` throws here, inside
                // the handler ranges of the `yield`.
                let resume = self.emit(Insn::Resume { reg: t, offset: 0 });
                self.emit_return(t);
                self.patch_here(resume);
                self.release(u32::from(t) + 1);
                match dst {
                    Some(dst) => {
                        self.emit(Insn::Move { dst, src: t });
                        Ok(dst)
                    }
                    None => Ok(t),
                }
            }
        }
    }

    /// `await argument` (§15.8.5, §27.7.5.3 Await): the value goes into
    /// `t`; the resumption writes the result into `t` and the mode into
    /// `t + 1`, and `Resume` throws a rejection at the `await` (inside its
    /// handler ranges) or continues. The instructions map to the `await`
    /// keyword, where Chromium shows a waiting function in a stack.
    fn await_expr(&mut self, argument: ExprId, dst: Option<Reg>) -> CResult<Reg> {
        let t = self.temps(2)?;
        self.expr(argument, Some(t))?;
        self.emit_await(t);
        self.release(u32::from(t) + 1);
        match dst {
            Some(dst) => {
                self.emit(Insn::Move { dst, src: t });
                Ok(dst)
            }
            None => Ok(t),
        }
    }

    /// `import(specifier, options)` (§13.3.10.1): the operands in order,
    /// then the instruction, which never throws (every failure after the
    /// operands rejects the promise).
    fn import_call(
        &mut self,
        e: ExprId,
        specifier: ExprId,
        options: Option<ExprId>,
        dst: Option<Reg>,
    ) -> CResult<Reg> {
        let t = self.target(dst)?;
        let mark = self.mark();
        let (specifier, options) = match options {
            Some(options) => {
                let specifier = self.expr_stable(specifier, &[options])?;
                (specifier, self.expr(options, None)?)
            }
            None => (self.expr(specifier, None)?, self.undefined_temp()?),
        };
        self.position = self.ast.expr(e).span.start;
        self.emit(Insn::ImportCall {
            dst: t,
            specifier,
            options,
        });
        self.release(mark);
        Ok(t)
    }

    /// `Await` of the value in `t` (a temporary pair): afterwards `t` holds
    /// the value of the fulfilled promise; a rejection throws here.
    pub(super) fn emit_await(&mut self, t: Reg) {
        self.emit(Insn::Await { reg: t });
        self.emit(Insn::Resume { reg: t, offset: 1 });
    }

    /// Compiles `e` for its effects.
    pub(super) fn effect(&mut self, e: ExprId) -> CResult<()> {
        let mark = self.mark();
        match self.ast.expr(e).kind {
            ExprKind::Paren(inner) => self.effect(inner)?,
            ExprKind::Update { op, prefix, target } => {
                self.enter(EXPR_WEIGHT)?;
                self.position = self.ast.expr(e).span.start;
                self.update(op, prefix, target, None, true)?;
                self.leave(EXPR_WEIGHT);
            }
            ExprKind::Sequence(list) => {
                for &item in self.ast.exprs(list) {
                    self.effect(item)?;
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::Void,
                argument,
            } => {
                self.enter(EXPR_WEIGHT)?;
                self.effect(argument)?;
                self.leave(EXPR_WEIGHT);
            }
            ExprKind::Logical { op, .. } => {
                self.enter(EXPR_WEIGHT)?;
                let mut exits = Vec::new();
                let operands = self.logical_operands(e, op);
                if let Some((&last, tests)) = operands.split_last() {
                    for &test in tests {
                        exits.extend(self.logical_exit(test, op)?);
                    }
                    self.effect(last)?;
                }
                for exit in exits {
                    self.patch_here(exit);
                }
                self.leave(EXPR_WEIGHT);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.enter(EXPR_WEIGHT)?;
                let exits = self.branch(test, false)?;
                self.effect(consequent)?;
                let skip = self.emit(Insn::Jump { offset: 0 });
                for exit in exits {
                    self.patch_here(exit);
                }
                self.effect(alternate)?;
                self.patch_here(skip);
                self.leave(EXPR_WEIGHT);
            }
            _ => {
                self.expr(e, None)?;
            }
        }
        self.release(mark);
        Ok(())
    }

    /// The jumps that leave a chain of `op` after the operand `test`, if
    /// its value decides the result. The value is not needed.
    fn logical_exit(&mut self, test: ExprId, op: LogicalOp) -> CResult<Vec<usize>> {
        match op {
            LogicalOp::And => self.branch(test, false),
            LogicalOp::Or => self.branch(test, true),
            LogicalOp::Coalesce => {
                let mark = self.mark();
                let src = self.expr(test, None)?;
                self.release(mark);
                Ok(vec![self.emit(Insn::JumpIfNotNullish { src, offset: 0 })])
            }
        }
    }

    /// Compiles `e` with `NamedEvaluation` (§8.4.5): an anonymous function
    /// definition gets `name`.
    pub(super) fn expr_named(
        &mut self,
        e: ExprId,
        dst: Option<Reg>,
        name: String16,
    ) -> CResult<Reg> {
        let inner = self.unparen(e);
        if let ExprKind::Function(function) = self.ast.expr(inner).kind
            && self.ast.function(function).name.is_none()
        {
            self.session.inferred_names.insert(function, name);
        } else if let ExprKind::Class(class) = self.ast.expr(inner).kind
            && self.ast.class(class).name.is_none()
        {
            self.session.class_names.insert(class, name);
        } else {
            self.note_array_functions(inner, &name);
        }
        self.expr(e, dst)
    }

    /// Loads a number into `dst`: an integer instruction where possible.
    fn load_number(&mut self, value: f64, dst: Reg) {
        if let Value::Int(value) = Value::number(value) {
            self.emit(Insn::Int { dst, value });
        } else {
            let index = self.number_const(value);
            self.emit(Insn::Const { dst, index });
        }
    }

    // --- Operands ---

    /// The constant that `e` evaluates to without an effect, if an
    /// instruction can hold it ([`Operand`]).
    fn constant_operand(&mut self, e: ExprId) -> Option<Operand> {
        let index = match self.ast.expr(self.unparen(e)).kind {
            ExprKind::Number(value) => self.number_const(value),
            ExprKind::String(id) => self.string_const(self.ast.string(id).clone()),
            ExprKind::Null => self.simple_const(ConstSpec::Null),
            ExprKind::Boolean(value) => self.simple_const(ConstSpec::Boolean(value)),
            ExprKind::Identifier(ident) if self.is_undefined(ident) => {
                self.simple_const(ConstSpec::Undefined)
            }
            ExprKind::Unary { op, argument } => {
                match (op, self.ast.expr(self.unparen(argument)).kind) {
                    (UnaryOp::Minus, ExprKind::Number(value)) => self.number_const(-value),
                    (UnaryOp::Void, ExprKind::Number(_)) => self.simple_const(ConstSpec::Undefined),
                    (UnaryOp::Not, ExprKind::Number(value)) => {
                        self.simple_const(ConstSpec::Boolean(!number_truthiness(value)))
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Operand::constant(index)
    }

    /// Whether `e` is a literal that [`FunctionCompiler::constant_operand`]
    /// can hold.
    fn is_literal(&self, e: ExprId) -> bool {
        matches!(
            self.ast.expr(self.unparen(e)).kind,
            ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Null | ExprKind::Boolean(_)
        )
    }

    /// Whether the identifier is the global `undefined`, whose value never
    /// changes (§19.1.4; a script cannot declare a lexical binding with
    /// this name, §16.1.7 step 3).
    fn is_undefined(&self, ident: Ident) -> bool {
        ident.name == names::UNDEFINED
            && self.reference(ident.reference).resolution == Resolution::Global
            && self.dynamic_of(ident.reference).is_none()
    }

    /// The value of `e` as the second operand of an instruction: a
    /// constant, or the register of [`FunctionCompiler::expr`].
    pub(super) fn operand(&mut self, e: ExprId) -> CResult<Operand> {
        match self.constant_operand(e) {
            Some(constant) => Ok(constant),
            None => Ok(self.expr(e, None)?.into()),
        }
    }

    /// [`FunctionCompiler::operand`] that keeps its value while `later`
    /// are evaluated (see [`FunctionCompiler::expr_stable`]).
    pub(super) fn operand_stable(&mut self, e: ExprId, later: &[ExprId]) -> CResult<Operand> {
        match self.constant_operand(e) {
            Some(constant) => Ok(constant),
            None => Ok(self.expr_stable(e, later)?.into()),
        }
    }

    /// The key `index` of an element that is read and then written: a
    /// literal, or a register with the value of `ToPropertyKey`, which
    /// runs once.
    pub(super) fn key_operand(&mut self, index: ExprId) -> CResult<Operand> {
        if self.is_literal(index)
            && let Some(constant) = self.constant_operand(index)
        {
            return Ok(constant);
        }
        let k = self.temp()?;
        self.expr(index, Some(k))?;
        self.emit(Insn::ToKey { dst: k, src: k });
        Ok(k.into())
    }

    /// Loads the value of a `BigInt` literal (negated with `negative`)
    /// into `dst`: a constant of the code object.
    fn load_bigint(&mut self, digits: swb_js_syntax::StringId, negative: bool, dst: Reg) {
        let text = self.ast.string(digits).clone();
        let index = self.push_constant(ConstSpec::BigInt(text, negative));
        self.emit(Insn::Const { dst, index });
    }

    // --- Bindings ---

    /// Loads the binding of an identifier occurrence: through the dynamic
    /// environments in its reach first (`compiler/dynamic.rs`), then from
    /// its static binding.
    pub(super) fn load_ref(&mut self, id: RefId, dst: Option<Reg>) -> CResult<Reg> {
        let Some(dynamic) = self.dynamic_of(id) else {
            return self.load_static(id, dst);
        };
        let t = self.target(dst)?;
        let mark = self.mark();
        let rec = self.temp()?;
        self.find_record(id, dynamic, rec)?;
        self.load_found(id, Some(rec), t)?;
        self.release(mark);
        Ok(t)
    }

    /// Loads the static binding of an identifier occurrence.
    pub(super) fn load_static(&mut self, id: RefId, dst: Option<Reg>) -> CResult<Reg> {
        let reference = self.reference(id);
        let name = || reference.name;
        match reference.resolution {
            Resolution::Register(r) => {
                if reference.tdz_check {
                    self.check_register_tdz(&reference, r)?;
                }
                if self.is_derived_this(&reference) {
                    self.emit(Insn::CheckThis { src: r });
                }
                match dst {
                    Some(dst) if dst != r => {
                        self.emit(Insn::Move { dst, src: r });
                        Ok(dst)
                    }
                    _ => Ok(r),
                }
            }
            Resolution::Cell(cell) => {
                let t = self.target(dst)?;
                self.emit(Insn::LoadCell { dst: t, cell });
                self.check_tdz(&reference, t);
                Ok(t)
            }
            Resolution::Capture(index) => {
                let t = self.target(dst)?;
                self.emit(Insn::LoadCapture { dst: t, index });
                self.check_tdz(&reference, t);
                Ok(t)
            }
            Resolution::Global
                if reference.name == names::UNDEFINED && self.dynamic_of(id).is_none() =>
            {
                let t = self.target(dst)?;
                self.emit(Insn::Undefined { dst: t });
                Ok(t)
            }
            Resolution::Global => {
                let t = self.target(dst)?;
                let site = self.site(self.name_text(name()));
                self.emit(Insn::GetGlobal { dst: t, site });
                Ok(t)
            }
            Resolution::Unresolved => Err(Self::internal("an unresolved reference")),
            Resolution::Caller => self.load_caller(id, dst),
        }
    }

    fn check_tdz(&mut self, reference: &swb_js_syntax::Reference, register: Reg) {
        if self.is_derived_this(reference) {
            self.emit(Insn::CheckThis { src: register });
        }
        if reference.tdz_check {
            let name = self.name_const(reference.name);
            self.emit(Insn::CheckTdz {
                src: register,
                name,
            });
        }
    }

    /// `PutValue` on an identifier (an assignment, not a declaration),
    /// resolved now: through the dynamic environments in its reach, then
    /// to its static binding.
    pub(super) fn store_ref(&mut self, id: RefId, src: Reg) -> CResult<()> {
        let mark = self.mark();
        let rec = self.prepare_dynamic(id)?;
        self.store_found(id, src, rec)?;
        self.release(mark);
        Ok(())
    }

    /// `PutValue` on the static binding of an identifier: checks the dead
    /// zone, rejects constants.
    pub(super) fn store_static(&mut self, id: RefId, src: Reg) -> CResult<()> {
        let reference = self.reference(id);
        let kind = self.binding_kind(&reference);
        // An import is an immutable binding (§16.2.1.7.3.1 step 7.c.ii).
        let constant = matches!(
            kind,
            Some(BindingKind::Const | BindingKind::ClassName | BindingKind::Import)
        ) || (kind == Some(BindingKind::FunctionName) && self.strict);
        let ignored = kind == Some(BindingKind::FunctionName) && !self.strict;
        // A pure write to an import throws the TypeError without a dead-zone
        // check; the forms that read first have checked the zone already.
        let tdz_check = reference.tdz_check && kind != Some(BindingKind::Import);
        let name = self.name_const(reference.name);
        match reference.resolution {
            Resolution::Global => {
                let site = self.site(self.name_text(reference.name));
                self.emit(Insn::SetGlobal { src, site });
            }
            Resolution::Register(r) => {
                if tdz_check {
                    self.check_register_tdz(&reference, r)?;
                }
                if constant {
                    self.emit(Insn::ThrowConstAssign { name });
                } else if !ignored && r != src {
                    self.emit(Insn::Move { dst: r, src });
                }
            }
            Resolution::Cell(_) | Resolution::Capture(_) => {
                if tdz_check {
                    let mark = self.mark();
                    let t = self.temp()?;
                    match reference.resolution {
                        Resolution::Cell(cell) => self.emit(Insn::LoadCell { dst: t, cell }),
                        Resolution::Capture(index) => {
                            self.emit(Insn::LoadCapture { dst: t, index })
                        }
                        _ => return Err(Self::internal("a store to an unresolved name")),
                    };
                    self.emit(Insn::CheckTdz { src: t, name });
                    self.release(mark);
                }
                if constant {
                    self.emit(Insn::ThrowConstAssign { name });
                } else if !ignored {
                    match reference.resolution {
                        Resolution::Cell(cell) => self.emit(Insn::StoreCell { cell, src }),
                        Resolution::Capture(index) => self.emit(Insn::StoreCapture { src, index }),
                        _ => return Err(Self::internal("a store to an unresolved name")),
                    };
                }
            }
            Resolution::Unresolved => return Err(Self::internal("an unresolved reference")),
            Resolution::Caller => return self.store_caller(id, src),
        }
        Ok(())
    }

    /// The register of a local binding that a plain assignment can write
    /// directly.
    pub(super) fn direct_register(&self, id: RefId) -> Option<Reg> {
        let reference = self.reference(id);
        let Resolution::Register(r) = reference.resolution else {
            return None;
        };
        if self.dynamic_of(id).is_some() {
            return None;
        }
        let plain = matches!(
            self.binding_kind(&reference),
            Some(
                BindingKind::Var
                    | BindingKind::Let
                    | BindingKind::Parameter
                    | BindingKind::Function
                    | BindingKind::Arguments
            )
        );
        (plain && !reference.tdz_check).then_some(r)
    }

    /// `name = value` (also `var name = value`): `NamedEvaluation` and the
    /// store.
    pub(super) fn assign_identifier_value(
        &mut self,
        id: RefId,
        value: ExprId,
        dst: Option<Reg>,
        name: String16,
    ) -> CResult<Reg> {
        if let Some(r) = self.direct_register(id)
            && self.writes_target_last(value)
        {
            self.expr_named(value, Some(r), name)?;
            return match dst {
                Some(dst) if dst != r => {
                    self.emit(Insn::Move { dst, src: r });
                    Ok(dst)
                }
                _ => Ok(r),
            };
        }
        let t = self.target(dst)?;
        // The reference is resolved before the value (§13.15.2 step 1.a).
        let mark = self.mark();
        let rec = self.prepare_dynamic(id)?;
        self.expr_named(value, Some(t), name)?;
        self.store_found(id, t, rec)?;
        self.release(mark);
        Ok(t)
    }

    /// Whether `e` writes its destination register once, after it read
    /// all its operands (so a local's register can be the destination).
    pub(super) fn writes_target_last(&self, e: ExprId) -> bool {
        match self.ast.expr(e).kind {
            ExprKind::Paren(inner) => self.writes_target_last(inner),
            ExprKind::Identifier(_)
            | ExprKind::This(_)
            | ExprKind::Null
            | ExprKind::Boolean(_)
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Function(_)
            | ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::PrivateMember { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Call { .. }
            | ExprKind::New { .. } => true,
            ExprKind::Unary { op, .. } => op != UnaryOp::Delete,
            // Each branch writes the register once, after the test.
            ExprKind::Conditional {
                consequent,
                alternate,
                ..
            } => self.writes_target_last(consequent) && self.writes_target_last(alternate),
            _ => false,
        }
    }

    /// Whether `e` is a local binding in a register that a read gives
    /// without a check (no dead zone, no dynamic environment).
    pub(super) fn is_plain_local(&self, e: ExprId) -> bool {
        let (ExprKind::Identifier(Ident { reference, .. }) | ExprKind::This(reference)) =
            self.ast.expr(self.unparen(e)).kind
        else {
            return false;
        };
        let binding = self.reference(reference);
        matches!(binding.resolution, Resolution::Register(_))
            && !binding.tdz_check
            && !self.is_derived_this(&binding)
            && self.dynamic_of(reference).is_none()
    }

    /// Compiles `e` into a register that keeps its value while `later`
    /// are evaluated: a local's own register only if none of them can
    /// assign a local.
    pub(super) fn expr_stable(&mut self, e: ExprId, later: &[ExprId]) -> CResult<Reg> {
        let inner = self.unparen(e);
        let local = match self.ast.expr(inner).kind {
            ExprKind::Identifier(Ident { reference, .. }) | ExprKind::This(reference) => {
                matches!(
                    self.reference(reference).resolution,
                    Resolution::Register(_)
                ) && self.dynamic_of(reference).is_none()
            }
            _ => false,
        };
        if local && later.iter().all(|&l| !self.may_write_locals(l)) {
            return self.expr(e, None);
        }
        let t = self.temp()?;
        self.expr(e, Some(t))
    }

    /// Whether evaluating `e` can assign a local register of this
    /// function (an assignment or update in `e`, not in nested functions).
    /// Looks at a bounded number of nodes; a larger tree counts as yes.
    pub(super) fn may_write_locals(&self, e: ExprId) -> bool {
        let mut work = vec![e];
        let mut seen = 0;
        while let Some(e) = work.pop() {
            seen += 1;
            if seen > SCAN_LIMIT {
                return true;
            }
            match self.ast.expr(e).kind {
                ExprKind::Assign { .. }
                | ExprKind::Update { .. }
                | ExprKind::Spread(_)
                | ExprKind::OptionalChain(_)
                | ExprKind::TaggedTemplate { .. }
                | ExprKind::Class(_)
                | ExprKind::SuperMember { .. }
                | ExprKind::SuperIndex { .. }
                | ExprKind::SuperCall(_)
                | ExprKind::ImportCall { .. }
                | ExprKind::ImportMeta => return true,
                ExprKind::Identifier(_)
                | ExprKind::This(_)
                | ExprKind::NewTarget(_)
                | ExprKind::Null
                | ExprKind::Boolean(_)
                | ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::BigInt(_)
                | ExprKind::RegExp { .. }
                | ExprKind::Hole
                | ExprKind::Function(_) => {}
                ExprKind::Template(id) => {
                    work.extend(self.ast.exprs(self.ast.template(id).expressions));
                }
                ExprKind::Array(list) | ExprKind::Sequence(list) => {
                    work.extend(self.ast.exprs(list));
                }
                ExprKind::Object(properties) => {
                    for property in self.ast.properties(properties) {
                        work.push(property.value);
                        if let AstKey::Computed(key) = property.key {
                            work.push(key);
                        }
                    }
                }
                ExprKind::Paren(inner)
                | ExprKind::Unary {
                    argument: inner, ..
                }
                | ExprKind::Member { object: inner, .. }
                | ExprKind::PrivateMember { object: inner, .. }
                | ExprKind::PrivateIn { object: inner, .. } => work.push(inner),
                ExprKind::Yield { argument, .. } => work.extend(argument),
                ExprKind::Await(argument) => work.push(argument),
                ExprKind::Binary { left, right, .. }
                | ExprKind::Logical { left, right, .. }
                | ExprKind::Index {
                    object: left,
                    index: right,
                    ..
                } => {
                    work.push(left);
                    work.push(right);
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => work.extend([test, consequent, alternate]),
                ExprKind::Call {
                    callee, arguments, ..
                }
                | ExprKind::New { callee, arguments } => {
                    work.push(callee);
                    work.extend(self.ast.exprs(arguments));
                }
            }
        }
        false
    }

    // --- Operators ---

    fn unary(&mut self, op: UnaryOp, argument: ExprId, dst: Option<Reg>) -> CResult<Reg> {
        let t = self.target(dst)?;
        let mark = self.mark();
        match op {
            UnaryOp::Delete => {
                let inner = self.unparen(argument);
                match self.ast.expr(inner).kind {
                    ExprKind::Member { .. } | ExprKind::Index { .. } => {
                        self.delete_property_of(inner, t, false)?;
                    }
                    ExprKind::SuperMember { .. } | ExprKind::SuperIndex { .. } => {
                        self.super_delete(inner)?;
                        self.emit(Insn::Bool {
                            dst: t,
                            value: true,
                        });
                    }
                    ExprKind::OptionalChain(last)
                        if matches!(
                            self.ast.expr(last).kind,
                            ExprKind::Member { .. } | ExprKind::Index { .. }
                        ) =>
                    {
                        self.delete_property_of(last, t, true)?;
                    }
                    ExprKind::Identifier(ident) => self.delete_identifier(ident, t)?,
                    _ => {
                        self.effect(argument)?;
                        self.emit(Insn::Bool {
                            dst: t,
                            value: true,
                        });
                    }
                }
            }
            UnaryOp::Void => {
                // (`void 0` needs no load of its operand.)
                if !self.is_literal(argument) {
                    self.effect(argument)?;
                }
                self.emit(Insn::Undefined { dst: t });
            }
            UnaryOp::Typeof => {
                let inner = self.unparen(argument);
                if let ExprKind::Identifier(ident) = self.ast.expr(inner).kind {
                    self.typeof_identifier(ident, t)?;
                } else {
                    let src = self.expr(argument, None)?;
                    self.emit(Insn::Typeof { dst: t, src });
                }
            }
            UnaryOp::Minus => {
                let literal = self.ast.expr(self.unparen(argument)).kind;
                if let ExprKind::Number(value) = literal {
                    self.load_number(-value, t);
                } else if let ExprKind::BigInt(digits) = literal {
                    self.load_bigint(digits, true, t);
                } else {
                    let src = self.expr(argument, None)?;
                    self.emit(Insn::Neg { dst: t, src });
                }
            }
            UnaryOp::Plus => {
                let src = self.expr(argument, None)?;
                self.emit(Insn::ToNumber { dst: t, src });
            }
            UnaryOp::BitNot => {
                let src = self.expr(argument, None)?;
                self.emit(Insn::BitNot { dst: t, src });
            }
            UnaryOp::Not => {
                // `!0` and `!1` of minified code.
                if let ExprKind::Number(value) = self.ast.expr(self.unparen(argument)).kind {
                    let value = !number_truthiness(value);
                    self.emit(Insn::Bool { dst: t, value });
                } else {
                    let src = self.expr(argument, None)?;
                    self.emit(Insn::Not { dst: t, src });
                }
            }
        }
        self.release(mark);
        Ok(t)
    }

    /// `typeof name` into `t`: a global name that does not exist gives
    /// `"undefined"` (§13.5.3.1 step 2); a dynamic name is looked up in
    /// its records first.
    fn typeof_identifier(&mut self, ident: Ident, t: Reg) -> CResult<()> {
        let mark = self.mark();
        let rec = self.prepare_dynamic(ident.reference)?;
        let mut done = None;
        if let Some(rec) = rec {
            let name = self.name_const(ident.name);
            let skip = self.emit(Insn::JumpIfNullish {
                src: rec,
                offset: 0,
            });
            self.emit(Insn::GetBinding {
                dst: t,
                record: rec,
                name,
            });
            self.emit(Insn::Typeof { dst: t, src: t });
            done = Some(self.emit(Insn::Jump { offset: 0 }));
            self.patch_here(skip);
        }
        if self.is_global_name(ident.reference) {
            let name = self.name_const(ident.name);
            self.emit(Insn::TypeofGlobal { dst: t, name });
        } else {
            let src = self.load_static(ident.reference, None)?;
            self.emit(Insn::Typeof { dst: t, src });
        }
        if let Some(done) = done {
            self.patch_here(done);
        }
        self.release(mark);
        Ok(())
    }

    /// `delete name` into `t` (§13.5.1.2 step 4, sloppy code only): a
    /// binding of a dynamic environment first, a global property, or
    /// `false` for a declared binding.
    fn delete_identifier(&mut self, ident: Ident, t: Reg) -> CResult<()> {
        let mark = self.mark();
        let rec = self.prepare_dynamic(ident.reference)?;
        let mut done = None;
        if let Some(rec) = rec {
            let name = self.name_const(ident.name);
            let skip = self.emit(Insn::JumpIfNullish {
                src: rec,
                offset: 0,
            });
            self.emit(Insn::DeleteBinding {
                dst: t,
                record: rec,
                name,
            });
            done = Some(self.emit(Insn::Jump { offset: 0 }));
            self.patch_here(skip);
        }
        if self.is_global_name(ident.reference) {
            let name = self.name_const(ident.name);
            self.emit(Insn::DeleteGlobal { dst: t, name });
        } else {
            self.emit(Insn::Bool {
                dst: t,
                value: false,
            });
        }
        if let Some(done) = done {
            self.patch_here(done);
        }
        self.release(mark);
        Ok(())
    }

    /// The instruction of a binary operator.
    pub(super) fn binary_insn(op: BinaryOp, dst: Reg, a: Reg, b: Operand) -> CResult<Insn> {
        Ok(match op {
            BinaryOp::Exponent => Insn::Exp { dst, a, b },
            BinaryOp::Multiply => Insn::Mul { dst, a, b },
            BinaryOp::Divide => Insn::Div { dst, a, b },
            BinaryOp::Remainder => Insn::Rem { dst, a, b },
            BinaryOp::Add => Insn::Add { dst, a, b },
            BinaryOp::Subtract => Insn::Sub { dst, a, b },
            BinaryOp::ShiftLeft => Insn::Shl { dst, a, b },
            BinaryOp::ShiftRight => Insn::Shr { dst, a, b },
            BinaryOp::ShiftRightUnsigned => Insn::UShr { dst, a, b },
            BinaryOp::Less => Insn::Lt { dst, a, b },
            BinaryOp::Greater => Insn::Gt { dst, a, b },
            BinaryOp::LessEqual => Insn::Le { dst, a, b },
            BinaryOp::GreaterEqual => Insn::Ge { dst, a, b },
            // (The caller gives a register: `needs_register`.)
            BinaryOp::Instanceof | BinaryOp::In => match (op, b.kind()) {
                (BinaryOp::In, OperandKind::Register(obj)) => Insn::In { dst, key: a, obj },
                (_, OperandKind::Register(b)) => Insn::InstanceOf { dst, a, b },
                _ => return Err(Self::internal("a constant operand of in or instanceof")),
            },
            BinaryOp::Equal => Insn::Eq { dst, a, b },
            BinaryOp::NotEqual => Insn::Ne { dst, a, b },
            BinaryOp::StrictEqual => Insn::StrictEq { dst, a, b },
            BinaryOp::StrictNotEqual => Insn::StrictNe { dst, a, b },
            BinaryOp::BitAnd => Insn::BitAnd { dst, a, b },
            BinaryOp::BitXor => Insn::BitXor { dst, a, b },
            BinaryOp::BitOr => Insn::BitOr { dst, a, b },
        })
    }

    /// Whether the second operand of `op` must be in a register.
    fn needs_register(op: BinaryOp) -> bool {
        matches!(op, BinaryOp::Instanceof | BinaryOp::In)
    }

    /// The operator with its operands exchanged, where the exchange cannot
    /// be observed if one operand is a literal: the conversions of a
    /// literal have no effects.
    fn mirrored(op: BinaryOp) -> Option<BinaryOp> {
        Some(match op {
            BinaryOp::Multiply
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::StrictEqual
            | BinaryOp::StrictNotEqual => op,
            BinaryOp::Less => BinaryOp::Greater,
            BinaryOp::Greater => BinaryOp::Less,
            BinaryOp::LessEqual => BinaryOp::GreaterEqual,
            BinaryOp::GreaterEqual => BinaryOp::LessEqual,
            _ => return None,
        })
    }

    /// The operands of `left op right` and the operator to apply: a
    /// literal on the left goes to the right, where the instruction holds
    /// it. `typeof x == "string"` compares two strings, so it is strict.
    fn operands(
        &mut self,
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
    ) -> CResult<(BinaryOp, Reg, Operand)> {
        let op = match op {
            BinaryOp::Equal if self.compares_typeof(left, right) => BinaryOp::StrictEqual,
            BinaryOp::NotEqual if self.compares_typeof(left, right) => BinaryOp::StrictNotEqual,
            op => op,
        };
        if let Some(mirrored) = Self::mirrored(op)
            && self.is_literal(left)
            && !self.is_literal(right)
            && let Some(constant) = self.constant_operand(left)
        {
            let a = self.expr(right, None)?;
            return Ok((mirrored, a, constant));
        }
        let a = self.expr_stable(left, &[right])?;
        let b = if Self::needs_register(op) {
            self.expr(right, None)?.into()
        } else {
            self.operand(right)?
        };
        Ok((op, a, b))
    }

    /// Whether one of the operands is a `typeof` and the other a string
    /// literal.
    fn compares_typeof(&self, left: ExprId, right: ExprId) -> bool {
        let kind = |e| self.ast.expr(self.unparen(e)).kind;
        let is_typeof = |kind| {
            matches!(
                kind,
                ExprKind::Unary {
                    op: UnaryOp::Typeof,
                    ..
                }
            )
        };
        match (kind(left), kind(right)) {
            (ExprKind::String(_), other) | (other, ExprKind::String(_)) => is_typeof(other),
            _ => false,
        }
    }

    /// A binary operator; a left-associative chain (`a + b + c`) is
    /// compiled in a loop, without recursion on its left operands.
    fn binary(&mut self, e: ExprId, dst: Option<Reg>) -> CResult<Reg> {
        let mut links = Vec::new();
        let mut leftmost = e;
        while let ExprKind::Binary { op, left, right } = self.ast.expr(leftmost).kind {
            // Chromium reports an operator at the operator token.
            let position = self.operator_position(left, self.ast.expr(leftmost).span.start);
            links.push((op, right, position));
            leftmost = self.unparen(left);
        }
        let t = self.target(dst)?;
        let mark = self.mark();
        let Some((op, right, position)) = links.pop() else {
            return Err(Self::internal("a binary operator without operands"));
        };
        // The results before the last: `t` can be a local that a later
        // operand reads.
        let acc = if links.is_empty() || self.is_scratch(t) {
            t
        } else {
            self.temp()?
        };
        let inner = self.mark();
        let (op, a, b) = self.operands(op, leftmost, right)?;
        let out = if links.is_empty() { t } else { acc };
        self.position = position;
        self.emit(Self::binary_insn(op, out, a, b)?);
        self.release(inner);
        while let Some((op, right, position)) = links.pop() {
            let b = if Self::needs_register(op) {
                self.expr(right, None)?.into()
            } else {
                self.operand(right)?
            };
            let out = if links.is_empty() { t } else { acc };
            self.position = position;
            self.emit(Self::binary_insn(op, out, acc, b)?);
            self.release(inner);
        }
        self.release(mark);
        Ok(t)
    }

    /// The operands of a left-associative chain of one logical operator,
    /// in evaluation order (`a && b && c` gives `[a, b, c]`).
    fn logical_operands(&self, e: ExprId, op: LogicalOp) -> Vec<ExprId> {
        let mut operands = Vec::new();
        let mut leftmost = e;
        while let ExprKind::Logical {
            op: link,
            left,
            right,
        } = self.ast.expr(leftmost).kind
        {
            if link != op {
                break;
            }
            operands.push(right);
            leftmost = self.unparen(left);
        }
        operands.push(leftmost);
        operands.reverse();
        operands
    }

    /// `&&`, `||`, `??`; a chain of the same operator in a loop.
    fn logical(&mut self, e: ExprId, op: LogicalOp, dst: Option<Reg>) -> CResult<Reg> {
        let operands = self.logical_operands(e, op);
        let t = self.target(dst)?;
        let mut exits = Vec::new();
        let count = operands.len();
        for (i, &operand) in operands.iter().enumerate() {
            self.expr(operand, Some(t))?;
            if i + 1 < count {
                let jump = match op {
                    LogicalOp::And => Insn::JumpIfFalse { cond: t, offset: 0 },
                    LogicalOp::Or => Insn::JumpIfTrue { cond: t, offset: 0 },
                    LogicalOp::Coalesce => Insn::JumpIfNotNullish { src: t, offset: 0 },
                };
                exits.push(self.emit(jump));
            }
        }
        for exit in exits {
            self.patch_here(exit);
        }
        Ok(t)
    }

    /// Compiles a condition: the code jumps if the truth value of `test` is
    /// `when`, and goes on with the next instruction if it is not. Returns
    /// the jumps to patch. The comparisons use the fused instructions.
    pub(super) fn branch(&mut self, test: ExprId, when: bool) -> CResult<Vec<usize>> {
        self.enter(EXPR_WEIGHT)?;
        let test = self.unparen(test);
        self.position = self.ast.expr(test).span.start;
        let mark = self.mark();
        let exits = match self.ast.expr(test).kind {
            ExprKind::Binary { op, left, right }
                if Self::jump_insn(op, when, 0, Operand::from(0)).is_some() =>
            {
                // (Chromium reports a comparison at the operator.)
                let position = self.operator_position(left, self.position);
                let (op, a, b) = self.operands(op, left, right)?;
                self.position = position;
                let insn = Self::jump_insn(op, when, a, b)
                    .ok_or(Self::internal("a comparison without a jump"))?;
                vec![self.emit(insn)]
            }
            ExprKind::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                ..
            } => {
                // The truth value of an operand that ends the chain.
                let decides = op == LogicalOp::Or;
                let operands = self.logical_operands(test, op);
                let mut exits = Vec::new();
                if when == decides {
                    for operand in operands {
                        exits.extend(self.branch(operand, when)?);
                    }
                } else if let Some((&last, tests)) = operands.split_last() {
                    let mut skips = Vec::new();
                    for &operand in tests {
                        skips.extend(self.branch(operand, decides)?);
                    }
                    exits = self.branch(last, when)?;
                    for skip in skips {
                        self.patch_here(skip);
                    }
                }
                exits
            }
            ExprKind::Unary {
                op: UnaryOp::Not,
                argument,
            } => self.branch(argument, !when)?,
            ExprKind::Sequence(list) => {
                let items = self.ast.exprs(list);
                let Some((&last, rest)) = items.split_last() else {
                    return Err(Self::internal("an empty sequence"));
                };
                for &item in rest {
                    self.effect(item)?;
                }
                self.branch(last, when)?
            }
            ExprKind::Boolean(value) => self.constant_branch(value == when),
            ExprKind::Number(value) => self.constant_branch(number_truthiness(value) == when),
            _ => {
                let cond = self.expr(test, None)?;
                vec![self.emit(if when {
                    Insn::JumpIfTrue { cond, offset: 0 }
                } else {
                    Insn::JumpIfFalse { cond, offset: 0 }
                })]
            }
        };
        self.release(mark);
        self.leave(EXPR_WEIGHT);
        Ok(exits)
    }

    /// The jump of a condition whose value is known.
    fn constant_branch(&mut self, taken: bool) -> Vec<usize> {
        if taken {
            vec![self.emit(Insn::Jump { offset: 0 })]
        } else {
            Vec::new()
        }
    }

    /// The fused jump that is taken if the result of a comparison is
    /// `when`.
    fn jump_insn(op: BinaryOp, when: bool, a: Reg, b: Operand) -> Option<Insn> {
        let offset = 0;
        Some(match op {
            BinaryOp::Less => Insn::JumpLt { when, a, b, offset },
            BinaryOp::LessEqual => Insn::JumpLe { when, a, b, offset },
            BinaryOp::Greater => Insn::JumpGt { when, a, b, offset },
            BinaryOp::GreaterEqual => Insn::JumpGe { when, a, b, offset },
            BinaryOp::Equal => Insn::JumpEq { when, a, b, offset },
            BinaryOp::StrictEqual => Insn::JumpStrictEq { when, a, b, offset },
            BinaryOp::NotEqual => Insn::JumpEq {
                when: !when,
                a,
                b,
                offset,
            },
            BinaryOp::StrictNotEqual => Insn::JumpStrictEq {
                when: !when,
                a,
                b,
                offset,
            },
            _ => return None,
        })
    }

    // --- Literals ---

    /// A template literal without a tag (§13.2.8.6): the cooked strings
    /// and `ToString` of the substitutions, concatenated.
    fn template(&mut self, id: swb_js_syntax::TemplateId, dst: Option<Reg>) -> CResult<Reg> {
        let template = *self.ast.template(id);
        let quasis = self.ast.template_elements(template.quasis).to_vec();
        let expressions = self.ast.exprs(template.expressions).to_vec();
        let t = self.target(dst)?;
        let cooked = |c: &Self, i: usize| -> CResult<String16> {
            let element = quasis
                .get(i)
                .ok_or(Self::internal("a template without its strings"))?;
            let cooked = element.cooked.ok_or(Self::internal(
                "an untagged template with an invalid escape",
            ))?;
            Ok(c.ast.string(cooked).clone())
        };
        let mark = self.mark();
        // The first part goes into a temporary: `t` may be read by the
        // substitutions until the end.
        let acc = if self.is_scratch(t) { t } else { self.temp()? };
        let head = cooked(self, 0)?;
        let index = self.string_const(head);
        self.emit(Insn::Const { dst: acc, index });
        for (i, &expression) in expressions.iter().enumerate() {
            let inner = self.mark();
            let v = self.temp()?;
            self.expr(expression, Some(v))?;
            self.emit(Insn::ToString { dst: v, src: v });
            self.emit(Insn::Add {
                dst: acc,
                a: acc,
                b: v.into(),
            });
            let part = cooked(self, i + 1)?;
            if !part.is_empty() {
                let index = self.string_const(part);
                let b = Operand::constant(index).unwrap_or_else(|| {
                    self.emit(Insn::Const { dst: v, index });
                    v.into()
                });
                self.emit(Insn::Add {
                    dst: acc,
                    a: acc,
                    b,
                });
            }
            self.release(inner);
        }
        if acc != t {
            self.emit(Insn::Move { dst: t, src: acc });
        }
        self.release(mark);
        Ok(t)
    }

    /// An array literal (§13.2.4.1).
    fn array(&mut self, elements: List<ExprId>, dst: Option<Reg>) -> CResult<Reg> {
        let t = self.target(dst)?;
        let mark = self.mark();
        let array = if self.is_scratch(t) { t } else { self.temp()? };
        let items = self.ast.exprs(elements).to_vec();
        // (A spread element needs more room than this.)
        let capacity = u16::try_from(items.len()).unwrap_or(u16::MAX);
        self.emit(Insn::NewArray {
            dst: array,
            capacity,
        });
        for item in items {
            self.array_element(array, item, ITER_ARRAY_SPREAD, None)?;
        }
        if array != t {
            self.emit(Insn::Move { dst: t, src: array });
        }
        self.release(mark);
        Ok(t)
    }

    /// The text of a literal property key.
    pub(super) fn key_text(&self, key: AstKey) -> Option<String16> {
        match key {
            AstKey::Name(name) => Some(self.name_text(name)),
            AstKey::Number(value) => Some(String16::from(number_to_string(value).as_str())),
            AstKey::BigInt(digits) => super::bigint::key_text(self.ast.string(digits)),
            AstKey::Computed(_) => None,
        }
    }

    /// An object literal (§13.2.5.4).
    fn object(
        &mut self,
        properties: List<swb_js_syntax::Property>,
        dst: Option<Reg>,
    ) -> CResult<Reg> {
        let list = self.ast.properties(properties).to_vec();
        if let Some((keys, slots)) = self.literal_layout(&list) {
            return self.shaped_object(&list, &keys, &slots, dst);
        }
        let t = self.target(dst)?;
        let mark = self.mark();
        let object = if self.is_scratch(t) { t } else { self.temp()? };
        let start = self.position;
        self.emit(Insn::NewObject { dst: object });
        for (i, property) in self
            .ast
            .properties(properties)
            .to_vec()
            .into_iter()
            .enumerate()
        {
            self.position = property.span.start;
            let inner = self.mark();
            match property.kind {
                PropertyKind::Method => self.literal_method(object, property)?,
                PropertyKind::Init | PropertyKind::Shorthand => {
                    if let Some(text) = self.key_text(property.key) {
                        let v = self.expr_named(property.value, None, text.clone())?;
                        let site = self.site(text);
                        self.emit(Insn::DefineNamed {
                            obj: object,
                            src: v,
                            site,
                        });
                    } else if let AstKey::Computed(key) = property.key {
                        let k = self.temp()?;
                        self.expr(key, Some(k))?;
                        self.emit(Insn::ToKey { dst: k, src: k });
                        let v = self.expr_named_by_key(property.value, None, k)?;
                        self.emit(Insn::DefineIndex {
                            obj: object,
                            key: k,
                            src: v,
                        });
                    }
                }
                PropertyKind::Proto => {
                    let v = self.expr(property.value, None)?;
                    self.emit(Insn::SetProto {
                        obj: object,
                        src: v,
                    });
                }
                PropertyKind::Getter | PropertyKind::Setter => {
                    self.accessor_property(object, property)?;
                }
                PropertyKind::Spread => {
                    let v = self.expr(property.value, None)?;
                    // Chromium reports a getter that the copy calls at
                    // the start of the literal for a first spread, else at
                    // the spread's operand.
                    self.position = if i == 0 {
                        start
                    } else {
                        self.ast.expr(property.value).span.start
                    };
                    self.emit(Insn::CopyDataProperties {
                        obj: object,
                        src: v,
                    });
                }
            }
            self.release(inner);
        }
        if object != t {
            self.emit(Insn::Move {
                dst: t,
                src: object,
            });
        }
        self.release(mark);
        Ok(t)
    }

    /// The layout of an object literal whose properties are all data
    /// properties (`key: value`, shorthands, methods) with constant keys
    /// that are not array indices: the keys in order, each once, and the
    /// slot of each property (a repeated key writes the slot of its first
    /// occurrence, as `CreateDataPropertyOrThrow` replaces the value in
    /// place). `None` for any other literal, and for one with more keys
    /// than a shared shape holds.
    fn literal_layout(
        &self,
        list: &[swb_js_syntax::Property],
    ) -> Option<(Vec<String16>, Vec<u32>)> {
        let mut keys: Vec<String16> = Vec::new();
        let mut slots = Vec::with_capacity(list.len());
        for property in list {
            if !matches!(
                property.kind,
                PropertyKind::Init | PropertyKind::Shorthand | PropertyKind::Method
            ) {
                return None;
            }
            let text = self.key_text(property.key)?;
            if crate::string::array_index(text.as_str16()).is_some() {
                return None;
            }
            // A linear search: at most `LITERAL_KEY_LIMIT` keys.
            let slot = if let Some(slot) = keys.iter().position(|key| *key == text) {
                slot as u32
            } else {
                if keys.len() == crate::object::LITERAL_KEY_LIMIT {
                    return None;
                }
                keys.push(text);
                keys.len() as u32 - 1
            };
            slots.push(slot);
        }
        Some((keys, slots))
    }

    /// An object literal of [`FunctionCompiler::literal_layout`]: the
    /// object in its final shape, then the values in their slots.
    fn shaped_object(
        &mut self,
        list: &[swb_js_syntax::Property],
        keys: &[String16],
        slots: &[u32],
        dst: Option<Reg>,
    ) -> CResult<Reg> {
        let t = self.target(dst)?;
        let mark = self.mark();
        let object = if self.is_scratch(t) { t } else { self.temp()? };
        // Consecutive sites for the keys; a literal without keys has one
        // site for its cache entry.
        let site = match keys.split_first() {
            Some((first, rest)) => {
                let site = self.site(first.clone());
                for (offset, key) in rest.iter().enumerate() {
                    if self.site(key.clone()) != site + 1 + offset as u32 {
                        return Err(Self::internal("literal sites that are not consecutive"));
                    }
                }
                site
            }
            None => self.site(String16::default()),
        };
        let count =
            u16::try_from(keys.len()).map_err(|_| Self::internal("too many literal keys"))?;
        self.emit(Insn::NewLiteral {
            dst: object,
            count,
            site,
        });
        for (property, &slot) in list.iter().zip(slots) {
            self.position = property.span.start;
            let inner = self.mark();
            let text = keys
                .get(slot as usize)
                .cloned()
                .ok_or(Self::internal("a literal slot without a key"))?;
            let v = if property.kind == PropertyKind::Method {
                let ExprKind::Function(function) = self.ast.expr(property.value).kind else {
                    return Err(Self::internal("a method that is not a function"));
                };
                self.session.inferred_names.insert(function, text);
                self.position = self.ast.expr(property.value).span.start;
                let v = self.method_closure(function, object, None)?;
                self.position = property.span.start;
                v
            } else {
                self.expr_named(property.value, None, text)?
            };
            self.emit(Insn::InitSlot {
                obj: object,
                src: v,
                slot,
            });
            self.release(inner);
        }
        if object != t {
            self.emit(Insn::Move {
                dst: t,
                src: object,
            });
        }
        self.release(mark);
        Ok(t)
    }

    /// A method of an object literal (§15.4.4 `DefineMethod`): its home
    /// object is the literal.
    fn literal_method(&mut self, object: Reg, property: swb_js_syntax::Property) -> CResult<()> {
        let ExprKind::Function(function) = self.ast.expr(property.value).kind else {
            return Err(Self::internal("a method that is not a function"));
        };
        if let Some(text) = self.key_text(property.key) {
            self.session.inferred_names.insert(function, text.clone());
            self.position = self.ast.expr(property.value).span.start;
            let v = self.method_closure(function, object, None)?;
            let site = self.site(text);
            self.position = property.span.start;
            self.emit(Insn::DefineNamed {
                obj: object,
                src: v,
                site,
            });
        } else if let AstKey::Computed(key) = property.key {
            let k = self.temp()?;
            self.expr(key, Some(k))?;
            self.emit(Insn::ToKey { dst: k, src: k });
            self.position = self.ast.expr(property.value).span.start;
            let v = self.method_closure(function, object, None)?;
            self.emit(Insn::SetFunctionName {
                func: v,
                key: k,
                prefix: NAME_PREFIX_NONE,
            });
            self.position = property.span.start;
            self.emit(Insn::DefineIndex {
                obj: object,
                key: k,
                src: v,
            });
        }
        Ok(())
    }

    /// A getter or setter of an object literal (§15.4.5
    /// `MethodDefinitionEvaluation`): the key, the function with the name
    /// `get key` or `set key` (§10.2.9 `SetFunctionName`; at run time for
    /// a computed key) and the accessor property.
    fn accessor_property(&mut self, object: Reg, property: swb_js_syntax::Property) -> CResult<()> {
        let getter = property.kind == PropertyKind::Getter;
        let k = self.temp()?;
        let computed = match property.key {
            AstKey::Computed(key) => {
                self.expr(key, Some(k))?;
                self.emit(Insn::ToKey { dst: k, src: k });
                true
            }
            key => {
                let text = self
                    .key_text(key)
                    .ok_or(Self::internal("an accessor key without a text"))?;
                let prefix = if getter { "get " } else { "set " };
                let mut name = String16::from(prefix);
                name.push_str16(text.as_str16());
                if let ExprKind::Function(function) = self.ast.expr(property.value).kind {
                    self.session.inferred_names.insert(function, name);
                }
                let index = self.string_const(text);
                self.emit(Insn::Const { dst: k, index });
                false
            }
        };
        let ExprKind::Function(function) = self.ast.expr(property.value).kind else {
            return Err(Self::internal("an accessor that is not a function"));
        };
        self.position = self.ast.expr(property.value).span.start;
        let v = self.method_closure(function, object, None)?;
        self.position = property.span.start;
        if computed {
            let prefix = if getter {
                NAME_PREFIX_GET
            } else {
                NAME_PREFIX_SET
            };
            self.emit(Insn::SetFunctionName {
                func: v,
                key: k,
                prefix,
            });
        }
        let insn = if getter {
            Insn::DefineGetter {
                obj: object,
                key: k,
                src: v,
            }
        } else {
            Insn::DefineSetter {
                obj: object,
                key: k,
                src: v,
            }
        };
        self.emit(insn);
        Ok(())
    }

    /// `IsAnonymousFunctionDefinition` (§8.4.3) for the function kinds that
    /// compile: a function expression without a name or an arrow function.
    pub(super) fn is_anonymous_function(&self, e: ExprId) -> bool {
        matches!(
            self.ast.expr(self.unparen(e)).kind,
            ExprKind::Function(function) if self.ast.function(function).name.is_none()
        )
    }

    /// The key text of a constant index expression that gets a property
    /// site: not an array index, which goes into the instruction of an
    /// element access (`o[0]`).
    pub(super) fn site_key(&self, index: ExprId) -> Option<String16> {
        if let ExprKind::Number(value) = self.ast.expr(self.unparen(index)).kind
            && matches!(Value::number(value), Value::Int(0..))
        {
            return None;
        }
        self.constant_key(index)
    }

    /// The key text of a constant index expression (`o["x"]`, `o[0]`).
    pub(super) fn constant_key(&self, index: ExprId) -> Option<String16> {
        match self.ast.expr(self.unparen(index)).kind {
            ExprKind::String(id) => Some(self.ast.string(id).clone()),
            ExprKind::Number(value) => Some(String16::from(number_to_string(value).as_str())),
            ExprKind::BigInt(digits) => super::bigint::key_text(self.ast.string(digits)),
            _ => None,
        }
    }
}

/// The key of a property assignment target.
pub(super) enum PropertyRef {
    Named(String16),
    Computed(ExprId),
    Private(Ident),
}

/// The truth value of a number (§7.1.2).
fn number_truthiness(value: f64) -> bool {
    !(value == 0.0 || value.is_nan())
}

/// A compiled property key: a site, a register, an operand of an element
/// access, or a private name (its class's private environment in `env` and
/// its index there).
#[derive(Clone, Copy)]
pub(super) enum KeyReg {
    Site(u32),
    Register(Reg),
    Element(Operand),
    Private { env: Reg, index: u32 },
}
