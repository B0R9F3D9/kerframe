//! Shared fixtures and helper functions for the deep `kerframe-core` integration test suite.
//!
//! Every helper builds valid project state or wraps engine calls so individual test modules stay
//! focused on behavior assertions rather than setup boilerplate.

#![expect(
    clippy::panic,
    unused_imports,
    dead_code,
    reason = "shared fixtures are consumed selectively by multiple test binaries"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) use std::collections::BTreeSet;
pub(crate) use std::sync::Arc;

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory: unique per process/counter and removed on drop, even on panic.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        let unique = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kerframe-core-{tag}-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap_or_else(|error| {
            panic!("failed to create temp dir {}: {error}", path.display())
        });
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, ApplyOutcome, Asset, AssetId, AssetKind,
    AssetMetadata, AssetStatus, AudioStreamInfo, BlendMode, CanvasSettings, ChangedEntities, Clip,
    ClipContent, ClipId, ColorSpace, CompoundId, CoreError, Crop, EditCommand, EditSource, Effect,
    EffectId, EffectKind, EffectParam, Interpolation, Keyframe, LayerParam, PixelFormat, Project,
    ProjectEngine, ProjectEvent, ProjectMetadata, PropertyChange, Rational, Rgba, TextClipData,
    TextStyle, TimeRemap, Track, TrackId, TrackKind, Transaction, TrimEdge, Vec2, WordTiming,
    online_asset,
};

pub(crate) fn canvas() -> CanvasSettings {
    CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    }
}

pub(crate) fn video_metadata(duration_us: i64) -> AssetMetadata {
    AssetMetadata {
        duration_us,
        width: 640,
        height: 360,
        fps: Some(Rational::new(30, 1)),
        pixel_format: PixelFormat::Yuv420p,
        video_codec: Some("h264".to_owned()),
        ..AssetMetadata::default()
    }
}

pub(crate) fn audio_stream(stream_index: u32) -> AudioStreamInfo {
    AudioStreamInfo {
        stream_index,
        codec: "aac".to_owned(),
        sample_rate: 48_000,
        channels: 2,
        language: None,
    }
}

pub(crate) fn video_asset(id: &str, duration_us: i64) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        video_metadata(duration_us),
    )
}

pub(crate) fn audio_asset(id: &str, duration_us: i64, stream_index: u32) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Audio,
        format!("{id}.wav"),
        format!("/media/{id}.wav"),
        AssetMetadata {
            duration_us,
            audio_streams: vec![audio_stream(stream_index)],
            ..AssetMetadata::default()
        },
    )
}

pub(crate) fn multi_stream_video_asset(
    id: &str,
    duration_us: i64,
    stream_indices: &[u32],
) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mkv"),
        format!("/media/{id}.mkv"),
        AssetMetadata {
            duration_us,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(30, 1)),
            pixel_format: PixelFormat::Yuv420p,
            video_codec: Some("h264".to_owned()),
            audio_streams: stream_indices
                .iter()
                .map(|index| audio_stream(*index))
                .collect(),
            ..AssetMetadata::default()
        },
    )
}

pub(crate) fn image_asset(id: &str) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Image,
        format!("{id}.png"),
        format!("/media/{id}.png"),
        AssetMetadata {
            width: 320,
            height: 180,
            pixel_format: PixelFormat::Rgba,
            has_alpha: true,
            ..AssetMetadata::default()
        },
    )
}

pub(crate) fn image_sequence_asset(id: &str, duration_us: i64) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::ImageSequence,
        format!("{id}/frame_%04d.png"),
        format!("/media/{id}/frame_%04d.png"),
        AssetMetadata {
            duration_us,
            width: 320,
            height: 180,
            fps: Some(Rational::new(24, 1)),
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    )
}

pub(crate) fn track(id: &str, kind: TrackKind) -> Track {
    Track::new(TrackId::from(id), kind, id)
}

pub(crate) fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper is only called from #[test] functions"
)]
pub(crate) fn engine_with(commands: Vec<EditCommand>) -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    if !commands.is_empty() {
        engine.apply(tx("setup", commands)).unwrap();
    }
    engine
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper is only called from #[test] functions"
)]
pub(crate) fn apply(
    engine: &mut ProjectEngine,
    label: &str,
    commands: Vec<EditCommand>,
) -> ApplyOutcome {
    engine.apply(tx(label, commands)).unwrap()
}

pub(crate) fn changed_of(outcome: &ApplyOutcome) -> &ChangedEntities {
    match &outcome.event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        }
        | ProjectEvent::Undone {
            changed_entities, ..
        }
        | ProjectEvent::Redone {
            changed_entities, ..
        } => changed_entities,
        ProjectEvent::HistoryJumped { .. } => panic!("HistoryJumped has no changed entities"),
        ProjectEvent::ProjectLoaded { .. } => panic!("ProjectLoaded has no changed entities"),
    }
}

pub(crate) fn expect_err(result: Result<ApplyOutcome, CoreError>) -> CoreError {
    match result {
        Ok(_) => panic!("expected transaction to be rejected"),
        Err(error) => error,
    }
}

pub(crate) fn apply_err(engine: &mut ProjectEngine, commands: Vec<EditCommand>) -> CoreError {
    expect_err(engine.apply(tx("expected failure", commands)))
}

pub(crate) fn clip_ref<'a>(engine: &'a ProjectEngine, clip_id: &str) -> &'a Clip {
    match engine.project().find_clip(&ClipId::from(clip_id)) {
        Some((_, _, clip)) => clip,
        None => panic!("clip {clip_id} missing"),
    }
}

pub(crate) fn track_ids(engine: &ProjectEngine) -> Vec<TrackId> {
    engine
        .project()
        .timeline
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .collect()
}

pub(crate) fn effect_ids(engine: &ProjectEngine, clip_id: &str) -> Vec<EffectId> {
    clip_ref(engine, clip_id)
        .effects
        .iter()
        .map(|effect| effect.id.clone())
        .collect()
}

pub(crate) fn effect_param(clip: &Clip, effect_id: &str, param: EffectParam) -> Animated<f32> {
    for effect in &clip.effects {
        if effect.id == EffectId::from(effect_id)
            && let Ok(value) = effect.kind.param(param)
        {
            return value.clone();
        }
    }
    panic!("effect {effect_id} param {param:?} missing");
}

pub(crate) fn media_clip(
    id: &str,
    asset_id: &str,
    timeline_start: i64,
    source_in: i64,
    duration: i64,
) -> Clip {
    Clip::new_media(
        ClipId::from(id),
        AssetId::from(asset_id),
        timeline_start,
        source_in,
        duration,
    )
}

pub(crate) fn plain_text_clip(id: &str, text: &str, timeline_start: i64, duration: i64) -> Clip {
    Clip::new_text(
        ClipId::from(id),
        TextClipData::plain(text),
        timeline_start,
        duration,
    )
}

pub(crate) fn word_text_clip(
    id: &str,
    timeline_start: i64,
    duration: i64,
    words: &[(&str, i64, i64)],
) -> Clip {
    let word_list: Vec<WordTiming> = words
        .iter()
        .map(|(text, start_us, end_us)| WordTiming {
            text: (*text).to_owned(),
            start_us: *start_us,
            end_us: *end_us,
        })
        .collect();
    let full_text = word_list
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Clip::new_text(
        ClipId::from(id),
        TextClipData {
            text: full_text,
            style: TextStyle::default(),
            words: word_list,
        },
        timeline_start,
        duration,
    )
}

pub(crate) fn add_clip(track_id: &str, clip: Clip) -> EditCommand {
    EditCommand::AddClip {
        track_id: TrackId::from(track_id),
        clip: Box::new(clip),
    }
}

pub(crate) fn remove_clip(clip_id: &str) -> EditCommand {
    EditCommand::RemoveClip {
        clip_id: ClipId::from(clip_id),
    }
}

pub(crate) fn set_prop(change: PropertyChange) -> EditCommand {
    EditCommand::SetProperty { change }
}

pub(crate) fn add_kf(
    clip_id: &str,
    property: AnimatedProperty,
    time_us: i64,
    value: AnimatedValue,
) -> EditCommand {
    EditCommand::AddKeyframe {
        clip_id: ClipId::from(clip_id),
        property,
        keyframe: Keyframe::new(time_us, value, Interpolation::Linear),
    }
}

pub(crate) fn float_kf(
    clip_id: &str,
    property: AnimatedProperty,
    time_us: i64,
    value: f32,
) -> EditCommand {
    add_kf(clip_id, property, time_us, AnimatedValue::Float(value))
}

pub(crate) fn add_vec2_kf(
    clip_id: &str,
    property: AnimatedProperty,
    time_us: i64,
    value: Vec2,
) -> EditCommand {
    add_kf(clip_id, property, time_us, AnimatedValue::Vec2(value))
}

pub(crate) fn trim(clip_id: &str, edge: TrimEdge, new_boundary: i64) -> EditCommand {
    EditCommand::TrimClip {
        clip_id: ClipId::from(clip_id),
        edge,
        new_boundary,
    }
}

pub(crate) fn blur_effect(id: &str) -> Effect {
    Effect::new(
        EffectId::from(id),
        EffectKind::DualKawaseBlur {
            radius: Animated::Static(3.0),
        },
    )
}

pub(crate) fn shadow_effect(id: &str) -> Effect {
    Effect::new(
        EffectId::from(id),
        EffectKind::DropShadow {
            offset_x: Animated::Static(4.0),
            offset_y: Animated::Static(4.0),
            blur: Animated::Static(8.0),
            opacity: Animated::Static(0.5),
        },
    )
}

pub(crate) fn color_grade_effect(id: &str) -> Effect {
    Effect::new(EffectId::from(id), EffectKind::color_grade())
}

pub(crate) fn lut_asset(id: &str) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Lut,
        format!("{id}.cube"),
        format!("/media/{id}.cube"),
        AssetMetadata::default(),
    )
}

pub(crate) fn chroma_key_effect(id: &str) -> Effect {
    Effect::new(
        EffectId::from(id),
        EffectKind::ChromaKey {
            key_color: Rgba::new(0.0, 1.0, 0.0, 1.0),
            similarity: Animated::Static(0.1),
            smoothness: Animated::Static(0.1),
            spill: Animated::Static(0.5),
        },
    )
}

pub(crate) fn assert_close(actual: f32, expected: f32, epsilon: f32) {
    assert!(
        (actual - expected).abs() <= epsilon,
        "expected {expected}, got {actual}"
    );
}
