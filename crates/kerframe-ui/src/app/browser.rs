pub(super) mod cards;
mod directory;
pub(super) mod list;
mod monitor;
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
#[cfg(test)]
pub(crate) use monitor::{
    PlayerTag, SourceButtonsTag, SourceControlsTag, SourceScrubberTag, SourceTimecodeTag, Tagged,
    TimelineAreaTag,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    Timeline(TimeUs, Option<TrackId>),
    Pool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
    Table,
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
    Hidden,
    Options,
    FavoritesBar,
    ExplorerView(ViewMode),
    MediaView(ViewMode),
    Sort(usize),
    MediaSort(usize),
    MediaStats(u64, BTreeMap<AssetId, (u64, i64)>),
    SortedStats(u64, Arc<DirSnapshot>),
    Select(PathBuf),
    OpenSelection,
    Info(PathBuf, Box<Option<kerframe_core::AssetMetadata>>),
    Favorite,
    Filter(&'static str),
    Search(String),
    Columns(u8),
    Jump(usize),
    Open(PathBuf),
    Prepared(u64, Box<Result<importing::PreparedImport, String>>),
    Program(bool),
    Seek(i64),
    SeekRelease,
    CancelScrub,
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
    hidden: bool,
    pub options: bool,
    hide_favorites: bool,
    pub explorer_view: ViewMode,
    pub media_view: ViewMode,
    sort: usize,
    reverse: bool,
    stats_loaded: bool,
    pub media_sort: usize,
    pub media_reverse: bool,
    pub media_stats: BTreeMap<AssetId, (u64, i64)>,
    pub media_stats_revision: u64,
    pub media_stats_generation: u64,
    generation: Arc<AtomicU64>,
    error: Option<String>,
    pub selected: Option<PathBuf>,
    pub info: Option<kerframe_core::AssetMetadata>,
    filter: Option<&'static str>,
    listing: u64,
    scroll_epoch: u64,
    filter_revision: u64,

    pub search: String,
    pub open: u64,
    pub source: Option<Source>,
    pub active: bool,
    pub program_playhead: TimeUs,
    pub source_scrubbing: Arc<AtomicBool>,
    pub resume_after_scrub: bool,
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
            hidden: false,
            options: false,
            hide_favorites: false,
            explorer_view: ViewMode::List,
            media_view: ViewMode::List,
            sort: 0,
            reverse: false,
            stats_loaded: false,
            media_sort: 0,
            media_reverse: false,
            media_stats: BTreeMap::new(),
            media_stats_revision: 0,
            media_stats_generation: 0,
            generation: Arc::new(AtomicU64::new(0)),
            error: None,
            selected: None,
            info: None,
            filter: None,
            listing: 0,
            scroll_epoch: 0,
            filter_revision: 0,

            search: String::new(),
            open: 0,
            source: None,
            active: false,
            program_playhead: 0,
            source_scrubbing: Arc::new(AtomicBool::new(false)),
            resume_after_scrub: false,
            selected_bin: None,
            cards: Arc::new(CardsService::new()),
            drag: Arc::default(),
            media_cache: RefCell::new(media_panel::MediaListCache::default()),
        }
    }
}

pub(super) struct Source {
    peaks: Arc<ArcSwapOption<kerframe_media::PeaksLevel>>,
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
    pub(super) fn reset_media_stats(&mut self) {
        self.media_stats.clear();
        self.media_stats_revision = self.media_stats_revision.wrapping_add(1);
        self.media_stats_generation = self.media_stats_generation.wrapping_add(1).max(1);
    }

    fn sort_label(&self, i: usize, label: &str) -> String {
        if self.sort == i {
            format!("{label} {}", if self.reverse { "▼" } else { "▲" })
        } else {
            label.to_owned()
        }
    }

    pub fn watcher(&self) -> Subscription<Message> {
        if self.dir.as_os_str().is_empty() {
            Subscription::none()
        } else {
            Subscription::run_with(self.dir.clone(), |path| directory::watch(path))
        }
    }

    fn filter_entries(&mut self) {
        self.filter_revision = self.filter_revision.wrapping_add(1);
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
            if (self.hidden || !self.dir_snapshot.name(index).starts_with('.'))
                && kind_ok
                && self.dir_snapshot.matches_search(index, &query)
                && let Ok(index_u32) = u32::try_from(index)
            {
                indices.push(index_u32);
            }
            index += 1;
        }
        let d = &self.dir_snapshot;
        if self.sort != 0 || self.reverse {
            indices.sort_unstable_by(|&a, &b| {
                let (a, b) = (a as usize, b as usize);
                d.is_folder(b).cmp(&d.is_folder(a)).then_with(|| {
                    let order = match self.sort {
                        1 => d.stats(a).0.cmp(&d.stats(b).0),
                        2 => d.kind(a).label().cmp(d.kind(b).label()),
                        3 => d.stats(a).1.cmp(&d.stats(b).1),
                        _ => a.cmp(&b),
                    }
                    .then(a.cmp(&b));
                    if self.reverse { order.reverse() } else { order }
                })
            });
        }
        self.indices = indices.into();
    }

    fn sort_stats(&self) -> Task<Message> {
        let n = self.listing;
        let snapshot = Arc::clone(&self.dir_snapshot);
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || Arc::new(snapshot.with_stats()))
                    .await
                    .ok()
            },
            move |result| {
                Message::Browser(Event::SortedStats(
                    n,
                    result.unwrap_or_else(DirSnapshot::empty),
                ))
            },
        )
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
            self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
            self.dir = path.clone();

            self.selected = None;
            self.info = None;
            self.open = self.open.wrapping_add(1);
            self.query.clear();
            self.stats_loaded = false;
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
            self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
            self.dir = path.clone();

            self.dir_snapshot = DirSnapshot::empty();
            self.indices = Arc::default();
            self.selected = None;
            self.info = None;
            self.open = self.open.wrapping_add(1);
            self.query.clear();
            self.stats_loaded = false;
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
        if !matches!(
            e,
            Options
                | CardsReady
                | Info(..)
                | Listed(..)
                | Columns(..)
                | SortedStats(..)
                | MediaStats(..)
        ) {
            b.options = false;
        }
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
                    if matches!(b.sort, 1 | 3) && !b.stats_loaded {
                        return b.sort_stats();
                    }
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
            Options => b.options = !b.options,
            FavoritesBar => b.hide_favorites = !b.hide_favorites,
            Hidden => {
                b.hidden = !b.hidden;
                b.filter_entries();
            }
            ExplorerView(view) => {
                if b.explorer_view != view {
                    b.scroll_epoch = b.scroll_epoch.wrapping_add(1);
                    b.explorer_view = view;
                    b.filter_entries();
                }
            }
            MediaView(view) => {
                b.media_view = view;
                if view == ViewMode::Table && b.media_sort == 1 {
                    return self.media_stats_task();
                }
            }
            MediaSort(i) => {
                b.media_reverse = b.media_sort == i && !b.media_reverse;
                b.media_sort = i;
                if i == 1 {
                    return self.media_stats_task();
                }
            }
            MediaStats(generation, stats) if generation == b.media_stats_generation => {
                b.media_stats = stats;
                b.media_stats_revision = b.media_stats_revision.wrapping_add(1);
            }
            Sort(i) => {
                b.reverse = b.sort == i && !b.reverse;
                b.sort = i;
                if matches!(i, 1 | 3) && !b.stats_loaded {
                    return b.sort_stats();
                }
                b.filter_entries();
            }
            SortedStats(n, files) if n == b.listing && files.dir == b.dir => {
                b.dir_snapshot = files;
                b.stats_loaded = true;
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
                        self.sync_after_engine_change(&self.engine.snapshot())
                    }
                    Err(err) => self.record_action_error(err.to_string()),
                }
            }
            Open(path) => {
                b.selected = Some(path.clone());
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
                    let scrubbing = b.source_scrubbing.load(Ordering::Acquire);
                    if !scrubbing {
                        b.resume_after_scrub = self.transport.is_playing();
                    }
                    src.pos = t.clamp(0, src.len.saturating_sub(1).max(0));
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
                    let resume = std::mem::take(&mut b.resume_after_scrub)
                        && b.source
                            .as_ref()
                            .is_some_and(|src| src.pos < src.last_frame());
                    if resume {
                        self.reset_scrub();
                        self.preview_controller.toggle_playback();
                        self.browser.cards.wake_workers();
                    }
                }
            }
            CancelScrub => {
                if b.source.is_some() {
                    b.source_scrubbing.store(false, Ordering::Release);
                    b.resume_after_scrub = false;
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
                        .clamp(0, src.len.saturating_sub(1).max(0));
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
                if src.still() {
                    self.browser.cards.inspect(
                        list::asset_path(&src.asset, self.project_dir.as_deref()),
                        false,
                    );
                }
                if src.asset.kind == AssetKind::Audio {
                    let peaks = Arc::clone(&src.peaks);
                    let cards = Arc::clone(&self.browser.cards);
                    let request = kerframe_media::PeaksLevelRequest {
                        asset: src.asset.clone(),
                        project_dir: self.project_dir.clone(),
                        cache_dir: None,
                        stream_index: src
                            .asset
                            .metadata
                            .audio_streams
                            .first()
                            .map_or(0, |v| v.stream_index),
                        step_ms: 10,
                        level: kerframe_media::select_peaks_level_for_span(10, 0, src.len, 280),
                    };
                    let _ = kerframe_media::spawn_peaks_level_generation(request, move |result| {
                        if let Ok(level) = result {
                            peaks.store(Some(Arc::new(level)));
                            cards.wake_view();
                        }
                    });
                }
                self.browser.source = Some(src);
                self.browser.active = true;
                self.browser
                    .source_scrubbing
                    .store(false, Ordering::Release);
                self.browser.resume_after_scrub = false;
                self.enter_source_monitor();
            }
            Err(e) => self.record_action_error(e.to_string()),
        }
    }

    pub(super) fn enter_source_monitor(&mut self) {
        let Some(src) = &mut self.browser.source else {
            return;
        };
        let snapshot = Arc::clone(&src.snapshot);
        let pos = src.pos.clamp(0, src.len.saturating_sub(1).max(0));
        src.pos = pos;
        let len = src.len;
        self.browser.resume_after_scrub = false;
        self.transport.pause();
        self.transport.update_project(Arc::clone(&snapshot));
        self.transport.update_end_us(len);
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
        self.browser.resume_after_scrub = false;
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
        let btn = |label: &'static str, tip: &'static str, event| -> Element<'a, Message> {
            self.icon_tooltip(
                self.compact_button(label, false, Message::Browser(event)),
                tip,
            )
        };
        let scope_label = match src.scope {
            RippleScope::TrackOnly => "Track",
            RippleScope::LinkedTracks => "Linked",
            RippleScope::AllUnlockedTracks => "All",
        };
        let scope = self.icon_tooltip(
            self.compact_button(scope_label, false, Message::Browser(Event::Scope)),
            format!("Ripple scope: {scope_label}"),
        );
        let insert = btn("Insert", "Insert into timeline", Event::Place(true));
        let overwrite = btn("Overwrite", "Overwrite on timeline", Event::Place(false));
        if src.still() {
            let a = &src.asset;
            let path = list::asset_path(a, self.project_dir.as_deref());
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_uppercase();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            use std::fmt::Write as _;
            let mut summary = format!("{}×{} · {ext}", a.metadata.width, a.metadata.height);
            if let Some((bytes, mtime)) = self.browser.cards.details(&path).and_then(|d| d.stats) {
                let _ = write!(summary, " · {}", list::file_size(bytes));
                if mtime != 0 {
                    let _ = write!(summary, " · {}", list::date(mtime));
                }
            }
            let info = column![
                ElidedText::new(
                    name,
                    style::FONT_CONTROL * s,
                    fonts::GEIST,
                    self.tokens.ui.text_primary.to_iced()
                ),
                ElidedText::new(
                    summary,
                    style::FONT_HUD * s,
                    fonts::GEIST_MONO,
                    self.tokens.ui.text_secondary.to_iced()
                )
            ]
            .width(Fill);
            let tokens = self.tokens.clone();
            return container(
                row![info, scope, insert, overwrite]
                    .spacing(3. * s)
                    .align_y(Alignment::Center),
            )
            .width(Fill)
            .height(Length::Shrink)
            .padding([5.0 * s, 8.0 * s])
            .clip(true)
            .style(move |_| panel_container(&tokens))
            .into();
        }
        let tokens = self.tokens.clone();
        let scrubber = Element::new(monitor::SourceScrubber(self, src));
        let timecode = Element::new(monitor::SourceTimecode(self, src));
        #[cfg(test)]
        let scrubber: Element<'a, Message> =
            Element::new(Tagged::<SourceScrubberTag>::new(scrubber));
        #[cfg(test)]
        let timecode: Element<'a, Message> =
            Element::new(Tagged::<SourceTimecodeTag>::new(timecode));
        let playing = self.transport.is_playing();
        let buttons = row![
            btn("◀|", "Previous frame", Event::StepSource(-1)),
            self.compact_button(
                if playing { "Pause" } else { "Play" },
                playing,
                Message::TogglePlayback
            ),
            btn("|▶", "Next frame", Event::StepSource(1)),
            self.icon_tooltip(
                self.compact_button("I", false, Message::Action(Action::In)),
                "Set In point (I)"
            ),
            self.icon_tooltip(
                self.compact_button("O", false, Message::Action(Action::Out)),
                "Set Out point (O)"
            ),
            scope,
            insert,
            overwrite
        ]
        .spacing(3.0 * s)
        .align_y(Alignment::Center);
        #[cfg(test)]
        let buttons: Element<'a, Message> = Element::new(Tagged::<SourceButtonsTag>::new(buttons));
        container(
            column![scrubber, timecode, buttons]
                .spacing(4.0 * s)
                .width(Fill),
        )
        .width(Fill)
        .height(Length::Shrink)
        .padding([5.0 * s, 8.0 * s])
        .clip(true)
        .style(move |_| panel_container(&tokens))
        .into()
    }
    pub(super) fn density(&self) -> Element<'_, Message> {
        let n = self.layout.grid_columns.clamp(2, 5);
        row![
            self.icon_tooltip(
                self.compact_button("−", false, Message::Browser(Event::Columns(n - 1))),
                "Fewer columns"
            ),
            text(n.to_string()).size(style::FONT_HUD * self.tokens.ui_scale),
            self.icon_tooltip(
                self.compact_button("+", false, Message::Browser(Event::Columns(n + 1))),
                "More columns"
            )
        ]
        .align_y(Alignment::Center)
        .into()
    }
    pub(super) fn list_tools<'a>(&'a self, query: &'a str, media: bool) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let view = if media {
            self.browser.media_view
        } else {
            self.browser.explorer_view
        };
        let edit = move |value| {
            Message::Browser(if media {
                Event::Search(value)
            } else {
                Event::Query(value)
            })
        };
        let input = iced::widget::text_input("Search", query)
            .padding(iced::Padding {
                top: 3. * s,
                bottom: 3. * s,
                left: 5. * s,
                right: if query.is_empty() { 5. * s } else { 22. * s },
            })
            .size(style::FONT_CONTROL * s)
            .on_input(edit)
            .style(move |_, status| {
                let mut field = style::input_text(&self.tokens, false);
                field.border.color = if matches!(
                    status,
                    iced::widget::text_input::Status::Hovered
                        | iced::widget::text_input::Status::Focused { .. }
                ) {
                    ui.border_strong
                } else {
                    ui.border_subtle
                }
                .to_iced();
                field
            });
        let mut search = iced::widget::stack![input].width(Fill);
        if !query.is_empty() {
            search = search.push(
                container(self.icon_tooltip(
                    self.compact_button("×", false, edit(String::new())),
                    "Clear search",
                ))
                .align_right(Fill),
            );
        }
        let mut tools = row![search].spacing(2. * s).align_y(Alignment::Center);
        if !media {
            tools = tools.push(
                iced::widget::pick_list(
                    ["All", "Video", "Audio", "Images", "LUTs", "Subtitles"],
                    Some(self.browser.filter.unwrap_or("All")),
                    |f| Message::Browser(Event::Filter(f)),
                )
                .width(74. * s)
                .padding(3. * s)
                .text_size(style::FONT_HUD * s)
                .style(move |_, status| {
                    style::pick_list_style(
                        &self.tokens,
                        matches!(status, iced::widget::pick_list::Status::Hovered),
                    )
                })
                .menu_style(move |_| iced::overlay::menu::Style {
                    background: ui.bg_panel.to_iced().into(),
                    border: style::pick_list_style(&self.tokens, false).border,
                    text_color: ui.text_primary.to_iced(),
                    selected_text_color: ui.text_primary.to_iced(),
                    selected_background: ui.bg_hover.to_iced().into(),
                    shadow: Default::default(),
                }),
            );
        }
        for (glyph, mode, label) in [
            (list::ViewIcon::List, ViewMode::List, "List view"),
            (list::ViewIcon::Grid, ViewMode::Grid, "Grid view"),
            (list::ViewIcon::Table, ViewMode::Table, "Table view"),
        ] {
            let active = view == mode;
            let control = button(
                canvas(list::ViewGlyph(&self.tokens, glyph))
                    .width(22. * s)
                    .height(22. * s),
            )
            .padding(0)
            .width(22. * s)
            .height(22. * s)
            .on_press(Message::Browser(if media {
                Event::MediaView(mode)
            } else {
                Event::ExplorerView(mode)
            }))
            .style(move |_, status| style::button_segment(&self.tokens, active, status));
            tools = tools.push(self.icon_tooltip(control, label));
        }
        if !media {
            let options = button(
                canvas(list::ViewGlyph(&self.tokens, list::ViewIcon::Options))
                    .width(22. * s)
                    .height(22. * s),
            )
            .padding(0)
            .on_press(Message::Browser(Event::Options))
            .style(move |_, status| {
                style::button_segment(&self.tokens, self.browser.options, status)
            });
            tools = tools.push(self.icon_tooltip(options, "View & sort options"));
        } else if view == ViewMode::Grid {
            tools = tools.push(self.density());
        }
        tools.height(24. * s).into()
    }
    pub(super) fn list_rule(&self) -> Element<'_, Message> {
        container(space::horizontal())
            .height(self.tokens.metrics.border_width)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }
    pub(super) fn explorer(&self) -> Element<'_, Message> {
        let b = &self.browser;
        let s = self.tokens.ui_scale;
        let favorites = &self.layout.explorer_favorites;
        let h = style::COMPACT_HEIGHT * s;
        let btn = |label, tip, event| -> Element<'_, Message> {
            let control = button(text(label).size(style::FONT_CONTROL * s).center())
                .width(h)
                .height(h)
                .padding(0)
                .on_press(Message::Browser(event))
                .style(|_, status| button_ghost(&self.tokens, status));
            self.icon_tooltip(control, tip)
        };
        let mut crumbs =
            row![btn("…", "Computer & Drives", Event::Browse(PathBuf::new()))].spacing(4. * s);
        let parts = b.dir.ancestors().take(2).collect::<Vec<_>>();
        for path in parts.into_iter().rev() {
            let name = path.file_name().map_or_else(
                || {
                    if path.as_os_str().is_empty() {
                        "Computer".into()
                    } else {
                        path.display().to_string()
                    }
                },
                |n| n.to_string_lossy().into_owned(),
            );
            let label = if name.chars().count() > 13 {
                format!("{}…", name.chars().take(12).collect::<String>())
            } else {
                name
            };
            let color = if path == b.dir {
                self.tokens.ui.text_primary
            } else {
                self.tokens.ui.text_secondary
            };
            crumbs = crumbs
                .push(text("›").color(self.tokens.ui.text_muted.to_iced()))
                .push(
                    button(text(label).size(style::FONT_HUD * s).color(color.to_iced()))
                        .padding([0., 3. * s])
                        .on_press(Message::Browser(Event::Browse(path.into())))
                        .style(|_, status| button_ghost(&self.tokens, status)),
                );
        }
        let path = container(crumbs.align_y(Alignment::Center))
            .padding([0., 5. * s])
            .width(Fill)
            .center_y(h)
            .clip(true)
            .style(|_| style::segmented_item(&self.tokens, false));
        let nav = row![
            btn("‹", "Back", Event::Back(false)),
            btn("›", "Forward", Event::Back(true)),
            btn(
                "↑",
                "Parent folder",
                Event::Browse(b.dir.parent().unwrap_or(Path::new("")).into())
            ),
            path,
            btn(
                if favorites.contains(&b.dir) {
                    "★"
                } else {
                    "☆"
                },
                "Toggle favorite",
                Event::Favorite
            )
        ]
        .height(24. * s)
        .spacing(2. * s)
        .align_y(Alignment::Center);
        let mut body = column![nav, self.list_tools(&b.query, false), self.list_rule()];
        if !favorites.is_empty() && !b.hide_favorites {
            let mut chips = row![].spacing(2. * s);
            for path in favorites {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                chips = chips.push(self.owned_compact_button(
                    format!("★ {name}"),
                    false,
                    Message::Browser(Event::Browse(path.clone())),
                ));
            }
            body = body
                .push(
                    iced::widget::scrollable(chips)
                        .direction(iced::widget::scrollable::Direction::Horizontal(
                            Default::default(),
                        ))
                        .height(h),
                )
                .push(self.list_rule());
        }
        if b.error.is_some() || b.indices.is_empty() {
            let denied = b
                .error
                .as_ref()
                .is_some_and(|e| e.contains("permitted") || e.contains("denied"));
            let (title, hint) = if denied {
                ("Access denied", "Check folder permissions and try again.")
            } else if b.error.is_some() {
                ("Cannot open folder", "Check the location and try again.")
            } else if !b.query.is_empty() || b.filter.is_some_and(|f| f != "All") {
                ("No matches", "Try another search or filter.")
            } else {
                ("Folder is empty", "Choose another folder.")
            };
            body = body.push(
                container(
                    column![
                        canvas(list::EmptyIcon(&self.tokens, denied))
                            .width(36. * s)
                            .height(36. * s),
                        text(title).size(14. * s),
                        text(hint).size(style::FONT_HUD * s),
                        row![
                            self.compact_button(
                                "Go Back",
                                false,
                                Message::Browser(Event::Back(false))
                            ),
                            self.compact_button(
                                "Retry",
                                false,
                                Message::Browser(Event::Refresh(b.dir.clone()))
                            )
                        ]
                    ]
                    .spacing(6. * s)
                    .align_x(Alignment::Center),
                )
                .center(Fill),
            );
        } else {
            if b.explorer_view == ViewMode::Table {
                let mut header = row![];
                for (i, label) in ["Name", "Size", "Type", "Modified"].into_iter().enumerate() {
                    header = header.push(
                        button(
                            text(b.sort_label(i, label)).size(10. * s).color(
                                if b.sort == i {
                                    self.tokens.ui.text_primary
                                } else {
                                    self.tokens.ui.text_muted
                                }
                                .to_iced(),
                            ),
                        )
                        .padding(2.)
                        .width(Length::FillPortion([35, 19, 17, 29][i]))
                        .style(|_, status| button_ghost(&self.tokens, status))
                        .on_press(Message::Browser(Event::Sort(i))),
                    );
                }
                body = body.push(header);
            }

            {
                let columns = if b.explorer_view == ViewMode::Grid {
                    self.layout.grid_columns.clamp(2, 5) as usize
                } else {
                    1
                };
                let model = ExplorerListModel {
                    cards: &b.cards,
                    snapshot: &b.dir_snapshot,
                    indices: &b.indices,
                    selected_index: b
                        .selected
                        .as_deref()
                        .and_then(|path| b.dir_snapshot.index_of_path(path)),
                    expanded: b.expanded,
                    epoch: b.scroll_epoch,
                    content_revision: b.filter_revision,
                    tokens: &self.tokens,
                    view: b.explorer_view,
                    columns,
                    row_height: 30. * s,
                };
                let widget = CardListWidget::new(
                    model,
                    Arc::clone(&b.cards),
                    Arc::clone(&self.snapshot),
                    self.project_dir.clone(),
                    Arc::clone(&b.drag),
                );
                body = body.push(widget);
            }
        }
        let panel = container(body.height(Fill).width(Fill).spacing(2. * s))
            .padding([6. * s, 8. * s])
            .height(Fill)
            .width(Fill);
        let layers = iced::widget::stack![panel];
        if !b.options {
            return layers.into();
        }
        let item = |label: String, active: bool, event| {
            button(
                text(label)
                    .size(style::FONT_CONTROL * s)
                    .align_y(Alignment::Center)
                    .height(h),
            )
            .width(Fill)
            .padding([0., 6. * s])
            .on_press(Message::Browser(event))
            .style(move |_, status| {
                if active {
                    style::selected(&self.tokens, status)
                } else {
                    button_ghost(&self.tokens, status)
                }
            })
        };
        let mut options = column![
            item("Show hidden".into(), b.hidden, Event::Hidden),
            item("Group sequences".into(), !b.expanded, Event::Sequences),
            item("Favorites".into(), !b.hide_favorites, Event::FavoritesBar),
            self.list_rule()
        ];
        for (i, label) in [
            "Sort by name",
            "Sort by size",
            "Sort by type",
            "Sort by modified",
        ]
        .into_iter()
        .enumerate()
        {
            options = options.push(item(b.sort_label(i, label), b.sort == i, Event::Sort(i)));
        }
        options = options.push(self.list_rule()).push(
            row![
                text("Columns").size(style::FONT_HUD * s),
                space::horizontal(),
                self.density()
            ]
            .padding([2. * s, 6. * s])
            .width(Fill)
            .align_y(Alignment::Center),
        );
        let menu = container(options)
            .padding(5. * s)
            .width(158. * s)
            .style(|_| style::segmented_item(&self.tokens, false));
        layers
            .push(
                iced::widget::mouse_area(space::horizontal().height(Fill))
                    .on_press(Message::Browser(Event::Options)),
            )
            .push(
                container(iced::widget::opaque(menu))
                    .padding([58. * s, 8. * s])
                    .align_right(Fill),
            )
            .into()
    }
}

impl Source {
    pub(super) fn still(&self) -> bool {
        self.asset.kind == AssetKind::Image
    }
    pub(super) fn last_frame(&self) -> i64 {
        (self.len
            - if self.asset.kind.is_visual() {
                self.snapshot
                    .project()
                    .canvas
                    .fps
                    .frame_to_us_round(1)
                    .max(1)
            } else {
                1
            })
        .max(0)
    }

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
            peaks: Arc::default(),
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
        let cursor = iced::mouse::Cursor::Available(iced::Point::new(20.0, 140.0));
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
        let revision = b.filter_revision;
        b.filter_entries();
        assert_ne!(revision, b.filter_revision);
        assert_eq!(b.indices.len(), 2);
        assert!(list(temp.path(), &b.generation, b.listing + 1).is_err());
        Ok(())
    }

    #[test]
    fn grid_hit_testing_and_thumbnails_follow_column_count()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::list::CardListModel;
        let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let temp = tempfile::tempdir()?;
        for i in 0..7 {
            std::fs::write(temp.path().join(format!("v{i}.mp4")), [])?;
        }
        let mut b = Browser::default();
        let files = list(temp.path(), &b.generation, b.listing)?;
        b.apply_snapshot(temp.path().into(), files, false);
        for columns in 2..=5 {
            let model = ExplorerListModel {
                cards: &b.cards,
                snapshot: &b.dir_snapshot,
                indices: &b.indices,
                selected_index: None,
                expanded: false,
                epoch: 1,
                content_revision: 1,
                tokens: &app.tokens,
                view: ViewMode::Grid,
                columns,
                row_height: 100.,
            };
            assert_eq!(model.row_count(), 7_usize.div_ceil(columns));
            for width in [230., 480.] {
                let (col, _) = model
                    .cell_at(0, width - 1., width)
                    .ok_or("missing last cell")?;
                assert_eq!(col, columns - 1);
                let rect = model.thumb_rect(0, col, width).ok_or("missing thumbnail")?;
                assert!((rect.width * 9. - rect.height * 16.).abs() < 0.001);
                assert!(rect.x + rect.width <= width);
            }
        }
        Ok(())
    }
    #[test]
    fn table_shows_direction_only_for_active_column() {
        let mut browser = Browser::default();
        assert_eq!(browser.sort_label(0, "Name"), "Name ▲");
        assert_eq!(browser.sort_label(1, "Size"), "Size");
        browser.reverse = true;
        assert_eq!(browser.sort_label(0, "Name"), "Name ▼");
    }
    #[test]
    fn folders_first_in_both_directions() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir(temp.path().join("z"))?;
        std::fs::write(temp.path().join("a"), [])?;
        let mut b = Browser::default();
        let files = list(temp.path(), &b.generation, b.listing)?;
        b.apply_snapshot(temp.path().into(), files, false);
        for sort in 0..4 {
            for reverse in [true, false] {
                b.sort = sort;
                b.reverse = reverse;
                b.filter_entries();
                assert!(b.dir_snapshot.is_folder(b.indices[0] as usize));
            }
        }
        Ok(())
    }
    #[test]
    fn hidden_entries_and_size_sort_use_snapshot_stats() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        for (name, size) in [(".hidden", 2), ("large", 8), ("small", 1)] {
            std::fs::write(temp.path().join(name), vec![0; size])?;
        }
        let mut b = Browser::default();
        let files = list(temp.path(), &b.generation, b.listing)?;
        b.apply_snapshot(temp.path().into(), files, false);
        assert_eq!(b.indices.len(), 2);
        b.dir_snapshot = Arc::new(b.dir_snapshot.with_stats());
        b.sort = 1;
        b.hidden = true;
        b.filter_entries();
        assert_eq!(
            b.indices
                .iter()
                .map(|&i| b.dir_snapshot.stats(i as usize).0)
                .collect::<Vec<_>>(),
            [1, 2, 8]
        );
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
    fn square_source_uses_its_own_canvas_for_preview() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings {
            width: 1280,
            height: 720,
            ..Default::default()
        }))?;
        app.preview_controller.set_viewport_size(1280, 720);
        for kind in [AssetKind::Video, AssetKind::Image] {
            app.open_source(Asset::new(
                "square".into(),
                kind,
                "square.png",
                "/tmp/square.png",
                AssetMetadata {
                    width: 540,
                    height: 540,
                    duration_us: 2_000_000,
                    ..Default::default()
                },
            ));
            let req = app.preview_controller.current_request();
            assert_eq!((req.viewport_width, req.viewport_height), (720, 720));
            app.restore_program_monitor();
            let req = app.preview_controller.current_request();
            assert_eq!((req.viewport_width, req.viewport_height), (1280, 720));
        }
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
        let _ = app.update(Message::TogglePlayback);
        let _ = app.update(Message::StepFrame(1));
        assert!(!app.transport.is_playing());
        assert_eq!(app.transport.playhead_us(), 0);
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
        app.browser.source.as_mut().ok_or("source")?.pos = 14_212_000;
        app.enter_source_monitor();
        assert_eq!(app.transport.playhead_us(), 1_999_999);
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

    #[test]
    fn source_place_across_transition_runs_repair_cascade_atomically()
    -> Result<(), Box<dyn std::error::Error>> {
        use kerframe_core::{
            AssetId, ClipId, Transition, TransitionAlignment, TransitionId, TransitionKind,
            TransitionParams,
        };

        let transition = |id: &str, left: &str, right: &str| Transition {
            id: TransitionId::from(id),
            left_clip_id: ClipId::from(left),
            right_clip_id: ClipId::from(right),
            kind: TransitionKind::CrossDissolve,
            duration_us: 200_000,
            alignment: TransitionAlignment::Center,
            params: TransitionParams::CrossDissolve,
        };
        let project = || {
            let mut project = Project::new(CanvasSettings::default());
            project.insert_asset(Asset::new(
                "v1".into(),
                AssetKind::Video,
                "v1.mp4",
                "/tmp/v1.mp4",
                AssetMetadata {
                    duration_us: 5_000_000,
                    width: 640,
                    height: 360,
                    ..Default::default()
                },
            ));
            let mut main = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
            main.push_clip(Clip::new_media(
                ClipId::from("a"),
                AssetId::from("v1"),
                0,
                0,
                1_000_000,
            ));
            main.push_clip(Clip::new_media(
                ClipId::from("b"),
                AssetId::from("v1"),
                1_000_000,
                1_000_000,
                1_000_000,
            ));
            main.transitions.push(transition("ab", "a", "b"));
            project.push_track(main);
            let mut other = Track::new(TrackId::from("v2"), TrackKind::Video, "V2");
            other.push_clip(Clip::new_media(
                ClipId::from("c"),
                AssetId::from("v1"),
                0,
                0,
                1_000_000,
            ));
            other.push_clip(Clip::new_media(
                ClipId::from("d"),
                AssetId::from("v1"),
                1_000_000,
                1_000_000,
                1_000_000,
            ));
            other.transitions.push(transition("cd", "c", "d"));
            project.push_track(other);
            project
        };
        let source = Asset::new(
            "source".into(),
            AssetKind::Video,
            "source.mp4",
            "/tmp/source.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        for insert in [false, true] {
            let mut app = test_app_with_project(project())?;
            app.transport.seek(500_000);
            app.open_source(source.clone());
            let _ = app.browser_event(Seek(700_000));
            let _ = app.update(Message::Action(Action::Out));
            let _ = app.browser_event(Place(insert));
            assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
            assert!(app.action_error.is_none(), "{:?}", app.action_error);
            let project = app.snapshot.project();
            project.validate()?;
            let main = project
                .find_track(&TrackId::from("v1"))
                .ok_or("missing main track")?
                .1;
            assert!(
                main.transitions.is_empty(),
                "transition touching the placed interval must be removed by the cascade"
            );
            let placed = main
                .clips
                .iter()
                .find(|clip| clip.asset_id() == Some(&AssetId::from("source")))
                .ok_or("missing placed source clip")?;
            assert_eq!((placed.timeline_start, placed.duration), (500_000, 700_000));
            for pair in main.clips.windows(2) {
                assert!(
                    pair[0].timeline_end() <= pair[1].timeline_start,
                    "clips overlap after source placement"
                );
            }
            let other = project
                .find_track(&TrackId::from("v2"))
                .ok_or("missing other track")?
                .1;
            assert_eq!(other.transitions.len(), 1);
            assert_eq!(other.transitions[0].id, TransitionId::from("cd"));

            app.undo()?;
            assert_eq!(app.snapshot.revision(), 2);
            let project = app.snapshot.project();
            let main = project
                .find_track(&TrackId::from("v1"))
                .ok_or("missing main track after undo")?
                .1;
            assert_eq!(main.transitions.len(), 1);
            assert_eq!(main.transitions[0].id, TransitionId::from("ab"));
            assert_eq!(main.clips.len(), 2);
        }
        Ok(())
    }

    #[test]
    fn source_seek_release_resumes_playback_only_when_it_was_playing()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let asset = Asset::new(
            "source".into(),
            AssetKind::Video,
            "clip.mp4",
            "/tmp/clip-source-resume.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        app.open_source(asset);
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport.is_playing());
        let _ = app.browser_event(Seek(500_000));
        assert!(!app.transport.is_playing(), "press pauses during scrub");
        assert!(app.browser.resume_after_scrub);
        let _ = app.browser_event(Seek(900_000));
        let _ = app.browser_event(SeekRelease);
        assert!(app.transport.is_playing(), "release resumes playback");
        assert!(!app.browser.resume_after_scrub);

        let _ = app.update(Message::TogglePlayback);
        assert!(!app.transport.is_playing());
        let _ = app.browser_event(Seek(300_000));
        assert!(!app.browser.resume_after_scrub);
        assert!(!app.transport.is_playing());
        let _ = app.browser_event(SeekRelease);
        assert!(!app.transport.is_playing(), "paused source stays paused");
        assert!(!app.browser.resume_after_scrub);
        Ok(())
    }

    #[test]
    fn cancel_scrub_clears_source_scrubbing_without_resuming_playback()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let asset = Asset::new(
            "source".into(),
            AssetKind::Video,
            "clip.mp4",
            "/tmp/clip-source-cancel.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        );
        app.open_source(asset);
        let _ = app.update(Message::TogglePlayback);
        assert!(app.transport.is_playing());
        let _ = app.browser_event(Seek(400_000));
        assert!(app.browser.source_scrubbing.load(Ordering::Acquire));
        assert!(app.browser.resume_after_scrub);
        let _ = app.browser_event(CancelScrub);
        assert!(!app.browser.source_scrubbing.load(Ordering::Acquire));
        assert!(!app.browser.resume_after_scrub);
        assert!(!app.transport.is_playing());
        Ok(())
    }

    #[test]
    fn columns_keep_options_open_while_menus_and_modal_close_them()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        app.browser.options = true;
        let _ = app.browser_event(Columns(4));
        assert!(app.browser.options);
        assert_eq!(app.layout.grid_columns, 4);

        app.browser.options = true;
        let _ = app.update(Message::TopMenu(TopMenu::File));
        assert!(!app.browser.options, "opening File closes the options menu");

        app.browser.options = true;
        let _ = app.update(Message::Menu(iced::Point::ORIGIN, None, None, 0));
        assert!(!app.browser.options, "context menu closes the options menu");

        app.browser.options = true;
        let _ = app.update(Message::MediaMenu(
            iced::Point::ORIGIN,
            MediaMenuTarget::Empty,
        ));
        assert!(!app.browser.options, "media menu closes the options menu");

        app.browser.options = true;
        let _ = app.update(Message::OpenProjectSettings);
        assert!(!app.browser.options, "modal closes the options menu");

        app.browser.options = true;
        let _ = app.update(Message::Action(Action::Close));
        assert!(!app.browser.options, "Escape closes the options menu");
        Ok(())
    }

    #[test]
    fn folders_never_open_explorer_tooltip_in_any_view_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::list::CardListModel;
        let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let temp = tempfile::tempdir()?;
        std::fs::create_dir(temp.path().join("folder"))?;
        std::fs::write(temp.path().join("clip.mp4"), [])?;
        let mut browser = Browser::default();
        let snapshot = list(temp.path(), &browser.generation, 0)?;
        browser.apply_snapshot(temp.path().into(), snapshot, false);
        let folder_position = browser
            .indices
            .iter()
            .position(|&index| browser.dir_snapshot.is_folder(index as usize))
            .ok_or("missing folder")?;
        let file_position = browser
            .indices
            .iter()
            .position(|&index| !browser.dir_snapshot.is_folder(index as usize))
            .ok_or("missing file")?;
        for view in [ViewMode::List, ViewMode::Grid, ViewMode::Table] {
            let columns = if view == ViewMode::Grid { 2 } else { 1 };
            let model = ExplorerListModel {
                cards: &browser.cards,
                snapshot: &browser.dir_snapshot,
                indices: &browser.indices,
                selected_index: None,
                expanded: false,
                epoch: 1,
                content_revision: 1,
                tokens: &app.tokens,
                view,
                columns,
                row_height: 30.,
            };
            assert!(
                !model.cell_inspectable(folder_position / columns, folder_position % columns),
                "{view:?}"
            );
            assert!(model.cell_inspectable(file_position / columns, file_position % columns));
        }
        Ok(())
    }
}
