use super::support::*;

#[test]
fn constant_and_curve_remap_validation() {
    for speed in [1.0, 0.5, 8.0, 1000.0] {
        let remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        assert!(remap.validate().is_ok());
    }
    for speed in [0.0, -1.0, f64::NAN, f64::INFINITY, 1000.001] {
        let remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        assert!(remap.validate().is_err());
    }
    assert!(
        TimeRemap::Constant {
            speed: 2.0,
            reverse: true,
        }
        .validate()
        .is_ok()
    );

    assert!(SpeedCurve::default().validate().is_ok());
    let empty = SpeedCurve { points: vec![] };
    assert_curve_invalid(&empty);
    let negative_time = SpeedCurve {
        points: vec![SpeedPoint {
            time_us: -1,
            speed: 1.0,
        }],
    };
    assert_curve_invalid(&negative_time);
    let unordered = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 1_000,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000,
                speed: 2.0,
            },
        ],
    };
    assert_curve_invalid(&unordered);
    let decreasing = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 2_000,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000,
                speed: 2.0,
            },
        ],
    };
    assert_curve_invalid(&decreasing);
    for speed in [0.0, -1.0, f64::NAN, 1000.1] {
        let invalid_speed = SpeedCurve {
            points: vec![SpeedPoint { time_us: 0, speed }],
        };
        assert_curve_invalid(&invalid_speed);
    }
}

#[test]
fn speed_curve_sampling_integral_and_inverse() {
    let curve = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 0,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000_000,
                speed: 3.0,
            },
        ],
    };
    assert!(curve.validate().is_ok());
    assert!((curve.speed_at(0) - 1.0).abs() < 1e-12);
    assert!((curve.speed_at(500_000) - 2.0).abs() < 1e-12);
    assert!((curve.speed_at(1_000_000) - 3.0).abs() < 1e-12);
    assert!((curve.speed_at(2_000_000) - 3.0).abs() < 1e-12);
    assert_eq!(curve.integral_us(0), Some(0));
    assert_eq!(curve.integral_us(500_000), Some(750_000));
    assert_eq!(curve.integral_us(1_000_000), Some(2_000_000));
    assert_eq!(curve.integral_us(2_000_000), Some(5_000_000));
    assert_eq!(curve.inverse_integral_us(750_000), Some(500_000));
    assert_eq!(curve.inverse_integral_us(2_000_000), Some(1_000_000));
    assert_eq!(curve.inverse_integral_us(5_000_000), Some(2_000_000));
}

#[test]
fn clip_source_time_mapping_matches_remap() {
    let curve = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 0,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000_000,
                speed: 3.0,
            },
        ],
    };
    let mut clip = media_clip("c", "v1", 0, 100_000, 1_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    assert_eq!(clip.source_time_at(0), Some(100_000));
    assert_eq!(clip.source_time_at(500_000), Some(1_100_000));
    assert_eq!(clip.source_end(), Some(2_100_000));
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: true,
    };
    assert_eq!(clip.source_time_at(0), Some(2_100_000));
    assert_eq!(clip.source_time_at(500_000), Some(1_100_000));
    assert_eq!(clip.source_time_at(1_000_000), Some(100_000));
    clip.time_remap = TimeRemap::SpeedCurve {
        curve,
        reverse: false,
    };
    assert_eq!(clip.source_time_at(0), Some(100_000));
    assert_eq!(clip.source_time_at(500_000), Some(850_000));
    assert_eq!(clip.source_end(), Some(2_100_000));
    clip.time_remap = TimeRemap::FreezeFrame {
        source_time_us: 700_000,
    };
    assert_eq!(clip.source_time_at(0), Some(700_000));
    assert_eq!(clip.source_time_at(999_999), Some(700_000));
    assert_eq!(clip.source_end(), Some(100_000));
}

#[test]
fn freeze_frame_bounds_and_source_bounds_account_for_remap() {
    // Freeze-frame bounds follow the referenced asset.
    let freeze = |source_time_us| {
        let mut frozen = media_clip("f", "v1", 0, 0, 1_000_000);
        frozen.time_remap = TimeRemap::FreezeFrame { source_time_us };
        simple_project(
            frozen,
            TrackKind::Video,
            vec![video_asset("v1", 10_000_000)],
        )
        .validate()
    };
    assert!(freeze(0).is_ok());
    assert!(freeze(10_000_000).is_ok());
    assert!(freeze(10_000_001).is_err());
    assert!(freeze(-1).is_err());

    // Source bounds account for remapping.
    let mut too_long = media_clip("long", "v1", 0, 4_000_000, 2_000_000);
    too_long.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: false,
    };
    assert!(
        simple_project(
            too_long,
            TrackKind::Video,
            vec![video_asset("v1", 5_000_000)]
        )
        .validate()
        .is_err()
    );
}

#[test]
fn pitch_preserved_stretch_limits() {
    // Pitch-preserving stretch is limited to 0.125x..=8x constant forward playback.
    let pitch_project = |remap: TimeRemap| {
        let mut audio = media_clip("a", "a1", 0, 0, 1_000_000);
        audio.time_remap = remap;
        audio.audio.time_stretch = AudioTimeStretch::PitchPreserved;
        simple_project(audio, TrackKind::Audio, vec![audio_asset("a1", 10_000_000)]).validate()
    };
    assert!(
        pitch_project(TimeRemap::Constant {
            speed: 0.125,
            reverse: false,
        })
        .is_ok()
    );
    assert!(
        pitch_project(TimeRemap::Constant {
            speed: 8.0,
            reverse: false,
        })
        .is_ok()
    );
    for remap in [
        TimeRemap::Constant {
            speed: 0.124,
            reverse: false,
        },
        TimeRemap::Constant {
            speed: 8.001,
            reverse: false,
        },
        TimeRemap::Constant {
            speed: 2.0,
            reverse: true,
        },
        TimeRemap::SpeedCurve {
            curve: SpeedCurve::default(),
            reverse: false,
        },
        TimeRemap::FreezeFrame { source_time_us: 0 },
    ] {
        assert!(pitch_project(remap).is_err());
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn remap_engine() -> ProjectEngine {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 20_000_000));
    let mut curve_clip = media_clip("curve", "v1", 0, 0, 4_000_000);
    curve_clip.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: false,
    };
    let mut reverse_clip = media_clip("rev", "v1", 5_000_000, 0, 4_000_000);
    reverse_clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: true,
    };
    let mut frozen_clip = media_clip("frozen", "v1", 10_000_000, 2_000_000, 3_000_000);
    frozen_clip.time_remap = TimeRemap::FreezeFrame {
        source_time_us: 1_500_000,
    };
    project.push_track(track_with(
        "v",
        TrackKind::Video,
        vec![curve_clip, reverse_clip, frozen_clip],
    ));
    ProjectEngine::new(project).unwrap()
}

#[test]
fn speed_curve_split_inserts_knot_and_advances_source() {
    let mut engine = remap_engine();
    // SpeedCurve split inserts a boundary knot and advances the right source_in by S(cut).
    engine
        .apply(Transaction::new(
            "split curve",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("curve"),
                at_us: 2_000_000,
            }],
        ))
        .unwrap();
    let left = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("curve_split_2000000"))
        .unwrap()
        .2;
    assert_eq!(left.source_in, 0);
    assert_eq!(right.source_in, 4_000_000);
    assert_eq!(left.duration, 2_000_000);
    assert_eq!(right.duration, 2_000_000);
    assert!(matches!(
        &left.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    assert!(matches!(
        &right.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![SpeedPoint { time_us: 0, speed: 3.0 }]
    ));
    engine.undo().unwrap();
}

#[test]
fn speed_curve_trim_start_and_end_update_source_and_curve() {
    let mut engine = remap_engine();
    engine
        .apply(Transaction::new(
            "trim curve start",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("curve"),
                edge: TrimEdge::Start,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let curve = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2
        .clone();
    assert_eq!(curve.source_in, 1_500_000);
    assert_eq!(curve.duration, 3_000_000);
    assert!(matches!(
        &curve.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 2.0 },
                SpeedPoint { time_us: 1_000_000, speed: 3.0 },
            ]
    ));
    engine.undo().unwrap();

    engine
        .apply(Transaction::new(
            "trim curve end",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("curve"),
                edge: TrimEdge::End,
                new_boundary: 3_000_000,
            }],
        ))
        .unwrap();
    let curve = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2
        .clone();
    assert_eq!(curve.duration, 3_000_000);
    assert_eq!(curve.source_in, 0);
    assert!(matches!(
        &curve.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    engine.undo().unwrap();
}

#[test]
fn reversed_constant_split_preserves_high_source_end() {
    let mut engine = remap_engine();
    // Reversed constant-speed split preserves the high end on the left half.
    engine
        .apply(Transaction::new(
            "split reversed",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("rev"),
                at_us: 6_000_000,
            }],
        ))
        .unwrap();
    let left = engine.project().find_clip(&ClipId::from("rev")).unwrap().2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("rev_split_6000000"))
        .unwrap()
        .2;
    assert_eq!(left.source_in, 6_000_000);
    assert_eq!(left.duration, 1_000_000);
    assert_eq!(right.source_in, 0);
    assert_eq!(right.duration, 3_000_000);
    assert_eq!(left.source_time_at(0), Some(8_000_000));
    assert_eq!(left.source_time_at(1_000_000), Some(6_000_000));
    assert_eq!(right.source_time_at(3_000_000), Some(0));
    engine.undo().unwrap();
}

#[test]
fn reversed_constant_end_trim_updates_source_in_and_clamps() {
    let mut engine = remap_engine();
    // Reversed end trim updates source_in from the fixed source_end; overlong trims clamp duration.
    engine
        .apply(Transaction::new(
            "trim reversed end",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 8_000_000,
            }],
        ))
        .unwrap();
    let rev = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert_eq!(rev.duration, 3_000_000);
    assert_eq!(rev.source_in, 2_000_000);
    assert_eq!(rev.source_time_at(0), Some(8_000_000));
    assert_eq!(rev.source_time_at(3_000_000), Some(2_000_000));
    engine.undo().unwrap();
    engine
        .apply(Transaction::new(
            "overlong reversed trim",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 10_000_000,
            }],
        ))
        .unwrap();
    let rev = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert_eq!(rev.duration, 4_000_000);
    assert_eq!(rev.source_in, 0);
    engine.undo().unwrap();
}

#[test]
fn freeze_frame_split_preserves_source_time_and_source_in() {
    let mut engine = remap_engine();
    // Freeze-frame split preserves source_time_us and source_in.
    engine
        .apply(Transaction::new(
            "split frozen",
            EditSource::Human,
            vec![
                EditCommand::SplitClip {
                    clip_id: ClipId::from("frozen"),
                    at_us: 11_000_000,
                },
                EditCommand::SplitClip {
                    clip_id: ClipId::from("frozen_split_11000000"),
                    at_us: 12_000_000,
                },
            ],
        ))
        .unwrap();
    for id in [
        "frozen",
        "frozen_split_11000000",
        "frozen_split_11000000_split_12000000",
    ] {
        let clip = engine.project().find_clip(&ClipId::from(id)).unwrap().2;
        assert_eq!(
            clip.time_remap,
            TimeRemap::FreezeFrame {
                source_time_us: 1_500_000
            }
        );
        assert_eq!(clip.source_in, 2_000_000);
        assert_eq!(clip.source_time_at(0), Some(1_500_000));
        assert_eq!(clip.source_time_at(clip.duration), Some(1_500_000));
    }
    engine.undo().unwrap();
}

#[test]
fn time_remap_property_change_validates_through_engine() {
    let mut engine = remap_engine();
    engine
        .apply(Transaction::new(
            "set remap",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TimeRemap {
                    clip_id: ClipId::from("frozen"),
                    value: TimeRemap::Constant {
                        speed: 0.5,
                        reverse: false,
                    },
                },
            }],
        ))
        .unwrap();
    let frozen = engine
        .project()
        .find_clip(&ClipId::from("frozen"))
        .unwrap()
        .2
        .clone();
    assert_eq!(
        frozen.time_remap,
        TimeRemap::Constant {
            speed: 0.5,
            reverse: false
        }
    );
    engine.undo().unwrap();
    let before = engine.project().clone();
    assert!(
        engine
            .apply(Transaction::new(
                "bad freeze",
                EditSource::Human,
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TimeRemap {
                        clip_id: ClipId::from("frozen"),
                        value: TimeRemap::FreezeFrame {
                            source_time_us: 20_000_001,
                        },
                    },
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn speed_curve_pair_engine() -> ProjectEngine {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 20_000_000));
    let mut forward = media_clip("fwd", "v1", 0, 0, 4_000_000);
    forward.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: false,
    };
    let mut reversed = media_clip("rev", "v1", 5_000_000, 0, 4_000_000);
    reversed.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: true,
    };
    project.push_track(track_with("v", TrackKind::Video, vec![forward, reversed]));
    ProjectEngine::new(project).unwrap()
}

#[test]
fn trim_forward_speed_curve_mid_segment_and_at_knot() {
    let mut engine = speed_curve_pair_engine();

    engine
        .apply(Transaction::new(
            "trim curve end inside ramp",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("fwd"),
                edge: TrimEdge::End,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let forward = engine
        .project()
        .find_clip(&ClipId::from("fwd"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &forward.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 1_000_000, speed: 2.0 },
            ]
    ));
    assert_eq!(forward.source_end(), Some(1_500_000));
    engine.undo().unwrap();

    // Trimming exactly at the last knot does not duplicate it.
    engine
        .apply(Transaction::new(
            "trim curve at knot",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("fwd"),
                edge: TrimEdge::End,
                new_boundary: 2_000_000,
            }],
        ))
        .unwrap();
    let forward = engine
        .project()
        .find_clip(&ClipId::from("fwd"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &forward.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    assert_eq!(forward.source_end(), Some(4_000_000));
}

#[test]
fn trim_reversed_speed_curve_end_inside_ramp() {
    let mut engine = speed_curve_pair_engine();

    engine
        .apply(Transaction::new(
            "trim reversed curve end inside ramp",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 6_000_000,
            }],
        ))
        .unwrap();
    let reversed = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &reversed.time_remap,
        TimeRemap::SpeedCurve {
            curve,
            reverse: true
        } if curve.points == vec![
            SpeedPoint { time_us: 0, speed: 1.0 },
            SpeedPoint { time_us: 1_000_000, speed: 2.0 },
        ]
    ));
    assert_eq!(reversed.duration, 1_000_000);
    assert_eq!(reversed.source_in, 8_500_000);
    assert_eq!(reversed.source_end(), Some(10_000_000));
    assert_eq!(reversed.source_time_at(0), Some(10_000_000));
    assert_eq!(reversed.source_time_at(1_000_000), Some(8_500_000));
    engine.undo().unwrap();
}

#[test]
fn clamp_trim_boundary_handles_neighbors_source_limit_and_max_time() {
    let neighbor_project = project_with_tracks(
        vec![],
        vec![track_with(
            "t1",
            TrackKind::OverlayText,
            vec![
                text_clip("a", 0, 1_000),
                text_clip("b", 1_000, 2_000),
                text_clip("c", 4_000, 1_000),
            ],
        )],
        [],
    );
    let (start, clip) = neighbor_project
        .clamp_trim_boundary(&ClipId::from("b"), TrimEdge::Start, 0)
        .unwrap();
    assert_eq!(start, 1_000);
    assert_eq!(clip.timeline_start, 1_000);
    let (end, clip) = neighbor_project
        .clamp_trim_boundary(&ClipId::from("b"), TrimEdge::End, 100_000)
        .unwrap();
    assert_eq!(end, 4_000);
    assert_eq!(clip.timeline_end(), 4_000);

    let source_project = simple_project(
        media_clip("m", "v1", 0, 2_000_000, 2_000_000),
        TrackKind::Video,
        vec![video_asset("v1", 10_000_000)],
    );
    let (end, clip) = source_project
        .clamp_trim_boundary(&ClipId::from("m"), TrimEdge::End, i64::MAX)
        .unwrap();
    assert_eq!(end, 8_000_000);
    assert_eq!(clip.duration, 8_000_000);
    assert_eq!(clip.timeline_end(), 8_000_000);
}
