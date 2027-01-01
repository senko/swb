//! The interpreter loop (ADR 0026 sections 4 and 5): the frequent cases of
//! the frequent instructions.
//!
//! [`Runtime::execute`] runs the instructions of the top frame and of the
//! frames that they push, until the entry frame returns. Its arms hold
//! only what ends without an error and without a call of script code:
//! numbers, inline-cache hits, elements of dense and typed arrays, jumps.
//! Calls, getters and returns are here too, because they are frequent.
//! When an arm does not finish its instruction, it must not have had an
//! effect: the loop then gives the same instruction to
//! [`Runtime::run_instruction`] (`interp.rs`), which has all its cases.
//! So this file can leave out every case that is rare. Some frequent
//! instructions are too long for the loop: [`Runtime::run_simple`]
//! (`simple.rs`) runs them. The split keeps the frame of the
//! machine code of the loop small, and the values that every instruction
//! needs stay in processor registers.
//!
//! The locals of the loop:
//!
//! - `rest`: the instructions from the next one on. The fetch is one
//!   check and one step of an iterator, which is two pointers: only one of
//!   them changes (the length of a slice would be a second value that each
//!   instruction writes). The pc is the length of the code minus the length
//!   of `rest`. An arm writes it to the frame record before an operation
//!   that can fail, call or read it.
//! - `window`: the registers of the frame, a slice to the end of the value
//!   stack. It borrows the stack: after each operation that can change
//!   the stack (`&mut self`), `refresh!` or `reload!` takes it again. The
//!   borrow checker finds a place that forgets this.
//! - `code`: the code of the frame.

// The helpers must be a part of the loop's machine code: a call would
// cost more than the instruction.
#![allow(clippy::inline_always)]

use std::rc::Rc;

use crate::bytecode::{ARRAY_PATTERN, Constant, FunctionCode, Insn};
use crate::heap::Heap;
use crate::object::{GetResult, SiteCache};
use crate::runtime::Runtime;
use crate::value::Value;
use crate::vm::call::{CallSite, Step};
use crate::vm::frames::{QuickCall, QuickEntry};
use crate::vm::inline_cache::{method_value, shared_value};
use crate::vm::native_call::NativeStep;
use crate::vm::{ReturnTo, VmError, VmResult};

/// Where the loop continues after [`Runtime::run_instruction`].
pub(super) enum Flow {
    /// At this position of the same frame.
    Next(usize),
    /// In the top frame, which changed: at its saved position.
    Frame,
    /// Nowhere: the entry frame returned this value to the host.
    Done(Value),
}

/// What [`Runtime::set_named_quick`] did.
pub(super) enum QuickWrite {
    /// The write.
    Done,
    /// The call of a setter: the loop continues in its frame.
    Entered,
    /// Nothing: the general form does the write.
    No,
}

/// The instructions of a function from the position `pc` on.
#[inline(always)]
fn instructions(code: &FunctionCode, pc: usize) -> std::slice::Iter<'_, Insn> {
    code.insns.get(pc..).unwrap_or_default().iter()
}

/// The Number that a value is.
#[inline(always)]
fn number(value: &Value) -> Option<f64> {
    match *value {
        Value::Double(double) => Some(double),
        Value::Int(int) => Some(f64::from(int)),
        _ => None,
    }
}

impl Runtime {
    /// Runs the top frame and the frames above it until it returns;
    /// returns its result. An error leaves the frames as they are, with
    /// their positions ([`Runtime::run_frames`] handles it).
    #[allow(clippy::too_many_lines)]
    #[inline(never)]
    pub(super) fn execute(&mut self) -> VmResult<Value> {
        let frame = self
            .vm
            .frames
            .last()
            .ok_or(VmError::invariant("no frame"))?;
        let mut code = Rc::clone(&frame.compiled);
        // The code of the frame that ran before: a loop that calls one
        // function changes between two codes, and the exchange leaves their
        // reference counts alone.
        let mut other = Rc::clone(&code);
        // The instructions from the next one on.
        let mut rest = instructions(&code, frame.pc as usize);
        let base = frame.base as usize;
        let mut window: &mut [Value] = self.vm.stack.window_mut(base);

        macro_rules! reg {
            ($r:expr) => {
                window.get(usize::from($r))
            };
        }
        // The value of an operand: a register or a constant.
        macro_rules! operand {
            ($operand:expr) => {
                if $operand.is_constant() {
                    match code.constants.get($operand.place()) {
                        Some(Constant::Value(value)) => Some(value),
                        _ => None,
                    }
                } else {
                    window.get($operand.place())
                }
            };
        }
        macro_rules! set {
            ($r:expr, $v:expr) => {
                if let Some(slot) = window.get_mut(usize::from($r)) {
                    *slot = $v;
                    continue;
                }
            };
        }
        macro_rules! refresh {
            () => {{
                let base = self.vm.frames.last().map_or(0, |frame| frame.base as usize);
                window = self.vm.stack.window_mut(base);
            }};
        }
        macro_rules! reload {
            () => {{
                let Some(frame) = self.vm.frames.last() else {
                    return Err(VmError::invariant("no frame"));
                };
                if !Rc::ptr_eq(&code, &frame.compiled) {
                    std::mem::swap(&mut code, &mut other);
                    if !Rc::ptr_eq(&code, &frame.compiled) {
                        code = Rc::clone(&frame.compiled);
                    }
                }
                rest = instructions(&code, frame.pc as usize);
                let base = frame.base as usize;
                window = self.vm.stack.window_mut(base);
            }};
        }
        macro_rules! pc {
            () => {
                code.insns.len() - rest.as_slice().len()
            };
        }
        macro_rules! jump {
            ($offset:expr) => {{
                let offset: i32 = $offset;
                if offset > 0 {
                    rest = rest
                        .as_slice()
                        .get(offset as usize - 1..)
                        .unwrap_or_default()
                        .iter();
                    continue;
                }
                let countdown = self.vm.countdown.get();
                if countdown != 1 && !self.heap.gc_due() {
                    self.vm.countdown.set(countdown.wrapping_sub(1));
                    let target = pc!().wrapping_add_signed(offset as isize).wrapping_sub(1);
                    rest = instructions(&code, target);
                    continue;
                }
            }};
        }
        macro_rules! arith {
            ($dst:expr, $a:expr, $b:expr, $int:expr, $double:expr) => {{
                if let (Some(x), Some(y)) = (reg!($a), operand!($b)) {
                    match (x, y) {
                        (&Value::Int(x), &Value::Int(y)) => set!($dst, $int(x, y)),
                        (&Value::Double(x), &Value::Double(y)) => set!($dst, $double(x, y)),
                        (&Value::Int(x), &Value::Double(y)) => set!($dst, $double(f64::from(x), y)),
                        (&Value::Double(x), &Value::Int(y)) => set!($dst, $double(x, f64::from(y))),
                        _ => {}
                    }
                }
            }};
        }
        macro_rules! bits {
            ($dst:expr, $a:expr, $b:expr, $int:expr) => {{
                if let (Some(x), Some(y)) = (reg!($a), operand!($b))
                    && let (Some(x), Some(y)) = (int32(x), int32(y))
                {
                    set!($dst, $int(x, y));
                }
            }};
        }
        macro_rules! compare {
            ($a:expr, $b:expr, $int:expr, $double:expr) => {
                match (reg!($a), operand!($b)) {
                    (Some(&Value::Int(x)), Some(&Value::Int(y))) => Some($int(&x, &y)),
                    (Some(x), Some(y)) => match (number(x), number(y)) {
                        (Some(x), Some(y)) => Some($double(&x, &y)),
                        _ => None,
                    },
                    _ => None,
                }
            };
        }
        macro_rules! compare_set {
            ($dst:expr, $a:expr, $b:expr, $int:expr, $double:expr) => {
                if let Some(result) = compare!($a, $b, $int, $double) {
                    set!($dst, Value::Bool(result));
                }
            };
        }
        macro_rules! compare_jump {
            ($when:expr, $a:expr, $b:expr, $offset:expr, $int:expr, $double:expr) => {
                match compare!($a, $b, $int, $double) {
                    Some(result) if result != $when => continue,
                    Some(_) => jump!($offset),
                    None => {}
                }
            };
        }
        macro_rules! equal {
            ($a:expr, $b:expr, $equal:ident) => {
                match (reg!($a), operand!($b)) {
                    (Some(x), Some(y)) => $equal(&self.heap, x, y),
                    _ => None,
                }
            };
        }
        macro_rules! truthy {
            ($r:expr) => {
                match reg!($r) {
                    Some(&Value::Bool(b)) => Some(b),
                    Some(Value::Undefined | Value::Null) => Some(false),
                    Some(&Value::Int(i)) => Some(i != 0),
                    Some(Value::Object(_)) if !self.heap.html_dda => Some(true),
                    Some(&Value::Double(d)) => Some(!(d == 0.0 || d.is_nan())),
                    Some(&Value::String(s)) => self.heap.string(s).ok().map(|s| !s.is_empty()),
                    _ => None,
                }
            };
        }

        // An instruction of `run_simple`.
        macro_rules! simple {
            ($insn:expr) => {{
                let pc = pc!() as u32;
                let Some(frame) = self.vm.frames.last_mut() else {
                    return Err(VmError::invariant("no frame"));
                };
                frame.pc = pc;
                let base = frame.base as usize;
                let done = self.run_simple($insn, &code, base)?;
                refresh!();
                if done {
                    continue;
                }
            }};
        }

        loop {
            let Some(insn) = rest.next() else {
                return Err(VmError::invariant("the pc is outside the code"));
            };
            match *insn {
                Insn::Undefined { dst } => set!(dst, Value::Undefined),
                Insn::Null { dst } => set!(dst, Value::Null),
                Insn::Bool { dst, value } => set!(dst, Value::Bool(value)),
                Insn::Int { dst, value } => set!(dst, Value::Int(value)),
                Insn::Const { dst, index } => {
                    if let Some(Constant::Value(value)) = code.constants.get(index as usize) {
                        set!(dst, *value);
                    }
                }
                Insn::Move { dst, src } => {
                    if let Some(&value) = reg!(src) {
                        set!(dst, value);
                    }
                }
                Insn::CheckTdz { src, .. } => {
                    if let Some(value) = reg!(src)
                        && !value.is_empty()
                    {
                        continue;
                    }
                }
                Insn::LoadCell { dst, cell } => {
                    if let Some(&Value::Cell(cell)) = reg!(cell)
                        && let Ok(cell) = self.heap.cell(cell)
                    {
                        set!(dst, cell.value);
                    }
                }
                Insn::StoreCell { cell, src } => {
                    if let (Some(&Value::Cell(cell)), Some(&value)) = (reg!(cell), reg!(src))
                        && let Ok(cell) = self.heap.cell_mut(cell)
                    {
                        cell.value = value;
                        continue;
                    }
                }
                Insn::LoadCapture { dst, index } => {
                    if let Some(frame) = self.vm.frames.last()
                        && let Some(cell) = self.heap.captured(frame.function, index)
                        && let Ok(cell) = self.heap.cell(cell)
                    {
                        set!(dst, cell.value);
                    }
                }
                Insn::StoreCapture { src, index } => {
                    if let Some(frame) = self.vm.frames.last()
                        && let Some(&value) = reg!(src)
                        && let Some(cell) = self.heap.captured(frame.function, index)
                        && let Ok(cell) = self.heap.cell_mut(cell)
                    {
                        cell.value = value;
                        continue;
                    }
                }
                Insn::This { dst } => {
                    if let Some(frame) = self.vm.frames.last() {
                        if let Value::Object(this) = frame.this {
                            set!(dst, Value::Object(this));
                        }
                        set!(dst, frame.this);
                    }
                }
                Insn::GetGlobal { dst, site } => {
                    if let Some(value) = self.cached_global_value(code.cache(site)) {
                        refresh!();
                        set!(dst, value);
                    }
                }
                Insn::GetNamed { dst, obj, site } => match reg!(obj) {
                    Some(&Value::Object(object)) => {
                        let entry = code.cache(site);
                        if let Ok(Some(value)) = self.heap.cached_own_value(object, entry) {
                            set!(dst, value);
                        } else {
                            match self.heap.cached_get(object, entry) {
                                Ok(Some(GetResult::Value(value))) => set!(dst, value),
                                Ok(Some(GetResult::CallGetter { getter, receiver })) => {
                                    let pc = pc!() as u32;
                                    let Some(frame) = self.vm.frames.last_mut() else {
                                        return Err(VmError::invariant("no frame"));
                                    };
                                    frame.pc = pc;
                                    let base = frame.base as usize;
                                    let top = base + code.register_count as usize;
                                    match self.read_getter_quick(getter, receiver, dst, top)? {
                                        NativeStep::Done => {
                                            refresh!();
                                            continue;
                                        }
                                        NativeStep::Entered => {
                                            reload!();
                                            continue;
                                        }
                                        NativeStep::General => {}
                                    }
                                    if self.call_getter(&code, base, (getter, receiver), dst)? {
                                        reload!();
                                    } else {
                                        refresh!();
                                    }
                                    continue;
                                }
                                Ok(None) => {
                                    if let Some(value) =
                                        shared_value(&self.heap, &code, site, object)
                                    {
                                        set!(dst, value);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(&target) => {
                        let entry = code.cache(site);
                        if let (SiteCache::StringLength, Value::String(string)) = (entry, target)
                            && let Ok(string) = self.heap.string(string)
                            && let Ok(length) = i32::try_from(string.len())
                        {
                            set!(dst, Value::Int(length));
                        }
                        let value = self.cached_primitive_value(target, entry);
                        refresh!();
                        if let Ok(Some(value)) = value {
                            set!(dst, value);
                        }
                    }
                    None => {}
                },
                Insn::GetMethod { dst, obj, site } => {
                    let Some(&target) = reg!(obj) else {
                        return Err(VmError::invariant("a register outside the frame"));
                    };
                    let value = if let Value::Object(object) = target {
                        // (Two reads of the entry: the first needs no copy
                        // of it.)
                        match self.heap.cached_proto_value(object, code.cache(site)) {
                            Some(value) => Some(value),
                            None => method_value(&self.heap, &code, site, object),
                        }
                    } else {
                        let value = self.cached_primitive_value(target, code.cache(site));
                        refresh!();
                        value.ok().flatten()
                    };
                    let pair = usize::from(dst)..usize::from(dst) + 2;
                    if let Some(value) = value
                        && let Some([callee, this]) = window.get_mut(pair)
                    {
                        *callee = value;
                        *this = target;
                        continue;
                    }
                }
                Insn::SetNamed { obj, src, site } => {
                    if let (Some(&Value::Object(object)), Some(&value)) = (reg!(obj), reg!(src)) {
                        let entry = code.cache(site);
                        if let Ok(true) = self.heap.cached_own_write(object, entry, value) {
                            continue;
                        }
                        // The entries without a quick form.
                        if !matches!(
                            entry,
                            SiteCache::Empty | SiteCache::Own { .. } | SiteCache::Proxy
                        ) {
                            let pc = pc!() as u32;
                            if let Some(frame) = self.vm.frames.last_mut() {
                                frame.pc = pc;
                            }
                            match self.set_named_quick(&code, object, entry, value)? {
                                QuickWrite::Done => {
                                    refresh!();
                                    continue;
                                }
                                QuickWrite::Entered => {
                                    reload!();
                                    continue;
                                }
                                QuickWrite::No => {}
                            }
                        }
                        let pc = pc!() as u32;
                        if let Some(frame) = self.vm.frames.last_mut() {
                            frame.pc = pc;
                        }
                        let written = self.shared_write(&code, site, object, value)?;
                        refresh!();
                        if written {
                            continue;
                        }
                    }
                }
                Insn::GetIndex { dst, obj, key } => {
                    if let (Some(&Value::Object(object)), Some(key)) = (reg!(obj), operand!(key))
                        && let Some(index) = element_index(key)
                    {
                        if let Some(value) = self.heap.index_get_fast(object, index) {
                            set!(dst, value);
                        } else if let Some(value) = self.heap.typed_index_get_fast(object, index) {
                            set!(dst, value);
                        }
                    } else if matches!(operand!(key), Some(Value::String(_) | Value::Symbol(_))) {
                        simple!(insn);
                    }
                }
                Insn::SetIndex { obj, src, key } => {
                    if let (Some(&Value::Object(object)), Some(key), Some(&value)) =
                        (reg!(obj), operand!(key), reg!(src))
                        && let Some(index) = element_index(key)
                    {
                        if let Ok(true) = self.heap.index_set_fast(object, index, value) {
                            continue;
                        }
                    } else if matches!(operand!(key), Some(Value::String(_) | Value::Symbol(_))) {
                        simple!(insn);
                    }
                }
                Insn::InitSlot { obj, src, slot } => {
                    if let (Some(&Value::Object(object)), Some(&value)) = (reg!(obj), reg!(src))
                        && let Ok(record) = self.heap.object_mut(object)
                        && let Some(stored) = record.slots.get_mut(slot as usize)
                    {
                        *stored = value;
                        continue;
                    }
                }
                Insn::Add { dst, a, b } => {
                    arith!(
                        dst,
                        a,
                        b,
                        |x: i32, y: i32| match x.checked_add(y) {
                            Some(sum) => Value::Int(sum),
                            None => Value::Double(f64::from(x) + f64::from(y)),
                        },
                        |x: f64, y: f64| Value::Double(x + y)
                    );
                    if let (Some(&Value::String(x)), Some(&Value::String(y))) =
                        (reg!(a), operand!(b))
                    {
                        let pc = pc!() as u32;
                        if let Some(frame) = self.vm.frames.last_mut() {
                            frame.pc = pc;
                        }
                        // The operands are in registers or constants, so
                        // they stay rooted if the concatenation collects.
                        let result = self.concat(x, y)?;
                        refresh!();
                        set!(dst, Value::String(result));
                    }
                }
                Insn::Sub { dst, a, b } => arith!(
                    dst,
                    a,
                    b,
                    |x: i32, y: i32| match x.checked_sub(y) {
                        Some(sum) => Value::Int(sum),
                        None => Value::Double(f64::from(x) - f64::from(y)),
                    },
                    |x: f64, y: f64| Value::Double(x - y)
                ),
                Insn::Mul { dst, a, b } => {
                    arith!(dst, a, b, super::convert::int_mul, |x: f64, y: f64| {
                        Value::Double(x * y)
                    });
                }
                Insn::Div { dst, a, b } => {
                    arith!(dst, a, b, super::convert::int_div, |x: f64, y: f64| {
                        Value::Double(x / y)
                    });
                }
                Insn::Rem { dst, a, b } => {
                    arith!(dst, a, b, super::convert::int_rem, double_rem);
                }
                Insn::BitAnd { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| Value::Int(x & y));
                }
                Insn::BitOr { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| Value::Int(x | y));
                }
                Insn::BitXor { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| Value::Int(x ^ y));
                }
                Insn::Shl { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| Value::Int(
                        x.wrapping_shl(y as u32 & 31)
                    ));
                }
                Insn::Shr { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| Value::Int(x >> (y as u32 & 31)));
                }
                Insn::UShr { dst, a, b } => {
                    bits!(dst, a, b, |x: i32, y: i32| {
                        let shifted = (x as u32) >> (y as u32 & 31);
                        match i32::try_from(shifted) {
                            Ok(int) => Value::Int(int),
                            Err(_) => Value::Double(f64::from(shifted)),
                        }
                    });
                }
                Insn::StrictEq { dst, a, b } => {
                    if let Some(equal) = equal!(a, b, strictly_equal) {
                        set!(dst, Value::Bool(equal));
                    }
                }
                Insn::StrictNe { dst, a, b } => {
                    if let Some(equal) = equal!(a, b, strictly_equal) {
                        set!(dst, Value::Bool(!equal));
                    }
                }
                Insn::Eq { dst, a, b } => {
                    if let Some(equal) = equal!(a, b, loosely_equal) {
                        set!(dst, Value::Bool(equal));
                    }
                }
                Insn::Ne { dst, a, b } => {
                    if let Some(equal) = equal!(a, b, loosely_equal) {
                        set!(dst, Value::Bool(!equal));
                    }
                }
                Insn::Lt { dst, a, b } => compare_set!(dst, a, b, i32::lt, f64::lt),
                Insn::Le { dst, a, b } => compare_set!(dst, a, b, i32::le, f64::le),
                Insn::Gt { dst, a, b } => compare_set!(dst, a, b, i32::gt, f64::gt),
                Insn::Ge { dst, a, b } => compare_set!(dst, a, b, i32::ge, f64::ge),
                Insn::JumpLt { when, a, b, offset } => {
                    compare_jump!(when, a, b, offset, i32::lt, f64::lt);
                }
                Insn::JumpLe { when, a, b, offset } => {
                    compare_jump!(when, a, b, offset, i32::le, f64::le);
                }
                Insn::JumpGt { when, a, b, offset } => {
                    compare_jump!(when, a, b, offset, i32::gt, f64::gt);
                }
                Insn::JumpGe { when, a, b, offset } => {
                    compare_jump!(when, a, b, offset, i32::ge, f64::ge);
                }
                Insn::JumpEq { when, a, b, offset } => match equal!(a, b, loosely_equal) {
                    Some(equal) if equal != when => continue,
                    Some(_) => jump!(offset),
                    None => {}
                },
                Insn::JumpStrictEq { when, a, b, offset } => match equal!(a, b, strictly_equal) {
                    Some(equal) if equal != when => continue,
                    Some(_) => jump!(offset),
                    None => {}
                },
                Insn::Not { dst, src } => {
                    if let Some(truthy) = truthy!(src) {
                        set!(dst, Value::Bool(!truthy));
                    }
                }
                Insn::Typeof { dst, src } => {
                    if let Some(&value) = reg!(src)
                        && let Ok(name) = self.typeof_value(value)
                    {
                        refresh!();
                        set!(dst, Value::String(name));
                    }
                }
                Insn::ToNumeric { dst, src } | Insn::ToNumber { dst, src } => {
                    if let Some(&value @ (Value::Int(_) | Value::Double(_))) = reg!(src) {
                        set!(dst, value);
                    }
                }
                Insn::Neg { dst, src } => match reg!(src) {
                    Some(&Value::Int(x)) if x != 0 && x != i32::MIN => set!(dst, Value::Int(-x)),
                    Some(&Value::Double(x)) => set!(dst, Value::Double(-x)),
                    _ => {}
                },
                Insn::BitNot { dst, src } => {
                    if let Some(x) = reg!(src).and_then(int32) {
                        set!(dst, Value::Int(!x));
                    }
                }
                Insn::Inc { dst, src } => match reg!(src) {
                    Some(&Value::Int(x)) if x < i32::MAX => set!(dst, Value::Int(x + 1)),
                    Some(&Value::Double(x)) => set!(dst, Value::Double(x + 1.0)),
                    _ => {}
                },
                Insn::Dec { dst, src } => match reg!(src) {
                    Some(&Value::Int(x)) if x > i32::MIN => set!(dst, Value::Int(x - 1)),
                    Some(&Value::Double(x)) => set!(dst, Value::Double(x - 1.0)),
                    _ => {}
                },
                Insn::Jump { offset } => jump!(offset),
                Insn::LoopEnd => {
                    let countdown = self.vm.countdown.get();
                    if countdown != 1 && !self.heap.gc_due() {
                        self.vm.countdown.set(countdown.wrapping_sub(1));
                        continue;
                    }
                }
                Insn::JumpIfTrue { cond, offset } => match truthy!(cond) {
                    Some(true) => jump!(offset),
                    Some(false) => continue,
                    None => {}
                },
                Insn::JumpIfFalse { cond, offset } => match truthy!(cond) {
                    Some(false) => jump!(offset),
                    Some(true) => continue,
                    None => {}
                },
                Insn::JumpIfNullish { src, offset } => match reg!(src) {
                    Some(Value::Undefined | Value::Null) => jump!(offset),
                    Some(_) => continue,
                    None => {}
                },
                Insn::JumpIfNotNullish { src, offset } => match reg!(src) {
                    Some(Value::Undefined | Value::Null) => continue,
                    Some(_) => jump!(offset),
                    None => {}
                },
                Insn::JumpIfNotUndefined { src, offset } => match reg!(src) {
                    Some(Value::Undefined) => continue,
                    Some(_) => jump!(offset),
                    None => {}
                },
                Insn::Call { dst, callee, argc }
                | Insn::CallPlain { dst, callee, argc }
                | Insn::New { dst, callee, argc }
                    if !self.heap.gc_due() =>
                {
                    if matches!(insn, Insn::CallPlain { .. })
                        && let Some(this) = window.get_mut(usize::from(callee) + 1)
                    {
                        *this = Value::Undefined;
                    }
                    let pc = pc!() as u32;
                    let Some(frame) = self.vm.frames.last_mut() else {
                        return Err(VmError::invariant("no frame"));
                    };
                    frame.pc = pc;
                    let base = frame.base as usize;
                    if !matches!(insn, Insn::New { .. }) {
                        let call = QuickCall {
                            window: base + usize::from(callee) + 2,
                            argc: usize::from(argc),
                            ret: ReturnTo::Register(dst),
                            restore_top: base + code.register_count as usize,
                        };
                        match self.enter_call(call) {
                            QuickEntry::Entered => {
                                reload!();
                                continue;
                            }
                            QuickEntry::Native(native) => {
                                match self.call_native_quick(
                                    native,
                                    call,
                                    base + usize::from(dst),
                                )? {
                                    NativeStep::Done => {
                                        refresh!();
                                        continue;
                                    }
                                    NativeStep::Entered => {
                                        reload!();
                                        continue;
                                    }
                                    NativeStep::General => {}
                                }
                            }
                            QuickEntry::Other => {}
                        }
                    }
                    let site = CallSite {
                        window: base + usize::from(callee) + 2,
                        argc: usize::from(argc),
                        ret: ReturnTo::Register(dst),
                        restore_top: base + code.register_count as usize,
                        construct: matches!(insn, Insn::New { .. }),
                        new_target: None,
                    };
                    match self.invoke(site)? {
                        Step::Value(value) => {
                            refresh!();
                            set!(dst, value);
                        }
                        Step::Entered => {
                            reload!();
                            continue;
                        }
                        Step::NotCallable => {
                            let construct = matches!(insn, Insn::New { .. });
                            return Err(self.call_error(&code, pc as usize - 1, construct));
                        }
                    }
                }
                Insn::NewCell { .. }
                | Insn::MakeCell { .. }
                | Insn::Closure { .. }
                | Insn::NewLiteral { .. }
                | Insn::NewArray { .. }
                | Insn::Push { .. }
                | Insn::GetIterator { .. }
                | Insn::IteratorCall { .. }
                | Insn::IteratorClose { .. }
                | Insn::In { .. }
                | Insn::InstanceOf { .. } => simple!(insn),
                Insn::IteratorValue { dst, rec, offset } => {
                    match reg!(rec.saturating_add(2)) {
                        // The built-in step put the value into `dst`.
                        Some(Value::Bool(false)) => continue,
                        Some(&Value::Int(n)) if n >= ARRAY_PATTERN => continue,
                        Some(Value::Bool(true)) => {
                            if let Some(slot) = window.get_mut(usize::from(dst)) {
                                *slot = Value::Undefined;
                            }
                            jump!(offset);
                        }
                        _ => {}
                    }
                }
                Insn::Return { .. } | Insn::ReturnUndefined => {
                    let value = match insn {
                        Insn::Return { src } => reg!(*src).copied(),
                        _ => Some(Value::Undefined),
                    };
                    if let Some(value) = value {
                        match self.leave_quick() {
                            Some(ReturnTo::Register(dst)) => {
                                reload!();
                                set!(dst, value);
                                return Err(VmError::invariant("a register outside the frame"));
                            }
                            Some(_) => {
                                reload!();
                                continue;
                            }
                            None => {}
                        }
                        if self.repeat_callback(value) {
                            rest = code.insns.iter();
                            refresh!();
                            continue;
                        }
                        // The return of an async function can run script
                        // code (a `then` getter) that reads the position.
                        let pc = pc!() as u32;
                        if let Some(frame) = self.vm.frames.last_mut() {
                            frame.pc = pc;
                        }
                        if let Some(value) = self.return_from_frame(value)? {
                            return Ok(value);
                        }
                        reload!();
                        continue;
                    }
                }
                _ => {}
            }
            let base = self.vm.frames.last().map_or(0, |frame| frame.base as usize);
            match self.run_instruction(*insn, &code, pc!(), base)? {
                Flow::Next(next) => {
                    rest = instructions(&code, next);
                    refresh!();
                }
                Flow::Frame => reload!(),
                Flow::Done(value) => return Ok(value),
            }
        }
    }
}

/// `ToInt32` of a Number (§7.1.6).
#[inline(always)]
fn int32(value: &Value) -> Option<i32> {
    match *value {
        Value::Int(int) => Some(int),
        Value::Double(double) => Some(super::convert::to_int32(double)),
        _ => None,
    }
}

/// The array index that a key is.
#[inline(always)]
fn element_index(key: &Value) -> Option<u32> {
    match *key {
        Value::Int(int) => u32::try_from(int).ok(),
        Value::Double(double) => {
            let int = double as i32;
            (f64::from(int) == double && int >= 0).then_some(int as u32)
        }
        _ => None,
    }
}

/// `x % y` on doubles: as an integer if the result is one, because it is
/// often an index.
#[inline(never)]
fn double_rem(x: f64, y: f64) -> Value {
    Value::number(x % y)
}

/// `IsStrictlyEqual` (§7.2.14) of the kinds that are frequent.
#[inline(always)]
fn strictly_equal(heap: &Heap, x: &Value, y: &Value) -> Option<bool> {
    match (x, y) {
        (Value::Int(x), Value::Int(y)) => Some(x == y),
        (Value::String(x), Value::String(y)) => heap.strings_equal(*x, *y).ok(),
        (Value::Object(x), Value::Object(y)) => Some(x == y),
        (Value::Bool(x), Value::Bool(y)) => Some(x == y),
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => Some(true),
        // Two kinds: one of them is none of the Number forms.
        (
            Value::Undefined | Value::Null | Value::Bool(_) | Value::String(_) | Value::Object(_),
            _,
        )
        | (_, Value::Undefined | Value::Null | Value::Bool(_) | Value::String(_)) => Some(false),
        (x, y) => Some(number(x)? == number(y)?),
    }
}

/// `IsLooselyEqual` (§7.2.13) where it converts nothing.
#[inline(always)]
fn loosely_equal(heap: &Heap, x: &Value, y: &Value) -> Option<bool> {
    match (x, y) {
        (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => Some(true),
        // An object with `[[IsHTMLDDA]]` equals `undefined` and `null`.
        (Value::Undefined | Value::Null, other) | (other, Value::Undefined | Value::Null) => {
            (!heap.html_dda || !matches!(other, Value::Object(_))).then_some(false)
        }
        (Value::String(_), Value::String(_)) | (Value::Object(_), Value::Object(_)) => {
            strictly_equal(heap, x, y)
        }
        (x, y) => Some(number(x)? == number(y)?),
    }
}
