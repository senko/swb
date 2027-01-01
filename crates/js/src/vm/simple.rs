//! Instructions between the loop (`fast_loop.rs`) and the general form
//! (`interp.rs`): each does one piece of work that is too long for the
//! loop's machine code, and needs neither a jump nor another frame. They
//! are frequent (cells, closures, literals, the steps of the built-in
//! iterators), and the call of [`Runtime::run_simple`] costs less than
//! that of [`Runtime::run_instruction`] with its large stack frame.

use std::rc::Rc;

use crate::builtins::builtin_iterator_next_value;
use crate::bytecode::{
    ARRAY_PATTERN, COMPLETION_THROW, Constant, FunctionCode, HINT_PATTERN, Insn,
};
use crate::object::SiteCache;
use crate::runtime::Runtime;
use crate::string::PropertyKey;
use crate::value::Value;
use crate::vm::{Intrinsic, VmError, VmResult};

impl Runtime {
    /// Runs one instruction of the top frame, whose pc is saved and whose
    /// registers start at `base`. False if it is none of these
    /// instructions or not one of their cases here; then it has had no
    /// effect.
    #[allow(clippy::too_many_lines)] // One `match`, like the loop.
    #[inline(never)]
    pub(super) fn run_simple(
        &mut self,
        insn: &Insn,
        code: &Rc<FunctionCode>,
        base: usize,
    ) -> VmResult<bool> {
        macro_rules! get {
            ($r:expr) => {
                match self.vm.stack.get(base + usize::from($r)) {
                    Some(&value) => value,
                    None => return Err(VmError::invariant("a register outside the stack")),
                }
            };
        }
        macro_rules! put {
            ($r:expr, $v:expr) => {{
                let value = $v;
                match self.vm.stack.get_mut(base + usize::from($r)) {
                    Some(slot) => *slot = value,
                    None => return Err(VmError::invariant("a register outside the stack")),
                }
            }};
        }
        match *insn {
            Insn::NewCell { dst, empty } => {
                let initial = if empty {
                    Value::Empty
                } else {
                    Value::Undefined
                };
                let cell = self.heap.alloc_cell(initial)?;
                put!(dst, Value::Cell(cell));
            }
            Insn::MakeCell { reg } => {
                let value = get!(reg);
                let cell = self.heap.alloc_cell(value)?;
                put!(reg, Value::Cell(cell));
            }
            Insn::Closure { dst, index } => {
                let Some(Constant::Function(handle, compiled)) = code.constants.get(index as usize)
                else {
                    return Err(VmError::invariant(
                        "a closure of a constant that is not code",
                    ));
                };
                let captures = self.collect_captures(base, compiled)?;
                let realm = self.current_realm();
                let scope = self.heap.open_scope();
                let function = self.new_closure(*handle, compiled, captures, realm)?;
                put!(dst, Value::Object(function));
                self.heap.close_scope(scope)?;
            }
            Insn::NewLiteral { dst, count, site } => {
                let realm = self.current_realm();
                let proto = self.intrinsic(realm, Intrinsic::ObjectPrototype)?;
                let shape = match code.cache(site) {
                    SiteCache::Literal {
                        proto: cached,
                        shape,
                    } if cached == proto && self.heap.shape_alive(shape) => shape,
                    _ => self.literal_shape_miss(code, site, count, proto)?,
                };
                let object = self.new_literal_object(shape, count)?;
                put!(dst, Value::Object(object));
            }
            Insn::NewArray { dst } => {
                let realm = self.current_realm();
                let proto = self.intrinsic(realm, Intrinsic::ArrayPrototype)?;
                let array = self.heap.new_array(Some(proto), 0)?;
                put!(dst, Value::Object(array));
            }
            Insn::Push { array, src } => {
                let Value::Object(object) = get!(array) else {
                    return Err(VmError::invariant("an array literal that is not an object"));
                };
                let value = get!(src);
                // The dense builder appends to an array without holes.
                if !value.is_internal() && self.heap.push_element(object, value)? {
                    return Ok(true);
                }
                let (length, _) = self.heap.array_length(object)?;
                self.heap.create_data_property(
                    object,
                    PropertyKey::Index(length),
                    value,
                    &self.vm,
                )?;
            }
            Insn::GetIterator { dst, src, hint } => {
                let value = get!(src);
                if hint & HINT_PATTERN == 0 || !self.plain_array_pattern(value) {
                    return Ok(false);
                }
                // The record steps the array itself.
                put!(dst, value);
                put!(dst.saturating_add(1), Value::Undefined);
                put!(dst.saturating_add(2), Value::Int(ARRAY_PATTERN));
            }
            Insn::IteratorCall { dst, rec } => {
                let state = rec.saturating_add(2);
                let step = match get!(state) {
                    Value::Bool(true) => return Ok(true),
                    Value::Int(n) if n >= ARRAY_PATTERN => {
                        let Value::Object(array) = get!(rec) else {
                            return Err(VmError::invariant("a pattern record without its array"));
                        };
                        // A failed step leaves the record done.
                        put!(state, Value::Bool(true));
                        let step =
                            self.with_scope(|rt| rt.array_pattern_step(array, n - ARRAY_PATTERN))?;
                        step.map(|value| (value, n.checked_add(1).map(Value::Int)))
                    }
                    _ => {
                        let (iterator, next) = (get!(rec), get!(rec.saturating_add(1)));
                        let Some(builtin) = self.builtin_step(iterator, next) else {
                            return Ok(false);
                        };
                        put!(state, Value::Bool(true));
                        let step =
                            self.with_scope(|rt| builtin_iterator_next_value(rt, builtin))?;
                        step.map(|value| (value, Some(Value::Bool(false))))
                    }
                };
                if let Some((value, next)) = step {
                    put!(dst, value);
                    if let Some(next) = next {
                        put!(state, next);
                    }
                }
            }
            Insn::IteratorClose { rec, kind } => {
                let state = rec.saturating_add(2);
                match get!(state) {
                    Value::Bool(false) => return Ok(false),
                    Value::Int(n) if n >= ARRAY_PATTERN => {
                        put!(state, Value::Bool(true));
                        let throw = matches!(get!(kind), Value::Int(COMPLETION_THROW));
                        let Value::Object(array) = get!(rec) else {
                            return Err(VmError::invariant("a pattern record without its array"));
                        };
                        self.with_scope(|rt| {
                            rt.close_array_pattern(array, n - ARRAY_PATTERN, throw)
                        })?;
                    }
                    _ => {}
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
