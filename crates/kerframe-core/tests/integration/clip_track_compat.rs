use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, EditCommand,
    EditSource, Project, ProjectEngine, Track, TrackId, TrackKind, Transaction,
};

fn media_asset(kind: AssetKind, id: &str) -> Asset {
    let (width, height) = if kind == AssetKind::Video {
        (16, 16)
    } else {
        (0, 0)
    };
    let mut metadata = AssetMetadata {
        duration_us: 5_000_000,
        width,
        height,
        ..Default::default()
    };
    if kind != AssetKind::Image {
        metadata.audio_streams.push(kerframe_core::AudioStreamInfo {
            stream_index: 1,
            codec: "pcm_s16le".to_owned(),
            sample_rate: 48_000,
            channels: 2,
            language: None,
        });
    }
    Asset::new(
        AssetId::from(id),
        kind,
        format!("{id}.mov"),
        format!("/tmp/{id}.mov"),
        metadata,
    )
}

#[test]
fn media_clip_is_rejected_on_overlay_text_track_and_move_is_atomic()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(media_asset(AssetKind::Video, "video"));
    let mut video_track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    video_track.push_clip(Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("video"),
        0,
        0,
        1_000_000,
    ));
    project.push_track(video_track);
    project.push_track(Track::new(
        TrackId::from("t1"),
        TrackKind::OverlayText,
        "T1",
    ));
    project.validate()?;

    // The invariant is enforced both at validation and during MoveClip without mutating.
    let mut invalid = project.clone();
    Arc::make_mut(&mut invalid.timeline.tracks[1]).push_clip(Clip::new_media(
        ClipId::from("bad"),
        AssetId::from("video"),
        0,
        0,
        1_000_000,
    ));
    assert!(invalid.validate().is_err());

    let mut engine = ProjectEngine::new(project)?;
    let result = engine.apply(Transaction::new(
        "Move clip",
        EditSource::Human,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("clip"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 0,
        }],
    ));
    assert!(
        result.is_err(),
        "video clip must not move onto overlay text"
    );
    assert_eq!(engine.revision(), 0);
    assert_eq!(engine.project().timeline.tracks[0].clips.len(), 1);
    assert!(engine.project().timeline.tracks[1].clips.is_empty());

    // Text clips stay restricted to Overlay/Text tracks.
    let mut text_on_video = engine.project().clone();
    Arc::make_mut(&mut text_on_video.timeline.tracks[0]).push_clip(Clip::new_text(
        ClipId::from("title"),
        kerframe_core::TextClipData::plain("Title"),
        0,
        1_000_000,
    ));
    assert!(text_on_video.validate().is_err());
    Ok(())
}
