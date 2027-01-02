//! The stack of frame records ([`FrameStack`]) and the short way of a call
//! and of a return (ADR 0026 section 19).
//!
//! A call of a script function is the most frequent thing that an
//! interpreter does after the access of a property, so the common case
//! has a path of its own, without an effect until it is sure that nothing
//! can fail: [`Runtime::enter_quick`] and [`Runtime::leave_quick`]. Each
//! other case (a stub, a class constructor, arguments to keep, a limit, the
//! time check) is left to the general form in `call.rs`, which also makes
//! the errors.
//!
//! The records are written in place, field by field: a record that is
//! built elsewhere and moved costs a processor more than its bytes, since
//! a wide load of bytes that several small stores just wrote has to wait
//! for all of them. A return leaves the record where it is, with its
//! reference to the code. The next call at the same depth is often a call
//! of the same function, and then the reference count stays untouched.

// The two functions are parts of the interpreter loop's machine code.
#![allow(clippy::inline_always)]

use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crate::bytecode::{FunctionCode, ThisMode};
use crate::heap::{Gc, Generic};
use crate::object::{Object, ObjectKind};
use crate::runtime::Runtime;
use crate::value::Value;
use crate::vm::{Frame, NativeFn, ReturnTo};

/// The frame records, innermost last: a slice of the records in use
/// (`Deref`). The records above them are free: a call writes them again.
///
/// A free record holds no extra arguments (it keeps the memory of a few,
/// [`KEPT_ARGUMENTS`]); its handles are stale and nobody reads them. It can
/// keep the code of a function alive: [`FrameStack::release_free`].
#[derive(Default)]
pub(crate) struct FrameStack {
    records: Vec<Frame>,
    /// The number of records in use, at most `records.len()`.
    depth: usize,
}

/// The most extra arguments whose memory a free record keeps for the next
/// call.
const KEPT_ARGUMENTS: usize = 8;

impl Deref for FrameStack {
    type Target = [Frame];

    #[inline]
    fn deref(&self) -> &[Frame] {
        self.records.get(..self.depth).unwrap_or_default()
    }
}

impl DerefMut for FrameStack {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Frame] {
        self.records.get_mut(..self.depth).unwrap_or_default()
    }
}

impl FrameStack {
    /// The number of frames.
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.depth
    }

    /// The innermost frame.
    #[inline(always)]
    pub(crate) fn last(&self) -> Option<&Frame> {
        self.records.get(self.depth.wrapping_sub(1))
    }

    /// The innermost frame, for writing.
    #[inline(always)]
    pub(crate) fn last_mut(&mut self) -> Option<&mut Frame> {
        self.records.get_mut(self.depth.wrapping_sub(1))
    }

    /// Adds a frame. Inlined, so that the record is written field by field
    /// and never exists elsewhere.
    #[inline(always)]
    pub(crate) fn push(&mut self, frame: Frame) {
        let Some(record) = self.records.get_mut(self.depth) else {
            self.records.push(frame);
            self.depth += 1;
            return;
        };
        let Frame {
            function,
            code,
            compiled,
            pc,
            base,
            restore_top,
            this,
            new_target,
            argc,
            extra_args,
            ret,
            construct,
            generator,
            realm,
        } = frame;
        record.function = function;
        record.code = code;
        record.compiled = compiled;
        record.pc = pc;
        record.base = base;
        record.restore_top = restore_top;
        record.this = this;
        record.new_target = new_target;
        record.argc = argc;
        if extra_args.capacity() != 0 {
            record.extra_args = extra_args;
        }
        record.ret = ret;
        record.construct = construct;
        record.generator = generator;
        record.realm = realm;
        self.depth += 1;
    }

    /// Removes the innermost frame.
    pub(crate) fn pop(&mut self) -> Option<Frame> {
        self.release_free();
        let frame = self.records.pop();
        self.depth = self.records.len();
        frame
    }

    /// Removes the innermost frame without a move of its record.
    #[inline]
    pub(crate) fn drop_last(&mut self) {
        if let Some(frame) = self.last_mut() {
            if frame.extra_args.capacity() > KEPT_ARGUMENTS {
                frame.extra_args = Vec::new();
            }
            frame.extra_args.clear();
            self.depth -= 1;
        }
    }

    /// Drops the free records, which can be the last owners of the code of
    /// functions that are gone.
    pub(crate) fn release_free(&mut self) {
        self.records.truncate(self.depth);
    }

    /// The next free record, for a call of a function with the code
    /// `compiled`.
    #[inline(always)]
    fn free_record(
        &mut self,
        compiled: &Rc<FunctionCode>,
        code: Gc<Generic>,
    ) -> Option<&mut Frame> {
        if self.depth >= self.records.len() {
            self.grow(compiled, code);
        }
        self.records.get_mut(self.depth)
    }

    /// Adds a free record (the first call at this depth).
    #[cold]
    #[inline(never)]
    fn grow(&mut self, compiled: &Rc<FunctionCode>, code: Gc<Generic>) {
        self.records.push(Frame {
            function: None,
            code,
            compiled: Rc::clone(compiled),
            pc: 0,
            base: 0,
            restore_top: 0,
            this: Value::Undefined,
            new_target: Value::Undefined,
            argc: 0,
            extra_args: Vec::new(),
            ret: ReturnTo::Discard,
            construct: false,
            generator: None,
            realm: 0,
        });
    }
}

/// A call for [`Runtime::enter_quick`], as in [`crate::vm::call::CallSite`].
#[derive(Clone, Copy)]
pub(crate) struct QuickCall {
    /// The index of the first argument in the value stack (the callee is
    /// at `window - 2`, `this` at `window - 1`).
    pub(crate) window: usize,
    /// The number of arguments.
    pub(crate) argc: usize,
    /// Where the result goes.
    pub(crate) ret: ReturnTo,
    /// The length of the value stack after the return.
    pub(crate) restore_top: usize,
}

/// What [`Runtime::enter_call`] did.
pub(crate) enum QuickEntry {
    /// The frame of the script function is on top.
    Entered,
    /// Nothing: the callee is this native function.
    Native(NativeCallee),
    /// Nothing: another callee, or not the common case.
    Other,
}

/// A native function object, as its callers need it.
#[derive(Clone, Copy)]
pub(crate) struct NativeCallee {
    pub(crate) object: Gc<Object>,
    /// The fields of [`crate::vm::function::NativeFunction`].
    pub(crate) func: NativeFn,
    pub(crate) realm: u32,
    pub(crate) leaf: u8,
}

impl Runtime {
    /// Pushes the frame of a call of a script function (§10.2.1
    /// `[[Call]]`), if it is the common case; false without an effect if
    /// not. A function entry is a step of the time countdown.
    #[inline(always)]
    pub(crate) fn enter_quick(&mut self, call: QuickCall) -> bool {
        matches!(self.enter_call(call), QuickEntry::Entered)
    }

    /// [`Runtime::enter_quick`], which also gives the native function if the
    /// callee is one: the caller does not look for it a second time.
    #[inline(always)]
    pub(crate) fn enter_call(&mut self, call: QuickCall) -> QuickEntry {
        let Runtime { heap, vm, .. } = self;
        let window = call.window;
        let Some([Value::Object(function), this]) = vm.stack.get(window.wrapping_sub(2)..window)
        else {
            return QuickEntry::Other;
        };
        let function = *function;
        let Ok(object) = heap.object(function) else {
            return QuickEntry::Other;
        };
        let closure = match &object.kind {
            ObjectKind::Function(closure) => closure,
            ObjectKind::Native(native) => {
                return QuickEntry::Native(NativeCallee {
                    object: function,
                    func: native.func,
                    realm: native.realm,
                    leaf: native.leaf,
                });
            }
            _ => return QuickEntry::Other,
        };
        let compiled = &*closure.compiled;
        let params = compiled.param_count as usize;
        if !compiled.entry.is_quick(call.argc <= params) {
            return QuickEntry::Other;
        }
        let top = window + compiled.register_count as usize;
        let countdown = vm.countdown.get();
        if countdown <= 1 || vm.frames.len() >= vm.frame_limit || top > vm.stack_limit {
            return QuickEntry::Other;
        }
        let Some(frame) = vm.frames.free_record(&closure.compiled, closure.code) else {
            return QuickEntry::Other;
        };
        // The record is free, so a return of false after this is no effect.
        // `Runtime::enter_function` (`call.rs`) binds `this` in the general
        // entry.
        frame.this = match (closure.this_mode, this) {
            (ThisMode::Lexical, _) => Value::Undefined,
            // §10.2.1.2: an object stays, `undefined` and `null` become the
            // global this value of the function's realm.
            (ThisMode::Strict, this) | (ThisMode::Global, this @ Value::Object(_)) => *this,
            (ThisMode::Global, Value::Undefined | Value::Null) => {
                match vm.realms.get(closure.realm as usize) {
                    Some(realm) => Value::Object(realm.global_this),
                    None => return QuickEntry::Other,
                }
            }
            (ThisMode::Global, _) => return QuickEntry::Other,
        };
        frame.function = Some(function);
        frame.code = closure.code;
        if !Rc::ptr_eq(&frame.compiled, &closure.compiled) {
            frame.compiled = Rc::clone(&closure.compiled);
        }
        frame.pc = 0;
        frame.base = window as u32;
        frame.restore_top = call.restore_top as u32;
        frame.new_target = Value::Undefined;
        frame.argc = call.argc as u32;
        frame.ret = call.ret;
        frame.construct = false;
        frame.generator = None;
        frame.realm = closure.realm;
        vm.frames.depth += 1;
        vm.countdown.set(countdown.wrapping_sub(1));
        vm.stack.clear_from(window + call.argc.min(params), top);
        QuickEntry::Entered
    }

    /// [`Runtime::enter_call`] of a function that is not on the value
    /// stack (an accessor, the target of a bound function), from the top
    /// frame: puts the window on top of the stack. Without an effect if it
    /// is not the common case.
    #[inline(always)]
    pub(crate) fn enter_call_with(
        &mut self,
        call: (Value, Value, &[Value]),
        ret: ReturnTo,
        restore_top: usize,
    ) -> QuickEntry {
        let Value::Object(function) = call.0 else {
            return QuickEntry::Other;
        };
        let Ok(object) = self.heap.object(function) else {
            return QuickEntry::Other;
        };
        match &object.kind {
            ObjectKind::Function(_) => {}
            ObjectKind::Native(native) => {
                return QuickEntry::Native(NativeCallee {
                    object: function,
                    func: native.func,
                    realm: native.realm,
                    leaf: native.leaf,
                });
            }
            _ => return QuickEntry::Other,
        }
        if self.enter_with(call, ret, restore_top) {
            QuickEntry::Entered
        } else {
            QuickEntry::Other
        }
    }

    /// [`Runtime::enter_call_with`] of a closure.
    #[inline(never)]
    fn enter_with(
        &mut self,
        (callee, this, args): (Value, Value, &[Value]),
        ret: ReturnTo,
        restore_top: usize,
    ) -> bool {
        let top = self.vm.stack.len();
        if top + 2 + args.len() > self.vm.stack_limit {
            return false;
        }
        let window = self.vm.stack.push_call(callee, this, args);
        let entered = self.enter_quick(QuickCall {
            window,
            argc: args.len(),
            ret,
            restore_top,
        });
        if !entered {
            self.vm.stack.truncate(top);
        }
        entered
    }

    /// Removes the top frame after a `return`, if it is the frame of a
    /// plain call whose result goes to a register of the caller or nowhere:
    /// gives the place. `None` without an effect if not.
    #[inline(always)]
    pub(crate) fn leave_quick(&mut self) -> Option<ReturnTo> {
        let vm = &mut self.vm;
        let frame = vm.frames.last()?;
        let ret = frame.ret;
        if !matches!(ret, ReturnTo::Register(_) | ReturnTo::Discard)
            || frame.construct
            || frame.generator.is_some()
            || !frame.extra_args.is_empty()
        {
            return None;
        }
        let top = frame.restore_top as usize;
        vm.frames.depth -= 1;
        vm.stack.set_top(top);
        Some(ret)
    }
}
