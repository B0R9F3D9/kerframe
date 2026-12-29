//! Background autosave and crash-recovery service (`AutosaveHandle` non-blocking API).
//!
//! The dedicated `kerframe-autosave` thread owns all checkpoint, journal, metadata and rolling
//! autosave filesystem work. UI callers only clone `Arc<ProjectSnapshot>` and enqueue commands.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc as std_mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use kerframe_core::persistence::recovery::{
    ActiveRecoveryTarget, JournalFrame, JournalOp, RECOVERY_SCHEMA_VERSION, RecoveryMeta,
    SessionLock, SessionState, append_journal_entry, checkpoint_path, discard_session,
    file_fingerprint, journal_path, make_journal_frame, new_session_id, normalize_project_path,
    project_key_for_path, prune_rolling_autosaves, sync_journal, unix_now_s,
    write_rolling_autosave, write_session_meta, write_snapshot_checkpoint,
};
use kerframe_core::{ArcSwapOption, ProjectSnapshot};
use tokio::sync::Notify;

const COMMAND_CAPACITY: usize = 256;
const ERROR_THROTTLE: Duration = Duration::from_secs(5);

/// Lock-free global recovery target slot shared by CLI panic/device-loss handlers and the UI.
#[must_use]
pub fn active_recovery_target_slot() -> Arc<ArcSwapOption<ActiveRecoveryTarget>> {
    static SLOT: std::sync::OnceLock<Arc<ArcSwapOption<ActiveRecoveryTarget>>> =
        std::sync::OnceLock::new();
    Arc::clone(SLOT.get_or_init(|| Arc::new(ArcSwapOption::empty())))
}

/// Runtime configuration for [`AutosaveService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutosaveConfig {
    pub recovery_root: PathBuf,
    pub autosaves_root: PathBuf,
    pub interval_s: u32,
    pub depth: u32,
}

impl AutosaveConfig {
    #[must_use]
    pub fn new(
        recovery_root: PathBuf,
        autosaves_root: PathBuf,
        interval_s: u32,
        depth: u32,
    ) -> Self {
        Self {
            recovery_root,
            autosaves_root,
            interval_s: interval_s.clamp(1, 3600),
            depth: depth.clamp(1, 100),
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(u64::from(self.interval_s.max(1)))
    }
}

/// Non-blocking commands accepted by the background worker.
pub enum AutosaveCommand {
    /// Opened, created or recovered a project.
    AttachProject {
        snapshot: Arc<ProjectSnapshot>,
        original_path: Option<PathBuf>,
        revision: u64,
        mark_dirty: bool,
        /// Previous crashed session removed only after the new checkpoint is durable.
        replace_session: Option<PathBuf>,
    },
    /// One committed project-engine mutation.
    RecordChange {
        snapshot: Arc<ProjectSnapshot>,
        revision: u64,
        op: JournalOp,
    },
    /// Latest complete state of consecutive edits coalesced under backpressure.
    Checkpoint { snapshot: Arc<ProjectSnapshot> },
    /// User explicitly saved to `saved_path`.
    NotifySaved {
        snapshot: Arc<ProjectSnapshot>,
        saved_path: PathBuf,
        revision: u64,
    },
    /// Live update from `Settings -> General`.
    UpdateConfig { interval_s: u32, depth: u32 },
    /// Clean window/project close; removes the active session directory after acking.
    MarkCleanAndClose { ack: Option<std_mpsc::Sender<()>> },
}

/// Events pushed from the worker to the UI with throttling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutosaveEvent {
    Error(String),
}

struct EventSignal {
    queue: Mutex<VecDeque<AutosaveEvent>>,
    notify: Notify,
}

impl EventSignal {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
        }
    }

    fn push(&self, event: AutosaveEvent) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
        self.notify.notify_one();
    }

    fn pop(&self) -> Option<AutosaveEvent> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    async fn next(&self) -> AutosaveEvent {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(event) = self.pop() {
                return event;
            }
            notified.await;
        }
    }
}

/// Lightweight cloneable handle for UI and headless callers.
#[derive(Clone)]
pub struct AutosaveHandle {
    tx: Sender<()>,
    events: Arc<EventSignal>,
    queue: Arc<Mutex<VecDeque<AutosaveCommand>>>,
}

impl AutosaveHandle {
    /// Sends a command without blocking; returns false only when the worker is gone.
    pub fn send(&self, command: AutosaveCommand) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        // A collapsed run stays in FIFO order and never crosses a save or project switch.
        if queue.len() >= COMMAND_CAPACITY
            && let AutosaveCommand::RecordChange { snapshot, .. } = command
        {
            if matches!(
                queue.back(),
                Some(AutosaveCommand::RecordChange { .. } | AutosaveCommand::Checkpoint { .. })
            ) {
                queue.pop_back();
            }
            queue.push_back(AutosaveCommand::Checkpoint { snapshot });
        } else {
            queue.push_back(command);
        }
        drop(queue);
        !matches!(self.tx.try_send(()), Err(TrySendError::Disconnected(())))
    }

    /// Sends `AttachProject`, optionally replacing a crashed session after checkpoint success.
    pub fn attach_project(
        &self,
        snapshot: Arc<ProjectSnapshot>,
        original_path: Option<PathBuf>,
        revision: u64,
        mark_dirty: bool,
        replace_session: Option<PathBuf>,
    ) -> bool {
        self.send(AutosaveCommand::AttachProject {
            snapshot,
            original_path,
            revision,
            mark_dirty,
            replace_session,
        })
    }

    /// Records a committed transaction/undo/redo/history jump.
    pub fn record_change(&self, snapshot: Arc<ProjectSnapshot>, revision: u64, op: JournalOp) {
        let _ = self.send(AutosaveCommand::RecordChange {
            snapshot,
            revision,
            op,
        });
    }

    /// Notifies the worker about an explicit save.
    pub fn notify_saved(&self, snapshot: Arc<ProjectSnapshot>, saved_path: PathBuf, revision: u64) {
        let _ = self.send(AutosaveCommand::NotifySaved {
            snapshot,
            saved_path,
            revision,
        });
    }

    /// Applies changed `Settings -> General` values immediately.
    pub fn update_config(&self, interval_s: u32, depth: u32) {
        let _ = self.send(AutosaveCommand::UpdateConfig { interval_s, depth });
    }

    /// Requests clean removal and waits up to `wait` for the worker acknowledgement.
    pub fn mark_clean_and_close(&self, wait: Duration) -> bool {
        let (ack_tx, ack_rx) = std_mpsc::channel();
        let command = AutosaveCommand::MarkCleanAndClose { ack: Some(ack_tx) };
        self.send(command) && ack_rx.recv_timeout(wait).is_ok()
    }

    /// Waits for the next UI event (errors are already throttled by the worker).
    pub async fn next_event(&self) -> Option<AutosaveEvent> {
        Some(self.events.next().await)
    }

    /// Stable identity for iced subscription keys.
    #[must_use]
    pub fn identity(&self) -> usize {
        Arc::as_ptr(&self.events) as usize
    }

    /// Drains pending events without waiting (used by tests and non-subscription callers).
    pub fn drain_events(&self) -> Vec<AutosaveEvent> {
        let mut result = Vec::new();
        while let Some(event) = self.events.pop() {
            result.push(event);
        }
        result
    }
}

/// Owned background service; callers normally keep only [`AutosaveService::handle`].
pub struct AutosaveService {
    handle: AutosaveHandle,
    join: Option<JoinHandle<()>>,
}

impl AutosaveService {
    /// Spawns the dedicated `kerframe-autosave` thread.
    pub fn start(
        config: AutosaveConfig,
        target_slot: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
    ) -> Result<Self, kerframe_core::CoreError> {
        let (tx, rx) = bounded(1);
        let events = Arc::new(EventSignal::new());
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let handle = AutosaveHandle {
            tx,
            events: Arc::clone(&events),
            queue: Arc::clone(&queue),
        };
        let worker_events = Arc::clone(&events);
        let join = std::thread::Builder::new()
            .name("kerframe-autosave".to_owned())
            .spawn(move || {
                run_worker(&rx, &worker_events, &queue, config, target_slot);
            })
            .map_err(|error| {
                kerframe_core::CoreError::Recovery(format!(
                    "failed to spawn kerframe-autosave thread: {error}"
                ))
            })?;
        Ok(Self {
            handle,
            join: Some(join),
        })
    }

    /// Returns a non-blocking handle for UI/engine callers.
    #[must_use]
    pub fn handle(&self) -> AutosaveHandle {
        self.handle.clone()
    }

    /// Joins the worker thread after dropping its handle; intended for deterministic tests.
    pub fn shutdown_thread(mut self) {
        self.handle
            .send(AutosaveCommand::MarkCleanAndClose { ack: None });
        // Drop our own sender clones so a worker waiting on `recv` can observe disconnect.
        let join = self.join.take();
        drop(self.handle);
        if let Some(join) = join {
            let _ = join.join();
        }
    }
}

struct SessionRuntime {
    _lock: SessionLock,
    dir: PathBuf,
    meta: RecoveryMeta,
    journal: File,
    seq: u64,
    last_rolling_at: Duration,
    rolling_pending: bool,
    latest_snapshot: Arc<ProjectSnapshot>,
    latest_revision: u64,
}

impl SessionRuntime {
    fn checkpoint(&mut self) -> Result<(), kerframe_core::CoreError> {
        write_snapshot_checkpoint(&self.dir, &self.latest_snapshot)?;
        self.journal.set_len(0)?;
        self.journal.flush()?;
        self.journal.sync_data()?;
        self.seq = 0;
        self.meta.checkpoint_revision = self.latest_revision;
        Ok(())
    }

    fn open_journal(dir: &Path) -> Result<File, kerframe_core::CoreError> {
        Ok(OpenOptions::new()
            .create(true)
            .append(true)
            .open(journal_path(dir))?)
    }
}

struct AutosaveCore {
    config: AutosaveConfig,
    target_slot: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
    session: Option<SessionRuntime>,
}

impl AutosaveCore {
    fn new(config: AutosaveConfig, target_slot: Arc<ArcSwapOption<ActiveRecoveryTarget>>) -> Self {
        Self {
            config,
            target_slot,
            session: None,
        }
    }

    fn publish_target(&self, meta: &RecoveryMeta) {
        if let Some(session) = &self.session {
            self.target_slot.store(Some(Arc::new(ActiveRecoveryTarget {
                session_dir: session.dir.clone(),
                meta_template: meta.clone(),
            })));
        }
    }

    fn attach_project(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        original_path: Option<&Path>,
        revision: u64,
        mark_dirty: bool,
        replace_session: Option<PathBuf>,
        now: Duration,
    ) -> Result<(), kerframe_core::CoreError> {
        if let Err(error) = self.close_clean_session() {
            tracing::warn!(%error, "failed to close previous autosave session cleanly");
        }
        let session_id = new_session_id();
        let session_dir = self.config.recovery_root.join(&session_id);
        let Some(lock) = SessionLock::try_acquire(&session_dir)? else {
            return Err(kerframe_core::CoreError::Recovery(
                "new recovery session directory is unexpectedly locked".to_owned(),
            ));
        };
        let normalized_path = original_path.map(normalize_project_path);
        let project_key = project_key_for_path(normalized_path.as_deref());
        let base_fingerprint = normalized_path.as_deref().and_then(file_fingerprint);
        let now_s = unix_now_s();
        let meta = RecoveryMeta {
            schema_version: RECOVERY_SCHEMA_VERSION,
            session_id,
            project_key,
            original_project_path: normalized_path,
            project_name: snapshot.project().metadata.name.clone(),
            base_file_fingerprint: base_fingerprint,
            checkpoint_revision: revision,
            latest_revision: revision,
            has_unsaved_changes: mark_dirty,
            created_at_unix_s: now_s,
            updated_at_unix_s: now_s,
            state: SessionState::Active,
        };
        let setup = (|| -> Result<(File, RecoveryMeta), kerframe_core::CoreError> {
            write_snapshot_checkpoint(&session_dir, &snapshot)?;
            write_session_meta(&session_dir, &meta)?;
            let journal = SessionRuntime::open_journal(&session_dir)?;
            Ok((journal, meta))
        })();
        let (journal, meta) = match setup {
            Ok(value) => value,
            Err(error) => {
                drop(lock);
                let _ = discard_session(&session_dir);
                return Err(error);
            }
        };
        self.session = Some(SessionRuntime {
            _lock: lock,
            dir: session_dir.clone(),
            meta: meta.clone(),
            journal,
            seq: 0,
            last_rolling_at: now,
            rolling_pending: false,
            latest_snapshot: snapshot,
            latest_revision: revision,
        });
        self.publish_target(&meta);
        if let Some(old) = replace_session
            && old != session_dir
            && let Err(error) = discard_session(&old)
        {
            tracing::warn!(session = %old.display(), %error, "failed to remove superseded recovery session");
        }
        Ok(())
    }

    fn record_change(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        revision: u64,
        op: JournalOp,
        now: Duration,
    ) -> Result<(), kerframe_core::CoreError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        if revision <= session.latest_revision {
            return Ok(());
        }
        session.latest_snapshot = snapshot;
        session.latest_revision = revision;
        session.meta.latest_revision = revision;
        session.meta.has_unsaved_changes = true;
        session.meta.updated_at_unix_s = unix_now_s();
        session.rolling_pending = true;
        // A checkpoint omits the undo stack and gesture boundaries. History navigation
        // therefore needs the resulting state, even when it follows an explicit save.
        if matches!(op, JournalOp::Apply { .. }) {
            let seq = session.seq.saturating_add(1);
            let frame = make_journal_frame(seq, revision, session.meta.updated_at_unix_s, op)?;
            append_journal_entry(&mut session.journal, &frame)?;
            session.seq = seq;
        } else {
            session.checkpoint()?;
        }
        write_session_meta(&session.dir, &session.meta)?;
        self.tick(now)
    }

    fn compact_session(&mut self, now: Duration) -> Result<(), kerframe_core::CoreError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        // A failed disk write must leave a future deadline, avoiding an idle retry loop.
        session.last_rolling_at = now;
        session.checkpoint()?;
        session.meta.updated_at_unix_s = unix_now_s();
        write_session_meta(&session.dir, &session.meta)?;
        let meta = session.meta.clone();
        let result = write_rolling_autosave(
            &self.config.autosaves_root,
            &session.meta.project_key,
            session.latest_snapshot.project(),
            session.latest_revision,
            self.config.depth,
        );
        session.rolling_pending = result.is_err();
        self.publish_target(&meta);
        result
    }

    fn tick(&mut self, now: Duration) -> Result<(), kerframe_core::CoreError> {
        let should_compact = self.session.as_ref().is_some_and(|session| {
            session.rolling_pending
                && now.saturating_sub(session.last_rolling_at) >= self.config.interval()
        });
        if should_compact {
            self.compact_session(now)?;
        }
        Ok(())
    }

    fn notify_saved(
        &mut self,
        snapshot: &Arc<ProjectSnapshot>,
        saved_path: &Path,
        revision: u64,
        now: Duration,
    ) -> Result<(), kerframe_core::CoreError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let normalized_path = normalize_project_path(saved_path);
        let project_key = project_key_for_path(Some(&normalized_path));
        let fingerprint = file_fingerprint(&normalized_path);
        let now_s = unix_now_s();
        let stale = revision < session.latest_revision;
        if !stale {
            session.latest_snapshot = Arc::clone(snapshot);
            session.latest_revision = revision;
            session.checkpoint()?;
            session.last_rolling_at = now;
            session.rolling_pending = false;
            session.meta.latest_revision = revision;
            session.meta.has_unsaved_changes = false;
        }
        session.meta.original_project_path = Some(normalized_path);
        session.meta.project_key = project_key;
        session.meta.base_file_fingerprint = fingerprint;
        session.meta.project_name = snapshot.project().metadata.name.clone();
        session.meta.updated_at_unix_s = now_s;
        write_session_meta(&session.dir, &session.meta)?;
        let meta = session.meta.clone();
        self.publish_target(&meta);
        Ok(())
    }

    fn update_config(
        &mut self,
        interval_s: u32,
        depth: u32,
        now: Duration,
    ) -> Result<(), kerframe_core::CoreError> {
        self.config.interval_s = interval_s.clamp(1, 3600);
        self.config.depth = depth.clamp(1, 100);
        if let Some(session) = &self.session {
            prune_rolling_autosaves(
                &self.config.autosaves_root,
                &session.meta.project_key,
                self.config.depth,
            )?;
        }
        self.tick(now)
    }

    fn overflow_checkpoint(
        &mut self,
        snapshot: Arc<ProjectSnapshot>,
        now: Duration,
    ) -> Result<(), kerframe_core::CoreError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        session.latest_revision = snapshot.revision();
        session.meta.latest_revision = snapshot.revision();
        session.latest_snapshot = snapshot;
        session.meta.has_unsaved_changes = true;
        session.rolling_pending = true;
        self.compact_session(now)
    }

    fn close_clean_session(&mut self) -> Result<(), kerframe_core::CoreError> {
        let Some(mut session) = self.session.take() else {
            return Ok(());
        };
        session.meta.state = SessionState::CleanExit;
        session.meta.updated_at_unix_s = unix_now_s();
        let _ = write_session_meta(&session.dir, &session.meta);
        let _ = sync_journal(&mut session.journal);
        let dir = session.dir.clone();
        drop(session.journal);
        drop(session._lock);
        self.target_slot.store(None);
        discard_session(&dir)
    }

    fn dirty_timeout(&self, now: Duration) -> Option<Duration> {
        let session = self.session.as_ref()?;
        if !session.rolling_pending {
            return None;
        }
        Some(
            self.config
                .interval()
                .saturating_sub(now.saturating_sub(session.last_rolling_at)),
        )
    }
}

fn run_worker(
    rx: &Receiver<()>,
    events: &Arc<EventSignal>,
    queue: &Mutex<VecDeque<AutosaveCommand>>,
    config: AutosaveConfig,
    target_slot: Arc<ArcSwapOption<ActiveRecoveryTarget>>,
) {
    let started = std::time::Instant::now();
    let mut core = AutosaveCore::new(config, target_slot);
    let mut last_error: Option<Duration> = None;
    let mut publish_error = |error: kerframe_core::CoreError| {
        let now = started.elapsed();
        tracing::error!(%error, "autosave I/O failed");
        if last_error.is_none_or(|last| now.saturating_sub(last) >= ERROR_THROTTLE) {
            last_error = Some(now);
            events.push(AutosaveEvent::Error(error.to_string()));
        }
    };
    loop {
        let next = queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let Some(command) = next else {
            if let Some(remaining) = core.dirty_timeout(started.elapsed()) {
                match rx.recv_timeout(remaining) {
                    Ok(()) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                        if let Err(error) = core.tick(started.elapsed()) {
                            publish_error(error);
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            } else if rx.recv().is_err() {
                break;
            }
            continue;
        };
        let now = started.elapsed();
        match command {
            AutosaveCommand::AttachProject {
                snapshot,
                original_path,
                revision,
                mark_dirty,
                replace_session,
            } => {
                if let Err(error) = core.attach_project(
                    snapshot,
                    original_path.as_deref(),
                    revision,
                    mark_dirty,
                    replace_session,
                    now,
                ) {
                    publish_error(error);
                }
            }
            AutosaveCommand::RecordChange {
                snapshot,
                revision,
                op,
            } => {
                if let Err(error) = core.record_change(snapshot, revision, op, now) {
                    publish_error(error);
                }
            }
            AutosaveCommand::Checkpoint { snapshot } => {
                if let Err(error) = core.overflow_checkpoint(snapshot, now) {
                    publish_error(error);
                }
            }
            AutosaveCommand::NotifySaved {
                snapshot,
                saved_path,
                revision,
            } => {
                if let Err(error) = core.notify_saved(&snapshot, &saved_path, revision, now) {
                    publish_error(error);
                }
            }
            AutosaveCommand::UpdateConfig { interval_s, depth } => {
                if let Err(error) = core.update_config(interval_s, depth, now) {
                    publish_error(error);
                }
            }
            AutosaveCommand::MarkCleanAndClose { ack } => {
                if let Err(error) = core.close_clean_session() {
                    publish_error(error);
                }
                if let Some(ack) = ack {
                    let _ = ack.send(());
                }
            }
        }
    }
    // Channel disconnect simulates an abrupt process loss: keep the session directory and let
    // the OS release the advisory lock when the runtime objects drop.
}

/// Builds a `JournalFrame` for a committed operation.
pub fn journal_frame_for_op(
    seq: u64,
    revision: u64,
    op: JournalOp,
) -> Result<JournalFrame, kerframe_core::CoreError> {
    make_journal_frame(seq, revision, unix_now_s(), op)
}

/// Removes a crashed session directory after a successful save/handoff.
pub fn discard_recovery_session(session_dir: &Path) -> bool {
    match discard_session(session_dir) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(dir = %session_dir.display(), %error, "failed to discard recovery session");
            false
        }
    }
}

/// Returns whether a checkpoint exists (small helper for tests and diagnostics).
#[must_use]
pub fn session_has_checkpoint(session_dir: &Path) -> bool {
    checkpoint_path(session_dir).is_file()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use kerframe_core::{CanvasSettings, Project, scan_recovery_candidates};

    fn edit() -> JournalOp {
        JournalOp::Apply {
            transaction: kerframe_core::Transaction::new(
                "Add track",
                kerframe_core::EditSource::Human,
                vec![kerframe_core::EditCommand::AddTrack {
                    track: kerframe_core::Track::new(
                        kerframe_core::TrackId::from("v1"),
                        kerframe_core::TrackKind::Video,
                        "V1",
                    ),
                }],
            ),
        }
    }

    fn rolling_count(root: &Path) -> usize {
        let autosaves = root.join("autosaves");
        fn walk(dir: &Path) -> usize {
            let Ok(entries) = fs::read_dir(dir) else {
                return 0;
            };
            entries
                .filter_map(Result::ok)
                .map(|entry| {
                    let path = entry.path();
                    if path.is_dir() { walk(&path) } else { 1 }
                })
                .sum()
        }
        walk(&autosaves)
    }

    fn snapshot(revision: u64, name: &str) -> Arc<ProjectSnapshot> {
        let mut project = Project::new(CanvasSettings::default());
        project.metadata.name = name.to_owned();
        Arc::new(ProjectSnapshot::new(revision, project))
    }

    #[test]
    fn history_after_save_survives_crash_and_stale_journal()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("recovery");
        let mut core = AutosaveCore::new(
            AutosaveConfig::new(root.clone(), dir.path().join("autosaves"), 5, 5),
            Arc::new(ArcSwapOption::empty()),
        );
        let now = Duration::ZERO;
        let mut engine =
            kerframe_core::ProjectEngine::new(Project::new(CanvasSettings::default()))?;
        core.attach_project(engine.snapshot(), None, 0, false, None, now)?;
        let op = edit();
        let JournalOp::Apply { transaction } = op.clone() else {
            return Err("expected transaction".into());
        };
        let saved = engine.apply(transaction)?.snapshot;
        core.record_change(Arc::clone(&saved), 1, op, now)?;
        let path = journal_path(&core.session.as_ref().ok_or("missing session")?.dir);
        let old_journal = fs::read(&path)?;
        core.notify_saved(&saved, &dir.path().join("project.kerframe.json"), 1, now)?;
        let undone = engine.undo()?.snapshot;
        core.record_change(Arc::clone(&undone), 2, JournalOp::Undo, now)?;
        assert_eq!(core.dirty_timeout(now), Some(Duration::from_secs(5)));
        drop(core);
        let recover = || -> Result<Project, Box<dyn std::error::Error>> {
            let candidates = scan_recovery_candidates(&root, None);
            let candidate = candidates.first().ok_or("missing candidate")?;
            Ok(kerframe_core::load_recovered_project(candidate)?.project)
        };
        assert_eq!(&recover()?, undone.project());
        // Simulate process death between checkpoint rename and journal truncation.
        fs::write(path, old_journal)?;
        assert_eq!(&recover()?, undone.project());
        Ok(())
    }

    #[test]
    fn full_queue_keeps_save_and_project_switch_in_order() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("recovery");
        let (tx, rx) = bounded(1);
        let events = Arc::new(EventSignal::new());
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let handle = AutosaveHandle {
            tx,
            events: Arc::clone(&events),
            queue: Arc::clone(&queue),
        };
        for _ in 0..COMMAND_CAPACITY {
            handle.update_config(60, 5);
        }
        assert!(handle.attach_project(snapshot(0, "first"), None, 0, false, None));
        handle.record_change(snapshot(1, "old edit"), 1, edit());
        assert!(handle.attach_project(snapshot(2, "second"), None, 2, false, None));
        let path = dir.path().join("second.kerframe.json");
        handle.notify_saved(snapshot(2, "second"), path.clone(), 2);
        for revision in 3..=500 {
            handle.record_change(
                snapshot(revision, &format!("edit {revision}")),
                revision,
                edit(),
            );
        }
        assert_eq!(
            queue.lock().map_err(|_| "poisoned queue")?.len(),
            COMMAND_CAPACITY + 5
        );
        drop(handle);
        run_worker(
            &rx,
            &events,
            &queue,
            AutosaveConfig::new(root.clone(), dir.path().join("autosaves"), 5, 5),
            Arc::new(ArcSwapOption::empty()),
        );
        assert!(events.pop().is_none());
        let candidates = scan_recovery_candidates(&root, None);
        assert_eq!(candidates.len(), 1);
        let recovered = kerframe_core::load_recovered_project(&candidates[0])?;
        assert_eq!(
            recovered.original_project_path,
            Some(normalize_project_path(&path))
        );
        assert_eq!(recovered.project.metadata.name, "edit 500");
        Ok(())
    }

    #[test]
    fn threshold_dirty_gate_and_update_config_apply_without_sleeping()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("root");
        let recovery_root = root.join("recovery");
        let autosaves_root = root.join("autosaves");
        let target = Arc::new(ArcSwapOption::empty());
        let config = AutosaveConfig::new(recovery_root, autosaves_root, 5, 5);
        let mut core = AutosaveCore::new(config, Arc::clone(&target));
        let base = Duration::ZERO;
        core.attach_project(snapshot(0, "initial"), None, 0, false, None, base)?;

        // Clean project: deadline ticks produce zero files.
        core.tick(base + Duration::from_secs(30))?;
        assert_eq!(rolling_count(&root), 0);
        assert!(
            core.session
                .as_ref()
                .is_some_and(|session| session.seq == 0),
            "clean ticks must not touch the journal"
        );

        // One committed change writes the journal immediately but waits for the threshold.
        core.record_change(
            snapshot(1, "edited"),
            1,
            edit(),
            base + Duration::from_secs(1),
        )?;
        let session_dir = core
            .session
            .as_ref()
            .map(|session| session.dir.clone())
            .ok_or("active session")?;
        assert!(fs::metadata(journal_path(&session_dir))?.len() > 0);
        core.tick(base + Duration::from_secs(4))?;
        assert_eq!(rolling_count(&root), 0);
        core.tick(base + Duration::from_secs(5))?;
        assert_eq!(rolling_count(&root), 1);
        assert_eq!(fs::metadata(journal_path(&session_dir))?.len(), 0);
        // Subsequent idle deadline ticks do nothing.
        core.tick(base + Duration::from_secs(60))?;
        assert_eq!(rolling_count(&root), 1);
        core.close_clean_session()?;

        // UpdateConfig with a lower interval compacts immediately for already-dirty edits.
        let root_b = dir.path().join("root-b");
        let target_b = Arc::new(ArcSwapOption::empty());
        let mut core_b = AutosaveCore::new(
            AutosaveConfig::new(root_b.join("recovery"), root_b.join("autosaves"), 60, 5),
            target_b,
        );
        core_b.attach_project(snapshot(0, "initial"), None, 0, false, None, base)?;
        core_b.record_change(snapshot(1, "edited"), 1, edit(), base)?;
        core_b.tick(base + Duration::from_secs(30))?;
        assert_eq!(rolling_count(&root_b), 0);
        core_b.update_config(5, 5, base + Duration::from_secs(31))?;
        assert_eq!(rolling_count(&root_b), 1);
        core_b.close_clean_session()?;
        Ok(())
    }

    #[test]
    fn clean_exit_removes_session_but_keeps_rolling_autosaves()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("root");
        let recovery_root = root.join("recovery");
        let autosaves_root = root.join("autosaves");
        let target = Arc::new(ArcSwapOption::empty());
        let mut core = AutosaveCore::new(
            AutosaveConfig::new(recovery_root.clone(), autosaves_root, 5, 5),
            Arc::clone(&target),
        );
        let base = Duration::ZERO;
        core.attach_project(snapshot(0, "initial"), None, 0, true, None, base)?;
        let session_dir = core
            .session
            .as_ref()
            .map(|session| session.dir.clone())
            .ok_or("active session")?;
        core.record_change(snapshot(1, "edited"), 1, edit(), base)?;
        core.tick(base + Duration::from_secs(6))?;
        assert_eq!(rolling_count(&root), 1);
        core.close_clean_session()?;
        assert!(!session_dir.exists());
        assert_eq!(
            rolling_count(&root),
            1,
            "rolling backups survive clean exit"
        );
        assert!(target.load_full().is_none());
        assert!(scan_recovery_candidates(&recovery_root, None).is_empty());
        Ok(())
    }

    #[test]
    fn service_thread_acknowledges_clean_close() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let recovery_root = dir.path().join("recovery");
        let autosaves_root = dir.path().join("autosaves");
        let target = Arc::new(ArcSwapOption::empty());
        let service = AutosaveService::start(
            AutosaveConfig::new(recovery_root.clone(), autosaves_root, 5, 5),
            Arc::clone(&target),
        )?;
        let handle = service.handle();
        assert!(handle.attach_project(snapshot(0, "threaded"), None, 0, true, None));
        assert!(handle.mark_clean_and_close(Duration::from_secs(2)));
        assert!(scan_recovery_candidates(&recovery_root, None).is_empty());
        assert!(target.load_full().is_none());
        drop(handle);
        service.shutdown_thread();
        Ok(())
    }
}
