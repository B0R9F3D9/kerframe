use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet, VideoFrame};
use kerframe_core::{
    Animated, AssetId, AssetKind, Clip, ClipId, ColorMetadata, PixelFormat, Project, Track,
    TrackId, TrackKind,
};
use kerframe_render::scene::{LayerContent, prepare_scene};

#[test]
fn visible_layers_form_one_ordered_batch_with_independent_errors() {
    struct Batch;
    impl FrameProvider for Batch {
        fn frames(&mut self, _: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
            Err(FrameError::Decode("unexpected single-layer decode".into()))
        }
        fn frames_batch(
            &mut self,
            requests: &[FrameRequest<'_>],
        ) -> Vec<Result<FrameSet, FrameError>> {
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].virtual_lane, Some(&TrackId::from("bottom")));
            assert_eq!(requests[1].virtual_lane, Some(&TrackId::from("top")));
            let frame = VideoFrame::new(
                1,
                1,
                PixelFormat::Rgba,
                vec![kerframe_core::frames::Plane::new(vec![255; 4], 4)],
                ColorMetadata::default(),
                0,
            );
            vec![
                Err(FrameError::Decode("missing".into())),
                Ok(FrameSet::single(frame)),
            ]
        }
    }
    let mut project = Project::new(kerframe_core::CanvasSettings::default());
    let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
        AssetId::from("a"),
        AssetKind::Image,
        "a.png",
        "",
        kerframe_core::AssetMetadata::default(),
    ));
    project.insert_asset(asset.clone());
    for id in ["bottom", "hidden", "top"] {
        let mut track = Track::new(TrackId::from(id), TrackKind::Video, id);
        track.hidden = id == "hidden";
        track.push_clip(Clip::new_media(
            ClipId::from(id),
            asset.id.clone(),
            0,
            0,
            1_000_000,
        ));
        project.push_track(track);
    }
    let scene = prepare_scene(&project, 0, &mut Batch, 320, 180, 4096);
    assert_eq!(scene.layers.len(), 2);
    assert!(matches!(scene.layers[0].content, LayerContent::Placeholder));
    assert!(matches!(scene.layers[1].content, LayerContent::Frame(_)));
}

#[test]
fn empty_scene_skips_provider_batch_and_reports_zero_decode_time() {
    struct UnusedProvider;
    impl FrameProvider for UnusedProvider {
        fn frames(&mut self, _: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
            panic!("empty scene must not request a single frame");
        }
        fn frames_batch(&mut self, _: &[FrameRequest<'_>]) -> Vec<Result<FrameSet, FrameError>> {
            panic!("empty scene must not call frames_batch");
        }
    }
    let project = Project::new(kerframe_core::CanvasSettings::default());
    let mut provider = UnusedProvider;
    let scene = prepare_scene(&project, 0, &mut provider, 320, 180, 4096);
    assert!(scene.layers.is_empty());
    assert_eq!(scene.decode_time, std::time::Duration::ZERO);
}

#[derive(Default)]
struct Lanes(Vec<TrackId>);

impl FrameProvider for Lanes {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
        self.0.extend(request.virtual_lane.cloned());
        Err(FrameError::Decode("placeholder".into()))
    }
}

#[test]
fn adjacent_opaque_crops_skip_hidden_decode_but_uncertain_edges_retain_it() {
    let run = |start: f32, opacity: f32, alpha: bool, radius: f32| {
        let mut project = Project::new(kerframe_core::CanvasSettings::default());
        let meta = kerframe_core::AssetMetadata {
            width: 1920,
            height: 1080,
            has_alpha: alpha,
            pixel_format: PixelFormat::Nv12,
            ..Default::default()
        };
        let asset = kerframe_core::online_asset(kerframe_core::Asset::new(
            AssetId::from("a"),
            AssetKind::Video,
            "a.mp4",
            "",
            meta,
        ));
        project.insert_asset(asset.clone());
        for id in ["base", "left", "right"] {
            let mut track = Track::new(TrackId::from(id), TrackKind::Video, id);
            let mut clip = Clip::new_media(ClipId::from(id), asset.id.clone(), 0, 0, 1_000_000);
            if id == "left" {
                clip.crop.right = 0.5;
            } else if id == "right" {
                clip.crop.left = start;
                clip.transform.opacity = Animated::Static(opacity);
                clip.layer_params.corner_radius = Animated::Static(radius);
            }
            track.push_clip(clip);
            project.push_track(track);
        }

        let mut provider = Lanes::default();
        let scene = prepare_scene(&project, 0, &mut provider, 320, 180, 4096);

        assert_eq!(scene.layers.len(), provider.0.len());
        provider.0
    };

    let all = ["base", "left", "right"].map(TrackId::from);
    assert_eq!(
        run(0.5, 1.0, false, 0.),
        ["left", "right"].map(TrackId::from)
    );
    assert_eq!(run(0.50001, 1.0, false, 0.), all);
    assert_eq!(run(0.5, 0.999, false, 0.), all);
    assert_eq!(run(0.5, 1.0, true, 0.), all);
    assert_eq!(run(0.5, 1.0, false, 0.1), all);
}
