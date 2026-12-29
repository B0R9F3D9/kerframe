//! Cached media-pool row model independent of panel rendering.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kerframe_core::{Asset, AssetId, AssetKind, MediaBinId, Project};

use crate::app::model::view_mode::ViewMode;

#[derive(Default)]
pub(crate) struct MediaListCache {
    identity: u64,
    revision: u64,
    search: String,
    view: ViewMode,
    sort: usize,
    reverse: bool,
    columns: usize,
    selected_bin: Option<MediaBinId>,
    dir: Option<PathBuf>,
    stats_revision: u64,
    rows: std::sync::Arc<MediaRows>,
}

pub(crate) struct MediaRows {
    pub epoch: u64,
    pub content_revision: u64,
    pub view: ViewMode,
    pub columns: usize,
    pub stats: BTreeMap<AssetId, (u64, i64)>,

    pub rows: Vec<MediaRow>,
    pub tops: Vec<f32>,
    pub before: Vec<usize>,
    pub usage: BTreeMap<AssetId, u32>,
}

pub(crate) struct MediaRow {
    pub kind: MediaRowKind,
    pub height_logical: f32,
    pub cells: Vec<MediaCell>,
    pub depth: usize,
}

pub(crate) enum MediaRowKind {
    Bin { id: MediaBinId, name: String },
    Assets,
}

#[derive(Clone)]
pub(crate) enum MediaCell {
    Bin(MediaBinId),
    Asset(AssetId),
}

impl Default for MediaRows {
    fn default() -> Self {
        Self {
            epoch: 0,
            content_revision: u64::MAX,
            view: ViewMode::List,
            columns: 2,
            stats: BTreeMap::new(),
            rows: Vec::new(),
            tops: Vec::new(),
            before: Vec::new(),
            usage: BTreeMap::new(),
        }
    }
}

fn hash_epoch(
    identity: u64,
    search: &str,
    view: ViewMode,
    sort: usize,
    reverse: bool,
    bin: Option<&MediaBinId>,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ identity;
    for byte in search.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= u64::from(view as u8);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= sort as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= u64::from(reverse);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    if let Some(bin) = bin {
        for byte in bin.as_str().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

impl MediaListCache {
    pub(crate) fn rows(
        &mut self,
        snapshot: &std::sync::Arc<kerframe_core::ProjectSnapshot>,
        search: &str,
        view: ViewMode,
        columns: usize,
        sort: usize,
        reverse: bool,
        selected_bin: Option<&MediaBinId>,
        dir: Option<&Path>,
        media_stats: &BTreeMap<AssetId, (u64, i64)>,
        stats_revision: u64,
    ) -> std::sync::Arc<MediaRows> {
        let project = snapshot.project();
        if self.identity == snapshot.identity()
            && self.revision == snapshot.revision()
            && self.search == search
            && self.view == view
            && self.columns == columns
            && self.sort == sort
            && self.reverse == reverse
            && self.selected_bin.as_ref() == selected_bin
            && self.dir.as_deref() == dir
            && self.stats_revision == stats_revision
        {
            return std::sync::Arc::clone(&self.rows);
        }
        let rows = std::sync::Arc::new(build_media_rows(
            project,
            snapshot.identity(),
            snapshot.revision(),
            search,
            view,
            columns,
            sort,
            reverse,
            selected_bin,
            media_stats.clone(),
        ));
        self.identity = snapshot.identity();
        self.revision = snapshot.revision();
        self.search = search.to_owned();
        self.view = view;
        self.columns = columns;
        self.sort = sort;
        self.reverse = reverse;
        self.selected_bin = selected_bin.cloned();
        self.dir = dir.map(Path::to_path_buf);
        self.stats_revision = stats_revision;
        self.rows = rows;
        std::sync::Arc::clone(&self.rows)
    }
}

fn bin_subtree(project: &Project, root: &MediaBinId) -> BTreeSet<MediaBinId> {
    let mut selected = BTreeSet::new();
    selected.insert(root.clone());
    let mut changed = true;
    while changed {
        changed = false;
        for bin in &project.bins {
            if let Some(parent) = &bin.parent_id
                && selected.contains(parent)
                && selected.insert(bin.id.clone())
            {
                changed = true;
            }
        }
    }
    selected
}

pub(crate) fn asset_matches(asset: &Asset, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let name = asset_display_name(asset).to_lowercase();
    name.contains(query_lower)
}

pub(crate) fn asset_display_name(asset: &Asset) -> String {
    Path::new(&asset.relative_path)
        .file_name()
        .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| asset.id.to_string())
}

pub(crate) fn asset_kind_label(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Video => "Video",
        AssetKind::Audio => "Audio",
        AssetKind::Image => "Image",
        AssetKind::ImageSequence => "Image Seq",
        AssetKind::Lut => "LUT",
    }
}

fn compare_assets(
    left: &Asset,
    right: &Asset,
    sort: usize,
    stats: &BTreeMap<AssetId, (u64, i64)>,
    usage: &BTreeMap<AssetId, u32>,
) -> Ordering {
    let primary = match sort {
        0 => asset_display_name(left)
            .to_lowercase()
            .cmp(&asset_display_name(right).to_lowercase()),
        1 => stats
            .get(&left.id)
            .map_or(0, |value| value.0)
            .cmp(&stats.get(&right.id).map_or(0, |value| value.0)),
        2 => asset_kind_label(left.kind).cmp(asset_kind_label(right.kind)),
        3 => left.metadata.duration_us.cmp(&right.metadata.duration_us),
        4 => usage
            .get(&left.id)
            .copied()
            .unwrap_or(0)
            .cmp(&usage.get(&right.id).copied().unwrap_or(0)),
        _ => Ordering::Equal,
    };
    primary
        .then_with(|| {
            asset_display_name(left)
                .to_lowercase()
                .cmp(&asset_display_name(right).to_lowercase())
        })
        .then_with(|| left.id.as_str().cmp(right.id.as_str()))
}

fn push_asset_rows(
    rows: &mut Vec<MediaRow>,
    assets: &[AssetId],
    project: &Project,
    search_lower: &str,
    view: ViewMode,
    columns: usize,
    sort: usize,
    reverse: bool,
    stats: &BTreeMap<AssetId, (u64, i64)>,
    usage: &BTreeMap<AssetId, u32>,
) {
    let mut filtered: Vec<&Asset> = assets
        .iter()
        .filter_map(|id| project.find_asset(id))
        .filter(|asset| asset_matches(asset, search_lower))
        .collect();
    if view == ViewMode::Table {
        filtered.sort_by(|left, right| {
            let order = compare_assets(left, right, sort, stats, usage);
            if reverse { order.reverse() } else { order }
        });
    }
    match view {
        ViewMode::Grid => {
            for chunk in filtered.chunks(columns.max(1)) {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 26.0,
                    cells: chunk
                        .iter()
                        .map(|asset| MediaCell::Asset(asset.id.clone()))
                        .collect(),
                    depth: 0,
                });
            }
        }
        ViewMode::List => {
            for asset in filtered {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 36.0,
                    cells: vec![MediaCell::Asset(asset.id.clone())],
                    depth: 0,
                });
            }
        }
        ViewMode::Table => {
            for asset in filtered {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 24.0,
                    cells: vec![MediaCell::Asset(asset.id.clone())],
                    depth: 0,
                });
            }
        }
    }
}

fn build_media_rows(
    project: &Project,
    identity: u64,
    revision: u64,
    search: &str,
    view: ViewMode,
    columns: usize,
    sort: usize,
    reverse: bool,
    selected_bin: Option<&MediaBinId>,
    stats: BTreeMap<AssetId, (u64, i64)>,
) -> MediaRows {
    let search_lower = search.to_lowercase();
    let usage = asset_usage(project);
    let subtree: Option<BTreeSet<MediaBinId>> = selected_bin.map(|bin| bin_subtree(project, bin));
    let mut rows: Vec<MediaRow> = Vec::new();
    let mut grouped: BTreeSet<AssetId> = BTreeSet::new();
    for bin in &project.bins {
        if let Some(subtree) = &subtree
            && !subtree.contains(&bin.id)
        {
            for id in &bin.asset_ids {
                grouped.insert(id.clone());
            }
            continue;
        }
        let matching_assets: Vec<AssetId> = bin
            .asset_ids
            .iter()
            .filter(|id| {
                project
                    .find_asset(id)
                    .is_some_and(|asset| asset_matches(asset, &search_lower))
            })
            .cloned()
            .collect();
        let bin_matches =
            search_lower.is_empty() || bin.name.to_lowercase().contains(&search_lower);
        if !bin_matches && matching_assets.is_empty() {
            grouped.extend(bin.asset_ids.iter().cloned());
            continue;
        }
        let depth = bin_depth(project, &bin.id);
        rows.push(MediaRow {
            kind: MediaRowKind::Bin {
                id: bin.id.clone(),
                name: bin.name.clone(),
            },
            height_logical: 24.0,
            cells: vec![MediaCell::Bin(bin.id.clone())],
            depth,
        });
        grouped.extend(bin.asset_ids.iter().cloned());
        push_asset_rows(
            &mut rows,
            &matching_assets,
            project,
            &search_lower,
            view,
            columns,
            sort,
            reverse,
            &stats,
            &usage,
        );
    }
    if subtree.is_none() {
        let ungrouped: Vec<AssetId> = project
            .assets
            .values()
            .filter(|asset| !grouped.contains(&asset.id))
            .map(|asset| asset.id.clone())
            .collect();
        push_asset_rows(
            &mut rows,
            &ungrouped,
            project,
            &search_lower,
            view,
            columns,
            sort,
            reverse,
            &stats,
            &usage,
        );
    }
    let (before, tops) = media_row_layout(&rows, view);
    MediaRows {
        before,
        epoch: hash_epoch(identity, "", view, sort, reverse, selected_bin),
        content_revision: revision
            ^ hash_epoch(identity, search, view, sort, reverse, selected_bin),
        view,
        columns,
        stats,
        rows,
        tops,
        usage,
    }
}

fn asset_usage(project: &Project) -> BTreeMap<AssetId, u32> {
    let mut usage: BTreeMap<AssetId, u32> = BTreeMap::new();
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            if let Some(asset_id) = clip.asset_id() {
                *usage.entry(asset_id.clone()).or_default() += 1;
            }
        }
    }
    usage
}

fn media_row_layout(rows: &[MediaRow], view: ViewMode) -> (Vec<usize>, Vec<f32>) {
    let mut tops = Vec::with_capacity(rows.len() + 1);
    let mut total = 0.0f32;
    let mut before = Vec::with_capacity(rows.len() + 1);
    let mut count = 0;
    for row in rows {
        before.push(count);
        if view == ViewMode::Grid && matches!(row.kind, MediaRowKind::Assets) {
            count += 1;
        }
        tops.push(total);
        total += row.height_logical;
    }
    before.push(count);
    tops.push(total);
    (before, tops)
}

fn bin_depth(project: &Project, bin_id: &MediaBinId) -> usize {
    let mut depth = 0usize;
    let mut cursor = Some(bin_id);
    while let Some(id) = cursor {
        let Some(bin) = project.bins.iter().find(|bin| &bin.id == id) else {
            break;
        };
        depth += 1;
        cursor = bin.parent_id.as_ref();
        if depth > project.bins.len() {
            break;
        }
    }
    depth.saturating_sub(1)
}
