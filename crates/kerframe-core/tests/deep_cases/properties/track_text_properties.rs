use super::support::*;

fn track_metadata_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("v1", media_clip("c1", "v1", 0, 0, 2_000_000)),
        add_clip(
            "txt",
            word_text_clip(
                "sub",
                0,
                2_000_000,
                &[("hello", 0, 400_000), ("world", 400_000, 1_000_000)],
            ),
        ),
    ])
}

fn text_data(text: &str, style: TextStyle, words: Vec<WordTiming>) -> TextClipData {
    TextClipData {
        text: text.to_owned(),
        style,
        words,
    }
}

fn word(text: &str, start_us: i64, end_us: i64) -> WordTiming {
    WordTiming {
        text: text.to_owned(),
        start_us,
        end_us,
    }
}

#[test]
fn track_property_and_metadata_updates() {
    let mut engine = track_metadata_engine();
    let before = engine.project().clone();

    apply(
        &mut engine,
        "track props",
        vec![
            set_prop(PropertyChange::TrackMute {
                track_id: TrackId::from("a1"),
                mute: true,
            }),
            set_prop(PropertyChange::TrackSolo {
                track_id: TrackId::from("a1"),
                solo: true,
            }),
            set_prop(PropertyChange::TrackName {
                track_id: TrackId::from("a1"),
                name: "Dialogue".to_owned(),
            }),
        ],
    );
    let audio_track = &engine.project().find_track(&TrackId::from("a1")).unwrap().1;
    assert!(audio_track.mute);
    assert!(audio_track.solo);
    assert_eq!(audio_track.name, "Dialogue");
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    engine.redo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_track(&TrackId::from("a1"))
            .unwrap()
            .1
            .name,
        "Dialogue"
    );
    apply(
        &mut engine,
        "unmute",
        vec![set_prop(PropertyChange::TrackMute {
            track_id: TrackId::from("a1"),
            mute: false,
        })],
    );
    assert!(
        !engine
            .project()
            .find_track(&TrackId::from("a1"))
            .unwrap()
            .1
            .mute
    );
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackMute {
            track_id: TrackId::from("missing"),
            mute: true,
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackSolo {
            track_id: TrackId::from("missing"),
            solo: true,
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TrackName {
            track_id: TrackId::from("missing"),
            name: "x".to_owned(),
        })],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));

    let metadata = ProjectMetadata {
        name: "Deep Project".to_owned(),
        author: Some("Tester".to_owned()),
        description: Some("desc".to_owned()),
    };
    let before_meta = engine.project().metadata.clone();
    apply(
        &mut engine,
        "metadata",
        vec![set_prop(PropertyChange::ProjectMetadata {
            value: metadata.clone(),
        })],
    );
    assert_eq!(engine.project().metadata, metadata);
    engine.undo().unwrap();
    assert_eq!(engine.project().metadata, before_meta);
    engine.redo().unwrap();
    assert_eq!(engine.project().metadata, metadata);
}

#[test]
fn property_change_clip_id_mapping() {
    assert_eq!(
        PropertyChange::TrackMute {
            track_id: TrackId::from("a1"),
            mute: true,
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::TrackSolo {
            track_id: TrackId::from("a1"),
            solo: true,
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::TrackName {
            track_id: TrackId::from("a1"),
            name: "n".to_owned(),
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::ProjectMetadata {
            value: ProjectMetadata::default(),
        }
        .clip_id(),
        None
    );
    assert_eq!(
        PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.5,
        }
        .clip_id(),
        Some(&ClipId::from("c1"))
    );
}

#[test]
fn text_clip_update_undo_and_kind_validation() {
    let mut engine = track_metadata_engine();
    let new_text = text_data(
        "new words",
        TextStyle {
            font_size: 0.1,
            bold: true,
            outline_width: 0.05,
            color: Rgba::new(1.0, 0.9, 0.8, 1.0),
            ..TextStyle::default()
        },
        vec![word("new", 0, 500_000), word("words", 500_000, 1_500_000)],
    );
    let before_text = clip_ref(&engine, "sub").clone();

    apply(
        &mut engine,
        "text update",
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("sub"),
            value: new_text.clone(),
        })],
    );
    assert_eq!(
        clip_ref(&engine, "sub").text().cloned(),
        Some(new_text.clone())
    );
    engine.undo().unwrap();
    assert_eq!(clip_ref(&engine, "sub"), &before_text);
    engine.redo().unwrap();
    assert_eq!(
        clip_ref(&engine, "sub").text().cloned(),
        Some(new_text.clone())
    );
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("c1"),
            value: new_text.clone(),
        })],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("missing"),
            value: new_text,
        })],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
}

#[test]
fn text_clip_rejects_invalid_words_and_styles() {
    let mut engine = track_metadata_engine();
    let bad_texts = vec![
        text_data(
            "overlap",
            TextStyle::default(),
            vec![word("a", 0, 600_000), word("b", 500_000, 900_000)],
        ),
        text_data("negative", TextStyle::default(), vec![word("a", -1, 100)]),
        text_data("backwards", TextStyle::default(), vec![word("a", 500, 100)]),
        text_data(
            "too long",
            TextStyle::default(),
            vec![word("a", 1_900_000, 2_100_000)],
        ),
        text_data(
            "font zero",
            TextStyle {
                font_size: 0.0,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "font huge",
            TextStyle {
                font_size: 2.1,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "outline",
            TextStyle {
                outline_width: 0.51,
                ..TextStyle::default()
            },
            vec![],
        ),
        text_data(
            "color",
            TextStyle {
                color: Rgba::new(2.0, 0.0, 0.0, 1.0),
                ..TextStyle::default()
            },
            vec![],
        ),
    ];

    for bad in bad_texts {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TextClip {
                clip_id: ClipId::from("sub"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
    }
}

fn text_payload(words: Vec<WordTiming>, style: TextStyle) -> TextClipData {
    TextClipData {
        text: "payload".to_owned(),
        style,
        words,
    }
}

fn word_timing(text: &str, start_us: i64, end_us: i64) -> WordTiming {
    WordTiming {
        text: text.to_owned(),
        start_us,
        end_us,
    }
}

fn text_validation_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        add_clip("subs", plain_text_clip("sub", "hello", 0, 2_000_000)),
    ])
}

#[test]
fn text_style_rejects_invalid_outline_and_colors() {
    let mut engine = text_validation_engine();
    let original = engine.project().clone();
    let invalid_texts = vec![
        text_payload(
            vec![],
            TextStyle {
                outline_width: -0.01,
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                outline_width: 0.51,
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                color: Rgba::new(1.1, 0.0, 0.0, 1.0),
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                background_color: Rgba::new(0.0, -0.1, 0.0, 1.0),
                ..TextStyle::default()
            },
        ),
        text_payload(
            vec![],
            TextStyle {
                background_color: Rgba::new(0.0, 0.0, 0.0, 1.5),
                ..TextStyle::default()
            },
        ),
    ];

    for bad in invalid_texts {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TextClip {
                clip_id: ClipId::from("sub"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &original);
    }
}

#[test]
fn text_words_reject_invalid_intervals_and_bounds() {
    let mut engine = text_validation_engine();
    let original = engine.project().clone();
    let invalid_texts = vec![
        text_payload(vec![word_timing("zero", 100, 100)], TextStyle::default()),
        text_payload(vec![word_timing("", 0, 100)], TextStyle::default()),
        text_payload(vec![word_timing("   ", 0, 100)], TextStyle::default()),
        text_payload(
            vec![word_timing("a", 0, 1_000), word_timing("b", 900, 2_000)],
            TextStyle::default(),
        ),
        text_payload(
            vec![word_timing("late", 1_900_000, 2_000_001)],
            TextStyle::default(),
        ),
    ];

    for bad in invalid_texts {
        let error = apply_err(
            &mut engine,
            vec![set_prop(PropertyChange::TextClip {
                clip_id: ClipId::from("sub"),
                value: bad,
            })],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &original);
    }
}

#[test]
fn valid_rich_text_updates_and_undo() {
    let mut engine = text_validation_engine();
    let original = engine.project().clone();
    let valid = TextClipData {
        text: "hello world".to_owned(),
        style: TextStyle {
            font_family: Some("Geist".to_owned()),
            font_size: 0.08,
            color: Rgba::new(1.0, 0.9, 0.8, 1.0),
            bold: true,
            italic: true,
            outline_width: 0.04,
            background_color: Rgba::new(0.0, 0.0, 0.0, 0.5),
            align: kerframe_core::TextAlign::Right,
        },
        words: vec![
            word_timing("hello", 0, 900_000),
            word_timing("world", 900_000, 1_800_000),
        ],
    };

    apply(
        &mut engine,
        "valid rich text",
        vec![set_prop(PropertyChange::TextClip {
            clip_id: ClipId::from("sub"),
            value: valid.clone(),
        })],
    );
    assert_eq!(clip_ref(&engine, "sub").text().cloned(), Some(valid));
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn split_and_trim_exactly_on_word_boundary_do_not_create_zero_length_words() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        add_clip(
            "subs",
            word_text_clip(
                "sub",
                0,
                2_000_000,
                &[("a", 0, 400_000), ("b", 400_000, 1_200_000)],
            ),
        ),
    ]);
    let original = engine.project().clone();

    apply(
        &mut engine,
        "split exactly between words",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("sub"),
            at_us: 400_000,
        }],
    );
    let left = clip_ref(&engine, "sub").clone();
    let right = clip_ref(&engine, "sub_split_400000").clone();
    let left_text = left.text().unwrap();
    let right_text = right.text().unwrap();
    assert_eq!(left_text.text, "a");
    assert_eq!(
        left_text.words,
        vec![WordTiming {
            text: "a".to_owned(),
            start_us: 0,
            end_us: 400_000,
        }]
    );
    assert_eq!(right_text.text, "b");
    assert_eq!(
        right_text.words,
        vec![WordTiming {
            text: "b".to_owned(),
            start_us: 0,
            end_us: 800_000,
        }]
    );
    assert!(
        left_text
            .words
            .iter()
            .all(|word| word.start_us < word.end_us)
    );
    assert!(
        right_text
            .words
            .iter()
            .all(|word| word.start_us < word.end_us)
    );
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim end exactly before second word",
        vec![trim("sub", TrimEdge::End, 400_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    let text = clip.text().unwrap();
    assert_eq!(clip.duration, 400_000);
    assert_eq!(text.text, "a");
    assert_eq!(text.words.len(), 1);
    assert_eq!((text.words[0].start_us, text.words[0].end_us), (0, 400_000));
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);

    apply(
        &mut engine,
        "trim start exactly at second word",
        vec![trim("sub", TrimEdge::Start, 400_000)],
    );
    let clip = clip_ref(&engine, "sub").clone();
    let text = clip.text().unwrap();
    assert_eq!(clip.duration, 1_600_000);
    assert_eq!(text.text, "b");
    assert_eq!(text.words.len(), 1);
    assert_eq!((text.words[0].start_us, text.words[0].end_us), (0, 800_000));
    assert!(engine.project().validate().is_ok());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}
