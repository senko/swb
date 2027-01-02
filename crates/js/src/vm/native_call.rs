//! The short way of a call of a native function (ADR 0026 section 21):
//! from the interpreter loop to the Rust function and back.
//!
//! The general form in `call.rs` has all cases (`new`, a function of
//! another realm, a callee that is no function) and is made of steps that
//! each pass on a result. Here is the frequent case in one function: a
//! plain call whose result goes to a register of the top frame, and the
//! function belongs to the realm of that frame. It finds the function
//! object once, and the result goes from where the function wrote it
//! directly to the register.
//!
//! [`Runtime::call_native_quick`] is for calls, [`Runtime::read_getter_quick`] and
//! [`Runtime::call_accessor_quick`] are for accessors. The loop and
//! `interp.rs` use them through [`Runtime::call_accessor`],
//! [`Runtime::call_getter`] and [`Runtime::set_named_quick`] at the end of the
//! file.

// The parts of the two functions must be a part of their machine code.
#![allow(clippy::inline_always)]

use crate::builtins::CALL;
use crate::bytecode::FunctionCode;
use crate::heap::Gc;
use crate::object::{Object, SetPlan, SiteCache};
use crate::runtime::Runtime;
use crate::value::Value;
use crate::vm::call::{CallSite, Step};
use crate::vm::fast_loop::QuickWrite;
use crate::vm::frames::{NativeCallee, QuickCall, QuickEntry};
use crate::vm::{NativeCall, NativeReturn, ReturnTo, VmError, VmResult};

/// What the short way did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeStep {
    /// The call; its result is in its place.
    Done,
    /// The call, which pushed a frame.
    Entered,
    /// Nothing: the general form does the call.
    General,
}

impl Runtime {
    /// The call `call` of the native function `callee`, which the caller
    /// found at its place, from the top frame: its leaf if that has the
    /// case, or the function itself. The result goes to the slot `dst` of
    /// the value stack, the register `call.ret`.
    #[inline(always)]
    pub(super) fn call_native_quick(
        &mut self,
        callee: NativeCallee,
        call: QuickCall,
        dst: usize,
    ) -> VmResult<NativeStep> {
        if callee.leaf != 0 && self.call_leaf(callee.leaf, call.window, call.argc, dst) {
            return Ok(NativeStep::Done);
        }
        self.call_native_function(callee, call, dst)
    }

    /// [`Runtime::call_native_quick`] of a function without a leaf for the
    /// case.
    #[inline(never)]
    fn call_native_function(
        &mut self,
        callee: NativeCallee,
        call: QuickCall,
        dst: usize,
    ) -> VmResult<NativeStep> {
        if callee.leaf == CALL {
            return self.call_through(call, dst);
        }
        self.run_native_quick(callee, call, dst)
    }

    /// A call of `Function.prototype.call` whose receiver is a script
    /// function or a native one: the call of the receiver with the window
    /// one slot higher ([`Runtime::invoke`] has the other cases), with the
    /// steps of the countdown that `Runtime::invoke_call` takes.
    fn call_through(&mut self, call: QuickCall, dst: usize) -> VmResult<NativeStep> {
        let countdown = self.vm.countdown.get();
        let steps = u32::try_from(call.argc).unwrap_or(u32::MAX);
        if steps == 0 || countdown <= steps.saturating_add(1) {
            return Ok(NativeStep::General);
        }
        let target = QuickCall {
            window: call.window + 1,
            argc: call.argc - 1,
            ..call
        };
        self.vm.countdown.set(countdown - steps);
        let step = match self.enter_call(target) {
            QuickEntry::Entered => NativeStep::Entered,
            QuickEntry::Native(callee) if callee.leaf != CALL => {
                if callee.leaf != 0 && self.call_leaf(callee.leaf, target.window, target.argc, dst)
                {
                    NativeStep::Done
                } else {
                    self.run_native_quick(callee, target, dst)?
                }
            }
            _ => NativeStep::General,
        };
        if step == NativeStep::General {
            self.vm.countdown.set(countdown);
        }
        Ok(step)
    }

    /// The call of the function `callee` itself, if it belongs to the realm
    /// of the top frame.
    #[inline(always)]
    fn run_native_quick(
        &mut self,
        callee: NativeCallee,
        call: QuickCall,
        dst: usize,
    ) -> VmResult<NativeStep> {
        let vm = &self.vm;
        let (Some(this), Some(frame)) =
            (vm.stack.get(call.window.wrapping_sub(1)), vm.frames.last())
        else {
            return Ok(NativeStep::General);
        };
        if callee.realm != frame.realm {
            return Ok(NativeStep::General);
        }
        self.run_native_to(callee, *this, call, Some(dst))
    }

    /// Runs `callee` with a handle scope open and puts its result into the
    /// slot `dst` of the value stack.
    #[inline(always)]
    fn run_native_to(
        &mut self,
        callee: NativeCallee,
        this: Value,
        call: QuickCall,
        dst: Option<usize>,
    ) -> VmResult<NativeStep> {
        let native = NativeCall {
            callee: callee.object,
            this,
            new_target: Value::Undefined,
            start: call.window,
            argc: call.argc,
            realm: callee.realm,
        };
        let depth = self.heap.open_native_scope();
        let result = (callee.func)(self, &native);
        let in_order = self.heap.close_native_scope(depth);
        match &result {
            Ok(NativeReturn::Value(value)) if in_order && !value.is_internal() => {
                if let Some(dst) = dst
                    && !self.vm.stack.put_in_parts(dst, value)
                {
                    return Err(VmError::invariant("a register outside the stack"));
                }
                // (A value has nothing to drop: no test for it.)
                std::mem::forget(result);
                Ok(NativeStep::Done)
            }
            _ => self.finish_native(result, in_order, call, dst),
        }
    }

    /// The end of [`Runtime::run_native_to`] for an error, or for a request
    /// of the function.
    #[inline(never)]
    fn finish_native(
        &mut self,
        result: VmResult<NativeReturn>,
        in_order: bool,
        call: QuickCall,
        dst: Option<usize>,
    ) -> VmResult<NativeStep> {
        let request = result?;
        if !in_order {
            return Err(VmError::invariant("handle scopes closed out of order"));
        }
        match self.native_request(request, CallSite::from(call))? {
            Step::Value(value) => {
                if let Some(slot) = dst.and_then(|dst| self.vm.stack.get_mut(dst)) {
                    *slot = value;
                }
                Ok(NativeStep::Done)
            }
            Step::Entered => Ok(NativeStep::Entered),
            Step::NotCallable => Err(VmError::invariant("a native function is callable")),
        }
    }

    /// The call of the accessor `callee` with `this` and the arguments
    /// `args` (at most one) from the top frame, whose registers end at
    /// `restore_top`.
    #[inline(always)]
    fn call_native_accessor(
        &mut self,
        callee: NativeCallee,
        (this, args): (Value, &[Value]),
        ret: ReturnTo,
        restore_top: usize,
    ) -> VmResult<NativeStep> {
        let Some(frame) = self.vm.frames.last() else {
            return Ok(NativeStep::General);
        };
        let dst = match ret {
            ReturnTo::Register(dst) => Some(frame.base as usize + usize::from(dst)),
            _ => None,
        };
        let same_realm = callee.realm == frame.realm;
        if callee.leaf != 0
            && let (Some(dst), []) = (dst, args)
            && self.call_getter_leaf(callee.leaf, this, dst)
        {
            self.vm.stack.truncate(restore_top);
            return Ok(NativeStep::Done);
        }
        let vm = &mut self.vm;
        if !same_realm || vm.stack.len() + 2 + args.len() > vm.stack_limit {
            return Ok(NativeStep::General);
        }
        // The window roots the function, `this` and the argument.
        let call = QuickCall {
            window: vm.stack.push_call(Value::Object(callee.object), this, args),
            argc: args.len(),
            ret,
            restore_top,
        };
        let step = self.run_native_to(callee, this, call, dst)?;
        if step == NativeStep::Done {
            self.vm.stack.truncate(restore_top);
        }
        Ok(step)
    }

    /// A read through `getter` into the register `dst` of the top frame.
    #[inline(always)]
    pub(super) fn read_getter_quick(
        &mut self,
        getter: Value,
        receiver: Value,
        dst: u16,
        restore_top: usize,
    ) -> VmResult<NativeStep> {
        let ret = ReturnTo::Register(dst);
        match self.enter_call_with((getter, receiver, &[]), ret, restore_top) {
            QuickEntry::Entered => Ok(NativeStep::Entered),
            QuickEntry::Native(callee) => {
                self.read_native_getter(callee, receiver, dst, restore_top)
            }
            QuickEntry::Other => Ok(NativeStep::General),
        }
    }

    /// [`Runtime::read_getter_quick`] of a native function.
    #[inline(never)]
    fn read_native_getter(
        &mut self,
        callee: NativeCallee,
        receiver: Value,
        dst: u16,
        restore_top: usize,
    ) -> VmResult<NativeStep> {
        let ret = ReturnTo::Register(dst);
        self.call_native_accessor(callee, (receiver, &[]), ret, restore_top)
    }

    /// The call of any accessor (a getter without arguments, a setter with
    /// the value) from the top frame.
    #[inline(never)]
    pub(super) fn call_accessor_quick(
        &mut self,
        call: (Value, Value, &[Value]),
        ret: ReturnTo,
        restore_top: usize,
    ) -> VmResult<NativeStep> {
        match self.enter_call_with(call, ret, restore_top) {
            QuickEntry::Entered => Ok(NativeStep::Entered),
            QuickEntry::Native(callee) => {
                self.call_native_accessor(callee, (call.1, call.2), ret, restore_top)
            }
            QuickEntry::Other => Ok(NativeStep::General),
        }
    }
}

// The quick paths of the interpreter loop for accessors and cached writes.
impl Runtime {
    /// Calls an accessor for the top frame, whose registers start at `base`
    /// and whose pc is saved. Returns whether a frame for it is on top now;
    /// else the result is in its register.
    pub(super) fn call_accessor(
        &mut self,
        code: &FunctionCode,
        base: usize,
        (callee, this, args): (Value, Value, &[Value]),
        ret: ReturnTo,
    ) -> VmResult<bool> {
        let restore_top = base + code.register_count as usize;
        match self.call_accessor_quick((callee, this, args), ret, restore_top)? {
            NativeStep::Done => return Ok(false),
            NativeStep::Entered => return Ok(true),
            NativeStep::General => {}
        }
        let window = self.push_window(callee, this, args)?;
        let site = CallSite {
            window,
            argc: args.len(),
            ret,
            restore_top,
            construct: false,
            new_target: None,
        };
        match self.invoke(site)? {
            Step::Value(value) => {
                self.vm.stack.truncate(restore_top);
                if let ReturnTo::Register(register) = ret {
                    let slot = self.vm.stack.get_mut(base + usize::from(register));
                    *slot.ok_or(VmError::invariant("a register outside the stack"))? = value;
                }
                Ok(false)
            }
            Step::Entered => Ok(true),
            Step::NotCallable => Err(VmError::invariant("an accessor that is not callable")),
        }
    }

    /// Reads a property with a getter for the top frame, as
    /// [`Runtime::call_accessor`].
    #[inline(never)]
    pub(super) fn call_getter(
        &mut self,
        code: &FunctionCode,
        base: usize,
        (getter, receiver): (Value, Value),
        dst: u16,
    ) -> VmResult<bool> {
        self.call_accessor(code, base, (getter, receiver, &[]), ReturnTo::Register(dst))
    }

    /// The write of a named property through a cache entry that adds the
    /// property, writes to the target of a `WindowProxy` or has a setter
    /// with the common kind of call. The frame record has the position after
    /// the instruction.
    #[inline(never)]
    pub(super) fn set_named_quick(
        &mut self,
        code: &FunctionCode,
        object: Gc<Object>,
        entry: SiteCache,
        value: Value,
    ) -> VmResult<QuickWrite> {
        let done = match self.heap.cached_set(object, entry) {
            Ok(Some(SetPlan::Setter(setter))) => {
                let base = self.vm.frames.last().map_or(0, |frame| frame.base as usize);
                let restore_top = base + code.register_count as usize;
                let call = (setter, object.into(), &[value][..]);
                match self.call_accessor_quick(call, ReturnTo::Discard, restore_top)? {
                    NativeStep::Done => return Ok(QuickWrite::Done),
                    NativeStep::Entered => return Ok(QuickWrite::Entered),
                    NativeStep::General => false,
                }
            }
            Ok(Some(SetPlan::Add)) => match entry {
                SiteCache::Add { to, .. } => {
                    self.heap
                        .add_by_transition(object, to, value, Value::Undefined, &self.vm)?
                }
                _ => false,
            },
            Ok(Some(SetPlan::TargetSlot { target, slot })) => {
                self.heap.write_target_slot(target, slot, value)?
            }
            _ => false,
        };
        Ok(if done {
            QuickWrite::Done
        } else {
            QuickWrite::No
        })
    }
}
