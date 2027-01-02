//! Cache maintenance, L3 usage inspection and cache-root resolution (`DESIGN_SYSTEM.md` 4).
//!
//! Purging never touches the active project or open decoder sessions; entries that cannot
//! be removed are reported as deferred instead of aborting the operation.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use kerframe_core::frames::{CachePurgeReport, CacheScope, L3Category};
use kerframe_core::{APP_APPLICATION, APP_ORGANIZATION, APP_QUALIFIER};

use crate::packet_ring::SharedPacketRingCache;
use crate::scheduler::MediaScheduler;

/// Snapshot of L3 cache usage by category and available filesystem space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheUsageSnapshot {
    pub audio_conform_bytes: u64,
    pub proxies_bytes: u64,
    pub thumbnails_bytes: u64,
    pub render_cache_bytes: u64,
    pub free_bytes: Option<u64>,
}

impl CacheUsageSnapshot {
    #[must_use]
    pub fn total_bytes(self) -> u64 {
        self.audio_conform_bytes
            .saturating_add(self.proxies_bytes)
            .saturating_add(self.thumbnails_bytes)
            .saturating_add(self.render_cache_bytes)
    }

    #[must_use]
    pub fn category_bytes(self, category: L3Category) -> u64 {
        match category {
            L3Category::AudioConform => self.audio_conform_bytes,
            L3Category::Proxies => self.proxies_bytes,
            L3Category::Thumbnails => self.thumbnails_bytes,
            L3Category::RenderCache => self.render_cache_bytes,
        }
    }
}

/// Default platform cache root (`~/.cache/kerframe`, `~/Library/Caches/kerframe`, ...).
#[must_use]
pub fn default_cache_root() -> Option<PathBuf> {
    ProjectDirs::from(APP_QUALIFIER, APP_ORGANIZATION, APP_APPLICATION)
        .map(|dirs| dirs.cache_dir().to_path_buf())
}

/// Resolves the L3 cache root from the explicit setting or the platform cache directory.
#[must_use]
pub fn resolve_cache_root(l3_cache_dir: Option<&Path>) -> PathBuf {
    match l3_cache_dir {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => default_cache_root().unwrap_or_else(|| std::env::temp_dir().join("kerframe-cache")),
    }
}

/// Path of the persisted decoder/encoder probe cache (`encoder_cache.json`).
#[must_use]
pub fn codec_probe_cache_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("KERFRAME_DIAGNOSTICS_DIR")
        && !custom.is_empty()
    {
        return Path::new(&custom).join("cache").join("encoder_cache.json");
    }
    default_cache_root()
        .unwrap_or_else(|| std::env::temp_dir().join("kerframe"))
        .join("encoder_cache.json")
}

/// Removes the persisted probe cache so the next codec probe is fresh.
pub fn reset_codec_probe_cache() -> std::io::Result<bool> {
    let path = codec_probe_cache_path();
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn file_matches(path: &Path, extensions: &[&str]) -> bool {
    extensions.is_empty()
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extensions
                    .iter()
                    .any(|candidate| extension.eq_ignore_ascii_case(candidate))
            })
}

fn visit_files(dir: &Path, extensions: &[&str], action: &mut impl FnMut(&Path, u64)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            visit_files(&path, extensions, action);
        } else if metadata.is_file() && file_matches(&path, extensions) {
            action(&path, metadata.len());
        }
    }
}

fn directory_bytes(dir: &Path, extensions: &[&str]) -> u64 {
    let mut total = 0u64;
    visit_files(dir, extensions, &mut |_, bytes| {
        total = total.saturating_add(bytes);
    });
    total
}

fn proxy_root(root: &Path, proxy_dir: Option<&Path>) -> PathBuf {
    proxy_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(|| root.join("proxies"), Path::to_path_buf)
}

/// Computes L3 category usage and available disk space for the resolved cache root.
#[must_use]
pub fn cache_usage_snapshot(root: &Path, proxy_dir: Option<&Path>) -> CacheUsageSnapshot {
    let audio_conform_bytes = directory_bytes(&root.join("peaks"), &["peaks"])
        .saturating_add(directory_bytes(&root.join("conform"), &["conform"]));
    let proxies_bytes = directory_bytes(&proxy_root(root, proxy_dir), &[]);
    let thumbnails_bytes = directory_bytes(&root.join("thumbnails"), &["tpack"]);
    let render_cache_bytes = directory_bytes(&root.join("render_cache"), &[]);
    CacheUsageSnapshot {
        audio_conform_bytes,
        proxies_bytes,
        thumbnails_bytes,
        render_cache_bytes,
        free_bytes: available_disk_space(root),
    }
}

fn purge_directory(dir: &Path, extensions: &[&str], report: &mut CachePurgeReport) {
    let mut paths = Vec::new();
    visit_files(dir, extensions, &mut |path, _| {
        paths.push(path.to_path_buf())
    });
    for path in paths {
        let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
        match std::fs::remove_file(&path) {
            Ok(()) => {
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.evicted_entries = report.evicted_entries.saturating_add(1);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                report.deferred_entries = report.deferred_entries.saturating_add(1);
            }
        }
    }
}

fn purge_l3_category(
    category: L3Category,
    root: &Path,
    proxy_dir: Option<&Path>,
    report: &mut CachePurgeReport,
) {
    match category {
        L3Category::AudioConform => {
            purge_directory(&root.join("peaks"), &["peaks"], report);
            purge_directory(&root.join("conform"), &["conform"], report);
        }
        L3Category::Proxies => {
            purge_directory(&proxy_root(root, proxy_dir), &[], report);
        }
        L3Category::Thumbnails => {
            purge_directory(&root.join("thumbnails"), &["tpack"], report);
        }
        L3Category::RenderCache => {
            purge_directory(&root.join("render_cache"), &[], report);
        }
    }
}

/// Purges the requested cache scope. `L2` clears the scheduler's frame cache and the shared
/// packet ring cache; `L3` removes matching files under `l3_root`; `L1` is owned by the GPU
/// context and reports zero here.
#[must_use]
pub fn purge_caches(
    scope: CacheScope,
    l3_root: &Path,
    scheduler: Option<&MediaScheduler>,
    rings: Option<&SharedPacketRingCache>,
) -> CachePurgeReport {
    purge_caches_with_proxy_dir(scope, l3_root, None, scheduler, rings)
}

/// Extended purge with an explicit proxy cache directory override.
#[must_use]
pub fn purge_caches_with_proxy_dir(
    scope: CacheScope,
    l3_root: &Path,
    proxy_dir: Option<&Path>,
    scheduler: Option<&MediaScheduler>,
    rings: Option<&SharedPacketRingCache>,
) -> CachePurgeReport {
    let mut report = CachePurgeReport::default();
    match scope {
        CacheScope::L1 => {}
        CacheScope::L2 => {
            if let Some(scheduler) = scheduler {
                let (bytes, entries) = scheduler.clear_frame_cache();
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.evicted_entries = report.evicted_entries.saturating_add(entries);
            }
            if let Some(rings) = rings
                .or_else(|| scheduler.map(|scheduler| scheduler.shared_packet_rings().as_ref()))
            {
                let bytes = rings.cached_bytes() as u64;
                let entries = rings.reader_count() as u64;
                rings.clear();
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.evicted_entries = report.evicted_entries.saturating_add(entries);
            }
        }
        CacheScope::L3(category) => {
            purge_l3_category(category, l3_root, proxy_dir, &mut report);
        }
        CacheScope::AllL3 => {
            for category in [
                L3Category::AudioConform,
                L3Category::Proxies,
                L3Category::Thumbnails,
                L3Category::RenderCache,
            ] {
                purge_l3_category(category, l3_root, proxy_dir, &mut report);
            }
        }
    }
    report
}

/// Available bytes for unprivileged users on the filesystem containing `path`, walking up to
/// the nearest existing ancestor. Returns `None` when the platform query is unavailable.
#[cfg(unix)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "statvfs is the only portable unprivileged filesystem free-space query"
)]
pub fn available_disk_space(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let existing = path
        .ancestors()
        .find(|candidate| candidate.exists())
        .unwrap_or_else(|| Path::new("."));
    let path = CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a valid NUL-terminated string and `stat` is written only on success.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` succeeded and initialized the entire structure.
    let stat = unsafe { stat.assume_init() };
    Some(available_bytes(stat.f_bavail, stat.f_frsize))
}

#[cfg(unix)]
fn available_bytes(blocks: impl Into<u64>, block_size: impl Into<u64>) -> u64 {
    blocks.into().saturating_mul(block_size.into())
}

/// Available disk space query is currently only implemented for Unix targets.
#[cfg(not(unix))]
#[must_use]
pub fn available_disk_space(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::available_bytes;
    #[cfg(unix)]
    use super::available_disk_space;
    use super::{
        CacheUsageSnapshot, cache_usage_snapshot, purge_caches, purge_caches_with_proxy_dir,
    };
    use crate::packet_ring::SharedPacketRingCache;
    use kerframe_core::frames::{CacheScope, L3Category};

    #[cfg(unix)]
    #[test]
    fn disk_space_widens_before_multiplication() {
        assert_eq!(available_bytes(1_048_576_u32, 4096_u64), 1_u64 << 32);
        assert_eq!(available_bytes(u64::MAX, 4096_u32), u64::MAX);
    }

    #[test]
    fn purge_l3_removes_only_targeted_categories_and_reports_freed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (folder, name, size) in [
            ("peaks", "a.peaks", 10usize),
            ("conform", "b.conform", 20),
            ("thumbnails", "c.tpack", 30),
            ("proxies", "d.mov", 40),
            ("render_cache", "e.bin", 50),
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join(name), vec![1u8; size]).unwrap();
        }
        let report = purge_caches(CacheScope::L3(L3Category::Thumbnails), root, None, None);
        assert_eq!(report.freed_bytes, 30);
        assert_eq!(report.evicted_entries, 1);
        assert!(!root.join("thumbnails/c.tpack").exists());
        assert!(root.join("peaks/a.peaks").exists());

        let report = purge_caches(CacheScope::AllL3, root, None, None);
        assert_eq!(report.freed_bytes, 10 + 20 + 40 + 50);
        assert_eq!(report.evicted_entries, 4);
        assert!(!root.join("peaks/a.peaks").exists());
        assert!(!root.join("conform/b.conform").exists());
        assert!(!root.join("proxies/d.mov").exists());
        assert!(!root.join("render_cache/e.bin").exists());
        let usage = cache_usage_snapshot(root, None);
        assert_eq!(usage.total_bytes(), 0);
        #[cfg(unix)]
        assert!(available_disk_space(root).is_some());
    }

    #[test]
    fn purge_l2_clears_real_scheduler_frames_and_shared_packet_rings()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::contract::VideoFrame;
        use crate::packet_ring::SharedPacketRingCache;
        use crate::scheduler::{MediaScheduler, MediaSchedulerConfig};
        use kerframe_core::{AssetId, ColorMetadata};

        let dir = tempfile::tempdir()?;
        let root = dir.path().join("cache");
        let scheduler = MediaScheduler::with_config(MediaSchedulerConfig {
            hardware_decode_enabled: false,
            ..MediaSchedulerConfig::default()
        });
        let frame = VideoFrame::rgba8(2, 2, vec![7; 16], ColorMetadata::default(), 0);
        scheduler.insert_cached_frame_for_test((AssetId::from("a"), 0), frame.clone());
        scheduler.insert_cached_frame_for_test((AssetId::from("a"), 33_333), frame);
        assert_eq!(scheduler.stats().cache.frames, 2);
        assert_eq!(scheduler.stats().cache.bytes, 32);

        let path = dir.path().join("audio.wav");
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&160_036_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(&8_000_u32.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&160_000_u32.to_le_bytes());
        wav.resize(160_044, 0);
        std::fs::write(&path, wav)?;
        let rings = SharedPacketRingCache::new();
        let ring = rings.ring_for(&AssetId::from("a"), &path, 0)?;
        let _window = ring.read_session_window(0, 0, 100_000, false, None, true)?;
        assert_eq!(rings.reader_count(), 1);
        let ring_bytes = rings.cached_bytes() as u64;
        assert!(ring_bytes > 0, "reading a packet window caches ring bytes");
        drop(ring);

        let report = purge_caches(CacheScope::L2, &root, Some(&scheduler), Some(&rings));
        assert_eq!(report.freed_bytes, 32 + ring_bytes);
        assert_eq!(report.evicted_entries, 3);
        assert_eq!(report.deferred_entries, 0);
        assert_eq!(rings.reader_count(), 0);
        assert_eq!(rings.cached_bytes(), 0);
        assert_eq!(scheduler.stats().cache.frames, 0);
        assert_eq!(scheduler.stats().cache.bytes, 0);
        Ok(())
    }

    #[test]
    fn purge_l2_clears_shared_rings_and_custom_proxy_dir_is_respected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        let proxies = dir.path().join("custom-proxies");
        std::fs::create_dir_all(&proxies).unwrap();
        std::fs::write(proxies.join("clip.mov"), vec![0u8; 64]).unwrap();
        let usage = cache_usage_snapshot(&root, Some(&proxies));
        assert_eq!(usage.proxies_bytes, 64);
        assert!(matches!(usage, CacheUsageSnapshot { .. }));
        let rings = SharedPacketRingCache::new();
        let report = purge_caches(CacheScope::L2, &root, None, Some(&rings));
        assert_eq!(report.freed_bytes, 0);
        assert_eq!(report.evicted_entries, 0);
        let report = purge_caches_with_proxy_dir(
            CacheScope::L3(L3Category::Proxies),
            &root,
            Some(&proxies),
            None,
            None,
        );
        assert_eq!(report.freed_bytes, 64);
        assert_eq!(report.evicted_entries, 1);
        assert!(!proxies.join("clip.mov").exists());
    }
}
