//! Import orchestration tests: existing-asset path merging and kind-safe relinking.

use std::path::Path;

use kerframe_core::settings::{MatchFirstClipPolicy, StartupBehavior};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, CanvasSettings,
    Project, Rational, TimeUs, TrackKind,
};

use crate::app::{App, EditorOptions};
use kerframe_core::settings::AppSettings as Settings;
use kerframe_design::theme::ThemeRegistry;
use kerframe_session::importing::{Destination, PreparedImport};

fn metadata(kind: AssetKind, stream_count: u32, duration_us: TimeUs) -> AssetMetadata {
    let visual = kind.is_visual();
    AssetMetadata {
        duration_us,
        width: if visual { 1920 } else { 0 },
        height: if visual { 1080 } else { 0 },
        fps: visual.then(|| Rational::new(60, 1)),
        video_codec: visual.then(|| "h264".to_owned()),
        audio_streams: (0..stream_count)
            .map(|offset| AudioStreamInfo {
                stream_index: 1 + offset,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            })
            .collect(),
        ..AssetMetadata::default()
    }
}

fn prepared(
    path: &Path,
    kind: AssetKind,
    metadata: AssetMetadata,
    relative_path: &str,
    fallback_absolute_path: &str,
) -> PreparedImport {
    PreparedImport::Media {
        path: path.to_path_buf(),
        kind,
        metadata,
        relative_path: relative_path.to_owned(),
        fallback_absolute_path: fallback_absolute_path.to_owned(),
    }
}

fn obs_app(project: Project) -> Result<App, Box<dyn std::error::Error>> {
    let mut settings = Settings::default();
    settings.general.startup = StartupBehavior::Welcome;
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

fn project_with_asset(
    id: &str,
    kind: AssetKind,
    relative_path: &str,
    fallback_absolute_path: &str,
    metadata: AssetMetadata,
) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from(id),
        kind,
        relative_path: relative_path.to_owned(),
        fallback_absolute_path: fallback_absolute_path.to_owned(),
        status: AssetStatus::Online,
        metadata,
    });
    project
}

#[test]
fn reimport_preserves_existing_paths_when_incoming_paths_are_empty()
-> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new("/tmp/obs-merge.mkv");
    let project = project_with_asset(
        "media_obs-merge",
        AssetKind::Video,
        "obs.mkv",
        "/tmp/obs-merge.mkv",
        metadata(AssetKind::Video, 3, 4_000_000),
    );
    let mut app = obs_app(project)?;
    let generation = app.project_generation;
    let updated = metadata(AssetKind::Video, 4, 5_000_000);
    let _ = app.handle_import_finished(
        generation,
        path,
        Ok(prepared(
            path,
            AssetKind::Video,
            updated.clone(),
            "",
            "/tmp/obs-merge.mkv",
        )),
        &Destination::Pool,
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let asset = snapshot
        .project()
        .assets
        .get(&AssetId::from("media_obs-merge"))
        .ok_or("asset")?;
    assert_eq!(asset.relative_path, "obs.mkv");
    assert_eq!(asset.fallback_absolute_path, "/tmp/obs-merge.mkv");
    assert_eq!(asset.metadata, updated);

    // Incoming fallback empty keeps the existing absolute path when matching by relative path.
    let project = project_with_asset(
        "media_obs-keep-abs",
        AssetKind::Video,
        "obs.mkv",
        "/tmp/obs-existing-abs.mkv",
        metadata(AssetKind::Video, 3, 4_000_000),
    );
    let mut app = obs_app(project)?;
    let generation = app.project_generation;
    let updated = metadata(AssetKind::Video, 4, 5_000_000);
    let _ = app.handle_import_finished(
        generation,
        path,
        Ok(prepared(
            path,
            AssetKind::Video,
            updated.clone(),
            "obs.mkv",
            "",
        )),
        &Destination::Pool,
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let asset = snapshot
        .project()
        .assets
        .get(&AssetId::from("media_obs-keep-abs"))
        .ok_or("asset")?;
    assert_eq!(asset.relative_path, "obs.mkv");
    assert_eq!(asset.fallback_absolute_path, "/tmp/obs-existing-abs.mkv");
    assert_eq!(asset.metadata, updated);
    Ok(())
}

#[test]
fn reimport_with_changed_asset_kind_creates_new_asset_instead_of_relinking()
-> Result<(), Box<dyn std::error::Error>> {
    let path = Path::new("/tmp/obs-kind.mkv");
    let project = project_with_asset(
        "video-asset",
        AssetKind::Video,
        "",
        "/tmp/obs-kind.mkv",
        metadata(AssetKind::Video, 4, 5_000_000),
    );
    let mut app = obs_app(project)?;
    let generation = app.project_generation;
    let audio_metadata = metadata(AssetKind::Audio, 4, 5_000_000);
    let _ = app.handle_import_finished(
        generation,
        path,
        Ok(prepared(
            path,
            AssetKind::Audio,
            audio_metadata.clone(),
            "",
            "/tmp/obs-kind.mkv",
        )),
        &Destination::Timeline(0, None),
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.assets.len(), 2);
    let original = project
        .assets
        .get(&AssetId::from("video-asset"))
        .ok_or("original asset")?;
    assert_eq!(original.kind, AssetKind::Video);
    let imported = project
        .assets
        .values()
        .find(|asset| asset.id != AssetId::from("video-asset"))
        .ok_or("imported asset")?;
    assert_eq!(imported.kind, AssetKind::Audio);
    assert_eq!(imported.metadata, audio_metadata);
    assert_eq!(project.timeline.tracks.len(), 4);
    assert!(
        project
            .timeline
            .tracks
            .iter()
            .all(|track| track.kind == TrackKind::Audio)
    );
    Ok(())
}
