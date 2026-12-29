//! Browser event handling and source-monitor placement operations.

use crate::LeftTab;
use crate::app::App;
use crate::app::Message;
use crate::app::browser::DragPayload;
use crate::app::browser::Event;
use crate::app::browser::ProgramTransition;
use crate::app::import_contract;
use crate::app::importing;
use crate::app::transport_end_us;
use iced::Task;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetStatus, Clip, EditCommand, EditSource, LinkGroupId, Project,
    RippleScope, TimeUs, Track, TrackId, TrackKind, Transaction,
};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

fn collect_media_stats(
    project: &Project,
    dir: Option<&std::path::Path>,
) -> std::collections::BTreeMap<AssetId, (u64, i64)> {
    project
        .assets
        .values()
        .filter_map(|asset| {
            let path = super::list::asset_path(asset, dir);
            let metadata = std::fs::metadata(path).ok()?;
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_secs() as i64);
            Some((asset.id.clone(), (metadata.len(), mtime)))
        })
        .collect()
}

impl App {
    pub(super) fn media_stats_task(&mut self) -> Task<Message> {
        let generation = self.browser.reset_media_stats_generation();
        let snapshot = Arc::clone(&self.snapshot);
        let dir = self.project_dir.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    collect_media_stats(snapshot.project(), dir.as_deref())
                })
                .await
                .ok()
            },
            move |stats| Message::Browser(Event::MediaStats(generation, stats.unwrap_or_default())),
        )
    }
}

fn prepared_asset(p: import_contract::PreparedImport, id: AssetId) -> Option<Asset> {
    if let import_contract::PreparedImport::Media {
        kind,
        metadata,
        relative_path,
        fallback_absolute_path,
        ..
    } = p
    {
        Some(Asset {
            id,
            kind,
            metadata,
            relative_path,
            fallback_absolute_path,
            status: AssetStatus::Online,
        })
    } else {
        None
    }
}

fn ripple_affected_tracks(
    project: &Project,
    target: &TrackId,
    start: TimeUs,
    scope: RippleScope,
) -> BTreeSet<TrackId> {
    let mut affected = BTreeSet::new();
    affected.insert(target.clone());
    match scope {
        RippleScope::TrackOnly => {}
        RippleScope::AllUnlockedTracks => {
            for track in &project.timeline.tracks {
                if !track.locked {
                    affected.insert(track.id.clone());
                }
            }
        }
        RippleScope::LinkedTracks => {
            let target_groups: BTreeSet<LinkGroupId> = project
                .timeline
                .tracks
                .iter()
                .find(|track| &track.id == target)
                .into_iter()
                .flat_map(|track| &track.clips)
                .filter(|clip| clip.timeline_end() > start)
                .filter_map(|clip| clip.link_group.clone())
                .collect();
            if !target_groups.is_empty() {
                for track in &project.timeline.tracks {
                    if &track.id == target || track.locked {
                        continue;
                    }
                    if track.clips.iter().any(|clip| {
                        clip.link_group
                            .as_ref()
                            .is_some_and(|group| target_groups.contains(group))
                            && (clip.timeline_end() > start || clip.timeline_start >= start)
                    }) {
                        affected.insert(track.id.clone());
                    }
                }
            }
        }
    }
    affected
}

impl App {
    pub(crate) fn browse_home(&mut self) -> Task<Message> {
        self.browser_event(Event::Browse(
            std::env::home_dir().unwrap_or_else(|| PathBuf::from(".")),
        ))
    }
    pub(crate) fn browser_event(&mut self, e: Event) -> Task<Message> {
        use Event::*;
        let allow_enter = self.layout.active_left_tab == LeftTab::Explorer
            && self.active_menu.is_none()
            && self.unsaved_prompt.is_none()
            && self.project_settings.is_none()
            && self.export_modal.is_none()
            && self.media_menu.is_none()
            && self.bin_rename.is_none()
            && self.rename.is_none()
            && self.rename_focus.is_none()
            && !self.show_welcome;
        let e = match self.browser.handle_event(e) {
            Ok(task) => return task,
            Err(event) => event,
        };
        match e {
            Favorite => {
                if self
                    .browser
                    .toggle_favorite_dir(&mut self.layout.explorer_favorites)
                {
                    self.schedule_layout_save();
                }
            }
            OpenSelection if allow_enter => {
                if let Some(path) = self.browser.selected_path() {
                    return self.browser_event(Open(path));
                }
            }
            Columns(n) => {
                self.layout.grid_columns = n.clamp(2, 5);
                self.schedule_layout_save();
                return Task::none();
            }
            Jump(i) => {
                self.reset_scrub();
                match self.engine.jump_to_history(i) {
                    Ok(_) => {
                        self.action_error = None;
                        let snapshot = self.engine.snapshot();
                        self.sync_after_engine_change(&snapshot);
                        self.record_autosave_op(
                            kerframe_core::JournalOp::JumpToHistory { index: i },
                            &snapshot,
                        );
                    }
                    Err(err) => self.record_action_error(err.to_string()),
                }
            }
            Open(path) => {
                let n = self.browser.begin_import_open(path.clone());
                let dir = self.project_dir.clone();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            importing::prepare_import(&path, dir.as_deref())
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|v| v)
                    },
                    move |r| Message::Browser(Prepared(n, Box::new(r))),
                );
            }
            Prepared(n, result) if self.browser.accepts_import_open(n) => match *result {
                Ok(p) => {
                    if let Some(mut asset) = prepared_asset(p, self.engine.fresh_asset_id("source"))
                    {
                        if let Some(existing) = self
                            .snapshot
                            .project()
                            .assets
                            .values()
                            .find(|a| a.fallback_absolute_path == asset.fallback_absolute_path)
                        {
                            asset = existing.as_ref().clone();
                        }
                        self.open_source(asset);
                    } else {
                        self.record_action_error("Select a media file".into());
                    }
                }
                Err(err) => self.record_action_error(err),
            },
            Program(on) => match self
                .browser
                .program_transition(on, self.transport.playhead_us())
            {
                ProgramTransition::Enter => {
                    if self.active_interactive_edit().is_some_and(|edit| {
                        edit.kind == crate::preview_control::InteractiveEditKind::Gizmo
                    }) {
                        self.preview_controller.cancel_interactions(true);
                    }
                    self.enter_source_monitor()
                }
                ProgramTransition::Leave => self.restore_program_monitor(),
                ProgramTransition::None => {}
            },
            Seek(t) => {
                if let Some(pos) = self.browser.seek_source(t, self.transport.is_playing()) {
                    if self.transport.is_playing() {
                        self.transport.pause();
                    }
                    self.preview_controller.programmatic_seek(pos);
                }
            }
            SeekRelease => {
                if let Some(resume) = self.browser.release_source_scrub() {
                    self.preview_controller.finish_scrub_exact();
                    if resume {
                        self.reset_scrub();
                        self.preview_controller.toggle_playback();
                        self.browser.wake_cards_workers();
                    }
                }
            }
            CancelScrub => {
                if self.browser.cancel_source_scrub() {
                    self.preview_controller.finish_scrub_exact();
                }
            }
            StepSource(delta) => {
                if let Some(pos) = self
                    .browser
                    .step_source(delta, self.transport.playhead_us())
                {
                    self.transport.pause();
                    self.preview_controller.seek_exact(pos);
                }
            }
            Scope => self.browser.cycle_source_scope(),
            Place(insert) => self.place_source(insert),
            Drop(payload, destination) => match payload {
                DragPayload::Path(path) => return self.drop_at(path, destination),
                DragPayload::Asset(asset_id) => {
                    return self.drop_existing_asset(asset_id, destination);
                }
            },
            MediaView(_) | MediaSort(_) => return self.media_stats_task(),
            _ => {}
        }
        Task::none()
    }

    pub(crate) fn open_source(&mut self, asset: Asset) {
        let playhead = self.transport.playhead_us();
        match self.browser.open_source(
            asset,
            self.snapshot.project().canvas.clone(),
            self.project_dir.as_deref(),
            playhead,
        ) {
            Ok(()) => {
                self.transport.pause();
                self.enter_source_monitor();
            }
            Err(e) => self.record_action_error(e.to_string()),
        }
    }

    pub(crate) fn enter_source_monitor(&mut self) {
        let Some((snapshot, pos, len)) = self.browser.prepare_source_monitor() else {
            return;
        };
        self.transport.pause();
        self.transport.update_project(Arc::clone(&snapshot));
        self.transport.update_end_us(len);
        self.preview_controller.on_project_changed(snapshot);
        self.transport.seek(pos);
        self.preview_controller.seek_exact(pos);
    }

    pub(crate) fn restore_program_monitor(&mut self) {
        self.transport.pause();
        let playhead = self
            .browser
            .finish_program_monitor(self.transport.playhead_us());
        self.transport.update_project(Arc::clone(&self.snapshot));
        self.transport
            .update_end_us(transport_end_us(self.snapshot.project()));
        self.preview_controller
            .on_project_changed(Arc::clone(&self.snapshot));
        self.transport.seek(playhead);
        self.preview_controller.seek_exact(playhead);
    }

    fn place_source(&mut self, insert: bool) {
        let placement = match self.browser.placement(self.transport.playhead_us()) {
            Ok(Some(placement)) => placement,
            Ok(None) => return,
            Err(message) => {
                self.record_action_error(message.into());
                return;
            }
        };
        let mut commands = Vec::new();
        let project = self.snapshot.project();
        let mut asset = placement.asset.clone();
        if let Some(existing) = project.assets.values().find(|a| {
            a.kind == asset.kind
                && ((!asset.fallback_absolute_path.is_empty()
                    && a.fallback_absolute_path == asset.fallback_absolute_path)
                    || (a.id == asset.id && a.relative_path == asset.relative_path))
        }) {
            let (relative_path, fallback_absolute_path) =
                import_contract::merge_existing_asset_paths(
                    &existing.relative_path,
                    &existing.fallback_absolute_path,
                    &asset.relative_path,
                    &asset.fallback_absolute_path,
                );
            if existing.metadata != asset.metadata
                || existing.relative_path != relative_path
                || existing.fallback_absolute_path != fallback_absolute_path
                || existing.status != AssetStatus::Online
            {
                commands.push(EditCommand::RelinkAsset {
                    asset_id: existing.id.clone(),
                    relative_path,
                    fallback_absolute_path,
                    metadata: asset.metadata.clone(),
                });
            }
            asset.id = existing.id.clone();
        } else {
            asset.id = self.engine.fresh_asset_id("source");
            commands.push(EditCommand::AddAsset {
                asset: asset.clone(),
            });
        }
        let start = placement.timeline_start;
        let duration = (placement.end - placement.start).max(1);
        let source_in = if asset.kind.is_static() {
            0
        } else {
            placement.start
        };
        let has_visual = asset.kind.is_visual();
        let audio_streams: Vec<u32> = if matches!(asset.kind, AssetKind::Video | AssetKind::Audio) {
            if asset.metadata.audio_streams.is_empty() {
                if asset.kind == AssetKind::Audio {
                    vec![0]
                } else {
                    Vec::new()
                }
            } else {
                asset
                    .metadata
                    .audio_streams
                    .iter()
                    .map(|stream| stream.stream_index)
                    .collect()
            }
        } else {
            Vec::new()
        };
        let first_audio_stream = audio_streams.first().copied();
        let clip_count = usize::from(has_visual) + audio_streams.len();
        let link_group: Option<LinkGroupId> =
            (clip_count > 1).then(|| self.engine.fresh_link_group_id("source"));
        let mut used_track_ids: Vec<TrackId> = Vec::new();
        let mut first_insert = true;
        let mut ripple_affected: Option<BTreeSet<TrackId>> = None;
        if has_visual {
            let track_id = project
                .timeline
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Video && !t.locked)
                .map(|t| t.id.clone())
                .unwrap_or_else(|| {
                    let id = self.engine.fresh_track_id("source_video");
                    commands.push(EditCommand::AddTrack {
                        track: Track::new(id.clone(), TrackKind::Video, "Source"),
                    });
                    id
                });
            used_track_ids.push(track_id.clone());
            let mut clip = Clip::new_media(
                self.engine.fresh_clip_id("source"),
                asset.id.clone(),
                start,
                source_in,
                duration,
            );
            if let Some(stream_index) = first_audio_stream {
                clip.audio.stream_index = stream_index;
            }
            clip.link_group = link_group.clone();
            commands.push(if insert {
                if first_insert {
                    first_insert = false;
                    ripple_affected = Some(ripple_affected_tracks(
                        project,
                        &track_id,
                        start,
                        placement.scope,
                    ));
                    EditCommand::InsertClip {
                        track_id,
                        clip: Box::new(clip),
                        ripple_scope: placement.scope,
                    }
                } else {
                    let already_rippled = ripple_affected
                        .as_ref()
                        .is_some_and(|set| set.contains(&track_id));
                    if placement.scope == RippleScope::AllUnlockedTracks
                        || (placement.scope == RippleScope::LinkedTracks && already_rippled)
                    {
                        EditCommand::OverwriteClip {
                            track_id,
                            clip: Box::new(clip),
                        }
                    } else {
                        EditCommand::InsertClip {
                            track_id,
                            clip: Box::new(clip),
                            ripple_scope: RippleScope::TrackOnly,
                        }
                    }
                }
            } else {
                EditCommand::OverwriteClip {
                    track_id,
                    clip: Box::new(clip),
                }
            });
        }
        for stream_index in audio_streams {
            let track_id = project
                .timeline
                .tracks
                .iter()
                .find(|t| {
                    t.kind == TrackKind::Audio && !t.locked && !used_track_ids.contains(&t.id)
                })
                .map(|t| t.id.clone())
                .unwrap_or_else(|| {
                    let id = self
                        .engine
                        .fresh_track_id(&format!("source_audio_{stream_index}"));
                    commands.push(EditCommand::AddTrack {
                        track: Track::new(id.clone(), TrackKind::Audio, "Source Audio"),
                    });
                    id
                });
            used_track_ids.push(track_id.clone());
            let mut clip = Clip::new_media(
                self.engine
                    .fresh_clip_id(&format!("source_audio_{stream_index}")),
                asset.id.clone(),
                start,
                source_in,
                duration,
            );
            clip.audio.stream_index = stream_index;
            clip.link_group = link_group.clone();
            commands.push(if insert {
                if first_insert {
                    first_insert = false;
                    ripple_affected = Some(ripple_affected_tracks(
                        project,
                        &track_id,
                        start,
                        placement.scope,
                    ));
                    EditCommand::InsertClip {
                        track_id,
                        clip: Box::new(clip),
                        ripple_scope: placement.scope,
                    }
                } else {
                    let already_rippled = ripple_affected
                        .as_ref()
                        .is_some_and(|set| set.contains(&track_id));
                    if placement.scope == RippleScope::AllUnlockedTracks
                        || (placement.scope == RippleScope::LinkedTracks && already_rippled)
                    {
                        EditCommand::OverwriteClip {
                            track_id,
                            clip: Box::new(clip),
                        }
                    } else {
                        EditCommand::InsertClip {
                            track_id,
                            clip: Box::new(clip),
                            ripple_scope: RippleScope::TrackOnly,
                        }
                    }
                }
            } else {
                EditCommand::OverwriteClip {
                    track_id,
                    clip: Box::new(clip),
                }
            });
        }
        if commands.iter().all(|command| {
            !matches!(
                command,
                EditCommand::InsertClip { .. } | EditCommand::OverwriteClip { .. }
            )
        }) {
            self.record_action_error("Selected asset has no compatible stream".into());
            return;
        }
        if self
            .apply_transaction(Transaction::new(
                if insert { "Insert" } else { "Overwrite" },
                EditSource::Human,
                commands,
            ))
            .is_ok()
        {
            self.browser.clear_selection();
            self.restore_program_monitor();
        }
    }
}
