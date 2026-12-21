//! Deterministic wait/pause helpers for asynchronous render tests.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Waits on a condition variable until `predicate` holds or `timeout` expires.
pub(crate) fn wait_until(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    if predicate() {
        return true;
    }
    let pair = (Mutex::new(()), Condvar::new());
    let mut guard = pair
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let attempts = usize::try_from(timeout.as_millis())
        .unwrap_or(usize::MAX)
        .max(1);
    for _ in 0..attempts {
        let (next, _) = pair
            .1
            .wait_timeout(guard, Duration::from_millis(1))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next;
        if predicate() {
            return true;
        }
    }
    predicate()
}

/// Pauses the current test thread through a condition-variable timeout.
pub(crate) fn pause(duration: Duration) {
    let pair = (Mutex::new(()), Condvar::new());
    let guard = pair
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = pair.1.wait_timeout(guard, duration);
}

use std::cell::Cell;

/// Iteration-count timeout source replacing wall-clock deadlines in tests.
pub(crate) struct Deadline {
    remaining: Cell<usize>,
}

impl Deadline {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            remaining: Cell::new(
                usize::try_from(timeout.as_millis())
                    .unwrap_or(usize::MAX)
                    .max(1),
            ),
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
