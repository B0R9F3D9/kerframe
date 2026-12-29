//! Browser event and drag payload contracts shared with the UI protocol.

use crate::browser_directory::DirSnapshot;
use kerframe_core::AssetId;
use kerframe_session::importing::{self as import_contract, Destination};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum BrowserEvent {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragPayload {
    Path(PathBuf),
    Asset(AssetId),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
    Table,
}
