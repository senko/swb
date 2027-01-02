//! The trees of the last scripts, for the functions that compile at their first call (ADR 0081
//! section 5).
//!
//! Most functions that run at all run soon after their script. So a runtime keeps the tree of each
//! script that it compiled, without what only the parse needs ([`swb_js_syntax::Script::trim`]), and
//! a first call takes its function from the tree (`compiler/lazy.rs`). The trees are dropped in the
//! order of their scripts when they pass [`MAX_KEPT_TREES`], and all of them when no script has
//! come for [`STAY`] ([`Runtime::drop_old_trees`], which the host calls from its loop); a later
//! first call parses the function's text again. The code is the same in both cases.
//!
//! The trees do not count in the heap, since the collector cannot free them. A page can make many
//! runtimes (frames of other origins, workers), so the trees of all runtimes of the process share
//! one bound ([`TreeBudget`]); a runtime that finds no room there keeps no tree.

use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::bytecode::Source;
use crate::compiler::ParsedScript;
use crate::prepared::MAX_KEPT_TREES;
use crate::runtime::Runtime;

/// The most bytes of trees that all runtimes of the process keep.
const MAX_PROCESS_TREES: usize = 32 << 20;

/// How long the trees stay after the last script.
const STAY: Duration = Duration::from_secs(10);

/// The bytes of trees that all runtimes of the process keep.
static PROCESS: TreeBudget = TreeBudget::new(MAX_PROCESS_TREES);

/// A bound that several runtimes share.
#[derive(Debug)]
pub(crate) struct TreeBudget {
    used: AtomicUsize,
    limit: usize,
}

impl TreeBudget {
    pub(crate) const fn new(limit: usize) -> Self {
        TreeBudget {
            used: AtomicUsize::new(0),
            limit,
        }
    }

    /// Counts `bytes`, or returns false if they do not fit.
    fn reserve(&self, bytes: usize) -> bool {
        // Only the sum matters: no other memory depends on the order.
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&sum| sum <= self.limit)
            })
            .is_ok()
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// The sources with a tree, the oldest first.
#[derive(Debug)]
pub(crate) struct KeptTrees {
    sources: VecDeque<(Weak<Source>, usize)>,
    bytes: usize,
    budget: &'static TreeBudget,
    /// When the last one came.
    last: Option<Instant>,
}

impl Default for KeptTrees {
    fn default() -> Self {
        KeptTrees::with_budget(&PROCESS)
    }
}

impl Drop for KeptTrees {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

impl KeptTrees {
    pub(crate) fn with_budget(budget: &'static TreeBudget) -> Self {
        KeptTrees {
            sources: VecDeque::new(),
            bytes: 0,
            budget,
            last: None,
        }
    }

    /// Puts `tree` (of `size` bytes) into its source; the oldest trees past the limits go.
    pub(crate) fn keep(&mut self, source: &Rc<Source>, tree: Rc<ParsedScript>, size: usize) {
        if size > MAX_KEPT_TREES {
            return;
        }
        while self.bytes > MAX_KEPT_TREES - size && self.drop_oldest() {}
        while !self.budget.reserve(size) {
            if !self.drop_oldest() {
                return;
            }
        }
        source.set_tree(Some(tree));
        self.sources.push_back((Rc::downgrade(source), size));
        self.bytes += size;
        self.last = Some(Instant::now());
    }

    fn drop_oldest(&mut self) -> bool {
        let Some((source, size)) = self.sources.pop_front() else {
            return false;
        };
        if let Some(source) = source.upgrade() {
            source.set_tree(None);
        }
        self.bytes -= size;
        self.budget.release(size);
        true
    }
}

impl Runtime {
    /// Drops the trees that the runtime keeps for the first calls of functions.
    pub fn drop_kept_trees(&mut self) {
        while self.vm.kept_trees.drop_oldest() {}
        self.vm.kept_trees.last = None;
    }

    /// [`Runtime::drop_kept_trees`] if the last script came 10 s before `now` or earlier. Returns
    /// when to call it again, if there are trees.
    pub fn drop_old_trees(&mut self, now: Instant) -> Option<Instant> {
        let due = self.vm.kept_trees.last? + STAY;
        if due > now {
            return Some(due);
        }
        self.drop_kept_trees();
        None
    }

    /// The bytes of the trees that the runtime keeps (for tests and measurements).
    pub fn kept_tree_bytes(&self) -> usize {
        self.vm.kept_trees.bytes
    }
}
