//! `ProjectEngine`: single owner of the project, revision counter, undo/redo stacks, snapshots
//! and event subscribers.
//!
//! Transactions are validated atomically on a working copy: commands may pass through
//! temporarily invalid intermediate states (for example swapping two clips), but the final
//! state must be valid or nothing changes. Removed identifiers are retired and cannot be
//! reused by later transactions.
//!
//! ```
//! use kerframe_core::{
//!     EditCommand, EditSource, Project, ProjectEngine, Track, TrackId, TrackKind, Transaction,
//! };
//!
//! let mut engine = ProjectEngine::new(Project::new(Default::default()))?;
//! let tx = Transaction::new(
//!     "add track",
//!     EditSource::Human,
//!     vec![EditCommand::AddTrack {
//!         track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
//!     }],
//! );
//! engine.apply(tx)?;
//! let snapshot = engine.undo()?.snapshot;
//! assert!(snapshot.timeline.tracks.is_empty());
//! # Ok::<(), kerframe_core::CoreError>(())
//! ```
use crate::command::FreshInsertGroups;
use crate::model::normalize_link_groups;
use crate::time::TimeUs;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use serde::{Deserialize, Serialize};

use crate::command::{
    EditCommand, EditIds, EditSource, PropertyChange, RetiredIds, Transaction, apply_command,
    apply_move_clips_group,
};
use crate::error::CoreError;
use crate::ids::{AssetId, ClipId, EffectId, LinkGroupId, MarkerId, MediaBinId, TrackId};
use crate::model::{Clip, Project, Track};

pub mod import_layout;

/// Maximum number of Undo snapshots retained in history (`CORE_SCHEMA.md` 4.3).
pub const MAX_UNDO_STEPS: usize = 200;

/// Idle window that joins consecutive value edits with the same derived merge key into one
/// history step (`CORE_SCHEMA.md` 4.2-4.3).
pub const UNDO_COALESCE_IDLE_WINDOW: Duration = Duration::from_millis(500);

/// IDs of entities touched by a transaction, used for UI highlighting and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ChangedEntities {
    #[serde(default)]
    pub work_area_changed: bool,
    #[serde(default)]
    pub assets: Vec<AssetId>,
    #[serde(default)]
    pub tracks: Vec<TrackId>,
    #[serde(default)]
    pub clips: Vec<ClipId>,
    #[serde(default)]
    pub effects: Vec<EffectId>,
    #[serde(default)]
    pub bins: Vec<MediaBinId>,
    #[serde(default)]
    pub markers: Vec<MarkerId>,
}

/// Events published after every committed state change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ProjectEvent {
    TransactionApplied {
        revision: u64,
        label: String,
        source: EditSource,
        changed_entities: ChangedEntities,
    },
    Undone {
        revision: u64,
        label: String,
        source: EditSource,
        changed_entities: ChangedEntities,
    },
    Redone {
        revision: u64,
        label: String,
        source: EditSource,
        changed_entities: ChangedEntities,
    },
    HistoryJumped {
        revision: u64,
        from_index: Option<usize>,
        to_index: usize,
        label: String,
        source: EditSource,
    },
    ProjectLoaded {
        revision: u64,
    },
}

impl ProjectEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::TransactionApplied { revision, .. }
            | Self::Undone { revision, .. }
            | Self::Redone { revision, .. }
            | Self::HistoryJumped { revision, .. }
            | Self::ProjectLoaded { revision } => *revision,
        }
    }
}

static NEXT_SNAPSHOT_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// Immutable project state at a specific revision, shared with subscribers.
#[derive(Debug, Clone)]
pub struct ProjectSnapshot {
    revision: u64,
    project: Project,
    identity: u64,
}

impl PartialEq for ProjectSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && self.project == other.project
    }
}

impl ProjectSnapshot {
    pub fn new(revision: u64, project: Project) -> Self {
        let identity = NEXT_SNAPSHOT_IDENTITY.fetch_add(1, Ordering::Relaxed);
        Self {
            revision,
            project,
            identity,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Process-unique identity used in preview/render cache keys so two projects with the same
    /// revision can never share a cached frame or GPU texture.
    #[must_use]
    pub fn identity(&self) -> u64 {
        self.identity
    }
}

impl Deref for ProjectSnapshot {
    type Target = Project;

    fn deref(&self) -> &Self::Target {
        &self.project
    }
}

/// Position of a history step relative to the current project state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryState {
    Applied,
    Current,
    Redoable,
}

/// Read-only view of a single step in the chronological history list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub index: usize,
    pub label: String,
    pub source: EditSource,
    pub revision: u64,
    pub changed_entities: ChangedEntities,
    pub state: HistoryState,
}

/// Result of a committed `apply`, `undo` or `redo`.
#[derive(Debug, Clone)]
pub struct ApplyOutcome {
    /// Numeric clip/effect ID suffixes allocated while applying a replayable transaction.
    pub id_suffixes: Vec<u32>,
    pub revision: u64,
    pub event: ProjectEvent,
    pub snapshot: Arc<ProjectSnapshot>,
}

/// Notification delivered to subscribers after a committed change.
#[derive(Debug, Clone)]
pub struct EngineNotification {
    pub event: ProjectEvent,
    pub snapshot: Arc<ProjectSnapshot>,
}

#[derive(Debug, Clone)]
struct HistoryRecord {
    snapshot: Project,
    label: String,
    source: EditSource,
    revision: u64,
    changed_entities: ChangedEntities,
}

#[derive(Debug, Default)]
struct ActiveIds {
    assets: BTreeSet<AssetId>,
    tracks: BTreeSet<TrackId>,
    clips: BTreeSet<ClipId>,
    effects: BTreeSet<EffectId>,
    bins: BTreeSet<MediaBinId>,
    markers: BTreeSet<MarkerId>,
}

/// Single owner of `Project`, revision counter and `Undo/Redo` history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MergeKey {
    source: EditSource,
    entity: MergeEntity,
    property: MergeProperty,
    operation: MergeOperation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeProperty {
    TransformPosition,
    TransformScale,
    TransformRotation,
    TransformFit,
    TransformFlip,
    TransformAnchor,
    Opacity,
    VideoFade,
    Crop,
    LayerParam(crate::geometry::LayerParam),
    LayerBorderColor,
    EffectParam {
        effect_id: EffectId,
        param: crate::effects::EffectParam,
    },
    EffectColorParam {
        effect_id: EffectId,
        param: crate::effects::EffectParam,
    },
    EffectKeyColor(EffectId),
    AudioVolume,
    AudioPan,
    AudioFade,
    AudioMicroFade,
    AudioChannelMode,
    AudioStreamIndex,
    AudioTimeStretch,
    AudioEffectParam {
        index: usize,
        param: usize,
    },
    AudioMasterGain,
    AudioMasterTruePeak,
    BlendMode,
    TextClip,
    TrackGain,
    TrackName,
    DuckingParam(u8),
    ProjectMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeEntity {
    Clip(ClipId),
    Track(TrackId),
    ProjectAudio,
    ProjectMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeOperation {
    Set,
    VideoFadeStart,
    VideoFadeEnd,
    AudioFadeIn,
    AudioFadeOut,
    AudioFadeBoth,
    AudioFadeNoop,
}

#[derive(Debug)]
struct MergeSeries {
    key: MergeKey,
    last_at: Duration,
}

#[derive(Debug)]
pub struct ProjectEngine {
    epoch: Instant,
    project: Project,
    revision: u64,
    undo_stack: VecDeque<HistoryRecord>,
    redo_stack: VecDeque<HistoryRecord>,
    retired: RetiredIds,
    subscribers: Vec<Sender<EngineNotification>>,
    snapshot: Arc<ProjectSnapshot>,
    recovery_snapshot: Arc<ArcSwapOption<ProjectSnapshot>>,
    merge_series: Option<MergeSeries>,
}

impl ProjectEngine {
    pub fn new(project: Project) -> Result<Self, CoreError> {
        let recovery_snapshot = Arc::new(ArcSwapOption::empty());
        Self::new_with_recovery_snapshot(project, recovery_snapshot)
    }

    /// Creates an engine that publishes its initial and every subsequent snapshot (apply,
    /// undo, redo, load) into the provided lock-free recovery slot.
    pub fn new_with_recovery_snapshot(
        project: Project,
        recovery_snapshot: Arc<ArcSwapOption<ProjectSnapshot>>,
    ) -> Result<Self, CoreError> {
        project.validate()?;
        let snapshot = Arc::new(ProjectSnapshot::new(0, project.clone()));
        recovery_snapshot.store(Some(Arc::clone(&snapshot)));
        Ok(Self {
            epoch: Instant::now(),
            project,
            revision: 0,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            retired: RetiredIds::default(),
            subscribers: Vec::new(),
            snapshot,
            recovery_snapshot,
            merge_series: None,
        })
    }

    /// Returns the lock-free snapshot slot read by the panic hook for crash recovery.
    #[must_use]
    pub fn recovery_snapshot(&self) -> Arc<ArcSwapOption<ProjectSnapshot>> {
        Arc::clone(&self.recovery_snapshot)
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns a project- and history-unique asset identifier derived from `base`.
    #[must_use]
    pub fn fresh_asset_id(&self, base: &str) -> AssetId {
        fresh_id(base, |candidate| {
            self.project.assets.contains_key(candidate) || self.retired.assets.contains(candidate)
        })
    }

    /// Returns a project- and history-unique clip identifier derived from `base`.
    #[must_use]
    pub fn fresh_clip_id(&self, base: &str) -> ClipId {
        fresh_id(base, |candidate| {
            self.project.clip_id_exists(candidate) || self.retired.clips.contains(candidate)
        })
    }

    pub(crate) fn fresh_clip_id_avoiding(&self, base: &str, pending: &BTreeSet<String>) -> ClipId {
        fresh_id::<ClipId>(base, |candidate| {
            pending.contains(candidate.as_str())
                || self.project.clip_id_exists(candidate)
                || self.retired.clips.contains(candidate)
        })
    }

    /// Returns a project- and history-unique effect identifier derived from `base`.
    #[must_use]
    pub fn fresh_effect_id(&self, base: &str) -> EffectId {
        fresh_id(base, |candidate| {
            self.project.effect_id_exists(candidate) || self.retired.effects.contains(candidate)
        })
    }

    /// Returns a project- and history-unique track identifier derived from `base`.
    #[must_use]
    pub fn fresh_track_id(&self, base: &str) -> TrackId {
        fresh_id(base, |candidate| {
            self.project.track_id_exists(candidate) || self.retired.tracks.contains(candidate)
        })
    }

    pub(crate) fn fresh_track_id_avoiding(
        &self,
        base: &str,
        pending: &BTreeSet<String>,
    ) -> TrackId {
        fresh_id::<TrackId>(base, |candidate| {
            pending.contains(candidate.as_str())
                || self.project.track_id_exists(candidate)
                || self.retired.tracks.contains(candidate)
        })
    }

    /// Returns a project- and history-unique marker identifier derived from `base`.
    #[must_use]
    pub fn fresh_marker_id(&self, base: &str) -> MarkerId {
        fresh_id(base, |candidate| {
            self.project.marker_id_exists(candidate) || self.retired.markers.contains(candidate)
        })
    }

    /// Returns a link-group identifier not used by any active clip.
    #[must_use]
    pub fn fresh_link_group_id(&self, base: &str) -> LinkGroupId {
        fresh_id(base, |candidate| self.project.link_group_exists(candidate))
    }

    /// Returns a project- and history-unique media bin identifier derived from `base`.
    #[must_use]
    pub fn fresh_media_bin_id(&self, base: &str) -> MediaBinId {
        fresh_id(base, |candidate| {
            self.project.bins.iter().any(|bin| &bin.id == candidate)
                || self.retired.bins.contains(candidate)
        })
    }

    pub fn snapshot(&self) -> Arc<ProjectSnapshot> {
        Arc::clone(&self.snapshot)
    }

    pub fn subscribe(&mut self) -> Receiver<EngineNotification> {
        let (sender, receiver) = channel();
        self.subscribers.push(sender);
        receiver
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo_stack.back().map(|entry| entry.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo_stack.back().map(|entry| entry.label.as_str())
    }

    /// Atomically validates and applies a transaction using the engine monotonic clock.
    pub fn apply(&mut self, transaction: Transaction) -> Result<ApplyOutcome, CoreError> {
        let elapsed = self.epoch.elapsed();
        let source = transaction.source;
        let cmds = transaction.commands.len();
        let result = self.apply_at_elapsed(transaction, elapsed);
        match &result {
            Ok(outcome) => {
                if let ProjectEvent::TransactionApplied {
                    revision,
                    label,
                    source,
                    ..
                } = &outcome.event
                {
                    tracing::debug!(
                        rev = revision,
                        ?source,
                        ?label,
                        cmds,
                        elapsed_us = self.epoch.elapsed().saturating_sub(elapsed).as_micros(),
                        "transaction_applied"
                    );
                }
            }
            Err(error) => tracing::warn!(%error, ?source, cmds,"transaction_rejected"),
        }
        result
    }

    /// Deterministic clock seam for the coalescing window (`CORE_SCHEMA.md` 4.2-4.3).
    /// Production callers use [`Self::apply`]; tests can supply elapsed monotonic time without
    /// sleeping.
    pub fn apply_at_elapsed(
        &mut self,
        transaction: Transaction,
        elapsed: Duration,
    ) -> Result<ApplyOutcome, CoreError> {
        self.apply_with_ids(transaction, elapsed, None)
    }

    /// Applies a transaction while validating and reusing journal-recorded ID suffixes.
    pub fn apply_with_ids(
        &mut self,
        transaction: Transaction,
        elapsed: Duration,
        replay: Option<&[u32]>,
    ) -> Result<ApplyOutcome, CoreError> {
        validate_transaction(&transaction)?;
        let coalesce = replay.is_none();
        let mut ids = EditIds {
            retired: &self.retired,
            recorded: Vec::new(),
            replay,
        };
        let working = execute_commands(&self.project, &transaction.commands, &mut ids)?;
        let id_suffixes = ids.recorded;
        if replay.is_some_and(|values| values.len() != id_suffixes.len()) {
            return Err(CoreError::validation("unused journal ID suffixes"));
        }
        let before_ids = collect_active_ids(&self.project);
        let after_ids = collect_active_ids(&working);
        ensure_no_retired_ids_introduced(&self.retired, &before_ids, &after_ids)?;
        let changed_entities = diff_entities(&self.project, &working);
        let mut merge_key = coalesce
            .then(|| derive_merge_key(&transaction, &self.project, &working))
            .flatten();
        if let Some(key) = &mut merge_key
            && key.property == MergeProperty::AudioFade
            && key.operation == MergeOperation::AudioFadeNoop
        {
            let inherited = self.merge_series.as_ref().and_then(|series| {
                (elapsed.saturating_sub(series.last_at) < UNDO_COALESCE_IDLE_WINDOW
                    && series.key.source == key.source
                    && series.key.entity == key.entity
                    && series.key.property == MergeProperty::AudioFade
                    && matches!(
                        series.key.operation,
                        MergeOperation::AudioFadeIn
                            | MergeOperation::AudioFadeOut
                            | MergeOperation::AudioFadeBoth
                    ))
                .then(|| series.key.operation.clone())
            });
            if let Some(operation) = inherited {
                key.operation = operation;
            }
        }
        update_retired(&mut self.retired, &before_ids, &after_ids);
        let previous = std::mem::replace(&mut self.project, working);
        self.revision = self.revision.saturating_add(1);
        let merge = merge_key.as_ref().is_some_and(|key| {
            self.merge_series.as_ref().is_some_and(|series| {
                &series.key == key
                    && elapsed.saturating_sub(series.last_at) < UNDO_COALESCE_IDLE_WINDOW
            })
        }) && !self.undo_stack.is_empty();
        if merge {
            if let Some(entry) = self.undo_stack.back_mut() {
                entry.label.clone_from(&transaction.label);
                entry.revision = self.revision;
                entry.changed_entities =
                    merge_changed_entities(&entry.changed_entities, &changed_entities);
            }
        } else {
            self.undo_stack.push_back(HistoryRecord {
                snapshot: previous,
                label: transaction.label.clone(),
                source: transaction.source,
                revision: self.revision,
                changed_entities: changed_entities.clone(),
            });
            while self.undo_stack.len() > MAX_UNDO_STEPS {
                self.undo_stack.pop_front();
            }
        }
        self.redo_stack.clear();
        self.merge_series = merge_key.map(|key| MergeSeries {
            key,
            last_at: elapsed,
        });
        let event = ProjectEvent::TransactionApplied {
            revision: self.revision,
            label: transaction.label,
            source: transaction.source,
            changed_entities,
        };
        let snapshot = self.publish(&event);
        Ok(ApplyOutcome {
            id_suffixes,
            revision: self.revision,
            event,
            snapshot,
        })
    }

    /// Ends the active keyboard/inspector coalescing series without changing the project.
    /// Used after independent pointer gestures so a later value edit starts a fresh undo step.
    pub fn end_undo_coalescing_series(&mut self) {
        self.merge_series = None;
    }

    /// Undoes the top history entry as one atomic step.
    pub fn undo(&mut self) -> Result<ApplyOutcome, CoreError> {
        let Some(entry) = self.undo_stack.pop_back() else {
            return Err(CoreError::NothingToUndo);
        };
        let changed_entities = diff_entities(&self.project, &entry.snapshot);
        self.merge_series = None;
        unretire_active(&mut self.retired, &collect_active_ids(&entry.snapshot));
        let after_snapshot = std::mem::replace(&mut self.project, entry.snapshot);
        self.revision = self.revision.saturating_add(1);
        tracing::debug!(rev = self.revision, "project_undone");
        let event = ProjectEvent::Undone {
            revision: self.revision,
            label: entry.label.clone(),
            source: entry.source,
            changed_entities,
        };
        self.redo_stack.push_back(HistoryRecord {
            snapshot: after_snapshot,
            label: entry.label,
            source: entry.source,
            revision: entry.revision,
            changed_entities: entry.changed_entities,
        });
        let snapshot = self.publish(&event);
        Ok(ApplyOutcome {
            id_suffixes: Vec::new(),
            revision: self.revision,
            event,
            snapshot,
        })
    }

    /// Re-applies the last undone snapshot as one atomic step.
    pub fn redo(&mut self) -> Result<ApplyOutcome, CoreError> {
        let Some(entry) = self.redo_stack.pop_back() else {
            return Err(CoreError::NothingToRedo);
        };
        let before_ids = collect_active_ids(&self.project);
        let after_ids = collect_active_ids(&entry.snapshot);
        if let Err(error) = ensure_no_retired_ids_introduced(&self.retired, &before_ids, &after_ids)
        {
            self.redo_stack.push_back(entry);
            return Err(error);
        }
        let changed_entities = diff_entities(&self.project, &entry.snapshot);
        update_retired(&mut self.retired, &before_ids, &after_ids);
        self.merge_series = None;
        let before_snapshot = std::mem::replace(&mut self.project, entry.snapshot);
        self.revision = self.revision.saturating_add(1);
        tracing::debug!(rev = self.revision, "project_redone");
        let event = ProjectEvent::Redone {
            revision: self.revision,
            label: entry.label.clone(),
            source: entry.source,
            changed_entities,
        };
        self.undo_stack.push_back(HistoryRecord {
            snapshot: before_snapshot,
            label: entry.label,
            source: entry.source,
            revision: entry.revision,
            changed_entities: entry.changed_entities,
        });
        while self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.pop_front();
        }
        let snapshot = self.publish(&event);
        Ok(ApplyOutcome {
            id_suffixes: Vec::new(),
            revision: self.revision,
            event,
            snapshot,
        })
    }

    /// Returns history steps in chronological order: applied undo steps followed by redo steps.
    pub fn history_entries(&self) -> Vec<HistoryEntry> {
        let mut entries = Vec::with_capacity(self.undo_stack.len() + self.redo_stack.len());
        let mut index = 0;
        let undo_len = self.undo_stack.len();
        for (position, record) in self.undo_stack.iter().enumerate() {
            entries.push(HistoryEntry {
                index,
                label: record.label.clone(),
                source: record.source,
                revision: record.revision,
                changed_entities: record.changed_entities.clone(),
                state: if position + 1 == undo_len {
                    HistoryState::Current
                } else {
                    HistoryState::Applied
                },
            });
            index += 1;
        }
        for record in self.redo_stack.iter().rev() {
            entries.push(HistoryEntry {
                index,
                label: record.label.clone(),
                source: record.source,
                revision: record.revision,
                changed_entities: record.changed_entities.clone(),
                state: HistoryState::Redoable,
            });
            index += 1;
        }
        entries
    }

    /// Moves the project state to the step at `index` by transferring existing snapshots between
    /// the undo and redo stacks without re-executing commands.
    pub fn jump_to_history(&mut self, index: usize) -> Result<u64, CoreError> {
        let undo_len = self.undo_stack.len();
        let redo_len = self.redo_stack.len();
        let total = undo_len + redo_len;
        if index >= total {
            return Err(CoreError::HistoryIndexOutOfBounds { index, len: total });
        }
        let from_index = undo_len.checked_sub(1);
        if from_index == Some(index) {
            return Ok(self.revision);
        }
        let (label, source) = if index < undo_len {
            let record = &self.undo_stack[index];
            (record.label.clone(), record.source)
        } else {
            let redo_position = redo_len - 1 - (index - undo_len);
            let record = &self.redo_stack[redo_position];
            (record.label.clone(), record.source)
        };

        if index < undo_len {
            while self.undo_stack.len() > index + 1 {
                let Some(record) = self.undo_stack.pop_back() else {
                    break;
                };
                unretire_active(&mut self.retired, &collect_active_ids(&record.snapshot));
                let after_snapshot = std::mem::replace(&mut self.project, record.snapshot);
                self.redo_stack.push_back(HistoryRecord {
                    snapshot: after_snapshot,
                    label: record.label,
                    source: record.source,
                    revision: record.revision,
                    changed_entities: record.changed_entities,
                });
            }
        } else {
            let forward_steps = index + 1 - undo_len;
            let mut retired = self.retired.clone();
            let mut current = collect_active_ids(&self.project);
            for step in 0..forward_steps {
                let position = redo_len - 1 - step;
                let record = &self.redo_stack[position];
                let next = collect_active_ids(&record.snapshot);
                ensure_no_retired_ids_introduced(&retired, &current, &next)?;
                update_retired(&mut retired, &current, &next);
                current = next;
            }
            for _ in 0..forward_steps {
                let Some(record) = self.redo_stack.pop_back() else {
                    break;
                };
                let before_snapshot = std::mem::replace(&mut self.project, record.snapshot);
                self.undo_stack.push_back(HistoryRecord {
                    snapshot: before_snapshot,
                    label: record.label,
                    source: record.source,
                    revision: record.revision,
                    changed_entities: record.changed_entities,
                });
            }
            self.retired = retired;
        }
        debug_assert!(
            self.undo_stack.len() + self.redo_stack.len() <= MAX_UNDO_STEPS,
            "history jump must preserve the total undo/redo limit"
        );

        self.merge_series = None;
        self.revision = self.revision.saturating_add(1);
        tracing::debug!(
            rev = self.revision,
            from_index,
            to_index = index,
            "history_jumped"
        );
        let event = ProjectEvent::HistoryJumped {
            revision: self.revision,
            from_index,
            to_index: index,
            label,
            source,
        };
        self.publish(&event);
        Ok(self.revision)
    }

    /// Replaces the whole project (e.g. after opening a file), clears history and publishes `ProjectLoaded`.
    pub fn load_project(&mut self, project: Project) -> Result<Arc<ProjectSnapshot>, CoreError> {
        project.validate()?;
        self.project = project;
        self.revision = self.revision.saturating_add(1);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.retired = RetiredIds::default();
        self.merge_series = None;
        let event = ProjectEvent::ProjectLoaded {
            revision: self.revision,
        };
        Ok(self.publish(&event))
    }

    fn publish(&mut self, event: &ProjectEvent) -> Arc<ProjectSnapshot> {
        self.snapshot = Arc::new(ProjectSnapshot::new(self.revision, self.project.clone()));
        let snapshot = Arc::clone(&self.snapshot);
        self.recovery_snapshot.store(Some(Arc::clone(&snapshot)));
        self.subscribers.retain(|sender| {
            sender
                .send(EngineNotification {
                    event: event.clone(),
                    snapshot: Arc::clone(&snapshot),
                })
                .is_ok()
        });
        snapshot
    }
}

fn fresh_id<T: From<String>>(base: &str, taken: impl Fn(&T) -> bool) -> T {
    let first = T::from(base.to_owned());
    if !taken(&first) {
        return first;
    }
    for suffix in 2u32..=u32::MAX {
        let candidate = T::from(format!("{base}_{suffix}"));
        if !taken(&candidate) {
            return candidate;
        }
    }
    T::from(format!("{base}_overflow"))
}

type PropertyMerge = (MergeEntity, MergeProperty, MergeOperation);

fn clip_merge_key(clip_id: &ClipId, property: MergeProperty) -> PropertyMerge {
    (
        MergeEntity::Clip(clip_id.clone()),
        property,
        MergeOperation::Set,
    )
}

fn track_merge_key(track_id: &TrackId, property: MergeProperty) -> PropertyMerge {
    (
        MergeEntity::Track(track_id.clone()),
        property,
        MergeOperation::Set,
    )
}

fn derive_merge_key(
    transaction: &Transaction,
    before: &Project,
    after: &Project,
) -> Option<MergeKey> {
    let [EditCommand::SetProperty { change }] = transaction.commands.as_slice() else {
        return None;
    };
    let (entity, property, operation) = match change {
        PropertyChange::AudioFade { clip_id, .. } => merge_audio_fade(clip_id, before, after)?,
        PropertyChange::ClipAudioEffects { clip_id, .. } => {
            merge_clip_audio_effects(clip_id, before, after)?
        }
        PropertyChange::TrackAudioEffects { track_id, .. } => {
            merge_track_audio_effects(track_id, before, after)?
        }
        PropertyChange::AudioMaster { .. } => merge_audio_master(before, after)?,
        PropertyChange::TrackDucking { track_id, .. } => {
            merge_track_ducking(track_id, before, after)?
        }
        PropertyChange::TrackGain { track_id, .. } => {
            track_merge_key(track_id, MergeProperty::TrackGain)
        }
        PropertyChange::TrackName { track_id, .. } => {
            track_merge_key(track_id, MergeProperty::TrackName)
        }
        PropertyChange::ProjectMetadata { .. } => (
            MergeEntity::ProjectMetadata,
            MergeProperty::ProjectMetadata,
            MergeOperation::Set,
        ),
        _ => merge_simple_property(change)?,
    };
    Some(MergeKey {
        source: transaction.source,
        entity,
        property,
        operation,
    })
}

fn merge_simple_property(change: &PropertyChange) -> Option<PropertyMerge> {
    Some(match change {
        PropertyChange::TransformPosition { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformPosition)
        }
        PropertyChange::TransformScale { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformScale)
        }
        PropertyChange::TransformRotation { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformRotation)
        }
        PropertyChange::TransformFit { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformFit)
        }
        PropertyChange::TransformFlip { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformFlip)
        }
        PropertyChange::TransformAnchor { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TransformAnchor)
        }
        PropertyChange::Opacity { clip_id, .. } => clip_merge_key(clip_id, MergeProperty::Opacity),
        PropertyChange::VideoFade { clip_id, edge, .. } => (
            MergeEntity::Clip(clip_id.clone()),
            MergeProperty::VideoFade,
            match edge {
                crate::command::TrimEdge::Start => MergeOperation::VideoFadeStart,
                crate::command::TrimEdge::End => MergeOperation::VideoFadeEnd,
            },
        ),
        PropertyChange::Crop { clip_id, .. } => clip_merge_key(clip_id, MergeProperty::Crop),
        PropertyChange::LayerParam { clip_id, param, .. } => {
            clip_merge_key(clip_id, MergeProperty::LayerParam(*param))
        }
        PropertyChange::LayerBorderColor { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::LayerBorderColor)
        }
        PropertyChange::EffectParam {
            clip_id,
            effect_id,
            param,
            ..
        } => clip_merge_key(
            clip_id,
            MergeProperty::EffectParam {
                effect_id: effect_id.clone(),
                param: *param,
            },
        ),
        PropertyChange::EffectColorParam {
            clip_id,
            effect_id,
            param,
            ..
        } => clip_merge_key(
            clip_id,
            MergeProperty::EffectColorParam {
                effect_id: effect_id.clone(),
                param: *param,
            },
        ),
        PropertyChange::EffectKeyColor {
            clip_id, effect_id, ..
        } => clip_merge_key(clip_id, MergeProperty::EffectKeyColor(effect_id.clone())),
        PropertyChange::AudioVolume { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioVolume)
        }
        PropertyChange::AudioPan { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioPan)
        }
        PropertyChange::AudioMicroFade { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioMicroFade)
        }
        PropertyChange::AudioChannelMode { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioChannelMode)
        }
        PropertyChange::AudioStreamIndex { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioStreamIndex)
        }
        PropertyChange::AudioTimeStretch { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::AudioTimeStretch)
        }
        PropertyChange::BlendMode { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::BlendMode)
        }
        PropertyChange::TextClip { clip_id, .. } => {
            clip_merge_key(clip_id, MergeProperty::TextClip)
        }
        _ => return None,
    })
}

fn merge_audio_fade(clip_id: &ClipId, before: &Project, after: &Project) -> Option<PropertyMerge> {
    let before_fades = before
        .find_clip(clip_id)
        .map(|(_, _, clip)| (clip.audio.fade_in_us, clip.audio.fade_out_us));
    let after_fades = after
        .find_clip(clip_id)
        .map(|(_, _, clip)| (clip.audio.fade_in_us, clip.audio.fade_out_us));
    let operation = match (before_fades, after_fades) {
        (Some((old_in, old_out)), Some((new_in, new_out))) => {
            match (old_in != new_in, old_out != new_out) {
                (true, false) => MergeOperation::AudioFadeIn,
                (false, true) => MergeOperation::AudioFadeOut,
                (true, true) => MergeOperation::AudioFadeBoth,
                (false, false) => MergeOperation::AudioFadeNoop,
            }
        }
        _ => MergeOperation::AudioFadeBoth,
    };
    Some((
        MergeEntity::Clip(clip_id.clone()),
        MergeProperty::AudioFade,
        operation,
    ))
}

fn merge_clip_audio_effects(
    clip_id: &ClipId,
    before: &Project,
    after: &Project,
) -> Option<PropertyMerge> {
    let before = before.find_clip(clip_id)?.2.audio.effects.as_slice();
    let after = after.find_clip(clip_id)?.2.audio.effects.as_slice();
    let (index, param) = audio_effect_diff(before, after)?;
    Some(clip_merge_key(
        clip_id,
        MergeProperty::AudioEffectParam { index, param },
    ))
}

fn merge_track_audio_effects(
    track_id: &TrackId,
    before: &Project,
    after: &Project,
) -> Option<PropertyMerge> {
    let before = before.find_track(track_id)?.1.audio_effects.as_slice();
    let after = after.find_track(track_id)?.1.audio_effects.as_slice();
    let (index, param) = audio_effect_diff(before, after)?;
    Some(track_merge_key(
        track_id,
        MergeProperty::AudioEffectParam { index, param },
    ))
}

fn merge_audio_master(before: &Project, after: &Project) -> Option<PropertyMerge> {
    let before = before.audio_master;
    let after = after.audio_master;
    if before.true_peak_dbtp.is_some() != after.true_peak_dbtp.is_some() {
        return None;
    }
    let gain_changed = before.gain_db.to_bits() != after.gain_db.to_bits();
    let peak_changed =
        before.true_peak_dbtp.map(f32::to_bits) != after.true_peak_dbtp.map(f32::to_bits);
    if gain_changed && !peak_changed {
        Some((
            MergeEntity::ProjectAudio,
            MergeProperty::AudioMasterGain,
            MergeOperation::Set,
        ))
    } else if !gain_changed && peak_changed {
        Some((
            MergeEntity::ProjectAudio,
            MergeProperty::AudioMasterTruePeak,
            MergeOperation::Set,
        ))
    } else {
        None
    }
}

fn merge_track_ducking(
    track_id: &TrackId,
    before: &Project,
    after: &Project,
) -> Option<PropertyMerge> {
    let before = before.find_track(track_id)?.1.ducking.as_ref()?;
    let after = after.find_track(track_id)?.1.ducking.as_ref()?;
    if before.source_track_id != after.source_track_id {
        return None;
    }
    let mut changed = None;
    let fields = [
        (before.threshold_db, after.threshold_db),
        (before.ratio, after.ratio),
        (before.attack_ms, after.attack_ms),
        (before.release_ms, after.release_ms),
    ];
    for (index, (old, new)) in fields.into_iter().enumerate() {
        if old.to_bits() != new.to_bits() {
            if changed.is_some() {
                return None;
            }
            changed = Some(index as u8);
        }
    }
    Some(track_merge_key(
        track_id,
        MergeProperty::DuckingParam(changed?),
    ))
}

fn audio_effect_diff(
    before: &[crate::audio_dsp::AudioEffect],
    after: &[crate::audio_dsp::AudioEffect],
) -> Option<(usize, usize)> {
    use crate::audio_dsp::AudioEffect;
    if before.len() != after.len() {
        return None;
    }
    let values = |effect: &AudioEffect| -> ([f32; 4], usize) {
        match effect {
            AudioEffect::Eq3Band {
                low_db,
                mid_db,
                high_db,
            } => ([*low_db, *mid_db, *high_db, 0.], 3),
            AudioEffect::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
            } => ([*threshold_db, *ratio, *attack_ms, *release_ms], 4),
            AudioEffect::NoiseGate {
                threshold_db,
                reduction_db,
                attack_ms,
                release_ms,
            } => ([*threshold_db, *reduction_db, *attack_ms, *release_ms], 4),
            AudioEffect::PeakLimiter {
                ceiling_dbfs,
                release_ms,
                lookahead_ms: _,
            } => ([*ceiling_dbfs, *release_ms, 0., 0.], 2),
        }
    };
    let mut changed = None;
    for (index, (old, new)) in before.iter().zip(after).enumerate() {
        if std::mem::discriminant(old) != std::mem::discriminant(new) {
            return None;
        }
        if old.lookahead_ms() != new.lookahead_ms() {
            return None;
        }
        let (old_values, len) = values(old);
        let (new_values, _) = values(new);
        for (param, (old, new)) in old_values.into_iter().zip(new_values).take(len).enumerate() {
            if old.to_bits() != new.to_bits() {
                if changed.is_some() {
                    return None;
                }
                changed = Some((index, param));
            }
        }
    }
    changed
}

fn merge_changed_entities(existing: &ChangedEntities, next: &ChangedEntities) -> ChangedEntities {
    let union = |left: &[AssetId], right: &[AssetId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let union_track = |left: &[TrackId], right: &[TrackId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let union_clip = |left: &[ClipId], right: &[ClipId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let union_effect = |left: &[EffectId], right: &[EffectId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let union_bin = |left: &[MediaBinId], right: &[MediaBinId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let union_marker = |left: &[MarkerId], right: &[MarkerId]| {
        left.iter()
            .chain(right.iter())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    ChangedEntities {
        work_area_changed: existing.work_area_changed || next.work_area_changed,
        assets: union(&existing.assets, &next.assets),
        tracks: union_track(&existing.tracks, &next.tracks),
        clips: union_clip(&existing.clips, &next.clips),
        effects: union_effect(&existing.effects, &next.effects),
        bins: union_bin(&existing.bins, &next.bins),
        markers: union_marker(&existing.markers, &next.markers),
    }
}

fn validate_transaction(transaction: &Transaction) -> Result<(), CoreError> {
    if transaction.label.trim().is_empty() {
        return Err(CoreError::EmptyLabel);
    }
    if transaction.commands.is_empty() {
        return Err(CoreError::EmptyCommands);
    }
    Ok(())
}

/// Applies commands to a structurally-shared clone of `base` and validates the final state once,
/// allowing multi-step transactions with temporarily invalid intermediate states (e.g. clip swaps).
fn execute_commands(
    base: &Project,
    commands: &[EditCommand],
    ids: &mut EditIds<'_>,
) -> Result<Project, CoreError> {
    let mut working = base.clone();
    if commands.len() > 1
        && commands
            .iter()
            .all(|command| matches!(command, EditCommand::MoveClip { .. }))
    {
        let moves: Vec<_> = commands
            .iter()
            .filter_map(|command| match command {
                EditCommand::MoveClip {
                    clip_id,
                    target_track_id,
                    timeline_start,
                } => Some((clip_id.clone(), target_track_id.clone(), *timeline_start)),
                _ => None,
            })
            .collect();
        apply_move_clips_group(&mut working, &moves)?;
    } else {
        let mut fresh_groups = FreshInsertGroups::default();
        fresh_groups.reserve_commands(commands);
        let insert_links = prepare_insert_links(base, commands, &mut fresh_groups);
        let split_links = prepare_split_links(base, commands, &mut fresh_groups);
        for (index, command) in commands.iter().enumerate() {
            apply_command(
                &mut working,
                command,
                ids,
                insert_links.get(&index).cloned().flatten(),
                split_links.get(&index),
                &mut fresh_groups,
            )?;
        }
    }
    if commands.iter().any(|command| {
        matches!(
            command,
            EditCommand::RemoveClip { .. }
                | EditCommand::RemoveTrack { .. }
                | EditCommand::OverwriteClip { .. }
                | EditCommand::RippleDeleteGap { .. }
                | EditCommand::RippleDelete { .. }
                | EditCommand::RippleDeleteClips { .. }
                | EditCommand::LinkClips { .. }
                | EditCommand::UnlinkClips { .. }
        )
    }) {
        normalize_link_groups(&mut working);
    }
    working.validate()?;
    Ok(working)
}

fn prepare_insert_links(
    base: &Project,
    commands: &[EditCommand],
    fresh_groups: &mut FreshInsertGroups,
) -> BTreeMap<usize, Option<LinkGroupId>> {
    let mut counts = BTreeMap::<LinkGroupId, usize>::new();
    for command in commands {
        let group = match command {
            EditCommand::InsertClip { clip, .. } | EditCommand::OverwriteClip { clip, .. } => {
                clip.link_group.as_ref()
            }
            _ => None,
        };
        if let Some(group) = group {
            *counts.entry(group.clone()).or_default() += 1;
        }
    }
    let mut fresh = BTreeMap::new();
    for group in counts.keys() {
        if counts.get(group).copied().unwrap_or(0) >= 2 {
            fresh.insert(group.clone(), fresh_groups.next(base));
        }
    }
    let mut result = BTreeMap::new();
    for (index, command) in commands.iter().enumerate() {
        match command {
            EditCommand::InsertClip { clip, .. } => {
                result.insert(
                    index,
                    clip.link_group
                        .as_ref()
                        .and_then(|group| fresh.get(group).cloned()),
                );
            }
            EditCommand::OverwriteClip { clip, .. } => {
                if let Some(group) = clip
                    .link_group
                    .as_ref()
                    .and_then(|group| fresh.get(group).cloned())
                {
                    result.insert(index, Some(group));
                }
            }
            _ => {}
        }
    }
    result
}

fn prepare_split_links(
    base: &Project,
    commands: &[EditCommand],
    fresh_groups: &mut FreshInsertGroups,
) -> BTreeMap<usize, LinkGroupId> {
    let mut group_members: BTreeMap<LinkGroupId, BTreeSet<ClipId>> = BTreeMap::new();
    for timeline in base.timelines() {
        for track in &timeline.tracks {
            for clip in &track.clips {
                if let Some(group) = &clip.link_group {
                    group_members
                        .entry(group.clone())
                        .or_default()
                        .insert(clip.id.clone());
                }
            }
        }
    }
    let mut splits_by_clip: BTreeMap<ClipId, Vec<(TimeUs, usize)>> = BTreeMap::new();
    for (index, command) in commands.iter().enumerate() {
        if let EditCommand::SplitClip { clip_id, at_us } = command {
            splits_by_clip
                .entry(clip_id.clone())
                .or_default()
                .push((*at_us, index));
        }
    }
    for splits in splits_by_clip.values_mut() {
        splits.sort_unstable();
    }
    let mut overrides = BTreeMap::new();
    for members in group_members.values() {
        if members.len() < 2 {
            continue;
        }
        let Some(first) = members.iter().next() else {
            continue;
        };
        let counts: Vec<usize> = members
            .iter()
            .map(|id| splits_by_clip.get(id).map_or(0, Vec::len))
            .collect();
        if counts.contains(&0) {
            continue;
        }
        let equal_counts = counts.windows(2).all(|pair| pair[0] == pair[1]);
        if equal_counts {
            for ordinal in 0..counts[0] {
                let cut_indices: Vec<usize> = members
                    .iter()
                    .filter_map(|id| splits_by_clip.get(id)?.get(ordinal).map(|&(_, i)| i))
                    .collect();
                if cut_indices.len() != members.len() {
                    continue;
                }
                let fresh =
                    fresh_groups.next_with_base(base, &format!("group_split_{first}_{ordinal}"));
                for index in cut_indices {
                    overrides.insert(index, fresh.clone());
                }
            }
            continue;
        }
        let mut cut_times: BTreeSet<TimeUs> = BTreeSet::new();
        for id in members {
            if let Some(splits) = splits_by_clip.get(id) {
                for &(at_us, _) in splits {
                    cut_times.insert(at_us);
                }
            }
        }
        for at_us in cut_times {
            let all_split_at_cut = members.iter().all(|id| {
                splits_by_clip
                    .get(id)
                    .is_some_and(|splits| splits.iter().any(|&(time, _)| time == at_us))
            });
            if !all_split_at_cut {
                continue;
            }
            let fresh = fresh_groups.next_with_base(base, &format!("group_split_{first}_{at_us}"));
            for id in members {
                if let Some(splits) = splits_by_clip.get(id) {
                    for &(time, index) in splits {
                        if time == at_us {
                            overrides.insert(index, fresh.clone());
                        }
                    }
                }
            }
        }
    }
    overrides
}

fn collect_active_ids(project: &Project) -> ActiveIds {
    let mut ids = ActiveIds {
        assets: project.assets.keys().cloned().collect(),
        bins: project.bins.iter().map(|bin| bin.id.clone()).collect(),
        ..ActiveIds::default()
    };
    for timeline in project.timelines() {
        ids.markers
            .extend(timeline.markers.iter().map(|marker| marker.id.clone()));
        for track in &timeline.tracks {
            ids.tracks.insert(track.id.clone());
            for clip in &track.clips {
                ids.clips.insert(clip.id.clone());
                for effect in &clip.effects {
                    ids.effects.insert(effect.id.clone());
                }
            }
        }
    }
    ids
}

fn ensure_no_retired_ids_introduced(
    retired: &RetiredIds,
    old: &ActiveIds,
    new: &ActiveIds,
) -> Result<(), CoreError> {
    for id in new.assets.difference(&old.assets) {
        if retired.assets.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "asset",
                id: id.to_string(),
            });
        }
    }
    for id in new.tracks.difference(&old.tracks) {
        if retired.tracks.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "track",
                id: id.to_string(),
            });
        }
    }
    for id in new.clips.difference(&old.clips) {
        if retired.clips.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "clip",
                id: id.to_string(),
            });
        }
    }
    for id in new.effects.difference(&old.effects) {
        if retired.effects.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "effect",
                id: id.to_string(),
            });
        }
    }
    for id in new.bins.difference(&old.bins) {
        if retired.bins.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "media_bin",
                id: id.to_string(),
            });
        }
    }
    for id in new.markers.difference(&old.markers) {
        if retired.markers.contains(id) {
            return Err(CoreError::DuplicateId {
                kind: "marker",
                id: id.to_string(),
            });
        }
    }
    Ok(())
}

fn update_retired(retired: &mut RetiredIds, old: &ActiveIds, new: &ActiveIds) {
    retired
        .assets
        .extend(old.assets.difference(&new.assets).cloned());
    retired
        .tracks
        .extend(old.tracks.difference(&new.tracks).cloned());
    retired
        .clips
        .extend(old.clips.difference(&new.clips).cloned());
    retired
        .effects
        .extend(old.effects.difference(&new.effects).cloned());
    retired.bins.extend(old.bins.difference(&new.bins).cloned());
    retired
        .markers
        .extend(old.markers.difference(&new.markers).cloned());
    unretire_active(retired, new);
}

/// Entities restored by undo become active again and leave the retired set. Entities removed by
/// undo were created by the undone transaction, so they are not retired and may be regenerated.
fn unretire_active(retired: &mut RetiredIds, active: &ActiveIds) {
    for id in &active.assets {
        retired.assets.remove(id);
    }
    for id in &active.tracks {
        retired.tracks.remove(id);
    }
    for id in &active.clips {
        retired.clips.remove(id);
    }
    for id in &active.effects {
        retired.effects.remove(id);
    }
    for id in &active.bins {
        retired.bins.remove(id);
    }
    for id in &active.markers {
        retired.markers.remove(id);
    }
}

fn diff_entities(before: &Project, after: &Project) -> ChangedEntities {
    let mut assets = diff_assets(before, after);
    for asset_id in before.assets.keys().chain(after.assets.keys()) {
        let before_bin = before
            .bins
            .iter()
            .find(|bin| bin.asset_ids.contains(asset_id))
            .map(|bin| &bin.id);
        let after_bin = after
            .bins
            .iter()
            .find(|bin| bin.asset_ids.contains(asset_id))
            .map(|bin| &bin.id);
        if before_bin != after_bin && !assets.contains(asset_id) {
            assets.push(asset_id.clone());
        }
    }
    assets.sort();
    assets.dedup();
    let (tracks, clips) = diff_tracks_and_clips(before, after);
    let effects = diff_effects(before, after);
    let mut bins = Vec::new();
    for bin_id in before
        .bins
        .iter()
        .map(|bin| &bin.id)
        .chain(after.bins.iter().map(|bin| &bin.id))
    {
        let old = before.bins.iter().find(|bin| &bin.id == bin_id);
        let new = after.bins.iter().find(|bin| &bin.id == bin_id);
        if old != new && !bins.contains(bin_id) {
            bins.push(bin_id.clone());
        }
    }
    bins.sort();
    let mut markers = Vec::new();
    for marker_id in before
        .timeline
        .markers
        .iter()
        .map(|marker| &marker.id)
        .chain(after.timeline.markers.iter().map(|marker| &marker.id))
    {
        let old = before
            .timeline
            .markers
            .iter()
            .find(|marker| &marker.id == marker_id);
        let new = after
            .timeline
            .markers
            .iter()
            .find(|marker| &marker.id == marker_id);
        if old != new && !markers.contains(marker_id) {
            markers.push(marker_id.clone());
        }
    }
    markers.sort();
    ChangedEntities {
        work_area_changed: before.timeline.work_area != after.timeline.work_area,
        assets,
        tracks,
        clips,
        effects,
        bins,
        markers,
    }
}

fn diff_assets(before: &Project, after: &Project) -> Vec<AssetId> {
    let mut changed = BTreeSet::new();
    for asset_id in before.assets.keys().chain(after.assets.keys()) {
        let different = match (before.assets.get(asset_id), after.assets.get(asset_id)) {
            (Some(left), Some(right)) => !Arc::ptr_eq(left, right) && left != right,
            (None, None) => false,
            _ => true,
        };
        if different {
            changed.insert(asset_id.clone());
        }
    }
    changed.into_iter().collect()
}

fn changed_keys<K: Ord + Clone, V: PartialEq>(
    before: &BTreeMap<K, V>,
    after: &BTreeMap<K, V>,
) -> Vec<K> {
    let mut changed = Vec::new();
    let mut remaining = after.iter().peekable();
    for (key, value) in before {
        while let Some((added, _)) = remaining.next_if(|(next, _)| *next < key) {
            changed.push(added.clone());
        }
        let current = remaining.next_if(|(next, _)| *next == key);
        if current.is_none_or(|(_, new)| new != value) {
            changed.push(key.clone());
        }
    }
    changed.extend(remaining.map(|(key, _)| key.clone()));
    changed
}

fn diff_tracks_and_clips(before: &Project, after: &Project) -> (Vec<TrackId>, Vec<ClipId>) {
    let mut changed_tracks = BTreeSet::new();
    let mut track_ids = BTreeSet::new();
    for track in &before.timeline.tracks {
        track_ids.insert(track.id.clone());
    }
    for track in &after.timeline.tracks {
        track_ids.insert(track.id.clone());
    }
    for track_id in track_ids {
        let old = before.find_track(&track_id);
        let new = after.find_track(&track_id);
        let changed = match (old, new) {
            (Some((old_index, old_track)), Some((new_index, new_track))) => {
                old_index != new_index || !track_meta_equal(old_track, new_track)
            }
            _ => true,
        };
        if changed {
            changed_tracks.insert(track_id);
        }
    }

    let before_clips = clip_contexts(before);
    let after_clips = clip_contexts(after);
    (
        changed_tracks.into_iter().collect(),
        changed_keys(&before_clips, &after_clips),
    )
}

fn track_meta_equal(old: &Track, new: &Track) -> bool {
    old.kind == new.kind
        && old.name == new.name
        && old.gain_db == new.gain_db
        && old.color == new.color
        && old.mute == new.mute
        && old.solo == new.solo
        && old.locked == new.locked
        && old.hidden == new.hidden
        && old.audio_effects == new.audio_effects
        && old.ducking == new.ducking
        && old.transitions == new.transitions
        && old
            .clips
            .iter()
            .map(|clip| &clip.id)
            .eq(new.clips.iter().map(|clip| &clip.id))
}

fn clip_contexts(project: &Project) -> BTreeMap<ClipId, (TrackId, &Clip)> {
    let mut map = BTreeMap::new();
    for timeline in project.timelines() {
        for track in &timeline.tracks {
            for clip in &track.clips {
                map.insert(clip.id.clone(), (track.id.clone(), clip.as_ref()));
            }
        }
    }
    map
}

fn diff_effects(before: &Project, after: &Project) -> Vec<EffectId> {
    let before_effects = effect_map(before);
    let after_effects = effect_map(after);
    changed_keys(&before_effects, &after_effects)
}

fn effect_map(project: &Project) -> BTreeMap<EffectId, (&ClipId, usize, &crate::effects::Effect)> {
    let mut map = BTreeMap::new();
    for timeline in project.timelines() {
        for track in &timeline.tracks {
            for clip in &track.clips {
                for (index, effect) in clip.effects.iter().enumerate() {
                    map.insert(effect.id.clone(), (&clip.id, index, effect));
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::changed_keys;
    use std::collections::BTreeMap;

    #[test]
    fn changed_keys_merges_additions_removals_and_edits_in_order() {
        let before = BTreeMap::from([(2, 10), (4, 20), (5, 30), (7, 40)]);
        let after = BTreeMap::from([(1, 0), (2, 10), (3, 15), (5, 31), (8, 50)]);

        let changes = changed_keys(&before, &after);

        assert_eq!(changes, [1, 3, 4, 5, 7, 8]);
        assert!(changed_keys(&before, &before).is_empty());
    }
}
