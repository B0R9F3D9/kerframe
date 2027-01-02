use crate::test_support::pause;
use std::sync::Arc;
use std::time::Duration;

use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet};
use kerframe_core::{
    AssetId, AssetKind, BlendMode, Clip, ClipId, Crop, FitMode, Project, Rational,
    SampledTransform, TimeUs, Track, TrackId, TrackKind, Vec2,
};

use super::geometry::{displayed_dimensions, rotation_quarters};
use super::preview::{video_fade_factor, video_fade_factor_with_override};
use super::*;

fn identity_transform() -> SampledTransform {
    SampledTransform {
        position: Vec2::ZERO,
        scale: 1.0,
        rotation: 0.0,
        anchor: Vec2::new(0.5, 0.5),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        fit: FitMode::Contain,
        flip_x: false,
        flip_y: false,
    }
}

struct FailingProvider;

impl FrameProvider for FailingProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        Err(FrameError::Decode("boom".to_owned()))
    }
}

#[test]
fn video_fade_factor_ramps_linearly_and_multiplies_overlapping_fades() {
    let mut clip = Clip::new_media(ClipId::from("c1"), AssetId::from("a1"), 0, 0, 2_000_000);
    assert_eq!(video_fade_factor(&clip, 0), 1.0);
    clip.video_fade_in_us = 1_000_000;
    clip.video_fade_out_us = 500_000;
    assert_eq!(video_fade_factor(&clip, 0), 0.0);
    assert!((video_fade_factor(&clip, 500_000) - 0.5).abs() < 1e-6);
    assert!((video_fade_factor(&clip, 1_000_000) - 1.0).abs() < 1e-6);
    assert!((video_fade_factor(&clip, 1_500_000) - 1.0).abs() < 1e-6);
    assert!((video_fade_factor(&clip, 1_750_000) - 0.5).abs() < 1e-6);
    // Fades longer than the clip simply do not reach full intensity.
    clip.video_fade_in_us = 4_000_000;
    assert!((video_fade_factor(&clip, 1_000_000) - 0.25).abs() < 1e-6);
}

#[test]
fn contain_fit_pillarboxes_and_letterboxes() {
    let transform = identity_transform();
    // 16:9 source into 1:1 canvas -> width-limited contain fit.
    let geom = compute_geometry(200.0, 200.0, 320.0, 180.0, &transform, &Crop::NONE).unwrap();
    assert!((geom.quad_size[0] - 200.0).abs() < 1e-4);
    assert!((geom.quad_size[1] - 112.5).abs() < 1e-4);
    assert!((geom.origin[0] + 1.0).abs() < 1e-5);
    assert!((geom.origin[1] - 0.5625).abs() < 1e-4);
    assert!((geom.y_axis[1] + 1.125).abs() < 1e-4);

    // 9:16 source into 16:9 canvas -> height-limited contain fit.
    let geom = compute_geometry(320.0, 180.0, 90.0, 160.0, &transform, &Crop::NONE).unwrap();
    assert!((geom.quad_size[0] - 101.25).abs() < 1e-4);
    assert!((geom.quad_size[1] - 180.0).abs() < 1e-4);
}

#[test]
fn crop_trims_quad_without_stretching() {
    let transform = identity_transform();
    let crop = Crop {
        left: 0.25,
        right: 0.25,
        top: 0.0,
        bottom: 0.5,
    };
    let geom = compute_geometry(320.0, 180.0, 160.0, 90.0, &transform, &crop).unwrap();
    // Logical bounds 320x180 centered; visible local rect x 80..240, y 0..90.
    assert!((geom.quad_size[0] - 160.0).abs() < 1e-4);
    assert!((geom.quad_size[1] - 90.0).abs() < 1e-4);
    assert!((geom.uv_min[0] - 0.25).abs() < 1e-6);
    assert!((geom.uv_min[1] - 0.0).abs() < 1e-6);
    assert!((geom.uv_size[0] - 0.5).abs() < 1e-6);
    assert!((geom.uv_size[1] - 0.5).abs() < 1e-6);
    // Top-left of cropped quad lands at logical (80, 0) -> canvas pixel (80, 0).
    // clip x = 80/320*2 - 1 = -0.5; clip y = 1 - 0/180*2 = 1.
    assert!((geom.origin[0] + 0.5).abs() < 1e-5);
    assert!((geom.origin[1] - 1.0).abs() < 1e-5);
    assert!((geom.x_axis[0] - 1.0).abs() < 1e-5);
    assert!((geom.y_axis[1] + 1.0).abs() < 1e-5);
}

#[test]
fn position_scale_rotation_and_anchor_follow_contract() {
    let mut transform = identity_transform();
    transform.position = Vec2::new(0.5, -0.5);
    let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
    // Position (0.5, -0.5) -> canvas pixel (150, 25); layer 200x100 centered there.
    // origin canvas = (50, -25) -> clip x = 50/200*2 - 1 = -0.5; clip y = 1 - (-25/100)*2 = 1.5.
    assert!((geom.origin[0] + 0.5).abs() < 1e-5);
    assert!((geom.origin[1] - 1.5).abs() < 1e-5);

    // Scale 0.5 about center keeps center fixed at canvas center.
    transform = identity_transform();
    transform.scale = 0.5;
    let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
    assert!((geom.origin[0] + 0.5).abs() < 1e-5);
    assert!((geom.origin[1] - 0.5).abs() < 1e-5);
    assert!((geom.x_axis[0] - 1.0).abs() < 1e-5);
    assert!((geom.y_axis[1] + 1.0).abs() < 1e-5);

    // Anchor (0,0) puts the top-left corner at `position` (0,0) -> canvas center.
    transform = identity_transform();
    transform.anchor = Vec2::new(0.0, 0.0);
    let geom = compute_geometry(200.0, 100.0, 200.0, 100.0, &transform, &Crop::NONE).unwrap();
    assert!((geom.origin[0] - 0.0).abs() < 1e-5);
    assert!((geom.origin[1] - 0.0).abs() < 1e-5);

    // 90 degrees clockwise maps local +x to canvas +y (down). Unit 100x100 at center.
    transform = identity_transform();
    transform.rotation = 90.0;
    let geom = compute_geometry(100.0, 100.0, 100.0, 100.0, &transform, &Crop::NONE).unwrap();
    // Unrotated corner (u=0,v=0) lands at canvas top-right (100, 0) -> clip (1, 1).
    assert!((geom.origin[0] - 1.0).abs() < 1e-4);
    assert!((geom.origin[1] - 1.0).abs() < 1e-4);
    // Corner (u=1,v=0) lands at canvas bottom-right (100, 100) -> clip (1, -1).
    let right = [
        geom.origin[0] + geom.x_axis[0],
        geom.origin[1] + geom.x_axis[1],
    ];
    assert!((right[0] - 1.0).abs() < 1e-4);
    assert!((right[1] + 1.0).abs() < 1e-4);
    // Corner (u=0,v=1) lands at canvas top-left (0, 0) -> clip (-1, 1).
    let bottom = [
        geom.origin[0] + geom.y_axis[0],
        geom.origin[1] + geom.y_axis[1],
    ];
    assert!((bottom[0] + 1.0).abs() < 1e-4);
    assert!((bottom[1] - 1.0).abs() < 1e-4);
}

#[test]
fn unsupported_layouts_and_provider_errors_become_placeholders() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
        AssetId::from("a1"),
        AssetKind::Image,
        "img.png",
        "",
        kerframe_core::AssetMetadata {
            width: 100,
            height: 50,
            ..kerframe_core::AssetMetadata::default()
        },
    ));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let track = Arc::new(Track {
        id: TrackId::from("t1"),
        kind: TrackKind::Video,
        name: "Video".to_owned(),
        clips: vec![Arc::new(Clip::new_media(
            ClipId::from("c1"),
            AssetId::from("a1"),
            0,
            0,
            1_000_000,
        ))],
        mute: false,
        solo: false,
        locked: false,
        hidden: false,
        gain_db: 0.,
        color: None,
        audio_effects: Vec::new(),
        ducking: None,
        transitions: Vec::new(),
    });
    project.timeline.tracks.push(track);

    let mut provider = FailingProvider;
    let scene = prepare_scene(&project, 500_000, &mut provider, 1920, 1080, 16_384);
    assert_eq!(scene.layers.len(), 1);
    assert!(matches!(scene.layers[0].content, LayerContent::Placeholder));
    assert!((scene.layers[0].geometry.quad_size[0] - 1920.0).abs() < 1e-3);
    // Decode time measurement includes the failing provider call.
    assert!(scene.decode_time <= Duration::from_secs(5));
}

struct SlowProvider {
    delay: Duration,
}

impl FrameProvider for SlowProvider {
    fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        pause(self.delay);
        Err(FrameError::Decode("slow failure".to_owned()))
    }
}

#[test]
fn decode_time_measures_actual_provider_elapsed_time() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
        AssetId::from("a1"),
        AssetKind::Image,
        "img.png",
        "",
        kerframe_core::AssetMetadata {
            width: 100,
            height: 50,
            ..kerframe_core::AssetMetadata::default()
        },
    ));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    project.timeline.tracks.push(Arc::new(Track {
        id: TrackId::from("t1"),
        kind: TrackKind::Video,
        name: "Video".to_owned(),
        clips: vec![Arc::new(Clip::new_media(
            ClipId::from("c1"),
            AssetId::from("a1"),
            0,
            0,
            1_000_000,
        ))],
        mute: false,
        solo: false,
        locked: false,
        hidden: false,
        gain_db: 0.,
        color: None,
        audio_effects: Vec::new(),
        ducking: None,
        transitions: Vec::new(),
    }));
    let mut provider = SlowProvider {
        delay: Duration::from_millis(8),
    };
    let scene = prepare_scene(&project, 0, &mut provider, 320, 180, 16_384);
    assert_eq!(scene.layers.len(), 1);
    assert!(
        scene.decode_time >= Duration::from_millis(4),
        "decode_time {:?} must reflect the 8ms provider delay",
        scene.decode_time
    );
    assert!(scene.decode_time <= Duration::from_secs(5));
}

#[test]
fn rotation_normalization_and_dimension_swap() {
    assert_eq!(rotation_quarters(0), 0);
    assert_eq!(rotation_quarters(90), 1);
    assert_eq!(rotation_quarters(180), 2);
    assert_eq!(rotation_quarters(270), 3);
    assert_eq!(rotation_quarters(-90), 3);
    assert_eq!(rotation_quarters(450), 1);
    assert_eq!(rotation_quarters(360), 0);
    assert_eq!(displayed_dimensions(160, 90, 1), (90, 160));
    assert_eq!(displayed_dimensions(160, 90, 2), (160, 90));
    assert_eq!(displayed_dimensions(160, 90, 3), (90, 160));
}

#[test]
fn move_across_another_clip_preserves_half_open_visibility() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let mut track = Track::new(TrackId::from("titles"), TrackKind::OverlayText, "Titles");
    for (id, start) in [("a", 0), ("b", 1_000_000)] {
        track.push_clip(Clip::new_text(
            ClipId::from(id),
            kerframe_core::TextClipData::plain(id),
            start,
            1_000_000,
        ));
    }
    project.push_track(track);
    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 0,
        target_track_id: TrackId::from("titles"),
        timeline_start: 2_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    Arc::make_mut(&mut project.timeline.tracks[0]).hidden = true;
    let mut provider = FailingProvider;
    assert!(
        prepare_scene_with_override(&project, 0, &mut provider, 640, 360, 8192, None)
            .layers
            .is_empty()
    );
    Arc::make_mut(&mut project.timeline.tracks[0]).hidden = false;
    for (time, count) in [
        (0, 0),
        (999_999, 0),
        (1_000_000, 1),
        (2_000_000, 1),
        (2_999_999, 1),
        (3_000_000, 0),
    ] {
        let frame = prepare_scene_with_override(
            &project,
            time,
            &mut provider,
            64,
            36,
            4096,
            Some(&placement),
        );
        assert_eq!(frame.layers.len(), count, "at {time} us");
    }
}

fn text_title_project() -> Project {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("c1"),
        kerframe_core::TextClipData::plain("title"),
        1_000_000,
        2_000_000,
    )));
    project.timeline.tracks.push(Arc::new(track));
    project
}

#[test]
fn preview_override_trim_start_boundary_and_visibility() {
    let project = text_title_project();
    let mut provider = FailingProvider;
    let trim_start = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: Some((kerframe_core::TrimEdge::Start, 2_000_000)),
        clip_id: ClipId::from("c1"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t1"),
        timeline_start: 2_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    assert_eq!(
        trim_start.boundary_frame(Rational::new(30, 1)),
        Some(2_000_000)
    );
    assert!(
        prepare_scene_with_override(
            &project,
            1_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&trim_start),
        )
        .layers
        .is_empty()
    );
    assert_eq!(
        prepare_scene_with_override(
            &project,
            2_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&trim_start),
        )
        .layers
        .len(),
        1
    );
}

#[test]
fn preview_override_trim_end_boundary_is_idempotent_and_preserves_project() {
    let project = text_title_project();
    let mut provider = FailingProvider;
    let trim_end = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: Some((kerframe_core::TrimEdge::End, 2_500_000)),
        clip_id: ClipId::from("c1"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t1"),
        timeline_start: 1_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let fps = Rational::new(30, 1);
    let end_boundary = trim_end.boundary_frame(fps);
    assert_eq!(end_boundary, Some(2_466_667));
    assert_eq!(
        fps.frame_to_us_round(fps.us_to_rounded_frame_floor(2_466_667)),
        2_466_667,
        "trim-end preview timestamp must be idempotent under renderer quantization"
    );
    assert_eq!(
        prepare_scene_with_override(
            &project,
            2_466_667,
            &mut provider,
            64,
            36,
            4096,
            Some(&trim_end),
        )
        .layers
        .len(),
        1,
        "the last frame before the end boundary must not be black"
    );
    assert!(
        prepare_scene_with_override(
            &project,
            2_500_000,
            &mut provider,
            64,
            36,
            4096,
            Some(&trim_end),
        )
        .layers
        .is_empty()
    );
    let original = project.find_clip(&ClipId::from("c1")).unwrap().2;
    assert_eq!(original.timeline_start, 1_000_000);
    assert_eq!(original.duration, 2_000_000);
    assert!(project.validate().is_ok());
}

#[test]
fn preview_override_moves_clip_for_render_without_mutating_project() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let mut first = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    first.clips.push(Arc::new(Clip::new_text(
        ClipId::from("c1"),
        kerframe_core::TextClipData::plain("title"),
        0,
        1_000_000,
    )));
    project.timeline.tracks.push(Arc::new(first));
    project.timeline.tracks.push(Arc::new(Track::new(
        TrackId::from("t2"),
        TrackKind::OverlayText,
        "T2",
    )));
    let mut provider = FailingProvider;
    let base_early = prepare_scene(&project, 0, &mut provider, 64, 36, 4096);
    assert_eq!(base_early.layers.len(), 1);
    let base_late = prepare_scene(&project, 1_500_000, &mut provider, 64, 36, 4096);
    assert!(base_late.layers.is_empty());

    let moved = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("c1"),
        source_start: 0,
        target_track_id: TrackId::from("t2"),
        timeline_start: 1_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let scene = prepare_scene_with_override(
        &project,
        1_500_000,
        &mut provider,
        64,
        36,
        4096,
        Some(&moved),
    );
    assert_eq!(
        scene.layers.len(),
        1,
        "override clip is active on target track"
    );
    let scene_early =
        prepare_scene_with_override(&project, 0, &mut provider, 64, 36, 4096, Some(&moved));
    assert!(scene_early.layers.is_empty(), "source slot is skipped");

    let original = project.find_clip(&ClipId::from("c1")).unwrap().2;
    assert_eq!(original.timeline_start, 0);
    assert!(project.validate().is_ok());
    for invalid_start in [-1_000_000, TimeUs::MAX] {
        let invalid = PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            timeline_start: invalid_start,
            ..moved.clone()
        };
        let fallback =
            prepare_scene_with_override(&project, 0, &mut provider, 64, 36, 4096, Some(&invalid));
        assert_eq!(fallback.layers.len(), 1);
        assert!(!invalid.affects_preview(&project, None));
    }
    let unknown = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("missing"),
        source_start: 0,
        target_track_id: TrackId::from("t2"),
        timeline_start: 5_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let fallback =
        prepare_scene_with_override(&project, 0, &mut provider, 64, 36, 4096, Some(&unknown));
    assert_eq!(
        fallback.layers.len(),
        1,
        "unknown override falls back to base scene"
    );
}
#[test]
fn preview_video_fade_override_is_live_and_clip_is_not_mutated() {
    let mut clip = Clip::new_media(ClipId::from("c1"), AssetId::from("a1"), 0, 0, 2_000_000);
    clip.video_fade_in_us = 0;
    assert!(
        (video_fade_factor_with_override(
            &clip,
            500_000,
            Some((kerframe_core::TrimEdge::Start, 1_000_000)),
        ) - 0.5)
            .abs()
            < 1e-6
    );
    assert!(
        (video_fade_factor_with_override(
            &clip,
            1_500_000,
            Some((kerframe_core::TrimEdge::End, 1_000_000)),
        ) - 0.5)
            .abs()
            < 1e-6
    );
    assert_eq!(clip.video_fade_in_us, 0);
    assert_eq!(clip.video_fade_out_us, 0);
}

#[test]
fn preview_override_flattens_nested_groups_for_scene_visibility_and_siblings() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    for (track_id, clip_id) in [("t1", "p"), ("t2", "s"), ("t3", "n")] {
        let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
        track.push_clip(Clip::new_text(
            ClipId::from(clip_id),
            kerframe_core::TextClipData::plain(clip_id),
            0,
            1_000_000,
        ));
        project.push_track(track);
    }
    let placement = |clip_id: &str, track_id: &str, start: TimeUs, group| PreviewOverride {
        video_fade: None,
        group,
        trim: None,
        clip_id: ClipId::from(clip_id),
        source_start: 0,
        target_track_id: TrackId::from(track_id),
        timeline_start: start,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let nested = placement("n", "t3", 5_000_000, Vec::new());
    let sibling = placement("s", "t2", 5_000_000, vec![nested]);
    let root = placement("p", "t1", 5_000_000, vec![sibling]);
    assert_eq!(
        root.placements()
            .map(|placement| placement.clip_id.as_str())
            .collect::<Vec<_>>(),
        vec!["p", "s", "n"]
    );
    let mut provider = FailingProvider;
    let scene = prepare_scene_with_override(
        &project,
        5_500_000,
        &mut provider,
        64,
        36,
        4096,
        Some(&root),
    );
    assert_eq!(
        scene.layers.len(),
        3,
        "primary, sibling and nested group placements all render"
    );
    assert!(root.affects_preview(&project, Some(5_500_000)));

    // Only the nested placement intersects the paused frame; primary and sibling moved away.
    let nested = placement("n", "t3", 5_000_000, Vec::new());
    let sibling = placement("s", "t2", 20_000_000, vec![nested]);
    let nested_only = placement("p", "t1", 20_000_000, vec![sibling]);
    assert!(nested_only.affects_preview(&project, Some(5_500_000)));
    let scene = prepare_scene_with_override(
        &project,
        5_500_000,
        &mut provider,
        64,
        36,
        4096,
        Some(&nested_only),
    );
    assert_eq!(
        scene.layers.len(),
        1,
        "nested placement renders even when primary and sibling are outside the frame"
    );
}

#[test]
fn layer_screen_geometry_matches_contain_cover_and_sar() {
    let mut transform = identity_transform();
    // 16:9 source into 9:16 canvas: Contain letterboxes vertically.
    let contain = LayerScreenGeometry::compute(
        180.0,
        320.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("contain geometry");
    assert!((contain.pre_crop_size_px.x - 180.0).abs() < 1e-4);
    assert!((contain.pre_crop_size_px.y - 101.25).abs() < 1e-4);
    assert!((contain.corners[0].x - 0.0).abs() < 1e-4);
    assert!((contain.corners[0].y - 109.375).abs() < 1e-4);
    assert!((contain.corners[2].x - 180.0).abs() < 1e-4);
    assert!((contain.corners[2].y - 210.625).abs() < 1e-4);

    // Cover fills the height and crops horizontally.
    transform.fit = FitMode::Cover;
    let cover = LayerScreenGeometry::compute(
        180.0,
        320.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("cover geometry");
    assert!((cover.pre_crop_size_px.y - 320.0).abs() < 1e-3);
    assert!((cover.pre_crop_size_px.x - 568.8889).abs() < 1e-2);
    assert!((cover.corners[0].x - (-194.4444)).abs() < 1e-2);
    assert!((cover.corners[1].x - 374.4444).abs() < 1e-2);

    // SAR scales the displayed source width before fitting.
    transform = identity_transform();
    let sar_geom = LayerScreenGeometry::compute(
        320.0,
        180.0,
        160.0,
        90.0,
        Rational::new(2, 1),
        &transform,
        &Crop::NONE,
    )
    .expect("sar geometry");
    assert!((sar_geom.pre_crop_size_px.x - 320.0).abs() < 1e-4);
    assert!((sar_geom.pre_crop_size_px.y - 90.0).abs() < 1e-4);
    assert!((sar_geom.corners[0].y - 45.0).abs() < 1e-4);

    // 16:9 source into 16:9 canvas, 9:16 source into 16:9 canvas.
    let vertical_contain = LayerScreenGeometry::compute(
        320.0,
        180.0,
        90.0,
        160.0,
        Rational::new(1, 1),
        &identity_transform(),
        &Crop::NONE,
    )
    .expect("vertical contain");
    assert!((vertical_contain.pre_crop_size_px.x - 101.25).abs() < 1e-4);
    assert!((vertical_contain.pre_crop_size_px.y - 180.0).abs() < 1e-4);
}

#[test]
fn layer_screen_geometry_matches_rotated_crop_and_compositor_quad() {
    // Rotation, non-center anchor and crop keep the anchor fixed and respect order.
    let mut transform = identity_transform();
    transform.anchor = Vec2::new(0.25, 0.75);
    transform.rotation = 90.0;
    transform.scale = 0.5;
    transform.position = Vec2::new(0.25, -0.5);
    let crop = Crop {
        left: 0.1,
        right: 0.2,
        top: 0.05,
        bottom: 0.15,
    };
    let rotated = LayerScreenGeometry::compute(
        320.0,
        180.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &crop,
    )
    .expect("rotated geometry");
    let expected_anchor = Vec2::new(320.0 * 0.5 + 0.25 * 160.0, 180.0 * 0.5 - 0.5 * 90.0);
    assert!((rotated.anchor_canvas.x - expected_anchor.x).abs() < 1e-4);
    assert!((rotated.anchor_canvas.y - expected_anchor.y).abs() < 1e-4);
    assert!((rotated.local_x_axis.x - 0.0).abs() < 1e-6);
    assert!((rotated.local_x_axis.y - 1.0).abs() < 1e-6);
    assert!((rotated.local_y_axis.x + 1.0).abs() < 1e-6);
    // Visible quad dimensions: 0.7 * 320 = 224 wide, 0.8 * 180 = 144 tall before scale.
    let quad_geom = compute_geometry_with_sar(
        320.0,
        180.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &crop,
    )
    .expect("clip geometry");
    assert!((quad_geom.quad_size[0] - 224.0).abs() < 1e-4);
    assert!((quad_geom.quad_size[1] - 144.0).abs() < 1e-4);
    // Failed corners map back to canvas pixels matching the compositor affine quad.
    for (index, clip_corner) in [
        quad_geom.origin,
        [
            quad_geom.origin[0] + quad_geom.x_axis[0],
            quad_geom.origin[1] + quad_geom.x_axis[1],
        ],
        [
            quad_geom.origin[0] + quad_geom.x_axis[0] + quad_geom.y_axis[0],
            quad_geom.origin[1] + quad_geom.x_axis[1] + quad_geom.y_axis[1],
        ],
        [
            quad_geom.origin[0] + quad_geom.y_axis[0],
            quad_geom.origin[1] + quad_geom.y_axis[1],
        ],
    ]
    .into_iter()
    .enumerate()
    {
        let canvas_x = (clip_corner[0] + 1.0) * 0.5 * 320.0;
        let canvas_y = (1.0 - clip_corner[1]) * 0.5 * 180.0;
        assert!((rotated.corners[index].x - canvas_x).abs() < 1e-3);
        assert!((rotated.corners[index].y - canvas_y).abs() < 1e-3);
    }
}

#[test]
fn layer_screen_geometry_flips_uvs_without_moving_cropped_corners() {
    let mut transform = identity_transform();
    transform.flip_x = true;
    transform.flip_y = true;
    let crop = Crop {
        left: 0.1,
        right: 0.2,
        top: 0.05,
        bottom: 0.15,
    };
    let flipped = compute_geometry_with_sar(
        320.0,
        180.0,
        320.0,
        180.0,
        Rational::new(1, 1),
        &transform,
        &crop,
    )
    .expect("flipped geometry");
    assert!((flipped.uv_min[0] - 0.8).abs() < 1e-6);
    assert!((flipped.uv_size[0] + 0.7).abs() < 1e-6);
    assert!((flipped.uv_min[1] - 0.85).abs() < 1e-6);
    assert!((flipped.uv_size[1] + 0.8).abs() < 1e-6);
}

#[test]
fn sar_is_applied_before_display_rotation_swap() {
    let (width, height) = displayed_source_dimensions(160, 90, 90, Rational::new(2, 1));
    assert!((width - 90.0).abs() < 1e-6);
    assert!((height - 320.0).abs() < 1e-6);
    let (width, height) = displayed_source_dimensions(160, 90, 270, Rational::new(2, 1));
    assert!((width - 90.0).abs() < 1e-6);
    assert!((height - 320.0).abs() < 1e-6);
    let (width, height) = displayed_source_dimensions(160, 90, 0, Rational::new(2, 1));
    assert!((width - 320.0).abs() < 1e-6);
    assert!((height - 90.0).abs() < 1e-6);
    let (width, height) = displayed_source_dimensions(160, 90, 180, Rational::new(2, 1));
    assert!((width - 320.0).abs() < 1e-6);
    assert!((height - 90.0).abs() < 1e-6);

    let mut project = Project::new(kerframe_core::CanvasSettings {
        width: 180,
        height: 320,
        ..kerframe_core::CanvasSettings::default()
    });
    let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
        AssetId::from("a1"),
        AssetKind::Image,
        "img.png",
        "",
        kerframe_core::AssetMetadata {
            width: 160,
            height: 90,
            rotation_deg: 90,
            sar: Rational::new(2, 1),
            ..kerframe_core::AssetMetadata::default()
        },
    ));
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("t1"), TrackKind::Video, "Video");
    track.clips.push(Arc::new(Clip::new_media(
        ClipId::from("c1"),
        AssetId::from("a1"),
        0,
        0,
        1_000_000,
    )));
    project.push_track(track);
    let mut provider = FailingProvider;
    let scene = prepare_scene(&project, 0, &mut provider, 180, 320, 4096);
    assert_eq!(scene.layers.len(), 1);
    assert!((scene.layers[0].geometry.quad_size[0] - 90.0).abs() < 1e-3);
    assert!((scene.layers[0].geometry.quad_size[1] - 320.0).abs() < 1e-3);
}

#[test]
fn ripple_trim_start_preview_keeps_original_start_and_shortened_end() {
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("c1"),
        kerframe_core::TextClipData::plain("title"),
        1_000_000,
        2_000_000,
    )));
    project.timeline.tracks.push(Arc::new(track));
    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: Some((kerframe_core::TrimEdge::Start, 2_000_000)),
        clip_id: ClipId::from("c1"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t1"),
        timeline_start: 1_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let mut provider = FailingProvider;
    let mut visible = |time_us| {
        prepare_scene_with_override(
            &project,
            time_us,
            &mut provider,
            64,
            36,
            4096,
            Some(&placement),
        )
        .layers
        .len()
    };
    assert_eq!(visible(500_000), 0);
    assert_eq!(
        visible(1_500_000),
        1,
        "ripple start preview must keep the clip at the original timeline start"
    );
    assert_eq!(
        visible(2_500_000),
        0,
        "ripple start preview ends at old_start + new_duration"
    );
}
