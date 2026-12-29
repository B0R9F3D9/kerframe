//! Task 3.7 golden-frame verification: preview-only FX bypass, Contain/Cover fit and transient
//! gizmo geometry overrides matching committed transactions.

use super::support::*;

use kerframe_core::{Effect, EffectId, EffectKind, FitMode, TextClipData};
use kerframe_render::SceneRenderOptions;

fn color_grade_effect() -> Effect {
    Effect::new(
        EffectId::from("fx-grade"),
        EffectKind::ColorGrade {
            exposure: Animated::Static(2.0),
            contrast: Animated::Static(1.4),
            saturation: Animated::Static(0.25),
            temperature: Animated::Static(0.3),
            tint: Animated::Static(0.0),
            lift: Animated::Static([0.0, 0.0, 0.0]),
            gamma: Animated::Static([1.0, 1.0, 1.0]),
            gain: Animated::Static([1.0, 1.0, 1.0]),
            lut_asset_id: None,
        },
    )
}

#[test]
fn bypass_all_fx_affects_preview_only_and_matches_effect_free_scene() {
    const W: u32 = 64;
    const H: u32 = 36;

    let (gpu, compositor) = setup();
    let mut project = project_with_tracks(
        W,
        H,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, W, H, 0),
    );
    clip_mut(&mut project, 0, 0)
        .effects
        .push(color_grade_effect());
    project.validate().expect("valid effect project");
    let before = project.clone();
    let mut provider = MockProvider::new().with("src", solid_rgba(W, H, [110, 120, 140, 255]));

    let with_fx = compositor
        .render_rgba8_frame(&gpu.device, &gpu.queue, &project, 0, &mut provider, W, H)
        .expect("effect frame");
    let bypassed = compositor
        .render_rgba8_frame_with_override_and_options(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            W,
            H,
            None,
            SceneRenderOptions {
                bypass_all_fx: true,
                interactive_scrub: false,
            },
        )
        .expect("bypassed frame");
    let mut clean_project = project.clone();
    clip_mut(&mut clean_project, 0, 0).effects.clear();
    let clean = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            &clean_project,
            0,
            &mut provider,
            W,
            H,
        )
        .expect("clean frame");

    assert!(
        max_channel_diff(&with_fx.data, &bypassed.data) >= 20,
        "bypass_all_fx must visibly disable color grading"
    );
    assert_eq!(
        bypassed.data, clean.data,
        "bypass_all_fx must match an effect-free scene"
    );
    // Export / render_frame paths (default scene options) keep effects active and never accept
    // viewport display flags.
    let exported_path = compositor
        .render_rgba8_frame(&gpu.device, &gpu.queue, &project, 0, &mut provider, W, H)
        .expect("export default frame");
    assert_eq!(exported_path.data, with_fx.data);
    let nv12 = compositor
        .render_nv12(&gpu.device, &gpu.queue, &project, 0, &mut provider, W, H)
        .expect("export nv12");
    let mut clean_provider =
        MockProvider::new().with("src", solid_rgba(W, H, [110, 120, 140, 255]));
    let clean_nv12 = compositor
        .render_nv12(
            &gpu.device,
            &gpu.queue,
            &clean_project,
            0,
            &mut clean_provider,
            W,
            H,
        )
        .expect("clean nv12");
    assert!(
        clean_nv12.y != nv12.y || clean_nv12.uv != nv12.uv,
        "render_frame/export must include effects"
    );
    assert_eq!(
        project, before,
        "rendering preview bypass must not mutate the project"
    );
    assert!(project.validate().is_ok());
}

#[test]
fn contain_and_cover_fill_golden_difference() {
    let (gpu, compositor) = setup();
    let width = 180;
    let height = 320;
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, 320, 180, 0),
    );
    let mut provider = MockProvider::new().with("src", solid_rgba(320, 180, [220, 40, 30, 255]));
    let contain = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            width,
            height,
        )
        .expect("contain frame");
    assert_pixel_close(
        &contain.data,
        width,
        90,
        160,
        [220, 40, 30, 255],
        2,
        "contain center",
    );
    assert_eq!(
        pixel_rgba(&contain.data, width, 90, 8)[3],
        0,
        "contain letterboxes transparent top bars"
    );

    clip_mut(&mut project, 0, 0).transform.fit = FitMode::Cover;
    let cover = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            width,
            height,
        )
        .expect("cover frame");
    assert_pixel_close(
        &cover.data,
        width,
        90,
        160,
        [220, 40, 30, 255],
        2,
        "cover center",
    );
    assert_pixel_close(
        &cover.data,
        width,
        90,
        8,
        [220, 40, 30, 255],
        2,
        "cover fills top",
    );
    assert_pixel_close(
        &cover.data,
        width,
        8,
        8,
        [220, 40, 30, 255],
        2,
        "cover fills corner",
    );
    assert!(
        max_channel_diff(&contain.data, &cover.data) > 100,
        "Contain and Cover must visibly differ"
    );
}

const GEOMETRY_WIDTH: u32 = 64;
const GEOMETRY_HEIGHT: u32 = 36;

struct GeometryEdits {
    crop: Crop,
    position: Vec2,
    scale: f32,
    rotation: f32,
}

fn geometry_edits() -> GeometryEdits {
    GeometryEdits {
        crop: Crop {
            left: 0.1,
            right: 0.15,
            top: 0.05,
            bottom: 0.1,
        },
        position: Vec2::new(0.12, -0.08),
        scale: 0.75,
        rotation: 22.0,
    }
}

fn geometry_project_and_provider() -> (Project, MockProvider) {
    let mut project = project_with_tracks(
        GEOMETRY_WIDTH,
        GEOMETRY_HEIGHT,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("clip", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, GEOMETRY_WIDTH, GEOMETRY_HEIGHT, 0),
    );
    let colors = [
        [230, 40, 40, 255],
        [40, 220, 60, 255],
        [50, 70, 230, 255],
        [240, 220, 50, 255],
    ];
    let provider = MockProvider::new().with(
        "src",
        quadrant_rgba(GEOMETRY_WIDTH, GEOMETRY_HEIGHT, colors),
    );

    (project, provider)
}

fn geometry_preview_override(edits: &GeometryEdits) -> PreviewOverride {
    PreviewOverride {
        trim: None,
        clip_id: ClipId::from("clip"),
        source_start: 0,
        target_track_id: TrackId::from("v"),
        timeline_start: 0,
        video_fade: None,
        group: Vec::new(),
        position: Some(edits.position),
        scale: Some(edits.scale),
        rotation: Some(edits.rotation),
        crop: Some(edits.crop),
        fit: Some(FitMode::Contain),
    }
}

fn geometry_transaction(edits: &GeometryEdits) -> Transaction {
    let clip_id = ClipId::from("clip");

    Transaction::new(
        "gizmo geometry",
        EditSource::Human,
        vec![
            EditCommand::SetProperty {
                change: PropertyChange::TransformPosition {
                    clip_id: clip_id.clone(),
                    value: edits.position,
                },
            },
            EditCommand::SetProperty {
                change: PropertyChange::TransformScale {
                    clip_id: clip_id.clone(),
                    value: edits.scale,
                },
            },
            EditCommand::SetProperty {
                change: PropertyChange::TransformRotation {
                    clip_id: clip_id.clone(),
                    value: edits.rotation,
                },
            },
            EditCommand::SetProperty {
                change: PropertyChange::Crop {
                    clip_id,
                    value: edits.crop,
                },
            },
        ],
    )
}

#[test]
fn preview_geometry_override_matches_committed_transaction() {
    const W: u32 = 64;
    const H: u32 = 36;

    let (gpu, compositor) = setup();
    let (project, mut provider) = geometry_project_and_provider();
    let edits = geometry_edits();
    let preview_override = geometry_preview_override(&edits);
    let transient = compositor
        .render_rgba8_frame_with_override(
            &gpu.device,
            &gpu.queue,
            &project,
            0,
            &mut provider,
            W,
            H,
            Some(&preview_override),
        )
        .expect("transient geometry frame");
    let before = project.clone();
    let mut engine = ProjectEngine::new(project.clone()).expect("engine");
    let outcome = engine
        .apply(geometry_transaction(&edits))
        .expect("commit geometry");
    let committed = compositor
        .render_rgba8_frame(
            &gpu.device,
            &gpu.queue,
            outcome.snapshot.project(),
            0,
            &mut provider,
            W,
            H,
        )
        .expect("committed frame");
    assert_frame_close(
        &transient.data,
        &committed.data,
        3,
        48.0,
        "transient geometry override vs committed transaction",
    );
    assert_eq!(
        project, before,
        "preview override must not mutate the project"
    );
    let committed_clip = engine.project().find_clip(&ClipId::from("clip")).unwrap().2;
    assert_eq!(committed_clip.transform.fit, FitMode::Contain);
}

#[test]
fn color_grade_does_not_tint_missing_media_placeholder() {
    const W: u32 = 64;
    const H: u32 = 36;

    let (gpu, compositor) = setup();
    let mut project = project_with_tracks(
        W,
        H,
        vec![track(
            "t1",
            TrackKind::OverlayText,
            vec![Clip::new_text(
                ClipId::from("placeholder"),
                TextClipData::plain("placeholder"),
                0,
                1_000_000,
            )],
        )],
    );
    let mut provider = MockProvider::failing();
    let base = compositor
        .render_rgba8_frame(&gpu.device, &gpu.queue, &project, 0, &mut provider, W, H)
        .expect("placeholder base");
    clip_mut(&mut project, 0, 0)
        .effects
        .push(color_grade_effect());
    let graded = compositor
        .render_rgba8_frame(&gpu.device, &gpu.queue, &project, 0, &mut provider, W, H)
        .expect("placeholder graded");
    assert_eq!(
        graded.data, base.data,
        "ColorGrade must not alter the deterministic MissingMedia/text placeholder"
    );
}
