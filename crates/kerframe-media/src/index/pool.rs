//! Bounded background pool building packet-header PTS indexes.
//!
//! The pool depends only on the pure table codec and file routines in `table`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::MediaError;
use crate::paths::{SourceFingerprint, fingerprint_file};

use super::table::{
    FramePtsIndex, IndexStream, cache_path, index_error, read_packets, write_cache,
};

const MAX_PTS_INDEX_WORKERS: usize = 4;
static NEXT_INDEX_JOB_ID: AtomicU64 = AtomicU64::new(1);

struct IndexJobShared {
    cancel: AtomicBool,
    done: Mutex<bool>,
    done_cv: Condvar,
}

impl IndexJobShared {
    fn new() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            done: Mutex::new(false),
            done_cv: Condvar::new(),
        }
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn notify_done(&self) {
        let mut done = lock_mutex(&self.done);
        *done = true;
        self.done_cv.notify_all();
    }

    fn wait_done(&self) {
        let mut done = lock_mutex(&self.done);
        while !*done {
            done = self
                .done_cv
                .wait(done)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn wait_done_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut done = lock_mutex(&self.done);
        while !*done {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .done_cv
                .wait_timeout(done, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            done = guard;
        }
        true
    }
}

struct PendingIndexJob {
    id: u64,
    shared: Arc<IndexJobShared>,
    sender: crossbeam_channel::Sender<Result<FramePtsIndex, MediaError>>,
    path: PathBuf,
    fingerprint: SourceFingerprint,
    stream: IndexStream,
    cache_dir: Option<PathBuf>,
}

struct PtsIndexPool {
    queue: Mutex<VecDeque<PendingIndexJob>>,
    wake: Condvar,
    workers: AtomicUsize,
}

/// Background packet-index job handle. Dropping it cancels and waits for the worker to stop.
pub(crate) struct PtsIndexJob {
    receiver: crossbeam_channel::Receiver<Result<FramePtsIndex, MediaError>>,
    id: u64,
    shared: Arc<IndexJobShared>,
}

impl PtsIndexJob {
    pub(crate) fn try_recv(
        &self,
    ) -> Result<Result<FramePtsIndex, MediaError>, crossbeam_channel::TryRecvError> {
        self.receiver.try_recv()
    }

    pub(crate) fn wait_done_timeout(&self, timeout: Duration) -> bool {
        self.shared.wait_done_timeout(timeout)
    }
}

impl Drop for PtsIndexJob {
    fn drop(&mut self) {
        self.shared.cancel();
        let pool = pts_index_pool();
        let mut queue = lock_mutex(&pool.queue);
        if let Some(position) = queue.iter().position(|job| job.id == self.id) {
            let removed = queue.remove(position);
            drop(queue);
            drop(removed);
            self.shared.notify_done();
            return;
        }
        drop(queue);
        self.shared.wait_done();
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn pts_index_pool() -> &'static Arc<PtsIndexPool> {
    static POOL: OnceLock<Arc<PtsIndexPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool = Arc::new(PtsIndexPool {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            workers: AtomicUsize::new(0),
        });
        for index in 0..MAX_PTS_INDEX_WORKERS {
            let worker_pool = Arc::clone(&pool);
            match std::thread::Builder::new()
                .name(format!("kerframe-pts-index-{index}"))
                .spawn(move || pts_index_worker_loop(&worker_pool))
            {
                Ok(_) => {
                    pool.workers.fetch_add(1, Ordering::Relaxed);
                }
                Err(error) => {
                    tracing::warn!(error = %error, "failed to spawn PTS index worker");
                }
            }
        }
        pool
    })
}

fn pts_index_worker_loop(pool: &Arc<PtsIndexPool>) {
    loop {
        let job = {
            let mut queue = lock_mutex(&pool.queue);
            while queue.is_empty() {
                queue = pool
                    .wake
                    .wait(queue)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            queue.pop_front()
        };
        let Some(job) = job else {
            continue;
        };
        let result = if job.shared.is_cancelled() {
            Err(index_error("index build cancelled"))
        } else {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_pts_index_job(&job)))
            {
                Ok(result) => result,
                Err(_) => Err(MediaError::Other("PTS index worker panicked".to_owned())),
            }
        };
        let _ = job.sender.send(result);
        job.shared.notify_done();
    }
}

impl PtsIndexPool {
    fn submit(&self, job: PendingIndexJob) {
        let mut queue = lock_mutex(&self.queue);
        queue.push_back(job);
        drop(queue);
        self.wake.notify_one();
    }
}

fn run_pts_index_job(job: &PendingIndexJob) -> Result<FramePtsIndex, MediaError> {
    let index = read_packets(&job.path, job.stream, || job.shared.is_cancelled())?;
    if job.shared.is_cancelled() {
        return Err(index_error("index build cancelled"));
    }
    if let Some(cache) = job
        .cache_dir
        .as_deref()
        .map(|dir| cache_path(dir, &job.fingerprint, job.stream.index))
        && !job.shared.is_cancelled()
        && fingerprint_file(&job.path)
            .is_some_and(|new| new.same_content_identity(&job.fingerprint))
        && !job.shared.is_cancelled()
        && let Err(error) = write_cache(&cache, &job.fingerprint, job.stream, &index)
    {
        tracing::debug!(error = %error, "could not save PTS index cache");
    }
    Ok(index)
}

impl PtsIndexPool {
    fn spawn_packet_index(
        &self,
        path: PathBuf,
        fingerprint: SourceFingerprint,
        stream: IndexStream,
        cache_dir: Option<PathBuf>,
    ) -> PtsIndexJob {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let error_sender = sender.clone();
        let id = NEXT_INDEX_JOB_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(IndexJobShared::new());
        let job = PendingIndexJob {
            id,
            shared: Arc::clone(&shared),
            sender,
            path,
            fingerprint,
            stream,
            cache_dir,
        };
        if self.workers.load(Ordering::Acquire) == 0 {
            drop(job);
            shared.notify_done();
            let _ = error_sender.send(Err(MediaError::Other(
                "PTS index worker pool is unavailable".to_owned(),
            )));
        } else {
            self.submit(job);
        }
        PtsIndexJob {
            receiver,
            id,
            shared,
        }
    }
}

/// Queues a packet-header index scan on the bounded global pool.
pub(crate) fn spawn_packet_index(
    path: PathBuf,
    fingerprint: SourceFingerprint,
    stream: IndexStream,
    cache_dir: Option<PathBuf>,
) -> PtsIndexJob {
    pts_index_pool().spawn_packet_index(path, fingerprint, stream, cache_dir)
}
