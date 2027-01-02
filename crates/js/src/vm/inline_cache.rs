//! The miss paths of the interpreter's inline caches (ADR 0026 section
//! 15, M7 13a): the access by the general lookup, and the new entry of
//! the site. The entries and their checks are in `object/cache.rs`, the
//! global entries in `global.rs`.
//!
//! A miss walks the chain once: the walk that gives the result also
//! gives the entry, so a site that sees many shapes costs about as much
//! as an access without caches.

use crate::bytecode::FunctionCode;
use crate::heap::{Gc, Heap};
use crate::object::{GetResult, Object, ObjectKind, SetPlan, Shape, SharedUse, SiteCache};
use crate::runtime::Runtime;
use crate::string::PropertyKey;
use crate::value::Value;
use crate::vm::Intrinsic;
use crate::vm::property::{Lookup, SetOutcome};
use crate::vm::{VmError, VmResult};

/// The value of the named property of `site` of `object` through the shared
/// entries, after a miss of the entry of the site; the site gets the
/// entry. `None`, without an effect, when there is none and for a getter or
/// a proxy.
#[inline(never)]
pub(super) fn shared_value(
    heap: &Heap,
    code: &FunctionCode,
    site: u32,
    object: Gc<Object>,
) -> Option<Value> {
    let key = *code.sites.get(site as usize)?;
    let entry = heap.shared_entry(SharedUse::Read, object, key);
    let value = match heap.cached_own_value(object, entry).ok()? {
        Some(value) => value,
        None => match heap.cached_get(object, entry).ok()?? {
            GetResult::Value(value) => value,
            _ => return None,
        },
    };
    code.replace_cache(site, entry);
    Some(value)
}

/// The function that `object.name(...)` calls, through the cache entry of
/// the site or a shared entry, if no getter gives it.
#[inline(never)]
pub(super) fn method_value(
    heap: &Heap,
    code: &FunctionCode,
    site: u32,
    object: Gc<Object>,
) -> Option<Value> {
    let entry = code.cache(site);
    match heap.cached_own_value(object, entry).ok()? {
        Some(value) => Some(value),
        None => match heap.cached_get(object, entry).ok()? {
            Some(GetResult::Value(value)) => Some(value),
            Some(_) => None,
            None => shared_value(heap, code, site, object),
        },
    }
}

impl Runtime {
    /// Stores `entry` as the cache entry of `site` of `code` (nothing for
    /// `Empty`: the old entry stays, it still hits for its own shape; and
    /// nothing for an entry of an exhausted epoch).
    pub(crate) fn fill_cache(&mut self, code: &FunctionCode, site: u32, entry: SiteCache) {
        if matches!(entry, SiteCache::Empty) || entry.exhausted() {
            return;
        }
        let bytes = code.fill_cache(site, entry);
        self.heap.charge(bytes);
    }

    /// The write of a data property at `site` of `object` through the shared
    /// entries, after a miss of the entry of the site; the site gets the
    /// entry. False, with nothing written, when there is none and for a
    /// setter or a proxy. Can collect.
    #[inline(never)]
    pub(super) fn shared_write(
        &mut self,
        code: &FunctionCode,
        site: u32,
        object: Gc<Object>,
        value: Value,
    ) -> VmResult<bool> {
        let Some(&key) = code.sites.get(site as usize) else {
            return Ok(false);
        };
        let entry = self.heap.shared_entry(SharedUse::Write, object, key);
        let written = match entry {
            SiteCache::Own { .. } => self.heap.cached_own_write(object, entry, value)?,
            SiteCache::Add { to, .. } => {
                self.heap.cached_set(object, entry)? == Some(SetPlan::Add)
                    && self
                        .heap
                        .add_by_transition(object, to, value, Value::Undefined, &self.vm)?
            }
            _ => false,
        };
        if written {
            code.replace_cache(site, entry);
        }
        Ok(written)
    }

    /// `object.key` (a string or symbol key) after a miss of the entry of
    /// `site`: the heap's `[[Get]]` and the new entry.
    #[inline(never)]
    pub(crate) fn get_named_miss(
        &mut self,
        code: &FunctionCode,
        site: u32,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> VmResult<GetResult> {
        let (found, entry) = self.get_shared(object, key)?;
        self.fill_cache(code, site, entry);
        Ok(found)
    }

    /// The heap's `[[Get]]` of a string or symbol key and its cache entry,
    /// from the shared entries or by a walk.
    #[inline]
    pub(crate) fn get_shared(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> VmResult<(GetResult, SiteCache)> {
        let entry = self.heap.shared_entry(SharedUse::Read, object, key);
        if let Some(value) = self.heap.cached_own_value(object, entry)? {
            return Ok((GetResult::Value(value), entry));
        }
        if let Some(found) = self.heap.cached_get(object, entry)? {
            return Ok((found, entry));
        }
        let (found, entry) = self.heap.get_for_cache(object, key)?;
        self.heap.share_entry(SharedUse::Read, key, entry);
        Ok((found, entry))
    }

    /// The prototype object that a primitive base reads through: the
    /// `String.prototype`, `Number.prototype` or `Boolean.prototype` of
    /// the running realm; `None` for other values.
    #[inline]
    pub(crate) fn primitive_proto(&self, base: Value) -> Option<Gc<Object>> {
        let which = match base {
            Value::String(_) => Intrinsic::StringPrototype,
            Value::Int(_) | Value::Double(_) => Intrinsic::NumberPrototype,
            Value::Bool(_) => Intrinsic::BooleanPrototype,
            _ => return None,
        };
        self.vm
            .realms
            .get(self.current_realm() as usize)?
            .intrinsic(which)
    }

    /// `base.key` for a primitive base after a miss of the entry of `site`:
    /// the general read, and a new entry when the property is a data
    /// property of the prototype object itself (the usual method).
    #[inline(never)]
    pub(crate) fn get_primitive_miss(
        &mut self,
        code: &FunctionCode,
        site: u32,
        base: Value,
        key: PropertyKey,
    ) -> VmResult<Lookup> {
        let found = self.get_primitive_property(base, key)?;
        // The own `length` and indices of a string come first; they give
        // no entry.
        let is_string = matches!(base, Value::String(_));
        if is_string && key == PropertyKey::String(self.heap.length_atom()) {
            self.fill_cache(code, site, SiteCache::StringLength);
            return Ok(found);
        }
        let own_of_string = is_string && matches!(key, PropertyKey::Index(_));
        if !own_of_string && let Some(proto) = self.primitive_proto(base) {
            let entry = self.heap.primitive_entry(proto, key)?;
            self.fill_cache(code, site, entry);
        }
        Ok(found)
    }

    /// `object.key = value` after a miss of the entry of `site`: the plan
    /// of one walk, carried out, and the new entry; the general `PutValue`
    /// for everything that the plan does not cover.
    #[inline(never)]
    pub(crate) fn set_named_miss(
        &mut self,
        code: &FunctionCode,
        site: u32,
        (object, key, value): (Gc<Object>, PropertyKey, Value),
        strict: bool,
    ) -> VmResult<SetOutcome> {
        // The entry is complete before any script runs (a setter; the
        // general write runs after the fill): a change that such a script
        // makes leaves the entry with an old shape or epoch, so the entry
        // cannot go stale.
        let (outcome, entry) = self.set_shared(object, key, value)?;
        self.fill_cache(code, site, entry);
        match outcome {
            Some(outcome) => Ok(outcome),
            None => self.put_value_general(object.into(), key, value, strict),
        }
    }

    /// `object.key = value` of a string or symbol key and its cache entry,
    /// from the shared entries or by a walk. `None`, with nothing written,
    /// when the write needs the general `PutValue` (the entry is for a
    /// proxy receiver then, or `Empty`).
    pub(crate) fn set_shared(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> VmResult<(Option<SetOutcome>, SiteCache)> {
        let setter_call = |setter| SetOutcome::Setter {
            setter,
            receiver: object.into(),
        };
        let entry = self.heap.shared_entry(SharedUse::Write, object, key);
        if self.heap.cached_own_write(object, entry, value)? {
            return Ok((Some(SetOutcome::Done), entry));
        }
        match self.heap.cached_set(object, entry)? {
            Some(SetPlan::Setter(setter)) => return Ok((Some(setter_call(setter)), entry)),
            Some(SetPlan::Add) => {
                let keep = crate::object::key_value(key);
                if let SiteCache::Add { to, .. } = entry
                    && self
                        .heap
                        .add_by_transition(object, to, value, keep, &self.vm)?
                {
                    return Ok((Some(SetOutcome::Done), entry));
                }
            }
            _ => {}
        }
        let epoch = self.heap.watch_epoch();
        let (plan, mut entry) = self.heap.set_plan(object, key)?;
        let outcome = match plan {
            SetPlan::Own(slot) => {
                match self.heap.object_mut(object)?.slots.get_mut(slot as usize) {
                    Some(stored) => *stored = value,
                    None => return Err(VmError::invariant("a shape entry outside the slots")),
                }
                Some(SetOutcome::Done)
            }
            SetPlan::Setter(setter) => Some(setter_call(setter)),
            SetPlan::Add => {
                entry = self.heap.add_entry(object, key, value, epoch, &self.vm)?;
                Some(SetOutcome::Done)
            }
            SetPlan::TargetSlot { .. } => {
                return Err(VmError::invariant("a target slot in the plan of a miss"));
            }
            SetPlan::General => None,
        };
        self.heap.share_entry(SharedUse::Write, key, entry);
        Ok((outcome, entry))
    }

    /// `CreateDataProperty(target, key, value)` of a string or symbol key
    /// for a fresh ordinary object (an object literal, the object of a
    /// rest), through the shared entries of the writes: an entry for an add
    /// says that the object does not have the key.
    pub(crate) fn create_keyed(
        &mut self,
        target: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> VmResult<()> {
        let entry = self.heap.shared_entry(SharedUse::Write, target, key);
        if let SiteCache::Add { to, .. } = entry
            && let Some(SetPlan::Add) = self.heap.cached_set(target, entry)?
        {
            let keep = crate::object::key_value(key);
            if self
                .heap
                .add_by_transition(target, to, value, keep, &self.vm)?
            {
                return Ok(());
            }
        }
        let epoch = self.heap.watch_epoch();
        if let (SetPlan::Add, _) = self.heap.set_plan(target, key)? {
            let entry = self.heap.add_entry(target, key, value, epoch, &self.vm)?;
            self.heap.share_entry(SharedUse::Write, key, entry);
            return Ok(());
        }
        Ok(self
            .heap
            .create_fresh_data_property(target, key, value, &self.vm)?)
    }

    /// `[[Get]]` of a string or symbol key that no site has an entry for (a
    /// computed key, the reads of the built-in functions), through the
    /// shared entries. An object in dictionary mode finds the key in its own
    /// table as fast, and such objects have so many keys that they would
    /// push the other entries out.
    #[inline]
    pub(crate) fn get_keyed(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> VmResult<GetResult> {
        let entry = self.heap.shared_entry(SharedUse::Read, object, key);
        if let Some(value) = self.heap.cached_own_value(object, entry)? {
            return Ok(GetResult::Value(value));
        }
        if let Some(found) = self.heap.cached_get(object, entry)? {
            return Ok(found);
        }
        self.get_keyed_miss(object, key)
    }

    /// [`Runtime::get_keyed`] without a shared entry.
    #[inline(never)]
    fn get_keyed_miss(&mut self, object: Gc<Object>, key: PropertyKey) -> VmResult<GetResult> {
        if self.heap.in_dictionary_mode(object)? {
            return Ok(self.heap.get(object, key, object.into())?);
        }
        let (found, entry) = self.heap.get_for_cache(object, key)?;
        self.heap.share_entry(SharedUse::Read, key, entry);
        Ok(found)
    }

    /// `HasProperty(object, key)` of a string or symbol key through the
    /// shared entries of the reads.
    pub(crate) fn has_keyed(&mut self, object: Gc<Object>, key: PropertyKey) -> VmResult<bool> {
        let entry = self.heap.shared_entry(SharedUse::Read, object, key);
        if let Some(found) = self.heap.cached_has(object, entry)? {
            return Ok(found);
        }
        if !self.heap.in_dictionary_mode(object)? {
            let (_, entry) = self.heap.get_for_cache(object, key)?;
            self.heap.share_entry(SharedUse::Read, key, entry);
            if let Some(found) = self.heap.cached_has(object, entry)? {
                return Ok(found);
            }
        }
        self.has_property(object, key)
    }

    /// The shape of the object literal of `NewLiteral` at `site` after a
    /// miss of its entry: the keys `sites[site..site + count]` from the
    /// root shape of `proto`, and the new entry.
    #[inline(never)]
    pub(crate) fn literal_shape_miss(
        &mut self,
        code: &FunctionCode,
        site: u32,
        count: u16,
        proto: Gc<Object>,
    ) -> VmResult<Gc<Shape>> {
        let start = site as usize;
        let keys = code
            .sites
            .get(start..start + usize::from(count))
            .ok_or(VmError::invariant("literal sites outside the table"))?;
        let shape = self
            .heap
            .literal_shape(proto, keys)?
            .ok_or(VmError::invariant("a literal key that a shape cannot hold"))?;
        self.fill_cache(code, site, SiteCache::Literal { proto, shape });
        Ok(shape)
    }

    /// A new object of an object literal with the shape `shape` of `count`
    /// data properties, all `undefined` until `InitSlot` sets them.
    pub(crate) fn new_literal_object(
        &mut self,
        shape: Gc<Shape>,
        count: u16,
    ) -> VmResult<Gc<Object>> {
        let slots = vec![Value::Undefined; usize::from(count)];
        Ok(self
            .heap
            .new_object_with_shape(shape, slots, Vec::new(), ObjectKind::Ordinary)?)
    }
}

impl Runtime {
    /// The value of a property of a primitive through a cache entry: the
    /// length of a string, a data property of the prototype object.
    #[inline(never)]
    pub(super) fn cached_primitive_value(
        &self,
        target: Value,
        entry: SiteCache,
    ) -> VmResult<Option<Value>> {
        if let (SiteCache::StringLength, Value::String(string)) = (entry, target) {
            let length = self.heap.string(string)?.len();
            return Ok(Some(Value::number(length as f64)));
        }
        if let SiteCache::PrimitiveOwn { .. } = entry
            && let Some(proto) = self.primitive_proto(target)
        {
            return Ok(self.heap.cached_primitive_get(proto, entry)?);
        }
        Ok(None)
    }
}
