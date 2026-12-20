pub(super) mod cards;
mod directory;
pub(super) mod list;
use super::*;
use cards::BrowserCardsService as CardsService;
pub(super) use cards::{BrowserCardsService, CardRef};
use directory::{DirSnapshot, EntryKind};
use iced::widget::column;
use kerframe_core::{
    Asset, AssetKind, AssetStatus, Clip, EditCommand, LinkGroupId, RippleScope, Track, TrackId,
    TrackKind, Transaction,
};
use list::{CardListWidget, DragSlot, ExplorerListModel};
pub(super) use list::{DragPayload, DropTarget};
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    Timeline(TimeUs, Option<TrackId>),
    Pool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Browse(PathBuf),
    Listed(u64, Result<Arc<DirSnapshot>, String>),
    Back(bool),
    Refresh(PathBuf),
    Invalidate(Vec<PathBuf>),
    Query(String),
    Sequences,
    Select(PathBuf),
    OpenSelection,
    Info(PathBuf, Box<Option<kerframe_core::AssetMetadata>>),
    Favorite,
    Filter(&'static str),
    Search(String),
    Grid(bool),
    Jump(usize),
    Open(PathBuf),
    Prepared(u64, Box<Result<importing::PreparedImport, String>>),
    Program(bool),
    Seek(i64),
    SeekRelease,
    StepSource(i64),
    Place(bool),
    Scope,
    Imported(
        u64,
        PathBuf,
        Destination,
        Box<Result<importing::PreparedImport, String>>,
    ),
    Drop(DragPayload, Destination),
    CardsReady,
    DragEnded,
}

pub(super) struct Browser {
    pub dir: PathBuf,
    pub dir_snapshot: Arc<DirSnapshot>,
    pub indices: Arc<[u32]>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    history_cache: Vec<(PathBuf, Arc<DirSnapshot>)>,
    query: String,
    expanded: bool,
    generation: Arc<AtomicU64>,
    error: Option<String>,
    pub selected: Option<PathBuf>,
    pub info: Option<kerframe_core::AssetMetadata>,
    filter: Option<&'static str>,
    listing: u64,
    dir_epoch: u64,
    pub search: String,
    pub grid: bool,
    pub open: u64,
    pub source: Option<Source>,
    pub active: bool,
    pub program_playhead: TimeUs,
    pub source_scrubbing: Arc<AtomicBool>,
    pub selected_bin: Option<MediaBinId>,
    pub cards: Arc<CardsService>,
    pub drag: DragSlot,
    pub media_cache: RefCell<media_panel::MediaListCache>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            dir_snapshot: DirSnapshot::empty(),
            indices: Arc::default(),
            back: Vec::new(),
            forward: Vec::new(),
            history_cache: Vec::new(),
            query: String::new(),
            expanded: false,
            generation: Arc::new(AtomicU64::new(0)),
            error: None,
            selected: None,
            info: None,
            filter: None,
            listing: 0,
            dir_epoch: 0,
            search: String::new(),
            grid: false,
            open: 0,
            source: None,
            active: false,
            program_playhead: 0,
            source_scrubbing: Arc::new(AtomicBool::new(false)),
            selected_bin: None,
            cards: Arc::new(CardsService::new()),
            drag: Arc::default(),
            media_cache: RefCell::new(media_panel::MediaListCache::default()),
        }
    }
}

pub(super) struct Source {
    asset: Asset,
    pub snapshot: Arc<ProjectSnapshot>,
    pub pos: i64,
    start: i64,
    end: i64,
    len: i64,
    scope: RippleScope,
}

fn prepared_asset(p: importing::PreparedImport, id: AssetId) -> Option<Asset> {
    if let importing::PreparedImport::Media {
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

impl Browser {
    pub fn watcher(&self) -> Subscription<Message> {
        if self.dir.as_os_str().is_empty() {
            Subscription::none()
        } else {
            Subscription::run_with(self.dir.clone(), |path| directory::watch(path))
        }
    }

    fn filter_entries(&mut self) {
        let query = if self.query.is_ascii() {
            self.query.to_ascii_lowercase()
        } else {
            self.query.to_lowercase()
        };
        let mut indices = Vec::new();
        let mut index = 0usize;
        while index < self.dir_snapshot.len() {
            if !self.expanded && self.dir_snapshot.is_sequence_continuation(index) {
                index += 1;
                continue;
            }
            let kind = self.dir_snapshot.kind(index);
            let kind_ok = kind == EntryKind::Folder
                || self
                    .filter
                    .is_none_or(|filter| filter == "All" || kind.label() == filter);
            if kind_ok
                && self.dir_snapshot.matches_search(index, &query)
                && let Ok(index_u32) = u32::try_from(index)
            {
                indices.push(index_u32);
            }
            index += 1;
        }
        self.indices = indices.into();
    }

    fn cache_snapshot(&mut self, path: PathBuf, snapshot: Arc<DirSnapshot>) {
        self.history_cache.retain(|(cached, _)| cached != &path);
        self.history_cache.insert(0, (path, snapshot));
        self.history_cache.truncate(12);
    }

    fn take_cached(&self, path: &Path) -> Option<Arc<DirSnapshot>> {
        self.history_cache
            .iter()
            .find(|(cached, _)| cached == path)
            .map(|(_, snapshot)| Arc::clone(snapshot))
    }

    fn apply_snapshot(&mut self, path: PathBuf, snapshot: Arc<DirSnapshot>, cache: bool) {
        if self.dir != path {
            self.dir = path.clone();
            self.dir_epoch = self.dir_epoch.wrapping_add(1).max(1);
            self.selected = None;
            self.info = None;
            self.open = self.open.wrapping_add(1);
            self.query.clear();
        }
        self.dir_snapshot = Arc::clone(&snapshot);
        self.error = None;
        self.filter_entries();
        if cache {
            self.cache_snapshot(path, snapshot);
        }
    }

    fn load(&mut self, path: PathBuf) -> Task<Message> {
        self.listing = self.listing.wrapping_add(1).max(1);
        let n = self.listing;
        let generation = Arc::clone(&self.generation);
        generation.store(n, Ordering::Relaxed);
        if self.dir != path {
            self.drag.store(None);
            self.dir = path.clone();
            self.dir_epoch = self.dir_epoch.wrapping_add(1).max(1);
            self.dir_snapshot = DirSnapshot::empty();
            self.indices = Arc::default();
            self.selected = None;
            self.info = None;
            self.open = self.open.wrapping_add(1);
            self.query.clear();
        }
        self.error = None;
        Task::perform(
            async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let scan_generation = Arc::clone(&generation);
                let spawned = std::thread::Builder::new()
                    .name("kerframe-explorer-scan".to_owned())
                    .spawn(move || {
                        let result = directory::scan_arc(path, scan_generation, n);
                        let _ = tx.send(result);
                    });
                if spawned.is_err() {
                    return Err("Directory scanner unavailable".to_owned());
                }
                match tokio::time::timeout(Duration::from_secs(5), rx).await {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err("Directory scanner stopped".to_owned()),
                    Err(_) => {
                        generation.fetch_add(1, Ordering::Relaxed);
                        Err("Directory timeout".to_owned())
                    }
                }
            },
            move |result| Message::Browser(Event::Listed(n, result)),
        )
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
    pub(super) fn browse_home(&mut self) -> Task<Message> {
        self.browser_event(Event::Browse(
            std::env::home_dir().unwrap_or_else(|| PathBuf::from(".")),
        ))
    }
    pub(super) fn browser_event(&mut self, e: Event) -> Task<Message> {
        use Event::*;
        let allow_enter = self.layout.active_left_tab == LeftTab::Explorer
            && self.active_menu.is_none()
            && self.unsaved_prompt.is_none()
            && self.project_settings.is_none()
            && self.export.is_none()
            && self.media_menu.is_none()
            && self.bin_rename.is_none()
            && self.rename.is_none()
            && self.rename_focus.is_none()
            && !self.show_welcome;
        let b = &mut self.browser;
        match e {
            Browse(path) => {
                if b.dir != path && !b.dir.as_os_str().is_empty() {
                    b.back.push(b.dir.clone());
                    if b.back.len() > 64 {
                        b.back.remove(0);
                    }
                    b.forward.clear();
                }
                if b.dir != path
                    && let Some(cached) = b.take_cached(&path)
                {
                    b.apply_snapshot(path.clone(), cached, false);
                    return b.load(path);
                }
                return b.load(path);
            }
            Invalidate(paths) => {
                b.cards.invalidate_paths(&paths);
            }
            Refresh(path) if path == b.dir => return b.load(path),
            Back(forward) => {
                let (from, to) = if forward {
                    (&mut b.forward, &mut b.back)
                } else {
                    (&mut b.back, &mut b.forward)
                };
                if let Some(path) = from.pop() {
                    if !b.dir.as_os_str().is_empty() {
                        to.push(b.dir.clone());
                    }
                    if let Some(cached) = b.take_cached(&path) {
                        b.apply_snapshot(path.clone(), cached, false);
                        return b.load(path);
                    }
                    return b.load(path);
                }
            }
            Listed(n, r) if n == b.listing => match r {
                Ok(files) => {
                    let path = b.dir.clone();
                    b.apply_snapshot(path, files, true);
                }
                Err(err) => b.error = Some(err),
            },
            Favorite if !b.dir.as_os_str().is_empty() => {
                let favorites = &mut self.layout.explorer_favorites;
                if let Some(i) = favorites.iter().position(|p| p == &b.dir) {
                    favorites.remove(i);
                } else {
                    favorites.push(b.dir.clone());
                }
                self.schedule_layout_save();
            }
            Select(path) => {
                b.open = b.open.wrapping_add(1);
                b.info = None;
                b.selected = Some(path.clone());
                if matches!(directory::category(&path), "Video" | "Audio" | "Images") {
                    let file = path.clone();
                    return Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                kerframe_media::probe_summary_by_path(&file)
                                    .ok()
                                    .map(|p| p.metadata)
                            })
                            .await
                            .ok()
                            .flatten()
                        },
                        move |info| Message::Browser(Info(path, Box::new(info))),
                    );
                }
            }
            Info(path, info) if b.selected.as_ref() == Some(&path) => b.info = *info,
            OpenSelection if allow_enter => {
                if let Some(path) = b.selected.clone() {
                    return self.browser_event(Open(path));
                }
            }
            Query(q) => {
                b.query = q;
                b.filter_entries();
            }
            Sequences => {
                b.expanded = !b.expanded;
                b.filter_entries();
            }
            Filter(f) => {
                b.filter = Some(f);
                b.filter_entries();
            }
            Search(q) => {
                b.drag.store(None);
                b.search = q;
            }
            Grid(grid) => b.grid = grid,
            Jump(i) => {
                self.reset_scrub();
                match self.engine.jump_to_history(i) {
                    Ok(_) => {
                        self.action_error = None;
                        self.sync_after_engine_change(&self.engine.snapshot())
                    }
                    Err(err) => self.record_action_error(err.to_string()),
                }
            }
            Open(path) => {
                b.open = b.open.wrapping_add(1);
                let n = b.open;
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
            Prepared(n, result) if n == b.open => match *result {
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
            Program(on) => {
                if on {
                    if !b.active && b.source.is_some() {
                        let program_playhead = self.transport.playhead_us();
                        b.program_playhead = program_playhead;
                        b.active = true;
                        b.source_scrubbing.store(false, Ordering::Release);
                        self.enter_source_monitor();
                    }
                } else if b.active {
                    self.restore_program_monitor();
                }
            }
            Seek(t) => {
                if let Some(src) = &mut b.source {
                    src.pos = t.clamp(0, src.len);
                    if self.transport.is_playing() {
                        self.transport.pause();
                    }
                    b.source_scrubbing.store(true, Ordering::Release);
                    self.preview_controller.programmatic_seek(src.pos);
                }
            }
            SeekRelease => {
                if b.source.is_some() {
                    b.source_scrubbing.store(false, Ordering::Release);
                    self.preview_controller.finish_scrub_exact();
                }
            }
            StepSource(delta) => {
                if let Some(src) = &mut b.source {
                    if b.active {
                        src.pos = self
                            .transport
                            .playhead_us()
                            .clamp(0, src.len.saturating_sub(1).max(0));
                    }
                    let project = src.snapshot.project();
                    let frame_us = project.canvas.fps.frame_to_us_round(1).max(1);
                    src.pos = src
                        .pos
                        .saturating_add(frame_us.saturating_mul(delta))
                        .clamp(0, src.len);
                    b.source_scrubbing.store(false, Ordering::Release);
                    self.transport.pause();
                    self.preview_controller.seek_exact(src.pos);
                }
            }
            Scope => {
                if let Some(src) = &mut b.source {
                    src.scope = match src.scope {
                        RippleScope::TrackOnly => RippleScope::LinkedTracks,
                        RippleScope::LinkedTracks => RippleScope::AllUnlockedTracks,
                        RippleScope::AllUnlockedTracks => RippleScope::TrackOnly,
                    };
                }
            }
            Place(insert) => self.place_source(insert),
            Imported(generation, path, at, result) => {
                return self.handle_import_finished(generation, path, *result, at);
            }
            Drop(payload, destination) => match payload {
                DragPayload::Path(path) => return self.drop_at(path, destination),
                DragPayload::Asset(asset_id) => {
                    return self.drop_existing_asset(asset_id, destination);
                }
            },
            CardsReady => {
                let _ = b.cards.process_ready_events();
            }
            DragEnded => {
                b.drag.store(None);
            }
            _ => {}
        }
        Task::none()
    }
    pub(super) fn open_source(&mut self, asset: Asset) {
        self.browser.open += 1;
        match Source::new(asset, self.snapshot.project().canvas.clone()) {
            Ok(src) => {
                if !self.browser.active {
                    self.browser.program_playhead = self.transport.playhead_us();
                }
                self.transport.pause();
                self.browser.source = Some(src);
                self.browser.active = true;
                self.browser
                    .source_scrubbing
                    .store(false, Ordering::Release);
                self.enter_source_monitor();
            }
            Err(e) => self.record_action_error(e.to_string()),
        }
    }

    pub(super) fn enter_source_monitor(&mut self) {
        let Some(src) = &self.browser.source else {
            return;
        };
        let snapshot = Arc::clone(&src.snapshot);
        let pos = src.pos;
        let len = src.len;
        self.transport.pause();
        self.transport.update_end_us(len);
        self.transport.update_project(Arc::clone(&snapshot));
        self.preview_controller.on_project_changed(snapshot);
        self.transport.seek(pos);
        self.preview_controller.seek_exact(pos);
    }

    pub(super) fn restore_program_monitor(&mut self) {
        self.transport.pause();
        if let Some(src) = &mut self.browser.source {
            src.pos = self
                .transport
                .playhead_us()
                .clamp(0, src.len.saturating_sub(1).max(0));
        }
        self.browser.active = false;
        self.browser
            .source_scrubbing
            .store(false, Ordering::Release);
        let playhead = self.browser.program_playhead;
        self.transport.update_project(Arc::clone(&self.snapshot));
        self.transport
            .update_end_us(transport_end_us(self.snapshot.project()));
        self.preview_controller
            .on_project_changed(Arc::clone(&self.snapshot));
        self.transport.seek(playhead);
        self.preview_controller.seek_exact(playhead);
    }
    fn place_source(&mut self, insert: bool) {
        let Some(src) = &self.browser.source else {
            return;
        };
        if src.end <= src.start {
            self.record_action_error("Out must follow In".into());
            return;
        }
        let mut commands = Vec::new();
        let project = self.snapshot.project();
        let mut asset = src.asset.clone();
        if let Some(existing) = project.assets.values().find(|a| {
            a.kind == asset.kind
                && ((!asset.fallback_absolute_path.is_empty()
                    && a.fallback_absolute_path == asset.fallback_absolute_path)
                    || (a.id == asset.id && a.relative_path == asset.relative_path))
        }) {
            asset.id = existing.id.clone();
        } else {
            asset.id = self.engine.fresh_asset_id("source");
            commands.push(EditCommand::AddAsset {
                asset: asset.clone(),
            });
        }
        let start = if self.browser.active {
            self.browser.program_playhead
        } else {
            self.transport.playhead_us()
        }
        .max(0);
        let duration = (src.end - src.start).max(1);
        let source_in = if asset.kind.is_static() { 0 } else { src.start };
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
            clip.link_group = link_group.clone();
            commands.push(if insert {
                if first_insert {
                    first_insert = false;
                    ripple_affected =
                        Some(ripple_affected_tracks(project, &track_id, start, src.scope));
                    EditCommand::InsertClip {
                        track_id,
                        clip: Box::new(clip),
                        ripple_scope: src.scope,
                    }
                } else {
                    let already_rippled = ripple_affected
                        .as_ref()
                        .is_some_and(|set| set.contains(&track_id));
                    if src.scope == RippleScope::AllUnlockedTracks
                        || (src.scope == RippleScope::LinkedTracks && already_rippled)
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
                    ripple_affected =
                        Some(ripple_affected_tracks(project, &track_id, start, src.scope));
                    EditCommand::InsertClip {
                        track_id,
                        clip: Box::new(clip),
                        ripple_scope: src.scope,
                    }
                } else {
                    let already_rippled = ripple_affected
                        .as_ref()
                        .is_some_and(|set| set.contains(&track_id));
                    if src.scope == RippleScope::AllUnlockedTracks
                        || (src.scope == RippleScope::LinkedTracks && already_rippled)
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
            self.browser.selected = None;
            self.browser.info = None;
            self.restore_program_monitor();
        }
    }
    pub(super) fn source_controls<'a>(&'a self, src: &'a Source) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let btn = |label, e| self.compact_button(label, false, Message::Browser(e));
        let frame_us = src
            .snapshot
            .project()
            .canvas
            .fps
            .frame_to_us_round(1)
            .max(1);
        let len = src.len.max(1);
        let live_pos = if self.transport.is_playing() {
            self.transport.playhead_us().clamp(0, len)
        } else {
            src.pos.clamp(0, len)
        };
        let slider = iced::widget::slider(0.0..=len as f64, live_pos as f64, move |value| {
            Message::Browser(Event::Seek(value.round() as i64))
        })
        .step(frame_us.max(1) as f64)
        .on_release(Message::Browser(Event::SeekRelease))
        .style(move |theme, status| style::slider_style(&self.tokens, theme, status));
        let playing = self.transport.is_playing();
        column![
            slider,
            row![
                btn("◀|", Event::StepSource(-1)),
                self.compact_button(
                    if playing { "Pause" } else { "Play" },
                    playing,
                    Message::TogglePlayback
                ),
                btn("|▶", Event::StepSource(1)),
                self.compact_button("I", false, Message::Action(Action::In)),
                self.compact_button("O", false, Message::Action(Action::Out)),
                text(format!(
                    "{:.3} • {:.3} – {:.3}",
                    live_pos as f64 / 1e6,
                    src.start as f64 / 1e6,
                    src.end as f64 / 1e6
                ))
                .font(fonts::GEIST_MONO)
                .size(style::FONT_HUD * s),
                btn(
                    match src.scope {
                        RippleScope::TrackOnly => "Track",
                        RippleScope::LinkedTracks => "Linked",
                        RippleScope::AllUnlockedTracks => "All",
                    },
                    Event::Scope
                ),
                btn("Insert", Event::Place(true)),
                btn("Overwrite", Event::Place(false))
            ]
            .spacing(3.0 * s)
            .align_y(Alignment::Center)
        ]
        .into()
    }
    pub(super) fn explorer(&self) -> Element<'_, Message> {
        let b = &self.browser;
        let s = self.tokens.ui_scale;
        let favorites = &self.layout.explorer_favorites;
        let btn = |name, event| self.compact_button(name, false, Message::Browser(event));
        let mut body = column![
            row![
                btn("‹", Event::Back(false)),
                btn("›", Event::Back(true)),
                btn(
                    "↑",
                    Event::Browse(b.dir.parent().unwrap_or(Path::new("")).into())
                ),
                self.compact_button(
                    "★",
                    favorites.contains(&b.dir),
                    Message::Browser(Event::Favorite)
                ),
                iced::widget::pick_list(
                    ["All", "Video", "Audio", "Images", "LUTs"],
                    Some(b.filter.unwrap_or("All")),
                    |f| Message::Browser(Event::Filter(f))
                )
                .text_size(style::FONT_CONTROL * s)
                .style(move |_theme, status| style::pick_list_style(
                    &self.tokens,
                    matches!(status, iced::widget::pick_list::Status::Hovered)
                ))
            ]
            .spacing(2.0 * s)
            .align_y(Alignment::Center),
            text(if b.dir.as_os_str().is_empty() {
                "Computer".into()
            } else {
                b.dir.display().to_string()
            })
            .size(style::FONT_HUD * s),
            row![
                iced::widget::text_input("Search", &b.query)
                    .on_input(|q| Message::Browser(Event::Query(q)))
                    .size(style::FONT_CONTROL * s)
                    .style(move |_, status| style::input_text(
                        &self.tokens,
                        matches!(status, iced::widget::text_input::Status::Focused { .. })
                    )),
                self.compact_button("Sequences", !b.expanded, Message::Browser(Event::Sequences))
            ]
            .spacing(2.0 * s)
            .align_y(Alignment::Center)
        ];
        if !favorites.is_empty() {
            let mut favorite_rows = column![].spacing(1.0 * s);
            for path in favorites {
                favorite_rows = favorite_rows.push(self.owned_compact_button(
                    format!("★ {}", path.display()),
                    false,
                    Message::Browser(Event::Browse(path.clone())),
                ));
            }
            let height = (favorites.len() as f32 * 23.0 * s)
                .min(92.0 * s)
                .max(23.0 * s);
            body = body.push(
                iced::widget::scrollable(favorite_rows)
                    .height(Length::Fixed(height))
                    .width(Fill),
            );
        }
        if let Some(err) = &b.error {
            body = body.push(text(err).color(self.tokens.ui.danger.to_iced()));
        }
        let model = ExplorerListModel {
            snapshot: &b.dir_snapshot,
            indices: &b.indices,
            selected_index: b
                .selected
                .as_deref()
                .and_then(|path| b.dir_snapshot.index_of_path(path)),
            expanded: b.expanded,
            epoch: b.dir_epoch,
            content_revision: b.listing,
            tokens: &self.tokens,
            row_height: 36.0 * s,
        };
        let widget = CardListWidget::new(
            model,
            Arc::clone(&b.cards),
            Arc::clone(&self.snapshot),
            self.project_dir.clone(),
            Arc::clone(&b.drag),
        );
        body = body.push(widget);
        container(body.height(Fill).width(Fill).spacing(3.0 * s))
            .height(Fill)
            .width(Fill)
            .into()
    }
}

impl Source {
    fn new(asset: Asset, mut canvas: CanvasSettings) -> Result<Self, CoreError> {
        let len = if asset.kind == AssetKind::Image {
            importing::STILL_IMPORT_DURATION_US
        } else {
            asset.metadata.duration_us.max(1)
        };
        let visual = asset.kind.is_visual();
        if visual {
            canvas.width = asset.metadata.width.clamp(2, 65534).next_multiple_of(2);
            canvas.height = asset.metadata.height.clamp(2, 65534).next_multiple_of(2);
            canvas.fps = asset.metadata.fps.unwrap_or(canvas.fps);
        }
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
        let mut engine = ProjectEngine::new(Project::new(canvas))?;
        let mut commands = vec![EditCommand::AddAsset {
            asset: asset.clone(),
        }];
        if visual {
            let track_id = engine.fresh_track_id("source");
            commands.push(EditCommand::AddTrack {
                track: Track::new(track_id.clone(), TrackKind::Video, "Source"),
            });
            commands.push(EditCommand::AddClip {
                track_id,
                clip: Box::new(Clip::new_media(
                    engine.fresh_clip_id("source"),
                    asset.id.clone(),
                    0,
                    0,
                    len,
                )),
            });
        }
        for stream_index in audio_streams {
            let track_id = engine.fresh_track_id(&format!("source_audio_{stream_index}"));
            let mut clip = Clip::new_media(
                engine.fresh_clip_id(&format!("source_audio_{stream_index}")),
                asset.id.clone(),
                0,
                0,
                len,
            );
            clip.audio.stream_index = stream_index;
            commands.push(EditCommand::AddTrack {
                track: Track::new(track_id.clone(), TrackKind::Audio, "Source Audio"),
            });
            commands.push(EditCommand::AddClip {
                track_id,
                clip: Box::new(clip),
            });
        }
        let snapshot = engine
            .apply(Transaction::new("Source", EditSource::Human, commands))?
            .snapshot;
        Ok(Self {
            asset,
            snapshot,
            len,
            pos: 0,
            start: 0,
            end: len,
            scope: RippleScope::TrackOnly,
        })
    }
    pub fn mark(&mut self, a: Action) {
        let pos = self.pos.clamp(0, self.len);
        if a == Action::In {
            self.start = pos;
            if self.start >= self.end {
                self.end = self.len;
                if self.start >= self.end {
                    self.start = self.end.saturating_sub(1).max(0);
                }
            }
        } else {
            self.end = pos;
            if self.end <= self.start {
                self.start = 0;
                if self.end <= 0 {
                    self.end = self.len.clamp(0, 1);
                }
            }
        }
    }
    pub fn len(&self) -> i64 {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::browser::Event::*;
    use crate::app::browser::directory::list;
    use crate::app::tests::test_app_with_project;
    use kerframe_core::AssetMetadata;

    #[test]
    #[ignore = "local filesystem layout benchmark"]
    fn explorer_large_directory() -> Result<(), Box<dyn std::error::Error>> {
        use crate::app::tests::{ensure_test_fonts, test_renderer};
        use iced::advanced::Shell;
        use iced::advanced::layout::{Layout, Limits};
        use iced::advanced::widget::Tree;
        ensure_test_fonts();
        let mut renderer = test_renderer()?;
        let temp = tempfile::tempdir()?;
        for i in 0..5000 {
            std::fs::write(temp.path().join(format!("OBS Recording {i}.mkv")), [])?;
        }
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let start = Instant::now();
        let snapshot = list(temp.path(), &app.browser.generation, 0)?;
        app.browser
            .apply_snapshot(temp.path().to_path_buf(), snapshot, false);
        let listing = start.elapsed();
        assert_eq!(app.browser.indices.len(), 5000);
        for row in 0..24usize {
            let index = app.browser.indices[row] as usize;
            app.browser.cards.seed_test_cover(&CardRef::File {
                path: app.browser.dir_snapshot.path(index),
                visual: true,
            });
        }
        let mut element = app.explorer();
        let mut tree = Tree::new(&element);
        let limits = Limits::new(iced::Size::ZERO, iced::Size::new(320., 720.));
        let start = Instant::now();
        let node = element
            .as_widget_mut()
            .layout(&mut tree, &renderer, &limits);
        let layout_time = start.elapsed();
        let bounds = node.bounds();
        let style = iced::advanced::renderer::Style::default();
        let mut clipboard = iced::advanced::clipboard::Null;
        let cursor = iced::mouse::Cursor::Available(iced::Point::new(20.0, 40.0));
        let mut times = Vec::new();
        for row in 0..101 {
            let start = Instant::now();
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                    delta: iced::mouse::ScrollDelta::Lines {
                        x: 0.0,
                        y: if row % 2 == 0 { -1.0 } else { 1.0 },
                    },
                }),
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard,
                &mut shell,
                &bounds,
            );
            let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &redraw,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard,
                &mut shell,
                &bounds,
            );
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &Theme::Dark,
                &style,
                Layout::new(&node),
                cursor,
                &bounds,
            );
            assert!(messages.is_empty());
            times.push(start.elapsed());
        }
        times.sort();
        // Settle the visible-card debounce, then measure static 360 Hz playback frames.
        let mut messages = Vec::new();
        for _ in 0..2 {
            messages.clear();
            let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(
                Instant::now() + Duration::from_secs(1),
            ));
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &redraw,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard,
                &mut shell,
                &bounds,
            );
        }
        let mut static_times = Vec::new();
        for _ in 0..360 {
            let start = Instant::now();
            let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &redraw,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard,
                &mut shell,
                &bounds,
            );
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &Theme::Dark,
                &style,
                Layout::new(&node),
                cursor,
                &bounds,
            );
            assert!(messages.is_empty());
            static_times.push(start.elapsed());
        }
        static_times.sort();
        eprintln!(
            "5000 entries {listing:?}, layout {layout_time:?}, scroll+redraw+draw median {:?}, p95 {:?}; static redraw+draw median {:?}, p95 {:?}",
            times[50], times[95], static_times[180], static_times[342]
        );
        Ok(())
    }

    #[test]
    fn listing_is_deferred_cancellable_and_naturally_sorted()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let mut b = Browser::default();
        let _task = b.load(temp.path().to_owned());
        assert!(b.dir_snapshot.len() == 0);
        for name in ["clip10.MP4", "clip2.mp4", "f001.png", "f002.png"] {
            std::fs::write(temp.path().join(name), [])?;
        }
        let files = list(temp.path(), &b.generation, b.listing)?;
        assert_eq!(files.name(0), "clip2.mp4");
        assert_eq!(files.kind(1), EntryKind::Video);
        assert_eq!(files.frames(2), 2);
        b.apply_snapshot(temp.path().to_path_buf(), files, false);
        assert_eq!(b.indices.len(), 3);
        b.query = "CLIP".into();
        b.filter_entries();
        assert_eq!(b.indices.len(), 2);
        assert!(list(temp.path(), &b.generation, b.listing + 1).is_err());
        Ok(())
    }

    #[test]
    fn select_asset_does_not_steal_program_monitor() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let asset_id = AssetId::from("a");
        let _ = app.update(Message::SelectAsset(asset_id.clone()));
        assert_eq!(app.asset_selection.as_ref(), Some(&asset_id));
        assert!(!app.browser.active);
        assert!(app.browser.source.is_none());
        Ok(())
    }

    #[test]
    fn source_image_insert_stays_static_and_video_audio_is_linked()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let image = Asset::new(
            "img".into(),
            AssetKind::Image,
            "still.png",
            "/tmp/still.png",
            AssetMetadata {
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        app.open_source(image);
        let _ = app.browser_event(Seek(1_000_000));
        let _ = app.update(Message::Action(Action::In));
        let _ = app.browser_event(Seek(3_000_000));
        let _ = app.update(Message::Action(Action::Out));
        let _ = app.browser_event(Place(true));
        assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
        let clip = &app.snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.source_in, 0);
        assert_eq!(clip.duration, 2_000_000);

        let mut second = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let video = Asset::new(
            "video".into(),
            AssetKind::Video,
            "clip.mp4",
            "/tmp/clip.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 1,
                    codec: "aac".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..Default::default()
            },
        );
        second.open_source(video);
        let _ = second.browser_event(Seek(1_000_000));
        let _ = second.update(Message::Action(Action::Out));
        let _ = second.browser_event(Place(true));
        assert_eq!(second.snapshot.revision(), 1, "{:?}", second.action_error);
        let tracks = &second.snapshot.project().timeline.tracks;
        let video_clip = tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
            .next()
            .ok_or("missing video clip")?;
        let audio_clip = tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .flat_map(|track| &track.clips)
            .next()
            .ok_or("missing linked audio clip")?;
        assert!(video_clip.asset_id().is_some());
        assert_eq!(video_clip.asset_id(), audio_clip.asset_id());
        assert_eq!(audio_clip.audio.stream_index, 1);
        assert!(video_clip.link_group.is_some());
        assert_eq!(video_clip.link_group, audio_clip.link_group);
        Ok(())
    }

    #[test]
    fn space_toggles_playback_and_enter_opens_explorer_selection() {
        use iced::keyboard::key::{Code, Physical};
        use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
        let event = |code: Code| {
            iced::Event::Keyboard(KeyEvent::KeyPressed {
                key: Key::Named(match code {
                    Code::Space => iced::keyboard::key::Named::Space,
                    _ => iced::keyboard::key::Named::Enter,
                }),
                modified_key: Key::Named(iced::keyboard::key::Named::Enter),
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers: Modifiers::empty(),
                text: None,
                repeat: false,
            })
        };
        assert_eq!(
            actions::shortcut(event(Code::Space)),
            Some(Message::TogglePlayback)
        );
        assert!(matches!(
            actions::shortcut(event(Code::Enter)),
            Some(Message::Browser(OpenSelection))
        ));
    }

    #[test]
    fn source_video_with_audio_adds_playable_audio_track_and_updates_transport_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let video = Asset::new(
            "video".into(),
            AssetKind::Video,
            "clip.mp4",
            "/tmp/clip.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 1,
                    codec: "aac".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..Default::default()
            },
        );
        app.open_source(video);
        let source = app.browser.source.as_ref().ok_or("missing source")?;
        let tracks = &source.snapshot.project().timeline.tracks;
        assert_eq!(tracks.len(), 2);
        assert!(
            tracks
                .iter()
                .any(|track| track.kind == TrackKind::Video && track.clips.len() == 1)
        );
        let audio = tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
            .ok_or("missing source audio track")?;
        assert_eq!(audio.clips.len(), 1);
        assert_eq!(audio.clips[0].audio.stream_index, 1);
        assert_eq!(app.transport.end_us(), 2_000_000);
        let _ = app.browser_event(Program(false));
        assert_eq!(
            app.transport.end_us(),
            transport_end_us(app.snapshot.project())
        );
        Ok(())
    }

    #[test]
    fn source_place_video_audio_for_all_ripple_scopes() -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{EditSource, Track, TrackKind, Transaction};
        for (scope_name, scope_clicks) in [("track", 0usize), ("linked", 1usize), ("all", 2usize)] {
            let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
            let old_asset = Asset::new(
                "old".into(),
                AssetKind::Video,
                "old.mp4",
                "/tmp/old.mp4",
                AssetMetadata {
                    duration_us: 4_000_000,
                    width: 640,
                    height: 360,
                    audio_streams: vec![kerframe_core::AudioStreamInfo {
                        stream_index: 1,
                        codec: "aac".to_owned(),
                        sample_rate: 48_000,
                        channels: 2,
                        language: None,
                    }],
                    ..Default::default()
                },
            );
            let mut old_v =
                Clip::new_media(ClipId::from("old_v"), AssetId::from("old"), 0, 0, 1_000_000);
            old_v.link_group = Some(LinkGroupId::from("g"));
            let mut old_a =
                Clip::new_media(ClipId::from("old_a"), AssetId::from("old"), 0, 0, 1_000_000);
            old_a.audio.stream_index = 1;
            old_a.link_group = Some(LinkGroupId::from("g"));
            app.apply_transaction(Transaction::new(
                "Setup",
                EditSource::Human,
                vec![
                    EditCommand::AddAsset { asset: old_asset },
                    EditCommand::AddTrack {
                        track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
                    },
                    EditCommand::AddTrack {
                        track: Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"),
                    },
                    EditCommand::AddClip {
                        track_id: TrackId::from("v1"),
                        clip: Box::new(old_v),
                    },
                    EditCommand::AddClip {
                        track_id: TrackId::from("a1"),
                        clip: Box::new(old_a),
                    },
                ],
            ))?;
            let video = Asset::new(
                "video".into(),
                AssetKind::Video,
                "clip.mp4",
                "/tmp/clip.mp4",
                AssetMetadata {
                    duration_us: 2_000_000,
                    width: 640,
                    height: 360,
                    audio_streams: vec![kerframe_core::AudioStreamInfo {
                        stream_index: 1,
                        codec: "aac".to_owned(),
                        sample_rate: 48_000,
                        channels: 2,
                        language: None,
                    }],
                    ..Default::default()
                },
            );
            app.transport.seek(750_000);
            app.open_source(video);
            let _ = app.browser_event(Seek(500_000));
            let _ = app.update(Message::Action(Action::Out));
            for _ in 0..scope_clicks {
                let _ = app.browser_event(Scope);
            }
            let _ = app.browser_event(Place(true));
            assert!(
                app.action_error.is_none(),
                "{scope_name}: {:?}",
                app.action_error
            );
            let tracks = &app.snapshot.project().timeline.tracks;
            let v1 = tracks
                .iter()
                .find(|track| track.id.as_str() == "v1")
                .ok_or("missing v1")?;
            let a1 = tracks
                .iter()
                .find(|track| track.id.as_str() == "a1")
                .ok_or("missing a1")?;
            assert_eq!(v1.clips.len(), 3, "{scope_name} v1 clips");
            assert_eq!(a1.clips.len(), 3, "{scope_name} a1 clips");
            let old_right_v = v1
                .clips
                .iter()
                .find(|clip| clip.id.as_str() != "old_v" && !clip.id.as_str().starts_with("source"))
                .ok_or("missing old right v")?;
            let old_right_a = a1
                .clips
                .iter()
                .find(|clip| clip.id.as_str() != "old_a" && !clip.id.as_str().starts_with("source"))
                .ok_or("missing old right a")?;
            assert_eq!(
                old_right_v.timeline_start, 1_250_000,
                "{scope_name} video right half shifted twice"
            );
            assert_eq!(
                old_right_a.timeline_start, 1_250_000,
                "{scope_name} audio right half shifted twice"
            );
            let new_v = v1
                .clips
                .iter()
                .find(|clip| clip.id.as_str().starts_with("source"))
                .ok_or("missing new v")?;
            let new_a = a1
                .clips
                .iter()
                .find(|clip| clip.id.as_str().starts_with("source"))
                .ok_or("missing new a")?;
            assert_eq!(new_v.timeline_start, 750_000);
            assert_eq!(new_a.timeline_start, 750_000);
            assert!(new_v.link_group.is_some(), "{scope_name} new group");
            assert_eq!(new_v.link_group, new_a.link_group, "{scope_name}");
            assert_ne!(new_v.link_group, old_right_v.link_group, "{scope_name}");
            assert_ne!(
                new_v.link_group.as_ref().map(LinkGroupId::as_str),
                Some("g"),
                "{scope_name}"
            );
            assert_eq!(
                old_right_v.link_group, old_right_a.link_group,
                "{scope_name}"
            );
            if matches!(scope_clicks, 1 | 2) {
                assert!(old_right_v.link_group.is_some(), "{scope_name} right group");
                assert_ne!(
                    old_right_v.link_group.as_ref().map(LinkGroupId::as_str),
                    Some("g")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn source_and_program_switch_at_same_playhead_keeps_snapshot_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let asset = Asset::new(
            "source".into(),
            AssetKind::Video,
            "a.mp4",
            "/tmp/a.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        app.transport.seek(0);
        app.open_source(asset);
        assert!(app.browser.active);
        let source_identity = app
            .browser
            .source
            .as_ref()
            .ok_or("missing source")?
            .snapshot
            .identity();
        let request = app.preview_controller.current_request();
        assert_eq!(request.snapshot.identity(), source_identity);
        assert_eq!(request.playhead_us, 0);
        let _ = app.browser_event(Program(false));
        assert!(!app.browser.active);
        let request = app.preview_controller.current_request();
        assert_eq!(request.snapshot.identity(), app.snapshot.identity());
        assert_eq!(request.playhead_us, 0);
        let _ = app.browser_event(Program(true));
        assert!(app.browser.active);
        let request = app.preview_controller.current_request();
        assert_eq!(request.snapshot.identity(), source_identity);
        assert_eq!(request.playhead_us, 0);
        Ok(())
    }

    #[test]
    fn cached_browse_revalidates_in_background_without_clearing_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        std::fs::create_dir(&first)?;
        std::fs::create_dir(&second)?;
        std::fs::write(first.join("a.mkv"), [])?;
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let snapshot = list(&first, &app.browser.generation, 0)?;
        app.browser.apply_snapshot(first.clone(), snapshot, true);
        app.browser.dir = second;
        let listing_before = app.browser.listing;
        let _ = app.browser_event(Browse(first.clone()));
        assert_eq!(app.browser.dir, first);
        assert_eq!(app.browser.indices.len(), 1);
        assert!(
            app.browser.listing > listing_before,
            "cached browse must schedule a background revalidation"
        );
        Ok(())
    }

    #[test]
    fn explorer_search_is_unicode_case_insensitive() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::write(temp.path().join("Запись OBS.mkv"), [])?;
        std::fs::write(temp.path().join("clip.mp4"), [])?;
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let snapshot = list(temp.path(), &app.browser.generation, 0)?;
        app.browser
            .apply_snapshot(temp.path().to_path_buf(), snapshot, false);
        app.browser.query = "запись".into();
        app.browser.filter_entries();
        assert_eq!(app.browser.indices.len(), 1);
        assert_eq!(
            app.browser
                .dir_snapshot
                .name(app.browser.indices[0] as usize),
            "Запись OBS.mkv"
        );
        Ok(())
    }

    #[test]
    fn source_marks_insert_overwrite_and_history_are_atomic()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::try_from_editor_options(
            EditorOptions {
                project: Project::new(CanvasSettings::default()),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: None,
            },
            Settings::default(),
            ThemeRegistry::builtin(),
        )?;
        let asset = Asset::new(
            "source".into(),
            AssetKind::Video,
            "a.mp4",
            "/tmp/a.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        app.open_source(asset);
        let _ = app.browser_event(Seek(200_000));
        let _ = app.update(Message::Action(Action::In));
        let _ = app.browser_event(Seek(900_000));
        let _ = app.update(Message::Action(Action::Out));
        assert_eq!(app.snapshot.revision(), 0);
        assert!(app.snapshot.project().assets.is_empty());
        let _ = app.browser_event(Place(true));
        assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
        let clip = &app.snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(
            (clip.timeline_start, clip.source_in, clip.duration),
            (0, 200_000, 700_000)
        );
        let _ = app.browser_event(Program(true));
        let _ = app.browser_event(Seek(600_000));
        let _ = app.update(Message::Action(Action::Out));
        let _ = app.browser_event(Place(false));
        assert_eq!(app.snapshot.revision(), 2, "{:?}", app.action_error);
        let clips = &app.snapshot.project().timeline.tracks[0].clips;
        assert_eq!(clips.len(), 2);
        assert!(
            clips
                .iter()
                .any(|clip| clip.timeline_start == 0 && clip.duration == 400_000),
            "overwrite must land on the saved program playhead"
        );
        for (index, count) in [(0, 1), (1, 2)] {
            let rev = app.snapshot.revision();
            let _ = app.browser_event(Jump(index));
            assert_eq!(app.snapshot.revision(), rev + 1);
            assert_eq!(app.snapshot.project().timeline.tracks[0].clips.len(), count);
        }
        let _ = app.browser_event(Jump(99));
        assert_eq!(app.snapshot.revision(), 4);
        assert!(app.action_error.is_some());
        app.undo()?;
        app.undo()?;
        assert!(app.snapshot.project().assets.is_empty());
        Ok(())
    }
}
