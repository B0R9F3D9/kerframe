//! Deterministic pause and wait helpers shared by design tests.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

pub(crate) fn pause(duration: Duration) {
    let pair = (Mutex::new(()), Condvar::new());
    let guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = pair.1.wait_timeout(guard, duration);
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

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn tempdir() -> std::io::Result<TempDir> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "kerframe-design-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}
