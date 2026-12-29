//! Edge-case regression tests for `kerframe-core`: animation precision, atomic transactions,
//! change tracking, trim/split invariants, persistence and shared contracts.
use std::collections::BTreeSet;
use std::fs;

use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetMetadata,
    CanvasSettings, Clip, ClipId, CoreError, EditCommand, EditSource, Effect, EffectId, EffectKind,
    Interpolation, Keyframe, PixelFormat, Project, ProjectEngine, ProjectEvent, ProjectMetadata,
    PropertyChange, Rational, Rgba, TextClipData, TextStyle, TimeRemap, Track, TrackId, TrackKind,
    Transaction, TrimEdge, Vec2, WordTiming, from_json_str, load_project_file, resolve_asset_path,
    save_project_atomic, scale_time_us, seconds_to_us,
};

fn canvas() -> CanvasSettings {
    CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    }
}

fn video_asset(id: &str, duration_us: i64) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us,
            width: 640,
            height: 360,
            fps: Some(Rational::new(30, 1)),
            pixel_format: PixelFormat::Yuv420p,
            video_codec: Some("h264".to_owned()),
            ..AssetMetadata::default()
        },
    )
}

fn image_asset(id: &str) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Image,
        format!("{id}.png"),
        format!("/media/{id}.png"),
        AssetMetadata {
            width: 320,
            height: 180,
            pixel_format: PixelFormat::Rgba,
            has_alpha: true,
            ..AssetMetadata::default()
        },
    )
}

fn track(id: &str, kind: TrackKind) -> Track {
    Track::new(TrackId::from(id), kind, id)
}

fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn engine_with(commands: Vec<EditCommand>) -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    if !commands.is_empty() {
        engine.apply(tx("setup", commands)).unwrap();
    }
    engine
}

fn text_clip(id: &str, timeline_start: i64, duration: i64, words: &[(&str, i64, i64)]) -> Clip {
    let word_list: Vec<WordTiming> = words
        .iter()
        .map(|(text, start_us, end_us)| WordTiming {
            text: (*text).to_owned(),
            start_us: *start_us,
            end_us: *end_us,
        })
        .collect();
    let full_text = word_list
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Clip::new_text(
        ClipId::from(id),
        TextClipData {
            text: full_text,
            style: TextStyle::default(),
            words: word_list,
        },
        timeline_start,
        duration,
    )
}

fn add_keyframe_command(
    clip_id: &str,
    property: AnimatedProperty,
    time_us: i64,
    value: AnimatedValue,
) -> EditCommand {
    EditCommand::AddKeyframe {
        clip_id: ClipId::from(clip_id),
        property,
        keyframe: Keyframe::new(time_us, value, Interpolation::Linear),
    }
}

#[expect(
    clippy::expect_used,
    reason = "test helper is only called from #[test] functions"
)]
#[expect(
    clippy::panic,
    reason = "test helper rejects an unexpected event shape"
)]
fn effect_event_entities(engine: &mut ProjectEngine, transaction: Transaction) -> Vec<EffectId> {
    let outcome = engine.apply(transaction).expect("transaction must apply");
    match outcome.event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        } => changed_entities.effects,
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn cubic_bezier_allows_overshoot_and_undershoot() {
    let overshoot = Interpolation::CubicBezier {
        x1: 0.1,
        y1: 1.5,
        x2: 0.2,
        y2: 1.0,
    };
    overshoot.validate().unwrap();
    let high = overshoot.apply(0.2375);
    assert!(high > 1.0, "expected overshoot > 1.0, got {high}");

    let undershoot = Interpolation::CubicBezier {
        x1: 0.1,
        y1: -4.0,
        x2: 0.2,
        y2: -1.0,
    };
    undershoot.validate().unwrap();
    let low = undershoot.apply(0.2375);
    assert!(low < -1.0, "expected undershoot < -1.0, got {low}");

    let invalid_x = Interpolation::CubicBezier {
        x1: -0.1,
        y1: 0.0,
        x2: 0.5,
        y2: 1.0,
    };
    assert!(invalid_x.validate().is_err());
    assert!((overshoot.apply(0.0) - 0.0).abs() < 1e-6);
    assert!((overshoot.apply(1.0) - 1.0).abs() < 1e-6);
}

#[test]
fn long_clip_keyframe_sampling_keeps_precision() {
    let hour_us = 3_600_000_000_i64;
    let animated = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::Linear),
        Keyframe::new(hour_us, 1.0, Interpolation::Linear),
    ]);
    let mid = animated.sample(hour_us / 2);
    assert!((mid - 0.5).abs() < 1e-6, "mid = {mid}");
    let quarter = animated.sample(hour_us / 4 + 1_000);
    let expected = 0.25_f64 + 1_000.0 / hour_us as f64;
    assert!(
        ((quarter as f64) - expected).abs() < 1e-5,
        "quarter = {quarter}, expected = {expected}"
    );
}

#[test]
fn scale_time_us_rejects_overflow_and_validation_rejects_bad_speeds() {
    assert_eq!(scale_time_us(1_000_000, 1.0), Some(1_000_000));
    assert_eq!(scale_time_us(1_000_000, 0.0), Some(0));
    assert_eq!(scale_time_us(1_000_000, 2.0), Some(2_000_000));
    assert!(scale_time_us(i64::MAX, 1e308).is_none());
    assert!(scale_time_us(1_000_000, f64::NAN).is_none());
    assert!(scale_time_us(1_000_000, f64::INFINITY).is_none());
    assert!(scale_time_us(1, i64::MAX as f64).is_none());
    assert_eq!(scale_time_us(1, i64::MIN as f64), Some(i64::MIN));
    assert_eq!(scale_time_us(-1, i64::MAX as f64), Some(i64::MIN));
    assert_eq!(seconds_to_us(1.0), Some(1_000_000));
    assert!(seconds_to_us(i64::MAX as f64).is_none());

    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                1_000_000,
            )),
        },
    ]);
    let revision_before = engine.revision();
    for bad_speed in [1e308_f64, f64::NAN, f64::INFINITY, 0.0, -1.0, 1000.1] {
        let error = engine
            .apply(tx(
                "bad speed",
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TimeRemap {
                        clip_id: ClipId::from("c1"),
                        value: TimeRemap::Constant {
                            speed: bad_speed,
                            reverse: false,
                        },
                    },
                }],
            ))
            .unwrap_err();
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.revision(), revision_before);
    }

    let mut project = engine.project().clone();
    let clip = project
        .track_mut(0)
        .and_then(|track| track.clip_mut(0))
        .unwrap();
    clip.time_remap = TimeRemap::Constant {
        speed: 1e308,
        reverse: false,
    };
    assert!(project.validate().is_err());
}

#[test]
fn rational_fps_conversions_are_deterministic() {
    for text in ["24000/1001", "30000/1001", "60000/1001"] {
        let rational = Rational::parse(text).unwrap();
        assert!(rational.is_valid());
        assert_eq!(rational.frame_to_us_round(0), 0);
        let frame = rational.us_to_frame_floor(rational.frame_to_us_round(100));
        assert!(frame == 99 || frame == 100, "frame = {frame}");
        assert!(rational.frame_to_us_round(101) > rational.frame_to_us_round(100));
    }
    assert!(Rational::parse("30/0").is_none());
    assert!(Rational::parse("0/1").is_none());
    assert!(Rational::parse("").is_none());
    assert!(!Rational::new(30, 0).is_valid());

    let exact30 = Rational::new(30, 1);
    assert_eq!(exact30.frame_to_us_round(30), 1_000_000);
    assert_eq!(exact30.us_to_frame_floor(1_000_000), 30);
    let ntsc30 = Rational::new(30000, 1001);
    assert_eq!(ntsc30.frames_ceil(1_000_000), 30);
    assert_eq!(ntsc30.us_to_frame_floor(1_001_000), 30);
    let ntsc24 = Rational::new(24000, 1001);
    assert!(ntsc24.us_to_frame_floor(ntsc24.frame_to_us_round(24)) >= 23);
    let ntsc60 = Rational::new(60000, 1001);
    assert_eq!(ntsc60.us_to_frame_floor(ntsc60.frame_to_us_round(60)), 60);
}

#[test]
fn rounded_frame_boundary_index_steps_in_both_directions_without_gaps() {
    for fps in [
        Rational::new(30, 1),
        Rational::new(60, 1),
        Rational::new(30_000, 1_001),
    ] {
        assert_eq!(fps.us_to_rounded_frame_floor(0), 0);
        assert_eq!(fps.us_to_rounded_frame_floor(-1), -1);
        let mut current_us = 0;
        for frame in 0..240_i64 {
            assert_eq!(
                fps.us_to_rounded_frame_floor(current_us),
                frame,
                "fps={fps:?} frame={frame} boundary"
            );
            if frame > 0 {
                assert!(
                    current_us > fps.frame_to_us_round(frame - 1),
                    "fps={fps:?} frame={frame} boundary must advance"
                );
                assert_eq!(
                    fps.us_to_rounded_frame_floor(current_us - 1),
                    frame - 1,
                    "fps={fps:?} just before frame={frame} boundary"
                );
            }
            let index = fps.us_to_rounded_frame_floor(current_us);
            let next_frame = index.saturating_add(1);
            let next_us = fps.frame_to_us_round(next_frame);
            assert!(
                next_us > current_us,
                "fps={fps:?} step +1 from frame={frame} must advance"
            );
            current_us = next_us;
        }
        assert_eq!(fps.us_to_rounded_frame_floor(current_us), 240);
        for expected in (0..240_i64).rev() {
            let index = fps.us_to_rounded_frame_floor(current_us);
            assert_eq!(index, expected + 1, "fps={fps:?} before -1 step");
            let previous_us = fps.frame_to_us_round(index.saturating_sub(1));
            assert!(
                previous_us < current_us,
                "fps={fps:?} step -1 from frame={index} must go back"
            );
            current_us = previous_us;
            assert_eq!(
                fps.us_to_rounded_frame_floor(current_us),
                expected,
                "fps={fps:?} after -1 step"
            );
        }
        assert_eq!(current_us, 0);
    }
}

#[test]
fn multi_step_move_swap_tolerates_temporary_overlap() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("a"),
                AssetId::from("v1"),
                0,
                0,
                1_000_000,
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("b"),
                AssetId::from("v1"),
                2_000_000,
                0,
                1_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "swap clips",
            vec![
                EditCommand::MoveClip {
                    clip_id: ClipId::from("a"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 2_000_000,
                },
                EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("t1"),
                    timeline_start: 0,
                },
            ],
        ))
        .unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .timeline_start,
        2_000_000
    );
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("b"))
            .unwrap()
            .2
            .timeline_start,
        0
    );
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .timeline_start,
        0
    );
}

#[test]
fn speed_and_trim_in_same_transaction_validate_final_state() {
    let mut speed_engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v2", 6_000_000),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t2"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c"),
                AssetId::from("v2"),
                0,
                0,
                4_000_000,
            )),
        },
    ]);
    // Speed 2.0 alone makes source_end (8 s) exceed the 6 s asset; the following trim fixes it.
    speed_engine
        .apply(tx(
            "speed then trim",
            vec![
                EditCommand::SetProperty {
                    change: PropertyChange::TimeRemap {
                        clip_id: ClipId::from("c"),
                        value: TimeRemap::Constant {
                            speed: 2.0,
                            reverse: false,
                        },
                    },
                },
                EditCommand::TrimClip {
                    clip_id: ClipId::from("c"),
                    edge: TrimEdge::End,
                    new_boundary: 2_000_000,
                },
            ],
        ))
        .unwrap();
    let clip = speed_engine
        .project()
        .find_clip(&ClipId::from("c"))
        .unwrap()
        .2;
    assert!((clip.speed() - 2.0).abs() < 1e-9);
    assert_eq!(clip.duration, 2_000_000);
    speed_engine.undo().unwrap();
    let clip = speed_engine
        .project()
        .find_clip(&ClipId::from("c"))
        .unwrap()
        .2;
    assert!((clip.speed() - 1.0).abs() < 1e-9);
    assert_eq!(clip.duration, 4_000_000);
}

#[test]
fn changed_entities_track_effects_precisely() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                4_000_000,
            )),
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("blur1"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(3.0),
                },
            ),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("shadow1"),
                EffectKind::DropShadow {
                    offset_x: Animated::Static(4.0),
                    offset_y: Animated::Static(4.0),
                    blur: Animated::Static(8.0),
                    opacity: Animated::Static(0.5),
                },
            ),
            index: None,
        },
    ]);
    let effects = effect_event_entities(
        &mut engine,
        tx(
            "opacity",
            vec![EditCommand::SetProperty {
                change: PropertyChange::Opacity {
                    clip_id: ClipId::from("c1"),
                    value: 0.5,
                },
            }],
        ),
    );
    assert!(effects.is_empty(), "opacity change must not mark effects");

    let effects = effect_event_entities(
        &mut engine,
        tx(
            "reorder",
            vec![EditCommand::ReorderEffect {
                clip_id: ClipId::from("c1"),
                effect_id: EffectId::from("shadow1"),
                new_index: 0,
            }],
        ),
    );
    assert!(effects.contains(&EffectId::from("shadow1")));
}

#[test]
fn removing_last_keyframe_roundtrips_through_undo_redo() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                4_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "set opacity",
            vec![EditCommand::SetProperty {
                change: PropertyChange::Opacity {
                    clip_id: ClipId::from("c1"),
                    value: 0.5,
                },
            }],
        ))
        .unwrap();
    engine
        .apply(tx(
            "add keyframe",
            vec![add_keyframe_command(
                "c1",
                AnimatedProperty::Opacity,
                0,
                AnimatedValue::Float(0.25),
            )],
        ))
        .unwrap();
    let opacity = |engine: &ProjectEngine| {
        engine
            .project()
            .find_clip(&ClipId::from("c1"))
            .unwrap()
            .2
            .transform
            .opacity
            .clone()
    };
    assert!(matches!(opacity(&engine), Animated::Keyframed(keys) if keys.len() == 1));
    engine
        .apply(tx(
            "remove keyframe",
            vec![EditCommand::RemoveKeyframe {
                clip_id: ClipId::from("c1"),
                property: AnimatedProperty::Opacity,
                time_us: 0,
            }],
        ))
        .unwrap();
    assert!(matches!(
        opacity(&engine),
        Animated::Static(value) if (value - 0.25).abs() < 1e-6
    ));
    engine.undo().unwrap();
    assert!(matches!(opacity(&engine), Animated::Keyframed(keys) if keys.len() == 1));
    engine.redo().unwrap();
    assert!(matches!(
        opacity(&engine),
        Animated::Static(value) if (value - 0.25).abs() < 1e-6
    ));
}

#[test]
fn static_and_text_clips_stretch_left_without_touching_source_in() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: image_asset("img"),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("v1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("still"),
                AssetId::from("img"),
                1_000_000,
                0,
                1_000_000,
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("subs"),
            clip: Box::new(text_clip(
                "sub",
                1_000_000,
                1_000_000,
                &[("a", 100_000, 300_000), ("b", 600_000, 900_000)],
            )),
        },
        add_keyframe_command(
            "still",
            AnimatedProperty::TransformPosition,
            200_000,
            AnimatedValue::Vec2(Vec2::new(0.0, 0.0)),
        ),
        add_keyframe_command(
            "still",
            AnimatedProperty::TransformPosition,
            800_000,
            AnimatedValue::Vec2(Vec2::new(1.0, 1.0)),
        ),
    ]);
    engine
        .apply(tx(
            "stretch left",
            vec![
                EditCommand::TrimClip {
                    clip_id: ClipId::from("still"),
                    edge: TrimEdge::Start,
                    new_boundary: 500_000,
                },
                EditCommand::TrimClip {
                    clip_id: ClipId::from("sub"),
                    edge: TrimEdge::Start,
                    new_boundary: 500_000,
                },
            ],
        ))
        .unwrap();
    let still = engine
        .project()
        .find_clip(&ClipId::from("still"))
        .unwrap()
        .2;
    assert_eq!(still.timeline_start, 500_000);
    assert_eq!(still.duration, 1_500_000);
    assert_eq!(still.source_in, 0);
    match &still.transform.position {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 2);
            assert_eq!(keys[0].time_us, 700_000);
            assert_eq!(keys[1].time_us, 1_300_000);
        }
        other => panic!("expected keyframed position, got {other:?}"),
    }
    let sub = engine.project().find_clip(&ClipId::from("sub")).unwrap().2;
    assert_eq!(sub.timeline_start, 500_000);
    assert_eq!(sub.duration, 1_500_000);
    assert_eq!(sub.source_in, 0);
    let words = &sub.text().unwrap().words;
    assert_eq!(words[0].start_us, 600_000);
    assert_eq!(words[0].end_us, 800_000);
    assert_eq!(words[1].start_us, 1_100_000);
    assert_eq!(words[1].end_us, 1_400_000);
    assert_eq!(sub.text().unwrap().text, "a b");
}

#[test]
fn video_trim_stretch_left_keeps_source_and_keyframes() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("v"),
                AssetId::from("v1"),
                4_000_000,
                1_000_000,
                2_000_000,
            )),
        },
        add_keyframe_command(
            "v",
            AnimatedProperty::TransformPosition,
            500_000,
            AnimatedValue::Vec2(Vec2::new(0.0, 0.0)),
        ),
        add_keyframe_command(
            "v",
            AnimatedProperty::TransformPosition,
            1_500_000,
            AnimatedValue::Vec2(Vec2::new(2.0, 0.0)),
        ),
    ]);
    engine
        .apply(tx(
            "stretch video left with source_in > 0",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("v"),
                edge: TrimEdge::Start,
                new_boundary: 3_500_000,
            }],
        ))
        .unwrap();
    let clip = engine.project().find_clip(&ClipId::from("v")).unwrap().2;
    assert_eq!(clip.source_in, 500_000);
    assert_eq!(clip.duration, 2_500_000);
    match &clip.transform.position {
        Animated::Keyframed(keys) => {
            assert_eq!(keys[0].time_us, 1_000_000);
            assert_eq!(keys[1].time_us, 2_000_000);
        }
        other => panic!("expected keyframed position, got {other:?}"),
    }
}

#[test]
fn video_trim_rejects_source_in_zero_and_asset_duration_overflow() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: video_asset("short", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("v0"),
                AssetId::from("v1"),
                7_000_000,
                0,
                1_000_000,
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("long"),
                AssetId::from("short"),
                0,
                0,
                2_000_000,
            )),
        },
    ]);
    let error = engine
        .apply(tx(
            "stretch video left at source_in 0",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("v0"),
                edge: TrimEdge::Start,
                new_boundary: 6_500_000,
            }],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)));

    let error = engine
        .apply(tx(
            "trim past asset duration",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("long"),
                edge: TrimEdge::End,
                new_boundary: 6_000_000,
            }],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)));
}

#[test]
fn video_trim_end_interpolates_boundary_keyframe() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("v"),
                AssetId::from("v1"),
                3_500_000,
                500_000,
                2_500_000,
            )),
        },
        add_keyframe_command(
            "v",
            AnimatedProperty::TransformPosition,
            1_000_000,
            AnimatedValue::Vec2(Vec2::new(0.0, 0.0)),
        ),
        add_keyframe_command(
            "v",
            AnimatedProperty::TransformPosition,
            2_000_000,
            AnimatedValue::Vec2(Vec2::new(2.0, 0.0)),
        ),
    ]);
    // Trim end inside a keyframe segment after the left stretch (1.5 s of 10 s asset).
    engine
        .apply(tx(
            "trim video end",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("v"),
                edge: TrimEdge::End,
                new_boundary: 5_000_000,
            }],
        ))
        .unwrap();
    let clip = engine.project().find_clip(&ClipId::from("v")).unwrap().2;
    assert_eq!(clip.duration, 1_500_000);
    match &clip.transform.position {
        Animated::Keyframed(keys) => {
            assert_eq!(keys.len(), 2);
            assert_eq!(keys[1].time_us, 1_500_000);
            assert!((keys[1].value.x - 1.0).abs() < 1e-4);
            assert!((keys[1].value.y).abs() < 1e-4);
        }
        other => panic!("expected keyframed position, got {other:?}"),
    }
}

#[test]
fn split_text_clip_rebuilds_text_and_keeps_effect_ids_unique() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                4_000_000,
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("subs"),
            clip: Box::new(text_clip(
                "sub",
                0,
                2_000_000,
                &[
                    ("hello", 0, 400_000),
                    ("brave", 400_000, 1_200_000),
                    ("world", 1_200_000, 2_000_000),
                ],
            )),
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("fx1"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(3.0),
                },
            ),
            index: None,
        },
    ]);
    engine
        .apply(tx(
            "split subtitle",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("sub"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let left = engine.project().find_clip(&ClipId::from("sub")).unwrap().2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("sub_split_1000000"))
        .unwrap()
        .2;
    assert_eq!(left.text().unwrap().text, "hello brave");
    assert_eq!(right.text().unwrap().text, "brave world");

    engine
        .apply(tx(
            "split 1",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("c1"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    engine
        .apply(tx(
            "split 2",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("c1_split_1000000"),
                at_us: 2_500_000,
            }],
        ))
        .unwrap();
    let mut effect_ids = BTreeSet::new();
    let mut effect_count = 0;
    for track in &engine.project().timeline.tracks {
        for clip in &track.clips {
            for effect in &clip.effects {
                effect_ids.insert(effect.id.clone());
                effect_count += 1;
            }
        }
    }
    assert_eq!(effect_count, 3);
    assert_eq!(effect_ids.len(), 3);
}

#[test]
fn persistence_atomic_load_priority_unknown_fields_and_errors() {
    let dir = std::env::temp_dir().join(format!("kerframe-core-persist-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let relative_file = dir.join("rel.mp4");
    let fallback_file = dir.join("fallback.mp4");
    fs::write(&relative_file, b"relative").unwrap();
    fs::write(&fallback_file, b"fallback").unwrap();

    let asset = Asset::new(
        AssetId::from("a1"),
        AssetKind::Video,
        "rel.mp4",
        fallback_file.to_string_lossy().into_owned(),
        AssetMetadata {
            duration_us: 1_000_000,
            width: 320,
            height: 180,
            ..AssetMetadata::default()
        },
    );
    let mut project = Project::new(canvas());
    project.insert_asset(asset);
    let project_path = dir.join("project.kerframe.json");
    save_project_atomic(&project, &project_path).unwrap();
    let names: BTreeSet<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "fallback.mp4".to_owned(),
            "project.kerframe.json".to_owned(),
            "rel.mp4".to_owned(),
        ])
    );

    let loaded = load_project_file(&project_path).unwrap();
    let loaded_asset = loaded.assets.get(&AssetId::from("a1")).unwrap();
    assert_eq!(
        resolve_asset_path(&dir, loaded_asset),
        Some(relative_file.clone())
    );
    assert_eq!(loaded_asset.status, kerframe_core::AssetStatus::Online);

    fs::remove_file(&relative_file).unwrap();
    let loaded = load_project_file(&project_path).unwrap();
    let loaded_asset = loaded.assets.get(&AssetId::from("a1")).unwrap();
    assert_eq!(
        resolve_asset_path(&dir, loaded_asset),
        Some(fallback_file.clone())
    );
    assert_eq!(loaded_asset.status, kerframe_core::AssetStatus::Online);

    fs::remove_file(&fallback_file).unwrap();
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("a1")).unwrap().status,
        kerframe_core::AssetStatus::MissingMedia
    );

    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&project_path).unwrap()).unwrap();
    value["future_root_field"] = serde_json::json!({"answer": 42});
    value["canvas"]["future_canvas_field"] = serde_json::json!(true);
    let json = serde_json::to_string(&value).unwrap();
    let parsed = from_json_str(&json).unwrap();
    assert_eq!(parsed.canvas.width, 640);

    assert!(matches!(
        from_json_str("{ not valid json"),
        Err(CoreError::Json(_))
    ));
    value["schema_version"] = serde_json::json!(2);
    let json = serde_json::to_string(&value).unwrap();
    assert!(matches!(
        from_json_str(&json),
        Err(CoreError::InvalidSchemaVersion { found: 2, .. })
    ));

    let _ = fs::remove_dir_all(&dir);
}

fn new_property_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                2_000_000,
            )),
        },
        EditCommand::AddAsset {
            asset: Asset::new(
                AssetId::from("lut1"),
                AssetKind::Lut,
                "lut.cube",
                "/media/lut.cube",
                AssetMetadata::default(),
            ),
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(EffectId::from("grade"), EffectKind::color_grade()),
            index: None,
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("key"),
                EffectKind::ChromaKey {
                    key_color: Rgba::new(0.0, 1.0, 0.0, 1.0),
                    similarity: Animated::Static(0.1),
                    smoothness: Animated::Static(0.1),
                    spill: Animated::Static(0.5),
                },
            ),
            index: None,
        },
    ])
}

#[test]
fn new_property_changes_apply_and_undo() {
    let mut engine = new_property_engine();
    let metadata = ProjectMetadata {
        name: "Renamed project".to_owned(),
        author: Some("Test Author".to_owned()),
        description: None,
    };
    engine
        .apply(tx(
            "new properties",
            vec![
                EditCommand::SetProperty {
                    change: PropertyChange::TrackName {
                        track_id: TrackId::from("t1"),
                        name: "Main".to_owned(),
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::ProjectMetadata {
                        value: metadata.clone(),
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::LayerBorderColor {
                        clip_id: ClipId::from("c1"),
                        value: Rgba::new(1.0, 0.0, 0.0, 1.0),
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::EffectLutAssetId {
                        clip_id: ClipId::from("c1"),
                        effect_id: EffectId::from("grade"),
                        asset_id: Some(AssetId::from("lut1")),
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::EffectKeyColor {
                        clip_id: ClipId::from("c1"),
                        effect_id: EffectId::from("key"),
                        value: Rgba::new(0.0, 0.0, 1.0, 1.0),
                    },
                },
            ],
        ))
        .unwrap();
    let project = engine.project();
    assert_eq!(project.metadata, metadata);
    assert_eq!(project.timeline.tracks[0].name, "Main");
    let clip = project.find_clip(&ClipId::from("c1")).unwrap().2;
    assert_eq!(
        clip.layer_params.border_color,
        Rgba::new(1.0, 0.0, 0.0, 1.0)
    );
    assert!(matches!(
        &clip.effects[0].kind,
        EffectKind::ColorGrade { lut_asset_id: Some(id), .. } if *id == AssetId::from("lut1")
    ));
    assert!(matches!(
        &clip.effects[1].kind,
        EffectKind::ChromaKey { key_color, .. } if *key_color == Rgba::new(0.0, 0.0, 1.0, 1.0)
    ));
    engine.undo().unwrap();
    let project = engine.project();
    assert_eq!(project.metadata, ProjectMetadata::default());
    assert_eq!(project.timeline.tracks[0].name, "t1");
    let clip = project.find_clip(&ClipId::from("c1")).unwrap().2;
    assert_eq!(clip.layer_params.border_color, Rgba::WHITE);
    engine.redo().unwrap();
    assert_eq!(engine.project().metadata, metadata);
}

#[test]
fn retired_ids_are_not_reused_after_removal() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddAsset {
            asset: video_asset("v2", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                1_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "remove clip",
            vec![EditCommand::RemoveClip {
                clip_id: ClipId::from("c1"),
            }],
        ))
        .unwrap();
    let error = engine
        .apply(tx(
            "reuse clip id",
            vec![EditCommand::AddClip {
                track_id: TrackId::from("t1"),
                clip: Box::new(Clip::new_media(
                    ClipId::from("c1"),
                    AssetId::from("v2"),
                    0,
                    0,
                    1_000_000,
                )),
            }],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));

    engine
        .apply(tx(
            "remove asset",
            vec![EditCommand::RemoveAsset {
                asset_id: AssetId::from("v1"),
            }],
        ))
        .unwrap();
    let error = engine
        .apply(tx(
            "reuse asset id",
            vec![EditCommand::AddAsset {
                asset: video_asset("v1", 5_000_000),
            }],
        ))
        .unwrap_err();
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "asset", .. }
    ));

    // Undo restores the removed asset; redo removes it again.
    engine.undo().unwrap();
    assert!(engine.project().assets.contains_key(&AssetId::from("v1")));
    engine.redo().unwrap();
    assert!(!engine.project().assets.contains_key(&AssetId::from("v1")));
}

#[test]
fn split_undo_split_reuses_generated_ids_and_avoids_retired_ones() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("c1"),
                AssetId::from("v1"),
                0,
                0,
                4_000_000,
            )),
        },
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("fx1"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(3.0),
                },
            ),
            index: None,
        },
    ]);
    let split = |label: &str| {
        tx(
            label,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("c1"),
                at_us: 1_000_000,
            }],
        )
    };
    engine.apply(split("split 1")).unwrap();
    assert!(
        engine
            .project()
            .find_clip(&ClipId::from("c1_split_1000000"))
            .is_some()
    );
    engine.undo().unwrap();
    engine.apply(split("split after undo")).unwrap();
    let right = engine
        .project()
        .find_clip(&ClipId::from("c1_split_1000000"))
        .unwrap()
        .2;
    assert_eq!(right.effects.len(), 1);
    assert_eq!(right.effects[0].id, EffectId::from("fx1__c1_split_1000000"));

    engine
        .apply(tx(
            "remove right half",
            vec![EditCommand::RemoveClip {
                clip_id: ClipId::from("c1_split_1000000"),
            }],
        ))
        .unwrap();
    engine
        .apply(tx(
            "extend left half again",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("c1"),
                edge: TrimEdge::End,
                new_boundary: 4_000_000,
            }],
        ))
        .unwrap();
    engine.apply(split("split after remove")).unwrap();
    let right = engine
        .project()
        .find_clip(&ClipId::from("c1_split_1000000_2"))
        .unwrap()
        .2;
    assert_ne!(right.id, ClipId::from("c1_split_1000000"));
    let mut effect_ids = BTreeSet::new();
    for track in &engine.project().timeline.tracks {
        for clip in &track.clips {
            for effect in &clip.effects {
                effect_ids.insert(effect.id.clone());
            }
        }
    }
    assert_eq!(effect_ids.len(), 2);
}

#[test]
fn empty_text_style_json_defaults_to_transparent_background() {
    let style: TextStyle = serde_json::from_str("{}").unwrap();
    assert_eq!(style.background_color, Rgba::TRANSPARENT);
    assert_eq!(style.color, Rgba::WHITE);
    assert!((style.font_size - 0.06).abs() < 1e-6);
    assert!((style.outline_width).abs() < 1e-6);
    assert_eq!(style, TextStyle::default());
}

#[test]
fn split_clears_text_when_word_timed_clip_has_no_words_left() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("subs"),
            clip: Box::new(text_clip(
                "sub",
                0,
                2_000_000,
                &[("hello", 0, 500_000), ("world", 500_000, 1_000_000)],
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("subs"),
            clip: Box::new(Clip::new_text(
                ClipId::from("plain"),
                TextClipData::plain("plain subtitle"),
                3_000_000,
                2_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "split beyond words and plain",
            vec![
                EditCommand::SplitClip {
                    clip_id: ClipId::from("sub"),
                    at_us: 1_200_000,
                },
                EditCommand::SplitClip {
                    clip_id: ClipId::from("plain"),
                    at_us: 4_000_000,
                },
            ],
        ))
        .unwrap();
    let left = engine.project().find_clip(&ClipId::from("sub")).unwrap().2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("sub_split_1200000"))
        .unwrap()
        .2;
    assert_eq!(left.text().unwrap().text, "hello world");
    assert!(right.text().unwrap().words.is_empty());
    assert!(right.text().unwrap().text.is_empty());

    let plain_left = engine
        .project()
        .find_clip(&ClipId::from("plain"))
        .unwrap()
        .2;
    let plain_right = engine
        .project()
        .find_clip(&ClipId::from("plain_split_4000000"))
        .unwrap()
        .2;
    assert_eq!(plain_left.text().unwrap().text, "plain subtitle");
    assert_eq!(plain_right.text().unwrap().text, "plain subtitle");
}

#[test]
fn trim_start_resorts_clips_in_multi_step_transaction() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("a"),
                AssetId::from("v1"),
                1_000_000,
                0,
                1_000_000,
            )),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("b"),
                AssetId::from("v1"),
                3_000_000,
                3_000_000,
                1_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "move b before a",
            vec![
                EditCommand::TrimClip {
                    clip_id: ClipId::from("b"),
                    edge: TrimEdge::Start,
                    new_boundary: 0,
                },
                EditCommand::TrimClip {
                    clip_id: ClipId::from("b"),
                    edge: TrimEdge::End,
                    new_boundary: 1_000_000,
                },
            ],
        ))
        .unwrap();
    let clips = &engine.project().timeline.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].id, ClipId::from("b"));
    assert_eq!(clips[0].timeline_start, 0);
    assert_eq!(clips[0].duration, 1_000_000);
    assert_eq!(clips[0].source_in, 0);
    assert_eq!(clips[1].id, ClipId::from("a"));
    engine.undo().unwrap();
    let clips = &engine.project().timeline.tracks[0].clips;
    assert_eq!(clips[0].id, ClipId::from("a"));
    assert_eq!(clips[1].id, ClipId::from("b"));
    assert_eq!(clips[1].source_in, 3_000_000);
}

#[test]
fn image_sequence_supports_source_in_split_trim_and_pattern_paths() {
    let sequence_asset = Asset::new(
        AssetId::from("seq"),
        AssetKind::ImageSequence,
        "seq/frame_%04d.png",
        "/tmp/seq/frame_%04d.png",
        AssetMetadata {
            duration_us: 5_000_000,
            width: 320,
            height: 180,
            fps: Some(Rational::new(24, 1)),
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    );
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: sequence_asset.clone(),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddClip {
            track_id: TrackId::from("t1"),
            clip: Box::new(Clip::new_media(
                ClipId::from("seqclip"),
                AssetId::from("seq"),
                0,
                0,
                2_000_000,
            )),
        },
    ]);
    engine
        .apply(tx(
            "split sequence",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("seqclip"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let right = engine
        .project()
        .find_clip(&ClipId::from("seqclip_split_1000000"))
        .unwrap()
        .2;
    assert_eq!(right.source_in, 1_000_000);
    assert_eq!(right.duration, 1_000_000);
    engine
        .apply(tx(
            "trim sequence start",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("seqclip"),
                edge: TrimEdge::Start,
                new_boundary: 500_000,
            }],
        ))
        .unwrap();
    let left = engine
        .project()
        .find_clip(&ClipId::from("seqclip"))
        .unwrap()
        .2;
    assert_eq!(left.source_in, 500_000);
    assert_eq!(left.duration, 500_000);

    let dir = std::env::temp_dir().join(format!("kerframe-core-seq-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("seq")).unwrap();
    fs::write(dir.join("seq/frame_0001.png"), b"png").unwrap();
    fs::write(dir.join("seq/frame_0002.png"), b"png").unwrap();
    let resolved = resolve_asset_path(&dir, &sequence_asset);
    assert_eq!(resolved, Some(dir.join("seq/frame_0001.png")));

    let mut directory_asset = sequence_asset;
    directory_asset.relative_path = "seq".to_owned();
    assert_eq!(
        resolve_asset_path(&dir, &directory_asset),
        Some(dir.join("seq"))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rational_overflow_clamps_with_preserved_sign() {
    let huge = Rational::new(i64::MAX, 1);
    assert_eq!(huge.us_to_frame_floor(i64::MAX), i64::MAX);
    assert_eq!(huge.us_to_frame_floor(i64::MIN), i64::MIN);
    let slow = Rational::new(1, i64::MAX);
    assert_eq!(slow.frame_to_us_round(i64::MAX), i64::MAX);
    assert_eq!(slow.frame_to_us_round(i64::MIN), i64::MIN);
    assert!(slow.frames_ceil(i64::MAX) >= 0);
}

#[test]
fn round_i128_negative_denominator_and_us_to_sample_edge_cases() {
    use kerframe_core::{round_i128, us_to_sample};

    assert_eq!(round_i128(1, -2), 0);
    assert_eq!(round_i128(3, -2), -2);
    assert_eq!(round_i128(-3, -2), 2);
    assert_eq!(round_i128(5, -2), -2);
    assert_eq!(round_i128(-5, -2), 2);
    assert_eq!(round_i128(7, -2), -4);

    assert_eq!(us_to_sample(1_000_000, 0), 0);
    assert_eq!(us_to_sample(-1_000_000, 48_000), -48_000);
    assert_eq!(us_to_sample(-500_000, 44_100), -22_050);
}

#[test]
fn lut_add_clip_rejected_legacy_color_grade_defaults_and_load_project_updates_recovery() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: Asset::new(
                AssetId::from("lut1"),
                AssetKind::Lut,
                "teal.cube",
                "/luts/teal.cube",
                AssetMetadata::default(),
            ),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("s1", TrackKind::OverlayText),
        },
    ]);

    for (clip_id, track_id) in [("cv", "v1"), ("ca", "a1"), ("cs", "s1")] {
        let err = engine
            .apply(tx(
                "reject lut clip",
                vec![EditCommand::AddClip {
                    track_id: TrackId::from(track_id),
                    clip: Box::new(Clip::new_media(
                        ClipId::from(clip_id),
                        AssetId::from("lut1"),
                        0,
                        0,
                        1_000_000,
                    )),
                }],
            ))
            .unwrap_err();
        assert!(matches!(err, CoreError::Validation(_)));
    }

    let legacy_json = r#"{
        "type": "color_grade",
        "exposure": {"mode": "static", "value": 0.25},
        "contrast": {"mode": "static", "value": 1.1},
        "saturation": {"mode": "static", "value": 0.9},
        "temperature": {"mode": "static", "value": 0.0}
    }"#;
    let parsed: EffectKind = serde_json::from_str(legacy_json).unwrap();
    match parsed {
        EffectKind::ColorGrade {
            tint,
            lift,
            gamma,
            gain,
            lut_asset_id,
            ..
        } => {
            assert_eq!(tint, Animated::Static(0.0));
            assert_eq!(lift, Animated::Static([0.0; 3]));
            assert_eq!(gamma, Animated::Static([1.0; 3]));
            assert_eq!(gain, Animated::Static([1.0; 3]));
            assert_eq!(lut_asset_id, None);
        }
        other => panic!("unexpected effect variant: {other:?}"),
    }

    let recovery = engine.recovery_snapshot();
    let rev_before = engine.revision();
    let mut loaded = Project::new(canvas());
    loaded.metadata.name = "loaded-project".to_owned();
    let snap = engine.load_project(loaded).unwrap();
    assert_eq!(snap.revision(), rev_before + 1);
    let rec = recovery.load_full().unwrap();
    assert_eq!(rec.revision(), snap.revision());
    assert_eq!(rec.project().metadata.name, "loaded-project");
}
