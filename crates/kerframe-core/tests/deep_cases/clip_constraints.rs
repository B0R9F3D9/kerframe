use super::support::*;

fn move_cmd(clip: &str, target: &str, start: i64) -> EditCommand {
    EditCommand::MoveClip {
        clip_id: ClipId::from(clip),
        target_track_id: TrackId::from(target),
        timeline_start: start,
    }
}

fn first_track_clip_names(engine: &ProjectEngine) -> Vec<String> {
    engine.project().timeline.tracks[0]
        .clips
        .iter()
        .map(|clip| clip.id.to_string())
        .collect()
}

fn video_speed_engine(
    speed: f64,
    timeline_start: i64,
    source_in: i64,
    duration: i64,
) -> ProjectEngine {
    let mut clip = media_clip("c1", "v1", timeline_start, source_in, duration);
    clip.time_remap = TimeRemap::Constant {
        speed,
        reverse: false,
    };

    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ])
}

#[test]
fn trim_speed_two_source_range_and_asset_limit() {
    let mut engine = video_speed_engine(2.0, 2_000_000, 2_000_000, 2_000_000);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "speed 2 trim start",
        vec![trim("c1", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.timeline_start, 3_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 4_000_000);
    assert_eq!(clip.source_in + 2_000_000, 6_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "speed 2 stretch left",
        vec![trim("c1", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "speed 2 extend exactly to asset end",
        vec![trim("c1", TrimEdge::End, 6_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 4_000_000);
    assert_eq!(clip.timeline_end(), 6_000_000);
    assert_eq!(clip.source_in + 8_000_000, 10_000_000);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 6_000_001)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_speed_half_source_range_and_asset_limit() {
    let mut engine = video_speed_engine(0.5, 0, 2_000_000, 4_000_000);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "speed 0.5 trim start",
        vec![trim("c1", TrimEdge::Start, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 2_000_000);
    assert_eq!(clip.source_in, 3_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "speed 0.5 extend to asset end",
        vec![trim("c1", TrimEdge::End, 16_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 16_000_000);
    assert_eq!(clip.source_in, 2_000_000);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 16_000_001)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_speed_one_and_half_rounding_bounds() {
    let mut engine = video_speed_engine(1.5, 1_000_000, 2_000_000, 2_000_000);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "speed 1.5 trim start",
        vec![trim("c1", TrimEdge::Start, 2_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.source_in, 3_500_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    apply(
        &mut engine,
        "speed 1.5 extend within rounding",
        vec![trim("c1", TrimEdge::End, 6_333_333)],
    );
    assert_eq!(clip_ref(&engine, "c1").duration, 5_333_333);
    engine.undo().unwrap();
    let error = apply_err(&mut engine, vec![trim("c1", TrimEdge::End, 6_333_334)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn trim_fractional_speed_source_in_rounding() {
    let mut engine = video_speed_engine(0.333, 0, 2_000_000, 4_000_000);

    apply(
        &mut engine,
        "speed 0.333 trim start",
        vec![trim("c1", TrimEdge::Start, 1_000_000)],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_eq!(clip.source_in, 2_333_000);
    assert_eq!(clip.duration, 3_000_000);
}

#[test]
fn trim_audio_clip_respects_speed_source_in() {
    let mut audio = media_clip("ac", "a1", 2_000_000, 0, 4_000_000);
    audio.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    audio.audio.stream_index = 1;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("a1", audio),
    ]);

    apply(
        &mut engine,
        "audio speed trim start",
        vec![trim("ac", TrimEdge::Start, 3_000_000)],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.source_in, 2_000_000);
    assert_eq!(clip.duration, 3_000_000);
    assert_eq!(clip.audio.stream_index, 1);
}

#[test]
fn audio_fades_are_preserved_when_trimmed_or_split_shorter_than_fades() {
    // Policy: core keeps clip-relative fade_in_us/fade_out_us verbatim on TrimClip/SplitClip;
    // values larger than the resulting clip duration stay valid model data and are clamped by the
    // Phase 2 audio mixer/renderer.
    let mut clip = media_clip("ac", "a1", 2_000_000, 0, 4_000_000);
    clip.audio.stream_index = 1;
    clip.audio.fade_in_us = 1_000_000;
    clip.audio.fade_out_us = 1_000_000;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("a1", clip),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "trim audio below fade lengths",
        vec![
            trim("ac", TrimEdge::Start, 3_000_000),
            trim("ac", TrimEdge::End, 4_000_000),
        ],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip.audio.fade_in_us, 1_000_000);
    assert_eq!(clip.audio.fade_out_us, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "split audio below fade lengths",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("ac"),
            at_us: 3_000_000,
        }],
    );
    let left = clip_ref(&engine, "ac").clone();
    let right = clip_ref(&engine, "ac_split_3000000").clone();
    for half in [&left, &right] {
        assert_eq!(half.audio.fade_in_us, 1_000_000);
        assert_eq!(half.audio.fade_out_us, 1_000_000);
        assert_eq!(half.audio.stream_index, 1);
    }
    assert_eq!(left.duration, 1_000_000);
    assert_eq!(right.duration, 3_000_000);
    assert_eq!(right.source_in, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

fn same_track_move_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("a", "v1", 1_000_000, 0, 1_000_000)),
        add_clip("t1", media_clip("b", "v1", 3_000_000, 0, 1_000_000)),
        add_clip("t1", media_clip("c", "v1", 5_000_000, 0, 1_000_000)),
    ])
}

#[test]
fn move_clip_same_track_self_overlap_sorting_and_undo() {
    let mut engine = same_track_move_engine();
    let original = engine.project().clone();

    apply(
        &mut engine,
        "self overlap move",
        vec![move_cmd("a", "t1", 1_500_000)],
    );
    assert_eq!(first_track_clip_names(&engine), vec!["a", "b", "c"]);
    let a = clip_ref(&engine, "a").clone();
    assert_eq!(a.timeline_start, 1_500_000);
    assert_eq!(a.duration, 1_000_000);
    assert_eq!(a.source_in, 0);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(&mut engine, "abut b", vec![move_cmd("a", "t1", 2_000_000)]);
    assert_eq!(first_track_clip_names(&engine), vec!["a", "b", "c"]);
    let error = apply_err(&mut engine, vec![move_cmd("a", "t1", 2_500_001)]);
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(clip_ref(&engine, "a").timeline_start, 2_000_000);

    apply(
        &mut engine,
        "move a past c",
        vec![move_cmd("a", "t1", 7_000_000)],
    );
    assert_eq!(first_track_clip_names(&engine), vec!["b", "c", "a"]);
    assert_eq!(clip_ref(&engine, "a").timeline_start, 7_000_000);
    assert_eq!(clip_ref(&engine, "a").duration, 1_000_000);
    assert_eq!(clip_ref(&engine, "a").source_in, 0);

    apply(
        &mut engine,
        "move a back to zero",
        vec![move_cmd("a", "t1", 0)],
    );
    assert_eq!(first_track_clip_names(&engine), vec!["a", "b", "c"]);
    assert_eq!(clip_ref(&engine, "a").timeline_start, 0);
    engine.undo().unwrap();
    assert_eq!(first_track_clip_names(&engine), vec!["b", "c", "a"]);
    engine.undo().unwrap();
    assert_eq!(first_track_clip_names(&engine), vec!["a", "b", "c"]);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn move_clip_same_track_rejects_incompatible_and_unknown_targets() {
    let mut engine = same_track_move_engine();
    let original = engine.project().clone();

    let error = apply_err(&mut engine, vec![move_cmd("a", "a1", 0)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![move_cmd("a", "missing", 0)]);
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(&mut engine, vec![move_cmd("missing", "t1", 0)]);
    assert!(matches!(error, CoreError::UnknownClip(_)));
    assert_eq!(engine.project(), &original);
}

#[test]
fn relink_asset_rejects_clip_invariant_violations() {
    let mut audio_clip = media_clip("ac", "v1", 0, 0, 1_000_000);
    audio_clip.audio.stream_index = 2;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 10_000_000, &[1, 2]),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 2_000_000, 5_000_000)),
        add_clip("a1", audio_clip),
    ]);
    let original = engine.project().clone();
    let relink = |duration_us: i64, streams: &[u32]| EditCommand::RelinkAsset {
        asset_id: AssetId::from("v1"),
        relative_path: "new/v1.mkv".to_owned(),
        fallback_absolute_path: "/new/v1.mkv".to_owned(),
        metadata: multi_stream_video_asset("v1", duration_us, streams).metadata,
    };

    // New asset duration (6s) is shorter than c1's consumed source range (2s + 5s = 7s).
    let error = apply_err(&mut engine, vec![relink(6_000_000, &[1, 2])]);
    assert!(matches!(error, CoreError::Validation(_)));
    // New metadata drops audio stream 2 referenced by the audio clip.
    let error = apply_err(&mut engine, vec![relink(10_000_000, &[1])]);
    assert!(matches!(error, CoreError::Validation(_)));
    // New metadata drops all audio streams.
    let error = apply_err(&mut engine, vec![relink(10_000_000, &[])]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("missing"),
            relative_path: "x.mkv".to_owned(),
            fallback_absolute_path: String::new(),
            metadata: video_metadata(1_000_000),
        }],
    );
    assert!(matches!(error, CoreError::UnknownAsset(_)));

    apply(
        &mut engine,
        "valid relink",
        vec![relink(9_000_000, &[1, 2])],
    );
    let asset = Arc::clone(engine.project().assets.get(&AssetId::from("v1")).unwrap());
    assert_eq!(asset.status, AssetStatus::Online);
    assert_eq!(asset.relative_path, "new/v1.mkv");
    assert_eq!(asset.metadata.duration_us, 9_000_000);
    assert_eq!(asset.metadata.audio_streams.len(), 2);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn reorder_track_noop_agent_source_and_changed_entities() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t3", TrackKind::Video),
        },
    ]);
    let order = |engine: &ProjectEngine| {
        engine
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| track.id.to_string())
            .collect::<Vec<_>>()
    };
    let tx = |label: &str, commands| Transaction::new(label, EditSource::Agent, commands);

    // No-op reorder still applies/undoes/redoes as a transaction with empty changed entities.
    let outcome = engine
        .apply(tx(
            "noop reorder",
            vec![EditCommand::ReorderTrack {
                track_id: TrackId::from("t2"),
                new_index: 1,
            }],
        ))
        .unwrap();
    assert!(changed_of(&outcome).tracks.is_empty());
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);
    let undone = engine.undo().unwrap();
    assert!(matches!(
        &undone.event,
        ProjectEvent::Undone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&undone).tracks.is_empty());
    let redone = engine.redo().unwrap();
    assert!(matches!(
        &redone.event,
        ProjectEvent::Redone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&redone).tracks.is_empty());
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);

    // Real reorder reports the moved track in both apply and undo/redo events.
    let outcome = engine
        .apply(tx(
            "reorder",
            vec![EditCommand::ReorderTrack {
                track_id: TrackId::from("t1"),
                new_index: 2,
            }],
        ))
        .unwrap();
    assert!(changed_of(&outcome).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t2", "t3", "t1"]);
    let undone = engine.undo().unwrap();
    assert!(matches!(
        &undone.event,
        ProjectEvent::Undone {
            source: EditSource::Agent,
            ..
        }
    ));
    assert!(changed_of(&undone).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t1", "t2", "t3"]);
    let redone = engine.redo().unwrap();
    assert!(changed_of(&redone).tracks.contains(&TrackId::from("t1")));
    assert_eq!(order(&engine), vec!["t2", "t3", "t1"]);

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("t1"),
            new_index: 3,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
}

#[test]
fn clip_speed_on_static_text_and_source_in_bounds() {
    let mut video = media_clip("c1", "v1", 0, 9_000_000, 1_000_000);
    video.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: false,
    };
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: image_asset("img"),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("t1", video),
        add_clip("t2", media_clip("cimg", "img", 0, 0, 1_000_000)),
        add_clip("txt", plain_text_clip("ctext", "hi", 0, 1_000_000)),
    ]);
    let original = engine.project().clone();

    // Static image and text clips accept positive speeds and keep source_in at 0.
    for clip_id in ["cimg", "ctext"] {
        apply(
            &mut engine,
            "static clip speed",
            vec![set_prop(PropertyChange::TimeRemap {
                clip_id: ClipId::from(clip_id),
                value: TimeRemap::Constant {
                    speed: 2.0,
                    reverse: false,
                },
            })],
        );
        let clip = clip_ref(&engine, clip_id).clone();
        assert_close(clip.speed() as f32, 2.0, 1e-6);
        assert_eq!(clip.source_in, 0);
        engine.undo().unwrap();
        for bad in [0.0, -1.0, 1000.5, f64::NAN] {
            let error = apply_err(
                &mut engine,
                vec![set_prop(PropertyChange::TimeRemap {
                    clip_id: ClipId::from(clip_id),
                    value: TimeRemap::Constant {
                        speed: bad,
                        reverse: false,
                    },
                })],
            );
            assert!(matches!(error, CoreError::Validation(_)));
        }
        assert_eq!(engine.project(), &original);
    }

    // Video clip with source_in = 9s: speed 2.0 overflows the 10s asset, speed 0.5 fits.
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c1"),
            value: TimeRemap::Constant {
                speed: 2.0,
                reverse: false,
            },
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    apply(
        &mut engine,
        "halve video speed at source end",
        vec![set_prop(PropertyChange::TimeRemap {
            clip_id: ClipId::from("c1"),
            value: TimeRemap::Constant {
                speed: 0.5,
                reverse: false,
            },
        })],
    );
    let clip = clip_ref(&engine, "c1").clone();
    assert_close(clip.speed() as f32, 0.5, 1e-6);
    assert_eq!(clip.source_in, 9_000_000);
    assert_eq!(clip.duration, 1_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn audio_stream_index_on_video_tracks_and_long_fades() {
    let mut audio = media_clip("ac", "a1", 0, 0, 1_000_000);
    audio.audio.stream_index = 1;
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("v1", 10_000_000, &[1, 2]),
        },
        EditCommand::AddAsset {
            asset: video_asset("v0", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: audio_asset("a1", 10_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t0", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 2_000_000)),
        add_clip("t0", media_clip("c0", "v0", 0, 0, 2_000_000)),
        add_clip("a1", audio),
    ]);
    let original = engine.project().clone();

    // Video clip on a Video track can select a real audio stream of its asset.
    apply(
        &mut engine,
        "video clip stream index",
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c1"),
            stream_index: 2,
        })],
    );
    assert_eq!(clip_ref(&engine, "c1").audio.stream_index, 2);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c1"),
            stream_index: 9,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    // Asset without any audio streams rejects stream selection.
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("c0"),
            stream_index: 0,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::AudioStreamIndex {
            clip_id: ClipId::from("ac"),
            stream_index: 2,
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &original);

    // Fades longer than the clip are valid model data (mixer clamps), negatives are rejected.
    apply(
        &mut engine,
        "fades longer than clip",
        vec![set_prop(PropertyChange::AudioFade {
            clip_id: ClipId::from("ac"),
            fade_in_us: 2_000_000,
            fade_out_us: 2_000_000,
        })],
    );
    let clip = clip_ref(&engine, "ac").clone();
    assert_eq!(clip.audio.fade_in_us, 2_000_000);
    assert_eq!(clip.audio.fade_out_us, 2_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    for (fade_in_us, fade_out_us) in [(-1, 0), (0, -1), (-5, -5)] {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::AudioFade {
                clip_id: ClipId::from("ac"),
                fade_in_us,
                fade_out_us,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
    assert_eq!(engine.project(), &original);
}
