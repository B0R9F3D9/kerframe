use std::sync::Arc;

use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, Project,
    ProjectAudioUpdateKind, TextClipData, Track, TrackId, TrackKind,
    audio_project_change_touches_window, classify_project_audio_update,
    projects_equivalent_ignoring_audio_mix_params,
};

fn project_with_audio() -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset::new(
        AssetId::from("tone"),
        AssetKind::Audio,
        "tone.wav",
        "/tmp/tone.wav",
        AssetMetadata::default(),
    ));
    let mut track = Track::new(TrackId::from("a1"), TrackKind::Audio, "A1");
    let mut clip = Clip::new_media(ClipId::from("c1"), AssetId::from("tone"), 0, 0, 1_000_000);
    clip.audio.volume = Animated::Static(0.75);
    track.push_clip(clip);
    project.push_track(track);
    project
}

#[test]
fn audio_mix_param_helpers_distinguish_live_gain_and_volume_changes() {
    let first = project_with_audio();
    let mut gain = first.clone();
    Arc::make_mut(&mut gain.timeline.tracks[0]).gain_db = -6.0;
    assert!(projects_equivalent_ignoring_audio_mix_params(&first, &gain));

    let mut volume = first.clone();
    Arc::make_mut(&mut volume.timeline.tracks[0])
        .clip_mut(0)
        .expect("clip")
        .audio
        .volume = Animated::Static(0.25);
    assert!(projects_equivalent_ignoring_audio_mix_params(
        &first, &volume
    ));

    let mut moved = first.clone();
    Arc::make_mut(&mut moved.timeline.tracks[0])
        .clip_mut(0)
        .expect("clip")
        .timeline_start = 500;
    assert!(!projects_equivalent_ignoring_audio_mix_params(
        &first, &moved
    ));
    assert!(!projects_equivalent_ignoring_audio_mix_params(
        &moved, &volume
    ));
}

#[test]
fn audio_update_classification_separates_visual_params_and_structural_changes() {
    let first = project_with_audio();

    let mut visual = first.clone();
    let mut text = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    text.push_clip(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        1_000_000,
    ));
    visual.push_track(text);
    assert_eq!(
        classify_project_audio_update(&first, &visual),
        ProjectAudioUpdateKind::VisualOnly
    );
    assert!(!audio_project_change_touches_window(
        &first, &visual, 0, 1_000_000
    ));

    let mut gain = first.clone();
    Arc::make_mut(&mut gain.timeline.tracks[0]).gain_db = -3.0;
    assert_eq!(
        classify_project_audio_update(&first, &gain),
        ProjectAudioUpdateKind::AudioParamsOnly
    );
    assert!(audio_project_change_touches_window(
        &first, &gain, 0, 1_000_000
    ));

    let mut with_late = first;
    let mut late = Clip::new_media(
        ClipId::from("late"),
        AssetId::from("tone"),
        2_000_000,
        0,
        500_000,
    );
    late.audio.micro_fade_us = 0;
    Arc::make_mut(&mut with_late.timeline.tracks[0]).push_clip(late);
    let mut move_outside = with_late.clone();
    Arc::make_mut(&mut move_outside.timeline.tracks[0])
        .clip_mut(1)
        .expect("late clip")
        .timeline_start = 4_000_000;
    assert_eq!(
        classify_project_audio_update(&with_late, &move_outside),
        ProjectAudioUpdateKind::StructuralAudio
    );
    assert!(!audio_project_change_touches_window(
        &with_late,
        &move_outside,
        0,
        250_000
    ));
    assert!(audio_project_change_touches_window(
        &with_late,
        &move_outside,
        1_900_000,
        2_400_000
    ));
}
