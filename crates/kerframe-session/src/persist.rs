//! Single-writer latest-wins background persistence for small session files
//! (`settings.json`, `ui_layout.json`).
//!
//! Submitting a newer value while an older write is in flight replaces the pending snapshot.
//! Only one writer thread runs at a time and it always writes the newest submitted value last,
//! so rapid changes or window shutdown cannot let a stale snapshot overwrite a newer one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

static ATOMIC_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` atomically to `path` via a sibling temporary file, `sync_all` and rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| Path::new("."), |parent| parent);
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err("destination file name is invalid".to_owned());
    };
    let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let result = (|| -> Result<(), String> {
        std::fs::write(&temp, bytes).map_err(|error| error.to_string())?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&temp)
            .map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Submits a cloned value to an optional latest-wins writer.
pub fn schedule_latest<T: Clone + Send + 'static>(writer: Option<&LatestFileWriter<T>>, value: &T) {
    if let Some(writer) = writer {
        writer.submit(value.clone());
    }
}

type SaveFn<T> = Arc<dyn Fn(&T, &Path) -> Result<(), String> + Send + Sync>;

struct WriterState<T> {
    latest: Option<(u64, T)>,
    next_seq: u64,
    written_seq: u64,
    running: bool,
    last_error: Option<String>,
}

struct WriterInner<T> {
    path: PathBuf,
    save: SaveFn<T>,
    state: Mutex<WriterState<T>>,
    idle: Condvar,
}

/// Serialized latest-wins writer that never blocks the caller while saving.
pub struct LatestFileWriter<T: Clone + Send + 'static> {
    inner: Arc<WriterInner<T>>,
}

impl<T: Clone + Send + 'static> Clone for LatestFileWriter<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: Clone + Send + 'static> LatestFileWriter<T> {
    pub fn new(
        path: PathBuf,
        save: impl Fn(&T, &Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(WriterInner {
                path,
                save: Arc::new(save),
                state: Mutex::new(WriterState {
                    latest: None,
                    next_seq: 0,
                    written_seq: 0,
                    running: false,
                    last_error: None,
                }),
                idle: Condvar::new(),
            }),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Queues `value` as the newest snapshot. Returns the monotonically increasing sequence.
    pub fn submit(&self, value: T) -> u64 {
        let (spawn, seq) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let seq = state.next_seq.wrapping_add(1).max(1);
            state.next_seq = seq;
            state.latest = Some((seq, value));
            let spawn = if state.running {
                false
            } else {
                state.running = true;
                true
            };
            (spawn, seq)
        };
        if spawn {
            let inner = Arc::clone(&self.inner);
            let _ = std::thread::Builder::new()
                .name("kerframe-config-writer".to_owned())
                .spawn(move || writer_loop(&inner));
        }
        seq
    }

    /// Sequence of the most recently submitted snapshot.
    #[must_use]
    pub fn last_submitted_seq(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_seq
    }

    /// Sequence of the most recently persisted snapshot.
    #[must_use]
    pub fn written_seq(&self) -> u64 {
        self.inner.inner_state_written_seq()
    }

    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_error
            .clone()
    }

    /// Waits until the background writer has persisted the latest submitted value.
    #[must_use]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while state.running || state.latest.is_some() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, result) = self
                .inner
                .idle
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if result.timed_out() && (state.running || state.latest.is_some()) {
                return false;
            }
        }
        true
    }

    /// Synchronously persists any pending latest snapshot and waits for an in-flight write.
    /// Used on window close so the final layout/settings are on disk before exit.
    pub fn flush_blocking(&self) -> Result<(), String> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while state.running {
            state = self
                .inner
                .idle
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let pending = state.latest.take();
        let seq = pending.as_ref().map(|(seq, _)| *seq);
        let value = pending.map(|(_, value)| value);
        drop(state);
        if let Some(value) = value {
            let result = (self.inner.save)(&value, &self.inner.path);
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match result {
                Ok(()) => {
                    state.written_seq = seq.unwrap_or(state.written_seq);
                    state.last_error = None;
                    return Ok(());
                }
                Err(error) => {
                    state.last_error = Some(error.clone());
                    return Err(error);
                }
            }
        }
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &state.last_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

impl<T: Clone + Send + 'static> WriterInner<T> {
    fn inner_state_written_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .written_seq
    }
}

fn writer_loop<T: Clone + Send + 'static>(inner: &Arc<WriterInner<T>>) {
    loop {
        let next = {
            let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            match state.latest.take() {
                Some((seq, value)) if seq > state.written_seq => Some((seq, value)),
                Some((seq, _)) => {
                    state.written_seq = state.written_seq.max(seq);
                    None
                }
                None => {
                    state.running = false;
                    inner.idle.notify_all();
                    return;
                }
            }
        };
        let Some((seq, value)) = next else {
            continue;
        };
        let result = (inner.save)(&value, &inner.path);
        let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(()) => {
                state.written_seq = state.written_seq.max(seq);
                state.last_error = None;
            }
            Err(error) => {
                state.last_error = Some(error);
                state.written_seq = state.written_seq.max(seq);
            }
        }
        // Re-check pending values; if none, clear running in the next loop iteration.
        if state.latest.is_none() {
            state.running = false;
            inner.idle.notify_all();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LatestFileWriter;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::Duration;

    fn pause(duration: Duration) {
        let pair = (Mutex::new(()), Condvar::new());
        let guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = pair.1.wait_timeout(guard, duration);
    }

    #[test]
    fn rapid_submissions_write_latest_first_and_never_reorder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("value.txt");
        let writes = Arc::new(Mutex::new(Vec::<u32>::new()));
        let writes_clone = Arc::clone(&writes);
        let writer = LatestFileWriter::new(path.clone(), move |value: &u32, path| {
            pause(Duration::from_millis(5));
            writes_clone.lock().unwrap().push(*value);
            std::fs::write(path, value.to_string()).map_err(|e| e.to_string())
        });
        let mut seqs = Vec::new();
        for value in 0..50u32 {
            seqs.push(writer.submit(value));
        }
        assert!(writer.wait_idle(Duration::from_secs(5)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "49");
        let writes = writes.lock().unwrap().clone();
        assert!(!writes.is_empty());
        assert_eq!(*writes.last().unwrap(), 49);
        assert!(writes.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(writer.written_seq(), 50);
        assert!(writer.last_error().is_none());
    }

    #[test]
    fn submission_while_first_write_is_in_flight_is_not_dropped() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("value.txt");
        let (started_tx, started_rx) = mpsc::channel();
        let started_tx = Mutex::new(started_tx);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let writer = LatestFileWriter::new(path.clone(), move |value: &u32, path| {
            if *value == 1 {
                let _ = started_tx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send(());
                let _ = release_rx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(2));
            }
            std::fs::write(path, value.to_string()).map_err(|e| e.to_string())
        });
        writer.submit(1);
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // The writer already took value 1 and has not advanced written_seq yet; a new
        // submission must still receive a strictly newer sequence and be persisted.
        let second_seq = writer.submit(2);
        assert!(second_seq > 1);
        release_tx.send(()).unwrap();
        assert!(writer.wait_idle(Duration::from_secs(2)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "2");
        assert_eq!(writer.written_seq(), second_seq);
    }

    #[test]
    fn flush_blocking_persists_pending_snapshot_and_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("value.txt");
        let writer = LatestFileWriter::new(path.clone(), move |value: &String, path| {
            if *value == "fail" {
                return Err("disk full".to_owned());
            }
            std::fs::write(path, value).map_err(|e| e.to_string())
        });
        writer.submit("first".to_owned());
        writer.flush_blocking().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        writer.submit("fail".to_owned());
        assert!(writer.flush_blocking().is_err());
        assert_eq!(writer.last_error().as_deref(), Some("disk full"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
    }
}
