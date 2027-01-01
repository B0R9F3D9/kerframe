use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioStreamInfo, CanvasSettings,
    Clip, ClipId, EditCommand, EditSource, Project, ProjectEngine, PropertyChange, Track, TrackId,
    TrackKind, Transaction, from_json_str, to_json_string,
};

#[test]
fn audio_channel_mode_loads_legacy_json_and_is_undoable() -> Result<(), Box<dyn std::error::Error>>
{
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default()))?;
    let track_id = TrackId::from("audio");
    let clip_id = ClipId::from("clip");
    let asset_id = AssetId::from("source");
    let asset = Asset::new(
        asset_id.clone(),
        AssetKind::Audio,
        "source.wav",
        "/source.wav",
        AssetMetadata {
            duration_us: 100_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 1,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 44_100,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    );
    let mut clip = Clip::new_media(clip_id.clone(), asset_id, 0, 0, 50_000);
    clip.audio.stream_index = 1;
    engine.apply(Transaction::new(
        "Setup",
        EditSource::Human,
        vec![
            EditCommand::AddAsset { asset },
            EditCommand::AddTrack {
                track: Track::new(track_id.clone(), TrackKind::Audio, "Audio"),
            },
            EditCommand::AddClip {
                track_id,
                clip: Box::new(clip),
            },
        ],
    ))?;

    let mut json: serde_json::Value = serde_json::from_str(&to_json_string(engine.project())?)?;
    let audio = json["timeline"]["tracks"][0]["clips"][0]["audio"]
        .as_object_mut()
        .ok_or("missing audio properties")?;
    assert!(audio.remove("channel_mode").is_some());
    let legacy = from_json_str(&serde_json::to_string(&json)?)?;
    let mode = |project: &Project| {
        project
            .find_clip(&clip_id)
            .map(|(_, _, clip)| clip.audio.channel_mode)
    };
    assert_eq!(mode(&legacy), Some(AudioChannelMode::Stereo));

    let change = PropertyChange::AudioChannelMode {
        clip_id: clip_id.clone(),
        value: AudioChannelMode::RightOnly,
    };
    let encoded = serde_json::to_string(&change)?;
    assert_eq!(serde_json::from_str::<PropertyChange>(&encoded)?, change);
    assert!(encoded.contains(r#""value":"right_only""#));

    engine.apply(Transaction::new(
        "Change channel mode",
        EditSource::Human,
        vec![EditCommand::SetProperty { change }],
    ))?;
    assert_eq!(mode(engine.project()), Some(AudioChannelMode::RightOnly));
    engine.undo()?;
    assert_eq!(mode(engine.project()), Some(AudioChannelMode::Stereo));
    engine.redo()?;
    assert_eq!(mode(engine.project()), Some(AudioChannelMode::RightOnly));
    Ok(())
}
