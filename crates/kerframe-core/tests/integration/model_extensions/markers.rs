use kerframe_core::{
    CanvasSettings, CoreError, EditCommand, EditSource, Marker, MarkerColor, MarkerId, Project,
    ProjectEngine, ProjectEvent, Transaction, from_json_str, projects_equivalent_for_audio,
    to_json_string,
};

fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

fn marker(id: &str, time_us: i64, name: &str) -> Marker {
    Marker::new(MarkerId::from(id), time_us, name)
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn markers_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    engine
        .apply(tx(
            "add markers",
            vec![
                EditCommand::AddMarker {
                    marker: marker("late", 5_000_000, "Late"),
                },
                EditCommand::AddMarker {
                    marker: Marker {
                        color: Some(MarkerColor::Teal),
                        ..marker("early", 1_000_000, "Early")
                    },
                },
            ],
        ))
        .unwrap();
    engine
}

#[test]
fn marker_add_sorts_and_rejects_invalid_atomically() {
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    let outcome = engine
        .apply(tx(
            "add markers",
            vec![
                EditCommand::AddMarker {
                    marker: marker("late", 5_000_000, "Late"),
                },
                EditCommand::AddMarker {
                    marker: Marker {
                        color: Some(MarkerColor::Teal),
                        ..marker("early", 1_000_000, "Early")
                    },
                },
            ],
        ))
        .unwrap();
    assert_eq!(engine.revision(), 1);
    let project = engine.project();
    let times: Vec<_> = project
        .timeline
        .markers
        .iter()
        .map(|marker| marker.time_us)
        .collect();
    assert_eq!(times, vec![1_000_000, 5_000_000]);
    assert_eq!(project.timeline.markers[0].color, Some(MarkerColor::Teal));
    let changed = match &outcome.event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        } => changed_entities,
        other => panic!("unexpected event {other:?}"),
    };
    assert_eq!(
        changed.markers,
        vec![MarkerId::from("early"), MarkerId::from("late")]
    );

    // Duplicate and invalid markers are rejected atomically.
    assert!(matches!(
        engine.apply(tx(
            "duplicate",
            vec![EditCommand::AddMarker {
                marker: marker("early", 2_000_000, "Duplicate"),
            }],
        )),
        Err(CoreError::DuplicateId { kind: "marker", .. })
    ));
    assert!(
        engine
            .apply(tx(
                "negative",
                vec![EditCommand::AddMarker {
                    marker: marker("bad", -1, "Bad"),
                }],
            ))
            .is_err()
    );
    assert!(
        engine
            .apply(tx(
                "empty id",
                vec![EditCommand::AddMarker {
                    marker: marker("", 100, ""),
                }],
            ))
            .is_err()
    );
    assert!(
        engine
            .apply(tx(
                "blank id",
                vec![EditCommand::AddMarker {
                    marker: marker("   ", 100, ""),
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.revision(), 1);
}

#[test]
fn marker_edit_move_remove_retire_and_undo_redo() {
    let mut engine = markers_engine();

    // Label, color and move keep markers sorted by time.
    engine
        .apply(tx(
            "edit marker",
            vec![
                EditCommand::SetMarkerLabel {
                    marker_id: MarkerId::from("late"),
                    name: "  Renamed  ".to_owned(),
                },
                EditCommand::SetMarkerColor {
                    marker_id: MarkerId::from("late"),
                    color: Some(MarkerColor::Orange),
                },
                EditCommand::MoveMarker {
                    marker_id: MarkerId::from("late"),
                    time_us: 500_000,
                },
            ],
        ))
        .unwrap();
    let markers = &engine.project().timeline.markers;
    assert_eq!(markers[0].id, MarkerId::from("late"));
    assert_eq!(markers[0].name, "  Renamed  ");
    assert_eq!(markers[0].color, Some(MarkerColor::Orange));
    assert!(
        engine
            .apply(tx(
                "unknown",
                vec![EditCommand::MoveMarker {
                    marker_id: MarkerId::from("missing"),
                    time_us: 1,
                }],
            ))
            .is_err()
    );

    engine
        .apply(tx(
            "remove marker",
            vec![EditCommand::RemoveMarker {
                marker_id: MarkerId::from("late"),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().timeline.markers.len(), 1);
    assert!(!engine.fresh_marker_id("late").as_str().is_empty());
    let fresh = engine.fresh_marker_id("late");
    assert_ne!(fresh, MarkerId::from("late"));
    assert!(
        engine
            .apply(tx(
                "reuse retired id",
                vec![EditCommand::AddMarker {
                    marker: marker("late", 7_000_000, "Reuse"),
                }],
            ))
            .is_err(),
        "removed marker ids are retired and never reused"
    );

    engine.undo().unwrap();
    assert_eq!(engine.project().timeline.markers.len(), 2);
    engine.undo().unwrap();
    assert_eq!(engine.project().timeline.markers[0].time_us, 1_000_000);
    engine.redo().unwrap();
    assert_eq!(
        engine.project().timeline.markers[0].id,
        MarkerId::from("late")
    );
    engine.redo().unwrap();
    assert_eq!(engine.project().timeline.markers.len(), 1);
    assert_eq!(
        engine.project().timeline.markers[0].id,
        MarkerId::from("early")
    );
}

#[test]
fn marker_serialization_roundtrip_and_validation() {
    let mut project = Project::new(CanvasSettings::default());
    project.timeline.markers = vec![
        Marker {
            color: Some(MarkerColor::Blue),
            ..marker("m1", 1_000_000, "Intro")
        },
        marker("m2", 2_000_000, ""),
    ];
    let json = to_json_string(&project).unwrap();
    let decoded: Project = from_json_str(&json).unwrap();
    assert_eq!(decoded, project);
    assert!(json.contains("\"markers\""));

    // Legacy project files without markers load with an empty list.
    let mut legacy = serde_json::to_value(Project::new(CanvasSettings::default())).unwrap();
    legacy["timeline"]
        .as_object_mut()
        .unwrap()
        .remove("markers");
    let parsed: Project = serde_json::from_value(legacy).unwrap();
    assert!(parsed.timeline.markers.is_empty());

    let mut unsorted = project.clone();
    unsorted.timeline.markers.reverse();
    assert!(unsorted.validate().is_err());

    let mut duplicate = project.clone();
    duplicate
        .timeline
        .markers
        .push(marker("m1", 3_000_000, "Duplicate"));
    assert!(matches!(
        duplicate.validate(),
        Err(CoreError::DuplicateId { kind: "marker", .. })
    ));

    let mut blank_id = project.clone();
    blank_id.timeline.markers[0].id = MarkerId::from("   ");
    assert!(blank_id.validate().is_err());

    let mut negative = project.clone();
    negative.timeline.markers[0].time_us = -1;
    assert!(negative.validate().is_err());

    // Markers are audio-irrelevant: visual-only classification remains stable.
    let mut moved = project.clone();
    moved.timeline.markers[0].time_us = 500_000;
    assert!(projects_equivalent_for_audio(&project, &moved));
    let mut recolored = project.clone();
    recolored.timeline.markers[0].color = Some(MarkerColor::Red);
    assert!(projects_equivalent_for_audio(&project, &recolored));
}

#[test]
fn moving_marker_to_its_current_time_preserves_equal_time_order_without_changes() {
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    engine
        .apply(tx(
            "same time markers",
            vec![
                EditCommand::AddMarker {
                    marker: marker("a", 100, "A"),
                },
                EditCommand::AddMarker {
                    marker: marker("b", 100, "B"),
                },
            ],
        ))
        .unwrap();
    let outcome = engine
        .apply(tx(
            "no-op move",
            vec![EditCommand::MoveMarker {
                marker_id: MarkerId::from("a"),
                time_us: 100,
            }],
        ))
        .unwrap();
    let ids: Vec<_> = engine
        .project()
        .timeline
        .markers
        .iter()
        .map(|marker| marker.id.clone())
        .collect();
    assert_eq!(ids, vec![MarkerId::from("a"), MarkerId::from("b")]);
    match outcome.event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        } => assert!(changed_entities.markers.is_empty()),
        other => panic!("unexpected event {other:?}"),
    }
}

#[test]
fn marker_edit_commands_and_changed_entities_roundtrip_for_mcp_json() {
    let commands = vec![
        EditCommand::AddMarker {
            marker: Marker::new(MarkerId::from("m1"), 1_000_000, "Intro"),
        },
        EditCommand::MoveMarker {
            marker_id: MarkerId::from("m1"),
            time_us: 2_000_000,
        },
        EditCommand::SetMarkerLabel {
            marker_id: MarkerId::from("m1"),
            name: "Renamed".to_owned(),
        },
        EditCommand::SetMarkerColor {
            marker_id: MarkerId::from("m1"),
            color: Some(MarkerColor::Purple),
        },
        EditCommand::RemoveMarker {
            marker_id: MarkerId::from("m1"),
        },
    ];
    for command in commands {
        let json = serde_json::to_string(&command).unwrap();
        assert!(json.contains("\"command\""));
        let decoded: EditCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, command);
    }
    let changed = kerframe_core::ChangedEntities {
        markers: vec![MarkerId::from("m1")],
        ..Default::default()
    };
    let value = serde_json::to_value(&changed).unwrap();
    assert_eq!(value["markers"][0], "m1");
}
