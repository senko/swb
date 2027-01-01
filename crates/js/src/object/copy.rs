//! Copies of the own properties of a plain object: object spread and rest
//! (`CopyDataProperties`, ECMA-262 §7.3.25) and `Object.assign`
//! (§20.1.2.1).
//!
//! Both read each own enumerable property of the source in the order of
//! its keys. For a *plain source* no read has an effect and the order is
//! the one of the shape, so the steps need no key list and no lookups: an
//! ordinary object without elements, with a shared shape that holds data
//! properties with string keys only. A plain source stays one while no
//! script runs.

use crate::error::{Error, Result};
use crate::heap::{Gc, Heap};
use crate::object::property::Flags;
use crate::object::{Elements, Object, ObjectKind, Shape, ShapeKind};
use crate::string::PropertyKey;
use crate::value::Value;

/// The flags of a property that `CreateDataProperty` makes.
const DEFAULT: Flags = Flags::data(true, true, true);

/// A plain source (see the module comment).
#[derive(Clone, Copy)]
pub(crate) struct PlainSource {
    object: Gc<Object>,
    shape: Gc<Shape>,
    /// The number of its properties.
    pub(crate) len: u32,
    /// All of them are writable, enumerable and configurable.
    default: bool,
}

impl Heap {
    /// `object` as a plain source, if it is one.
    pub(crate) fn plain_source(&self, object: Gc<Object>) -> Result<Option<PlainSource>> {
        let record = self.object(object)?;
        if !matches!(record.kind, ObjectKind::Ordinary)
            || !matches!(&record.elements, Elements::Dense(values) if values.is_empty())
        {
            return Ok(None);
        }
        let shape = self.arenas.shapes.get(record.shape)?;
        let ShapeKind::Shared(shared) = &shape.kind else {
            return Ok(None);
        };
        let mut default = true;
        for entry in shape.entries(&self.arenas.key_lists)? {
            if entry.key.is_symbol() || entry.flags.accessor() {
                return Ok(None);
            }
            default &= entry.flags == DEFAULT;
        }
        if record.slots.iter().any(|value| value.is_internal()) {
            return Ok(None);
        }
        Ok(Some(PlainSource {
            object,
            shape: record.shape,
            len: shared.len,
            default,
        }))
    }

    /// The property at the position `index` of a plain source, `None` if
    /// it is not enumerable. No script ran since [`Heap::plain_source`].
    #[inline]
    pub(crate) fn plain_property(
        &self,
        source: PlainSource,
        index: u32,
    ) -> Result<Option<(PropertyKey, Value)>> {
        let shape = self.arenas.shapes.get(source.shape)?;
        let entry = shape
            .entries(&self.arenas.key_lists)?
            .get(index as usize)
            .ok_or(Error::invariant("a plain source lost a property"))?;
        if !entry.flags.enumerable() {
            return Ok(None);
        }
        let value = self
            .object(source.object)?
            .slots
            .get(entry.slot as usize)
            .ok_or(Error::invariant("a shape entry outside the slots"))?;
        Ok(Some((entry.key, *value)))
    }

    /// Gives `target` all properties of a plain source in one step: the
    /// shape and a copy of the slots. Returns false, with nothing changed,
    /// unless `target` is an extensible ordinary object without
    /// properties that has the prototype of the source and is no prototype
    /// that the caches watch, and every property has the default
    /// attributes. Never collects.
    pub(crate) fn take_plain(&mut self, target: Gc<Object>, source: PlainSource) -> Result<bool> {
        let record = self.object(target)?;
        let (shape, from) = (
            self.arenas.shapes.get(record.shape)?,
            self.arenas.shapes.get(source.shape)?,
        );
        let empty = matches!(&shape.kind, ShapeKind::Shared(shared) if shared.len == 0);
        if !source.default
            || !empty
            || shape.proto != from.proto
            || record.watched
            || !record.extensible
            || !matches!(record.kind, ObjectKind::Ordinary)
        {
            return Ok(false);
        }
        let values = self.object(source.object)?.slots.clone();
        self.charge(size_of_val(values.as_slice()));
        let record = self.object_mut(target)?;
        record.slots = values;
        record.shape = source.shape;
        Ok(true)
    }
}
