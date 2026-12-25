//! Adaptive CPU decode parallelism: decoder thread count and concurrent CPU decode budget.
//!
//! FFmpeg CPU decoders spawn blocking OS threads. Automatic budgets reserve 1–2 logical CPUs for
//! the UI and audio callback path, give each CPU decoder a bounded thread count, and gate how many
//! CPU decoders may run at once through [`CpuDecodeLimiter`]. Hardware decoders use one thread and
//! do not take CPU permits; open sessions stay alive for the scheduler's worker LRU.

use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// Hard cap of logical scheduler workers and live decoder sessions.
pub(crate) const MAX_WORKERS: usize = 8;
/// Hard cap of FFmpeg CPU decoder threads per open decoder.
pub(crate) const MAX_THREADS_PER_DECODER: usize = 4;

pub(crate) fn available_cpus() -> usize {
    std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .max(1)
}

/// Logical CPUs left for decoding after reserving threads for UI and audio.
pub(crate) fn cpu_decode_thread_budget(cpus: usize) -> usize {
    let cpus = cpus.max(1);
    let reserve = if cpus >= 4 { 2 } else { 1 };
    cpus.saturating_sub(reserve).max(1)
}

/// CPU decoder `thread_count` in Auto mode: at most half the decode budget, capped at 4.
pub(crate) fn cpu_threads_per_decoder(cpus: usize) -> usize {
    let budget = cpu_decode_thread_budget(cpus);
    if budget <= 2 {
        budget
    } else {
        (budget / 2).clamp(2, MAX_THREADS_PER_DECODER)
    }
}

/// Maximum number of CPU decoders that may actively decode at the same time in Auto mode.
pub(crate) fn concurrent_cpu_decoders(cpus: usize) -> usize {
    let budget = cpu_decode_thread_budget(cpus);
    (budget / cpu_threads_per_decoder(cpus)).max(1)
}

/// FFmpeg CPU decoder `thread_count`; an explicit setting overrides automatic sizing.
pub(crate) fn cpu_decoder_threads(manual: Option<u16>) -> i32 {
    if let Some(threads) = manual {
        return i32::from(threads.max(1));
    }
    i32::try_from(cpu_threads_per_decoder(available_cpus())).unwrap_or(2)
}

/// Bounds concurrently running CPU decoders so their combined thread count stays within budget.
#[derive(Debug)]
pub(crate) struct CpuDecodeLimiter {
    limit: usize,
    active: Mutex<usize>,
    ready: Condvar,
}

/// RAII permit for one actively decoding CPU session.
#[derive(Debug)]
pub(crate) struct CpuDecodePermit {
    limiter: Arc<CpuDecodeLimiter>,
}

impl CpuDecodeLimiter {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            active: Mutex::new(0),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn from_cpus(cpus: usize) -> Self {
        Self::new(concurrent_cpu_decoders(cpus))
    }

    pub(crate) fn acquire(self: &Arc<Self>) -> CpuDecodePermit {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        while *active >= self.limit {
            active = self
                .ready
                .wait(active)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *active += 1;
        CpuDecodePermit {
            limiter: Arc::clone(self),
        }
    }
}

impl Drop for CpuDecodePermit {
    fn drop(&mut self) {
        let mut active = self
            .limiter
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_sub(1);
        self.limiter.ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_cpu_decode_budgets_match_core_classes() {
        assert_eq!(cpu_decode_thread_budget(4), 2);
        assert_eq!(cpu_threads_per_decoder(4), 2);
        assert_eq!(concurrent_cpu_decoders(4), 1);

        assert_eq!(cpu_decode_thread_budget(8), 6);
        assert_eq!(cpu_threads_per_decoder(8), 3);
        assert_eq!(concurrent_cpu_decoders(8), 2);

        assert_eq!(cpu_decode_thread_budget(12), 10);
        assert_eq!(cpu_threads_per_decoder(12), 4);
        assert_eq!(concurrent_cpu_decoders(12), 2);

        assert_eq!(cpu_decode_thread_budget(24), 22);
        assert_eq!(cpu_threads_per_decoder(24), 4);
        assert_eq!(concurrent_cpu_decoders(24), 5);
    }

    #[test]
    fn concurrent_cpu_decoders_fit_within_the_reserved_budget() {
        for cpus in 1..=64 {
            let budget = cpu_decode_thread_budget(cpus);
            assert!(budget >= 1);
            if cpus >= 4 {
                assert_eq!(budget, cpus - 2, "cpus={cpus}");
            }
            let threads = cpu_threads_per_decoder(cpus);
            assert!((1..=MAX_THREADS_PER_DECODER).contains(&threads));
            let concurrent = concurrent_cpu_decoders(cpus);
            assert!(concurrent >= 1);
            assert!(
                concurrent * threads <= budget,
                "cpus={cpus} concurrent={concurrent} threads={threads} budget={budget}"
            );
            if cpus >= 2 {
                assert!(concurrent < cpus, "cpus={cpus} concurrent={concurrent}");
            }
        }
    }

    #[test]
    fn manual_thread_limit_overrides_auto_sizing() {
        assert_eq!(cpu_decoder_threads(Some(6)), 6);
    }

    #[test]
    fn limiter_releases_permits_on_drop() {
        let limiter = Arc::new(CpuDecodeLimiter::new(1));
        let active = || *limiter.active.lock().expect("limiter state");
        assert_eq!(limiter.limit, 1);
        assert_eq!(active(), 0);
        let permit = limiter.acquire();
        assert_eq!(active(), 1);
        drop(permit);
        assert_eq!(active(), 0);
        let second = limiter.acquire();
        assert_eq!(active(), 1);
        drop(second);
        assert_eq!(active(), 0);
    }
}
