//! Background preview renderer with a latest-wins request mailbox and a 3-slot frame queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kerframe_core::{ProjectSnapshot, TimeUs};

use crate::{RenderError, RgbaFrame};

/// Number of reusable output texture slots owned by a preview worker.
pub const PREVIEW_RING_SLOTS: usize = 3;
/// Maximum number of completed preview frames retained for the UI queue.
pub const PREVIEW_QUEUE_DEPTH: usize = 3;

/// Preview resolution divisor selected by the toolbar (`Full | 1/2 | 1/4 | 1/8`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PreviewScale {
    #[default]
    Full,
    Half,
    Quarter,
    Eighth,
}

impl PreviewScale {
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Half => 0.5,
            Self::Quarter => 0.25,
            Self::Eighth => 0.125,
        }
    }

    #[must_use]
    pub fn scaled(self, width: u32, height: u32) -> (u32, u32) {
        let factor = self.factor();
        let scale = |value: u32| ((value as f32 * factor).round() as u32).max(1);
        (scale(width), scale(height))
    }
}

/// Latest preview request submitted by the UI; newer requests replace older pending ones.
#[derive(Clone, Debug)]
pub struct PreviewRequest {
    pub snapshot: Arc<ProjectSnapshot>,
    pub playhead_us: TimeUs,
    pub preview_scale: PreviewScale,
    pub viewport_width: u32,
    pub viewport_height: u32,
}

impl PreviewRequest {
    #[must_use]
    pub fn render_dimensions(&self) -> (u32, u32) {
        self.preview_scale
            .scaled(self.viewport_width, self.viewport_height)
    }

    /// Quantizes the playhead to the canonical rounded boundary
    /// `frame_to_us_round(frame) <= playhead`, idempotently, for both rendering and
    /// `root_node_hash`, so 120 Hz redraws reuse one 30 FPS frame.
    #[must_use]
    pub fn render_playhead_us(&self) -> TimeUs {
        let playhead = self.playhead_us.max(0);
        let fps = self.snapshot.project().canvas.fps;
        let mut frame = fps.us_to_frame_floor(playhead);
        if fps.frame_to_us_round(frame.saturating_add(1)) <= playhead {
            frame = frame.saturating_add(1);
        }
        fps.frame_to_us_round(frame)
    }

    #[must_use]
    pub fn root_node_hash(&self) -> [u8; 32] {
        let (width, height) = self.render_dimensions();
        let playhead = self.render_playhead_us();
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"kerframe-preview-v1");
        hasher.update(&self.snapshot.revision().to_le_bytes());
        hasher.update(&playhead.to_le_bytes());
        hasher.update(&width.to_le_bytes());
        hasher.update(&height.to_le_bytes());
        hasher.update(&self.preview_scale.factor().to_bits().to_le_bytes());
        *hasher.finalize().as_bytes()
    }
}

/// Completed preview frame ready for `Primitive::prepare()`.
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub pts_us: TimeUs,
    pub root_node_hash: [u8; 32],
    pub slot: usize,
    pub image: Arc<RgbaFrame>,
}

impl PreviewFrame {
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.image.width, self.image.height)
    }
}

struct MailboxState {
    latest: Option<PreviewRequest>,
    closed: bool,
}

struct FrameQueueState {
    frames: VecDeque<Arc<PreviewFrame>>,
    rendered: u64,
    last_error: Option<String>,
}

/// Runs a caller-supplied preview rendering closure on a worker thread, keeps only the
/// newest queued request, cycles through [`PREVIEW_RING_SLOTS`] slots and publishes up to
/// [`PREVIEW_QUEUE_DEPTH`] frames.
pub struct PreviewRenderer {
    mailbox: Arc<(Mutex<MailboxState>, Condvar)>,
    frames: Arc<(Mutex<FrameQueueState>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PreviewRenderer {
    pub fn spawn<F>(mut render: F) -> Result<Self, RenderError>
    where
        F: FnMut(&PreviewRequest) -> Result<RgbaFrame, RenderError> + Send + 'static,
    {
        let mailbox = Arc::new((
            Mutex::new(MailboxState {
                latest: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let frames = Arc::new((
            Mutex::new(FrameQueueState {
                frames: VecDeque::new(),
                rendered: 0,
                last_error: None,
            }),
            Condvar::new(),
        ));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_mailbox = Arc::clone(&mailbox);
        let worker_frames = Arc::clone(&frames);
        let worker_shutdown = Arc::clone(&shutdown);
        let worker = thread::Builder::new()
            .name("kerframe-preview".to_owned())
            .spawn(move || {
                let mut next_slot = 0usize;
                loop {
                    let request = {
                        let (lock, ready) = &*worker_mailbox;
                        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if worker_shutdown.load(Ordering::Acquire) || state.closed {
                                return;
                            }
                            if let Some(request) = state.latest.take() {
                                break request;
                            }
                            state = ready.wait(state).unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    let mut request = request;
                    request.playhead_us = request.render_playhead_us();
                    let frame = match render(&request) {
                        Ok(image) => {
                            let frame = Arc::new(PreviewFrame {
                                pts_us: request.playhead_us,
                                root_node_hash: request.root_node_hash(),
                                slot: next_slot,
                                image: Arc::new(image),
                            });
                            next_slot = (next_slot + 1) % PREVIEW_RING_SLOTS;
                            Some(frame)
                        }
                        Err(error) => {
                            let (lock, ready) = &*worker_frames;
                            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                            state.last_error = Some(error.to_string());
                            ready.notify_all();
                            None
                        }
                    };
                    if let Some(frame) = frame {
                        let (lock, ready) = &*worker_frames;
                        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        if state.frames.len() >= PREVIEW_QUEUE_DEPTH {
                            state.frames.pop_front();
                        }
                        state.frames.push_back(frame);
                        state.rendered = state.rendered.saturating_add(1);
                        state.last_error = None;
                        ready.notify_all();
                    }
                }
            })?;
        Ok(Self {
            mailbox,
            frames,
            shutdown,
            worker: Some(worker),
        })
    }

    /// Replaces the pending request (latest-wins) and wakes the worker.
    pub fn request(&self, request: PreviewRequest) {
        let (lock, ready) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.latest = Some(request);
        ready.notify_one();
    }

    /// Returns the most recent completed frame with `pts_us <= playhead_us`, or the oldest
    /// queued frame while the target is before the first completed PTS.
    #[must_use]
    pub fn frame_for(&self, playhead_us: TimeUs) -> Option<Arc<PreviewFrame>> {
        let (lock, _) = &*self.frames;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.pts_us <= playhead_us)
            .max_by_key(|(index, frame)| (frame.pts_us, *index))
            .map(|(_, frame)| Arc::clone(frame))
            .or_else(|| state.frames.front().cloned())
    }

    /// Blocks until at least `count` frames have been rendered or `timeout` expires.
    pub fn wait_rendered(&self, count: u64, timeout: Duration) -> Option<Arc<PreviewFrame>> {
        let deadline = Instant::now() + timeout;
        let (lock, ready) = &*self.frames;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while state.rendered < count {
            let remaining = deadline.checked_duration_since(Instant::now())?;
            let (next, _) = ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
        state.frames.back().cloned()
    }

    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        let (lock, _) = &*self.frames;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_error
            .clone()
    }
}

impl Drop for PreviewRenderer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        {
            let (lock, ready) = &*self.mailbox;
            lock.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
            ready.notify_all();
        }
        {
            let (_, ready) = &*self.frames;
            ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use kerframe_core::{Project, ProjectSnapshot};

    use super::{
        PREVIEW_QUEUE_DEPTH, PREVIEW_RING_SLOTS, PreviewRenderer, PreviewRequest, PreviewScale,
    };
    use crate::RgbaFrame;

    fn project_with_canvas(width: u32, height: u32) -> Project {
        Project::new(kerframe_core::CanvasSettings {
            width,
            height,
            ..kerframe_core::CanvasSettings::default()
        })
    }

    #[test]
    fn preview_scale_rounds_viewport_and_never_produces_zero() {
        assert_eq!(PreviewScale::Full.scaled(1920, 1080), (1920, 1080));
        assert_eq!(PreviewScale::Half.scaled(1920, 1080), (960, 540));
        assert_eq!(PreviewScale::Quarter.scaled(1, 1), (1, 1));
        assert_eq!(PreviewScale::Eighth.scaled(1920, 1080), (240, 135));
        assert_eq!(PREVIEW_RING_SLOTS, 3);
        assert_eq!(PREVIEW_QUEUE_DEPTH, 3);
    }

    #[test]
    fn latest_wins_and_slot_ring_cycles_in_worker() -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = kerframe_core::Rational::new(30, 1);
        let project = Arc::new(ProjectSnapshot::new(1, project));
        let renderer = PreviewRenderer::spawn(|request: &PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        })?;
        let mut seen = std::collections::BTreeSet::new();
        for (index, playhead_us) in [0_i64, 40_000, 80_000].into_iter().enumerate() {
            renderer.request(PreviewRequest {
                snapshot: Arc::clone(&project),
                playhead_us,
                preview_scale: PreviewScale::Half,
                viewport_width: 16,
                viewport_height: 16,
            });
            let Some(frame) =
                renderer.wait_rendered(u64::try_from(index)? + 1, Duration::from_secs(2))
            else {
                return Err("preview worker did not publish a frame".into());
            };
            assert_eq!(frame.dimensions(), (8, 8));
            seen.insert(frame.slot);
        }
        assert_eq!(seen, std::collections::BTreeSet::from([0, 1, 2]));
        assert_eq!(PREVIEW_RING_SLOTS, 3);
        assert!(renderer.frame_for(100_000).is_some());
        Ok(())
    }

    #[test]
    fn frame_for_prefers_latest_pts_not_latest_completion_after_reverse_scrub()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = kerframe_core::Rational::new(30, 1);
        let project = Arc::new(ProjectSnapshot::new(1, project));
        let renderer = PreviewRenderer::spawn(|request: &PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        })?;
        renderer.request(PreviewRequest {
            snapshot: Arc::clone(&project),
            playhead_us: 1_000_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 16,
            viewport_height: 16,
        });
        assert!(renderer.wait_rendered(1, Duration::from_secs(2)).is_some());
        renderer.request(PreviewRequest {
            snapshot: Arc::clone(&project),
            playhead_us: 500_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 16,
            viewport_height: 16,
        });
        let last = renderer
            .wait_rendered(2, Duration::from_secs(2))
            .ok_or("second frame")?;
        assert_eq!(last.pts_us, 500_000);
        let chosen = renderer.frame_for(1_500_000).ok_or("frame for 1.5s")?;
        assert_eq!(chosen.pts_us, 1_000_000);
        let before = renderer.frame_for(750_000).ok_or("frame for 0.75s")?;
        assert_eq!(before.pts_us, 500_000);
        let hash = |playhead_us| {
            PreviewRequest {
                snapshot: Arc::clone(&project),
                playhead_us,
                preview_scale: PreviewScale::Full,
                viewport_width: 16,
                viewport_height: 16,
            }
            .root_node_hash()
        };
        assert_eq!(hash(0), hash(10_000));
        assert_ne!(hash(0), hash(40_000));
        Ok(())
    }

    #[test]
    fn worker_renders_quantized_playhead_matching_root_node_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = kerframe_core::Rational::new(30, 1);
        let project = Arc::new(ProjectSnapshot::new(1, project));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let render_seen = Arc::clone(&seen);
        let renderer = PreviewRenderer::spawn(move |request: &PreviewRequest| {
            render_seen
                .lock()
                .map_err(|_| crate::RenderError::Validation("seen lock poisoned".to_owned()))?
                .push(request.playhead_us);
            let (width, height) = request.render_dimensions();
            Ok(RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        })?;
        let request = PreviewRequest {
            snapshot: Arc::clone(&project),
            playhead_us: 40_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 16,
            viewport_height: 16,
        };
        let expected_playhead = request.render_playhead_us();
        let expected_hash = request.root_node_hash();
        let expected_at_quantized = PreviewRequest {
            playhead_us: expected_playhead,
            ..request.clone()
        }
        .root_node_hash();
        assert_eq!(expected_hash, expected_at_quantized);
        assert_eq!(expected_playhead, 33_333);
        let boundary_request = PreviewRequest {
            playhead_us: 33_333,
            ..request.clone()
        };
        assert_eq!(boundary_request.render_playhead_us(), 33_333);
        renderer.request(request);
        let frame = renderer
            .wait_rendered(1, Duration::from_secs(2))
            .ok_or("quantized frame")?;
        assert_eq!(frame.pts_us, expected_playhead);
        assert_eq!(frame.root_node_hash, expected_hash);
        assert_eq!(
            seen.lock().map_err(|_| "seen lock poisoned")?.as_slice(),
            &[expected_playhead]
        );
        Ok(())
    }

    #[test]
    fn render_playhead_is_idempotent_on_rounded_frame_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        for fps in [
            kerframe_core::Rational::new(30, 1),
            kerframe_core::Rational::new(30_000, 1_001),
        ] {
            let mut project = project_with_canvas(16, 16);
            project.canvas.fps = fps;
            let project = Arc::new(ProjectSnapshot::new(1, project));
            for frame_index in 0..120 {
                let boundary = fps.frame_to_us_round(frame_index);
                let request = PreviewRequest {
                    snapshot: Arc::clone(&project),
                    playhead_us: boundary,
                    preview_scale: PreviewScale::Full,
                    viewport_width: 16,
                    viewport_height: 16,
                };
                assert_eq!(
                    request.render_playhead_us(),
                    boundary,
                    "fps={fps:?} frame={frame_index}"
                );
            }
        }
        // Between 30 fps boundaries the request snaps back to the previous canonical boundary.
        let mut project = project_with_canvas(16, 16);
        project.canvas.fps = kerframe_core::Rational::new(30, 1);
        let project = Arc::new(ProjectSnapshot::new(1, project));
        let request = PreviewRequest {
            snapshot: project,
            playhead_us: 40_000,
            preview_scale: PreviewScale::Full,
            viewport_width: 16,
            viewport_height: 16,
        };
        assert_eq!(request.render_playhead_us(), 33_333);
        Ok(())
    }
}
