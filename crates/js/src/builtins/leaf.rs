//! Leaf natives (ADR 0026 section 19): the frequent cases of built-in
//! functions that compute one value and do nothing else.
//!
//! A leaf ([`Leaf`]) is a second, short form of a native function. It gets
//! `this` and the arguments and gives the result, or `None` for each case
//! that it does not have; then the native function itself runs. A leaf runs
//! no script code, makes no error, creates no object and no string (so it
//! never collects and depends on no realm), and a `None` has no effect. So
//! its call needs no handle scope, no [`crate::vm::NativeCall`] and no
//! change of the realm: [`Runtime::call_leaf`].
//!
//! A leaf takes the same number of steps of the time countdown as its
//! native function ([`Entry::steps`]).
//!
//! [`LEAVES`] has all of them. A native function object holds the number of
//! its leaf, which [`install`] sets. To add a leaf, add a line.

use crate::heap::{Gc, Heap};
use crate::object::{Object, ObjectKind, Property, WeakKey};
use crate::runtime::Runtime;
use crate::string::JsString;
use crate::value::Value;
use crate::vm::convert::{exponentiate, to_int32, to_integer_or_infinity, to_uint32};
use crate::vm::time::UNITS_PER_STEP;
use crate::vm::{Intrinsic, VmError, VmResult};

use super::math::{extreme, fround, round_half_up, sign};
use super::number::{is_integral, is_safe_integral};

/// A function that reads and writes the heap: `this`, the arguments.
type HeapLeaf = fn(&mut Heap, Value, &[Value]) -> Option<Value>;

/// The form of a leaf.
#[derive(Clone, Copy)]
enum Leaf {
    /// A function of one Number (the first argument; others are ignored).
    Unary(fn(f64) -> f64),
    /// A function of two Numbers.
    Binary(fn(f64, f64) -> f64),
    /// A property of a Number.
    Test(fn(f64) -> bool),
    /// Any other.
    Heap(HeapLeaf),
}

/// A built-in function with a leaf.
struct Entry {
    /// The object that has the function, as a path from the global object.
    holder: &'static str,
    name: &'static str,
    leaf: Leaf,
    /// The steps of the time countdown per argument.
    steps: u32,
}

const fn entry(holder: &'static str, name: &'static str, leaf: Leaf) -> Entry {
    Entry {
        holder,
        name,
        leaf,
        steps: 0,
    }
}

/// An [`Entry`] with one step per argument.
const fn counted(holder: &'static str, name: &'static str, leaf: HeapLeaf) -> Entry {
    Entry {
        holder,
        name,
        leaf: Leaf::Heap(leaf),
        steps: 1,
    }
}

/// The number of `Function.prototype.call`, which is no leaf: the
/// interpreter calls its receiver directly (`vm/call.rs`).
pub(crate) const CALL: u8 = u8::MAX;

/// The leaves. The number of a leaf is its index plus one.
static LEAVES: [Entry; 52] = [
    entry("Math", "abs", Leaf::Unary(f64::abs)),
    entry("Math", "acos", Leaf::Unary(f64::acos)),
    entry("Math", "asin", Leaf::Unary(f64::asin)),
    entry("Math", "atan", Leaf::Unary(f64::atan)),
    entry("Math", "atan2", Leaf::Binary(f64::atan2)),
    entry("Math", "ceil", Leaf::Unary(f64::ceil)),
    entry("Math", "cbrt", Leaf::Unary(f64::cbrt)),
    entry("Math", "clz32", Leaf::Unary(clz32)),
    entry("Math", "cos", Leaf::Unary(f64::cos)),
    entry("Math", "exp", Leaf::Unary(f64::exp)),
    entry("Math", "floor", Leaf::Unary(f64::floor)),
    entry("Math", "fround", Leaf::Unary(fround)),
    entry("Math", "imul", Leaf::Binary(imul)),
    entry("Math", "log", Leaf::Unary(f64::ln)),
    entry("Math", "log2", Leaf::Unary(f64::log2)),
    entry("Math", "log10", Leaf::Unary(f64::log10)),
    counted("Math", "max", max),
    counted("Math", "min", min),
    entry("Math", "pow", Leaf::Binary(exponentiate)),
    entry("Math", "round", Leaf::Unary(round_half_up)),
    entry("Math", "sign", Leaf::Unary(sign)),
    entry("Math", "sin", Leaf::Unary(f64::sin)),
    entry("Math", "sqrt", Leaf::Unary(f64::sqrt)),
    entry("Math", "tan", Leaf::Unary(f64::tan)),
    entry("Math", "trunc", Leaf::Unary(f64::trunc)),
    entry("Math", "sinh", Leaf::Unary(f64::sinh)),
    entry("Math", "cosh", Leaf::Unary(f64::cosh)),
    entry("Math", "tanh", Leaf::Unary(f64::tanh)),
    entry("Math", "expm1", Leaf::Unary(f64::exp_m1)),
    entry("Math", "log1p", Leaf::Unary(f64::ln_1p)),
    entry("String.prototype", "charAt", Leaf::Heap(char_at)),
    entry("String.prototype", "charCodeAt", Leaf::Heap(char_code_at)),
    entry("String.prototype", "codePointAt", Leaf::Heap(code_point_at)),
    counted("String", "fromCharCode", from_char_code),
    counted("Array.prototype", "push", push),
    entry("Array.prototype", "pop", Leaf::Heap(pop)),
    entry("Array", "isArray", Leaf::Heap(is_array)),
    entry("Map.prototype", "get", Leaf::Heap(map_get)),
    entry("Map.prototype", "has", Leaf::Heap(map_has)),
    entry("Map.prototype", "set", Leaf::Heap(map_set)),
    entry("Map.prototype", "delete", Leaf::Heap(map_delete)),
    entry("Set.prototype", "has", Leaf::Heap(set_has)),
    entry("Set.prototype", "add", Leaf::Heap(set_add)),
    entry("Set.prototype", "delete", Leaf::Heap(set_delete)),
    entry("WeakMap.prototype", "get", Leaf::Heap(weak_map_get)),
    entry("WeakMap.prototype", "has", Leaf::Heap(weak_map_has)),
    entry("Number", "isFinite", Leaf::Test(f64::is_finite)),
    entry("Number", "isInteger", Leaf::Test(is_integral)),
    entry("Number", "isNaN", Leaf::Test(f64::is_nan)),
    entry("Number", "isSafeInteger", Leaf::Test(is_safe_integral)),
    entry("", "isFinite", Leaf::Test(f64::is_finite)),
    entry("", "isNaN", Leaf::Test(f64::is_nan)),
];

/// Gives the function objects of `realm` the numbers of their leaves (after
/// all built-in objects exist).
pub(super) fn install(rt: &mut Runtime, realm: u32) -> VmResult<()> {
    for (index, entry) in LEAVES.iter().enumerate() {
        let mut holder = rt.global_object(realm)?;
        for name in entry.holder.split('.').filter(|name| !name.is_empty()) {
            holder = own_object(rt, holder, name)?;
        }
        let function = own_object(rt, holder, entry.name)?;
        set_number(rt, function, index as u8 + 1)?;
    }
    let function = rt.intrinsic(realm, Intrinsic::FunctionPrototype)?;
    let call = own_object(rt, function, "call")?;
    set_number(rt, call, CALL)
}

/// Sets the number of a native function.
fn set_number(rt: &mut Runtime, function: Gc<Object>, number: u8) -> VmResult<()> {
    let ObjectKind::Native(native) = &mut rt.heap.object_mut(function)?.kind else {
        return Err(VmError::invariant(
            "a leaf of a function that is not native",
        ));
    };
    native.leaf = number;
    Ok(())
}

/// The object in the own data property `name` of a built-in object.
fn own_object(rt: &mut Runtime, holder: Gc<Object>, name: &str) -> VmResult<Gc<Object>> {
    let key = rt.heap.key_from_str(name)?;
    match rt.heap.get_own_property(holder, key)? {
        Some(Property::Data {
            value: Value::Object(object),
            ..
        }) => Ok(object),
        _ => Err(VmError::invariant("a leaf without its function")),
    }
}

impl Runtime {
    /// Runs the call with its first argument at `window` and `argc`
    /// arguments (as in [`crate::vm::call::CallSite`]) if the callee is a
    /// native function with a leaf that has this case: writes the result
    /// to the slot `dst` of the value stack and returns true. False
    /// without an effect if not.
    #[allow(clippy::inline_always)] // a part of the interpreter loop
    #[inline(always)]
    pub(crate) fn call_leaf(&mut self, window: usize, argc: usize, dst: usize) -> bool {
        // Here only the test for a leaf: the other native functions have no
        // call more on their way.
        if let Some(Value::Object(function)) = self.vm.stack.get(window.wrapping_sub(2))
            && let Ok(object) = self.heap.object(*function)
            && let ObjectKind::Native(native) = &object.kind
            && let Some(entry) = LEAVES.get(usize::from(native.leaf).wrapping_sub(1))
        {
            return self.run_leaf(entry, window, argc, dst);
        }
        false
    }

    /// [`Runtime::call_leaf`] of the leaf `entry`.
    #[inline(never)]
    fn run_leaf(&mut self, entry: &Entry, window: usize, argc: usize, dst: usize) -> bool {
        let Runtime { heap, vm, .. } = self;
        let Some([this, args @ ..]) = vm.stack.get(window.wrapping_sub(1)..window + argc) else {
            return false;
        };
        let steps = entry.steps.saturating_mul(argc as u32);
        let countdown = vm.countdown.get();
        if countdown <= steps {
            return false;
        }
        // (The variant and the payload of a result are written one by one:
        // a whole `Value` that was just put together in memory costs more
        // than the function.)
        let number = match (entry.leaf, args) {
            (Leaf::Unary(run), [x, ..]) => x.as_number().map(run),
            (Leaf::Binary(run), [x, y, ..]) => match (x.as_number(), y.as_number()) {
                (Some(x), Some(y)) => Some(run(x, y)),
                _ => None,
            },
            (Leaf::Test(run), [x, ..]) => {
                let (Some(x), Some(slot)) = (x.as_number(), vm.stack.get_mut(dst)) else {
                    return false;
                };
                *slot = Value::Bool(run(x));
                return true;
            }
            (Leaf::Heap(run), args) => {
                let (Some(value), Some(slot)) = (run(heap, *this, args), vm.stack.get_mut(dst))
                else {
                    return false;
                };
                *slot = match value {
                    Value::Int(int) => Value::Int(int),
                    value => value,
                };
                vm.countdown.set(countdown - steps);
                return true;
            }
            _ => None,
        };
        let (Some(number), Some(slot)) = (number, vm.stack.get_mut(dst)) else {
            return false;
        };
        *slot = Value::number(number);
        true
    }
}

// --- Math ---

fn clz32(x: f64) -> f64 {
    f64::from(to_uint32(x).leading_zeros())
}

fn imul(x: f64, y: f64) -> f64 {
    f64::from(to_int32(x).wrapping_mul(to_int32(y)))
}

fn max(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    extreme(args.iter().map(|value| value.as_number()), true).map(Value::number)
}

fn min(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    extreme(args.iter().map(|value| value.as_number()), false).map(Value::number)
}

// --- Strings ---

/// The string `this`, which is flat, and the position that is the first
/// argument; `None` if it is not in the string.
fn string_and_position(heap: &Heap, this: Value, args: &[Value]) -> Option<(Gc<JsString>, usize)> {
    let Value::String(string) = this else {
        return None;
    };
    let position = match args.first() {
        None => 0,
        Some(&Value::Int(int)) => usize::try_from(int).ok()?,
        Some(&Value::Double(double)) => {
            let position = to_integer_or_infinity(double);
            (position >= 0.0).then_some(position as usize)?
        }
        Some(_) => return None,
    };
    let text = heap.string(string).ok()?;
    (!text.is_rope() && position < text.len()).then_some((string, position))
}

/// The code unit at the position of a method of `this`.
fn unit_at(heap: &Heap, this: Value, args: &[Value]) -> Option<u16> {
    let (string, position) = string_and_position(heap, this, args)?;
    heap.string(string).ok()?.as_flat()?.get(position)
}

fn char_code_at(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    unit_at(heap, this, args).map(|unit| Value::Int(i32::from(unit)))
}

/// (A surrogate can be a half of a pair: the native function.)
fn code_point_at(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    unit_at(heap, this, args)
        .filter(|unit| !(0xD800..0xE000).contains(unit))
        .map(|unit| Value::Int(i32::from(unit)))
}

fn char_at(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let unit = unit_at(heap, this, args)?;
    heap.cached_unit_string(unit).map(Value::String)
}

fn from_char_code(heap: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let [code] = args else {
        return None;
    };
    let unit = to_uint32(code.as_number()?) as u16;
    heap.cached_unit_string(unit).map(Value::String)
}

// --- Arrays ---

/// The array `this` with its length, if the built-in methods can change
/// its dense elements and its `length` directly.
fn writable_array(heap: &Heap, this: Value) -> Option<(Gc<Object>, u32)> {
    let Value::Object(array) = this else {
        return None;
    };
    let state = heap.dense_array(array).ok()??;
    state.length_writable.then_some((array, state.length))
}

/// (When the elements do not fit the heap, `extend_elements` changes
/// nothing, and the native function makes the error.)
fn push(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    if let (Value::Object(array), &[value]) = (this, args)
        && let Some(length) = heap.append_within(array, value)
    {
        return Some(Value::number(f64::from(length)));
    }
    let (array, length) = writable_array(heap, this)?;
    let pushed = heap.extend_elements(array, args).ok()?;
    pushed.then(|| Value::number(f64::from(length) + args.len() as f64))
}

fn pop(heap: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    if let Value::Object(array) = this
        && let Some(last) = heap.pop_within(array)
    {
        return Some(last);
    }
    let (array, length) = writable_array(heap, this)?;
    if length == 0 {
        return None;
    }
    Some(heap.pop_dense(array).ok()?.unwrap_or(Value::Undefined))
}

/// (A proxy has a target to look at.)
fn is_array(heap: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let Some(&Value::Object(object)) = args.first() else {
        return Some(Value::Bool(false));
    };
    match heap.object(object).ok()?.kind {
        ObjectKind::Array { .. } => Some(Value::Bool(true)),
        ObjectKind::Proxy(_) => None,
        _ => Some(Value::Bool(false)),
    }
}

// --- Collections ---

/// The `Map` `this`.
fn this_map(heap: &Heap, this: Value) -> Option<Gc<Object>> {
    let Value::Object(object) = this else {
        return None;
    };
    matches!(heap.object(object).ok()?.kind, ObjectKind::Map(_)).then_some(object)
}

/// The `Set` `this`.
fn this_set(heap: &Heap, this: Value) -> Option<Gc<Object>> {
    let Value::Object(object) = this else {
        return None;
    };
    matches!(heap.object(object).ok()?.kind, ObjectKind::Set(_)).then_some(object)
}

/// The first argument as the key of a collection
/// (`Runtime::collection_key`): a string that is a rope must be flattened,
/// and the hash of a long one counts as time; both are `None` here.
fn key(heap: &Heap, args: &[Value]) -> Option<Value> {
    Some(match args.first() {
        None => Value::Undefined,
        // (`+ 0.0` makes the zero of -0.)
        Some(&Value::Double(number)) => Value::number(number + 0.0),
        Some(&Value::String(string)) => {
            let text = heap.string(string).ok()?;
            if text.is_rope() || text.len() >= UNITS_PER_STEP {
                return None;
            }
            Value::String(string)
        }
        Some(&key) => key,
    })
}

/// Argument 1, or `undefined`.
fn second(args: &[Value]) -> Value {
    args.get(1).copied().unwrap_or(Value::Undefined)
}

fn map_get(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let value = heap.collection_get(this_map(heap, this)?, key(heap, args)?);
    Some(value.ok()?.unwrap_or(Value::Undefined))
}

fn map_has(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let found = heap.collection_find(this_map(heap, this)?, key(heap, args)?);
    Some(Value::Bool(found.ok()?.is_some()))
}

fn map_set(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let (map, key) = (this_map(heap, this)?, key(heap, args)?);
    heap.collection_put(map, key, second(args)).ok()?;
    Some(this)
}

fn map_delete(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let (map, key) = (this_map(heap, this)?, key(heap, args)?);
    heap.collection_remove(map, key).ok().map(Value::Bool)
}

fn set_has(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let found = heap.collection_find(this_set(heap, this)?, key(heap, args)?);
    Some(Value::Bool(found.ok()?.is_some()))
}

fn set_add(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let (set, key) = (this_set(heap, this)?, key(heap, args)?);
    heap.collection_put(set, key, Value::Undefined).ok()?;
    Some(this)
}

fn set_delete(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    let (set, key) = (this_set(heap, this)?, key(heap, args)?);
    heap.collection_remove(set, key).ok().map(Value::Bool)
}

/// `answer` of the value that the `WeakMap` `this` has for the key that is
/// the first argument, an object.
fn weak_answer(
    heap: &Heap,
    this: Value,
    args: &[Value],
    answer: fn(Option<Value>) -> Value,
) -> Option<Value> {
    let (Value::Object(map), Some(&Value::Object(key))) = (this, args.first()) else {
        return None;
    };
    if !matches!(heap.object(map).ok()?.kind, ObjectKind::WeakMap(_)) {
        return None;
    }
    heap.weak_get(map, WeakKey::Object(key)).ok().map(answer)
}

fn weak_map_get(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    weak_answer(heap, this, args, |value| value.unwrap_or(Value::Undefined))
}

fn weak_map_has(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    weak_answer(heap, this, args, |value| Value::Bool(value.is_some()))
}
