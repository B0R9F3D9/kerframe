//! Asset path resolution helpers shared by the decoder, audio pipeline, peaks and probe layer.
//!
//! A saved project resolves relative media against its own directory first. An untitled
//! project uses the imported absolute path so a different launch directory cannot shadow it.
//! Standalone calls with no absolute path can still use relative filenames.
//!
//! Image-sequence helpers expand printf patterns such as `frame_%04d.png`, concrete numbered
//! first-frame paths such as `frame_0001.png` (when numeric siblings exist), and sequence
//! directories into naturally sorted frame lists. The printf pattern parser mirrors
//! `kerframe-core::persistence` exactly (`%d`, `%Nd`, `%0Nd` with `1 <= N <= 12`, `%%` literal,
//! FFmpeg image2 width matching rules). Source fingerprints combine the resolved path with size,
//! modification time and (on Unix) device/inode so caches can detect relinks and in-place file
//! replacement.
//!
//! FFmpeg inputs are always opened through [`media_file_url`] / [`open_media_input`], which
//! resolve paths to absolute `file:` URLs and restrict the protocol whitelist to `file` so
//! untrusted protocol-looking names never trigger network or pseudo-protocol access.
use std::cmp::Ordering;
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use kerframe_core::{Asset, AssetStatus};
use rsmpeg::avformat::{AVFormatContextInput, AVIOContextContainer, AVIOContextCustom};
use rsmpeg::avutil::{AVDictionary, AVMem};
use rsmpeg::ffi;
use serde::{Deserialize, Serialize};

use crate::contract::MediaError;

/// Recognized still-image file extensions (lowercase, without the dot).
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"];

/// Returns `true` when `path` has a recognized still-image extension.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            let lowered = ext.to_ascii_lowercase();
            IMAGE_EXTENSIONS.contains(&lowered.as_str())
        })
}

/// Returns true when the asset is not marked [`AssetStatus::MissingMedia`].
pub(crate) fn resolve_asset_or_offline(
    asset: &Asset,
    project_dir: Option<&Path>,
) -> Result<PathBuf, MediaError> {
    resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))
}

pub(crate) fn ensure_online(asset: &Asset) -> Result<(), MediaError> {
    if asset.status == AssetStatus::MissingMedia {
        return Err(MediaError::AssetOffline(asset.id.clone()));
    }
    Ok(())
}

/// Candidate paths for an asset in priority order (without checking existence).
pub(crate) fn asset_path_candidates(asset: &Asset, project_dir: Option<&Path>) -> Vec<PathBuf> {
    let fallback = Path::new(&asset.fallback_absolute_path);
    if project_dir.is_none() && fallback.is_absolute() {
        return vec![fallback.to_path_buf()];
    }

    let mut candidates = Vec::with_capacity(2);
    if !asset.relative_path.is_empty() {
        let relative = PathBuf::from(&asset.relative_path);
        if relative.is_absolute() {
            candidates.push(relative);
        } else if let Some(project_dir) = project_dir {
            candidates.push(project_dir.join(&relative));
        } else {
            candidates.push(relative);
        }
    }
    if !asset.fallback_absolute_path.is_empty() {
        candidates.push(fallback.to_path_buf());
    }
    candidates
}

/// Resolves an existing media file for an asset, using an optional project directory for
/// relative paths.
pub fn resolve_asset_file_in(asset: &Asset, project_dir: Option<&Path>) -> Option<PathBuf> {
    asset_path_candidates(asset, project_dir)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// Resolves media without a project directory, preferring the imported absolute path.
pub fn resolve_asset_file(asset: &Asset) -> Option<PathBuf> {
    resolve_asset_file_in(asset, None)
}

/// A parsed printf-style frame pattern (`prefix%0Nd+suffix`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrintfPattern {
    pub prefix: String,
    pub width: usize,
    pub suffix: String,
}

fn valid_frame_digits(digits: &str) -> bool {
    (1..=12).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}

impl PrintfPattern {
    fn frame_key(&self, name: &str) -> Option<(u64, usize)> {
        let digits = name
            .strip_prefix(&self.prefix)?
            .strip_suffix(&self.suffix)?;
        // image2 permits extra digits only when the number overflows the field width.
        if digits.len() < self.width
            || !valid_frame_digits(digits)
            || (digits.len() > self.width && digits.starts_with('0'))
        {
            return None;
        }
        Some((digits.parse().ok()?, digits.len()))
    }
}

#[must_use]
pub fn first_sequence_frame(pattern: &Path) -> Option<PathBuf> {
    let file_name = pattern.file_name()?.to_str()?;
    let pattern_spec = parse_printf_pattern(file_name)?;
    let directory = pattern
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Deterministic key: (frame number, digit length). Two files with the same prefix/suffix,
    // numeric value and digit length necessarily have identical names, so no further tie-break
    // field is needed and directory iteration order cannot affect the result.
    let mut best: Option<(u64, usize, PathBuf)> = None;
    for entry in std::fs::read_dir(directory).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(candidate_key) = pattern_spec.frame_key(name) else {
            continue;
        };
        let is_better = best
            .as_ref()
            .is_none_or(|(best_number, best_len, _)| candidate_key < (*best_number, *best_len));
        if !is_better {
            continue;
        }
        // Only stat entries that would actually replace the current best candidate.
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        best = Some((candidate_key.0, candidate_key.1, path));
    }
    best.map(|(_, _, path)| path)
}

/// Parses the file-name portion of a printf-style frame pattern such as `frame_%04d.png`.
///
/// Accepts `%d`, `%Nd` and `%0Nd`
/// with `1 <= N <= 12`; `%%` decodes to a literal `%` in prefix/suffix; a lone `%` that is not a
/// conversion is tolerated before the real conversion; invalid widths such as `%0d`, `%00d`,
/// `%004d`, `%13d`, `%013d` or `%100d` are rejected. A second conversion in the suffix is
/// matched literally.
pub(crate) fn parse_printf_pattern(file_name: &str) -> Option<PrintfPattern> {
    let bytes = file_name.as_bytes();
    let mut literal_prefix = String::new();
    let mut copied_until = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            let character = file_name[index..].chars().next()?;
            index += character.len_utf8();
            continue;
        }
        if bytes.get(index + 1) == Some(&b'%') {
            literal_prefix.push_str(&file_name[copied_until..index]);
            literal_prefix.push('%');
            index += 2;
            copied_until = index;
            continue;
        }
        let digit_start = index + 1;
        let mut cursor = digit_start;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'd') {
            index += 1;
            continue;
        }
        let digits = &file_name[digit_start..cursor];
        let width_digits = if let Some(stripped) = digits.strip_prefix('0') {
            if stripped.is_empty() || stripped.starts_with('0') {
                return None;
            }
            stripped
        } else {
            digits
        };
        if width_digits.len() > 2 {
            return None;
        }
        let width = if width_digits.is_empty() {
            1
        } else {
            width_digits.parse::<usize>().ok()?
        };
        if width == 0 || width > 12 {
            return None;
        }
        let mut prefix = literal_prefix;
        prefix.push_str(&file_name[copied_until..index]);
        let suffix = unescape_percent_literals(&file_name[cursor + 1..]);
        return Some(PrintfPattern {
            prefix,
            width,
            suffix,
        });
    }
    None
}

fn unescape_percent_literals(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '%' && characters.peek() == Some(&'%') {
            characters.next();
            result.push('%');
        } else {
            result.push(character);
        }
    }
    result
}

#[cfg(unix)]
pub(crate) fn sync_parent(path: &Path) {
    if let Ok(directory) = File::open(parent_dir(path)) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
pub(crate) fn sync_parent(_path: &Path) {}

pub(crate) fn persist_temp(temp: tempfile::TempPath, path: &Path) -> Result<(), MediaError> {
    temp.persist(path)
        .map_err(|error| MediaError::Io(error.error))
}

pub(crate) fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Splits a concrete image file name into `(prefix, trailing_digits, suffix)` where suffix
/// includes the extension dot (for example `frame_0001.png` -> `("frame_", "0001", ".png")`).
pub(crate) fn split_trailing_number(path: &Path) -> Option<(&str, &str, &str)> {
    let name = path.file_name()?.to_str()?;
    let (stem, suffix) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    let digit_start = stem
        .char_indices()
        .rev()
        .find(|(_, character)| !character.is_ascii_digit())
        .map_or(0, |(index, character)| index + character.len_utf8());
    let digits = stem.get(digit_start..)?;
    if !valid_frame_digits(digits) {
        return None;
    }
    Some((stem.get(..digit_start)?, digits, suffix))
}

/// Expands a concrete numbered frame path (`frame_0001.png`) to all numeric siblings in the
/// same directory, naturally sorted by frame number.
pub(crate) fn concrete_sequence_frames(path: &Path) -> Vec<PathBuf> {
    let Some((prefix, _, suffix)) = split_trailing_number(path) else {
        return Vec::new();
    };
    let parent = parent_dir(path);
    let mut numbered: Vec<(u64, usize, PathBuf)> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let candidate = entry.path();
            if !candidate.is_file() || !is_image_path(&candidate) {
                return None;
            }
            let name = candidate.file_name()?.to_str()?;
            let middle = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
            if !valid_frame_digits(middle) {
                return None;
            }
            let number = middle.parse::<u64>().ok()?;
            Some((number, middle.len(), candidate))
        })
        .collect();
    numbered.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    numbered.into_iter().map(|(_, _, frame)| frame).collect()
}

fn natural_cmp_names(left: &str, right: &str) -> Ordering {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let (mut left_index, mut right_index) = (0usize, 0usize);
    while left_index < left.len() && right_index < right.len() {
        if left[left_index].is_ascii_digit() && right[right_index].is_ascii_digit() {
            let left_start = left_index;
            while left_index < left.len() && left[left_index].is_ascii_digit() {
                left_index += 1;
            }
            let right_start = right_index;
            while right_index < right.len() && right[right_index].is_ascii_digit() {
                right_index += 1;
            }
            let left_digits = &left[left_start..left_index];
            let right_digits = &right[right_start..right_index];
            let left_trimmed = trim_leading_zeroes(left_digits);
            let right_trimmed = trim_leading_zeroes(right_digits);
            let ordering = left_trimmed
                .len()
                .cmp(&right_trimmed.len())
                .then_with(|| left_trimmed.cmp(right_trimmed))
                .then_with(|| left_digits.len().cmp(&right_digits.len()));
            if ordering != Ordering::Equal {
                return ordering;
            }
        } else {
            if left[left_index] != right[right_index] {
                return left[left_index].cmp(&right[right_index]);
            }
            left_index += 1;
            right_index += 1;
        }
    }
    left_index
        .cmp(&right_index)
        .then_with(|| left.len().cmp(&right.len()))
}

fn trim_leading_zeroes(bytes: &[u8]) -> &[u8] {
    let first_nonzero = bytes
        .iter()
        .position(|byte| *byte != b'0')
        .unwrap_or(bytes.len());
    &bytes[first_nonzero..]
}

/// Expands an image-sequence directory, printf pattern or concrete numbered frame path into
/// existing frame files.
///
/// Patterns and concrete paths are sorted by frame number; directories are sorted with natural
/// numeric ordering (`frame_2` before `frame_10`). Printf patterns apply the FFmpeg image2 width
/// matching rule (for `%04d`, digit runs need at least four digits and no leading zero when
/// longer; for `%d`, unpadded digits only). Returns an empty list when no matching frame files
/// exist.
pub fn sequence_frame_paths(path: &Path) -> Vec<PathBuf> {
    if path.is_dir() {
        let mut frames: Vec<PathBuf> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|candidate| candidate.is_file() && is_image_path(candidate))
            .collect();
        frames.sort_by(|left, right| {
            let left_name = left.file_name().map(|name| name.to_string_lossy());
            let right_name = right.file_name().map(|name| name.to_string_lossy());
            match (left_name, right_name) {
                (Some(left_name), Some(right_name)) => {
                    natural_cmp_names(&left_name, &right_name).then_with(|| left.cmp(right))
                }
                _ => left.cmp(right),
            }
        });
        return frames;
    }
    if path.is_file() && is_image_path(path) {
        return concrete_sequence_frames(path);
    }
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let Some(pattern) = parse_printf_pattern(file_name) else {
        return Vec::new();
    };
    let parent = parent_dir(path);
    let mut numbered: Vec<(u64, usize, PathBuf)> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let candidate = entry.path();
            if !candidate.is_file() {
                return None;
            }
            let (number, len) = pattern.frame_key(candidate.file_name()?.to_str()?)?;
            Some((number, len, candidate))
        })
        .collect();
    numbered.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    numbered.into_iter().map(|(_, _, frame)| frame).collect()
}

/// Converts a filesystem path into an absolute `file:` URL for FFmpeg, rejecting non-UTF-8
/// paths with a typed error instead of lossy conversion.
pub(crate) fn media_file_url_string(path: &Path) -> Result<String, MediaError> {
    let absolute = std::path::absolute(path).map_err(MediaError::Io)?;
    let raw = absolute.to_str().ok_or_else(|| {
        MediaError::InvalidData(format!("media path is not valid UTF-8: {}", path.display()))
    })?;
    #[cfg(windows)]
    let normalized = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{}", unc.replace('\\', "/"))
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('\\', "/")
    };
    #[cfg(not(windows))]
    let normalized = raw.to_owned();
    Ok(format!("file:{normalized}"))
}

/// Converts a filesystem path into a NUL-terminated `file:` URL for FFmpeg APIs.
pub(crate) fn media_file_url(path: &Path) -> Result<CString, MediaError> {
    let url = media_file_url_string(path)?;
    CString::new(url).map_err(|_| {
        MediaError::InvalidData(format!(
            "media path contains a NUL byte: {}",
            path.display()
        ))
    })
}

/// Size of the custom `AVIOContext` buffer for local media inputs (within the documented
/// 1–4 MiB range). A large read-ahead buffer removes tiny random reads on multi-stream 4K
/// playback and seeking.
pub const MEDIA_IO_BUFFER_BYTES: usize = 2 * 1024 * 1024;

/// Process-wide counters of custom local-media I/O (useful for diagnostics and tests).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MediaIoStats {
    pub reads: u64,
    pub bytes_read: u64,
    pub seeks: u64,
    pub buffer_bytes: usize,
}

static MEDIA_IO_READS: AtomicU64 = AtomicU64::new(0);
static MEDIA_IO_BYTES: AtomicU64 = AtomicU64::new(0);
static MEDIA_IO_SEEKS: AtomicU64 = AtomicU64::new(0);

/// Snapshot of process-wide custom `AVIOContext` counters.
#[must_use]
pub fn media_io_stats() -> MediaIoStats {
    MediaIoStats {
        reads: MEDIA_IO_READS.load(AtomicOrdering::Relaxed),
        bytes_read: MEDIA_IO_BYTES.load(AtomicOrdering::Relaxed),
        seeks: MEDIA_IO_SEEKS.load(AtomicOrdering::Relaxed),
        buffer_bytes: MEDIA_IO_BUFFER_BYTES,
    }
}

fn open_media_file(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        let file = File::open(path)?;
        hint_sequential_io(&file);
        Ok(file)
    }
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "posix_fadvise sequential-read hint is a validated file-descriptor call in kerframe-media"
)]
fn hint_sequential_io(file: &File) {
    use std::os::unix::io::AsRawFd as _;
    const POSIX_FADV_SEQUENTIAL: i32 = 2;
    unsafe extern "C" {
        fn posix_fadvise(fd: i32, offset: i64, len: i64, advice: i32) -> i32;
    }
    // SAFETY: `file` owns a valid file descriptor for the duration of the call;
    // posix_fadvise does not transfer ownership or invalidate the descriptor.
    unsafe {
        let _ = posix_fadvise(file.as_raw_fd(), 0, 0, POSIX_FADV_SEQUENTIAL);
    }
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "fcntl F_RDAHEAD sequential-read hint is a validated file-descriptor call in kerframe-media"
)]
fn hint_sequential_io(file: &File) {
    use std::os::raw::c_int;
    use std::os::unix::io::AsRawFd as _;
    const F_RDAHEAD: c_int = 45;
    unsafe extern "C" {
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }
    // SAFETY: `file` owns a valid file descriptor for the duration of the call; F_RDAHEAD
    // takes one integer argument and does not alter descriptor ownership.
    unsafe {
        let _ = fcntl(file.as_raw_fd(), F_RDAHEAD, 1_i32);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn hint_sequential_io(_file: &File) {}

const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SEEK_END: i32 = 2;
const SEEK_FORCE: i32 = 0x20000;
const AVSEEK_SIZE: i32 = 0x10000;

fn seek_media_file(file: &mut File, offset: i64, whence: i32) -> i64 {
    if whence & AVSEEK_SIZE != 0 {
        return file
            .metadata()
            .ok()
            .and_then(|metadata| i64::try_from(metadata.len()).ok())
            .unwrap_or_else(|| i64::from(ffi::AVERROR(ffi::EIO)));
    }
    let target = match whence & !SEEK_FORCE & 0xFFFF {
        SEEK_SET => match u64::try_from(offset) {
            Ok(position) => SeekFrom::Start(position),
            Err(_) => return i64::from(ffi::AVERROR(ffi::EINVAL)),
        },
        SEEK_CUR => SeekFrom::Current(offset),
        SEEK_END => SeekFrom::End(offset),
        _ => return i64::from(ffi::AVERROR(ffi::EINVAL)),
    };
    match file.seek(target) {
        Ok(position) => {
            i64::try_from(position).unwrap_or_else(|_| i64::from(ffi::AVERROR(ffi::EIO)))
        }
        Err(_) => i64::from(ffi::AVERROR(ffi::EIO)),
    }
}

/// Opens a local media file through FFmpeg with an absolute `file:` URL, a `file`-only
/// protocol whitelist and a custom `AVIOContext` backed by a 2 MiB sequential-read buffer.
pub(crate) fn open_media_input(path: &Path) -> Result<AVFormatContextInput, MediaError> {
    open_media_input_with_scrub(path, None)
}

pub(crate) fn open_media_input_with_scrub(
    path: &Path,
    scrub: Option<Arc<AtomicBool>>,
) -> Result<AVFormatContextInput, MediaError> {
    let url = media_file_url(path)?;
    let file = open_media_file(path)?;
    let file = Arc::new(Mutex::new(file));
    let read_file = Arc::clone(&file);
    let seek_file = file;
    let read_cb: rsmpeg::avformat::ReadPacketCallback = Box::new(move |_data, buf| {
        let mut guard = match read_file.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Limit read amplification on keyframe seeks without reopening a shared demuxer.
        let limit = if scrub
            .as_ref()
            .is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
        {
            buf.len().min(256 * 1024)
        } else {
            buf.len()
        };
        match guard.read(&mut buf[..limit]) {
            Ok(0) => ffi::AVERROR_EOF,
            Ok(read) => {
                MEDIA_IO_READS.fetch_add(1, AtomicOrdering::Relaxed);
                MEDIA_IO_BYTES.fetch_add(read as u64, AtomicOrdering::Relaxed);
                i32::try_from(read).unwrap_or_else(|_| ffi::AVERROR(ffi::EIO))
            }
            Err(_) => ffi::AVERROR(ffi::EIO),
        }
    });
    let seek_cb: rsmpeg::avformat::SeekCallback = Box::new(move |_data, offset, whence| {
        let mut guard = match seek_file.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let result = seek_media_file(&mut guard, offset, whence);
        if result >= 0 && whence & AVSEEK_SIZE == 0 {
            MEDIA_IO_SEEKS.fetch_add(1, AtomicOrdering::Relaxed);
        }
        result
    });
    let io = AVIOContextCustom::alloc_context(
        AVMem::new(MEDIA_IO_BUFFER_BYTES),
        false,
        Vec::new(),
        Some(read_cb),
        None,
        Some(seek_cb),
    );
    let mut options = Some(AVDictionary::new(c"protocol_whitelist", c"file", 0));
    let input = AVFormatContextInput::builder()
        .url(&url)
        .io_context(AVIOContextContainer::Custom(io))
        .options(&mut options)
        .open()
        .map_err(|err| {
            tracing::warn!(path = %path.display(), error = %err, "failed to open media input");
            MediaError::Decode(format!("failed to open {}: {err}", path.display()))
        })?;
    if input.nb_streams == 0 || input.streams.is_null() {
        return Err(MediaError::Decode(format!(
            "{} has no media streams",
            path.display()
        )));
    }
    Ok(input)
}

/// Stable 64-bit content identity of a resolved source file used by derivative caches.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AssetFingerprint(pub u64);

impl AssetFingerprint {
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for AssetFingerprint {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<AssetFingerprint> for u64 {
    fn from(value: AssetFingerprint) -> Self {
        value.0
    }
}

/// Computes the 64-bit fingerprint of an existing source file without opening it for decoding.
pub fn asset_fingerprint_path(path: &Path) -> Option<AssetFingerprint> {
    fingerprint_file(path).map(|fingerprint| source_fingerprint_id(&fingerprint))
}

/// Resolves `asset` against `project_dir` and computes its current source fingerprint.
pub fn asset_fingerprint(asset: &Asset, project_dir: Option<&Path>) -> Option<AssetFingerprint> {
    let path = resolve_asset_file_in(asset, project_dir)?;
    asset_fingerprint_path(&path)
}

pub(crate) fn source_fingerprint_id(fingerprint: &SourceFingerprint) -> AssetFingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"kerframe-asset-fingerprint-v1");
    hasher.update(fingerprint.path.as_bytes());
    fingerprint.hash_metadata(&mut hasher);
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    AssetFingerprint(u64::from_le_bytes(bytes))
}

/// Identity of one resolved source file: path plus filesystem metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceFingerprint {
    pub path: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub dev: u64,
    pub ino: u64,
}

impl SourceFingerprint {
    /// Compares file metadata, ignoring the path spelling (used for `.peaks` cache validation).
    pub(crate) fn same_content_identity(&self, other: &Self) -> bool {
        self.size == other.size
            && self.mtime_ns == other.mtime_ns
            && self.dev == other.dev
            && self.ino == other.ino
    }
}

/// Reads filesystem metadata for `path` into a [`SourceFingerprint`].
impl SourceFingerprint {
    pub(crate) fn hash_metadata(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&self.size.to_le_bytes());
        hasher.update(&self.mtime_ns.to_le_bytes());
        hasher.update(&self.dev.to_le_bytes());
        hasher.update(&self.ino.to_le_bytes());
    }
}

pub(crate) fn fingerprint_file(path: &Path) -> Option<SourceFingerprint> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(fingerprint_from_metadata(path, &metadata))
}

pub(crate) fn metadata_stamp(metadata: &std::fs::Metadata) -> (i64, u64, u64) {
    #[cfg(unix)]
    let (mtime_ns, dev, ino) = {
        use std::os::unix::fs::MetadataExt as _;
        let seconds = metadata.mtime();
        let nanos = metadata.mtime_nsec();
        (
            seconds.saturating_mul(1_000_000_000).saturating_add(nanos),
            metadata.dev(),
            metadata.ino(),
        )
    };
    #[cfg(not(unix))]
    let (mtime_ns, dev, ino) = {
        let nanos = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        (nanos, 0u64, 0u64)
    };
    (mtime_ns, dev, ino)
}

fn fingerprint_from_metadata(path: &Path, metadata: &std::fs::Metadata) -> SourceFingerprint {
    let (mtime_ns, dev, ino) = metadata_stamp(metadata);
    SourceFingerprint {
        path: path.to_string_lossy().into_owned(),
        size: metadata.len(),
        mtime_ns,
        dev,
        ino,
    }
}

#[cfg(test)]
mod tests {
    use super::asset_path_candidates;
    use super::concrete_sequence_frames;
    use super::{
        PrintfPattern, SEEK_SET, media_file_url_string, natural_cmp_names, parse_printf_pattern,
        seek_media_file, sequence_frame_paths, split_trailing_number,
    };
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata};
    use rsmpeg::ffi;
    use std::cmp::Ordering;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    #[test]
    fn media_seek_rejects_negative_set_and_reports_av_errors() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("seek.bin");
        let mut file = std::fs::File::create(&path).expect("temp file");
        file.write_all(b"0123456789").expect("write temp file");
        let mut file = std::fs::File::open(&path).expect("open temp file");
        assert_eq!(
            seek_media_file(&mut file, -1, SEEK_SET),
            i64::from(ffi::AVERROR(ffi::EINVAL))
        );
        assert_eq!(seek_media_file(&mut file, 4, SEEK_SET), 4);
        assert_eq!(
            seek_media_file(&mut file, 9_999, 0x7FFF),
            i64::from(ffi::AVERROR(ffi::EINVAL))
        );
        assert_eq!(seek_media_file(&mut file, 0, super::AVSEEK_SIZE), 10);
    }

    #[test]
    fn parses_printf_patterns() {
        assert_eq!(
            parse_printf_pattern("frame_%04d.png"),
            Some(PrintfPattern {
                prefix: "frame_".to_owned(),
                width: 4,
                suffix: ".png".to_owned(),
            })
        );
        assert_eq!(
            parse_printf_pattern("shot_%d.exr"),
            Some(PrintfPattern {
                prefix: "shot_".to_owned(),
                width: 1,
                suffix: ".exr".to_owned(),
            })
        );
        assert_eq!(
            parse_printf_pattern("frame_%010d.png"),
            Some(PrintfPattern {
                prefix: "frame_".to_owned(),
                width: 10,
                suffix: ".png".to_owned(),
            })
        );
        assert_eq!(
            parse_printf_pattern("frame_%012d.png"),
            Some(PrintfPattern {
                prefix: "frame_".to_owned(),
                width: 12,
                suffix: ".png".to_owned(),
            })
        );
        assert_eq!(
            parse_printf_pattern("a_%%_b_%04d_%%c.png"),
            Some(PrintfPattern {
                prefix: "a_%_b_".to_owned(),
                width: 4,
                suffix: "_%c.png".to_owned(),
            })
        );
    }

    #[test]
    fn rejects_invalid_printf_widths_and_formats() {
        for invalid in [
            "plain.png",
            "frame_%s.png",
            "frame_%0d.png",
            "frame_%00d.png",
            "frame_%004d.png",
            "frame_%0004d.png",
            "frame_%13d.png",
            "frame_%013d.png",
            "frame_%100d.png",
            "frame_%4s.png",
            "frame_%04.png",
            "frame_%-4d.png",
        ] {
            assert!(parse_printf_pattern(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn tolerates_lone_percent_and_literal_second_conversion_in_suffix() {
        assert_eq!(
            parse_printf_pattern("shot_50%_frame_%04d.png"),
            Some(PrintfPattern {
                prefix: "shot_50%_frame_".to_owned(),
                width: 4,
                suffix: ".png".to_owned(),
            })
        );
        assert_eq!(
            parse_printf_pattern("a_%04d_b_%04d.png"),
            Some(PrintfPattern {
                prefix: "a_".to_owned(),
                width: 4,
                suffix: "_b_%04d.png".to_owned(),
            })
        );
        let literal_before_spec = parse_printf_pattern("50%_%d.png");
        assert_eq!(
            literal_before_spec,
            Some(PrintfPattern {
                prefix: "50%_".to_owned(),
                width: 1,
                suffix: ".png".to_owned(),
            })
        );
    }

    #[test]
    fn sorts_numeric_names_naturally() {
        assert_eq!(
            natural_cmp_names("frame_2.png", "frame_10.png"),
            Ordering::Less
        );
        assert_eq!(
            natural_cmp_names("frame_10.png", "frame_2.png"),
            Ordering::Greater
        );
        assert_eq!(
            natural_cmp_names("frame_02.png", "frame_2.png"),
            Ordering::Greater
        );
        assert_eq!(natural_cmp_names("a.png", "b.png"), Ordering::Less);
        assert_eq!(
            natural_cmp_names("frame_2.png", "frame_2.png"),
            Ordering::Equal
        );
    }

    #[test]
    fn splits_trailing_numbers_from_concrete_paths() {
        assert_eq!(
            split_trailing_number(Path::new("frame_0001.png")),
            Some(("frame_", "0001", ".png"))
        );
        assert_eq!(
            split_trailing_number(Path::new("shot.10.jpg")),
            Some(("shot.", "10", ".jpg"))
        );
        assert_eq!(split_trailing_number(Path::new("plain.png")), None);
        assert_eq!(
            split_trailing_number(Path::new("кадр12.png")),
            Some(("кадр", "12", ".png"))
        );
        assert_eq!(split_trailing_number(Path::new("фото.png")), None);
        assert_eq!(
            split_trailing_number(Path::new("帧_001.png")),
            Some(("帧_", "001", ".png"))
        );
    }

    #[test]
    fn unicode_filenames_do_not_panic_in_sequence_helpers() {
        assert!(concrete_sequence_frames(Path::new("фото.png")).is_empty());
        assert_eq!(
            split_trailing_number(Path::new("кадр1.png")),
            Some(("кадр", "1", ".png"))
        );
        assert!(split_trailing_number(Path::new("данные_123.png")).is_some());
    }

    #[test]
    fn directory_sequence_frames_are_naturally_sorted() -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_temp_dir("paths-natural")?;
        for name in ["frame_10.png", "frame_1.png", "frame_2.png"] {
            std::fs::write(dir.join(name), b"x")?;
        }
        let frames = sequence_frame_paths(&dir);
        let names: Vec<String> = frames
            .iter()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert_eq!(names, vec!["frame_1.png", "frame_2.png", "frame_10.png"]);
        let concrete = sequence_frame_paths(&dir.join("frame_1.png"));
        assert_eq!(concrete, frames);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn printf_pattern_width_matching_follows_ffmpeg_image2_rules()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_temp_dir("paths-width")?;
        for name in [
            "frame_1.png",
            "frame_0002.png",
            "frame_00001.png",
            "frame_10000.png",
            "frame_02.png",
            "frame_2.png",
            "frame_0.png",
            "frame_10.png",
        ] {
            std::fs::write(dir.join(name), b"x")?;
        }
        let strict = sequence_frame_paths(&dir.join("frame_%04d.png"));
        let strict_names: Vec<String> = strict
            .iter()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert_eq!(strict_names, vec!["frame_0002.png", "frame_10000.png"]);

        let unpadded = sequence_frame_paths(&dir.join("frame_%d.png"));
        let unpadded_names: Vec<String> = unpadded
            .iter()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert_eq!(
            unpadded_names,
            vec![
                "frame_0.png",
                "frame_1.png",
                "frame_2.png",
                "frame_10.png",
                "frame_10000.png"
            ]
        );

        let literal = sequence_frame_paths(&dir.join("frame_%04d_%04d.png"));
        assert!(literal.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn literal_percent_and_colon_filenames_resolve_without_protocol_interpretation()
    -> Result<(), Box<dyn std::error::Error>> {
        let url = media_file_url_string(Path::new("clip_12:30.mp4"))?;
        assert!(url.starts_with("file:/") || url.starts_with("file:"));
        assert!(url.ends_with("/clip_12:30.mp4"));
        let http = media_file_url_string(Path::new("http://example.invalid/a.mp4"))?;
        assert!(http.starts_with("file:"));
        assert!(!http.starts_with("http:"));
        #[cfg(unix)]
        assert!(http.starts_with("file:/"));
        #[cfg(windows)]
        assert!(
            http.strip_prefix("file:")
                .is_some_and(|path| Path::new(path).is_absolute()),
            "expected an absolute Windows path after file:, got {http}"
        );
        assert!(http.contains("http"));
        assert!(http.ends_with("a.mp4"));
        Ok(())
    }

    fn unique_temp_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kerframe-media-internal-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn project_dir_candidates_do_not_shadow_fallback_with_cwd() -> std::io::Result<()> {
        let fallback = std::env::current_dir()?.join("fallback/clip.mp4");
        let asset = Asset::new(
            AssetId::from("a"),
            AssetKind::Video,
            "clip.mp4",
            fallback.to_string_lossy(),
            AssetMetadata::default(),
        );

        assert_eq!(
            asset_path_candidates(&asset, Some(Path::new("/project"))),
            vec![PathBuf::from("/project/clip.mp4"), fallback.clone()]
        );
        assert_eq!(asset_path_candidates(&asset, None), vec![fallback]);
        Ok(())
    }
}
