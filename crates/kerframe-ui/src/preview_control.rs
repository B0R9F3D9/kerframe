//! Shared preview interaction controller for transient timeline drags and scrubbing.
//!
//! Hot timeline widgets publish transient [`PreviewOverride`] values and local scrubs through
//! this controller without emitting `App::Message`. The override lives in a lock-free
//! [`ArcSwapOption`] carrying snapshot identity, revision and a monotonic gesture generation;
//! stale gesture results are rejected before they can clear a newer gesture. One dedicated
//! timer thread implements the 60 ms interactive-scrub debounce, so no App subscription or
//! message is involved.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use kerframe_core::{Project, ProjectSnapshot, TimeUs};
use kerframe_render::{PreviewBackend, PreviewOverride, PreviewRequest, PreviewScale};

use crate::transport::Transport;

pub(crate) const SCRUB_DEBOUNCE: Duration = Duration::from_millis(60);

/// Kind of pointer gesture that currently owns a transient interactive edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractiveEditKind {
    MoveClip,
    TrimClip,
    DuplicateClips,
    VolumeDrag,
    WorkAreaDrag,
    TrackGainDrag,
    FadeDrag,
    Scrub,
}

/// Active interactive edit identity exposed for a future `BusyInteractiveEdit` guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveInteractiveEdit {
    pub identity: u64,
    pub revision: u64,
    pub generation: u64,
    pub kind: InteractiveEditKind,
}

/// Transient clip placement published by a move drag into the shared lock-free slot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivePreviewOverride {
    pub identity: u64,
    pub revision: u64,
    pub generation: u64,
    pub preview: PreviewOverride,
}

struct ControlState {
    snapshot: Arc<ProjectSnapshot>,
    preview_scale: PreviewScale,
    backend: Option<Arc<dyn PreviewBackend>>,
    active_edit: Option<ActiveInteractiveEdit>,
    next_generation: u64,
    interactive_scrub: bool,
    scrub_generation: u64,
    scrub_last_seek_at: Option<Instant>,
    deadline: Option<(u64, Instant)>,
    has_timer: bool,
    shutdown: bool,
}

impl ControlState {
    fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        self.next_generation
    }

    fn next_scrub_generation(&mut self) -> u64 {
        self.scrub_generation = self.scrub_generation.wrapping_add(1);
        if self.scrub_generation == 0 {
            self.scrub_generation = 1;
        }
        self.scrub_generation
    }

    fn clear_scrub_timer(&mut self) {
        self.interactive_scrub = false;
        self.scrub_last_seek_at = None;
        self.deadline = None;
        let _ = self.next_scrub_generation();
    }
}

struct ControllerInner {
    transport: Arc<Transport>,
    override_slot: Arc<ArcSwapOption<ActivePreviewOverride>>,
    state: Mutex<ControlState>,
    wake: Condvar,
}

impl ControllerInner {
    fn lock_state(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn token_is_current(state: &ControlState, token: ActiveInteractiveEdit) -> bool {
        state.active_edit == Some(token)
            && token.identity == state.snapshot.identity()
            && token.revision == state.snapshot.revision()
    }

    fn clear_override_generation(&self, generation: u64) -> bool {
        let Some(active) = self.override_slot.load_full() else {
            return false;
        };
        if active.generation != generation {
            return false;
        }
        self.override_slot.store(None);
        true
    }

    fn build_request(&self, state: &ControlState) -> PreviewRequest {
        let project = state.snapshot.project();
        let mut request = PreviewRequest {
            snapshot: Arc::clone(&state.snapshot),
            playhead_us: self.transport.playhead_us(),
            preview_scale: state.preview_scale,
            viewport_width: project.canvas.width,
            viewport_height: project.canvas.height,
            preview_override: None,
            interactive_scrub: state.interactive_scrub,
        };
        let Some(edit) = state.active_edit else {
            return request;
        };
        if edit.kind == InteractiveEditKind::Scrub
            || edit.identity != state.snapshot.identity()
            || edit.revision != state.snapshot.revision()
        {
            return request;
        }
        let Some(active) = self.override_slot.load_full() else {
            return request;
        };
        if active.generation != edit.generation
            || active.identity != state.snapshot.identity()
            || active.revision != state.snapshot.revision()
        {
            return request;
        }
        if let Some(t) = active
            .preview
            .boundary_frame(state.snapshot.project().canvas.fps)
        {
            request.playhead_us = t;
            request.preview_override = Some(active.preview.clone());
            return request;
        }
        let paused_frame = (!self.transport.is_playing()).then(|| request.render_playhead_us());
        if active.preview.affects_preview(project, paused_frame) {
            request.preview_override = Some(active.preview.clone());
        }
        request
    }

    fn submit_locked(&self, state: &mut ControlState) {
        let Some(backend) = state.backend.as_ref().map(Arc::clone) else {
            return;
        };
        if project_is_empty(state.snapshot.project()) {
            backend.clear();
            return;
        }
        backend.request(self.build_request(state));
    }

    fn current_override(&self, state: &ControlState) -> Option<PreviewOverride> {
        let edit = state.active_edit?;
        if edit.kind == InteractiveEditKind::Scrub
            || edit.identity != state.snapshot.identity()
            || edit.revision != state.snapshot.revision()
        {
            return None;
        }
        let active = self.override_slot.load_full()?;
        (active.generation == edit.generation
            && active.identity == edit.identity
            && active.revision == edit.revision)
            .then_some(active.preview.clone())
    }
}

/// Shared controller coordinating the transient override slot, scrub debounce timer and preview
/// backend without routing gesture updates through `App::Message`.
pub struct PreviewController {
    inner: Arc<ControllerInner>,
    timer: Mutex<Option<JoinHandle<()>>>,
}

impl PreviewController {
    #[must_use]
    pub fn new(
        snapshot: Arc<ProjectSnapshot>,
        preview_scale: PreviewScale,
        transport: Arc<Transport>,
    ) -> Arc<Self> {
        let inner = Arc::new(ControllerInner {
            transport,
            override_slot: Arc::new(ArcSwapOption::empty()),
            state: Mutex::new(ControlState {
                snapshot,
                preview_scale,
                backend: None,
                active_edit: None,
                next_generation: 0,
                interactive_scrub: false,
                scrub_generation: 0,
                scrub_last_seek_at: None,
                deadline: None,
                has_timer: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
        });
        let controller = Arc::new(Self {
            inner,
            timer: Mutex::new(None),
        });
        let weak = Arc::downgrade(&controller.inner);
        let handle = thread::Builder::new()
            .name("kerframe-scrub-debounce".to_owned())
            .spawn(move || scrub_timer_loop(weak))
            .map_err(
                |error| tracing::warn!(%error,"scrub timer unavailable, using full resolution"),
            )
            .ok();
        controller.inner.lock_state().has_timer = handle.is_some();
        *controller
            .timer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = handle;
        controller
    }

    pub(crate) fn set_preview_scale(&self, scale: PreviewScale) {
        self.inner.lock_state().preview_scale = scale;
    }

    pub(crate) fn set_backend(&self, backend: Option<Arc<dyn PreviewBackend>>) {
        self.inner.lock_state().backend = backend;
    }

    #[must_use]
    pub fn is_interactive_scrub(&self) -> bool {
        self.inner.lock_state().interactive_scrub
    }

    /// Time remaining until the pending 60 ms scrub debounce fires, so the timeline can schedule
    /// one `RedrawRequested` at the deadline without polling or App messages.
    #[must_use]
    pub fn scrub_deadline_remaining(&self) -> Option<Duration> {
        let state = self.inner.lock_state();
        let (_, deadline) = state.deadline?;
        Some(deadline.saturating_duration_since(Instant::now()))
    }

    #[cfg(test)]
    pub(crate) fn scrub_generation(&self) -> u64 {
        self.inner.lock_state().scrub_generation
    }

    #[cfg(test)]
    pub(crate) fn has_pending_scrub_debounce(&self) -> bool {
        self.inner.lock_state().deadline.is_some()
    }

    #[must_use]
    pub fn active_edit(&self) -> Option<ActiveInteractiveEdit> {
        let state = self.inner.lock_state();
        state
            .active_edit
            .filter(|token| ControllerInner::token_is_current(&state, *token))
    }

    #[must_use]
    pub fn is_edit_active(&self, token: ActiveInteractiveEdit) -> bool {
        let state = self.inner.lock_state();
        ControllerInner::token_is_current(&state, token)
    }

    #[must_use]
    pub fn preview_override(&self) -> Option<PreviewOverride> {
        let state = self.inner.lock_state();
        self.inner.current_override(&state)
    }

    #[cfg(test)]
    pub(crate) fn current_request(&self) -> PreviewRequest {
        let state = self.inner.lock_state();
        self.inner.build_request(&state)
    }

    /// Submits the exact current preview request (programmatic transitions, commits, undo/redo).
    pub(crate) fn submit_current(&self) {
        let mut state = self.inner.lock_state();
        self.inner.submit_locked(&mut state);
    }

    /// Updates the immutable snapshot after an engine change and discards every transient
    /// interaction from the previous snapshot. Does not submit a preview request.
    pub(crate) fn on_project_changed(&self, snapshot: Arc<ProjectSnapshot>) {
        let mut state = self.inner.lock_state();
        state.snapshot = snapshot;
        state.active_edit = None;
        self.inner.override_slot.store(None);
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
    }

    /// Cancels any active gesture and/or scrub debounce. When `submit` is set, requests the exact
    /// base preview immediately so a released/rejected override never stays on screen.
    pub(crate) fn cancel_interactions(&self, submit: bool) {
        let mut state = self.inner.lock_state();
        state.active_edit = None;
        self.inner.override_slot.store(None);
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        if submit {
            self.inner.submit_locked(&mut state);
        }
    }

    /// Cancels an interactive scrub series and its timer without discarding an active move drag.
    pub(crate) fn reset_scrub(&self) {
        let mut state = self.inner.lock_state();
        if state
            .active_edit
            .is_some_and(|edit| edit.kind == InteractiveEditKind::Scrub)
        {
            state.active_edit = None;
        }
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
    }

    /// Starts a pointer gesture and returns its unique token. Old gesture results become stale.
    pub fn begin_interactive_edit(
        &self,
        kind: InteractiveEditKind,
        identity: u64,
        revision: u64,
    ) -> ActiveInteractiveEdit {
        let mut state = self.inner.lock_state();
        let generation = state.next_generation();
        let token = ActiveInteractiveEdit {
            identity,
            revision,
            generation,
            kind,
        };
        if identity != state.snapshot.identity() || revision != state.snapshot.revision() {
            return token;
        }
        let cleared = state
            .active_edit
            .take()
            .is_some_and(|previous| self.inner.clear_override_generation(previous.generation));
        if kind != InteractiveEditKind::Scrub {
            let restore = state.interactive_scrub || cleared;
            state.clear_scrub_timer();
            self.inner.wake.notify_all();
            if restore {
                self.inner.submit_locked(&mut state);
            }
        }
        state.active_edit = Some(token);
        token
    }

    /// Publishes (or clears) the drag override for `token`. Stale tokens never touch a newer
    /// gesture's slot and never overwrite it with late results.
    pub fn move_preview(&self, token: ActiveInteractiveEdit, placement: Option<PreviewOverride>) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || matches!(
                token.kind,
                InteractiveEditKind::Scrub
                    | InteractiveEditKind::VolumeDrag
                    | InteractiveEditKind::WorkAreaDrag
                    | InteractiveEditKind::TrackGainDrag
            )
        {
            return;
        }
        match placement {
            Some(placement) => {
                let existing = self.inner.override_slot.load_full();
                if existing.as_ref().is_some_and(|active| {
                    active.generation == token.generation
                        && active.identity == token.identity
                        && active.revision == token.revision
                        && active.preview == placement
                }) {
                    return;
                }
                self.inner
                    .override_slot
                    .store(Some(Arc::new(ActivePreviewOverride {
                        identity: token.identity,
                        revision: token.revision,
                        generation: token.generation,
                        preview: placement,
                    })));
                self.inner.submit_locked(&mut state);
            }
            None => {
                if self.inner.clear_override_generation(token.generation) {
                    self.inner.submit_locked(&mut state);
                }
            }
        }
    }

    /// Finishes a move drag. `submit_base` requests the base frame immediately; valid commits
    /// clear the slot without submitting so the caller's transaction request becomes final.
    pub fn finish_move_edit(&self, token: ActiveInteractiveEdit, submit_base: bool) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind == InteractiveEditKind::Scrub
        {
            return;
        }
        state.active_edit = None;
        let cleared = self.inner.clear_override_generation(token.generation);
        if submit_base && cleared {
            self.inner.submit_locked(&mut state);
        }
    }

    /// Starts a scrub gesture at `time_us`, pausing/seeking the shared transport immediately.
    pub fn scrub_begin(&self, token: ActiveInteractiveEdit, time_us: TimeUs) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        self.inner.transport.seek_preserving_playback(time_us);
        state.interactive_scrub = false;
        state.deadline = None;
        state.scrub_last_seek_at = Some(Instant::now());
        let _ = state.next_scrub_generation();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    fn seek_locked(&self, state: &mut ControlState, time_us: TimeUs, moving: bool) {
        self.inner.transport.seek(time_us);
        let now = Instant::now();
        let interactive = state.has_timer
            && (moving
                || state.interactive_scrub
                || state
                    .scrub_last_seek_at
                    .is_some_and(|last| now.saturating_duration_since(last) < SCRUB_DEBOUNCE));
        state.scrub_last_seek_at = Some(now);
        let generation = state.next_scrub_generation();
        state.interactive_scrub = interactive;
        state.deadline = interactive.then_some((generation, now + SCRUB_DEBOUNCE));
        self.inner.wake.notify_all();
        self.inner.submit_locked(state);
    }

    /// Updates an active scrub gesture: seeks locally, enters interactive downscale and resets
    /// the single 60 ms debounce deadline.
    pub fn scrub_update(&self, token: ActiveInteractiveEdit, time_us: TimeUs) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        let transport = &self.inner.transport;
        if !transport.is_playing()
            && transport.playhead_us() == time_us.clamp(0, transport.end_us())
        {
            return;
        }
        self.seek_locked(&mut state, time_us, true);
    }

    /// Ends a scrub gesture with an exact final seek and immediately requests the full-quality
    /// frame, cancelling the debounce.
    pub fn scrub_end(&self, token: ActiveInteractiveEdit, final_time_us: Option<TimeUs>) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        if let Some(time_us) = final_time_us {
            self.inner.transport.seek(time_us);
        }
        state.active_edit = None;
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    /// Ends a ruler click that never became a drag, preserving playback when it was running.
    pub fn scrub_end_click(&self, token: ActiveInteractiveEdit, final_time_us: Option<TimeUs>) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        if let Some(time_us) = final_time_us {
            if self.inner.transport.is_playing() {
                self.inner.transport.seek_preserving_playback(time_us);
            } else {
                self.inner.transport.seek(time_us);
            }
        }
        state.active_edit = None;
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    /// Cancels a scrub gesture (focus loss/tool change) at the current playhead and requests the
    /// exact frame while cancelling its timer.
    pub fn scrub_cancel(&self, token: ActiveInteractiveEdit) {
        self.scrub_end(token, None);
    }

    /// Programmatic `Message::Seek`: seeks the shared transport and preserves the single-click
    /// exact vs rapid-series downscale/debounce behavior without involving the widget gesture.
    pub fn programmatic_seek(&self, time_us: TimeUs) {
        let mut state = self.inner.lock_state();
        self.seek_locked(&mut state, time_us, false);
    }
}

impl Drop for PreviewController {
    fn drop(&mut self) {
        {
            let mut state = self.inner.lock_state();
            state.shutdown = true;
            state.deadline = None;
        }
        self.inner.wake.notify_all();
        let mut timer = self.timer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = timer.take() {
            let _ = handle.join();
        }
    }
}

fn project_is_empty(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .all(|track| track.clips.is_empty())
}

fn scrub_timer_loop(weak: Weak<ControllerInner>) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let mut state = inner.lock_state();
    loop {
        if state.shutdown {
            return;
        }
        let Some((generation, deadline)) = state.deadline else {
            state = inner
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let now = Instant::now();
        if deadline > now {
            let (next, _) = inner
                .wake
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            continue;
        }
        state.deadline = None;
        if state.interactive_scrub && state.scrub_generation == generation {
            state.interactive_scrub = false;
            state.scrub_last_seek_at = None;
            let _ = state.next_scrub_generation();
            inner.submit_locked(&mut state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::{CanvasSettings, Clip, ClipId, TextClipData, Track, TrackId, TrackKind};
    use kerframe_render::{PreviewFrame, PreviewRenderer, RgbaFrame};

    struct TestBackend {
        renderer: Arc<PreviewRenderer<RgbaFrame>>,
    }

    impl PreviewBackend for TestBackend {
        fn request(&self, request: PreviewRequest) {
            self.renderer.request(request);
        }

        fn clear(&self) {
            self.renderer.clear();
        }

        fn frame_for_current(
            &self,
            _playhead_us: TimeUs,
        ) -> Option<Arc<PreviewFrame<kerframe_render::GpuPreviewImage>>> {
            None
        }

        fn current_view_key(&self) -> Option<[u8; 32]> {
            self.renderer.current_view_key()
        }

        fn is_current_complete(&self) -> bool {
            self.renderer.is_current_complete()
        }

        fn current_error(&self) -> Option<String> {
            self.renderer.current_error()
        }
    }

    fn snapshot() -> Arc<ProjectSnapshot> {
        let mut project = Project::new(CanvasSettings::default());
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("title"),
            0,
            5_000_000,
        )));
        project.push_track(track);
        Arc::new(ProjectSnapshot::new(1, project))
    }

    #[test]
    fn scrub_jitter_stale_tokens_move_and_timer_failure() {
        let snapshot = snapshot();
        let id = snapshot.identity();
        let rev = snapshot.revision();
        let c = PreviewController::new(
            snapshot,
            PreviewScale::Full,
            Arc::new(Transport::new(None, None, 1_000_000)),
        );
        let begin = |kind| c.begin_interactive_edit(kind, id, rev);
        let t = begin(InteractiveEditKind::Scrub);
        c.scrub_begin(t, 100);
        let generation = c.scrub_generation();
        c.scrub_update(t, 100);
        assert_eq!(generation, c.scrub_generation());
        assert!(!c.is_interactive_scrub());
        c.scrub_update(t, 1_000_000);
        let generation = c.scrub_generation();
        c.scrub_update(t, 1_100_000);
        assert_eq!(generation, c.scrub_generation());
        let stale = c.begin_interactive_edit(InteractiveEditKind::MoveClip, id, rev + 1);
        assert!(!c.is_edit_active(stale));
        assert_eq!(c.active_edit(), Some(t));
        let m = begin(InteractiveEditKind::MoveClip);
        assert!(!c.has_pending_scrub_debounce());
        assert!(!c.current_request().interactive_scrub);
        c.finish_move_edit(m, true);
        assert!(c.active_edit().is_none());
        c.inner.lock_state().has_timer = false;
        c.programmatic_seek(1);
        c.programmatic_seek(2);
        assert!(!c.is_interactive_scrub());
        let t = begin(InteractiveEditKind::Scrub);
        c.scrub_begin(t, 3);
        c.scrub_update(t, 4);
        assert!(!c.is_interactive_scrub());
        assert!(c.scrub_deadline_remaining().is_none());
    }

    #[test]
    fn stale_move_results_never_clear_a_newer_gesture() {
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        let snapshot = snapshot();
        let identity = snapshot.identity();
        let revision = snapshot.revision();
        let controller = PreviewController::new(snapshot, PreviewScale::Full, transport);
        let first =
            controller.begin_interactive_edit(InteractiveEditKind::MoveClip, identity, revision);
        let second =
            controller.begin_interactive_edit(InteractiveEditKind::MoveClip, identity, revision);
        let placement = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: "a".into(),
            source_start: 0,
            target_track_id: "t".into(),
            timeline_start: 100_000,
        };
        controller.move_preview(second, Some(placement.clone()));
        assert_eq!(controller.preview_override().as_ref(), Some(&placement));
        controller.move_preview(first, None);
        controller.finish_move_edit(first, true);
        assert_eq!(
            controller.preview_override(),
            Some(placement),
            "stale gesture cleanup must not clobber a newer override"
        );
        controller.finish_move_edit(second, false);
        assert_eq!(controller.preview_override(), None);
    }

    #[test]
    fn scrub_debounce_fires_latest_generation_and_cancels_on_reset() {
        let transport = Arc::new(Transport::new(None, None, 5_000_000));
        let snapshot = snapshot();
        let identity = snapshot.identity();
        let revision = snapshot.revision();
        let controller = PreviewController::new(snapshot, PreviewScale::Full, transport);
        let renders = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&renders);
        let renderer = Arc::new(
            PreviewRenderer::spawn(move |request: &PreviewRequest| {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((request.playhead_us, request.interactive_scrub));
                Ok(RgbaFrame {
                    width: 1,
                    height: 1,
                    data: vec![0; 4],
                })
            })
            .expect("preview worker"),
        );
        controller.set_backend(Some(Arc::new(TestBackend {
            renderer: Arc::clone(&renderer),
        })));
        let token =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(token, 100_000);
        controller.scrub_update(token, 200_000);
        controller.scrub_update(token, 300_000);
        assert!(controller.is_interactive_scrub());
        assert!(controller.has_pending_scrub_debounce());
        let deadline = Instant::now() + Duration::from_secs(2);
        while controller.is_interactive_scrub() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!controller.is_interactive_scrub());
        assert!(!controller.has_pending_scrub_debounce());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let done = renders
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last()
                .is_some_and(|entry| *entry == (300_000, false));
            if done || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let entries = renders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            entries.iter().any(|entry| entry.1),
            "interactive scrub requests must render downscaled frames: {entries:?}"
        );
        assert_eq!(
            entries.last(),
            Some(&(300_000, false)),
            "the last rendered frame must be the exact debounced frame"
        );

        controller.scrub_update(token, 400_000);
        assert!(controller.has_pending_scrub_debounce());
        controller.scrub_cancel(token);
        assert!(!controller.has_pending_scrub_debounce());
        assert!(!controller.is_interactive_scrub());
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let exact = renders
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|entry| **entry == (400_000, false))
                .count();
            if exact >= 1 || Instant::now() >= deadline {
                assert_eq!(exact, 1, "cancel must submit one exact frame");
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(80));
        let entries = renders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            entries
                .iter()
                .filter(|entry| **entry == (400_000, false))
                .count(),
            1,
            "cancelled debounce must not fire a second timer"
        );
    }

    #[test]
    fn ruler_click_preserves_playback_while_drag_scrub_pauses() {
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        let snapshot = snapshot();
        let identity = snapshot.identity();
        let revision = snapshot.revision();
        let controller =
            PreviewController::new(snapshot, PreviewScale::Full, Arc::clone(&transport));
        transport.play();
        assert!(transport.is_playing());
        let click =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(click, 300_000);
        assert!(transport.is_playing(), "ruler click keeps playback running");
        assert!((300_000..310_000).contains(&transport.playhead_us()));
        controller.scrub_end_click(click, Some(300_000));
        assert!(
            transport.is_playing(),
            "click release keeps playback running"
        );
        assert!(controller.active_edit().is_none());

        let drag =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(drag, 100_000);
        assert!(transport.is_playing());
        controller.scrub_update(drag, 200_000);
        assert!(
            !transport.is_playing(),
            "dragging the ruler pauses playback for scrubbing"
        );
        assert_eq!(transport.playhead_us(), 200_000);
        controller.scrub_end(drag, Some(250_000));
        assert!(!transport.is_playing());
        assert_eq!(transport.playhead_us(), 250_000);
        assert!(controller.active_edit().is_none());
    }
}
