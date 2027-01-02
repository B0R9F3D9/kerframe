use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AudioCrossfade, AudioStreamInfo, CanvasSettings,
    Clip, ClipId, CrossfadeCurve, EditCommand, EditSource, Project, ProjectEngine, ProjectEvent,
    PropertyChange, TimeRemap, TimeUs, Track, TrackId, TrackKind, Transaction, TrimEdge,
    from_json_str, online_asset, to_json_string,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn audio_asset(id: &str, duration_us: TimeUs) -> Asset {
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

fn video_asset(id: &str, duration_us: TimeUs) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us,
            width: 16,
            height: 16,
            ..AssetMetadata::default()
        },
    ))
}

fn clip(
    id: &str,
    asset_id: &str,
    timeline_start: TimeUs,
    source_in: TimeUs,
    duration: TimeUs,
) -> Clip {
    Clip::new_media(
        ClipId::from(id),
        AssetId::from(asset_id),
        timeline_start,
        source_in,
        duration,
    )
}

fn project_with(track_kind: TrackKind, assets: Vec<Asset>, clips: Vec<Clip>) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    for asset in assets {
        project.insert_asset(asset);
    }
    let mut track = Track::new(TrackId::from("audio"), track_kind, "Audio");
    for clip in clips {
        track.push_clip(clip);
    }
    project.push_track(track);
    project
}

fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

fn crossfade(next: &str, duration_us: TimeUs, curve: CrossfadeCurve) -> AudioCrossfade {
    AudioCrossfade {
        next_clip_id: ClipId::from(next),
        duration_us,
        curve,
    }
}

fn set_crossfade(
    clip_id: &str,
    next: &str,
    duration_us: TimeUs,
    curve: CrossfadeCurve,
) -> EditCommand {
    EditCommand::SetProperty {
        change: PropertyChange::AudioCrossfade {
            clip_id: ClipId::from(clip_id),
            value: Some(crossfade(next, duration_us, curve)),
        },
    }
}

fn transition(project: &Project, clip_id: &str) -> Option<AudioCrossfade> {
    project
        .find_clip(&ClipId::from(clip_id))
        .and_then(|(_, _, clip)| clip.audio.crossfade_out.clone())
}

fn transition_duration(project: &Project, clip_id: &str) -> Option<TimeUs> {
    transition(project, clip_id).map(|fade| fade.duration_us)
}

fn raw_set_crossfade(project: &mut Project, index: usize, fade: AudioCrossfade) {
    let track = Arc::make_mut(&mut project.timeline.tracks[0]);
    Arc::make_mut(&mut track.clips[index]).audio.crossfade_out = Some(fade);
}

fn changed_clips(event: ProjectEvent) -> TestResult<Vec<ClipId>> {
    match event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        } => Ok(changed_entities.clips),
        _ => Err("expected a committed transaction event".into()),
    }
}

fn setup_ab() -> TestResult<ProjectEngine> {
    let project = project_with(
        TrackKind::Audio,
        vec![audio_asset("a", 100_000), audio_asset("b", 100_000)],
        vec![
            clip("left", "a", 0, 5_000, 20_000),
            clip("right", "b", 20_000, 10_000, 20_000),
        ],
    );
    Ok(ProjectEngine::new(project)?)
}

fn setup_ab_crossfade(duration_us: TimeUs) -> TestResult<ProjectEngine> {
    let project = project_with(
        TrackKind::Audio,
        vec![audio_asset("a", 100_000), audio_asset("b", 100_000)],
        vec![
            clip("a", "a", 0, 10_000, 20_000),
            clip("b", "b", 20_000, 10_000, 20_000),
        ],
    );
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "Crossfade",
        vec![set_crossfade("a", "b", duration_us, CrossfadeCurve::Linear)],
    ))?;
    Ok(engine)
}

fn setup_abc() -> TestResult<ProjectEngine> {
    let project = project_with(
        TrackKind::Audio,
        vec![
            audio_asset("a", 100_000),
            audio_asset("b", 100_000),
            audio_asset("c", 100_000),
        ],
        vec![
            clip("a", "a", 0, 10_000, 20_000),
            clip("b", "b", 20_000, 10_000, 20_000),
            clip("c", "c", 40_000, 10_000, 20_000),
        ],
    );
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "Crossfades",
        vec![
            set_crossfade("a", "b", 10_000, CrossfadeCurve::Linear),
            set_crossfade("b", "c", 10_000, CrossfadeCurve::Linear),
        ],
    ))?;
    Ok(engine)
}

#[test]
fn audio_crossfade_json_defaults_and_roundtrip() -> TestResult {
    let project = project_with(
        TrackKind::Audio,
        vec![audio_asset("source", 100_000)],
        vec![clip("clip", "source", 0, 0, 20_000)],
    );
    let json = to_json_string(&project)?;
    assert!(!json.contains("micro_fade_us"));
    assert!(!json.contains("crossfade_out"));
    assert!(!json.contains("trimmed_start"));
    assert!(!json.contains("trimmed_end"));
    let parsed = from_json_str(&json)?;
    let (_, _, parsed_clip) = parsed
        .find_clip(&ClipId::from("clip"))
        .ok_or("missing parsed clip")?;
    assert_eq!(parsed_clip.audio.micro_fade_us, 5_000);
    assert_eq!(parsed_clip.audio.crossfade_out, None);

    let micro = PropertyChange::AudioMicroFade {
        clip_id: ClipId::from("left"),
        duration_us: 12_000,
    };
    let encoded = serde_json::to_string(&micro)?;
    assert_eq!(serde_json::from_str::<PropertyChange>(&encoded)?, micro);
    let fade = PropertyChange::AudioCrossfade {
        clip_id: ClipId::from("left"),
        value: Some(crossfade("right", 10_000, CrossfadeCurve::Linear)),
    };
    let encoded = serde_json::to_string(&fade)?;
    assert_eq!(serde_json::from_str::<PropertyChange>(&encoded)?, fade);

    let mut engine = setup_ab()?;
    engine.apply(tx(
        "Set properties",
        vec![
            EditCommand::SetProperty { change: micro },
            set_crossfade("left", "right", 10_000, CrossfadeCurve::Linear),
        ],
    ))?;
    let json = to_json_string(engine.project())?;
    assert!(json.contains("\"micro_fade_us\": 12000"));
    assert!(json.contains("\"crossfade_out\""));
    assert!(json.contains("\"next_clip_id\": \"right\""));
    assert!(json.contains("\"curve\": \"linear\""));
    let parsed = from_json_str(&json)?;
    assert_eq!(to_json_string(&parsed)?, json);
    let (_, _, parsed_left) = parsed
        .find_clip(&ClipId::from("left"))
        .ok_or("missing parsed left clip")?;
    assert_eq!(parsed_left.audio.micro_fade_us, 12_000);
    assert_eq!(
        parsed_left.audio.crossfade_out,
        Some(crossfade("right", 10_000, CrossfadeCurve::Linear))
    );
    Ok(())
}

#[test]
fn audio_properties_validate_ranges_and_are_undoable() -> TestResult {
    let mut engine = setup_ab_crossfade(10_000)?;
    let clip_id = ClipId::from("a");
    for invalid in [1_i64, 4_999, 20_001, -1] {
        let revision = engine.revision();
        let result = engine.apply(tx(
            "Bad micro fade",
            vec![EditCommand::SetProperty {
                change: PropertyChange::AudioMicroFade {
                    clip_id: clip_id.clone(),
                    duration_us: invalid,
                },
            }],
        ));
        assert!(result.is_err(), "micro fade {invalid} must be rejected");
        assert_eq!(engine.revision(), revision);
        assert_eq!(
            engine
                .project()
                .find_clip(&clip_id)
                .map(|(_, _, clip)| clip.audio.micro_fade_us),
            Some(5_000)
        );
    }
    for valid in [0, 5_000, 12_000, 20_000] {
        engine.apply(tx(
            "Set micro fade",
            vec![EditCommand::SetProperty {
                change: PropertyChange::AudioMicroFade {
                    clip_id: clip_id.clone(),
                    duration_us: valid,
                },
            }],
        ))?;
        assert_eq!(
            engine
                .project()
                .find_clip(&clip_id)
                .map(|(_, _, clip)| clip.audio.micro_fade_us),
            Some(valid)
        );
        engine.undo()?;
        assert_eq!(
            engine
                .project()
                .find_clip(&clip_id)
                .map(|(_, _, clip)| clip.audio.micro_fade_us),
            Some(5_000)
        );
    }
    for invalid in [0, -100] {
        let revision = engine.revision();
        let result = engine.apply(tx(
            "Bad crossfade duration",
            vec![EditCommand::SetProperty {
                change: PropertyChange::AudioCrossfade {
                    clip_id: clip_id.clone(),
                    value: Some(crossfade("b", invalid, CrossfadeCurve::Linear)),
                },
            }],
        ));
        assert!(result.is_err());
        assert_eq!(engine.revision(), revision);
    }
    let before = engine.project().clone();
    engine.apply(tx(
        "Remove crossfade",
        vec![EditCommand::SetProperty {
            change: PropertyChange::AudioCrossfade {
                clip_id,
                value: None,
            },
        }],
    ))?;
    assert_eq!(transition(engine.project(), "a"), None);
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    engine.redo()?;
    assert_eq!(transition(engine.project(), "a"), None);
    Ok(())
}

#[test]
fn crossfade_validation_rejects_bad_topology() -> TestResult {
    let asset = |id: &str| audio_asset(id, 100_000);
    let two = |right_start: TimeUs| {
        project_with(
            TrackKind::Audio,
            vec![asset("a"), asset("b")],
            vec![
                clip("a", "a", 0, 5_000, 20_000),
                clip("b", "b", right_start, 10_000, 20_000),
            ],
        )
    };
    let mut valid = two(20_000);
    raw_set_crossfade(
        &mut valid,
        0,
        crossfade("b", 10_000, CrossfadeCurve::Linear),
    );
    assert!(valid.validate().is_ok());

    let mut wrong_target = valid.clone();
    raw_set_crossfade(
        &mut wrong_target,
        0,
        crossfade("missing", 10_000, CrossfadeCurve::Linear),
    );
    assert!(wrong_target.validate().is_err());

    let mut last_clip = valid.clone();
    raw_set_crossfade(
        &mut last_clip,
        1,
        crossfade("b", 10_000, CrossfadeCurve::Linear),
    );
    assert!(last_clip.validate().is_err());

    let mut gap = two(25_000);
    raw_set_crossfade(&mut gap, 0, crossfade("b", 10_000, CrossfadeCurve::Linear));
    assert!(gap.validate().is_err());

    let mut skipped_neighbor = project_with(
        TrackKind::Audio,
        vec![asset("a"), asset("b"), asset("c")],
        vec![
            clip("a", "a", 0, 5_000, 20_000),
            clip("b", "b", 20_000, 10_000, 20_000),
            clip("c", "c", 40_000, 10_000, 20_000),
        ],
    );
    raw_set_crossfade(
        &mut skipped_neighbor,
        0,
        crossfade("c", 10_000, CrossfadeCurve::Linear),
    );
    assert!(skipped_neighbor.validate().is_err());

    let mut video = project_with(
        TrackKind::Video,
        vec![video_asset("a", 100_000), video_asset("b", 100_000)],
        vec![
            clip("a", "a", 0, 0, 20_000),
            clip("b", "b", 20_000, 0, 20_000),
        ],
    );
    raw_set_crossfade(
        &mut video,
        0,
        crossfade("b", 10_000, CrossfadeCurve::Linear),
    );
    assert!(video.validate().is_err());
    Ok(())
}

#[test]
fn crossfade_validation_checks_overlaps_and_handles() -> TestResult {
    // Odd durations: before = ceil(D/2) = 3, after = floor(D/2) = 2.
    assert_eq!(crossfade("b", 5, CrossfadeCurve::Linear).lengths(), (3, 2));
    let overlap_project = |middle_duration: TimeUs| {
        let mut project = project_with(
            TrackKind::Audio,
            vec![
                audio_asset("a", 500_000),
                audio_asset("b", 500_000),
                audio_asset("c", 500_000),
            ],
            vec![
                clip("a", "a", 0, 50_000, 20_000),
                clip("b", "b", 20_000, 50_000, middle_duration),
                clip("c", "c", 20_000 + middle_duration, 50_000, 20_000),
            ],
        );
        raw_set_crossfade(&mut project, 0, crossfade("b", 5, CrossfadeCurve::Linear));
        raw_set_crossfade(&mut project, 1, crossfade("c", 5, CrossfadeCurve::Linear));
        project
    };
    assert!(overlap_project(5).validate().is_ok());
    assert!(overlap_project(4).validate().is_err());

    let handles = |left_asset_us: TimeUs,
                   left_source_in: TimeUs,
                   right_source_in: TimeUs,
                   right_duration: TimeUs| {
        let mut project = project_with(
            TrackKind::Audio,
            vec![audio_asset("a", left_asset_us), audio_asset("b", 100_000)],
            vec![
                clip("a", "a", 0, left_source_in, 10_000),
                clip("b", "b", 10_000, right_source_in, right_duration),
            ],
        );
        raw_set_crossfade(
            &mut project,
            0,
            crossfade("b", 4_000, CrossfadeCurve::Linear),
        );
        project
    };
    assert!(handles(20_000, 10_000, 5_000, 10_000).validate().is_err());
    assert!(handles(30_000, 10_000, 5_000, 10_000).validate().is_ok());
    assert!(handles(30_000, 5_000, 1_000, 10_000).validate().is_err());
    assert!(handles(30_000, 5_000, 2_000, 10_000).validate().is_ok());
    Ok(())
}

#[test]
fn crossfade_validation_checks_speed_remapped_handles() -> TestResult {
    let mut slow_tail = clip("a", "a", 0, 5_000, 8_000);
    slow_tail.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    let mut speed_tail = project_with(
        TrackKind::Audio,
        vec![audio_asset("a", 30_000), audio_asset("b", 100_000)],
        vec![slow_tail, clip("b", "b", 8_000, 30_000, 8_000)],
    );
    raw_set_crossfade(
        &mut speed_tail,
        0,
        crossfade("b", 10_000, CrossfadeCurve::Linear),
    );
    assert!(speed_tail.validate().is_err());

    let speed_head = |right_source_in: TimeUs| {
        let mut right = clip("b", "b", 30_000, right_source_in, 30_000);
        right.time_remap = TimeRemap::Constant {
            speed: 0.5,
            reverse: false,
        };
        let mut project = project_with(
            TrackKind::Audio,
            vec![audio_asset("a", 100_000), audio_asset("b", 100_000)],
            vec![clip("a", "a", 0, 5_000, 30_000), right],
        );
        raw_set_crossfade(
            &mut project,
            0,
            crossfade("b", 24_000, CrossfadeCurve::Linear),
        );
        project
    };
    assert!(speed_head(5_000).validate().is_err());
    assert!(speed_head(6_000).validate().is_ok());
    Ok(())
}

#[test]
fn remove_clip_clears_incoming_crossfade_and_undoes() -> TestResult {
    let mut engine = setup_abc()?;
    let before = engine.project().clone();
    let outcome = engine.apply(tx(
        "Remove b",
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("b"),
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("a")));
    assert!(changed.contains(&ClipId::from("b")));
    assert!(transition(engine.project(), "a").is_none());
    assert!(engine.project().find_clip(&ClipId::from("b")).is_none());
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn move_clip_clears_only_broken_crossfades_and_undoes() -> TestResult {
    let mut engine = setup_abc()?;
    let before = engine.project().clone();

    let outcome = engine.apply(tx(
        "Move c",
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c"),
            target_track_id: TrackId::from("audio"),
            timeline_start: 60_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("b")));
    assert!(changed.contains(&ClipId::from("c")));
    assert!(!changed.contains(&ClipId::from("a")));
    assert_eq!(transition_duration(engine.project(), "a"), Some(10_000));
    assert!(transition(engine.project(), "b").is_none());
    engine.undo()?;
    assert_eq!(engine.project(), &before);

    let outcome = engine.apply(tx(
        "Move b",
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("b"),
            target_track_id: TrackId::from("audio"),
            timeline_start: 100_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("a")));
    assert!(changed.contains(&ClipId::from("b")));
    assert!(!changed.contains(&ClipId::from("c")));
    assert!(transition(engine.project(), "a").is_none());
    assert!(transition(engine.project(), "b").is_none());
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn trim_clip_clamps_or_deletes_crossfades_and_undoes() -> TestResult {
    let mut engine = setup_ab_crossfade(18_000)?;
    let before = engine.project().clone();

    let outcome = engine.apply(tx(
        "Trim b start",
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("b"),
            edge: TrimEdge::Start,
            new_boundary: 25_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("a")));
    assert!(changed.contains(&ClipId::from("b")));
    assert!(transition(engine.project(), "a").is_none());
    engine.undo()?;
    assert_eq!(engine.project(), &before);

    engine.apply(tx(
        "Trim a start",
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("a"),
            edge: TrimEdge::Start,
            new_boundary: 15_000,
        }],
    ))?;
    assert_eq!(transition_duration(engine.project(), "a"), Some(10_000));
    engine.undo()?;
    assert_eq!(engine.project(), &before);

    let outcome = engine.apply(tx(
        "Trim b end",
        vec![EditCommand::TrimClip {
            clip_id: ClipId::from("b"),
            edge: TrimEdge::End,
            new_boundary: 25_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("a")));
    assert!(changed.contains(&ClipId::from("b")));
    assert_eq!(transition_duration(engine.project(), "a"), Some(10_001));
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn split_clip_keeps_transition_on_right_half_and_clamps_handles() -> TestResult {
    let mut engine = setup_ab_crossfade(18_000)?;
    let before = engine.project().clone();
    let outcome = engine.apply(tx(
        "Split a near end",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("a"),
            at_us: 19_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    assert!(changed.contains(&ClipId::from("a")));
    let (_, track) = engine
        .project()
        .find_track(&TrackId::from("audio"))
        .ok_or("missing audio track")?;
    assert_eq!(track.clips.len(), 3);
    assert_eq!(track.clips[0].id, ClipId::from("a"));
    assert!(track.clips[0].audio.crossfade_out.is_none());
    let right = &track.clips[1];
    assert_ne!(right.id, ClipId::from("a"));
    assert_eq!(right.duration, 1_000);
    let fade = right
        .audio
        .crossfade_out
        .as_ref()
        .ok_or("right half lost crossfade")?;
    assert_eq!(fade.next_clip_id, ClipId::from("b"));
    assert_eq!(fade.duration_us, 2_000);
    assert!(changed.contains(&right.id));
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn split_middle_clip_clamps_previous_transition_and_keeps_outgoing() -> TestResult {
    let project = project_with(
        TrackKind::Audio,
        vec![
            audio_asset("a", 100_000),
            audio_asset("b", 100_000),
            audio_asset("c", 100_000),
        ],
        vec![
            clip("a", "a", 0, 10_000, 20_000),
            clip("b", "b", 20_000, 10_000, 20_000),
            clip("c", "c", 40_000, 10_000, 20_000),
        ],
    );
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(tx(
        "Crossfades",
        vec![
            set_crossfade("a", "b", 18_000, CrossfadeCurve::Linear),
            set_crossfade("b", "c", 10_000, CrossfadeCurve::Linear),
        ],
    ))?;
    let before = engine.project().clone();
    let outcome = engine.apply(tx(
        "Split b",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("b"),
            at_us: 25_000,
        }],
    ))?;
    let changed = changed_clips(outcome.event)?;
    let (_, track) = engine
        .project()
        .find_track(&TrackId::from("audio"))
        .ok_or("missing audio track")?;
    assert_eq!(track.clips.len(), 4);
    assert_eq!(
        track.clips[0]
            .audio
            .crossfade_out
            .as_ref()
            .map(|f| f.duration_us),
        Some(10_001)
    );
    assert!(track.clips[1].audio.crossfade_out.is_none());
    let right = &track.clips[2];
    assert_eq!(right.duration, 15_000);
    let outgoing = right
        .audio
        .crossfade_out
        .as_ref()
        .ok_or("right half lost outgoing crossfade")?;
    assert_eq!(outgoing.next_clip_id, ClipId::from("c"));
    assert_eq!(outgoing.duration_us, 10_000);
    assert!(changed.contains(&ClipId::from("a")));
    assert!(changed.contains(&ClipId::from("b")));
    assert!(changed.contains(&right.id));
    engine.undo()?;
    assert_eq!(engine.project(), &before);
    Ok(())
}

#[test]
fn audio_validation_returns_main_timeline_levels() -> TestResult {
    let project = project_with(
        TrackKind::Audio,
        vec![audio_asset("tone", 1_000_000)],
        vec![clip("one", "tone", 0, 0, 1_000_000)],
    );

    let levels = project.validate_for_audio()?;

    assert_eq!(levels, vec![vec![0]]);
    assert_eq!(project.timeline_duration_us(), 1_000_000);
    assert!(!project.is_empty());
    Ok(())
}
