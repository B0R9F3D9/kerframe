//! Regression coverage for the updated core schema: clip content variants, time remapping,
//! compounds, transitions, masks, color-grade triples and shared export DTO extensions.

pub(crate) use std::sync::Arc;

pub(crate) use kerframe_core::export::{ExportConfig, ExportStatus, SmartCutStats};
pub(crate) use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetMetadata,
    AudioCrossfade, AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId, CompoundId,
    CoreError, EditCommand, EditSource, Effect, EffectId, EffectKind, EffectParam, Interpolation,
    Keyframe, LinkGroupId, Mask, MaskKind, Project, ProjectEngine, PropertyChange, RippleScope,
    SlideDirection, SpeedCurve, SpeedPoint, TextClipData, TimeRemap, Timeline, Track, TrackColor,
    TrackId, TrackKind, Transaction, Transition, TransitionAlignment, TransitionKind,
    TransitionParams, TrimEdge, Vec2, from_json_str, online_asset, to_json_string,
};

pub(crate) fn video_asset(id: &str, duration_us: i64) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    ))
}

pub(crate) fn audio_asset(id: &str, duration_us: i64) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Audio,
        format!("{id}.wav"),
        format!("/media/{id}.wav"),
        AssetMetadata {
            duration_us,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ))
}

pub(crate) fn image_asset(id: &str) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Image,
        format!("{id}.png"),
        format!("/media/{id}.png"),
        AssetMetadata {
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    ))
}

pub(crate) fn track_with(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    let mut track = Track::new(TrackId::from(id), kind, id);
    track.clips = clips.into_iter().map(Arc::new).collect();
    track
}

pub(crate) fn timeline_with(track_id: &str, clips: Vec<Clip>) -> Timeline {
    Timeline {
        work_area: None,
        markers: Vec::new(),
        tracks: vec![Arc::new(track_with(track_id, TrackKind::Video, clips))],
    }
}

pub(crate) fn project_with_tracks(
    assets: Vec<Asset>,
    tracks: Vec<Track>,
    compounds: impl IntoIterator<Item = (CompoundId, Timeline)>,
) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    for asset in assets {
        project.insert_asset(asset);
    }
    project.timeline.tracks = tracks.into_iter().map(Arc::new).collect();
    project.compounds = compounds.into_iter().collect();
    project
}

pub(crate) fn text_clip(id: &str, timeline_start: i64, duration: i64) -> Clip {
    Clip::new_text(
        ClipId::from(id),
        TextClipData::plain("hello"),
        timeline_start,
        duration,
    )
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

pub(crate) fn simple_project(clip: Clip, track_kind: TrackKind, assets: Vec<Asset>) -> Project {
    project_with_tracks(assets, vec![track_with("t1", track_kind, vec![clip])], [])
}

pub(crate) fn assert_curve_invalid(curve: &SpeedCurve) {
    assert!(curve.validate().is_err());
    let mut clip = media_clip("c", "v1", 0, 0, 1_000_000);
    clip.time_remap = TimeRemap::SpeedCurve {
        curve: curve.clone(),
        reverse: false,
    };
    assert!(
        simple_project(clip, TrackKind::Video, vec![video_asset("v1", 10_000_000)])
            .validate()
            .is_err()
    );
}

pub(crate) fn chain_project(assets: Vec<Asset>, depth: usize) -> Project {
    let mut compounds = Vec::new();
    for index in 1..=depth {
        let clip = if index == depth {
            media_clip("leaf", "v1", 0, 0, 1_000_000)
        } else {
            Clip::new_compound(
                ClipId::from(format!("clip-{index}")),
                CompoundId::from(format!("c{}", index + 1)),
                0,
                0,
                1_000_000,
            )
        };
        compounds.push((
            CompoundId::from(format!("c{index}")),
            timeline_with(&format!("track-{index}"), vec![clip]),
        ));
    }
    let top = Clip::new_compound(ClipId::from("top"), CompoundId::from("c1"), 0, 0, 1_000_000);
    project_with_tracks(
        assets,
        vec![track_with("v", TrackKind::Video, vec![top])],
        compounds,
    )
}

pub(crate) fn transition(
    id: &str,
    left: &str,
    right: &str,
    kind: TransitionKind,
    params: TransitionParams,
    duration_us: i64,
    alignment: TransitionAlignment,
) -> Transition {
    Transition {
        id: kerframe_core::TransitionId::from(id),
        left_clip_id: ClipId::from(left),
        right_clip_id: ClipId::from(right),
        kind,
        duration_us,
        alignment,
        params,
    }
}

pub(crate) fn transition_project(
    clips: Vec<Clip>,
    transitions: Vec<Transition>,
    assets: Vec<Asset>,
) -> Project {
    let mut track = track_with("v", TrackKind::Video, clips);
    track.transitions = transitions;
    project_with_tracks(assets, vec![track], [])
}
