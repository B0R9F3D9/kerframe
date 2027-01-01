use super::*;

#[test]
fn coalescing_merges_series_and_preserves_snapshots_events_and_redo() {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    let t0 = Duration::ZERO;
    let initial = engine.project().clone();
    let subscriber = engine.subscribe();
    let first = engine
        .apply_at_elapsed(
            tx("opacity", EditSource::Human, vec![opacity("a", 0.8)]),
            t0,
        )
        .unwrap();
    assert_eq!(first.revision, 1);
    let second = engine
        .apply_at_elapsed(
            tx("opacity", EditSource::Human, vec![opacity("a", 0.6)]),
            t0 + Duration::from_millis(100),
        )
        .unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(engine.undo_depth(), 1, "same key inside window is one step");
    assert_eq!(engine.revision(), 2);
    let entries = engine.history_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].revision, 2);
    assert_eq!(entries[0].label, "opacity");
    assert_eq!(entries[0].changed_entities.clips, vec![ClipId::from("a")]);
    // Every apply publishes its own event and revision.
    let first_notice = subscriber.try_recv().unwrap();
    let second_notice = subscriber.try_recv().unwrap();
    assert_eq!(first_notice.event.revision(), 1);
    assert_eq!(second_notice.event.revision(), 2);
    assert!(matches!(
        second_notice.event,
        ProjectEvent::TransactionApplied { revision: 2, .. }
    ));
    // The stored undo snapshot is the original pre-series state.
    let undone = engine.undo().unwrap();
    assert_eq!(engine.project(), &initial);
    assert_eq!(undone.revision, 3);
    assert_eq!(engine.undo_depth(), 0);
    let redo = engine.redo().unwrap();
    assert_eq!(redo.revision, 4);
    let restored = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(restored.transform.opacity, Animated::Static(0.6));
    assert_eq!(engine.undo_depth(), 1);
}

#[test]
fn coalescing_key_boundaries_timeout_and_source_changes() {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    let t0 = Duration::ZERO;
    let w = UNDO_COALESCE_IDLE_WINDOW;
    engine
        .apply_at_elapsed(tx("1", EditSource::Human, vec![opacity("a", 0.9)]), t0)
        .unwrap();
    // Sliding window: each apply inside the window extends it.
    engine
        .apply_at_elapsed(
            tx("2", EditSource::Human, vec![opacity("a", 0.8)]),
            t0 + w - Duration::from_millis(1),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 1);
    // Exactly at boundary starts a new step.
    engine
        .apply_at_elapsed(
            tx("3", EditSource::Human, vec![opacity("a", 0.7)]),
            t0 + w - Duration::from_millis(1) + w,
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2);
    // Source change starts a new step.
    let t1 = t0 + w * 2;
    engine
        .apply_at_elapsed(tx("agent", EditSource::Agent, vec![opacity("a", 0.6)]), t1)
        .unwrap();
    assert_eq!(engine.undo_depth(), 3);
    // Property change starts a new step.
    engine
        .apply_at_elapsed(
            tx(
                "scale",
                EditSource::Agent,
                vec![set(PropertyChange::TransformScale {
                    clip_id: ClipId::from("a"),
                    value: 1.2,
                })],
            ),
            t1 + Duration::from_millis(10),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 4);
}

#[test]
fn coalescing_key_breaks_on_entity_change() {
    let mut multi = fx_project();
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.push_clip(text_clip("b", 0, 1_000_000));
    multi.push_track(t2);
    let mut engine = ProjectEngine::new(multi).unwrap();
    let t0 = Duration::ZERO;
    engine
        .apply_at_elapsed(tx("a", EditSource::Human, vec![opacity("a", 0.5)]), t0)
        .unwrap();
    engine
        .apply_at_elapsed(
            tx("b", EditSource::Human, vec![opacity("b", 0.5)]),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2);
}

#[test]
fn coalescing_key_breaks_on_video_fade_operation_change() {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    let t0 = Duration::ZERO;
    // Operation change: video fade edges do not merge with each other.
    for (index, edge) in [TrimEdge::Start, TrimEdge::End, TrimEdge::Start]
        .into_iter()
        .enumerate()
    {
        engine
            .apply_at_elapsed(
                tx(
                    "fade",
                    EditSource::Human,
                    vec![set(PropertyChange::VideoFade {
                        clip_id: ClipId::from("a"),
                        edge,
                        duration_us: 100_000 * index as TimeUs + 100_000,
                    })],
                ),
                t0 + Duration::from_millis(index as u64 * 10),
            )
            .unwrap();
    }
    assert_eq!(engine.undo_depth(), 3);
}

#[test]
fn coalescing_key_breaks_on_audio_fade_operation_change() {
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    let t0 = Duration::ZERO;
    // Audio fade in/out edits are distinct operations too.
    engine
        .apply_at_elapsed(
            tx(
                "audio in",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 100_000,
                    fade_out_us: 0,
                })],
            ),
            t0,
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "audio out",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 100_000,
                    fade_out_us: 200_000,
                })],
            ),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "audio in again",
                EditSource::Human,
                vec![set(PropertyChange::AudioFade {
                    clip_id: ClipId::from("a"),
                    fade_in_us: 150_000,
                    fade_out_us: 200_000,
                })],
            ),
            t0 + Duration::from_millis(20),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 3);
}

#[test]
fn coalescing_series_breaks_on_undo_redo_load_real_jump_and_not_on_noop_jump() {
    let t0 = Duration::ZERO;
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    // Two initial distinct steps via source alternation.
    engine
        .apply_at_elapsed(
            tx(
                "setup",
                EditSource::Agent,
                vec![set(PropertyChange::ClipEnabled {
                    clip_id: ClipId::from("a"),
                    enabled: false,
                })],
            ),
            t0,
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.8)]),
            t0 + Duration::from_millis(5),
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.7)]),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2);
    // Undo then redo breaks the series; the next apply is a fresh step.
    engine.undo().unwrap();
    engine.redo().unwrap();
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.6)]),
            t0 + Duration::from_millis(15),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 3);

    // No-op jump to current index does not break a series.
    let current_index = engine.history_entries().len() - 1;
    let before = engine.history_entries();
    let revision = engine.revision();
    assert_eq!(engine.jump_to_history(current_index).unwrap(), revision);
    assert_eq!(engine.history_entries(), before);
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.5)]),
            t0 + Duration::from_millis(20),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 3, "no-op jump preserves the series");

    // Real jump breaks the series.
    let jump_rev = engine.jump_to_history(0).unwrap();
    assert!(jump_rev > revision);
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.4)]),
            t0 + Duration::from_millis(25),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2, "real jump breaks the series");

    // load_project clears the series.
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.3)]),
            t0 + Duration::from_millis(30),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2);
    engine.load_project(fx_project()).unwrap();
    engine
        .apply_at_elapsed(
            tx("op", EditSource::Human, vec![opacity("a", 0.2)]),
            t0 + Duration::from_millis(35),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 1);
}

#[test]
fn long_series_is_one_step_does_not_evict_and_failed_apply_is_atomic() {
    let t0 = Duration::ZERO;
    let mut engine = ProjectEngine::new(fx_project()).unwrap();
    // Create a setup step so the limit can be checked for eviction.
    engine
        .apply_at_elapsed(
            tx(
                "setup",
                EditSource::Agent,
                vec![set(PropertyChange::ClipEnabled {
                    clip_id: ClipId::from("a"),
                    enabled: false,
                })],
            ),
            t0,
        )
        .unwrap();
    let before_series = engine
        .project()
        .find_clip(&ClipId::from("a"))
        .unwrap()
        .2
        .transform
        .opacity
        .clone();
    for index in 0..300u32 {
        engine
            .apply_at_elapsed(
                tx(
                    "opacity",
                    EditSource::Human,
                    vec![opacity("a", 1.0 - (index % 100) as f32 / 100.0)],
                ),
                t0 + Duration::from_millis(index as u64 * 100),
            )
            .unwrap();
    }
    assert_eq!(engine.undo_depth(), 2, "series must not evict history");
    assert_eq!(engine.revision(), 301);
    let entries = engine.history_entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].revision, 301);
    assert_eq!(entries[1].source, EditSource::Human);
    // Failed apply does not change state or break/update the active series.
    let before_project = engine.project().clone();
    assert!(
        engine
            .apply_at_elapsed(
                tx("bad opacity", EditSource::Human, vec![opacity("a", 2.0)],),
                t0 + Duration::from_millis(30_000),
            )
            .is_err()
    );
    assert_eq!(engine.project(), &before_project);
    assert_eq!(engine.undo_depth(), 2);
    assert_eq!(engine.revision(), 301);
    engine
        .apply_at_elapsed(
            tx("opacity", EditSource::Human, vec![opacity("a", 0.33)]),
            t0 + Duration::from_millis(30_100),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2, "failed apply leaves series active");
    // One undo reverts the entire 301-edit series to the pre-series state.
    engine.undo().unwrap();
    let restored = engine.project().find_clip(&ClipId::from("a")).unwrap().2;
    assert_eq!(restored.transform.opacity, before_series);
    assert!(!restored.enabled);
}

#[test]
fn structural_transactions_never_coalesce_and_break_the_series() {
    let t0 = Duration::ZERO;
    let mut project = fx_project();
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.push_clip(text_clip("b", 0, 1_000_000));
    project.push_track(t2);
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "move",
                EditSource::Human,
                vec![EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("t2"),
                    timeline_start: 1_000_000,
                }],
            ),
            t0,
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "move",
                EditSource::Human,
                vec![EditCommand::MoveClip {
                    clip_id: ClipId::from("b"),
                    target_track_id: TrackId::from("t2"),
                    timeline_start: 2_000_000,
                }],
            ),
            t0 + Duration::from_millis(10),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 2);
    // A value edit after a structural command starts a fresh series.
    engine
        .apply_at_elapsed(
            tx("opacity", EditSource::Human, vec![opacity("b", 0.5)]),
            t0 + Duration::from_millis(20),
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx("opacity", EditSource::Human, vec![opacity("b", 0.4)]),
            t0 + Duration::from_millis(30),
        )
        .unwrap();
    engine
        .apply_at_elapsed(
            tx(
                "switch",
                EditSource::Human,
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TransformRotation {
                        clip_id: ClipId::from("b"),
                        value: 10.0,
                    },
                }],
            ),
            t0 + Duration::from_millis(40),
        )
        .unwrap();
    assert_eq!(engine.undo_depth(), 4);
    // Multi-command transactions are coalesced only as intended (never joined to each other).
    let batch = |value| {
        tx(
            "batch",
            EditSource::Human,
            vec![opacity("a", value), opacity("b", value)],
        )
    };
    engine
        .apply_at_elapsed(batch(0.8), t0 + Duration::from_millis(50))
        .unwrap();
    engine
        .apply_at_elapsed(batch(0.7), t0 + Duration::from_millis(60))
        .unwrap();
    assert_eq!(engine.undo_depth(), 6);
}
