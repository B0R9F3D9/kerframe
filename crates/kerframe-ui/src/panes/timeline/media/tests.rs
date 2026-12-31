//! Tests for the parent module.

#![expect(clippy::disallowed_methods, reason = "test fixture invokes ffmpeg CLI")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use kerframe_core::settings::WaveformStyle;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, CanvasSettings, Clip, ClipId, Project,
    TimeRemap, Track, TrackId, TrackKind,
};
use kerframe_session::media::{
    AssetFingerprint, PeakBlock, PeaksHeader, PeaksLevel, ThumbnailBatchResult, ThumbnailEntry,
    ThumbnailTile, asset_from_probe, probe_file,
};

use super::{
    AssetMediaState, PeaksLevelKey, PendingPeak, PendingThumbnail, TimelineGpuFrame,
    TimelineMediaService, TimelineMediaState,
};
use crate::panes::timeline::TimelineViewport;

fn fixture_audio_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../kerframe-cli/tests/fixtures/offline-tones.mp4")
}

fn ffmpeg_bin() -> PathBuf {
    if let Some(configured) = std::env::var_os("KERFRAME_FFMPEG") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return path;
        }
    }
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let mut prefixes = Vec::new();
    if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX")
        && !prefix.is_empty()
    {
        prefixes.push(PathBuf::from(prefix));
    }
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        prefixes.push(
            PathBuf::from(local_app_data)
                .join("kerframe")
                .join("ffmpeg8"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        prefixes.push(home.join(".local/share/kerframe/ffmpeg8"));
        prefixes.push(home.join("ffmpeg8"));
    }
    prefixes.push(PathBuf::from("/opt/ffmpeg8"));
    prefixes.push(PathBuf::from("/opt/homebrew/opt/ffmpeg@8"));
    prefixes.push(PathBuf::from("/usr/local/opt/ffmpeg@8"));
    for prefix in prefixes {
        let candidate = prefix.join("bin").join(&name);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

#[cfg(target_os = "linux")]
fn apply_linux_library_path(command: &mut Command, program: &Path) {
    let Some(bin_dir) = program.parent() else {
        return;
    };
    if bin_dir.file_name() != Some(std::ffi::OsStr::new("bin")) {
        return;
    }
    let Some(prefix) = bin_dir.parent() else {
        return;
    };
    if prefix.as_os_str().is_empty() {
        return;
    }
    let lib_dir = prefix.join("lib");
    if !lib_dir.is_dir()
        || lib_dir.as_path() == Path::new("/usr/lib")
        || lib_dir.as_path() == Path::new("/usr/lib64")
        || lib_dir.as_path() == Path::new("/usr/local/lib")
    {
        return;
    }
    let mut entries = vec![lib_dir];
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH")
        && !existing.is_empty()
    {
        entries.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(entries) {
        command.env("LD_LIBRARY_PATH", joined);
    }
}

fn ffmpeg_command() -> Command {
    let program = ffmpeg_bin();
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(&program);
        apply_linux_library_path(&mut command, &program);
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new(&program)
    }
}

fn make_video_fixture(dir: &Path) -> Option<PathBuf> {
    let output = dir.join("timeline-video.mp4");
    let candidates: &[&[&str]] = &[
        &["-c:v", "libx264", "-preset", "ultrafast"],
        &["-c:v", "libopenh264", "-b:v", "2M"],
        &["-c:v", "h264_videotoolbox", "-b:v", "2M"],
    ];
    for candidate in candidates {
        let mut command = ffmpeg_command();
        command
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=2",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-pix_fmt",
                "yuv420p",
            ])
            .args(*candidate)
            .arg(&output);
        if command.status().is_ok_and(|status| status.success()) {
            return Some(output);
        }
    }
    None
}

fn online_asset(id: &str, path: &Path) -> Option<Asset> {
    let probe = probe_file(path).ok()?;
    let mut asset = asset_from_probe(AssetId::from(id), path, path.parent()?, &probe);
    asset.status = AssetStatus::Online;
    Some(asset)
}

fn pump_until(
    service: &TimelineMediaService,
    project: &Project,
    viewport: &TimelineViewport,
    deadline: &crate::test_support::Deadline,
    mut ready: impl FnMut() -> bool,
) -> bool {
    while !deadline.expired() {
        if service.has_events() {
            let _ = service.process_ready_events();
        }
        service.sync_visible(1, project, None, viewport, 800.0, 300.0, 1.0, 1.0);
        if ready() {
            return true;
        }
        crate::test_support::pause(Duration::from_millis(5));
    }
    false
}

#[test]
fn service_starts_empty_and_resets_session() {
    let service = TimelineMediaService::new();
    service.reset_project(7);
    assert_eq!(service.session(), 7);
    assert!(!service.has_events());
    assert_eq!(service.pending_counts(), (0, 0));
}

struct RealMediaFixture {
    _dir: tempfile::TempDir,
    cache_root: PathBuf,
    project: Project,
    snapshot: kerframe_core::ProjectSnapshot,
    tokens: kerframe_design::theme::ThemeTokens,
    viewport: TimelineViewport,
    video_path: PathBuf,
}

impl RealMediaFixture {
    fn new() -> Option<Self> {
        let dir = tempfile::tempdir().ok()?;
        let video_path = make_video_fixture(dir.path())?;
        let audio_path = fixture_audio_path();
        if !audio_path.is_file() {
            return None;
        }
        let video_asset = online_asset("video", &video_path)?;
        let audio_asset = online_asset("audio", &audio_path)?;
        let audio_stream = audio_asset
            .metadata
            .audio_streams
            .last()
            .map(|stream| stream.stream_index)
            .unwrap_or(0);
        let mut project = Project::new(CanvasSettings::default());
        project
            .assets
            .insert(video_asset.id.clone(), Arc::new(video_asset.clone()));
        project
            .assets
            .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
        let mut video_track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
        video_track.push_clip(Clip::new_media(
            ClipId::from("vclip"),
            video_asset.id,
            0,
            0,
            2_000_000,
        ));
        let mut audio_track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
        let mut audio_clip =
            Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
        audio_clip.audio.stream_index = audio_stream;
        audio_track.push_clip(audio_clip);
        project.push_track(video_track);
        project.push_track(audio_track);
        let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
        let cache_root = dir.path().join("cache");
        let snapshot = kerframe_core::ProjectSnapshot::new(0, project.clone());
        let registry = kerframe_design::theme::ThemeRegistry::builtin();
        let tokens = registry
            .resolve(
                kerframe_design::theme::DEFAULT_THEME_ID,
                &Default::default(),
            )
            .expect("tokens");
        Some(Self {
            _dir: dir,
            cache_root,
            project,
            snapshot,
            tokens,
            viewport,
            video_path,
        })
    }
}

fn tpack_paths(cache_root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(cache_root.join("thumbnails"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("tpack"))
                .collect()
        })
        .unwrap_or_default()
}

fn filmstrip_ready(frame: &TimelineGpuFrame) -> bool {
    frame
        .filmstrip
        .as_ref()
        .is_some_and(|filmstrip| !filmstrip.tiles().is_empty())
}

#[test]
fn real_media_peaks_and_filmstrip_populate_frame_cache_and_invalidate() {
    let Some(fixture) = RealMediaFixture::new() else {
        return;
    };
    let cache_root = &fixture.cache_root;
    let project = &fixture.project;
    let snapshot = &fixture.snapshot;
    let tokens = &fixture.tokens;
    let viewport = &fixture.viewport;
    let service = TimelineMediaService::with_cache_root(cache_root, 1);
    let deadline = crate::test_support::deadline(Duration::from_secs(30));
    let ready = pump_until(&service, project, viewport, &deadline, || {
        let frame = service.build_gpu_frame(snapshot, tokens, viewport, 800.0, 300.0);
        frame.peaks.as_ref().is_some_and(|peaks| peaks.count() > 0) && filmstrip_ready(&frame)
    });
    assert!(ready, "visible peaks and filmstrip tiles must arrive");
    // A 1px resize changes slot durations/targets; cached keyframes already in the atlas must
    // be drawn immediately without cancelling/restarting thumbnail workers or rereading .tpack.
    let resized_viewport = TimelineViewport::new(0, 3_000_000, 801.0).expect("resized viewport");
    service.sync_visible(1, project, None, &resized_viewport, 801.0, 300.0, 1.0, 1.0);
    assert_eq!(
        service.pending_counts().1,
        0,
        "resize within cached keyframes must not schedule new thumbnail batches"
    );
    let resized = service.build_gpu_frame(snapshot, tokens, &resized_viewport, 801.0, 300.0);
    assert!(
        filmstrip_ready(&resized),
        "filmstrip stays visible after resize"
    );
    let tiles = tpack_paths(cache_root);
    assert!(!tiles.is_empty(), ".tpack cache files must be written");

    // Project switch with the same clip/asset IDs resets the in-memory state and forces a
    // fresh fingerprint discovery/load; stale results cannot populate the new session.
    let service_b = TimelineMediaService::with_cache_root(cache_root, 2);
    service_b.reset_project(2);
    let deadline = crate::test_support::deadline(Duration::from_secs(30));
    let ready_b = pump_until(&service_b, project, viewport, &deadline, || {
        let frame = service_b.build_gpu_frame(snapshot, tokens, viewport, 800.0, 300.0);
        filmstrip_ready(&frame)
    });
    assert!(
        ready_b,
        "reopen project should reuse .tpack without failing"
    );
    let tpack_count_after_reopen = tpack_paths(cache_root).len();
    assert_eq!(
        tpack_count_after_reopen,
        tiles.len(),
        "reopening the same project must not require new tile files"
    );

    // Replacing the source file under the same AssetId invalidates the cached fingerprint
    // and requests new `.tpack` tiles instead of reusing the old source's tiles.
    let replacement_path = fixture._dir.path().join("timeline-video-replacement.mp4");
    std::fs::copy(&fixture.video_path, &replacement_path).expect("copy video fixture");
    let Some(replacement_asset) = online_asset("video", &replacement_path) else {
        return;
    };
    let mut replaced = project.clone();
    replaced
        .assets
        .insert(replacement_asset.id.clone(), Arc::new(replacement_asset));
    let replaced_snapshot = kerframe_core::ProjectSnapshot::new(1, replaced.clone());
    let deadline = crate::test_support::deadline(Duration::from_secs(30));
    let ready_replaced = pump_until(&service_b, &replaced, viewport, &deadline, || {
        let frame = service_b.build_gpu_frame(&replaced_snapshot, tokens, viewport, 800.0, 300.0);
        filmstrip_ready(&frame)
    });
    assert!(
        ready_replaced,
        "replacement source must invalidate old tiles"
    );
    let tpack_count_after_replace = tpack_paths(cache_root).len();
    assert!(
        tpack_count_after_replace > tiles.len(),
        "new fingerprint must produce a fresh .tpack key"
    );

    // MissingMedia asset is skipped without scheduling work or showing stale GPU content.
    let mut missing = project.clone();
    let mut missing_assets = BTreeMap::new();
    for (id, asset) in &missing.assets {
        let mut asset = (**asset).clone();
        asset.status = AssetStatus::MissingMedia;
        missing_assets.insert(id.clone(), Arc::new(asset));
    }
    missing.assets = missing_assets;
    service_b.sync_visible(2, &missing, None, viewport, 800.0, 300.0, 1.0, 1.0);
    assert_eq!(service_b.pending_counts(), (0, 0));
}

#[tokio::test]
async fn paused_worker_result_wakes_notify_without_polling() {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let audio_path = fixture_audio_path();
    if !audio_path.is_file() {
        return;
    }
    let Some(audio_asset) = online_asset("audio", &audio_path) else {
        return;
    };
    let stream = audio_asset
        .metadata
        .audio_streams
        .first()
        .map(|stream| stream.stream_index)
        .unwrap_or(0);
    let mut project = Project::new(CanvasSettings::default());
    project
        .assets
        .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
    let mut track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
    let mut clip = Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
    clip.audio.stream_index = stream;
    track.push_clip(clip);
    project.push_track(track);
    let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
    let service = TimelineMediaService::with_cache_root(dir.path(), 9);
    service.sync_visible(9, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
    assert!(service.pending_counts().0 > 0);
    let wake = async {
        loop {
            let notify = service.subscribe_notify();
            let notified = notify.notified();
            if service.has_events() {
                break true;
            }
            notified.await;
        }
    };
    let woken = tokio::time::timeout(Duration::from_secs(20), wake)
        .await
        .unwrap_or(false);
    assert!(woken, "worker completion must wake paused UI via Notify");
    assert!(
        service.take_wake(),
        "one event push must leave one wake token for the subscription"
    );
    assert!(
        !service.take_wake(),
        "wake token is consumed once even while events await draining, preventing busy-spin"
    );
    assert!(service.has_events());
    assert!(service.process_ready_events());
}

#[test]
fn filmstrip_plans_respect_source_in_speed_pan_zoom_and_ui_scale() {
    use super::filmstrip_slot_plans;
    use iced::Rectangle;
    let mut clip = Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("asset"),
        1_000_000,
        500_000,
        1_000_000,
    );
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let viewport = TimelineViewport::new(0, 3_000_000, 600.0).expect("viewport");
    let plans = filmstrip_slot_plans(
        &clip,
        1_250_000,
        1_750_000,
        &viewport,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 90.0,
        },
        1.0,
        false,
    );
    assert!(!plans.is_empty());
    assert_eq!(plans[0].target_source_pts_us, 500_000);
    assert_eq!(
        plans[0].timeline_end_us, 1_800_000,
        "slot end stays unclipped for UV cropping at clip/viewport edges"
    );
    assert!(plans.iter().all(|plan| plan.timeline_start_us >= 1_000_000));
    assert!(
        plans
            .iter()
            .all(|plan| plan.target_source_pts_us >= 500_000)
    );
}

#[test]
fn thumb_resolution_limit_evicts_unwanted_keys_even_when_zero_is_wanted() {
    use super::{
        AssetMediaState, MAX_RESOLVED_TARGETS_PER_ASSET, ThumbResolution, TimelineMediaState,
    };
    let mut state = TimelineMediaState::new(1);
    let asset_id = AssetId::from("asset");
    state
        .states
        .insert(asset_id.clone(), AssetMediaState::new(1));
    state.wanted_thumbnails.insert((asset_id.clone(), 0));
    for index in 0..(MAX_RESOLVED_TARGETS_PER_ASSET + 16) {
        let target = if index == MAX_RESOLVED_TARGETS_PER_ASSET + 8 {
            0
        } else {
            (index as i64 + 1) * 1_000
        };
        let _ = state.record_thumb_resolution(&asset_id, target, ThumbResolution::Failed);
    }
    let asset = state.states.get(&asset_id).expect("asset state");
    assert!(asset.thumb_resolved.contains_key(&0));
    assert!(asset.thumb_resolved.len() <= MAX_RESOLVED_TARGETS_PER_ASSET);
}

#[test]
fn prune_acked_tile_updates_drops_snapshot_tile_copies_after_upload() {
    use super::TimelineMediaState;
    use crate::gpu_primitives::{ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripTileUpdate};
    use std::sync::Arc;
    let mut state = TimelineMediaState::new(1);
    let update = FilmstripTileUpdate::new(
        0,
        0,
        5,
        Arc::from(vec![0u8; ATLAS_TILE_BYTES].into_boxed_slice()),
    );
    state.tile_updates_by_slot.insert(0, update.clone());
    state.tile_generation_high = 5;
    state.atlas_snapshot =
        FilmstripAtlas::new(5, vec![update]).with_ack(Arc::clone(&state.tile_upload_ack));
    state
        .tile_upload_ack
        .store(5, std::sync::atomic::Ordering::Release);
    state.prune_acked_tile_updates();
    assert!(state.tile_updates_by_slot.is_empty());
    assert!(state.atlas_snapshot.tiles.is_empty());
}

struct TenTrackFixture {
    snapshot: kerframe_core::ProjectSnapshot,
    tokens: kerframe_design::theme::ThemeTokens,
    service: TimelineMediaService,
}

impl TenTrackFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let asset_id = AssetId::from("tone");
        let mut project = Project::new(CanvasSettings::default());
        let mut asset = Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "tone.wav",
            "",
            AssetMetadata {
                duration_us: 12_000_000,
                ..AssetMetadata::default()
            },
        );
        asset.status = AssetStatus::Online;
        project.assets.insert(asset_id.clone(), Arc::new(asset));
        for index in 0..10usize {
            let mut track = Track::new(
                TrackId::from(format!("a{index}")),
                TrackKind::Audio,
                format!("Audio {index}"),
            );
            track.push_clip(Clip::new_media(
                ClipId::from(format!("clip-{index}")),
                asset_id.clone(),
                0,
                0,
                12_000_000,
            ));
            project.push_track(track);
        }
        let snapshot = kerframe_core::ProjectSnapshot::new(1, project);
        let registry = kerframe_design::theme::ThemeRegistry::builtin();
        let tokens = registry.resolve(
            kerframe_design::theme::DEFAULT_THEME_ID,
            &Default::default(),
        )?;
        let service = TimelineMediaService::new();
        {
            let mut state = service.inner.state.lock().map_err(|_| "state poisoned")?;
            state.session = 1;
            let mut asset_state = AssetMediaState::new(1);
            asset_state.fingerprint = Some(AssetFingerprint(42));
            let blocks: Vec<PeakBlock> = (0..1200)
                .map(|index| {
                    let bar = index as i16;
                    PeakBlock::new(-(bar % 7) * 3000, (bar % 5) * 4000)
                })
                .collect();
            asset_state.peaks.insert(
                PeaksLevelKey {
                    stream_index: 0,
                    step_ms: super::TIMELINE_PEAK_STEP_MS,
                    desired_level: 0,
                },
                Arc::new(PeaksLevel {
                    rms: Default::default(),
                    asset_fingerprint: AssetFingerprint(42),
                    header: PeaksHeader {
                        version: 1,
                        header_size: 72,
                        step_ms: super::TIMELINE_PEAK_STEP_MS,
                        count: 1200,
                        level_count: 1,
                        channels: 2,
                        sample_rate: 48_000,
                        path_hash: [0; 8],
                        file_size: 1,
                        mtime_ns: 0,
                        dev: 0,
                        ino: 0,
                        total_samples: 576_000,
                    },
                    level: 0,
                    blocks,
                }),
            );
            for level in asset_state.peaks.values_mut() {
                let rms = &mut Arc::get_mut(level).ok_or("shared peak fixture")?.rms;
                rms.duration_us = 12_000_000;
                rms.codes = vec![0; 2400];
                rms.codes[199..201].fill(180);
            }
            state.states.insert(asset_id, asset_state);
        }
        Ok(Self {
            snapshot,
            tokens,
            service,
        })
    }

    fn frame(&self, viewport: &TimelineViewport) -> Arc<TimelineGpuFrame> {
        self.service
            .build_gpu_frame(&self.snapshot, &self.tokens, viewport, 1200.0, 600.0)
    }
}

#[test]
fn ten_zoomed_audio_tracks_emit_one_bounded_instanced_peak_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TenTrackFixture::new()?;
    // Zoom to the full 12s clip over 1200px: 1200 10ms bars per track, 10 tracks.
    let viewport = TimelineViewport::new(0, 12_000_000, 1200.0)?;
    let frame = fixture.frame(&viewport);
    let peaks = frame.peaks.as_ref().ok_or("peaks primitive")?;
    assert_eq!(peaks.count(), 12_000);
    assert_eq!(peaks.bars().len(), 12_000);
    assert!(
        peaks.bars().iter().all(|bar| bar.rect[2] > bar.rect[0]
            && bar.rect[1] > bar.rect[3]
            && bar.rect[0] >= -1.001
            && bar.rect[2] <= 1.001),
        "instanced bars stay inside clip/viewport bounds"
    );
    let cached = fixture.frame(&viewport);
    assert!(
        Arc::ptr_eq(&frame, &cached),
        "unchanged zoom/viewport reuses the cached GPU frame without re-encoding"
    );
    let mut recolored = fixture.tokens.clone();
    recolored.nle.waveform_fill.a ^= 1;
    let changed =
        fixture
            .service
            .build_gpu_frame(&fixture.snapshot, &recolored, &viewport, 1200.0, 600.0);
    assert!(!Arc::ptr_eq(&frame, &changed));
    fixture.service.set_waveform_style(WaveformStyle::Rectified);
    let rectified =
        fixture
            .service
            .build_gpu_frame(&fixture.snapshot, &recolored, &viewport, 1200.0, 600.0);
    assert!(
        !Arc::ptr_eq(&changed, &rectified),
        "waveform style change invalidates the cached GPU frame"
    );
    assert_eq!(
        rectified
            .peaks
            .as_ref()
            .map(crate::gpu_primitives::PeaksPrimitive::style),
        Some(WaveformStyle::Rectified)
    );
    let rectified_cached =
        fixture
            .service
            .build_gpu_frame(&fixture.snapshot, &recolored, &viewport, 1200.0, 600.0);
    assert!(Arc::ptr_eq(&rectified, &rectified_cached));
    Ok(())
}

#[test]
fn zoomed_audio_peak_frame_tracks_bar_count_and_track_height_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TenTrackFixture::new()?;
    fixture.service.set_waveform_style(WaveformStyle::Bipolar);
    // Zoomed in to 1s over 1200px: only 100 source bars per track are encoded (1000 total).
    let zoomed = TimelineViewport::new(0, 1_000_000, 1200.0)?;
    let frame = fixture.frame(&zoomed);
    assert_eq!(
        frame
            .peaks
            .as_ref()
            .map(crate::gpu_primitives::PeaksPrimitive::count),
        Some(1000)
    );
    // Track height changes must invalidate the GPU frame even when canvas bounds, zoom and
    // project revision stay identical.
    let taller = zoomed.with_track_heights(vec![84.0; 10]);
    let taller_frame = fixture.frame(&taller);
    assert!(
        !Arc::ptr_eq(&frame, &taller_frame),
        "changed per-track heights must rebuild the cached peaks/filmstrip frame"
    );
    let taller_cached = fixture.frame(&taller);
    assert!(
        Arc::ptr_eq(&taller_frame, &taller_cached),
        "unchanged per-track heights must reuse the cached frame"
    );
    let even_taller = zoomed.with_track_heights(vec![140.0; 10]);
    let even_taller_frame = fixture.frame(&even_taller);
    assert!(
        !Arc::ptr_eq(&taller_frame, &even_taller_frame),
        "different per-track heights at the same bounds must not reuse the cached frame"
    );
    Ok(())
}

#[test]
fn stale_thumbnail_session_generation_and_fingerprint_results_are_discarded()
-> Result<(), Box<dyn std::error::Error>> {
    let asset_id = AssetId::from("asset");
    let fingerprint = AssetFingerprint(10);
    let tile = Arc::new(ThumbnailTile {
        asset_fingerprint: fingerprint,
        stream_index: 0,
        pts_us: 0,
        rgba: Arc::from(vec![7u8; crate::gpu_primitives::ATLAS_TILE_BYTES].into_boxed_slice()),
    });
    let batch = ThumbnailBatchResult {
        asset_id: asset_id.clone(),
        asset_fingerprint: fingerprint,
        stream_index: 0,
        entries: vec![ThumbnailEntry {
            requested_pts_us: 0,
            keyframe_pts_us: 0,
            tile,
            from_cache: false,
        }],
        failures: Vec::new(),
        keyframe_pts: vec![0],
        decoded_keyframes: 1,
        cached_keyframes: 0,
    };
    let mut state = TimelineMediaState::new(2);
    let mut asset_state = AssetMediaState::new(3);
    asset_state.fingerprint = Some(fingerprint);
    state.states.insert(asset_id.clone(), asset_state);
    state.wanted_thumbnails.insert((asset_id.clone(), 0));

    // Old project session result arriving after reset/switch.
    state.pending_thumbnails.insert(
        1,
        PendingThumbnail {
            session: 1,
            asset_id: asset_id.clone(),
            generation: 3,
            expected_fingerprint: Some(fingerprint),
            targets: vec![0],
            cancel: None,
        },
    );
    state.apply_thumbnail_event(1, Ok(batch.clone()));
    assert!(state.atlas.is_empty());

    // Old asset generation (source replacement) result for the current session.
    state.pending_thumbnails.insert(
        2,
        PendingThumbnail {
            session: 2,
            asset_id: asset_id.clone(),
            generation: 2,
            expected_fingerprint: Some(fingerprint),
            targets: vec![0],
            cancel: None,
        },
    );
    state.apply_thumbnail_event(2, Ok(batch.clone()));
    assert!(state.atlas.is_empty());

    let old = AssetFingerprint(9);
    let pending = || PendingThumbnail {
        session: 2,
        asset_id: asset_id.clone(),
        generation: 3,
        expected_fingerprint: Some(old),
        targets: vec![0],
        cancel: None,
    };
    let mut stale = batch.clone();
    stale.asset_fingerprint = old;
    state.pending_thumbnails.insert(3, pending());
    state.apply_thumbnail_event(3, Ok(stale));
    assert_eq!(state.states[&asset_id].fingerprint, Some(fingerprint));
    assert_eq!(state.states[&asset_id].generation, 3);
    assert!(state.atlas.is_empty());
    state
        .states
        .get_mut(&asset_id)
        .ok_or("asset state")?
        .fingerprint = Some(old);
    state.pending_thumbnails.insert(4, pending());
    state.apply_thumbnail_event(4, Ok(batch));
    assert!(state.atlas.is_empty());
    let replaced = state.states.get(&asset_id).ok_or("asset state")?;
    assert_eq!(replaced.fingerprint, Some(fingerprint));
    assert_ne!(
        replaced.generation, 3,
        "fingerprint mismatch bumps generation"
    );
    assert!(!state.wanted_thumbnails.contains(&(asset_id, 0)));
    Ok(())
}

#[test]
fn stale_peak_session_generation_and_fingerprint_results_are_discarded()
-> Result<(), Box<dyn std::error::Error>> {
    let asset_id = AssetId::from("asset");
    let fingerprint = AssetFingerprint(10);
    let old = AssetFingerprint(9);
    let key = PeaksLevelKey {
        stream_index: 0,
        step_ms: 10,
        desired_level: 0,
    };
    let level = PeaksLevel {
        rms: Default::default(),
        asset_fingerprint: fingerprint,
        header: PeaksHeader {
            version: 1,
            header_size: 72,
            step_ms: 10,
            count: 1,
            level_count: 1,
            channels: 2,
            sample_rate: 48_000,
            path_hash: [0; 8],
            file_size: 1,
            mtime_ns: 0,
            dev: 0,
            ino: 0,
            total_samples: 480,
        },
        level: 0,
        blocks: vec![PeakBlock::new(-100, 100)],
    };
    let mut peaks_state = TimelineMediaState::new(5);
    peaks_state
        .states
        .insert(asset_id.clone(), AssetMediaState::new(4));
    peaks_state.pending_peaks.insert(
        11,
        PendingPeak {
            session: 4,
            asset_id: asset_id.clone(),
            generation: 4,
            expected_fingerprint: Some(fingerprint),
            key,
        },
    );
    peaks_state.apply_peak_event(11, Ok(level.clone()));
    assert!(peaks_state.states[&asset_id].peaks.is_empty());
    peaks_state.pending_peaks.insert(
        12,
        PendingPeak {
            session: 5,
            asset_id: asset_id.clone(),
            generation: 3,
            expected_fingerprint: Some(fingerprint),
            key,
        },
    );
    peaks_state.apply_peak_event(12, Ok(level.clone()));
    assert!(peaks_state.states[&asset_id].peaks.is_empty());
    peaks_state.pending_peaks.insert(
        13,
        PendingPeak {
            session: 5,
            asset_id: asset_id.clone(),
            generation: 4,
            expected_fingerprint: Some(old),
            key,
        },
    );
    peaks_state.apply_peak_event(13, Ok(level.clone()));
    let generation = peaks_state.states[&asset_id].generation;
    let mut stale_level = level;
    stale_level.asset_fingerprint = old;
    peaks_state.pending_peaks.insert(
        14,
        PendingPeak {
            session: 5,
            asset_id: asset_id.clone(),
            generation,
            expected_fingerprint: Some(old),
            key,
        },
    );
    peaks_state.apply_peak_event(14, Ok(stale_level));
    assert_eq!(peaks_state.states[&asset_id].generation, generation);
    assert_eq!(peaks_state.states[&asset_id].fingerprint, Some(fingerprint));
    assert_ne!(peaks_state.states[&asset_id].generation, 4);
    assert!(peaks_state.states[&asset_id].peaks.is_empty());
    assert!(peaks_state.pending_peaks.is_empty());
    Ok(())
}

#[test]
fn reset_project_discards_late_results_from_old_session() {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let audio_path = fixture_audio_path();
    if !audio_path.is_file() {
        return;
    }
    let Some(audio_asset) = online_asset("audio", &audio_path) else {
        return;
    };
    let stream = audio_asset
        .metadata
        .audio_streams
        .first()
        .map(|stream| stream.stream_index)
        .unwrap_or(0);
    let mut project = Project::new(CanvasSettings::default());
    project
        .assets
        .insert(audio_asset.id.clone(), Arc::new(audio_asset.clone()));
    let mut track = Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio");
    let mut clip = Clip::new_media(ClipId::from("aclip"), audio_asset.id, 0, 0, 3_000_000);
    clip.audio.stream_index = stream;
    track.push_clip(clip);
    project.push_track(track);
    let viewport = TimelineViewport::new(0, 3_000_000, 800.0).expect("viewport");
    let service = TimelineMediaService::with_cache_root(dir.path(), 1);
    service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
    assert!(service.pending_counts().0 > 0);
    service.reset_project(2);
    assert_eq!(service.session(), 2);
    assert_eq!(service.pending_counts(), (0, 0));
    // Wait for the old worker to finish and try to publish; the event must be ignored.
    let deadline = crate::test_support::deadline(Duration::from_secs(20));
    while !deadline.expired() && !service.has_events() {
        crate::test_support::pause(Duration::from_millis(5));
    }
    let _ = service.process_ready_events();
    let snapshot = kerframe_core::ProjectSnapshot::new(0, project.clone());
    let registry = kerframe_design::theme::ThemeRegistry::builtin();
    let tokens = registry
        .resolve(
            kerframe_design::theme::DEFAULT_THEME_ID,
            &Default::default(),
        )
        .expect("tokens");
    let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
    assert!(frame.peaks.is_none());
    assert_eq!(service.session(), 2);
}

#[test]
fn hiding_timeline_thumbnails_skips_and_cancels_thumbnail_jobs() {
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let Some(video_path) = make_video_fixture(dir.path()) else {
        return;
    };
    let Some(video_asset) = online_asset("video", &video_path) else {
        return;
    };
    let mut project = Project::new(CanvasSettings::default());
    project
        .assets
        .insert(video_asset.id.clone(), Arc::new(video_asset.clone()));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "Video");
    track.push_clip(Clip::new_media(
        ClipId::from("vclip"),
        video_asset.id,
        0,
        0,
        2_000_000,
    ));
    project.push_track(track);
    let viewport = TimelineViewport::new(0, 2_000_000, 800.0).expect("viewport");
    let service = TimelineMediaService::with_cache_root(dir.path(), 1);
    service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
    assert!(
        service.pending_counts().1 > 0,
        "thumbnails are requested by default"
    );
    service.set_show_thumbnails(false);
    assert_eq!(
        service.pending_counts().1,
        0,
        "hiding thumbnails cancels queued thumbnail batches"
    );
    service.sync_visible(1, &project, None, &viewport, 800.0, 300.0, 1.0, 1.0);
    assert_eq!(service.pending_counts().1, 0);
    let snapshot = kerframe_core::ProjectSnapshot::new(0, project);
    let registry = kerframe_design::theme::ThemeRegistry::builtin();
    let tokens = registry
        .resolve(
            kerframe_design::theme::DEFAULT_THEME_ID,
            &Default::default(),
        )
        .expect("tokens");
    let frame = service.build_gpu_frame(&snapshot, &tokens, &viewport, 800.0, 300.0);
    assert!(frame.filmstrip.is_none());
    service.set_show_thumbnails(true);
    service.sync_visible(
        1,
        &snapshot.project().clone(),
        None,
        &viewport,
        800.0,
        300.0,
        1.0,
        1.0,
    );
    assert!(service.pending_counts().1 > 0);
}

#[test]
fn razor_checks_audible_source_time_for_the_selected_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TenTrackFixture::new()?;
    let mut clip = (*fixture.snapshot.project().timeline.tracks[0].clips[0]).clone();
    clip.timeline_start = 3_000_000;
    clip.source_in = 500_000;
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };

    assert!(fixture.service.audible_cut(&clip, 3_250_000));
    assert!(!fixture.service.audible_cut(&clip, 3_300_000));
    clip.audio.enabled = false;
    assert!(!fixture.service.audible_cut(&clip, 3_250_000));
    clip.audio.enabled = true;
    clip.audio.stream_index = 1;
    assert!(!fixture.service.audible_cut(&clip, 3_250_000));
    Ok(())
}
