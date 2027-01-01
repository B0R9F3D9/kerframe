use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet, VideoFrame};
use kerframe_core::{
    AssetId, AssetKind, Clip, ClipId, ColorMetadata, PixelFormat, Project, Track, TrackId,
    TrackKind,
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
