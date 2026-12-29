//! Core data model, edit transactions, undo/redo engine, persistence helpers and shared DTOs
//! for Kerframe.
//!
//! `kerframe-core` has no internal crate dependencies and performs no GPU, FFmpeg, network or
//! audio-device work. The only filesystem code lives in [`persistence`] and is limited to
//! loading and atomically saving `.kerframe.json`; [`ProjectEngine::apply`] is pure.
//!
//! # Quick start
//!
//! ```
//! use kerframe_core::{
//!     CanvasSettings, ColorSpace, EditCommand, EditSource, Project, ProjectEngine, Rational,
//!     Track, TrackId, TrackKind, Transaction,
//! };
//!
//! let canvas = CanvasSettings {
//!     width: 640,
//!     height: 360,
//!     fps: Rational::new(30, 1),
//!     sample_rate: 48_000,
//!     color_space: ColorSpace::Bt709,
//! };
//! let mut engine = ProjectEngine::new(Project::new(canvas))?;
//! engine.apply(Transaction::new(
//!     "add video track",
//!     EditSource::Human,
//!     vec![EditCommand::AddTrack {
//!         track: Track::new(TrackId::from("t1"), TrackKind::Video, "Video 1"),
//!     }],
//! ))?;
//! assert_eq!(engine.revision(), 1);
//! assert!(engine.can_undo());
//! # Ok::<(), kerframe_core::CoreError>(())
//! ```
//!
//! Key modules:
//! - [`model`] — [`Project`], [`Clip`], [`Asset`], [`Track`] and validation rules;
//! - [`geometry`] — normalized coordinates, [`Animated`] properties and easing curves;
//! - [`command`] — serializable [`EditCommand`] values and internal undo operations;
//! - [`engine`] — [`ProjectEngine`] with atomic transactions, history and snapshots;
//! - [`export`] / [`media`] — shared serializable DTOs used by all crates.

#![forbid(unsafe_code)]

/// Reverse-DNS qualifier shared by `directories::ProjectDirs::from` across crates.
pub const APP_QUALIFIER: &str = "com";
/// Organization identifier shared by `directories::ProjectDirs::from` across crates.
pub const APP_ORGANIZATION: &str = "kerframe";
/// Application display name shared by `directories::ProjectDirs::from` across crates.
pub const APP_APPLICATION: &str = "Kerframe";

pub mod animation;
pub mod audio_dsp;
pub mod command;
pub mod effects;
pub mod engine;
pub mod error;
pub mod export;
pub mod geometry;
pub use model::ids;
pub mod media;
pub mod model;
pub mod persistence;
pub mod settings;
pub mod time;

pub use animation::{
    Animatable, Animated, Interpolation, Keyframe, split_animated, trim_animated_end,
    trim_animated_start, trim_audio_volume_end,
};
pub use arc_swap::ArcSwapOption;
pub use audio_dsp::{AudioEffect, AudioMaster, AudioTimeStretch, Ducking};
pub use command::{
    AnimatedProperty, EditCommand, EditSource, PropertyChange, Transaction, TrimEdge,
};
pub use effects::{Effect, EffectKind, EffectParam};
pub use engine::import_layout::{MediaLayoutPlan, MediaLayoutRequest};
pub use engine::{
    ApplyOutcome, ChangedEntities, EngineNotification, HistoryEntry, HistoryState, MAX_UNDO_STEPS,
    ProjectEngine, ProjectEvent, ProjectSnapshot, UNDO_COALESCE_IDLE_WINDOW,
};
pub use error::CoreError;
pub use export::*;
pub use geometry::{
    AnimatedValue, BlendMode, Crop, FitMode, LayerParam, LayerParams, Mask, MaskKind, Rgba,
    SampledLayerParams, SampledTransform, Transform, Vec2,
};
pub use ids::{
    AssetId, ClipId, CompoundId, EffectId, LinkGroupId, MarkerId, MediaBinId, TrackId, TransitionId,
};
pub use media::*;
pub use model::{
    Asset, AssetKind, AssetMetadata, AssetStatus, AudioChannelMode, AudioCrossfade, AudioParams,
    AudioStreamInfo, CanvasSettings, Clip, ClipContent, ColorMatrix, ColorMetadata, ColorPrimaries,
    ColorRange, ColorSpace, CrossfadeCurve, MAX_CLIP_SPEED, Marker, MarkerColor, MediaBin,
    PixelFormat, Project, ProjectAudioUpdateKind, ProjectMetadata, RippleScope, SCHEMA_VERSION,
    SlideDirection, SpeedCurve, SpeedPoint, TextAlign, TextClipData, TextStyle, TimeRemap,
    Timeline, Track, TrackColor, TrackKind, TransferFunction, Transition, TransitionAlignment,
    TransitionKind, TransitionParams, WordTiming, audio_dsp_levels,
    audio_project_change_touches_window, classify_project_audio_update, online_asset,
    projects_equivalent_for_audio, projects_equivalent_for_audio_ignoring_mix_params,
    projects_equivalent_ignoring_audio_mix_params, vec2,
};
pub use persistence::recovery::{
    ActiveRecoveryTarget, JournalOp, RecoveredProject, RecoveryCandidate, RecoverySource,
    SessionState, default_autosaves_root, default_recovery_root, discard_session,
    load_recovered_project, scan_recovery_candidates, write_active_emergency_dump,
};
pub use persistence::{
    from_json_str, load_project_file, refresh_asset_statuses, resolve_asset_path,
    save_project_atomic, to_json_string,
};
pub use settings::*;
pub use time::{
    FRAME_PTS_TOLERANCE_US, Rational, TimeUs, frame_pts_le_target, frame_target_ceiling,
    round_i128, scale_time_us, seconds_to_us, us_to_sample,
};
pub mod telemetry;
pub use telemetry::*;
