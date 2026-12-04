//! A gate that a stalling test source waits at (the pipeline thread tests and
//! the live backlog tests).

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

/// A gate that a stalling source waits at. A cancelled gate fails the
/// waiting read (the pipeline closes); one that ignores cancels holds the
/// read until it opens (a read that does not return).
#[derive(Default)]
pub(crate) struct Gate {
    /// (open, cancelled).
    state: Mutex<(bool, bool)>,
    cv: Condvar,
    reached: AtomicBool,
}

impl Gate {
    pub(crate) fn open(&self) {
        self.state.lock().expect("lock").0 = true;
        self.cv.notify_all();
    }

    pub(crate) fn cancel(&self) {
        self.state.lock().expect("lock").1 = true;
        self.cv.notify_all();
    }

    /// Whether a read has waited at the gate.
    pub(crate) fn reached(&self) -> bool {
        self.reached.load(Ordering::SeqCst)
    }

    /// Whether the gate is open.
    pub(crate) fn is_open(&self) -> bool {
        self.state.lock().expect("lock").0
    }

    /// Waits until the gate opens; fails when it is cancelled.
    pub(crate) fn pass(&self) -> io::Result<()> {
        self.reached.store(true, Ordering::SeqCst);
        let guard = self.state.lock().expect("lock");
        let guard = self
            .cv
            .wait_while(guard, |(open, cancelled)| !*open && !*cancelled)
            .expect("lock");
        if guard.1 {
            // Not `Interrupted`: that one means "read again".
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "cancelled",
            ));
        }
        Ok(())
    }
}
