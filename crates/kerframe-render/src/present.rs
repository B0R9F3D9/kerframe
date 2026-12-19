//! GPU completion timeline and preview-slot leases shared by the UI compositor and the
//! preview worker.
//!
//! The UI and preview run on one `wgpu::Device`/`Queue`, so the only safe moment to reuse a
//! preview texture is after both:
//! 1. every `PreviewFrame`/bind-group reference that owns a lease has been dropped
//!    (`active_refs == 0`, notified immediately through the wake condvar), and
//! 2. the GPU has finished the worker's last render submission into the slot
//!    (`completed_ticket >= render_ticket`) and every UI present that sampled it
//!    (`completed_present_epoch >= used_present_epoch`).
//!
//! Post-present notifications come from the `iced_wgpu` post-present hook, which registers a
//! `queue.on_submitted_work_done` callback for the presented submission; the preview worker
//! also calls non-blocking `device.poll(PollType::Poll)` while waiting for a slot so callbacks
//! always make progress without blocking the UI thread.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

struct Wake {
    sequence: Mutex<u64>,
    changed: Condvar,
}

impl Wake {
    fn new() -> Self {
        Self {
            sequence: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    fn sequence(&self) -> u64 {
        *self.sequence.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        let mut sequence = self.sequence.lock().unwrap_or_else(PoisonError::into_inner);
        *sequence = sequence.wrapping_add(1);
        drop(sequence);
        self.changed.notify_all();
    }

    /// Waits until the sequence differs from `observed`, the timeout expires, or a spurious
    /// wakeup occurs. Callers re-check their predicate and pass the new sequence back in.
    fn wait_for_change(&self, observed: u64, timeout: Duration) -> u64 {
        let deadline = Instant::now().checked_add(timeout);
        let mut sequence = self.sequence.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if *sequence != observed {
                return *sequence;
            }
            let remaining = deadline.map_or(timeout, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            if remaining.is_zero() {
                return *sequence;
            }
            let (next, result) = self
                .changed
                .wait_timeout(sequence, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            sequence = next;
            if *sequence != observed || result.timed_out() {
                return *sequence;
            }
        }
    }
}

struct CompletionAtomics {
    completed_ticket: AtomicU64,
    completed_present_epoch: AtomicU64,
    /// Highest upcoming present epoch sampled by a preview lease.
    sampled_present_epoch: AtomicU64,
    #[cfg(test)]
    present_callbacks_registered: AtomicU64,
    wake: Arc<Wake>,
}

struct TrackerShared {
    device: wgpu::Device,
    queue: wgpu::Queue,
    next_ticket: AtomicU64,
    presented_epoch: AtomicU64,
    completion: Arc<CompletionAtomics>,
}

/// Cloneable timeline tied to the shared device/queue for tracking GPU submissions and UI
/// presents used by the preview ring.
#[derive(Clone)]
pub struct PreviewPresentTracker {
    shared: Arc<TrackerShared>,
}

impl std::fmt::Debug for PreviewPresentTracker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreviewPresentTracker")
            .field(
                "presented_epoch",
                &self.shared.presented_epoch.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl PreviewPresentTracker {
    pub(crate) fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            shared: Arc::new(TrackerShared {
                device,
                queue,
                next_ticket: AtomicU64::new(0),
                presented_epoch: AtomicU64::new(0),
                completion: Arc::new(CompletionAtomics {
                    completed_ticket: AtomicU64::new(0),
                    completed_present_epoch: AtomicU64::new(0),
                    sampled_present_epoch: AtomicU64::new(0),
                    #[cfg(test)]
                    present_callbacks_registered: AtomicU64::new(0),
                    wake: Arc::new(Wake::new()),
                }),
            }),
        }
    }

    /// Epoch of the present currently being prepared (`presented + 1`).
    #[must_use]
    pub fn upcoming_present_epoch(&self) -> u64 {
        self.shared
            .presented_epoch
            .load(Ordering::Acquire)
            .wrapping_add(1)
    }

    /// Number of successfully presented UI frames observed by the hook.
    #[must_use]
    pub fn presented_epoch(&self) -> u64 {
        self.shared.presented_epoch.load(Ordering::Acquire)
    }

    /// Records the UI present that just happened. A completion callback is registered only
    /// when at least one preview slot lease was sampled by the presented frame; UI frames
    /// without the player skip the `on_submitted_work_done` registration entirely.
    pub fn record_presented(&self) {
        let epoch = self
            .shared
            .presented_epoch
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let sampled = self
            .shared
            .completion
            .sampled_present_epoch
            .load(Ordering::Acquire);
        if sampled < epoch {
            return;
        }
        let completion = Arc::clone(&self.shared.completion);
        #[cfg(test)]
        completion
            .present_callbacks_registered
            .fetch_add(1, Ordering::Relaxed);
        self.shared.queue.on_submitted_work_done(move || {
            completion
                .completed_present_epoch
                .fetch_max(epoch, Ordering::Release);
            completion.wake.notify();
        });
    }

    /// Marks that one or more preview leases will be sampled by `epoch`'s UI present.
    pub(crate) fn mark_present_sampled(&self, epoch: u64) {
        self.shared
            .completion
            .sampled_present_epoch
            .fetch_max(epoch, Ordering::AcqRel);
    }

    /// Registers a completion callback for a worker render submission and returns its ticket.
    pub(crate) fn register_submit(&self) -> u64 {
        let ticket = self
            .shared
            .next_ticket
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let completion = Arc::clone(&self.shared.completion);
        self.shared.queue.on_submitted_work_done(move || {
            completion
                .completed_ticket
                .fetch_max(ticket, Ordering::Release);
            completion.wake.notify();
        });
        ticket
    }

    /// Non-blocking device poll so completion callbacks can run.
    pub(crate) fn poll(&self) {
        let _ = self.shared.device.poll(wgpu::PollType::Poll);
    }

    #[must_use]
    pub(crate) fn completed_ticket(&self) -> u64 {
        self.shared
            .completion
            .completed_ticket
            .load(Ordering::Acquire)
    }

    #[must_use]
    pub(crate) fn completed_present_epoch(&self) -> u64 {
        self.shared
            .completion
            .completed_present_epoch
            .load(Ordering::Acquire)
    }

    pub(crate) fn notify(&self) {
        self.shared.completion.wake.notify();
    }

    pub(crate) fn change_sequence(&self) -> u64 {
        self.shared.completion.wake.sequence()
    }

    pub(crate) fn wait_for_change(&self, observed: u64, timeout: Duration) -> u64 {
        self.shared
            .completion
            .wake
            .wait_for_change(observed, timeout)
    }

    #[cfg(test)]
    pub(crate) fn wait_timeout(&self, timeout: Duration) {
        let observed = self.change_sequence();
        let _ = self.wait_for_change(observed, timeout);
    }

    #[cfg(test)]
    pub(crate) fn present_callbacks_registered(&self) -> u64 {
        self.shared
            .completion
            .present_callbacks_registered
            .load(Ordering::Relaxed)
    }
}

pub(crate) struct SlotShared {
    tracker: PreviewPresentTracker,
    active: AtomicUsize,
    used_present_epoch: AtomicU64,
}

impl SlotShared {
    pub(crate) fn new(tracker: PreviewPresentTracker) -> Arc<Self> {
        Arc::new(Self {
            tracker,
            active: AtomicUsize::new(0),
            used_present_epoch: AtomicU64::new(0),
        })
    }

    pub(crate) fn active_refs(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn used_present_epoch(&self) -> u64 {
        self.used_present_epoch.load(Ordering::Acquire)
    }

    /// Whether the slot can be overwritten by the worker: no UI/queue lease remains and the GPU
    /// finished both its last worker render and every UI present that sampled it. The caller
    /// polls the device non-blockingly once before scanning all slots, then re-checks wake
    /// generations on the tracker.
    pub(crate) fn is_free(&self, min_render_ticket: u64) -> bool {
        if self.active_refs() != 0 {
            return false;
        }
        self.tracker.completed_ticket() >= min_render_ticket
            && self.tracker.completed_present_epoch() >= self.used_present_epoch()
    }
}

/// Lease held by a published [`crate::PreviewFrame`] and by the UI bind group currently
/// sampling that slot. Clones increment the active reference count; dropping the last clone
/// wakes a worker waiting for a free slot.
pub struct PreviewSlotLease {
    shared: Arc<SlotShared>,
}

impl std::fmt::Debug for PreviewSlotLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreviewSlotLease")
            .field("active", &self.shared.active_refs())
            .field("used_present_epoch", &self.shared.used_present_epoch())
            .finish()
    }
}

impl PreviewSlotLease {
    pub(crate) fn new(shared: Arc<SlotShared>) -> Self {
        shared.active.fetch_add(1, Ordering::AcqRel);
        Self { shared }
    }

    /// Marks that this slot's texture will be sampled by the upcoming UI present.
    pub fn mark_used_upcoming(&self) {
        let upcoming = self.shared.tracker.upcoming_present_epoch();
        self.shared
            .used_present_epoch
            .fetch_max(upcoming, Ordering::AcqRel);
        self.shared.tracker.mark_present_sampled(upcoming);
    }

    /// Epoch of the last UI present that sampled this slot (`0` when never drawn).
    #[must_use]
    pub fn used_present_epoch(&self) -> u64 {
        self.shared.used_present_epoch()
    }
}

impl Clone for PreviewSlotLease {
    fn clone(&self) -> Self {
        self.shared.active.fetch_add(1, Ordering::AcqRel);
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Drop for PreviewSlotLease {
    fn drop(&mut self) {
        if self.shared.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.tracker.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PreviewSlotLease, SlotShared, Wake};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn slot_is_free_only_after_last_lease_drop() {
        let Ok(gpu) = crate::GpuContext::new() else {
            return;
        };
        let tracker = gpu.present_tracker_for_test();
        let shared = SlotShared::new(tracker);
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        let clone = lease.clone();
        assert_eq!(shared.active_refs(), 2);
        drop(lease);
        assert!(!shared.is_free(0));
        lease_clone_free(&shared, clone);
        assert!(shared.is_free(0));
    }

    fn lease_clone_free(shared: &Arc<SlotShared>, clone: PreviewSlotLease) {
        drop(clone);
        assert_eq!(shared.active_refs(), 0);
    }

    #[test]
    fn present_epoch_waits_for_gpu_completion_callback() {
        let Ok(gpu) = crate::GpuContext::new() else {
            return;
        };
        let tracker = gpu.present_tracker_for_test();
        let shared = SlotShared::new(tracker.clone());
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        lease.mark_used_upcoming();
        assert_eq!(lease.used_present_epoch(), 1);
        drop(lease);
        assert!(
            !shared.is_free(0),
            "slot sampled by a not-yet-presented frame must not be reused"
        );
        // Simulate the UI submit + post-present hook.
        let _ = gpu.queue().submit(std::iter::empty());
        tracker.record_presented();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !shared.is_free(0) {
            tracker.poll();
            assert!(
                std::time::Instant::now() < deadline,
                "GPU completion stalled"
            );
            tracker.wait_timeout(Duration::from_millis(2));
        }
        assert_eq!(tracker.completed_present_epoch(), 1);
    }

    #[test]
    fn wake_notification_between_predicate_check_and_wait_is_not_lost() {
        let wake = Wake::new();
        let observed = wake.sequence();
        // Notification arrives after the caller sampled the generation but before it waits.
        wake.notify();
        let started = std::time::Instant::now();
        let next = wake.wait_for_change(observed, Duration::from_secs(1));
        assert_ne!(next, observed);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "wait_for_change slept after a notification between check and wait"
        );
        let observed = wake.sequence();
        let timed_out = wake.wait_for_change(observed, Duration::from_millis(15));
        assert_eq!(
            timed_out, observed,
            "timeout must return the unchanged generation"
        );
    }

    #[test]
    fn tracker_wake_after_observed_sequence_is_not_lost() {
        let Ok(gpu) = crate::GpuContext::new() else {
            return;
        };
        let tracker = gpu.present_tracker_for_test();
        let observed = tracker.change_sequence();
        tracker.notify();
        let started = std::time::Instant::now();
        let next = tracker.wait_for_change(observed, Duration::from_millis(50));
        assert_ne!(next, observed);
        assert!(
            started.elapsed() < Duration::from_millis(25),
            "wake after sampling the sequence must not sleep for the timeout"
        );
    }

    #[test]
    fn ui_present_without_sampled_lease_skips_work_done_registration() {
        let Ok(gpu) = crate::GpuContext::new() else {
            return;
        };
        let tracker = gpu.present_tracker_for_test();
        assert_eq!(tracker.present_callbacks_registered(), 0);
        tracker.record_presented();
        assert_eq!(tracker.presented_epoch(), 1);
        assert_eq!(
            tracker.present_callbacks_registered(),
            0,
            "UI frame without player sampling must not register on_submitted_work_done"
        );
        assert_eq!(tracker.completed_present_epoch(), 0);

        let shared = SlotShared::new(tracker.clone());
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        lease.mark_used_upcoming();
        drop(lease);
        let _ = gpu.queue().submit(std::iter::empty());
        tracker.record_presented();
        assert_eq!(tracker.presented_epoch(), 2);
        assert_eq!(
            tracker.present_callbacks_registered(),
            1,
            "sampled UI present registers exactly one completion hook after submit"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while tracker.completed_present_epoch() < 2 {
            tracker.poll();
            assert!(
                std::time::Instant::now() < deadline,
                "UI present completion callback did not fire"
            );
            tracker.wait_timeout(Duration::from_millis(2));
        }
        assert!(shared.is_free(0));
    }

    #[test]
    fn skipped_present_does_not_stick_and_repeated_same_slot_present_tracks_last_submit() {
        let Ok(gpu) = crate::GpuContext::new() else {
            return;
        };
        let tracker = gpu.present_tracker_for_test();
        let shared = SlotShared::new(tracker.clone());
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        lease.mark_used_upcoming();
        assert_eq!(lease.used_present_epoch(), 1);
        drop(lease);
        // Present N failed before renderer.present/draw (skipped acquire): no completion hook
        // yet, so the slot must not be reused.
        tracker.poll();
        assert!(!shared.is_free(0));
        // The next actual UI present samples the same slot again (same slot must still track
        // its real last submit and register a fresh completion hook).
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        lease.mark_used_upcoming();
        assert_eq!(lease.used_present_epoch(), 1);
        drop(lease);
        let _ = gpu.queue().submit(std::iter::empty());
        tracker.record_presented();
        assert_eq!(tracker.presented_epoch(), 1);
        assert_eq!(tracker.present_callbacks_registered(), 1);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !shared.is_free(0) {
            tracker.poll();
            assert!(
                std::time::Instant::now() < deadline,
                "first present completion stalled"
            );
            tracker.wait_timeout(Duration::from_millis(2));
        }
        assert_eq!(tracker.completed_present_epoch(), 1);

        // A second present sampling the same slot (same root/frame) registers another hook
        // strictly after the new submit and does not free the slot early.
        let lease = PreviewSlotLease::new(Arc::clone(&shared));
        lease.mark_used_upcoming();
        assert_eq!(lease.used_present_epoch(), 2);
        drop(lease);
        let _ = gpu.queue().submit(std::iter::empty());
        tracker.record_presented();
        assert_eq!(tracker.presented_epoch(), 2);
        assert_eq!(
            tracker.present_callbacks_registered(),
            2,
            "same-slot repeated present must register its own completion hook"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while tracker.completed_present_epoch() < 2 {
            tracker.poll();
            assert!(
                std::time::Instant::now() < deadline,
                "second present completion stalled"
            );
            tracker.wait_timeout(Duration::from_millis(2));
        }
        assert!(shared.is_free(0));
        // No sampled present -> no extra callback was registered.
        let registered = tracker.present_callbacks_registered();
        tracker.record_presented();
        assert_eq!(tracker.present_callbacks_registered(), registered);
    }
}
