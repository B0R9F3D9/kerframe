use crate::app::Message;
use crate::panes::browser::Event;
use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use std::time::Instant;

const FLAG_SEQUENCE_CONTINUATION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntryKind {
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
struct FileHot {
    size_bytes: u64,
    mtime_s: i64,
    name_off: u32,
    name_len: u32,
    frames: u32,
    kind: EntryKind,
    flags: u8,
}

/// Immutable directory listing stored in Structure-of-Arrays form: all names live in one
/// contiguous arena and only compact fixed-size metadata entries are sorted/reordered.
#[derive(Debug, PartialEq, Clone)]
pub struct DirSnapshot {
    pub dir: PathBuf,
    root_view: bool,
    names: String,
    hot: Vec<FileHot>,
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

pub(crate) fn category(path: &Path) -> &'static str {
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

    let ext = path.extension().unwrap_or_default().as_encoded_bytes();
    for (kind, extensions) in KINDS {
        if extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(ext))
        {
            return kind.label();
        }
    }
    EntryKind::Other.label()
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

fn natural_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0usize, 0usize);
    loop {
        match (a.get(i), b.get(j)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(left), Some(right)) => {
                let left = left.to_ascii_lowercase();
                let right = right.to_ascii_lowercase();
                if left.is_ascii_digit() && right.is_ascii_digit() {
                    let start_i = i;
                    while a.get(i).is_some_and(u8::is_ascii_digit) {
                        i += 1;
                    }
                    let start_j = j;
                    while b.get(j).is_some_and(u8::is_ascii_digit) {
                        j += 1;
                    }
                    let mut sig_i = start_i;
                    while sig_i + 1 < i && a.get(sig_i) == Some(&b'0') {
                        sig_i += 1;
                    }
                    let mut sig_j = start_j;
                    while sig_j + 1 < j && b.get(sig_j) == Some(&b'0') {
                        sig_j += 1;
                    }
                    let left_len = i - sig_i;
                    let right_len = j - sig_j;
                    match left_len.cmp(&right_len) {
                        Ordering::Equal => {
                            let ord = a[sig_i..i].cmp(&b[sig_j..j]);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                            let zeros = (sig_i - start_i).cmp(&(sig_j - start_j));
                            if zeros != Ordering::Equal {
                                return zeros;
                            }
                        }
                        other => return other,
                    }
                } else {
                    match left.cmp(&right) {
                        Ordering::Equal => {
                            i += 1;
                            j += 1;
                        }
                        other => return other,
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SeqKey {
    prefix_off: u32,
    prefix_len: u32,
    ext_off: u32,
    ext_len: u32,
    digits: u8,
}

fn parse_numbered(name: &[u8], name_off: u32) -> Option<(SeqKey, u64)> {
    let dot = name.iter().rposition(|byte| *byte == b'.')?;
    if dot == 0 || dot + 1 >= name.len() {
        return None;
    }
    let stem = &name[..dot];
    let digit_start = stem
        .iter()
        .rposition(|byte| !byte.is_ascii_digit())
        .map_or(0, |index| index + 1);
    if digit_start >= stem.len() {
        return None;
    }
    let digits = stem.len() - digit_start;
    if digits > u8::MAX as usize {
        return None;
    }
    let mut value = 0u64;
    for byte in &stem[digit_start..] {
        value = value
            .checked_mul(10)?
            .checked_add(u64::from(*byte - b'0'))?;
    }
    let prefix_len = u32::try_from(digit_start).ok()?;
    let ext_off = name_off.checked_add(u32::try_from(dot + 1).ok()?)?;
    let ext_len = u32::try_from(name.len() - dot - 1).ok()?;
    Some((
        SeqKey {
            prefix_off: name_off,
            prefix_len,
            ext_off,
            ext_len,
            digits: digits as u8,
        },
        value,
    ))
}

fn arena_slice(names: &str, off: u32, len: u32) -> &[u8] {
    let start = off as usize;
    let end = start.saturating_add(len as usize);
    names.get(start..end).unwrap_or("").as_bytes()
}

fn cmp_ascii_ci(left: &[u8], right: &[u8]) -> Ordering {
    let mut i = 0usize;
    loop {
        match (left.get(i), right.get(i)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) => {
                let ord = a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                i += 1;
            }
        }
    }
}

fn cmp_seq_key(a: &SeqKey, b: &SeqKey, names: &str) -> Ordering {
    cmp_ascii_ci(
        arena_slice(names, a.prefix_off, a.prefix_len),
        arena_slice(names, b.prefix_off, b.prefix_len),
    )
    .then_with(|| {
        cmp_ascii_ci(
            arena_slice(names, a.ext_off, a.ext_len),
            arena_slice(names, b.ext_off, b.ext_len),
        )
    })
    .then_with(|| a.digits.cmp(&b.digits))
}

fn push_name(names: &mut String, name: &str) -> Option<(u32, u32)> {
    let offset = u32::try_from(names.len()).ok()?;
    let len = u32::try_from(name.len()).ok()?;
    if names
        .len()
        .checked_add(name.len())
        .is_none_or(|end| end > u32::MAX as usize)
    {
        return None;
    }
    names.push_str(name);
    Some((offset, len))
}

fn cancelled(generation: &AtomicU64, n: u64) -> bool {
    generation.load(std::sync::atomic::Ordering::Relaxed) != n
}

#[cfg(target_os = "linux")]
fn decode_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes.get(index) == Some(&b'\\')
            && let (Some(a), Some(b), Some(c)) = (
                bytes.get(index + 1),
                bytes.get(index + 2),
                bytes.get(index + 3),
            )
            && (b'0'..=b'7').contains(a)
            && (b'0'..=b'7').contains(b)
            && (b'0'..=b'7').contains(c)
        {
            let value =
                (u16::from(*a - b'0') * 64 + u16::from(*b - b'0') * 8 + u16::from(*c - b'0')) as u8;
            decoded.push(value);
            index += 4;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(target_os = "linux")]
fn is_network_fs(fstype: &str) -> bool {
    matches!(
        fstype,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "smbfs"
            | "sshfs"
            | "9p"
            | "glusterfs"
            | "ceph"
            | "davfs"
    ) || fstype.starts_with("fuse.")
}

fn roots() -> Vec<(PathBuf, bool)> {
    let mut paths = BTreeSet::new();
    #[cfg(windows)]
    {
        #[expect(
            unsafe_code,
            reason = "Win32 GetLogicalDrives is the direct non-forking OS drive enumeration API"
        )]
        let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        for bit in 0..26u32 {
            if mask & (1 << bit) != 0 {
                let letter = char::from(b'A' + bit as u8);
                paths.insert(PathBuf::from(format!("{letter}:\\")));
            }
        }
    }
    #[cfg(unix)]
    paths.insert(PathBuf::from("/"));
    #[cfg(target_os = "linux")]
    if let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") {
        const PSEUDO: &[&str] = &[
            "proc",
            "sysfs",
            "tmpfs",
            "devtmpfs",
            "devpts",
            "cgroup",
            "cgroup2",
            "overlay",
            "squashfs",
            "autofs",
            "mqueue",
            "debugfs",
            "tracefs",
            "securityfs",
            "pstore",
            "bpf",
            "hugetlbfs",
            "fusectl",
            "configfs",
            "ramfs",
            "rpc_pipefs",
        ];
        for line in mounts.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let Some(mount_point) = fields.get(4) else {
                continue;
            };
            let fstype = fields
                .iter()
                .position(|field| *field == "-")
                .and_then(|dash| fields.get(dash + 1))
                .copied()
                .unwrap_or("");
            if PSEUDO.contains(&fstype) || is_network_fs(fstype) {
                continue;
            }
            let path = PathBuf::from(decode_mount_field(mount_point));
            if path != Path::new("/") && path.is_dir() {
                paths.insert(path);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(volumes) = std::fs::read_dir("/Volumes") {
        for volume in volumes.flatten() {
            let path = volume.path();
            let Ok(file_type) = volume.file_type() else {
                continue;
            };
            if !(file_type.is_dir() || file_type.is_symlink()) {
                continue;
            }
            if file_type.is_symlink()
                && let Ok(target) = std::fs::read_link(&path)
                && target == Path::new("/")
            {
                continue;
            }
            paths.insert(path);
        }
    }
    if let Some(user) = directories::UserDirs::new() {
        paths.insert(user.home_dir().to_owned());
        paths.extend(
            [user.desktop_dir(), user.download_dir(), user.video_dir()]
                .into_iter()
                .flatten()
                .map(Path::to_owned),
        );
    }
    paths.into_iter().map(|path| (path, true)).collect()
}

fn roots_snapshot(generation: &AtomicU64, n: u64) -> Arc<DirSnapshot> {
    let mut names = String::new();
    let mut hot = Vec::new();
    for (path, _) in roots() {
        if cancelled(generation, n) {
            break;
        }
        let text = path.to_string_lossy();
        let Some((offset, len)) = push_name(&mut names, &text) else {
            continue;
        };
        hot.push(FileHot {
            size_bytes: 0,
            mtime_s: 0,
            name_off: offset,
            name_len: len,
            frames: 1,
            kind: EntryKind::Folder,
            flags: 0,
        });
    }
    Arc::new(DirSnapshot {
        dir: PathBuf::new(),
        root_view: true,
        names,
        hot,
    })
}

#[derive(Default)]
struct ScanScratch {
    seq: Vec<Option<(SeqKey, u64)>>,
    order: Vec<u32>,
}

fn scratch_pool() -> &'static Mutex<Vec<ScanScratch>> {
    static POOL: std::sync::OnceLock<Mutex<Vec<ScanScratch>>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn scan_arc(
    dir: &Path,
    generation: &AtomicU64,
    n: u64,
) -> Result<Arc<DirSnapshot>, String> {
    let mut scratch = scratch_pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop()
        .unwrap_or_default();
    let result = list_with_scratch(dir, generation, n, &mut scratch);
    scratch.seq.clear();
    scratch.order.clear();
    let mut pool = scratch_pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if pool.len() < 4 {
        pool.push(scratch);
    }
    result
}

#[cfg(any(test, feature = "bench"))]
pub(crate) fn list(dir: &Path, generation: &AtomicU64, n: u64) -> Result<Arc<DirSnapshot>, String> {
    let mut scratch = ScanScratch::default();
    list_with_scratch(dir, generation, n, &mut scratch)
}

fn list_with_scratch(
    dir: &Path,
    generation: &AtomicU64,
    n: u64,
    scratch: &mut ScanScratch,
) -> Result<Arc<DirSnapshot>, String> {
    if cancelled(generation, n) {
        return Err("Cancelled".into());
    }
    if dir.as_os_str().is_empty() {
        return Ok(roots_snapshot(generation, n));
    }
    scratch.seq.clear();
    scratch.order.clear();
    let mut names = String::with_capacity(4096);
    let mut hot = Vec::with_capacity(256);
    scan_directory_entries(dir, generation, n, scratch, &mut names, &mut hot)?;
    if cancelled(generation, n) {
        return Err("Cancelled".into());
    }
    sort_scanned_entries(&mut scratch.order, &hot, &names);
    if cancelled(generation, n) {
        return Err("Cancelled".into());
    }
    let mut sorted_hot: Vec<FileHot> = scratch
        .order
        .iter()
        .filter_map(|&index| hot.get(index as usize).copied())
        .collect();
    let mut groups = collect_sequence_groups(scratch);
    groups.sort_unstable_by(|left, right| {
        cmp_seq_key(&left.0, &right.0, &names)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    mark_sequence_groups(&mut sorted_hot, &groups, &names);
    if cancelled(generation, n) {
        return Err("Cancelled".into());
    }
    Ok(Arc::new(DirSnapshot {
        dir: dir.to_path_buf(),
        root_view: false,
        names,
        hot: sorted_hot,
    }))
}

fn scan_directory_entries(
    dir: &Path,
    generation: &AtomicU64,
    n: u64,
    scratch: &mut ScanScratch,
    names: &mut String,
    hot: &mut Vec<FileHot>,
) -> Result<(), String> {
    for (index, entry) in std::fs::read_dir(dir)
        .map_err(|error| error.to_string())?
        .enumerate()
    {
        if index % 128 == 0 && cancelled(generation, n) {
            return Err("Cancelled".into());
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let is_dir = if file_type.is_dir() {
            true
        } else if file_type.is_symlink() {
            std::fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir())
        } else {
            false
        };
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        let Some((name_off, name_len)) = push_name(names, &name) else {
            continue;
        };
        let kind = if is_dir {
            EntryKind::Folder
        } else {
            EntryKind::from_name(name.as_bytes())
        };
        let parsed = if kind == EntryKind::Images {
            parse_numbered(name.as_bytes(), name_off)
        } else {
            None
        };
        scratch.seq.push(parsed);
        hot.push(FileHot {
            size_bytes: 0,
            mtime_s: 0,
            name_off,
            name_len,
            frames: 1,
            kind,
            flags: 0,
        });
    }
    Ok(())
}

fn entry_name<'a>(item: &FileHot, names: &'a str) -> &'a [u8] {
    let start = item.name_off as usize;
    let end = start.saturating_add(item.name_len as usize);
    names.get(start..end).unwrap_or("").as_bytes()
}

fn sort_scanned_entries(order: &mut Vec<u32>, hot: &[FileHot], names: &str) {
    order.extend(0..u32::try_from(hot.len()).unwrap_or(0));
    order.sort_unstable_by(|&a, &b| {
        let Some(left) = hot.get(a as usize).copied() else {
            return Ordering::Equal;
        };
        let Some(right) = hot.get(b as usize).copied() else {
            return Ordering::Equal;
        };
        let left_folder = left.kind == EntryKind::Folder;
        let right_folder = right.kind == EntryKind::Folder;
        right_folder
            .cmp(&left_folder)
            .then_with(|| natural_cmp(entry_name(&left, names), entry_name(&right, names)))
            .then_with(|| entry_name(&left, names).cmp(entry_name(&right, names)))
    });
}

fn collect_sequence_groups(scratch: &ScanScratch) -> Vec<(SeqKey, u64, usize)> {
    let mut groups: Vec<(SeqKey, u64, usize)> = Vec::new();
    for (position, &order_index) in scratch.order.iter().enumerate() {
        if let Some(Some((key, number))) = scratch.seq.get(order_index as usize) {
            groups.push((*key, *number, position));
        }
    }
    groups
}

fn mark_sequence_groups(sorted_hot: &mut [FileHot], groups: &[(SeqKey, u64, usize)], names: &str) {
    let mut index = 0usize;
    while index < groups.len() {
        let mut end = index + 1;
        while end < groups.len() && cmp_seq_key(&groups[index].0, &groups[end].0, names).is_eq() {
            end += 1;
        }
        if end - index >= 2 {
            let entries = &groups[index..end];
            let mut run_start = 0usize;
            while run_start < entries.len() {
                let mut run_end = run_start + 1;
                while run_end < entries.len()
                    && entries[run_end].1 == entries[run_end - 1].1.saturating_add(1)
                {
                    run_end += 1;
                }
                if run_end - run_start >= 2 {
                    let Some(first) = sorted_hot.get_mut(entries[run_start].2) else {
                        run_start = run_end;
                        continue;
                    };
                    first.frames = u32::try_from(run_end - run_start).unwrap_or(u32::MAX);
                    for entry in &entries[run_start + 1..run_end] {
                        if let Some(item) = sorted_hot.get_mut(entry.2) {
                            item.flags |= FLAG_SEQUENCE_CONTINUATION;
                            item.frames = 1;
                        }
                    }
                }
                run_start = run_end;
            }
        }
        index = end;
    }
}

pub(crate) fn watch(path: &Path) -> impl iced::futures::Stream<Item = Message> + use<> {
    let path = path.to_owned();
    iced::stream::channel(1, async move |mut output| {
        use iced::futures::SinkExt;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let dir = path.clone();
        let Ok(Ok(_watcher)) = tokio::task::spawn_blocking(move || {
            let mut watcher =
                notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                    if let Ok(event) = result
                        && matches!(
                            event.kind,
                            EventKind::Create(_)
                                | EventKind::Remove(_)
                                | EventKind::Modify(ModifyKind::Name(_))
                        )
                    {
                        let _ = tx.try_send(event.paths);
                    }
                })?;
            watcher.watch(&dir, RecursiveMode::NonRecursive)?;
            Ok::<_, notify::Error>(watcher)
        })
        .await
        else {
            return;
        };
        while let Some(first) = rx.recv().await {
            let mut changed: Vec<PathBuf> = first;
            let deadline = Instant::now() + Duration::from_millis(1000);
            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let quiet = Duration::from_millis(200).min(remaining);
                if quiet.is_zero() {
                    break;
                }
                match tokio::time::timeout(quiet, rx.recv()).await {
                    Ok(Some(mut paths)) => {
                        changed.append(&mut paths);
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            changed.sort();
            changed.dedup();
            if output
                .send(Message::Browser(Event::Invalidate(changed)))
                .await
                .is_err()
                || output
                    .send(Message::Browser(Event::Refresh(path.clone())))
                    .await
                    .is_err()
            {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_is_case_insensitive_and_numeric() {
        let mut items = vec![b"clip10.mp4".as_slice(), b"clip2.mp4", b"Clip1.mp4"];
        items.sort_unstable_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            items,
            vec![b"Clip1.mp4".as_slice(), b"clip2.mp4", b"clip10.mp4"]
        );
    }

    #[test]
    fn sequences_group_across_interleaved_formats_and_respect_padding()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        for name in [
            "shot_001.png",
            "shot_002.jpg",
            "shot_002.png",
            "shot_003.png",
            "shot_004.PNG",
            "shot_1.png",
        ] {
            std::fs::write(temp.path().join(name), [])?;
        }
        let generation = AtomicU64::new(1);
        let snapshot = list(temp.path(), &generation, 1)?;
        let by_name = |wanted: &str| {
            (0..snapshot.len())
                .find(|&index| snapshot.name(index) == wanted)
                .map(|index| {
                    (
                        snapshot.frames(index),
                        snapshot.is_sequence_continuation(index),
                    )
                })
        };
        let padded = by_name("shot_001.png");
        assert_eq!(padded, Some((4, false)));
        let continuation = by_name("shot_002.png");
        assert_eq!(continuation.map(|(_, cont)| cont), Some(true));
        let uppercase_continuation = by_name("shot_004.PNG");
        assert_eq!(uppercase_continuation.map(|(_, cont)| cont), Some(true));
        let unpadded = by_name("shot_1.png");
        assert_eq!(unpadded, Some((1, false)));
        assert_eq!(by_name("shot_002.jpg"), Some((1, false)));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_are_listed_as_folders() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let real = temp.path().join("real");
        std::fs::create_dir(&real)?;
        let link = temp.path().join("link");
        symlink(&real, &link)?;
        let generation = AtomicU64::new(1);
        let snapshot = list(temp.path(), &generation, 1)?;
        let index = (0..snapshot.len())
            .find(|&index| snapshot.name(index) == "link")
            .ok_or("missing symlink entry")?;
        assert_eq!(snapshot.kind(index), EntryKind::Folder);
        assert!(snapshot.is_folder(index));
        Ok(())
    }
}
