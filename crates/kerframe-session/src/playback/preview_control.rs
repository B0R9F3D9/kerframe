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

use crate::{PreviewBackend, PreviewRequest, PreviewScale};
use arc_swap::ArcSwapOption;
use kerframe_audio::ShuttleRate;
use kerframe_core::{ClipId, Project, ProjectSnapshot, TimeUs, TrackId};
use kerframe_render::PreviewOverride;

use super::transport::Transport;

pub const SCRUB_DEBOUNCE: Duration = Duration::from_millis(60);
const PREROLL_TIMEOUT: Duration = Duration::from_millis(45);
const PREROLL_POLL: Duration = Duration::from_millis(2);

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
    MarkerDrag,
    Scrub,
    Gizmo,
    InspectorDrag,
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
#[derive(Clone, Debug, PartialEq)]
pub struct ActivePreviewOverride {
    pub identity: u64,
    pub revision: u64,
    pub generation: u64,
    pub preview: PreviewOverride,
}

struct PrerollWait {
    token: u64,
    view_key: [u8; 32],
    deadline: Instant,
}

struct ControlState {
    snapshot: Arc<ProjectSnapshot>,
    preview_scale: PreviewScale,
    viewport_width: u32,
    viewport_height: u32,
    backend: Option<Arc<dyn PreviewBackend>>,
    active_edit: Option<ActiveInteractiveEdit>,
    preview_project: Option<Arc<ProjectSnapshot>>,
    next_generation: u64,
    interactive_scrub: bool,
    scrub_downscale_enabled: bool,
    scrub_debounce: Duration,
    scrub_min_scale: PreviewScale,
    bypass_all_fx: bool,
    scrub_generation: u64,
    scrub_last_seek_at: Option<Instant>,
    deadline: Option<(u64, Instant)>,
    preroll: Option<PrerollWait>,
    preroll_timeout: Duration,
    next_preroll_token: u64,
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

    fn next_preroll_token(&mut self) -> u64 {
        self.next_preroll_token = self.next_preroll_token.wrapping_add(1);
        if self.next_preroll_token == 0 {
            self.next_preroll_token = 1;
        }
        self.next_preroll_token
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

    fn base_request(state: &ControlState, playhead_us: TimeUs) -> PreviewRequest {
        let use_preview_project = state
            .active_edit
            .is_some_and(|edit| edit.kind == InteractiveEditKind::InspectorDrag);
        let snapshot = if use_preview_project {
            state.preview_project.as_ref().unwrap_or(&state.snapshot)
        } else {
            &state.snapshot
        };
        let project = snapshot.project();
        let (viewport_width, viewport_height) = fit_viewport(
            (state.viewport_width, state.viewport_height),
            (project.canvas.width, project.canvas.height),
        );
        PreviewRequest {
            snapshot: Arc::clone(snapshot),
            playhead_us,
            preview_scale: state.preview_scale,
            viewport_width,
            viewport_height,
            preview_override: None,
            interactive_scrub: state.interactive_scrub && state.scrub_downscale_enabled,
            scrub_min_scale: state.scrub_min_scale,
            bypass_all_fx: state.bypass_all_fx,
        }
    }

    fn build_request(&self, state: &ControlState) -> PreviewRequest {
        let project = state.snapshot.project();
        let mut request = Self::base_request(state, self.transport.playhead_us());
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

    /// Arms audio at the current playhead and asks for the exact preroll frame. The waiting
    /// gate opens as soon as that frame completes or the bounded timeout expires.
    fn begin_preroll_locked(&self, state: &mut ControlState) -> bool {
        self.begin_preroll_with_rate_locked(state, ShuttleRate::NORMAL)
    }

    fn begin_preroll_with_rate_locked(&self, state: &mut ControlState, rate: ShuttleRate) -> bool {
        state.preroll = None;
        state.interactive_scrub = false;
        state.deadline = None;
        state.scrub_last_seek_at = None;
        let _ = state.next_scrub_generation();
        let token = state.next_preroll_token();
        let Some(target) = self.transport.arm_preroll(rate, token) else {
            return false;
        };
        self.override_slot.store(None);
        let request = Self::base_request(state, target);
        if let Some(backend) = state.backend.as_ref().map(Arc::clone) {
            let view_key = request.view_key();
            backend.request(request);
            state.preroll = Some(PrerollWait {
                token,
                view_key,
                deadline: Instant::now() + state.preroll_timeout,
            });
            self.wake.notify_all();
        } else {
            let _ = self.transport.start_armed(token);
        }
        true
    }
}

/// Shared controller coordinating the transient override slot, scrub debounce timer and preview
/// backend without routing gesture updates through `App::Message`.
pub struct PreviewController {
    inner: Arc<ControllerInner>,
    timer: Mutex<Option<JoinHandle<()>>>,
}

pub fn fit_viewport((w, h): (u32, u32), (cw, ch): (u32, u32)) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (cw, ch);
    }
    let scale = (w as f64 / cw.max(1) as f64).min(h as f64 / ch.max(1) as f64);
    (
        (cw as f64 * scale).round().max(1.) as u32,
        (ch as f64 * scale).round().max(1.) as u32,
    )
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
                viewport_width: 0,
                viewport_height: 0,
                backend: None,
                active_edit: None,
                preview_project: None,
                next_generation: 0,
                interactive_scrub: false,
                scrub_downscale_enabled: true,
                scrub_debounce: SCRUB_DEBOUNCE,
                scrub_min_scale: PreviewScale::Eighth,
                bypass_all_fx: false,
                scrub_generation: 0,
                scrub_last_seek_at: None,
                deadline: None,
                preroll: None,
                preroll_timeout: PREROLL_TIMEOUT,
                next_preroll_token: 0,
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
            .spawn(move || scrub_timer_loop(&weak))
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

    pub fn set_preview_scale(&self, scale: PreviewScale) {
        self.inner.lock_state().preview_scale = scale;
    }

    /// Preview-only FX bypass flag; never mutates the project or creates an interactive edit.
    pub fn set_bypass_all_fx(&self, bypass: bool) {
        let mut state = self.inner.lock_state();
        if state.bypass_all_fx == bypass {
            return;
        }
        state.bypass_all_fx = bypass;
        self.inner.submit_locked(&mut state);
    }

    #[must_use]
    pub fn bypass_all_fx(&self) -> bool {
        self.inner.lock_state().bypass_all_fx
    }

    pub fn set_viewport_size(&self, width: u32, height: u32) {
        let mut state = self.inner.lock_state();
        state.viewport_width = width.max(1);
        state.viewport_height = height.max(1);
    }

    /// Applies `settings.json.hardware` Dynamic Scrub Downscale controls.
    pub fn configure_scrub(&self, enabled: bool, debounce_ms: u32, min_scale: PreviewScale) {
        let debounce = Duration::from_millis(u64::from(debounce_ms.max(1)));
        let mut state = self.inner.lock_state();
        state.scrub_downscale_enabled = enabled;
        state.scrub_debounce = debounce;
        state.scrub_min_scale = min_scale;
        if !enabled {
            if state.interactive_scrub || state.deadline.is_some() {
                state.clear_scrub_timer();
                self.inner.wake.notify_all();
                self.inner.submit_locked(&mut state);
            }
        } else if state.interactive_scrub
            && let Some(last) = state.scrub_last_seek_at
        {
            let generation = state.next_scrub_generation();
            state.deadline = Some((generation, last + debounce));
            self.inner.wake.notify_all();
        }
    }

    #[must_use]
    pub fn scrub_downscale_enabled(&self) -> bool {
        self.inner.lock_state().scrub_downscale_enabled
    }

    #[must_use]
    pub fn scrub_debounce(&self) -> Duration {
        self.inner.lock_state().scrub_debounce
    }

    #[must_use]
    pub fn scrub_min_scale(&self) -> PreviewScale {
        self.inner.lock_state().scrub_min_scale
    }

    /// Finishes a rapid programmatic seek series at the exact final frame.
    pub fn finish_scrub_exact(&self) {
        let mut state = self.inner.lock_state();
        state.preroll = None;
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    /// Seeks the shared transport immediately and submits the exact frame (frame stepping).
    pub fn seek_exact(&self, time_us: TimeUs) {
        let mut state = self.inner.lock_state();
        state.preroll = None;
        self.inner.transport.seek(time_us);
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    /// Live track-gain drag update written straight into the lock-free audio override.
    pub fn preview_track_gain(&self, track_id: &TrackId, gain_db: f32) {
        self.inner.transport.preview_track_gain(track_id, gain_db);
    }

    /// Cancels whatever live track-gain preview the transport currently holds.
    pub fn clear_track_gain_preview(&self) {
        self.inner.transport.clear_track_gain_preview();
    }

    /// Publishes a transient modified project snapshot for an inspector drag without touching
    /// the engine, `Project`, `Undo/Redo` or revision.
    pub fn preview_inspector_project(&self, token: ActiveInteractiveEdit, project: Project) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::InspectorDrag
        {
            return;
        }
        state.preview_project = Some(Arc::new(ProjectSnapshot::new(
            state.snapshot.revision(),
            project,
        )));
        self.inner.submit_locked(&mut state);
    }

    /// Ends an inspector drag, discarding its transient snapshot. When `submit_base` is set
    /// the exact base preview is requested immediately (cancel/no-op); valid commits clear the
    /// slot and let the caller's transaction request become final.
    pub fn finish_inspector_edit(&self, token: ActiveInteractiveEdit, submit_base: bool) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::InspectorDrag
        {
            return;
        }
        state.active_edit = None;
        state.preview_project = None;
        if submit_base {
            self.inner.submit_locked(&mut state);
        }
    }

    /// Live clip-volume drag update written straight into the lock-free audio override.
    pub fn preview_clip_volume(&self, clip_id: &ClipId, volume: f32) {
        self.inner.transport.preview_clip_volume(clip_id, volume);
    }

    /// Removes a cancelled clip-volume live preview.
    pub fn clear_clip_volume_preview(&self, clip_id: &ClipId) {
        self.inner.transport.clear_clip_volume_preview(clip_id);
    }

    /// Updates the cached snapshot without submitting a preview request or clearing video caches.
    pub fn on_project_changed_audio_only(&self, snapshot: Arc<ProjectSnapshot>) {
        let mut state = self.inner.lock_state();
        state.snapshot = snapshot;
    }

    pub fn set_backend(&self, backend: Option<Arc<dyn PreviewBackend>>) {
        self.inner.lock_state().backend = backend;
    }

    #[cfg(test)]
    fn set_preroll_timeout(&self, timeout: Duration) {
        self.inner.lock_state().preroll_timeout = timeout;
    }

    #[must_use]
    pub fn is_interactive_scrub(&self) -> bool {
        self.inner.lock_state().interactive_scrub
    }

    /// True while playback is armed waiting for its preroll frame or the hard timeout.
    #[must_use]
    pub fn is_preroll_waiting(&self) -> bool {
        let state = self.inner.lock_state();
        state.preroll.is_some() && self.inner.transport.active_preroll_token() != 0
    }

    /// Time remaining until the pending 60 ms scrub debounce fires, so the timeline can schedule
    /// one `RedrawRequested` at the deadline without polling or App messages.
    #[must_use]
    pub fn scrub_deadline_remaining(&self) -> Option<Duration> {
        let state = self.inner.lock_state();
        let (_, deadline) = state.deadline?;
        Some(deadline.saturating_duration_since(Instant::now()))
    }

    pub fn scrub_generation(&self) -> u64 {
        self.inner.lock_state().scrub_generation
    }

    pub fn has_pending_scrub_debounce(&self) -> bool {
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

    pub fn current_request(&self) -> PreviewRequest {
        let state = self.inner.lock_state();
        self.inner.build_request(&state)
    }

    /// Submits the exact current preview request (programmatic transitions, commits, undo/redo).
    pub fn submit_current(&self) {
        let mut state = self.inner.lock_state();
        self.inner.submit_locked(&mut state);
    }

    /// Updates the immutable snapshot after an engine change and discards every transient
    /// interaction from the previous snapshot. Does not submit a preview request.
    pub fn on_project_changed(&self, snapshot: Arc<ProjectSnapshot>) {
        let mut state = self.inner.lock_state();
        state.snapshot = snapshot;
        state.active_edit = None;
        state.preview_project = None;
        self.inner.override_slot.store(None);
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
    }

    /// Cancels any active gesture and/or scrub debounce. When `submit` is set, requests the exact
    /// base preview immediately so a released/rejected override never stays on screen.
    pub fn cancel_interactions(&self, submit: bool) {
        let mut state = self.inner.lock_state();
        state.active_edit = None;
        state.preview_project = None;
        self.inner.override_slot.store(None);
        state.clear_scrub_timer();
        self.inner.wake.notify_all();
        if submit {
            self.inner.submit_locked(&mut state);
        }
    }

    /// Cancels an interactive scrub series and its timer without discarding an active move drag.
    pub fn reset_scrub(&self) {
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
            state.preview_project = None;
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
                    | InteractiveEditKind::MarkerDrag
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
        state.preview_project = None;
        let cleared = self.inner.clear_override_generation(token.generation);
        if submit_base && cleared {
            self.inner.submit_locked(&mut state);
        }
    }

    /// Starts a scrub gesture at `time_us`: active playback pauses immediately with the
    /// transport fade-out, while the playhead/frame move locally with no audio command spam.
    pub fn scrub_begin(&self, token: ActiveInteractiveEdit, time_us: TimeUs) {
        let mut state = self.inner.lock_state();
        if !ControllerInner::token_is_current(&state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        state.preroll = None;
        if self.inner.transport.is_playing() {
            self.inner.transport.pause();
        }
        self.inner.transport.scrub_seek(time_us);
        state.interactive_scrub = false;
        state.deadline = None;
        state.scrub_last_seek_at = Some(Instant::now());
        let _ = state.next_scrub_generation();
        self.inner.wake.notify_all();
        self.inner.submit_locked(&mut state);
    }

    fn scrub_seek_locked(&self, state: &mut ControlState, time_us: TimeUs, moving: bool) {
        self.inner.transport.scrub_seek(time_us);
        let now = Instant::now();
        let debounce = state.scrub_debounce;
        let interactive = state.has_timer
            && state.scrub_downscale_enabled
            && (moving
                || state.interactive_scrub
                || state
                    .scrub_last_seek_at
                    .is_some_and(|last| now.saturating_duration_since(last) < debounce));
        state.scrub_last_seek_at = Some(now);
        let generation = state.next_scrub_generation();
        state.interactive_scrub = interactive;
        state.deadline = interactive.then_some((generation, now + debounce));
        self.inner.wake.notify_all();
        self.inner.submit_locked(state);
    }

    fn seek_locked(&self, state: &mut ControlState, time_us: TimeUs, moving: bool) {
        state.preroll = None;
        self.inner.transport.seek(time_us);
        let now = Instant::now();
        let debounce = state.scrub_debounce;
        let interactive = state.has_timer
            && state.scrub_downscale_enabled
            && (moving
                || state.interactive_scrub
                || state
                    .scrub_last_seek_at
                    .is_some_and(|last| now.saturating_duration_since(last) < debounce));
        state.scrub_last_seek_at = Some(now);
        let generation = state.next_scrub_generation();
        state.interactive_scrub = interactive;
        state.deadline = interactive.then_some((generation, now + debounce));
        self.inner.wake.notify_all();
        self.inner.submit_locked(state);
    }

    /// Updates an active scrub gesture: seeks locally, enters interactive downscale and resets
    /// the single 60 ms debounce deadline. No audio command is queued while dragging.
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
        self.scrub_seek_locked(&mut state, time_us, true);
    }

    fn finish_scrub_locked(
        &self,
        state: &mut ControlState,
        token: ActiveInteractiveEdit,
        final_time_us: Option<TimeUs>,
        resume_playback: bool,
    ) {
        if !ControllerInner::token_is_current(state, token)
            || token.kind != InteractiveEditKind::Scrub
        {
            return;
        }
        if let Some(time_us) = final_time_us {
            self.inner.transport.scrub_seek(time_us);
        }
        state.active_edit = None;
        state.clear_scrub_timer();
        if resume_playback && self.inner.begin_preroll_locked(state) {
            self.inner.wake.notify_all();
            return;
        }
        self.inner.wake.notify_all();
        self.inner.submit_locked(state);
    }

    /// Ends a drag scrub at the exact final position and starts playback through the one
    /// bounded preroll when playback was running before the gesture.
    pub fn scrub_end(
        &self,
        token: ActiveInteractiveEdit,
        final_time_us: Option<TimeUs>,
        resume_playback: bool,
    ) {
        let mut state = self.inner.lock_state();
        self.finish_scrub_locked(&mut state, token, final_time_us, resume_playback);
    }

    /// Ends a quick ruler click at the exact target, cancelling the debounce immediately and
    /// resuming through the same single preroll when playback was running before the click.
    pub fn scrub_end_click(
        &self,
        token: ActiveInteractiveEdit,
        final_time_us: Option<TimeUs>,
        resume_playback: bool,
    ) {
        let mut state = self.inner.lock_state();
        self.finish_scrub_locked(&mut state, token, final_time_us, resume_playback);
    }

    /// Cancels a scrub gesture (focus loss/tool change) at the current playhead and requests the
    /// exact frame while cancelling its timer.
    pub fn scrub_cancel(&self, token: ActiveInteractiveEdit) {
        self.scrub_end(token, None, false);
    }

    /// Toggles playback. Starting goes through the bounded preroll gate; pausing fades out.
    pub fn toggle_playback(&self) {
        if self.inner.transport.is_playing() {
            self.inner.transport.pause();
            let mut state = self.inner.lock_state();
            state.preroll = None;
            self.inner.wake.notify_all();
            self.inner.submit_locked(&mut state);
        } else {
            let mut state = self.inner.lock_state();
            let _ = self.inner.begin_preroll_locked(&mut state);
        }
    }

    /// Applies a J/K/L shuttle rate. Paused forward starts through the bounded preroll gate;
    /// changing speed during playback re-anchors the shared clock without stopping the worker.
    pub fn shuttle(&self, rate: ShuttleRate) {
        if rate == ShuttleRate::PAUSED {
            if self.inner.transport.is_playing() {
                self.inner.transport.pause();
            }
            let mut state = self.inner.lock_state();
            state.preroll = None;
            self.inner.wake.notify_all();
            self.inner.submit_locked(&mut state);
            return;
        }
        if self.inner.transport.is_playing() {
            self.inner.transport.shuttle(rate);
            let mut state = self.inner.lock_state();
            state.preroll = None;
            self.inner.wake.notify_all();
            self.inner.submit_locked(&mut state);
        } else {
            let mut state = self.inner.lock_state();
            let _ = self.inner.begin_preroll_with_rate_locked(&mut state, rate);
        }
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

fn scrub_timer_loop(weak: &Weak<ControllerInner>) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let mut state = inner.lock_state();
    loop {
        if state.shutdown {
            return;
        }
        let now = Instant::now();
        let mut changed = false;
        if let Some(wait) = state.preroll.as_ref() {
            if inner.transport.active_preroll_token() != wait.token {
                state.preroll = None;
                changed = true;
            } else {
                let ready = state.backend.as_ref().is_none_or(|backend| {
                    backend.current_view_key() == Some(wait.view_key)
                        && backend.is_current_complete()
                });
                if ready || now >= wait.deadline {
                    let wait = state.preroll.take();
                    if let Some(wait) = wait {
                        let _ = inner.transport.start_armed(wait.token);
                    }
                    changed = true;
                }
            }
        }
        if let Some((generation, deadline)) = state.deadline
            && deadline <= Instant::now()
        {
            state.deadline = None;
            if state.interactive_scrub && state.scrub_generation == generation {
                state.interactive_scrub = false;
                state.scrub_last_seek_at = None;
                let _ = state.next_scrub_generation();
                inner.submit_locked(&mut state);
                changed = true;
            }
        }
        if changed {
            continue;
        }
        let mut next = state.deadline.map(|(_, deadline)| deadline);
        if let Some(wait) = &state.preroll {
            let poll = Instant::now() + PREROLL_POLL;
            let limit = wait.deadline.min(poll);
            next = Some(next.map_or(limit, |current| current.min(limit)));
        }
        match next {
            Some(deadline) => {
                let now = Instant::now();
                if deadline <= now {
                    continue;
                }
                let (next_state, _) = inner
                    .wake
                    .wait_timeout(state, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                state = next_state;
            }
            None => {
                state = inner
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PreviewFrame, PreviewRenderer};
    use kerframe_core::{CanvasSettings, Clip, ClipId, TextClipData, Track, TrackId, TrackKind};
    use kerframe_render::RgbaFrame;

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
        ) -> Option<Arc<PreviewFrame<crate::GpuPreviewImage>>> {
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

    fn scrub_fixture() -> (
        Arc<PreviewController>,
        Arc<Mutex<Vec<(TimeUs, bool)>>>,
        u64,
        u64,
    ) {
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
        (controller, renders, identity, revision)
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
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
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
    fn scrub_debounce_fires_latest_generation_and_renders_exact() {
        let (controller, renders, identity, revision) = scrub_fixture();
        let token =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(token, 100_000);
        controller.scrub_update(token, 200_000);
        controller.scrub_update(token, 300_000);
        assert!(controller.is_interactive_scrub());
        assert!(controller.has_pending_scrub_debounce());
        assert!(
            crate::test_support::wait_until(
                || !controller.is_interactive_scrub(),
                Duration::from_secs(2)
            ),
            "interactive scrub must finish its debounce"
        );
        assert!(!controller.is_interactive_scrub());
        assert!(!controller.has_pending_scrub_debounce());
        assert!(
            crate::test_support::wait_until(
                || renders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .last()
                    .is_some_and(|entry| *entry == (300_000, false)),
                Duration::from_secs(2)
            ),
            "debounced exact frame must render"
        );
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
    }

    #[test]
    fn scrub_cancel_submits_one_exact_frame_and_cancels_timer() {
        let (controller, renders, identity, revision) = scrub_fixture();
        let token =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(token, 100_000);
        controller.scrub_update(token, 400_000);
        assert!(controller.has_pending_scrub_debounce());
        controller.scrub_cancel(token);
        assert!(!controller.has_pending_scrub_debounce());
        assert!(!controller.is_interactive_scrub());
        assert!(
            crate::test_support::wait_until(
                || renders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&(400_000, false)),
                Duration::from_secs(2)
            ),
            "cancel must submit one exact frame"
        );
        assert_eq!(
            renders
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|entry| **entry == (400_000, false))
                .count(),
            1,
            "cancel must submit one exact frame"
        );
        crate::test_support::pause(Duration::from_millis(80));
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
    fn ruler_click_and_drag_pause_immediately_then_arm_once_on_release()
    -> Result<(), Box<dyn std::error::Error>> {
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        let snapshot = snapshot();
        let identity = snapshot.identity();
        let revision = snapshot.revision();
        let controller =
            PreviewController::new(snapshot, PreviewScale::Full, Arc::clone(&transport));
        transport.play();
        assert!(transport.is_playing());
        let _ = transport.take_test_command_log();

        let click =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(click, 300_000);
        assert!(
            !transport.is_playing(),
            "ruler press during playback pauses audio immediately"
        );
        assert_eq!(transport.playhead_us(), 300_000);
        assert_eq!(
            transport.take_test_command_log(),
            vec![kerframe_audio::PlaybackCommand::Pause]
        );
        controller.scrub_end_click(click, Some(300_000), true);
        assert!(transport.is_playing());
        let commands = transport.take_test_command_log();
        assert_eq!(
            commands.len(),
            2,
            "exactly one Arm+StartArmed: {commands:?}"
        );
        let token = match commands[0] {
            kerframe_audio::PlaybackCommand::Arm {
                timeline_us, token, ..
            } => {
                assert_eq!(timeline_us, 300_000);
                token
            }
            ref other => return Err(format!("expected Arm, got {other:?}").into()),
        };
        assert_eq!(
            commands[1],
            kerframe_audio::PlaybackCommand::StartArmed { token }
        );
        assert!(controller.active_edit().is_none());

        let drag =
            controller.begin_interactive_edit(InteractiveEditKind::Scrub, identity, revision);
        controller.scrub_begin(drag, 100_000);
        assert!(!transport.is_playing());
        assert_eq!(transport.playhead_us(), 100_000);
        let _ = transport.take_test_command_log();
        for time in [150_000, 200_000, 250_000] {
            controller.scrub_update(drag, time);
            assert_eq!(transport.playhead_us(), time);
        }
        assert!(
            transport.take_test_command_log().is_empty(),
            "dragging must not send Locate/Pause commands"
        );
        controller.scrub_end(drag, Some(250_000), true);
        assert!(transport.is_playing());
        let commands = transport.take_test_command_log();
        assert_eq!(
            commands.len(),
            2,
            "drag release must arm once: {commands:?}"
        );
        let token = match commands[0] {
            kerframe_audio::PlaybackCommand::Arm {
                timeline_us, token, ..
            } => {
                assert_eq!(timeline_us, 250_000);
                token
            }
            ref other => return Err(format!("expected Arm, got {other:?}").into()),
        };
        assert_eq!(
            commands[1],
            kerframe_audio::PlaybackCommand::StartArmed { token }
        );
        assert_eq!(transport.anchor_us(), 250_000);
        assert!(transport.playhead_us() >= 250_000);
        assert!(controller.active_edit().is_none());
        Ok(())
    }

    #[test]
    fn preroll_waits_for_exact_frame_before_opening_audio_gate()
    -> Result<(), Box<dyn std::error::Error>> {
        struct GatedBackend {
            complete: std::sync::atomic::AtomicBool,
            view_key: Mutex<Option<[u8; 32]>>,
            requests: Mutex<Vec<PreviewRequest>>,
        }
        impl PreviewBackend for GatedBackend {
            fn request(&self, request: PreviewRequest) {
                *self.view_key.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(request.view_key());
                self.requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request);
            }
            fn clear(&self) {}
            fn frame_for_current(
                &self,
                _playhead_us: TimeUs,
            ) -> Option<Arc<PreviewFrame<crate::GpuPreviewImage>>> {
                None
            }
            fn current_view_key(&self) -> Option<[u8; 32]> {
                *self.view_key.lock().unwrap_or_else(PoisonError::into_inner)
            }
            fn is_current_complete(&self) -> bool {
                self.complete.load(std::sync::atomic::Ordering::Acquire)
            }
            fn current_error(&self) -> Option<String> {
                None
            }
        }
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        transport.seek(400_000);
        let snapshot = snapshot();
        let controller =
            PreviewController::new(snapshot, PreviewScale::Full, Arc::clone(&transport));
        controller.set_preroll_timeout(Duration::from_secs(5));
        let backend = Arc::new(GatedBackend {
            complete: std::sync::atomic::AtomicBool::new(false),
            view_key: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
        });
        let backend_clone = Arc::clone(&backend);
        let backend_dyn: Arc<dyn PreviewBackend> = backend_clone;
        controller.set_backend(Some(backend_dyn));
        let _ = transport.take_test_command_log();
        controller.toggle_playback();
        assert!(transport.is_playing());
        assert!(controller.is_preroll_waiting());
        assert_eq!(transport.playhead_us(), 400_000);
        let commands = transport.take_test_command_log();
        assert!(matches!(
            commands.as_slice(),
            [kerframe_audio::PlaybackCommand::Arm {
                timeline_us: 400_000,
                ..
            }]
        ));
        let requests = backend
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].interactive_scrub);
        assert_eq!(requests[0].playhead_us, 400_000);
        drop(requests);
        crate::test_support::pause(Duration::from_millis(10));
        assert!(
            transport.take_test_command_log().is_empty(),
            "gate stays closed until the exact frame completes"
        );
        assert_eq!(transport.playhead_us(), 400_000);
        backend
            .complete
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(
            crate::test_support::wait_until(
                || !controller.is_preroll_waiting(),
                Duration::from_millis(500)
            ),
            "preroll gate must open after the exact frame completes"
        );
        let commands = transport.take_test_command_log();
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            commands[0],
            kerframe_audio::PlaybackCommand::StartArmed { .. }
        ));
        assert!(transport.is_playing());
        Ok(())
    }

    #[test]
    fn reverse_shuttle_at_zero_requests_and_arms_normalized_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        transport.seek(0);
        let snapshot = snapshot();
        let controller =
            PreviewController::new(snapshot, PreviewScale::Full, Arc::clone(&transport));
        let renders = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&renders);
        let renderer = Arc::new(
            PreviewRenderer::spawn(move |request: &PreviewRequest| {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.playhead_us);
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
        let _ = transport.take_test_command_log();
        controller.shuttle(ShuttleRate::new(-1, 1).unwrap_or(ShuttleRate::PAUSED));
        assert!(transport.is_playing());
        assert_eq!(transport.anchor_us(), 1_000_000);
        let commands = transport.take_test_command_log();
        assert!(
            matches!(
                commands.as_slice(),
                [kerframe_audio::PlaybackCommand::Arm {
                    timeline_us: 1_000_000,
                    ..
                }]
            ),
            "reverse preroll at zero must arm at the normalized end: {commands:?}"
        );
        assert!(
            crate::test_support::wait_until(
                || renders
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&1_000_000),
                Duration::from_secs(2)
            ),
            "preroll preview request must target the normalized end"
        );
        Ok(())
    }

    #[test]
    fn preroll_timeout_opens_gate_when_frame_never_completes()
    -> Result<(), Box<dyn std::error::Error>> {
        struct NeverBackend;
        impl PreviewBackend for NeverBackend {
            fn request(&self, _request: PreviewRequest) {}
            fn clear(&self) {}
            fn frame_for_current(
                &self,
                _playhead_us: TimeUs,
            ) -> Option<Arc<PreviewFrame<crate::GpuPreviewImage>>> {
                None
            }
            fn current_view_key(&self) -> Option<[u8; 32]> {
                Some([1; 32])
            }
            fn is_current_complete(&self) -> bool {
                false
            }
            fn current_error(&self) -> Option<String> {
                None
            }
        }
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        transport.seek(250_000);
        let snapshot = snapshot();
        let controller =
            PreviewController::new(snapshot, PreviewScale::Full, Arc::clone(&transport));
        controller.set_backend(Some(Arc::new(NeverBackend)));
        let _ = transport.take_test_command_log();
        controller.toggle_playback();
        assert!(controller.is_preroll_waiting());
        assert!(
            crate::test_support::wait_until(
                || !controller.is_preroll_waiting(),
                Duration::from_millis(500)
            ),
            "preroll timeout must open the audio gate"
        );
        let commands = transport.take_test_command_log();
        assert!(matches!(
            commands.as_slice(),
            [
                kerframe_audio::PlaybackCommand::Arm { token, .. },
                kerframe_audio::PlaybackCommand::StartArmed { token: opened }
            ] if token == opened
        ));
        Ok(())
    }
}
