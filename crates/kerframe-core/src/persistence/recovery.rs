//! Crash-recovery sessions and rolling autosave vault (`CORE_SCHEMA.md` §5).
//!
//! A recovery session is a directory under `<data_local_dir>/recovery/<session_id>` holding an
//! OS-lock, atomically published metadata, an atomic project checkpoint, an append-only NDJSON
//! journal and an optional emergency dump. A live session holds the OS file lock for the lifetime
//! of its process; the kernel releases it on crash or `SIGKILL`, which is what makes orphaned
//! sessions discoverable without PID checks.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use super::{from_json_str, refresh_asset_statuses, to_json_string, write_atomic};
use crate::command::Transaction;
use crate::engine::{ProjectEngine, ProjectSnapshot};
use crate::error::CoreError;
use crate::model::Project;

/// Schema version of recovery metadata and journal frames.
pub const RECOVERY_SCHEMA_VERSION: u32 = 1;
/// File name of the exclusive session lock inside a recovery session directory.
pub const SESSION_LOCK_FILE: &str = "session.lock";
/// File name of the atomically updated recovery metadata.
pub const SESSION_META_FILE: &str = "session.meta.json";
/// File name of the atomic project checkpoint.
pub const CHECKPOINT_FILE: &str = "checkpoint.kerframe.json";
/// File name of the append-only NDJSON journal.
pub const JOURNAL_FILE: &str = "journal.ndjson";
/// File name of the panic/device-loss emergency dump.
pub const EMERGENCY_FILE: &str = "emergency.kerframe.json";

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the OS data directory shared by recovery sessions and rolling autosaves.
#[must_use]
pub fn recovery_data_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("KERFRAME_DIAGNOSTICS_DIR")
        && !custom.is_empty()
    {
        return PathBuf::from(custom);
    }
    ProjectDirs::from(
        crate::APP_QUALIFIER,
        crate::APP_ORGANIZATION,
        crate::APP_APPLICATION,
    )
    .map(|dirs| dirs.data_local_dir().to_path_buf())
    .unwrap_or_else(|| std::env::temp_dir().join("kerframe"))
}

/// Default recovery-session root (`<data_dir>/recovery`).
#[must_use]
pub fn default_recovery_root() -> PathBuf {
    recovery_data_root().join("recovery")
}

/// Default rolling autosave vault (`<data_dir>/autosaves`).
#[must_use]
pub fn default_autosaves_root() -> PathBuf {
    recovery_data_root().join("autosaves")
}

/// Sibling rolling autosave root for a recovery root.
#[must_use]
pub fn autosaves_root_for_recovery(recovery_root: &Path) -> PathBuf {
    if recovery_root.file_name().and_then(|name| name.to_str()) == Some("recovery")
        && let Some(parent) = recovery_root.parent()
    {
        return parent.join("autosaves");
    }
    recovery_root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(
            || recovery_root.join("autosaves"),
            |parent| parent.join("autosaves"),
        )
}

/// Normalizes a project path for stable keying and comparisons.
#[must_use]
pub fn normalize_project_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut lexical = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !lexical.pop() {
                    lexical.push(component.as_os_str());
                }
            }
            other => lexical.push(other.as_os_str()),
        }
    }
    fs::canonicalize(&lexical).unwrap_or(lexical)
}

/// Stable BLAKE3 project key for rolling autosaves (`untitled` for unsaved projects).
#[must_use]
pub fn project_key_for_path(path: Option<&Path>) -> String {
    let Some(path) = path else {
        return "untitled".to_owned();
    };
    let normalized = normalize_project_path(path);
    let bytes = normalized.to_string_lossy();
    blake3::hash(bytes.as_bytes()).to_hex().to_string()
}

/// Snapshot of an on-disk project file used to detect external edits during recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub size_bytes: u64,
    pub mtime_ns: u64,
}

/// Current fingerprint of a regular file, or `None` when it does not exist.
#[must_use]
pub fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| {
            u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
        });
    Some(FileFingerprint {
        size_bytes: metadata.len(),
        mtime_ns,
    })
}

/// Lifecycle state recorded in `session.meta.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Active,
    Panic,
    DeviceLost,
    CleanExit,
}

/// Metadata of one recovery session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryMeta {
    pub schema_version: u32,
    pub session_id: String,
    pub project_key: String,
    pub original_project_path: Option<PathBuf>,
    pub project_name: String,
    pub base_file_fingerprint: Option<FileFingerprint>,
    pub checkpoint_revision: u64,
    pub latest_revision: u64,
    pub has_unsaved_changes: bool,
    pub created_at_unix_s: u64,
    pub updated_at_unix_s: u64,
    pub state: SessionState,
}

/// Lock-free panic/device-loss target published by the active autosave worker.
#[derive(Debug, Clone)]
pub struct ActiveRecoveryTarget {
    pub session_dir: PathBuf,
    pub meta_template: RecoveryMeta,
}

/// One journaled project-engine operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum JournalOp {
    Apply { transaction: Transaction },
    Undo,
    Redo,
    JumpToHistory { index: usize },
}

/// One line of `journal.ndjson`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalFrame {
    pub seq: u64,
    pub revision: u64,
    pub ts: u64,
    pub crc32: u32,
    pub payload: JournalOp,
}

/// Origin of a recovered project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecoverySource {
    CheckpointWithJournal {
        replayed_ops: usize,
        truncated_tail: bool,
    },
    CheckpointOnly,
    EmergencyDump,
    RollingAutosave,
}

/// Discovered orphaned recovery session with resolved freshness metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCandidate {
    pub session_dir: PathBuf,
    pub meta: RecoveryMeta,
    pub original_modified_externally: bool,
    pub source: RecoverySource,
    pub effective_revision: u64,
    pub updated_at_unix_s: u64,
}

/// Result of restoring a candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveredProject {
    pub project: Project,
    pub original_project_path: Option<PathBuf>,
    pub source: RecoverySource,
    pub warnings: Vec<String>,
}

/// Path to a session's metadata file.
#[must_use]
pub fn session_meta_path(session_dir: &Path) -> PathBuf {
    session_dir.join(SESSION_META_FILE)
}

/// Path to a session's checkpoint file.
#[must_use]
pub fn checkpoint_path(session_dir: &Path) -> PathBuf {
    session_dir.join(CHECKPOINT_FILE)
}

/// Path to a session's NDJSON journal.
#[must_use]
pub fn journal_path(session_dir: &Path) -> PathBuf {
    session_dir.join(JOURNAL_FILE)
}

/// Path to a session's emergency dump.
#[must_use]
pub fn emergency_path(session_dir: &Path) -> PathBuf {
    session_dir.join(EMERGENCY_FILE)
}

/// Generates a unique timestamp-pid-counter session identifier.
#[must_use]
pub fn new_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:020x}-{}-{counter:x}", std::process::id())
}

/// Exclusive OS advisory lock on `session.lock`, released automatically on drop/process death.
#[derive(Debug)]
pub struct SessionLock {
    file: File,
    dir: PathBuf,
}

impl SessionLock {
    /// Tries to acquire the session lock without blocking.
    ///
    /// Returns `Ok(None)` when another live process owns the lock.
    pub fn try_acquire(dir: &Path) -> Result<Option<Self>, CoreError> {
        fs::create_dir_all(dir)?;
        let path = dir.join(SESSION_LOCK_FILE);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                file,
                dir: dir.to_path_buf(),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(CoreError::Io(error)),
        }
    }

    /// Directory protected by this lock.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Explicitly releases the OS lock before dropping the handle.
    pub fn release(self) {
        drop(self.file);
    }
}

/// Atomically writes `session.meta.json`.
pub fn write_session_meta(session_dir: &Path, meta: &RecoveryMeta) -> Result<(), CoreError> {
    if meta.schema_version != RECOVERY_SCHEMA_VERSION {
        return Err(CoreError::Recovery(format!(
            "unsupported recovery metadata schema_version {}",
            meta.schema_version
        )));
    }
    let bytes = serde_json::to_vec_pretty(meta)?;
    write_atomic(&session_meta_path(session_dir), &bytes)
}

/// Reads and validates `session.meta.json`.
pub fn read_session_meta(session_dir: &Path) -> Result<RecoveryMeta, CoreError> {
    let text = fs::read_to_string(session_meta_path(session_dir))?;
    let meta: RecoveryMeta = serde_json::from_str(&text)?;
    if meta.schema_version != RECOVERY_SCHEMA_VERSION {
        return Err(CoreError::Recovery(format!(
            "unsupported recovery metadata schema_version {}",
            meta.schema_version
        )));
    }
    Ok(meta)
}

/// Atomically writes a deterministic checkpoint of `project`.
pub fn write_checkpoint(session_dir: &Path, project: &Project) -> Result<(), CoreError> {
    let json = to_json_string(project)?;
    write_atomic(&checkpoint_path(session_dir), json.as_bytes())
}

/// Publish the replay boundary atomically with the project. A crash may leave the
/// previous journal in place until the worker has truncated it.
pub fn write_snapshot_checkpoint(
    session_dir: &Path,
    snapshot: &ProjectSnapshot,
) -> Result<(), CoreError> {
    #[derive(Serialize)]
    struct Checkpoint<'a> {
        checkpoint_revision: u64,
        #[serde(flatten)]
        project: &'a Project,
    }
    snapshot.project().validate()?;
    let bytes = serde_json::to_vec_pretty(&Checkpoint {
        checkpoint_revision: snapshot.revision(),
        project: snapshot.project(),
    })?;
    write_atomic(&checkpoint_path(session_dir), &bytes)
}

/// Atomically writes an emergency dump into the active session directory.
pub fn write_emergency_dump(session_dir: &Path, project: &Project) -> Result<PathBuf, CoreError> {
    let json = to_json_string(project)?;
    let path = emergency_path(session_dir);
    write_atomic(&path, json.as_bytes())?;
    Ok(path)
}

/// Lock-free emergency dump path for panic hook / `DeviceLost` handlers.
pub fn write_active_emergency_dump(
    target: &ActiveRecoveryTarget,
    snapshot: &ProjectSnapshot,
    state: SessionState,
    now_unix_s: u64,
) -> Result<PathBuf, CoreError> {
    let path = write_emergency_dump(&target.session_dir, snapshot.project())?;
    let mut meta = target.meta_template.clone();
    meta.schema_version = RECOVERY_SCHEMA_VERSION;
    meta.latest_revision = meta.latest_revision.max(snapshot.revision());
    meta.has_unsaved_changes = true;
    meta.updated_at_unix_s = now_unix_s.max(meta.updated_at_unix_s);
    meta.state = state;
    write_session_meta(&target.session_dir, &meta)?;
    Ok(path)
}

fn journal_crc32(seq: u64, revision: u64, payload_json: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(payload_json);
    hasher.update(&seq.to_be_bytes());
    hasher.update(&revision.to_be_bytes());
    hasher.finalize()
}

/// Builds a journal frame with a canonical CRC32 over payload JSON, sequence and revision.
pub fn make_journal_frame(
    seq: u64,
    revision: u64,
    ts: u64,
    payload: JournalOp,
) -> Result<JournalFrame, CoreError> {
    let payload_json = serde_json::to_vec(&payload)?;
    let crc32 = journal_crc32(seq, revision, &payload_json);
    Ok(JournalFrame {
        seq,
        revision,
        ts,
        crc32,
        payload,
    })
}

fn verify_journal_frame(frame: &JournalFrame) -> Result<bool, CoreError> {
    let payload_json = serde_json::to_vec(&frame.payload)?;
    Ok(journal_crc32(frame.seq, frame.revision, &payload_json) == frame.crc32)
}

/// Appends exactly one NDJSON line, flushes it, and periodically syncs data to disk.
pub fn append_journal_entry(file: &mut File, frame: &JournalFrame) -> Result<(), CoreError> {
    let line = serde_json::to_vec(frame)?;
    file.write_all(&line)?;
    file.write_all(b"\n")?;
    file.flush()?;
    if frame.seq.is_multiple_of(8) {
        file.sync_data()?;
    }
    Ok(())
}

/// Flushes and fsyncs the journal file.
pub fn sync_journal(file: &mut File) -> Result<(), CoreError> {
    file.flush()?;
    file.sync_data()?;
    Ok(())
}

/// Truncates a session journal to zero bytes.
pub fn truncate_journal(session_dir: &Path) -> Result<(), CoreError> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(journal_path(session_dir))?;
    file.sync_all()?;
    Ok(())
}

/// Current wall-clock seconds since the Unix epoch.
#[must_use]
pub fn unix_now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Atomically writes a rolling autosave and enforces `depth`-based rotation.
pub fn write_rolling_autosave(
    autosaves_root: &Path,
    project_key: &str,
    project: &Project,
    revision: u64,
    depth: u32,
) -> Result<(), CoreError> {
    let key = if project_key.trim().is_empty() {
        "untitled"
    } else {
        project_key
    };
    let dir = autosaves_root.join(key);
    let now = unix_now_s();
    let path = dir.join(format!("{now}-rev{revision}.kerframe.json"));
    let json = to_json_string(project)?;
    write_atomic(&path, json.as_bytes())?;
    prune_rolling_autosaves(autosaves_root, project_key, depth)?;
    Ok(())
}

/// Deletes autosave snapshots beyond the `depth` newest files.
pub fn prune_rolling_autosaves(
    autosaves_root: &Path,
    project_key: &str,
    depth: u32,
) -> Result<(), CoreError> {
    let key = if project_key.trim().is_empty() {
        "untitled"
    } else {
        project_key
    };
    let dir = autosaves_root.join(key);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(CoreError::Io(error)),
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(".kerframe.json") {
            continue;
        }
        files.push((autosave_sort_key(name), path));
    }
    files.sort_by(|left, right| right.0.cmp(&left.0));
    let keep = depth.clamp(1, 100) as usize;
    for (_, path) in files.into_iter().skip(keep) {
        if let Err(error) = fs::remove_file(&path) {
            tracing::warn!(path = %path.display(), %error, "failed to remove old rolling autosave");
        }
    }
    Ok(())
}

fn autosave_sort_key(name: &str) -> (u64, u64, String) {
    let stem = name.strip_suffix(".kerframe.json").unwrap_or(name);
    let Some((stamp, rev)) = stem.split_once("-rev") else {
        return (0, 0, name.to_owned());
    };
    let unix_s = stamp.parse::<u64>().unwrap_or(0);
    let revision = rev.parse::<u64>().unwrap_or(0);
    (unix_s, revision, name.to_owned())
}

fn autosave_revision(path: &Path) -> u64 {
    path.file_name()
        .and_then(|name| name.to_str())
        .map_or(0, |name| autosave_sort_key(name).1)
}

fn latest_valid_rolling_autosave(
    autosaves_root: &Path,
    project_key: &str,
    base_fingerprint: Option<FileFingerprint>,
) -> Option<(PathBuf, Project, u64)> {
    let dir = autosaves_root.join(project_key);
    let entries = fs::read_dir(&dir).ok()?;
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(".kerframe.json") {
            continue;
        }
        files.push((autosave_sort_key(name), path));
    }
    files.sort_by(|left, right| right.0.cmp(&left.0));
    for (_, path) in files {
        if let Some(base) = base_fingerprint
            && let Some(fp) = file_fingerprint(&path)
            && fp.mtime_ns < base.mtime_ns
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            tracing::warn!(path = %path.display(), "failed to read rolling autosave");
            continue;
        };
        match from_json_str(&text) {
            Ok(project) => {
                let revision = autosave_revision(&path);
                return Some((path, project, revision));
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "ignoring corrupt rolling autosave");
            }
        }
    }
    None
}

fn original_modified_externally(meta: &RecoveryMeta) -> bool {
    let Some(path) = meta.original_project_path.as_deref() else {
        return false;
    };
    let Some(base) = meta.base_file_fingerprint else {
        return false;
    };
    file_fingerprint(path) != Some(base)
}

fn journal_prefix_info(path: &Path) -> (usize, bool, u64, bool) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (0, false, 0, false);
        }
        Err(_) => return (0, false, 0, true),
    };
    let had_bytes = !bytes.is_empty();
    let mut valid_frames = 0_usize;
    let mut truncated = false;
    let mut last_revision = 0_u64;
    for raw_line in bytes.split(|byte| *byte == b'\n') {
        if raw_line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            truncated = true;
            break;
        };
        let Ok(frame) = serde_json::from_str::<JournalFrame>(line) else {
            truncated = true;
            break;
        };
        match verify_journal_frame(&frame) {
            Ok(true) => {
                valid_frames += 1;
                last_revision = last_revision.max(frame.revision);
            }
            _ => {
                truncated = true;
                break;
            }
        }
    }
    (valid_frames, truncated, last_revision, had_bytes)
}

fn checkpoint_is_valid(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| from_json_str(&text).ok())
        .is_some()
}

fn emergency_is_valid(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| from_json_str(&text).ok())
        .is_some()
}

fn modified_time(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// Scans orphaned recovery sessions.
///
/// Live sessions holding `session.lock` are skipped without reading. With `target_project_path`,
/// candidates are filtered to that normalized project path/key; with `None`, all unsaved orphaned
/// candidates are returned newest-first.
#[must_use]
pub fn scan_recovery_candidates(
    recovery_root: &Path,
    target_project_path: Option<&Path>,
) -> Vec<RecoveryCandidate> {
    let entries = match fs::read_dir(recovery_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(root = %recovery_root.display(), %error, "failed to scan recovery root");
            return Vec::new();
        }
    };
    let target_normalized = target_project_path.map(normalize_project_path);
    let target_key = target_project_path.map(|path| project_key_for_path(Some(path)));
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let session_dir = entry.path();
        if !session_dir.is_dir() {
            continue;
        }
        let _lock = match SessionLock::try_acquire(&session_dir) {
            Ok(Some(lock)) => lock,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(dir = %session_dir.display(), %error, "failed to probe recovery session lock");
                continue;
            }
        };
        let meta = match read_session_meta(&session_dir) {
            Ok(meta) => meta,
            Err(error) => {
                tracing::warn!(dir = %session_dir.display(), %error, "ignoring recovery session without valid metadata");
                continue;
            }
        };
        if meta.state == SessionState::CleanExit {
            continue;
        }
        if let Some(target_normalized) = target_normalized.as_deref() {
            let path_matches = meta
                .original_project_path
                .as_deref()
                .is_some_and(|path| normalize_project_path(path) == target_normalized);
            let key_matches = target_key
                .as_deref()
                .is_some_and(|key| meta.project_key == key);
            if !path_matches && !key_matches {
                continue;
            }
        }

        let checkpoint = checkpoint_path(&session_dir);
        let journal = journal_path(&session_dir);
        let emergency = emergency_path(&session_dir);
        let checkpoint_valid = checkpoint.is_file() && checkpoint_is_valid(&checkpoint);
        let emergency_valid = emergency.is_file() && emergency_is_valid(&emergency);
        let (valid_frames, truncated, last_journal_rev, had_journal) =
            journal_prefix_info(&journal);
        let dirty = meta.has_unsaved_changes
            || matches!(meta.state, SessionState::Panic | SessionState::DeviceLost)
            || had_journal
            || emergency_valid;
        if !dirty {
            continue;
        }
        let autosaves_root = autosaves_root_for_recovery(recovery_root);
        let rolling = if checkpoint_valid || emergency_valid {
            None
        } else {
            latest_valid_rolling_autosave(
                &autosaves_root,
                &meta.project_key,
                meta.base_file_fingerprint,
            )
        };

        let (source, effective_revision) = if checkpoint_valid {
            if had_journal {
                (
                    RecoverySource::CheckpointWithJournal {
                        replayed_ops: valid_frames,
                        truncated_tail: truncated,
                    },
                    meta.latest_revision
                        .max(meta.checkpoint_revision)
                        .max(last_journal_rev),
                )
            } else {
                (
                    RecoverySource::CheckpointOnly,
                    meta.latest_revision.max(meta.checkpoint_revision),
                )
            }
        } else if emergency_valid {
            (RecoverySource::EmergencyDump, meta.latest_revision)
        } else if let Some((_, _, revision)) = &rolling {
            (
                RecoverySource::RollingAutosave,
                meta.latest_revision.max(*revision),
            )
        } else {
            tracing::warn!(dir = %session_dir.display(), "ignoring recovery session without valid files");
            continue;
        };
        candidates.push(RecoveryCandidate {
            session_dir,
            original_modified_externally: original_modified_externally(&meta),
            meta: meta.clone(),
            source,
            effective_revision,
            updated_at_unix_s: meta.updated_at_unix_s,
        });
    }
    candidates.sort_by(|left, right| {
        right
            .updated_at_unix_s
            .cmp(&left.updated_at_unix_s)
            .then_with(|| right.effective_revision.cmp(&left.effective_revision))
            .then_with(|| left.session_dir.cmp(&right.session_dir))
    });
    candidates
}

fn recovered_autosaves_root(session_dir: &Path) -> PathBuf {
    let recovery_root = session_dir.parent().unwrap_or(session_dir);
    autosaves_root_for_recovery(recovery_root)
}

fn refresh_recovered_assets(project: &mut Project, meta: &RecoveryMeta) {
    let Some(project_path) = meta.original_project_path.as_deref() else {
        return;
    };
    let project_dir = project_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    refresh_asset_statuses(project, project_dir);
}

fn load_checkpoint_with_journal(
    candidate: &RecoveryCandidate,
    warnings: &mut Vec<String>,
) -> Option<(Project, RecoverySource)> {
    let dir = &candidate.session_dir;
    let checkpoint = checkpoint_path(dir);
    if !checkpoint.is_file() {
        return None;
    }
    let checkpoint_text = match fs::read_to_string(&checkpoint) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(path = %checkpoint.display(), %error, "failed to read recovery checkpoint");
            return None;
        }
    };
    let project = match from_json_str(&checkpoint_text) {
        Ok(project) => project,
        Err(error) => {
            tracing::warn!(path = %checkpoint.display(), %error, "invalid recovery checkpoint");
            return None;
        }
    };
    #[derive(Deserialize)]
    struct Boundary {
        checkpoint_revision: Option<u64>,
    }
    let boundary = serde_json::from_str::<Boundary>(&checkpoint_text)
        .ok()?
        .checkpoint_revision
        .unwrap_or(candidate.meta.checkpoint_revision);
    let mut engine = match ProjectEngine::new(project) {
        Ok(engine) => engine,
        Err(error) => {
            tracing::warn!(%error, "recovery checkpoint engine rejected");
            return None;
        }
    };
    let journal = journal_path(dir);
    let journal_exists = journal.is_file();
    let journal_len = fs::metadata(&journal).map_or(0, |metadata| metadata.len());
    let mut replayed_ops = 0_usize;
    let mut truncated_tail = false;
    if journal_exists && journal_len > 0 {
        let bytes = match fs::read(&journal) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(path = %journal.display(), %error, "failed to read recovery journal");
                Vec::new()
            }
        };
        for raw_line in bytes.split(|byte| *byte == b'\n') {
            if raw_line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(line) = std::str::from_utf8(raw_line) else {
                tracing::warn!("truncated non-UTF-8 recovery journal tail");
                truncated_tail = true;
                break;
            };
            let frame = match serde_json::from_str::<JournalFrame>(line) {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::warn!(%error, "corrupt recovery journal tail");
                    truncated_tail = true;
                    break;
                }
            };
            match verify_journal_frame(&frame) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    tracing::warn!(seq = frame.seq, "recovery journal CRC mismatch");
                    truncated_tail = true;
                    break;
                }
            }
            if frame.revision <= boundary {
                continue;
            }
            let result = match frame.payload {
                JournalOp::Apply { transaction } => engine.apply(transaction).map(|_| ()),
                JournalOp::Undo => engine.undo().map(|_| ()),
                JournalOp::Redo => engine.redo().map(|_| ()),
                JournalOp::JumpToHistory { index } => engine.jump_to_history(index).map(|_| ()),
            };
            match result {
                Ok(()) => replayed_ops += 1,
                Err(error) => {
                    tracing::warn!(%error, seq = frame.seq, "stopping recovery journal replay at last valid state");
                    truncated_tail = true;
                    break;
                }
            }
        }
    }
    if truncated_tail {
        warnings.push("Corrupted journal tail was truncated".to_owned());
    }
    let mut recovered = engine.project().clone();
    refresh_recovered_assets(&mut recovered, &candidate.meta);
    let source = if journal_exists && journal_len > 0 {
        RecoverySource::CheckpointWithJournal {
            replayed_ops,
            truncated_tail,
        }
    } else {
        RecoverySource::CheckpointOnly
    };
    Some((recovered, source))
}

fn load_emergency_candidate(
    candidate: &RecoveryCandidate,
    warnings: &mut Vec<String>,
) -> Option<(Project, RecoverySource)> {
    let path = emergency_path(&candidate.session_dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "failed to read emergency dump");
            return None;
        }
    };
    let mut project = match from_json_str(&text) {
        Ok(project) => project,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "invalid emergency recovery dump");
            return None;
        }
    };
    refresh_recovered_assets(&mut project, &candidate.meta);
    warnings.push("Recovered from emergency dump".to_owned());
    Some((project, RecoverySource::EmergencyDump))
}

/// Restores a discovered candidate using checkpoint+journal, emergency dump and rolling autosave
/// fallbacks in that order. Corrupt files are logged and never panic.
pub fn load_recovered_project(
    candidate: &RecoveryCandidate,
) -> Result<RecoveredProject, CoreError> {
    let mut warnings = Vec::new();
    let checkpoint_mtime = modified_time(&checkpoint_path(&candidate.session_dir));
    let journal_mtime = modified_time(&journal_path(&candidate.session_dir));
    let emergency_mtime = modified_time(&emergency_path(&candidate.session_dir));

    let checkpoint_result = load_checkpoint_with_journal(candidate, &mut warnings);
    let emergency_newer = match (checkpoint_mtime, emergency_mtime) {
        (Some(_), Some(emergency)) => {
            let journal_newer = journal_mtime.is_some_and(|journal| emergency < journal);
            !journal_newer
                && matches!(
                    candidate.meta.state,
                    SessionState::Panic | SessionState::DeviceLost
                )
        }
        _ => false,
    };
    let use_emergency = checkpoint_result.is_none() || emergency_newer;
    if use_emergency
        && let Some((project, source)) = load_emergency_candidate(candidate, &mut warnings)
    {
        return Ok(RecoveredProject {
            project,
            original_project_path: candidate.meta.original_project_path.clone(),
            source,
            warnings,
        });
    }
    if let Some((project, source)) = checkpoint_result {
        return Ok(RecoveredProject {
            project,
            original_project_path: candidate.meta.original_project_path.clone(),
            source,
            warnings,
        });
    }
    let autosaves_root = recovered_autosaves_root(&candidate.session_dir);
    if let Some((_path, mut project, _revision)) = latest_valid_rolling_autosave(
        &autosaves_root,
        &candidate.meta.project_key,
        candidate.meta.base_file_fingerprint,
    ) {
        refresh_recovered_assets(&mut project, &candidate.meta);
        warnings.push("Recovered from rolling autosave".to_owned());
        return Ok(RecoveredProject {
            project,
            original_project_path: candidate.meta.original_project_path.clone(),
            source: RecoverySource::RollingAutosave,
            warnings,
        });
    }
    Err(CoreError::Recovery(format!(
        "no valid recovery source in {}",
        candidate.session_dir.display()
    )))
}

/// Removes a discarded recovery session directory. Busy/permission errors are logged as WARN.
pub fn discard_session(session_dir: &Path) -> Result<(), CoreError> {
    match fs::remove_dir_all(session_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            tracing::warn!(dir = %session_dir.display(), %error, "failed to remove recovery session");
            Err(CoreError::Io(error))
        }
    }
}
