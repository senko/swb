//! The value stack ([`ValueStack`]): the register windows of all frames,
//! with the windows of the calls between them (ADR 0026 sections 5 and 19).
//!
//! The values up to the top are in use and roots of the collector. The
//! stack keeps the slots above the top from earlier calls, so that a call
//! only fills the registers of its own window and moves the top. What a
//! slot above the top holds is stale: nobody reads it, and each way to
//! raise the top writes the slots first.

// The functions are parts of the interpreter loop's machine code.
#![allow(clippy::inline_always)]

use std::ops::{Deref, DerefMut};

use crate::value::Value;

/// The value stack: a slice of the values in use (`Deref`).
#[derive(Default)]
pub(crate) struct ValueStack {
    values: Vec<Value>,
    /// The number of values in use, at most `values.len()`.
    top: usize,
}

impl Deref for ValueStack {
    type Target = [Value];

    #[inline(always)]
    fn deref(&self) -> &[Value] {
        self.values.get(..self.top).unwrap_or_default()
    }
}

impl DerefMut for ValueStack {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        self.values.get_mut(..self.top).unwrap_or_default()
    }
}

impl ValueStack {
    /// The number of values.
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.top
    }

    /// The slots from `base` on: the registers of the top frame, whose
    /// window starts there. (The slice goes on above the top; the verifier
    /// keeps the registers of the code in the window.)
    #[inline(always)]
    pub(crate) fn window_mut(&mut self, base: usize) -> &mut [Value] {
        self.values.get_mut(base..).unwrap_or_default()
    }

    /// Cuts the stack to `len` values, if it is longer.
    #[inline(always)]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.top = self.top.min(len);
    }

    /// Makes the stack end at `top`: cuts it, or adds `undefined`.
    #[inline(always)]
    pub(crate) fn set_top(&mut self, top: usize) {
        if top > self.top {
            self.clear_to(self.top, top);
        }
        self.top = top;
    }

    /// Makes the stack end at `top`, with `undefined` in the slots from
    /// `start` on; the slots below `start` stay (`start` is at most the
    /// present top and at most `top`).
    #[inline(always)]
    pub(crate) fn clear_from(&mut self, start: usize, top: usize) {
        self.clear_to(start, top);
        self.top = top;
    }

    /// Writes `undefined` to the slots from `start` to `end`.
    #[inline(always)]
    fn clear_to(&mut self, start: usize, end: usize) {
        if end > self.values.len() {
            self.grow(end);
        }
        for slot in self.values.get_mut(start..end).unwrap_or_default() {
            *slot = Value::Undefined;
        }
    }

    /// Makes room for `len` values.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, len: usize) {
        self.values.resize(len, Value::Undefined);
    }

    /// Adds a value.
    #[inline]
    pub(crate) fn push(&mut self, value: Value) {
        self.extend_from_slice(&[value]);
    }

    /// Adds values.
    #[inline]
    pub(crate) fn extend_from_slice(&mut self, values: &[Value]) {
        let top = self.top + values.len();
        if top > self.values.len() {
            self.grow(top);
        }
        if let Some(slots) = self.values.get_mut(self.top..top) {
            slots.copy_from_slice(values);
            self.top = top;
        }
    }
    /// Adds copies of the values in `range`.
    #[inline]
    pub(crate) fn extend_from_within(&mut self, range: std::ops::Range<usize>) {
        let (top, count) = (self.top, range.len());
        self.clear_from(top, top + count);
        if range.end <= top {
            self.values.copy_within(range, top);
        }
    }
}
