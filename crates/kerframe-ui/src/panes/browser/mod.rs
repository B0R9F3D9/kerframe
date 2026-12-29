#[cfg(feature = "bench")]
pub(crate) mod bench_support;

pub(crate) mod cards;
mod directory;
pub(crate) mod item_draw;
pub(crate) mod list;
pub(crate) mod media_model;
pub(crate) mod media_panel;
mod monitor;
mod ops;
mod view;
use crate::app::Action;
use crate::app::Message;
use cards::BrowserCardsService as CardsService;
pub(crate) use cards::{BrowserCardsService, CardRef};
use directory::{DirSnapshot, EntryKind};
use iced::{Subscription, Task};
use kerframe_core::{
    ArcSwapOption, AssetId, CanvasSettings, CoreError, EditSource, MediaBinId, Project,
    ProjectEngine, ProjectSnapshot, TimeUs,
};
use kerframe_core::{
    Asset, AssetKind, Clip, EditCommand, RippleScope, Track, TrackKind, Transaction,
};
use kerframe_session::importing as import_contract;
use list::{CardListWidget, DragSlot, ExplorerListModel};
pub(crate) use list::{DragPayload, DropTarget, TimelineDropTarget};
#[cfg(test)]
pub(crate) use monitor::{
    PlayerTag, SourceButtonsTag, SourceControlsTag, SourceScrubberTag, SourceTimecodeTag, Tagged,
    TimelineAreaTag,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kerframe_session::importing::Destination;

pub(crate) use crate::app::model::view_mode::ViewMode;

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
    Prepared(u64, Box<Result<import_contract::PreparedImport, String>>),
    Program(bool),
    Seek(i64),
    SeekRelease,
    CancelScrub,
    StepSource(i64),
    Place(bool),
    Scope,
    Drop(DragPayload, Destination),
    CardsReady,
    DragEnded,
}

pub(crate) struct Browser {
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
    pub media_cache: RefCell<media_model::MediaListCache>,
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
            media_cache: RefCell::new(media_model::MediaListCache::default()),
        }
    }
}

/// Transition requested by the source/program monitor toggle.
pub(crate) enum ProgramTransition {
    None,
    Enter,
    Leave,
}

pub(crate) struct Source {
    peaks: Arc<ArcSwapOption<kerframe_media::PeaksLevel>>,
    asset: Asset,
    pub snapshot: Arc<ProjectSnapshot>,
    pub pos: i64,
    start: i64,
    end: i64,
    len: i64,
    scope: RippleScope,
}

/// Inputs read from the source monitor for one insert/overwrite placement.
pub(crate) struct SourcePlacement {
    pub asset: Asset,
    pub start: TimeUs,
    pub end: TimeUs,
    pub scope: RippleScope,
    pub timeline_start: TimeUs,
}

fn keeps_options_open(event: &Event) -> bool {
    matches!(
        event,
        Event::Options
            | Event::CardsReady
            | Event::Info(..)
            | Event::Listed(..)
            | Event::Columns(..)
            | Event::SortedStats(..)
            | Event::MediaStats(..)
    )
}

impl Browser {
    pub(crate) fn reset_media_stats(&mut self) {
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

    pub(crate) fn watcher(&self) -> Subscription<Message> {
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
                        let result = directory::scan_arc(&path, &scan_generation, n);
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

    pub(crate) fn handle_event(&mut self, event: Event) -> Result<Task<Message>, Event> {
        use Event::*;
        if !keeps_options_open(&event) {
            self.options = false;
        }
        match event {
            Browse(path) => Ok(self.browse_to(path)),
            Invalidate(paths) => {
                self.cards.invalidate_paths(&paths);
                Ok(Task::none())
            }
            Refresh(path) => {
                if path == self.dir {
                    Ok(self.load(path))
                } else {
                    Err(Refresh(path))
                }
            }
            Back(forward) => Ok(self.navigate_back(forward)),
            Listed(n, r) => Ok(self.handle_listed(n, r)),
            Select(path) => Ok(self.handle_select(path)),
            Info(path, info) => {
                if self.selected.as_ref() == Some(&path) {
                    self.info = *info;
                }
                Ok(Task::none())
            }
            Query(q) => {
                self.query = q;
                self.filter_entries();
                Ok(Task::none())
            }
            Options => {
                self.options = !self.options;
                Ok(Task::none())
            }
            FavoritesBar => {
                self.hide_favorites = !self.hide_favorites;
                Ok(Task::none())
            }
            Hidden => {
                self.hidden = !self.hidden;
                self.filter_entries();
                Ok(Task::none())
            }
            ExplorerView(view) => {
                if self.explorer_view != view {
                    self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
                    self.explorer_view = view;
                    self.filter_entries();
                }
                Ok(Task::none())
            }
            MediaView(view) => self.handle_media_view(view),
            MediaSort(i) => self.handle_media_sort(i),
            MediaStats(generation, stats) => {
                if generation == self.media_stats_generation {
                    self.media_stats = stats;
                    self.media_stats_revision = self.media_stats_revision.wrapping_add(1);
                }
                Ok(Task::none())
            }
            Sort(i) => Ok(self.handle_sort(i)),
            SortedStats(n, files) => {
                if n == self.listing && files.dir == self.dir {
                    self.dir_snapshot = files;
                    self.stats_loaded = true;
                    self.filter_entries();
                }
                Ok(Task::none())
            }
            Sequences => {
                self.expanded = !self.expanded;
                self.filter_entries();
                Ok(Task::none())
            }
            Filter(f) => {
                self.filter = Some(f);
                self.filter_entries();
                Ok(Task::none())
            }
            Search(q) => {
                self.drag.store(None);
                self.search = q;
                Ok(Task::none())
            }
            CardsReady => {
                let _ = self.cards.process_ready_events();
                Ok(Task::none())
            }
            DragEnded => {
                self.drag.store(None);
                Ok(Task::none())
            }
            other => Err(other),
        }
    }

    fn browse_to(&mut self, path: PathBuf) -> Task<Message> {
        if self.dir != path && !self.dir.as_os_str().is_empty() {
            self.back.push(self.dir.clone());
            if self.back.len() > 64 {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        if self.dir != path
            && let Some(cached) = self.take_cached(&path)
        {
            self.apply_snapshot(path.clone(), cached, false);
            return self.load(path);
        }
        self.load(path)
    }

    fn handle_listed(&mut self, n: u64, r: Result<Arc<DirSnapshot>, String>) -> Task<Message> {
        if n == self.listing {
            match r {
                Ok(files) => {
                    let path = self.dir.clone();
                    self.apply_snapshot(path, files, true);
                    if matches!(self.sort, 1 | 3) && !self.stats_loaded {
                        return self.sort_stats();
                    }
                }
                Err(err) => self.error = Some(err),
            }
        }
        Task::none()
    }

    fn handle_select(&mut self, path: PathBuf) -> Task<Message> {
        self.open = self.open.wrapping_add(1);
        self.info = None;
        self.selected = Some(path.clone());
        if !matches!(directory::category(&path), "Video" | "Audio" | "Images") {
            return Task::none();
        }
        let file = path.clone();
        Task::perform(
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
            move |info| Message::Browser(Event::Info(path, Box::new(info))),
        )
    }

    fn handle_media_view(&mut self, view: ViewMode) -> Result<Task<Message>, Event> {
        self.media_view = view;
        if view == ViewMode::Table && self.media_sort == 1 {
            Err(Event::MediaView(view))
        } else {
            Ok(Task::none())
        }
    }

    fn handle_media_sort(&mut self, index: usize) -> Result<Task<Message>, Event> {
        self.media_reverse = self.media_sort == index && !self.media_reverse;
        self.media_sort = index;
        if index == 1 {
            Err(Event::MediaSort(index))
        } else {
            Ok(Task::none())
        }
    }

    fn handle_sort(&mut self, index: usize) -> Task<Message> {
        self.reverse = self.sort == index && !self.reverse;
        self.sort = index;
        if matches!(index, 1 | 3) && !self.stats_loaded {
            return self.sort_stats();
        }
        self.filter_entries();
        Task::none()
    }

    fn navigate_back(&mut self, forward: bool) -> Task<Message> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let Some(path) = from.pop() else {
            return Task::none();
        };
        if !self.dir.as_os_str().is_empty() {
            to.push(self.dir.clone());
        }
        if let Some(cached) = self.take_cached(&path) {
            self.apply_snapshot(path.clone(), cached, false);
        }
        self.load(path)
    }

    pub(crate) fn toggle_favorite_dir(&mut self, favorites: &mut Vec<PathBuf>) -> bool {
        if self.dir.as_os_str().is_empty() {
            return false;
        }
        if let Some(i) = favorites.iter().position(|p| p == &self.dir) {
            favorites.remove(i);
        } else {
            favorites.push(self.dir.clone());
        }
        true
    }

    pub(crate) fn selected_path(&self) -> Option<PathBuf> {
        self.selected.clone()
    }

    pub(crate) fn begin_import_open(&mut self, path: PathBuf) -> u64 {
        self.selected = Some(path);
        self.open = self.open.wrapping_add(1);
        self.open
    }

    pub(crate) fn accepts_import_open(&self, n: u64) -> bool {
        n == self.open
    }

    pub(crate) fn program_transition(&mut self, on: bool, playhead: TimeUs) -> ProgramTransition {
        if on {
            if !self.active && self.source.is_some() {
                self.program_playhead = playhead;
                self.active = true;
                self.source_scrubbing.store(false, Ordering::Release);
                ProgramTransition::Enter
            } else {
                ProgramTransition::None
            }
        } else if self.active {
            ProgramTransition::Leave
        } else {
            ProgramTransition::None
        }
    }

    pub(crate) fn seek_source(&mut self, time: TimeUs, playing: bool) -> Option<i64> {
        let src = self.source.as_mut()?;
        if !self.source_scrubbing.load(Ordering::Acquire) {
            self.resume_after_scrub = playing;
        }
        src.pos = time.clamp(0, src.len.saturating_sub(1).max(0));
        self.source_scrubbing.store(true, Ordering::Release);
        Some(src.pos)
    }

    pub(crate) fn release_source_scrub(&mut self) -> Option<bool> {
        self.source.as_ref()?;
        self.source_scrubbing.store(false, Ordering::Release);
        let resume = std::mem::take(&mut self.resume_after_scrub)
            && self
                .source
                .as_ref()
                .is_some_and(|src| src.pos < src.last_frame());
        Some(resume)
    }

    pub(crate) fn cancel_source_scrub(&mut self) -> bool {
        if self.source.is_none() {
            return false;
        }
        self.source_scrubbing.store(false, Ordering::Release);
        self.resume_after_scrub = false;
        true
    }

    pub(crate) fn step_source(&mut self, delta: i64, playhead: TimeUs) -> Option<i64> {
        let src = self.source.as_mut()?;
        if self.active {
            src.pos = playhead.clamp(0, src.len.saturating_sub(1).max(0));
        }
        let frame_us = src
            .snapshot
            .project()
            .canvas
            .fps
            .frame_to_us_round(1)
            .max(1);
        src.pos = src
            .pos
            .saturating_add(frame_us.saturating_mul(delta))
            .clamp(0, src.len.saturating_sub(1).max(0));
        self.source_scrubbing.store(false, Ordering::Release);
        Some(src.pos)
    }

    pub(crate) fn cycle_source_scope(&mut self) {
        if let Some(src) = &mut self.source {
            src.scope = match src.scope {
                RippleScope::TrackOnly => RippleScope::LinkedTracks,
                RippleScope::LinkedTracks => RippleScope::AllUnlockedTracks,
                RippleScope::AllUnlockedTracks => RippleScope::TrackOnly,
            };
        }
    }

    pub(crate) fn open_source(
        &mut self,
        asset: Asset,
        canvas: CanvasSettings,
        project_dir: Option<&Path>,
        playhead: TimeUs,
    ) -> Result<(), CoreError> {
        self.open = self.open.wrapping_add(1);
        let src = Source::new(asset, canvas)?;
        if !self.active {
            self.program_playhead = playhead;
        }
        if src.still() {
            self.cards
                .inspect(item_draw::asset_path(&src.asset, project_dir), false);
        }
        if src.asset.kind == AssetKind::Audio {
            let peaks = Arc::clone(&src.peaks);
            let cards = Arc::clone(&self.cards);
            let request = kerframe_media::PeaksLevelRequest {
                asset: src.asset.clone(),
                project_dir: project_dir.map(Path::to_path_buf),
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
        self.source = Some(src);
        self.active = true;
        self.source_scrubbing.store(false, Ordering::Release);
        self.resume_after_scrub = false;
        Ok(())
    }

    pub(crate) fn prepare_source_monitor(&mut self) -> Option<(Arc<ProjectSnapshot>, i64, i64)> {
        let src = self.source.as_mut()?;
        let snapshot = Arc::clone(&src.snapshot);
        let pos = src.pos.clamp(0, src.len.saturating_sub(1).max(0));
        src.pos = pos;
        let len = src.len;
        self.resume_after_scrub = false;
        Some((snapshot, pos, len))
    }

    pub(crate) fn finish_program_monitor(&mut self, playhead: TimeUs) -> TimeUs {
        if let Some(src) = &mut self.source {
            src.pos = playhead.clamp(0, src.len.saturating_sub(1).max(0));
        }
        self.active = false;
        self.source_scrubbing.store(false, Ordering::Release);
        self.resume_after_scrub = false;
        self.program_playhead
    }

    pub(crate) fn placement(
        &self,
        transport_playhead: TimeUs,
    ) -> Result<Option<SourcePlacement>, &'static str> {
        let Some(src) = &self.source else {
            return Ok(None);
        };
        if src.end <= src.start {
            return Err("Out must follow In");
        }
        let timeline_start = if self.active {
            self.program_playhead
        } else {
            transport_playhead
        }
        .max(0);
        Ok(Some(SourcePlacement {
            asset: src.asset.clone(),
            start: src.start,
            end: src.end,
            scope: src.scope,
            timeline_start,
        }))
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected = None;
        self.info = None;
    }

    pub(crate) fn explorer_error(&self) -> Option<String> {
        self.error.clone()
    }

    pub(crate) fn explorer_filter_active(&self) -> bool {
        self.filter.is_some_and(|f| f != "All")
    }

    pub(crate) fn filter_label(&self) -> &'static str {
        self.filter.unwrap_or("All")
    }

    pub(crate) fn explorer_mode(&self) -> ViewMode {
        self.explorer_view
    }

    pub(crate) fn media_mode(&self) -> ViewMode {
        self.media_view
    }

    pub(crate) fn media_sort_state(&self) -> (usize, bool) {
        (self.media_sort, self.media_reverse)
    }

    pub(crate) fn selected_bin_value(&self) -> Option<MediaBinId> {
        self.selected_bin.clone()
    }

    pub(crate) fn toggle_selected_bin(&mut self, bin: MediaBinId) {
        if self.selected_bin.as_ref() == Some(&bin) {
            self.selected_bin = None;
        } else {
            self.selected_bin = Some(bin);
        }
    }

    pub(crate) fn build_media_rows(
        &self,
        snapshot: &Arc<ProjectSnapshot>,
        project_dir: Option<&Path>,
        columns: usize,
    ) -> Arc<media_model::MediaRows> {
        let mut stats = self.media_stats.clone();
        for asset in snapshot.project().assets.values() {
            if stats.contains_key(&asset.id) {
                continue;
            }
            let path = item_draw::asset_path(asset, project_dir);
            if let Some(value) = self.cards.details(&path).and_then(|details| details.stats) {
                stats.insert(asset.id.clone(), value);
            }
        }
        self.media_cache.borrow_mut().rows(
            snapshot,
            &self.search,
            self.media_view,
            columns,
            self.media_sort,
            self.media_reverse,
            self.selected_bin.as_ref(),
            project_dir,
            &stats,
            self.media_stats_revision,
        )
    }

    pub(crate) fn reset_media_stats_generation(&mut self) -> u64 {
        self.media_stats_generation = self.media_stats_generation.wrapping_add(1).max(1);
        self.media_stats_generation
    }

    pub(crate) fn columns_epoch(&self) -> u64 {
        self.scroll_epoch
    }

    pub(crate) fn filter_revision(&self) -> u64 {
        self.filter_revision
    }

    pub(crate) fn explorer_query_ref(&self) -> &str {
        &self.query
    }

    pub(crate) fn search_ref(&self) -> &str {
        &self.search
    }

    pub(crate) fn dir_ref(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn explorer_snapshot(&self) -> Arc<DirSnapshot> {
        Arc::clone(&self.dir_snapshot)
    }

    pub(crate) fn explorer_indices(&self) -> Arc<[u32]> {
        Arc::clone(&self.indices)
    }

    pub(crate) fn explorer_selected(&self) -> Option<PathBuf> {
        self.selected.clone()
    }

    pub(crate) fn is_expanded(&self) -> bool {
        self.expanded
    }

    pub(crate) fn show_hidden(&self) -> bool {
        self.hidden
    }

    pub(crate) fn sort_index(&self) -> usize {
        self.sort
    }

    pub(crate) fn options_open(&self) -> bool {
        self.options
    }

    pub(crate) fn hide_favorites(&self) -> bool {
        self.hide_favorites
    }

    pub(crate) fn card_stats(&self, path: &Path) -> Option<(u64, i64)> {
        self.cards.details(path).and_then(|details| details.stats)
    }

    pub(crate) fn set_options_closed(&mut self) {
        self.options = false;
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn active_source(&self) -> Option<&Source> {
        self.source.as_ref().filter(|_| self.active)
    }

    pub(crate) fn program_playhead(&self) -> TimeUs {
        self.program_playhead
    }

    pub(crate) fn source_scrubbing_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.source_scrubbing)
    }

    pub(crate) fn reset_project_state(&mut self) {
        self.drag.store(None);
        self.active = false;
        self.source = None;
        self.reset_media_stats();
        self.open = self.open.wrapping_add(1);
    }

    pub(crate) fn active_source_snapshot(&self) -> Option<Arc<ProjectSnapshot>> {
        self.active
            .then(|| self.source.as_ref().map(|src| Arc::clone(&src.snapshot)))
            .flatten()
    }

    pub(crate) fn active_source_len(&self) -> Option<i64> {
        self.active
            .then(|| self.source.as_ref().map(browser_source_len))
            .flatten()
    }

    pub(crate) fn active_source_is_still(&self) -> bool {
        self.active && self.source.as_ref().is_some_and(Source::still)
    }

    pub(crate) fn active_source_exists(&self) -> bool {
        self.active && self.source.is_some()
    }

    pub(crate) fn sync_active_source_to_playhead(&mut self, playhead: TimeUs) {
        if self.active
            && let Some(src) = &mut self.source
        {
            src.pos = playhead.clamp(0, src.len.saturating_sub(1).max(0));
        }
    }

    pub(crate) fn park_active_source_at_last_frame(&mut self) -> Option<i64> {
        if !self.active {
            return None;
        }
        let src = self.source.as_mut()?;
        src.pos = src.last_frame();
        Some(src.pos)
    }

    pub(crate) fn mark_active_source_in_out(&mut self, action: Action, playhead: TimeUs) -> bool {
        if !self.active {
            return false;
        }
        let Some(src) = &mut self.source else {
            return false;
        };
        src.pos = playhead.clamp(0, src.len.saturating_sub(1).max(0));
        src.mark(action);
        true
    }

    pub(crate) fn set_cards_busy_probe(&self, probe: impl Fn() -> bool + Send + Sync + 'static) {
        self.cards.set_busy_probe(probe);
    }

    pub(crate) fn clear_drag(&mut self) {
        self.drag.store(None);
    }

    pub(crate) fn drag_handle(&self) -> DragSlot {
        Arc::clone(&self.drag)
    }

    pub(crate) fn cards_handle(&self) -> Arc<CardsService> {
        Arc::clone(&self.cards)
    }

    pub(crate) fn wake_cards_workers(&self) {
        self.cards.wake_workers();
    }

    pub(crate) fn dir_path(&self) -> PathBuf {
        self.dir.clone()
    }

    pub(crate) fn has_dir(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }
}

fn browser_source_len(source: &Source) -> i64 {
    source.len
}

impl Source {
    pub(crate) fn still(&self) -> bool {
        self.asset.kind == AssetKind::Image
    }
    pub(crate) fn last_frame(&self) -> i64 {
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
            import_contract::STILL_IMPORT_DURATION_US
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
    pub(crate) fn mark(&mut self, a: Action) {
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
}

#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod tests;
