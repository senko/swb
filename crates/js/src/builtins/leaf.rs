//! Leaf natives (ADR 0026 sections 19 and 21): the frequent cases of built-in
//! functions that run no script code, make no error and create no new object
//! or string. Some change their object (`push`, `pop`, the writes of `Map` and
//! `Set`).
//!
//! A leaf ([`Leaf`]) is a second, short form of a native function. It gets
//! `this` and the arguments and gives the result, or `None` for each case
//! that it does not have; then the native function itself runs. A leaf never
//! collects and depends on no realm, and a `None` has no effect. So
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
use crate::string::{JsString, PropertyKey};
use crate::value::Value;
use crate::vm::convert::{exponentiate, to_int32, to_integer_or_infinity, to_uint32};
use crate::vm::time::UNITS_PER_STEP;
use crate::vm::{Intrinsic, VmError, VmResult};

use swb_js_text::Str16;

use super::math::{extreme, fround, hypotenuse, round_half_up, sign};
use super::number::{is_integral, is_safe_integral};

/// A function that reads and writes the heap: the window of the call from
/// `this` on. Gives [`Value::Empty`] for a case that it does not have: one
/// more kind costs less than an `Option` around the value. [`heap_leaf`]
/// makes it from a function of `this` and the arguments.
type HeapLeaf = fn(&mut Heap, &[Value]) -> Value;

/// The [`Leaf::Heap`] of `$function`, a
/// `fn(&mut Heap, this: Value, args: &[Value]) -> Option<Value>`.
macro_rules! heap_leaf {
    ($function:path) => {
        Leaf::Heap(|heap, window| {
            let [this, args @ ..] = window else {
                return Value::Empty;
            };
            $function(heap, *this, args).unwrap_or(Value::Empty)
        })
    };
}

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
    /// The property: a method, or an accessor with this getter. Empty for
    /// the holder itself, a constructor, which has a leaf for the calls
    /// without `new`.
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
const fn counted(holder: &'static str, name: &'static str, leaf: Leaf) -> Entry {
    Entry {
        holder,
        name,
        leaf,
        steps: 1,
    }
}

/// The number of `Function.prototype.call`, which is no leaf: the
/// interpreter calls its receiver directly (`vm/call.rs`, and
/// `call_through` in `vm/native_call.rs`).
pub(crate) const CALL: u8 = u8::MAX;

/// The name of the prototype of an object in [`Entry::holder`].
const PROTOTYPE: &str = "[[Prototype]]";

/// `%TypedArray.prototype%`, which has no name.
const TYPED_ARRAY_PROTOTYPE: &str = "Uint8Array.prototype.[[Prototype]]";

/// The leaves. The number of a leaf is its index plus one.
static LEAVES: [Entry; 68] = [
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
    Entry {
        steps: 2,
        ..entry("Math", "hypot", heap_leaf!(hypot))
    },
    entry("Math", "imul", Leaf::Binary(imul)),
    entry("Math", "log", Leaf::Unary(f64::ln)),
    entry("Math", "log2", Leaf::Unary(f64::log2)),
    entry("Math", "log10", Leaf::Unary(f64::log10)),
    counted("Math", "max", heap_leaf!(max)),
    counted("Math", "min", heap_leaf!(min)),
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
    entry("String.prototype", "charAt", heap_leaf!(char_at)),
    entry("String.prototype", "charCodeAt", heap_leaf!(char_code_at)),
    entry("String.prototype", "codePointAt", heap_leaf!(code_point_at)),
    counted("String", "fromCharCode", heap_leaf!(from_char_code)),
    counted("Array.prototype", "push", heap_leaf!(push)),
    entry("Array.prototype", "pop", heap_leaf!(pop)),
    entry("Array", "isArray", heap_leaf!(is_array)),
    entry("Map.prototype", "get", heap_leaf!(map_get)),
    entry("Map.prototype", "has", heap_leaf!(map_has)),
    entry("Map.prototype", "set", heap_leaf!(map_set)),
    entry("Map.prototype", "delete", heap_leaf!(map_delete)),
    entry("Set.prototype", "has", heap_leaf!(set_has)),
    entry("Set.prototype", "add", heap_leaf!(set_add)),
    entry("Set.prototype", "delete", heap_leaf!(set_delete)),
    entry("WeakMap.prototype", "get", heap_leaf!(weak_map_get)),
    entry("WeakMap.prototype", "has", heap_leaf!(weak_map_has)),
    entry("Number", "isFinite", Leaf::Test(f64::is_finite)),
    entry("Number", "isInteger", Leaf::Test(is_integral)),
    entry("Number", "isNaN", Leaf::Test(f64::is_nan)),
    entry("Number", "isSafeInteger", Leaf::Test(is_safe_integral)),
    entry("", "isFinite", Leaf::Test(f64::is_finite)),
    entry("", "isNaN", Leaf::Test(f64::is_nan)),
    entry("Object", "", heap_leaf!(object)),
    entry("Object", "is", heap_leaf!(object_is)),
    entry("Object", "hasOwn", heap_leaf!(has_own)),
    entry("Object", "getPrototypeOf", heap_leaf!(get_prototype_of)),
    entry(
        "Object.prototype",
        "hasOwnProperty",
        heap_leaf!(has_own_property),
    ),
    entry("String", "", heap_leaf!(string)),
    entry("Number", "", heap_leaf!(number)),
    entry("String.prototype", "toString", heap_leaf!(this_string)),
    entry("String.prototype", "valueOf", heap_leaf!(this_string)),
    entry("String.prototype", "startsWith", heap_leaf!(starts_with)),
    entry("String.prototype", "endsWith", heap_leaf!(ends_with)),
    entry("String.prototype", "toLowerCase", heap_leaf!(to_lower_case)),
    entry("Map.prototype", "size", heap_leaf!(map_size)),
    entry("Set.prototype", "size", heap_leaf!(set_size)),
    entry(TYPED_ARRAY_PROTOTYPE, "length", heap_leaf!(typed_length)),
];

/// Gives the function objects of `realm` the numbers of their leaves (after
/// all built-in objects exist).
pub(super) fn install(rt: &mut Runtime, realm: u32) -> VmResult<()> {
    for (index, entry) in LEAVES.iter().enumerate() {
        let mut object = rt.global_object(realm)?;
        let path = entry.holder.split('.').chain([entry.name]);
        for name in path.filter(|name| !name.is_empty()) {
            object = own_object(rt, object, name)?;
        }
        set_number(rt, object, index as u8 + 1)?;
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

/// The object in the own property `name` of a built-in object: the value or
/// the getter.
fn own_object(rt: &mut Runtime, holder: Gc<Object>, name: &str) -> VmResult<Gc<Object>> {
    if name == PROTOTYPE {
        let prototype = rt.heap.get_prototype_of(holder)?;
        return prototype.ok_or(VmError::invariant("a leaf without its holder"));
    }
    let key = rt.heap.key_from_str(name)?;
    match rt.heap.get_own_property(holder, key)? {
        Some(
            Property::Data {
                value: Value::Object(object),
                ..
            }
            | Property::Accessor {
                get: Value::Object(object),
                ..
            },
        ) => Ok(object),
        _ => Err(VmError::invariant("a leaf without its function")),
    }
}

impl Runtime {
    /// Runs the leaf with the number `leaf` for the call with its first
    /// argument at `window` and `argc` arguments (as in
    /// [`crate::vm::call::CallSite`]), if the leaf has this case: writes the
    /// result to the slot `dst` of the value stack and returns true. False
    /// without an effect if not.
    #[inline(never)]
    pub(crate) fn call_leaf(&mut self, leaf: u8, window: usize, argc: usize, dst: usize) -> bool {
        let Some(entry) = LEAVES.get(usize::from(leaf).wrapping_sub(1)) else {
            return false;
        };
        let Runtime { heap, vm, .. } = self;
        let values = vm.stack.call_window(window, argc);
        // (The variant and the payload of a result are written one by one:
        // a whole `Value` that was just put together in memory costs more
        // than the function.)
        let number = match (entry.leaf, values) {
            (Leaf::Heap(run), values) => {
                let countdown = vm.countdown.get();
                let steps = match entry.steps {
                    0 => 0,
                    steps => steps.saturating_mul(argc as u32),
                };
                if countdown <= steps {
                    return false;
                }
                let value = run(heap, values);
                if value.is_empty() {
                    return false;
                }
                vm.countdown.set(countdown - steps);
                return vm.stack.put_in_parts(dst, &value);
            }
            (Leaf::Unary(run), [_, x, ..]) => x.as_number().map(run),
            (Leaf::Binary(run), [_, x, y, ..]) => match (x.as_number(), y.as_number()) {
                (Some(x), Some(y)) => Some(run(x, y)),
                _ => None,
            },
            (Leaf::Test(run), [_, x, ..]) => {
                let Some(x) = x.as_number() else {
                    return false;
                };
                return vm.stack.put(dst, Value::Bool(run(x)));
            }
            _ => None,
        };
        number.is_some_and(|number| vm.stack.put(dst, Value::number(number)))
    }

    /// [`Runtime::call_leaf`] of a getter with the receiver `this`.
    #[inline]
    pub(crate) fn call_getter_leaf(&mut self, leaf: u8, this: Value, dst: usize) -> bool {
        let Some(Leaf::Heap(run)) = LEAVES
            .get(usize::from(leaf).wrapping_sub(1))
            .map(|entry| entry.leaf)
        else {
            return false;
        };
        let value = run(&mut self.heap, &[this]);
        !value.is_empty() && self.vm.stack.put_in_parts(dst, &value)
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

/// (Only for Numbers: the conversion of another argument can have an
/// effect.)
fn hypot(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    hypotenuse(args.iter().map(|value| value.as_number())).map(Value::number)
}

// --- Objects ---

/// `Object(value)` of an object.
fn object(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let value = *args.first()?;
    matches!(value, Value::Object(_)).then_some(value)
}

fn object_is(heap: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let first = args.first().copied().unwrap_or(Value::Undefined);
    heap.same_value(first, second(args)).ok().map(Value::Bool)
}

fn has_own_property(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    own_property(heap, this, args.first())
}

fn has_own(heap: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    own_property(heap, *args.first()?, args.get(1))
}

/// Whether `object` has the own property `key`. Only for an object whose
/// own properties are in the heap, and a key without a conversion.
fn own_property(heap: &mut Heap, object: Value, key: Option<&Value>) -> Option<Value> {
    let (Value::Object(object), Some(key)) = (object, key) else {
        return None;
    };
    match heap.object(object).ok()?.kind {
        ObjectKind::Proxy(_)
        | ObjectKind::WindowProxy(_)
        | ObjectKind::HostExotic(_)
        | ObjectKind::ModuleNamespace(_)
        | ObjectKind::TypedArray(_)
        | ObjectKind::StringWrapper(_) => return None,
        _ => {}
    }
    let key = match *key {
        Value::Int(index) => PropertyKey::Index(u32::try_from(index).ok()?),
        Value::Symbol(symbol) => PropertyKey::Symbol(symbol),
        Value::String(string) if !heap.string(string).ok()?.is_rope() => {
            heap.key_from_string(string).ok()?
        }
        _ => return None,
    };
    let property = heap.get_own_property(object, key).ok()?;
    Some(Value::Bool(property.is_some()))
}

fn get_prototype_of(heap: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let Some(&Value::Object(object)) = args.first() else {
        return None;
    };
    if heap.is_proxy_like(object).ok()? {
        return None;
    }
    let prototype = heap.get_prototype_of(object).ok()?;
    Some(prototype.map_or(Value::Null, Value::Object))
}

/// `Number(value)` of a Number.
fn number(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    args.first()?.as_number().map(Value::number)
}

// --- Strings ---

/// `String(value)` of a string.
fn string(_: &mut Heap, _: Value, args: &[Value]) -> Option<Value> {
    let value = *args.first()?;
    matches!(value, Value::String(_)).then_some(value)
}

fn this_string(_: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    matches!(this, Value::String(_)).then_some(this)
}

fn starts_with(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    part_matches(heap, this, args, |_, _| Some(0))
}

fn ends_with(heap: &mut Heap, this: Value, args: &[Value]) -> Option<Value> {
    part_matches(heap, this, args, usize::checked_sub)
}

/// Whether the only argument, a short string, is in the string `this` at
/// the position that `start` gives for the two lengths (`None`: nowhere).
fn part_matches(
    heap: &Heap,
    this: Value,
    args: &[Value],
    start: fn(usize, usize) -> Option<usize>,
) -> Option<Value> {
    let (Value::String(string), &[Value::String(search)]) = (this, args) else {
        return None;
    };
    let text = heap.string(string).ok()?.as_flat()?;
    let search = heap.string(search).ok()?.as_flat()?;
    if search.len() >= UNITS_PER_STEP {
        return None;
    }
    let region =
        start(text.len(), search.len()).and_then(|start| text.slice(start, start + search.len()));
    Some(Value::Bool(region.is_some_and(|region| region == search)))
}

/// A short text that is in lower case already.
fn to_lower_case(heap: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    let Value::String(string) = this else {
        return None;
    };
    let Str16::Latin1(bytes) = heap.string(string).ok()?.as_flat()? else {
        return None;
    };
    let unchanged = bytes.len() < UNITS_PER_STEP
        && bytes
            .iter()
            .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase());
    unchanged.then_some(this)
}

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

/// A length as a result.
fn count(length: usize) -> Value {
    Value::number(length as f64)
}

fn map_size(heap: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    let table = heap.collection_table(this_map(heap, this)?).ok()??;
    Some(count(table.len()))
}

fn set_size(heap: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    let table = heap.collection_table(this_set(heap, this)?).ok()??;
    Some(count(table.len()))
}

/// (0 for one that is out of the bounds of its buffer.)
fn typed_length(heap: &mut Heap, this: Value, _: &[Value]) -> Option<Value> {
    let Value::Object(object) = this else {
        return None;
    };
    let data = heap.typed_array(object).ok()??;
    Some(count(heap.typed_length(&data).ok()?.unwrap_or(0)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimeConfig;

    /// The values that [`each_leaf_has_the_result_of_its_function`] uses as
    /// `this` and as arguments (new ones for each call), and the calls.
    const SCRIPT: &str = r"
        var rope = 'ab'; for (var i = 0; i < 9; i++) rope = rope + 'cdefghijklmnop' + i;
        var long = 'x'.repeat(200), K = { k: 1 };
        var V = [() => undefined, () => null, () => true, () => 0, () => 1, () => -1, () => -0, () => 2.5,
            () => NaN, () => Infinity, () => 3000000000, () => 'abc', () => 'ABC', () => '\xe9', () => 'a\u20ac',
            () => '', () => 'a', () => '1', () => 'length', () => 'x' + long, () => long, () => rope + 'z',
            () => Symbol.iterator, () => 10n, () => ({ a: 1, 1: 2, [Symbol.iterator]: 3 }), () => [1, 2, 3],
            () => Object.freeze([1, 2]), () => new String('abc'), () => new Number(1), () => new Uint8Array(3),
            () => new Map([[1, 2], ['a', 'b']]), () => new Set([1, 'a']), () => new WeakMap([[K, 1]]), () => K,
            () => new Proxy({ a: 1 }, { getOwnPropertyDescriptor: (t, k) => (log.push(k), Reflect.getOwnPropertyDescriptor(t, k)) }),
            () => new Proxy([], {}), () => function () {}, () => Object.create(null), () => Object.create(new Map),
            () => ({ valueOf() { log.push('valueOf'); return 1; }, toString() { log.push('toString'); return 'a'; } }),
            () => ({ toString() { throw new RangeError('no'); } }), () => /a/, () => Map.prototype, () => String.prototype];
        var log = [];
        function show(v) {
            if (typeof v === 'number') return Object.is(v, -0) ? '-0' : String(v);
            if (typeof v === 'symbol' || typeof v === 'function') return typeof v;
            if (typeof v !== 'object' || v === null) return typeof v + String(v);
            var tag = Object.prototype.toString.call(v);
            return Array.isArray(v) ? tag + v.length + v.map(show).join() : tag;
        }
        function call(F, t, args) {
            log.length = 0;
            var text;
            try {
                var r = args.length === 0 ? F.call(t) : args.length === 1 ? F.call(t, args[0]) : F.call(t, args[0], args[1]);
                text = r === t ? 'this' : args.length && r === args[0] ? 'argument' : show(r);
            } catch (e) { text = e.name + ': ' + e.message; }
            return text + ' ' + log.map(String).join() + ' ' + show(t);
        }
        function all(F) {
            var out = [];
            for (var t of V) {
                out.push(call(F, t(), []));
                for (var a of V) { out.push(call(F, t(), [a()])); out.push(call(F, t(), [a(), 1])); }
                out.push(call(F, t(), ['bc', 3]));
            }
            for (var a of V) for (var b of V) out.push(call(F, undefined, [a(), b()]));
            return out.join('\n');
        }
        // The same with a window and a getter of their own.
        function getters() {
            var out = [], map = new Map([[1, 2]]), set = new Set([1]), typed = new Uint16Array(5);
            var read = { size: o => o.size, length: o => o.length };
            for (var o of [map, set, typed, Object.create(map), Object.create(typed), new Uint8Array(new ArrayBuffer(8), 2)])
                for (var name in read) for (var i = 0; i < 3; i++)
                    try { out.push(show(read[name](o))); } catch (e) { out.push(e.name + ': ' + e.message); }
            return out.join('\n');
        }
    ";

    /// The path of the function in a script.
    fn path(entry: &Entry) -> String {
        let holder = entry
            .holder
            .replace(".[[Prototype]]", "['__proto__']")
            .replace("prototype['__proto__']", "prototype.__proto__");
        match (holder.as_str(), entry.name) {
            (holder, "") => holder.to_owned(),
            ("", name) => name.to_owned(),
            (holder, name) => format!(
                "(d => d.get || d.value)(Object.getOwnPropertyDescriptor({holder}, '{name}'))"
            ),
        }
    }

    /// Each leaf gives the result of its native function, or leaves the call
    /// to it without an effect, and takes the same steps of the countdown:
    /// the same calls in a runtime without leaves.
    #[test]
    fn each_leaf_has_the_result_of_its_function() {
        let mut runtimes = [true, false].map(|leaves| {
            let mut rt = Runtime::new(RuntimeConfig::default()).unwrap();
            rt.eval(SCRIPT).unwrap();
            if !leaves {
                for entry in &LEAVES {
                    let Value::Object(function) = rt.eval(&path(entry)).unwrap() else {
                        panic!("{}", path(entry));
                    };
                    set_number(&mut rt, function, 0).unwrap();
                }
            }
            rt
        });
        let bodies = LEAVES.iter().map(|entry| format!("all({})", path(entry)));
        for body in bodies.chain(["getters()".to_owned()]) {
            let [with, without] = &mut runtimes;
            let [with, without] = [with, without].map(|rt| {
                rt.vm.countdown.set(1_000_000_000);
                let text = rt.eval(&format!("String({body})")).unwrap();
                (rt.to_rust_string(text).unwrap(), rt.vm.countdown.get())
            });
            for (index, (a, b)) in with.0.lines().zip(without.0.lines()).enumerate() {
                assert_eq!(a, b, "case {index} of {body}");
            }
            assert_eq!(with.1, without.1, "the steps of {body}");
        }
    }
}
