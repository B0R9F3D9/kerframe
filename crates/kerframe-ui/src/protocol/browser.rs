use kerframe_core::AssetId;
use kerframe_session::importing::{self as import_contract, Destination};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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

pub(crate) const FLAG_SEQUENCE_CONTINUATION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    Folder,
    Video,
    Audio,
    Images,
    Luts,
    Subtitles,
    Other,
}

impl EntryKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Images => "Images",
            Self::Luts => "LUTs",
            Self::Subtitles => "Subtitles",
            Self::Other => "Other",
        }
    }

    pub(crate) const fn is_visual(self) -> bool {
        matches!(self, Self::Video | Self::Images)
    }

    pub(crate) fn from_name(name: &[u8]) -> Self {
        const KINDS: [(EntryKind, &[&[u8]]); 5] = [
            (
                EntryKind::Video,
                &[
                    b"mp4", b"mov", b"mkv", b"avi", b"webm", b"m4v", b"mts", b"mxf", b"ts",
                ],
            ),
            (
                EntryKind::Audio,
                &[b"wav", b"mp3", b"aac", b"m4a", b"flac", b"ogg", b"opus"],
            ),
            (
                EntryKind::Images,
                &[b"png", b"jpg", b"jpeg", b"webp", b"bmp", b"tiff", b"exr"],
            ),
            (EntryKind::Luts, &[b"cube"]),
            (EntryKind::Subtitles, &[b"srt", b"ass", b"ssa"]),
        ];

        let Some(dot) = name.iter().rposition(|byte| *byte == b'.') else {
            return Self::Other;
        };
        let ext = &name[dot + 1..];
        for (kind, extensions) in KINDS {
            if extensions
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(ext))
            {
                return kind;
            }
        }
        Self::Other
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FileHot {
    pub(crate) size_bytes: u64,
    pub(crate) mtime_s: i64,
    pub(crate) name_off: u32,
    pub(crate) name_len: u32,
    pub(crate) frames: u32,
    pub(crate) kind: EntryKind,
    pub(crate) flags: u8,
}

/// Immutable directory listing stored in Structure-of-Arrays form: all names live in one
/// contiguous arena and only compact fixed-size metadata entries are sorted/reordered.
#[derive(Debug, PartialEq, Clone)]
pub struct DirSnapshot {
    pub dir: PathBuf,
    pub(crate) root_view: bool,
    pub(crate) names: String,
    pub(crate) hot: Vec<FileHot>,
}

pub(crate) fn file_stats(m: &std::fs::Metadata) -> (u64, i64) {
    (
        m.len(),
        m.modified()
            .ok()
            .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs() as i64),
    )
}

impl DirSnapshot {
    pub(crate) fn with_stats(&self) -> Self {
        let mut result = self.clone();
        for (i, h) in result.hot.iter_mut().enumerate() {
            if let Ok(m) = std::fs::metadata(self.path(i)) {
                (h.size_bytes, h.mtime_s) = file_stats(&m);
            }
        }
        result
    }

    pub(crate) fn empty() -> Arc<Self> {
        Arc::new(Self {
            dir: PathBuf::new(),
            root_view: false,
            names: String::new(),
            hot: Vec::new(),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.hot.len()
    }

    fn bytes(&self, hot: FileHot) -> &[u8] {
        let start = hot.name_off as usize;
        let end = start.saturating_add(hot.name_len as usize);
        self.names.get(start..end).unwrap_or("").as_bytes()
    }

    pub(crate) fn stats(&self, i: usize) -> (u64, i64) {
        self.hot
            .get(i)
            .map_or((0, 0), |h| (h.size_bytes, h.mtime_s))
    }
    pub(crate) fn name(&self, index: usize) -> &str {
        let Some(hot) = self.hot.get(index).copied() else {
            return "";
        };
        let start = hot.name_off as usize;
        let end = start.saturating_add(hot.name_len as usize);
        self.names.get(start..end).unwrap_or("")
    }

    pub(crate) fn path(&self, index: usize) -> PathBuf {
        let name = self.name(index);
        if self.root_view {
            PathBuf::from(name)
        } else if name.is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(name)
        }
    }

    pub(crate) fn kind(&self, index: usize) -> EntryKind {
        self.hot.get(index).map_or(EntryKind::Other, |hot| hot.kind)
    }

    pub(crate) fn frames(&self, index: usize) -> usize {
        self.hot
            .get(index)
            .map_or(1, |hot| hot.frames.max(1) as usize)
    }

    pub(crate) fn is_sequence_continuation(&self, index: usize) -> bool {
        self.hot
            .get(index)
            .is_some_and(|hot| hot.flags & FLAG_SEQUENCE_CONTINUATION != 0)
    }

    pub(crate) fn is_folder(&self, index: usize) -> bool {
        self.kind(index) == EntryKind::Folder
    }

    pub(crate) fn index_of_path(&self, path: &Path) -> Option<u32> {
        let target: &[u8] = if self.root_view {
            path.as_os_str().as_encoded_bytes()
        } else {
            path.strip_prefix(&self.dir)
                .ok()?
                .as_os_str()
                .as_encoded_bytes()
        };
        self.hot
            .iter()
            .position(|hot| self.bytes(*hot) == target)
            .and_then(|index| u32::try_from(index).ok())
    }

    fn name_bytes(&self, hot: FileHot) -> &[u8] {
        self.bytes(hot)
    }

    pub(crate) fn matches_search(&self, index: usize, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        let Some(hot) = self.hot.get(index).copied() else {
            return false;
        };
        if query_lower.is_ascii() {
            contains_ascii_case_insensitive(self.name_bytes(hot), query_lower.as_bytes())
        } else {
            let name = self.name(index).to_lowercase();
            name.contains(query_lower)
        }
    }
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack.windows(needle_lower.len()).any(|window| {
        window
            .iter()
            .zip(needle_lower.iter())
            .all(|(hay, needle)| hay.to_ascii_lowercase() == *needle)
    })
}
