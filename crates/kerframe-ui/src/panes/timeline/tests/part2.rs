//! Test group.

use super::move_drag::clip_compatible_with_track;
use super::*;
use crate::panes::timeline::move_drag::ClipMoveCandidate;
use crate::panes::timeline::widget::clipped_bounds;
use iced::advanced::Shell;

#[test]
fn move_snap_prefers_free_side_of_neighbor_for_short_clips()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    for cross_track in [false, true] {
        let mut project = Project::new(CanvasSettings::default());
        let mut source = vec![("a", 1_000_000, 40_000)];
        let neighbor = ("b", 2_000_000, 1_000_000);
        if !cross_track {
            source.push(neighbor);
        }
        project.push_track(text_track("t1", &source));
        if cross_track {
            project.push_track(text_track("t2", &[neighbor]));
        }
        let program = move_program(
            Arc::new(ProjectSnapshot::new(1, project)),
            &tokens,
            &TimelineViewport::new(0, 10_000_000, bounds.width)?,
            &cache,
            &BTreeSet::new(),
            vec![],
            0,
        );
        for (x, expected) in [
            (200.0, 1_960_000),
            (202.0, 1_960_000),
            (298.0, 3_000_000),
            (300.0, 3_000_000),
        ] {
            let mut state = TimelineState::default();
            move_press(&program, &mut state, bounds, point_at(bounds, 102.0, 50.0))
                .ok_or("press")?;
            let at = point_at(bounds, x, if cross_track { 106.0 } else { 50.0 });
            move_move(&program, &mut state, bounds, at).ok_or("drag")?;
            let (message, _) = move_release(&program, &mut state, bounds, at).ok_or("release")?;
            assert!(
                matches!(message, Some(TestAction::Move { timeline_start, .. }) if timeline_start == expected),
                "{message:?} at {x}"
            );
        }
    }
    Ok(())
}

#[test]
fn clip_move_snaps_edges_playhead_markers_and_pixel_radius()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let project = snap_project();
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project,
                markers: &[Marker],
                playhead: TimeUs,
                proposed: TimeUs,
                duration: TimeUs| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            markers,
            playhead,
            &id,
            i128::from(proposed),
            duration,
            threshold_radius,
            &viewport,
            1.0,
        )
    };

    let (start, snap_info) = snap(&project, &[], 0, 3_940_000, 500_000);
    assert_eq!(start, 4_000_000);
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

    let (start, snap_info) = snap(&project, &[], 0, 3_550_000, 500_000);
    assert_eq!(start, 3_500_000, "end edge snaps to the other clip start");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

    let (start, snap_info) = snap(&project, &[], 0, 3_900_000, 500_000);
    assert_eq!(start, 3_900_000, "outside pixel radius keeps raw position");
    assert!(snap_info.is_none());

    let (start, snap_info) = snap(&project, &[], 1_000_000, 1_060_000, 200_000);
    assert_eq!(start, 1_000_000, "start edge snaps to playhead");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(1_000_000));

    let markers = vec![Marker::new(MarkerId::from("m1"), 2_500_000, "marker")];
    let (start, snap_info) = snap(&project, &markers, 0, 2_460_000, 100_000);
    assert_eq!(start, 2_500_000, "marker is a snap target");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(2_500_000));
    Ok(())
}

#[test]
fn clip_move_snaps_other_keyframes_and_ignores_own_keyframe_and_end()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project, proposed: TimeUs, duration: TimeUs| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            &[],
            0,
            &id,
            i128::from(proposed),
            duration,
            threshold_radius,
            &viewport,
            1.0,
        )
    };
    let keyed = keyed_project()?;
    let (start, snap_info) = snap(&keyed, 6_460_000, 100_000);
    assert_eq!(start, 6_500_000, "other clip keyframe is a snap target");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(6_500_000));

    let mut bare = Project::new(CanvasSettings::default());
    let mut own_clip = Clip::new_text(
        ClipId::from("drag"),
        TextClipData::plain("drag"),
        0,
        2_000_000,
    );
    own_clip.transform.position = Animated::Keyframed(vec![Keyframe::new(
        1_500_000,
        Vec2::new(0.0, 0.0),
        Interpolation::Linear,
    )]);
    let mut own_track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1");
    own_track.clips.push(Arc::new(own_clip));
    bare.push_track(own_track);
    let (start, snap_info) = snap(&bare, 1_980_000, 100_000);
    assert_eq!(
        start, 1_980_000,
        "dragged clip must not self-snap to its old end"
    );
    assert!(snap_info.is_none());
    let (start, snap_info) = snap(&bare, 1_470_000, 100_000);
    assert_eq!(
        start, 1_470_000,
        "dragged clip must not self-snap to its own keyframe"
    );
    assert!(snap_info.is_none());
    Ok(())
}

#[test]
fn clip_move_clamps_timeline_extremes_and_scales_pixel_radius()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let project = snap_project();
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project,
                playhead: TimeUs,
                proposed: TimeUs,
                duration: TimeUs,
                radius: f32,
                scale: f32| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            &[],
            playhead,
            &id,
            i128::from(proposed),
            duration,
            radius,
            &viewport,
            scale,
        )
    };
    let bare = Project::new(CanvasSettings::default());
    let (start, snap_info) = snap(&bare, 8_000_000, -500_000, 500_000, threshold_radius, 1.0);
    assert_eq!(start, 0, "negative proposed start clamps to zero");
    assert!(snap_info.is_none());
    let max_start = TimeUs::MAX - 1_000_000;
    let (start, snap_info) = snap(
        &bare,
        8_000_000,
        TimeUs::MAX,
        1_000_000,
        threshold_radius,
        1.0,
    );
    assert_eq!(
        start, max_start,
        "overflow start clamps below TimeUs::MAX - duration"
    );
    assert!(snap_info.is_none());
    assert_eq!(start.checked_add(1_000_000), Some(TimeUs::MAX));
    let (start, snap_info) = snap(
        &bare,
        TimeUs::MAX,
        max_start - 50_000,
        1_000_000,
        threshold_radius,
        1.0,
    );
    assert_eq!(
        start, max_start,
        "end snap to playhead near TimeUs::MAX stays valid"
    );
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(TimeUs::MAX));

    let (_, scaled_small) = snap(&project, 0, 3_900_000, 500_000, threshold_radius, 0.5);
    assert!(
        scaled_small.is_none(),
        "half ui_scale halves the pixel radius"
    );
    let (start, scaled_large) = snap(&project, 0, 3_900_000, 500_000, threshold_radius, 2.0);
    assert_eq!(start, 4_000_000, "double ui_scale doubles the pixel radius");
    assert!(scaled_large.is_some());
    Ok(())
}

#[test]
fn move_tool_snaps_to_marker_shows_candidate_and_clears_on_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let locked = BTreeSet::new();
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        vec![Marker::new(MarkerId::from("m1"), 2_000_000, "marker")],
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("marker press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 212.0, 50.0))
        .ok_or("marker move")?;
    assert_eq!(message, None);
    assert_move_preview(
        &program,
        &PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        },
    );
    let drag = state.clip_drag.as_ref().ok_or("marker drag")?;
    let candidate = drag.candidate.as_ref().ok_or("marker candidate")?;
    assert_eq!(candidate.timeline_start, 2_000_000);
    assert_eq!(candidate.snap.map(|snap| snap.time_us), Some(2_000_000));

    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("return to original move")?;
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    let (message, status) =
        move_release(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("noop release")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    Ok(())
}

#[test]
fn release_preserves_displayed_snap_when_clock_and_window_change()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::new(Transport::new(None, None, 10_000_000)),
    );
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program_with_controller(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        3_300_000,
        Arc::clone(&controller),
    );
    let after = move_program_with_controller(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        4_100_000,
        controller,
    );
    let bounds = move_bounds();
    let press = point_at(bounds, 150.0, 50.0);
    let moved = point_at(bounds, 383.0, 50.0);
    for width in [1000.0, 1200.0] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, press).ok_or("press")?;
        let (preview, _) = move_move(&program, &mut state, bounds, moved).ok_or("drag")?;
        assert_eq!(preview, None);
        assert_eq!(
            program_preview(&program).map(|preview| preview.timeline_start),
            Some(3_300_000)
        );
        let (message, _) = move_release(&after, &mut state, Rectangle { width, ..bounds }, moved)
            .ok_or("release")?;
        assert!(matches!(
            message,
            Some(TestAction::Move {
                timeline_start: 3_300_000,
                ..
            })
        ));
    }
    Ok(())
}

#[test]
fn return_to_origin_and_drop_below_tracks_do_not_move_clip()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        Vec::new(),
        1_030_000,
    );
    let bounds = move_bounds();
    let press = point_at(bounds, 150.0, 50.0);
    for dest in [press, point_at(bounds, 350.0, 200.0)] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, press).ok_or("press")?;
        move_move(&program, &mut state, bounds, point_at(bounds, 350.0, 106.0)).ok_or("drag")?;
        let (preview, _) = move_move(&program, &mut state, bounds, dest).ok_or("return")?;
        assert_eq!(preview, None);
        assert_no_move_preview(&program);
        let (message, _) = move_release(&program, &mut state, bounds, dest).ok_or("release")?;
        assert_eq!(message, None);
        assert_no_move_preview(&program);
    }
    Ok(())
}

struct MoveDragFixture {
    tokens: ThemeTokens,
    snapshot: Arc<ProjectSnapshot>,
    viewport: TimelineViewport,
    cache: canvas::Cache,
}

impl MoveDragFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        Ok(Self {
            tokens,
            snapshot,
            viewport,
            cache,
        })
    }

    fn program(&self) -> TimelineProgram<'_> {
        move_program(
            Arc::clone(&self.snapshot),
            &self.tokens,
            &self.viewport,
            &self.cache,
            &BTreeSet::new(),
            Vec::new(),
            0,
        )
    }
}

#[test]
fn move_tool_escape_and_unfocus_cancel_preview_and_drag() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let activate = |state: &mut TimelineState| {
        let _ = move_press(&program, state, bounds, press_point);
        let result = move_move(&program, state, bounds, active_point);
        assert_eq!(result, Some((None, iced::event::Status::Ignored)));
        assert!(program_preview(&program).is_some());
    };
    let escape = escape_key_event();

    activate(&mut state);
    let (message, status) = test_update(
        &program,
        &mut state,
        &escape,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("escape cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    assert!(move_release(&program, &mut state, bounds, active_point).is_none());

    move_press(&program, &mut state, bounds, press_point).ok_or("arm drag")?;
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );

    activate(&mut state);
    let unfocused = canvas::Event::Window(iced::window::Event::Unfocused);
    let (message, status) = test_update(
        &program,
        &mut state,
        &unfocused,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("unfocus cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    Ok(())
}

#[test]
fn move_tool_cursor_left_and_outside_move_keep_drag_until_escape()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let activate = |state: &mut TimelineState| {
        let _ = move_press(&program, state, bounds, press_point);
        let result = move_move(&program, state, bounds, active_point);
        assert_eq!(result, Some((None, iced::event::Status::Ignored)));
        assert!(program_preview(&program).is_some());
    };
    let escape = escape_key_event();

    activate(&mut state);
    state.pending_cursor = Some(active_point);
    let (message, status) = test_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::CursorLeft),
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("cursor left move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(program_preview(&program).is_some());
    assert!(state.has_clip_drag(), "CursorLeft must not cancel a drag");
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );
    assert_no_move_preview(&program);
    assert!(!state.has_clip_drag());

    activate(&mut state);
    let outside = Point::new(bounds.x + bounds.width + 5.0, bounds.y + 50.0);
    let (message, status) =
        move_move(&program, &mut state, bounds, outside).ok_or("outside clamped move")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(
        program_preview(&program).is_some(),
        "outside movement clamps to canvas bounds instead of cancelling"
    );
    assert!(state.has_clip_drag());
    assert_eq!(
        test_update(
            &program,
            &mut state,
            &escape,
            bounds,
            iced::mouse::Cursor::Unavailable
        ),
        Some((None, iced::event::Status::Captured))
    );
    assert_no_move_preview(&program);
    assert!(!state.has_clip_drag());
    Ok(())
}

#[test]
fn move_tool_release_outside_emits_move_action() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let _ = move_press(&program, &mut state, bounds, press_point);
    let result = move_move(&program, &mut state, bounds, active_point);
    assert_eq!(result, Some((None, iced::event::Status::Ignored)));
    assert!(program_preview(&program).is_some());
    let (message, status) = move_release(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x - 10.0, bounds.y + 50.0),
    )
    .ok_or("outside release action")?;
    assert_eq!(
        message,
        Some(TestAction::Move {
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t1"),
            timeline_start: 0,
        })
    );
    assert_eq!(status, iced::event::Status::Captured);
    assert!(!state.has_clip_drag());
    Ok(())
}

#[test]
fn move_tool_stale_snapshot_cancels_drag_and_release() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveDragFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let active_point = point_at(bounds, 310.0, 50.0);
    let press_point = point_at(bounds, 120.0, 50.0);
    let _ = move_press(&program, &mut state, bounds, press_point);
    let _ = move_move(&program, &mut state, bounds, active_point);
    assert!(program_preview(&program).is_some());

    let switched = Arc::new(ProjectSnapshot::new(
        fixture.snapshot.revision(),
        fixture.snapshot.project().clone(),
    ));
    let shared_controller = Arc::clone(
        program
            .preview_controller
            .as_ref()
            .ok_or("program controller")?,
    );
    shared_controller.on_project_changed(Arc::clone(&switched));
    let locked = BTreeSet::new();
    let stale_program = move_program_with_controller(
        switched,
        &fixture.tokens,
        &fixture.viewport,
        &fixture.cache,
        &locked,
        0,
        Arc::clone(&shared_controller),
    );
    let (message, status) = move_move(&stale_program, &mut state, bounds, active_point)
        .ok_or("stale move cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&stale_program);
    assert!(state.clip_drag.is_none());
    assert!(move_release(&stale_program, &mut state, bounds, active_point).is_none());

    move_press(&stale_program, &mut state, bounds, press_point).ok_or("fresh press")?;
    let (message, status) =
        move_move(&stale_program, &mut state, bounds, active_point).ok_or("fresh drag")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert!(program_preview(&stale_program).is_some());
    let final_snapshot = Arc::new(ProjectSnapshot::new(
        fixture.snapshot.revision(),
        fixture.snapshot.project().clone(),
    ));
    shared_controller.on_project_changed(Arc::clone(&final_snapshot));
    let final_program = move_program_with_controller(
        final_snapshot,
        &fixture.tokens,
        &fixture.viewport,
        &fixture.cache,
        &locked,
        0,
        shared_controller,
    );
    let (message, status) = move_release(&final_program, &mut state, bounds, active_point)
        .ok_or("stale release cancel action")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&final_program);
    assert!(
        !matches!(message, Some(TestAction::Move { .. })),
        "stale release must never emit a move transaction"
    );
    Ok(())
}

#[test]
fn move_tool_rejects_locked_tracks_without_emitting_move() -> Result<(), Box<dyn std::error::Error>>
{
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    let mut state = TimelineState::default();

    let mut locked = BTreeSet::new();
    locked.insert(TrackId::from("t1"));
    let locked_source = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    );
    let clip_point = point_at(bounds, 120.0, 50.0);
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &locked_source,
            &state,
            bounds,
            iced::mouse::Cursor::Available(clip_point),
        ),
        iced::mouse::Interaction::NotAllowed
    );
    let (message, status) =
        move_press(&locked_source, &mut state, bounds, clip_point).ok_or("locked source press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert!(state.clip_drag.is_none());

    locked.clear();
    locked.insert(TrackId::from("t2"));
    let locked_target = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        2_930_000,
    );
    let _ = move_press(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 120.0, 50.0),
    )
    .ok_or("target press")?;
    let (message, status) = move_move(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 310.0, 106.0),
    )
    .ok_or("locked target move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.snap, None);
    assert_eq!(candidate.timeline_start, 2_900_000);
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&locked_target);
    let drag = state.clip_drag.as_ref().ok_or("locked target drag")?;
    assert_eq!(
        drag.candidate.as_ref().map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Locked)
    );
    let (message, _) = move_release(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 310.0, 106.0),
    )
    .ok_or("locked target release")?;
    assert_eq!(message, None);
    assert!(!matches!(message, Some(TestAction::Move { .. })));
    Ok(())
}

struct MoveRejectFixture {
    tokens: ThemeTokens,
    snapshot: Arc<ProjectSnapshot>,
    viewport: TimelineViewport,
    cache: canvas::Cache,
}

impl MoveRejectFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("a", 1_000_000, 2_000_000), ("b", 5_000_000, 1_000_000)],
        ));
        project.push_track(text_track("t2", &[("c", 4_000_000, 1_000_000)]));
        project.push_track(Track::new(TrackId::from("t3"), TrackKind::Video, "Video"));
        let snapshot = Arc::new(ProjectSnapshot::new(1, project));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        Ok(Self {
            tokens,
            snapshot,
            viewport,
            cache,
        })
    }

    fn program(&self) -> TimelineProgram<'_> {
        move_program(
            Arc::clone(&self.snapshot),
            &self.tokens,
            &self.viewport,
            &self.cache,
            &BTreeSet::new(),
            Vec::new(),
            2_930_000,
        )
    }
}

fn preview_override(target_track_id: TrackId, timeline_start: TimeUs) -> PreviewOverride {
    PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id,
        timeline_start,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    }
}

fn compatibility_project() -> Project {
    let video_meta = AssetMetadata {
        duration_us: 10_000_000,
        width: 320,
        height: 180,
        audio_streams: vec![kerframe_core::AudioStreamInfo {
            stream_index: 0,
            codec: "aac".to_owned(),
            sample_rate: 48_000,
            channels: 2,
            language: None,
        }],
        ..AssetMetadata::default()
    };
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(
        AssetId::from("video"),
        Arc::new(Asset::new(
            AssetId::from("video"),
            AssetKind::Video,
            "v.mp4",
            "",
            video_meta.clone(),
        )),
    );
    project.assets.insert(
        AssetId::from("audio"),
        Arc::new(Asset::new(
            AssetId::from("audio"),
            AssetKind::Audio,
            "a.wav",
            "",
            video_meta,
        )),
    );
    project.assets.insert(
        AssetId::from("image"),
        Arc::new(Asset::new(
            AssetId::from("image"),
            AssetKind::Image,
            "i.png",
            "",
            AssetMetadata {
                width: 320,
                height: 180,
                ..AssetMetadata::default()
            },
        )),
    );
    project
}

#[test]
fn move_tool_rejects_incompatible_track_target() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("incompatible press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
        .ok_or("incompatible move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.snap, None);
    assert_eq!(candidate.timeline_start, 2_900_000);
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Incompatible)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
        .ok_or("incompatible release")?;
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    assert!(!matches!(message, Some(TestAction::Move { .. })));
    Ok(())
}

#[test]
fn move_tool_overwrites_cross_track_target_clip() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("overlap press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
        .ok_or("overlap move")?;
    assert_eq!(message, None);
    assert_move_preview(&program, &preview_override(TrackId::from("t2"), 2_900_000));
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Overwrite)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
        .ok_or("overlap release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveClips(commands))
            if matches!(commands.as_slice(), [
                kerframe_core::EditCommand::RemoveClip { .. },
                kerframe_core::EditCommand::OverwriteClip { .. }
            ])
    ));
    assert_no_move_preview(&program);
    Ok(())
}

#[test]
fn move_tool_overwrites_same_track_overlap() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("same-track overlap press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
        .ok_or("same-track overlap move")?;
    assert_eq!(message, None);
    assert_move_preview(&program, &preview_override(TrackId::from("t1"), 4_500_000));
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Overwrite)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
        .ok_or("same-track overlap release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveClips(commands))
            if matches!(commands.as_slice(), [
                kerframe_core::EditCommand::RemoveClip { .. },
                kerframe_core::EditCommand::OverwriteClip { .. }
            ])
    ));
    Ok(())
}

#[test]
fn clip_compatibility_checks_media_kinds_and_text() -> Result<(), Box<dyn std::error::Error>> {
    let compat_project = compatibility_project();
    let video_clip = Clip::new_media(
        ClipId::from("video-clip"),
        AssetId::from("video"),
        0,
        0,
        1_000_000,
    );
    let audio_clip = Clip::new_media(
        ClipId::from("audio-clip"),
        AssetId::from("audio"),
        0,
        0,
        1_000_000,
    );
    let image_clip = Clip::new_media(
        ClipId::from("image-clip"),
        AssetId::from("image"),
        0,
        0,
        1_000_000,
    );
    let text_clip = Clip::new_text(
        ClipId::from("text-clip"),
        TextClipData::plain("text"),
        0,
        1_000_000,
    );
    assert!(clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::OverlayText
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::OverlayText
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::Audio
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &audio_clip,
        TrackKind::Audio
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &audio_clip,
        TrackKind::Video
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::Audio
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::OverlayText
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::Audio
    ));
    Ok(())
}

#[test]
fn link_badge_requires_at_least_two_group_members() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut single = text_clip("single", 0, 1_000_000);
    Arc::make_mut(&mut single).link_group = Some("orphan".into());
    project.push_track(Track {
        clips: vec![Arc::clone(&single)],
        ..Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1")
    });
    assert!(!clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
    let mut paired = (*single).clone();
    paired.id = ClipId::from("pair");
    let mut second = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "t2");
    second.push_clip(paired);
    project.push_track(second);
    assert!(clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
    Ok(())
}

#[test]
fn move_to_new_track_requires_dragging_beyond_top_or_bottom_edge()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        Vec::new(),
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let press = point_at(bounds, 120.0, 50.0);
    move_press(&program, &mut state, bounds, press).ok_or("press")?;
    let above = point_at(bounds, 130.0, 5.0);
    move_move(&program, &mut state, bounds, above).ok_or("top move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.validity, move_drag::ClipMoveValidity::NewTrack);
    assert_eq!(candidate.new_track_kind, Some(TrackKind::OverlayText));
    let (message, _) = move_release(&program, &mut state, bounds, above).ok_or("release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveToNewTrack {
            kind: TrackKind::OverlayText,
            ..
        })
    ));
    Ok(())
}

#[test]
fn move_overlay_draws_overwrite_hatch_and_new_track_ghost() -> Result<(), Box<dyn std::error::Error>>
{
    use iced::advanced::renderer::Headless;
    let tokens = tokens_for_timeline()?;
    let mut project = move_project();
    Arc::make_mut(&mut project.timeline.tracks[0])
        .clips
        .push(text_clip("b", 7_000_000, 1_000_000));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let size = Size::new(1000.0, 300.0);
    let renderer = pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(14.0),
        Some("tiny-skia"),
    ))
    .ok_or("renderer")?;
    let clip = &project.timeline.tracks[0].clips[0];
    let drag = ClipDrag {
        base_revision: 1,
        base_identity: 1,
        edit: None,
        duplicate: false,
        independent: false,
        group_ids: BTreeSet::new(),
        clip_id: clip.id.clone(),
        source_track_id: TrackId::from("t1"),
        source_track_index: 0,
        source_track_kind: TrackKind::OverlayText,
        source_start: clip.timeline_start,
        duration: clip.duration,
        grab_offset_us: 0,
        press_x: 0.0,
        press_y: 0.0,
        clip_is_text: true,
        last_position: Point::ORIGIN,
        candidate: None,
    };
    let overwrite = ClipMoveCandidate {
        target_track_index: Some(0),
        target_track_id: Some(TrackId::from("t1")),
        new_track_kind: None,
        timeline_start: 7_000_000,
        snap: None,
        validity: move_drag::ClipMoveValidity::Overwrite,
    };
    let mut frame = canvas::Frame::new(&renderer, size);
    draw_move_overlay(
        &mut frame,
        size,
        &viewport,
        &tokens,
        &project,
        &drag,
        &overwrite,
        &BTreeSet::new(),
    );
    let _ = frame.into_geometry();

    let new_track = ClipMoveCandidate {
        target_track_index: None,
        target_track_id: None,
        new_track_kind: Some(TrackKind::OverlayText),
        timeline_start: 1_000_000,
        snap: None,
        validity: move_drag::ClipMoveValidity::NewTrack,
    };
    let mut frame = canvas::Frame::new(&renderer, size);
    draw_move_overlay(
        &mut frame,
        size,
        &viewport,
        &tokens,
        &project,
        &drag,
        &new_track,
        &BTreeSet::new(),
    );
    let _ = frame.into_geometry();
    Ok(())
}

#[test]
fn ghost_colors_and_snap_guide_use_theme_tokens() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let (fill, border) = move_drag::ghost_colors(&tokens, true, TrackKind::OverlayText, true);
    assert_eq!(border, tokens.nle.selection_ring.to_iced());
    assert_eq!(fill, tokens.nle.clip_text_bg.to_iced().scale_alpha(0.55));
    let (fill, border) = move_drag::ghost_colors(&tokens, false, TrackKind::Audio, false);
    assert_eq!(border, tokens.ui.danger.to_iced());
    assert_eq!(fill, tokens.ui.danger.to_iced().scale_alpha(0.18));
    let (fill, border) = move_drag::ghost_colors(&tokens, false, TrackKind::Video, true);
    assert_eq!(border, tokens.nle.selection_ring.to_iced());
    assert_eq!(fill, tokens.nle.clip_video_bg.to_iced().scale_alpha(0.55));
    assert_ne!(tokens.nle.snap_guide, tokens.nle.playhead);
    Ok(())
}

#[test]
fn timeline_program_publishes_layout_bounds_once_from_redraw_events()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{TimelineMessage, TimelineProgram, TimelineState, TimelineViewport};
    use kerframe_design::theme::{ThemeOverrides, ThemeRegistry};
    #[derive(Debug, PartialEq)]
    struct BoundsMessage(u32, u32);
    impl TimelineMessage for BoundsMessage {
        fn timeline_bounds_changed(width: f32, height: f32) -> Option<Self> {
            Some(Self(width.to_bits(), height.to_bits()))
        }
    }
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let snapshot = Arc::new(ProjectSnapshot::new(
        1,
        Project::new(CanvasSettings::default()),
    ));
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let mut state = TimelineState::default();
    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 800.0,
        height: 300.0,
    };
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    let action = <TimelineProgram<'_> as canvas::Program<BoundsMessage>>::update(
        &program,
        &mut state,
        &redraw,
        bounds,
        iced::mouse::Cursor::Unavailable,
    )
    .ok_or("first redraw publishes bounds")?;
    let (message, _, _) = action.into_inner();
    assert_eq!(
        message,
        Some(BoundsMessage(800.0_f32.to_bits(), 300.0_f32.to_bits()))
    );
    assert!(
        <TimelineProgram<'_> as canvas::Program<BoundsMessage>>::update(
            &program,
            &mut state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none(),
        "paused redraw with unchanged bounds does not self-schedule"
    );
    let resized = Rectangle {
        width: 900.0,
        ..bounds
    };
    state.scrubbing = true;
    state.pending_cursor = Some(Point::new(200.0, 100.0));
    let widget = TimelineWidget::<BoundsMessage>::new(program);
    let mut messages = Vec::new();
    let mut shell = Shell::new(&mut messages);
    for _ in 0..2 {
        widget.update_input(
            &mut state,
            &redraw,
            resized,
            iced::mouse::Cursor::Unavailable,
            &mut shell,
        );
        assert!(!shell.is_event_captured());
    }
    assert_eq!(
        messages,
        vec![BoundsMessage(900f32.to_bits(), 300f32.to_bits())]
    );
    Ok(())
}

#[test]
fn alt_drag_multiselect_marks_candidate_invalid_when_any_copy_target_is_locked()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let mut project = move_project();
    let mut t2 = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2");
    t2.push_clip(Clip::new_text(
        ClipId::from("b"),
        TextClipData::plain("b"),
        2_000_000,
        1_000_000,
    ));
    project.timeline.tracks[1] = Arc::new(t2);
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let mut locked = BTreeSet::new();
    locked.insert(TrackId::from("t2"));
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    )
    .with_selection(&BTreeSet::from([ClipId::from("a"), ClipId::from("b")]));
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let press_point = point_at(bounds, 120.0, 50.0);
    let target_point = point_at(bounds, 400.0, 50.0);
    let _ = test_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::ALT,
        )),
        bounds,
        iced::mouse::Cursor::Available(press_point),
    );
    let (message, _) = move_press(&program, &mut state, bounds, press_point).ok_or("alt press")?;
    assert_eq!(message, None);
    let (message, _) =
        move_move(&program, &mut state, bounds, target_point).ok_or("alt invalid multi drag")?;
    assert_eq!(message, None);
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(
        candidate.validity,
        move_drag::ClipMoveValidity::Locked,
        "ghost preview must be invalid when a selected copy targets a locked track"
    );
    assert!(!candidate.is_valid());
    let (message, _) =
        move_release(&program, &mut state, bounds, target_point).ok_or("alt invalid release")?;
    assert_eq!(message, None);
    assert!(state.clip_drag.is_none());
    assert!(
        program
            .preview_controller
            .as_ref()
            .is_some_and(|controller| controller.active_edit().is_none())
    );
    Ok(())
}

#[test]
fn tracks_only_mode_and_scrolled_viewport_clip_hit_testing()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::new(Transport::new(None, None, 2_000_000)),
    );
    let program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_preview_controller(controller)
    .with_mode(TimelineMode::TracksOnly);
    let bounds = Rectangle {
        x: 40.0,
        y: 0.0,
        width: 1000.0,
        height: 180.0,
    };
    let layout = TimelineGeometry::new(&program.viewport_for_bounds(bounds), tokens.ui_scale);
    assert_eq!(layout.ruler_height, 0.0);
    assert_eq!(layout.track_top(0), 0.0);
    assert_eq!(
        clipped_bounds(
            bounds,
            &Rectangle {
                y: 100.0,
                height: 60.0,
                ..bounds
            }
        ),
        Some(Rectangle {
            x: 40.0,
            y: 100.0,
            width: 1000.0,
            height: 60.0
        })
    );

    let widget = TimelineWidget::<TestAction>::new(program);
    let viewport = Rectangle {
        x: 40.0,
        y: 100.0,
        width: 1000.0,
        height: 60.0,
    };
    let mut state = TimelineState::default();
    let mut messages = Vec::new();
    let press = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    // Click at content y=10 (empty part of track0) lies above the visible clip [100,160)
    // and must be ignored even though it is inside the scrolled content bounds.
    let hidden_point = Point::new(840.0, 10.0);
    let mut shell = Shell::new(&mut messages);
    widget.update_input_clipped(
        &mut state,
        &press,
        bounds,
        clipped_bounds(bounds, &viewport).unwrap(),
        iced::mouse::Cursor::Available(hidden_point),
        &mut shell,
    );
    assert!(!state.scrubbing);
    assert!(messages.is_empty());

    // The same click inside the visible slice hits the track surface and starts marquee.
    let visible_point = Point::new(840.0, 105.0);
    let mut shell = Shell::new(&mut messages);
    widget.update_input_clipped(
        &mut state,
        &press,
        bounds,
        clipped_bounds(bounds, &viewport).unwrap(),
        iced::mouse::Cursor::Available(visible_point),
        &mut shell,
    );
    assert!(state.marquee.is_some());
    assert!(shell.is_event_captured());
    let outside = Point::new(840., -5.);
    widget.update_input_clipped(
        &mut state,
        &canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position: outside }),
        bounds,
        viewport,
        iced::mouse::Cursor::Unavailable,
        &mut shell,
    );
    assert_eq!(state.pending_cursor, Some(Point::new(840., 95.)));
    Ok(())
}

#[test]
fn ruler_and_tracks_modes_share_horizontal_mapping_for_equal_widths()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let root = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let bounds = Rectangle {
        x: 206.0,
        y: 22.0,
        width: 800.0,
        height: 56.0,
    };
    let ruler = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &root,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_mode(TimelineMode::RulerOnly);
    let tracks = TimelineProgram::new(
        snapshot,
        tokens,
        &root,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    )
    .with_mode(TimelineMode::TracksOnly);
    let ruler_view = ruler.viewport_for_bounds(bounds);
    let tracks_view = tracks.viewport_for_bounds(bounds);
    assert_eq!(ruler_view.width, tracks_view.width);
    assert_eq!(
        ruler_view.time_to_x(4_628_000),
        tracks_view.time_to_x(4_628_000)
    );
    assert!(ruler_view.ruler_height > 0.0);
    assert_eq!(tracks_view.ruler_height, 0.0);
    Ok(())
}
#[test]
fn session_track_heights_support_more_than_32_tracks_and_guard_index_queries()
-> Result<(), Box<dyn std::error::Error>> {
    let heights: Vec<f32> = (0..40)
        .map(|index| 36.0 + (index % 5) as f32 * 12.0)
        .collect();
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?.with_track_heights(heights.clone());
    assert_eq!(viewport.track_heights.len(), 40);
    let empty_project = Project::new(CanvasSettings::default());
    let mut snap_on = viewport.clone();
    snap_on.track_heights.arrange(&empty_project, true);
    let mut snap_off = viewport.clone();
    snap_off.track_heights.arrange(&empty_project, false);
    assert_eq!(
        snap_on.track_heights.cache_key(),
        snap_off.track_heights.cache_key(),
        "snap toggling must not invalidate the GPU track layout frame"
    );
    let geometry = TrackLayout::new(&viewport, 1.0);
    assert_eq!(geometry.track_height_at(39), heights[39]);
    let expected_top: f32 = 22.0 + heights[..39].iter().sum::<f32>();
    assert!((geometry.track_top(39) - expected_top).abs() < 0.01);
    let middle = expected_top + heights[39] * 0.5;
    assert_eq!(geometry.track_index_at_y(middle), 39);
    // Unaccounted space after the explicit heights uses arithmetic with the default height.
    let tail_y = geometry.track_top(40) + 56.0 * 2.5;
    assert_eq!(geometry.track_index_at_y(tail_y), 42);
    // Invalid coordinates never loop or panic.
    assert_eq!(geometry.track_index_at_y(f32::NAN), 0);
    assert_eq!(geometry.track_index_at_y(f32::INFINITY), 0);
    assert_eq!(geometry.track_index_at_y(f32::NEG_INFINITY), 0);
    assert_eq!(geometry.track_index_at_y(-1.0), 0);
    // Invalid and non-positive explicit dimensions fall back safely instead of looping.
    let bad = TimelineViewport::new(0, 10_000_000, 800.0)?.with_track_heights(vec![
        0.0,
        f32::NAN,
        f32::INFINITY,
        -4.0,
    ]);
    let bad_geometry = TrackLayout::new(&bad, 1.0);
    assert_eq!(bad_geometry.track_height_at(0), DEFAULT_TRACK_HEIGHT);
    assert_eq!(bad_geometry.track_height_at(1), DEFAULT_TRACK_HEIGHT);
    assert_eq!(bad_geometry.track_height_at(2), DEFAULT_TRACK_HEIGHT);
    assert_eq!(bad_geometry.track_height_at(3), DEFAULT_TRACK_HEIGHT);
    assert_eq!(bad_geometry.track_index_at_y(22.0 + 56.0 * 3.5), 3);
    Ok(())
}
#[test]
fn narrow_clip_fade_hit_zones_leave_both_edges_and_trim_accessible_and_locked_has_none()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.push_track(text_track("t1", &[("narrow", 1_000_000, 50_000)]));
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let cache = canvas::Cache::new();
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    };
    let a = viewport.time_to_x(1_000_000);
    let b = viewport.time_to_x(1_050_000);
    assert!((b - a - 5.0).abs() < 0.01, "narrow clip is 5px wide");
    let snapshot = Arc::new(ProjectSnapshot::new(1, project.clone()));
    let program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let left_fade = program
        .handle_at(bounds, Point::new(a + 0.4, 28.0))
        .ok_or("left fade handle")?;
    assert!(matches!(
        left_fade,
        handles::Handle::Fade(_, handles::FadeKind::VideoIn)
    ));
    let right_fade = program
        .handle_at(bounds, Point::new(b - 0.4, 28.0))
        .ok_or("right fade handle")?;
    assert!(matches!(
        right_fade,
        handles::Handle::Fade(_, handles::FadeKind::VideoOut)
    ));
    let left_trim = program
        .handle_at(bounds, Point::new(a + 0.4, 50.0))
        .ok_or("left trim handle below fade band")?;
    assert!(matches!(
        left_trim,
        handles::Handle::Trim(_, kerframe_core::TrimEdge::Start)
    ));
    let right_trim = program
        .handle_at(bounds, Point::new(b - 0.4, 50.0))
        .ok_or("right trim handle below fade band")?;
    assert!(matches!(
        right_trim,
        handles::Handle::Trim(_, kerframe_core::TrimEdge::End)
    ));
    // Locked tracks expose no fade/trim handles.
    let mut locked = project;
    Arc::make_mut(&mut locked.timeline.tracks[0]).locked = true;
    let locked_snapshot = Arc::new(ProjectSnapshot::new(2, locked));
    let locked_program = TimelineProgram::new(
        locked_snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(
        locked_program
            .handle_at(bounds, Point::new(a + 0.4, 28.0))
            .is_none()
    );
    assert!(
        locked_program
            .handle_at(bounds, Point::new(a + 0.4, 50.0))
            .is_none()
    );
    Ok(())
}
