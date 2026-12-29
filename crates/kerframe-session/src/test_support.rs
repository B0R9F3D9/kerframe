//! Deterministic pause and wait helpers shared by session tests.

use std::cell::Cell;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

pub(crate) fn pause(duration: Duration) {
    let pair = (Mutex::new(()), Condvar::new());
    let guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = pair.1.wait_timeout(guard, duration);
}

pub(crate) fn wait_until(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    if predicate() {
        return true;
    }
    let pair = (Mutex::new(()), Condvar::new());
    let mut guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
    let budget = timeout.as_millis().max(1) as usize;
    for _ in 0..budget {
        let (next, _) = pair
            .1
            .wait_timeout(guard, Duration::from_millis(1))
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
        if predicate() {
            return true;
        }
    }
    predicate()
}

pub(crate) struct Deadline {
    remaining: Cell<usize>,
}

impl Deadline {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            remaining: Cell::new(timeout.as_millis().max(1) as usize),
        }
    }

    pub(crate) fn expired(&self) -> bool {
        let remaining = self.remaining.get();
        if remaining == 0 {
            return true;
        }
        self.remaining.set(remaining - 1);
        false
    }
}

pub(crate) fn deadline(timeout: Duration) -> Deadline {
    Deadline::new(timeout)
}
