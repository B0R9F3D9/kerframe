//! Lock-free transient audio mix overrides shared by the UI and the playback worker.
//!
//! UI drags write [`LiveAudioOverride`] entries without touching `ProjectEngine`, `rtrb` or the
//! preview snapshot. The audio worker reads an immutable snapshot per DSP block. Each entry is
//! stamped with the committed project revision it was created on, so once the matching committed
//! transaction reaches the worker the override is ignored and the committed base value takes over.

use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use kerframe_core::{ClipId, TrackId};

/// Seconds-scale ramp used to de-zipper live gain and volume changes (8 ms).
pub(crate) const GAIN_RAMP_MS: u64 = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LiveAudioEntry {
    pub value: f32,
    pub base_revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LiveAudioState {
    pub track_gain_db: BTreeMap<TrackId, LiveAudioEntry>,
    pub clip_volume: BTreeMap<ClipId, LiveAudioEntry>,
}

impl LiveAudioState {
    pub(crate) fn track_gain_db(&self, track_id: &TrackId, base_revision: u64) -> Option<f32> {
        self.track_gain_db
            .get(track_id)
            .filter(|entry| entry.base_revision == base_revision)
            .map(|entry| entry.value)
    }

    pub(crate) fn clip_volume(&self, clip_id: &ClipId, base_revision: u64) -> Option<f32> {
        self.clip_volume
            .get(clip_id)
            .filter(|entry| entry.base_revision == base_revision)
            .map(|entry| entry.value)
    }
}

/// Cloneable lock-free handle for transient track gain and clip volume overrides.
#[derive(Clone, Default)]
pub struct LiveAudioOverride {
    state: Arc<ArcSwap<LiveAudioState>>,
}

impl std::fmt::Debug for LiveAudioOverride {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LiveAudioOverride").finish()
    }
}

impl LiveAudioOverride {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(ArcSwap::from_pointee(LiveAudioState::default())),
        }
    }

    fn update(&self, update: impl FnMut(&mut LiveAudioState)) {
        let mut update = update;
        self.state.rcu(|current| {
            let mut next = (**current).clone();
            update(&mut next);
            Arc::new(next)
        });
    }

    pub fn set_track_gain_db(&self, track_id: TrackId, gain_db: f32, base_revision: u64) {
        let value = sanitize_gain_db(gain_db);
        self.update(|state| {
            state.track_gain_db.insert(
                track_id.clone(),
                LiveAudioEntry {
                    value,
                    base_revision,
                },
            );
        });
    }

    pub fn set_clip_volume(&self, clip_id: ClipId, volume: f32, base_revision: u64) {
        let value = sanitize_volume(volume);
        self.update(|state| {
            state.clip_volume.insert(
                clip_id.clone(),
                LiveAudioEntry {
                    value,
                    base_revision,
                },
            );
        });
    }

    pub fn clear_track_gain(&self, track_id: &TrackId) {
        self.update(|state| {
            state.track_gain_db.remove(track_id);
        });
    }

    pub fn clear_track_gains(&self) {
        self.update(|state| {
            state.track_gain_db.clear();
        });
    }

    pub fn clear_clip_volume(&self, clip_id: &ClipId) {
        self.update(|state| {
            state.clip_volume.remove(clip_id);
        });
    }

    pub fn clear_all(&self) {
        self.update(|state| {
            state.track_gain_db.clear();
            state.clip_volume.clear();
        });
    }

    /// Drops overrides created on earlier committed revisions once the worker adopts `revision`.
    pub fn retain_base_revision(&self, revision: u64) {
        self.update(|state| {
            state
                .track_gain_db
                .retain(|_, entry| entry.base_revision == revision);
            state
                .clip_volume
                .retain(|_, entry| entry.base_revision == revision);
        });
    }

    #[must_use]
    pub fn track_gain_db(&self, track_id: &TrackId, base_revision: u64) -> Option<f32> {
        self.snapshot().track_gain_db(track_id, base_revision)
    }

    #[must_use]
    pub fn clip_volume(&self, clip_id: &ClipId, base_revision: u64) -> Option<f32> {
        self.snapshot().clip_volume(clip_id, base_revision)
    }

    pub(crate) fn snapshot(&self) -> Arc<LiveAudioState> {
        self.state.load_full()
    }

    /// Copies pending live override entries into this handle (used when a deferred playback
    /// worker attaches and replaces the transport's placeholder handle).
    pub fn copy_from(&self, other: &Self) {
        self.state.store(other.snapshot());
    }
}

fn sanitize_gain_db(gain_db: f32) -> f32 {
    if gain_db.is_finite() {
        gain_db.clamp(-96.0, 24.0)
    } else {
        0.0
    }
}

fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 16.0)
    } else {
        1.0
    }
}

/// Per-sample linear gain smoother. The first sample after a change moves by only
/// `delta / ramp_frames`, removing block-boundary step discontinuities (zipper noise).
#[derive(Clone, Copy, Debug)]
pub(crate) struct GainSmoother {
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
}

impl GainSmoother {
    pub(crate) fn new(initial: f32) -> Self {
        Self {
            current: initial,
            target: initial,
            step: 0.0,
            remaining: 0,
        }
    }

    pub(crate) fn set_target(&mut self, target: f32, sample_rate: u32) {
        if !target.is_finite() {
            return;
        }
        if (target - self.current).abs() <= f32::EPSILON {
            self.current = target;
            self.target = target;
            self.step = 0.0;
            self.remaining = 0;
            return;
        }
        if (target - self.target).abs() <= f32::EPSILON && self.remaining > 0 {
            return;
        }
        let ramp_frames = (u64::from(sample_rate) * GAIN_RAMP_MS / 1000).clamp(1, 8192) as u32;
        self.target = target;
        self.step = (target - self.current) / ramp_frames as f32;
        self.remaining = ramp_frames;
    }

    pub(crate) fn is_ramping(&self) -> bool {
        self.remaining > 0
    }

    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    #[inline]
    pub(crate) fn next(&mut self) -> f32 {
        if self.remaining > 0 {
            self.current += self.step;
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            }
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::{GainSmoother, LiveAudioOverride};
    use kerframe_core::{ClipId, TrackId};

    #[test]
    fn gain_smoother_moves_in_bounded_steps_and_reaches_target() {
        let mut smoother = GainSmoother::new(1.0);
        smoother.set_target(2.0, 48_000);
        assert!(smoother.is_ramping());
        let mut previous = smoother.current();
        let mut max_step = 0.0_f32;
        for _ in 0..384 {
            let sample = smoother.next();
            max_step = max_step.max((sample - previous).abs());
            previous = sample;
        }
        assert!(max_step < 0.01, "max step {max_step}");
        assert!(!smoother.is_ramping());
        assert!((smoother.current() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn overrides_are_scoped_to_their_base_revision_and_clearable() {
        let live = LiveAudioOverride::new();
        let track = TrackId::from("a1");
        let clip = ClipId::from("c1");
        live.set_track_gain_db(track.clone(), 6.0, 3);
        live.set_clip_volume(clip.clone(), 0.5, 3);
        let state = live.snapshot();
        assert_eq!(state.track_gain_db(&track, 3), Some(6.0));
        assert_eq!(state.track_gain_db(&track, 4), None);
        assert_eq!(state.clip_volume(&clip, 3), Some(0.5));
        assert_eq!(state.clip_volume(&clip, 4), None);
        live.clear_track_gain(&track);
        live.clear_clip_volume(&clip);
        let state = live.snapshot();
        assert!(state.track_gain_db.is_empty());
        assert!(state.clip_volume.is_empty());

        live.set_track_gain_db(track.clone(), 3.0, 5);
        live.retain_base_revision(6);
        assert_eq!(live.track_gain_db(&track, 5), None);
        live.set_track_gain_db(track.clone(), 3.0, 6);
        live.retain_base_revision(6);
        assert_eq!(live.track_gain_db(&track, 6), Some(3.0));
    }
}
