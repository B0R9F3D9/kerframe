//! Background privacy/pacing coordinator for `GpuContext` jobs.

use std::sync::{Condvar, Mutex, PoisonError};

struct BackgroundState {
    credit: bool,
    running: bool,
    foreground_active: bool,
    closed: bool,
}

struct RunningGuard<'a> {
    pacer: &'a BackgroundPacer,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .pacer
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.running = false;
        self.pacer.ready.notify_all();
    }
}

/// Serializes optional background GPU work: paced to one submission per foreground frame
/// while foreground is active, and serialized only by `running` during idle.
pub(crate) struct BackgroundPacer {
    state: Mutex<BackgroundState>,
    ready: Condvar,
}

impl BackgroundPacer {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(BackgroundState {
                credit: true,
                running: false,
                foreground_active: false,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn run<R>(&self, job: impl FnOnce() -> R) -> Option<R> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.closed {
                return None;
            }
            if !state.running && (!state.foreground_active || state.credit) {
                break;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.foreground_active {
            state.credit = false;
        }
        state.running = true;
        drop(state);
        let guard = RunningGuard { pacer: self };
        let result = job();
        drop(guard);
        Some(result)
    }

    pub(crate) fn foreground_frame(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.credit = true;
        self.ready.notify_all();
    }

    pub(crate) fn set_foreground_active(&self, active: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.foreground_active != active {
            state.foreground_active = active;
            state.credit = false;
            self.ready.notify_all();
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        self.ready.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn pacing_state(&self) -> (bool, bool) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.foreground_active, state.credit)
    }
}
