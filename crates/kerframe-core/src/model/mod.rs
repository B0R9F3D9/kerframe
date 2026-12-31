//! Project data model and validation: `Project`, `ProjectMetadata`, `CanvasSettings`, `Asset`,
//! `AssetMetadata`, `Timeline`, `Track`, `Clip`, text/audio clip data and color metadata.
//!
//! Validation enforces even positive canvas dimensions, clip/source bounds, tagged
//! `ClipContent`/track compatibility, time-remap ranges, compound DAG limits, non-overlapping
//! sorted clips, transition handles/overlaps, masks and global ID uniqueness.
//!
//! ```
//! use kerframe_core::{CanvasSettings, Project, Rational};
//!
//! let mut project = Project::new(CanvasSettings::default());
//! assert!(project.validate().is_ok());
//! project.canvas.fps = Rational::new(30000, 1001);
//! assert!(project.validate().is_ok());
//! project.canvas.width = 641;
//! assert!(project.validate().is_err());
//! ```
mod asset;
mod clip;
mod project;
pub mod render;
pub(crate) mod ripple;
mod timeline;
mod transition;
pub(crate) mod trim;
mod validation;

pub use asset::{
    Asset, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, ChromaLocation, ColorMatrix,
    ColorMetadata, ColorPrimaries, ColorRange, MediaBin, PixelFormat, TransferFunction,
    online_asset,
};
pub use clip::{
    AudioChannelMode, AudioCrossfade, AudioParams, Clip, ClipContent, CrossfadeCurve,
    MAX_CLIP_SPEED, SpeedCurve, SpeedPoint, TextAlign, TextClipData, TextStyle, TimeRemap,
    TrimEdge, WordTiming,
};
pub(crate) use project::normalize_link_groups;
pub use project::{
    Project, ProjectAudioUpdateKind, ProjectMetadata, SCHEMA_VERSION,
    audio_project_change_touches_window, classify_project_audio_update,
    projects_equivalent_for_audio, projects_equivalent_for_audio_ignoring_mix_params,
    projects_equivalent_ignoring_audio_mix_params, vec2,
};
pub use timeline::{
    CanvasSettings, ColorSpace, Marker, MarkerColor, RippleScope, Timeline, Track, TrackColor,
    TrackKind,
};
pub use transition::{
    SlideDirection, Transition, TransitionAlignment, TransitionKind, TransitionParams,
};
pub use validation::audio_dsp_levels;

pub mod ids;
