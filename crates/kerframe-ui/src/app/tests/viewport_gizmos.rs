//! Session-only viewport flags, fit control, gizmo coalescing/commit/cancel,
//! keyframed transform updates and locked/source guards.

use super::*;
use crate::panes::viewport::overlay::find_gizmo_target;

use crate::panes::viewport::overlay::{
    GizmoEdit, GizmoEditValue, OverlayState, PlayerOverlayProgram, SafeZoneMode, fit_control_target,
};
use iced::widget::shader;
use kerframe_core::{
    Animated, Clip, ClipId, FitMode, Interpolation, Keyframe, Rational, TextClipData, TrackId,
    TrackKind, Vec2,
};
use kerframe_session::playback::preview_control::InteractiveEditKind;
use std::sync::Arc;

fn gizmo_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.push_clip(Clip::new_text(
        ClipId::from("clip"),
        TextClipData::plain("clip"),
        0,
        10_000_000,
    ));
    project.push_track(track);
    project
}

fn build_overlay_program(app: &App) -> PlayerOverlayProgram<Message> {
    let transport_playhead = Arc::clone(&app.transport);
    let transport_playing = Arc::clone(&app.transport);
    let on_commit: Arc<dyn Fn(GizmoEdit) -> Message + Send + Sync> =
        Arc::new(|edit| Message::CommitGizmoEdit(Box::new(edit)));
    PlayerOverlayProgram::new(
        app.tokens.clone(),
        app.snapshot(),
        Arc::clone(&app.preview_controller),
        Arc::new(move || transport_playhead.playhead_us()),
        Arc::new(move || transport_playing.is_playing()),
        on_commit,
    )
    .with_selection(&app.selected_clips)
    .with_display(app.viewport_display_options())
    .with_scale_factor(app.window_scale_factor)
    .with_primitive_id(app.overlay_primitive_id)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "test helper reads events via the shader Program API"
)]
fn update_overlay(
    program: &PlayerOverlayProgram<Message>,
    state: &mut OverlayState,
    event: iced::Event,
    bounds: Rectangle,
    cursor: mouse::Cursor,
) -> Option<(Option<Message>, iced::event::Status)> {
    let action = <PlayerOverlayProgram<Message> as shader::Program<Message>>::update(
        program, state, &event, bounds, cursor,
    )?;
    let (message, _, status) = action.into_inner();
    Some((message, status))
}

fn key_event(key: iced::keyboard::Key) -> iced::Event {
    iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
        location: iced::keyboard::Location::Standard,
        modifiers: iced::keyboard::Modifiers::NONE,
        text: None,
        repeat: false,
    })
}

#[test]
fn viewport_display_flags_are_session_only_and_never_busy_interactive_edit()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    let _ = app.update(Message::SetSafeZoneMode(SafeZoneMode::VerticalShorts9x16));
    let _ = app.update(Message::ToggleBypassAllFx);
    assert!(app.bypass_all_fx());
    assert_eq!(app.safe_zone_mode(), SafeZoneMode::VerticalShorts9x16);
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert!(app.active_interactive_edit().is_none());
    let request = app.preview_request();
    assert!(request.bypass_all_fx);
    assert!(request.preview_override.is_none());

    let _ = app.update(Message::ToggleBypassAllFx);
    assert!(!app.bypass_all_fx());
    let _ = app.update(Message::SetSafeZoneMode(SafeZoneMode::Off));
    assert_eq!(app.safe_zone_mode(), SafeZoneMode::Off);
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert!(app.active_interactive_edit().is_none());
    Ok(())
}

#[test]
fn fit_control_commits_one_transaction_and_respects_locked_and_source_guards()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    let _ = app.update(Message::SetClipFit(FitMode::Cover));
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&clip_id)
            .expect("clip")
            .2
            .transform
            .fit,
        FitMode::Cover
    );
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    let _ = app.update(Message::Undo);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&clip_id)
            .expect("clip")
            .2
            .transform
            .fit,
        FitMode::Contain
    );

    app.set_track_locked(TrackId::from("t1"), true);
    app.selected_clips.insert(clip_id.clone());
    app.selection_anchor = Some(clip_id.clone());
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    assert!(!app.set_clip_fit(FitMode::Cover));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    let snapshot = app.snapshot();
    assert!(
        fit_control_target(
            snapshot.project(),
            &app.selected_clips,
            Some(&clip_id),
            false
        )
        .is_none(),
        "locked track disables the fit control"
    );
    assert!(
        fit_control_target(
            snapshot.project(),
            &app.selected_clips,
            Some(&clip_id),
            true
        )
        .is_none(),
        "Source mode disables the fit control"
    );
    Ok(())
}

#[test]
fn gizmo_drag_coalesces_cursor_moves_and_commits_once() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let draw_redraw =
        iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()));
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let press = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("gizmo press captured");
    assert_eq!(press.0, None);
    assert_eq!(press.1, iced::event::Status::Captured);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::Gizmo)
    );
    for step in 1..=50 {
        let point = Point::new(320.0 + step as f32, 180.0);
        let moved = update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
            bounds,
            mouse::Cursor::Available(point),
        )
        .expect("drag move captured");
        assert_eq!(moved.0, None, "CursorMoved must publish no messages");
        assert_eq!(moved.1, iced::event::Status::Captured);
    }
    assert!(
        app.preview_controller.preview_override().is_none(),
        "PreviewOverride is published once per RedrawRequested"
    );
    let _ = update_overlay(
        &program,
        &mut state,
        draw_redraw,
        bounds,
        mouse::Cursor::Unavailable,
    );
    let override_value = app
        .preview_controller
        .preview_override()
        .expect("published preview override");
    let position = override_value.position.expect("position override");
    assert!(
        (position.x - 0.15625).abs() < 1e-4,
        "50 screen px at 10x scale = 5 canvas px = 0.15625 normalized x, got {position:?}"
    );
    assert!(override_value.crop.is_some());
    let release = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(Point::new(370.0, 180.0)),
    )
    .expect("release captured");
    assert_eq!(release.1, iced::event::Status::Captured);
    let message = release.0.expect("MouseUp publishes one commit message");
    assert!(matches!(message, Message::CommitGizmoEdit(_)));
    assert!(app.active_interactive_edit().is_none());
    assert!(app.preview_controller.preview_override().is_none());
    let _ = app.update(message);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let moved = snapshot.project().find_clip(&clip_id).unwrap().2;
    assert!(
        matches!(moved.transform.position, Animated::Static(value) if (value.x - 0.15625).abs() < 1e-4)
    );
    let _ = app.update(Message::Undo);
    let snapshot = app.snapshot();
    let restored = snapshot.project().find_clip(&clip_id).unwrap().2;
    assert!(matches!(restored.transform.position, Animated::Static(value) if value == Vec2::ZERO));
    Ok(())
}

#[test]
fn gizmo_drag_escape_cancels_and_release_after_escape_is_ignored()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id)));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let draw_redraw =
        iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()));
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("second press");
    let point = Point::new(360.0, 190.0);
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
        bounds,
        mouse::Cursor::Available(point),
    )
    .expect("second move");
    let _ = update_overlay(
        &program,
        &mut state,
        draw_redraw,
        bounds,
        mouse::Cursor::Unavailable,
    );
    assert!(app.preview_controller.preview_override().is_some());
    let escape = update_overlay(
        &program,
        &mut state,
        key_event(iced::keyboard::Key::Named(
            iced::keyboard::key::Named::Escape,
        )),
        bounds,
        mouse::Cursor::Unavailable,
    )
    .expect("escape captured");
    assert_eq!(escape.0, None);
    assert_eq!(escape.1, iced::event::Status::Captured);
    assert!(app.active_interactive_edit().is_none());
    assert!(app.preview_controller.preview_override().is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    let release_after_escape = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(point),
    );
    assert!(release_after_escape.is_none());
    assert_eq!(app.snapshot().revision(), revision);
    Ok(())
}

#[test]
fn gizmo_commit_updates_or_adds_keyframes_without_destroying_animation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = track.clip_mut(0).expect("clip");
        clip.transform.position = Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::ZERO, Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(1.0, 0.0), Interpolation::EaseIn),
        ]);
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let snapshot = app.snapshot();
    let new_value = Vec2::new(0.3, 0.2);
    let edit = GizmoEdit {
        snapshot_id: snapshot.identity(),
        revision: snapshot.revision(),
        clip_id: clip_id.clone(),
        local_time_us: 500_000,
        value: GizmoEditValue::Position(new_value),
    };
    let _ = app.update(Message::CommitGizmoEdit(Box::new(edit)));
    assert_eq!(app.snapshot().revision(), 1);
    {
        let snapshot = app.snapshot();
        let clip = snapshot.project().find_clip(&clip_id).unwrap().2;
        let Animated::Keyframed(keyframes) = &clip.transform.position else {
            panic!("expected keyframed position");
        };
        assert_eq!(keyframes.len(), 3);
        assert_eq!(keyframes[0].time_us, 0);
        assert_eq!(keyframes[1].time_us, 500_000);
        assert_eq!(keyframes[1].value, new_value);
        assert_eq!(keyframes[1].interpolation, Interpolation::Linear);
        assert_eq!(keyframes[2].time_us, 1_000_000);
        assert_eq!(keyframes[2].value, Vec2::new(1.0, 0.0));
        assert_eq!(keyframes[2].interpolation, Interpolation::EaseIn);
    }
    let _ = app.update(Message::Undo);
    assert!(matches!(
        app.snapshot()
            .project()
            .find_clip(&clip_id)
            .unwrap()
            .2
            .transform
            .position,
        Animated::Keyframed(ref keyframes) if keyframes.len() == 2
    ));

    // Updating an existing keyframe preserves its interpolation and all other keys.
    let snapshot = app.snapshot();
    let updated = Vec2::new(1.0, 0.5);
    let edit = GizmoEdit {
        snapshot_id: snapshot.identity(),
        revision: snapshot.revision(),
        clip_id: clip_id.clone(),
        local_time_us: 1_000_000,
        value: GizmoEditValue::Position(updated),
    };
    let _ = app.update(Message::CommitGizmoEdit(Box::new(edit)));
    {
        let snapshot = app.snapshot();
        let clip = snapshot.project().find_clip(&clip_id).unwrap().2;
        let Animated::Keyframed(keyframes) = &clip.transform.position else {
            panic!("expected keyframed position");
        };
        assert_eq!(keyframes.len(), 2);
        assert_eq!(keyframes[1].value, updated);
        assert_eq!(keyframes[1].interpolation, Interpolation::EaseIn);
        assert_eq!(keyframes[0].value, Vec2::ZERO);
    }
    assert_eq!(app.engine.undo_depth(), 1);
    let _ = app.update(Message::Undo);
    let snapshot = app.snapshot();
    let clip = snapshot.project().find_clip(&clip_id).unwrap().2;
    let Animated::Keyframed(keyframes) = &clip.transform.position else {
        panic!("expected keyframed position");
    };
    assert_eq!(keyframes[1].value, Vec2::new(1.0, 0.0));
    Ok(())
}

#[test]
fn gizmo_guards_locked_track_and_source_mode() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    Arc::make_mut(&mut project.timeline.tracks[0]).locked = true;
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    app.selected_clips.insert(clip_id.clone());
    app.selection_anchor = Some(clip_id.clone());
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    assert!(
        update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(center),
        )
        .is_none(),
        "locked track must not start a gizmo drag"
    );
    assert!(app.active_interactive_edit().is_none());
    let primitive = <PlayerOverlayProgram<Message> as shader::Program<Message>>::draw(
        &program,
        &state,
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert_eq!(
        primitive.instances().len(),
        4,
        "locked track shows only a passive frame without handles"
    );

    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    app.selected_clips.insert(clip_id.clone());
    app.selection_anchor = Some(clip_id);
    let source_program = build_overlay_program(&app).with_source_active(true);
    assert!(
        update_overlay(
            &source_program,
            &mut state,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(center),
        )
        .is_none(),
        "Source mode gizmos must not capture the mouse"
    );
    let primitive = <PlayerOverlayProgram<Message> as shader::Program<Message>>::draw(
        &source_program,
        &state,
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(primitive.instances().is_empty());
    Ok(())
}

#[test]
fn gizmo_click_without_drag_does_not_snap_or_commit() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = track.clip_mut(0).expect("clip");
        clip.transform.position = Animated::Static(Vec2::new(0.02, 0.0));
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    let revision = app.snapshot().revision();
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let press = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("press captured");
    assert_eq!(press.0, None);
    let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()));
    let _ = update_overlay(
        &program,
        &mut state,
        redraw,
        bounds,
        mouse::Cursor::Unavailable,
    );
    assert!(
        app.preview_controller.preview_override().is_none(),
        "a click without movement must not publish an override/snap"
    );
    let release = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("release captured");
    assert_eq!(release.0, None, "no transaction message on a plain click");
    assert_eq!(app.snapshot().revision(), revision);
    let snapshot = app.snapshot();
    let clip = snapshot.project().find_clip(&clip_id).unwrap().2;
    assert!(matches!(
        clip.transform.position,
        Animated::Static(value) if value == Vec2::new(0.02, 0.0)
    ));
    Ok(())
}

#[test]
fn overlay_hover_is_coalesced_to_redraw_and_ignores_outside_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = track.clip_mut(0).expect("clip");
        clip.transform.scale = Animated::Static(0.5);
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id)));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    // scale 0.5 -> TL corner at canvas (16,9) -> screen (160,90).
    let corner = Point::new(160.0, 90.0);
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let moved = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::CursorMoved { position: corner }),
        bounds,
        mouse::Cursor::Available(corner),
    )
    .expect("cursor move schedules redraw");
    assert_eq!(moved.0, None);
    assert_eq!(
        <PlayerOverlayProgram<Message> as shader::Program<Message>>::mouse_interaction(
            &program,
            &state,
            bounds,
            mouse::Cursor::Available(corner),
        ),
        mouse::Interaction::None,
        "hover must not be computed synchronously in CursorMoved"
    );
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant())),
        bounds,
        mouse::Cursor::Unavailable,
    );
    assert_ne!(
        <PlayerOverlayProgram<Message> as shader::Program<Message>>::mouse_interaction(
            &program,
            &state,
            bounds,
            mouse::Cursor::Available(corner),
        ),
        mouse::Interaction::None,
        "hover handle is resolved on RedrawRequested"
    );
    let outside = Point::new(900.0, 500.0);
    let moved = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::CursorMoved { position: outside }),
        bounds,
        mouse::Cursor::Available(outside),
    );
    assert_eq!(moved.and_then(|action| action.0), None);
    assert_eq!(
        <PlayerOverlayProgram<Message> as shader::Program<Message>>::mouse_interaction(
            &program,
            &state,
            bounds,
            mouse::Cursor::Available(outside),
        ),
        mouse::Interaction::None
    );
    Ok(())
}

#[test]
fn overlay_playing_guard_and_stale_cleanup_preserve_safe_zones_and_events()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id)));
    let _ = app.update(Message::SetSafeZoneMode(SafeZoneMode::Broadcast16x9));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    assert!(
        update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(center),
        )
        .is_none(),
        "gizmo press during playback must not create a drag"
    );
    assert!(app.active_interactive_edit().is_none());

    let _ = app.update(Message::ShuttleStop);
    let program = build_overlay_program(&app);
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("paused press starts drag");
    assert!(app.active_interactive_edit().is_some());
    let point = Point::new(400.0, 200.0);
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
        bounds,
        mouse::Cursor::Available(point),
    )
    .expect("drag move captured");
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant())),
        bounds,
        mouse::Cursor::Unavailable,
    );
    assert!(app.preview_controller.preview_override().is_some());
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    assert!(app.active_interactive_edit().is_none());
    assert!(app.preview_controller.preview_override().is_none());
    let stale_event = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(10.0, 10.0),
        }),
        bounds,
        mouse::Cursor::Available(Point::new(10.0, 10.0)),
    );
    assert!(
        stale_event.is_none(),
        "stale cleanup must not capture unrelated events"
    );
    let primitive = <PlayerOverlayProgram<Message> as shader::Program<Message>>::draw(
        &program,
        &state,
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(
        primitive.instances().len() >= 10,
        "safe zones stay visible while a stale drag is cleaned up"
    );
    let _ = app.update(Message::ShuttleStop);
    let program_again = build_overlay_program(&app);
    let primitive_again = <PlayerOverlayProgram<Message> as shader::Program<Message>>::draw(
        &program_again,
        &OverlayState::default(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert_eq!(
        primitive.id(),
        primitive_again.id(),
        "primitive id is stable across view rebuilds"
    );
    Ok(())
}

#[test]
fn gizmo_rotation_accumulates_beyond_half_turn_incrementally()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    // Full-canvas text clip: the outward rotate handle flips 22 px inward from the top edge.
    let rotate_start = Point::new(320.0, 22.0);
    let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()));
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let press = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(rotate_start),
    )
    .expect("rotate press captured");
    assert_eq!(press.1, iced::event::Status::Captured);
    // Four 90° steps around the center (320, 180): right, bottom, left, back to top.
    for point in [
        Point::new(478.0, 180.0),
        Point::new(320.0, 338.0),
        Point::new(162.0, 180.0),
        rotate_start,
    ] {
        let _ = update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
            bounds,
            mouse::Cursor::Available(point),
        );
        let _ = update_overlay(
            &program,
            &mut state,
            redraw.clone(),
            bounds,
            mouse::Cursor::Unavailable,
        );
    }
    let release = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(rotate_start),
    )
    .expect("rotate release captured");
    let message = release.0.expect("full rotation commits one edit");
    assert!(matches!(message, Message::CommitGizmoEdit(_)));
    let _ = app.update(message);
    let snapshot = app.snapshot();
    let clip = snapshot.project().find_clip(&clip_id).expect("clip").2;
    assert!(
        matches!(clip.transform.rotation, Animated::Static(value) if (value - 360.0).abs() < 0.5),
        "full turn should accumulate to 360°, got {:?}",
        clip.transform.rotation
    );
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn gizmo_rotation_ignores_cursor_passing_through_anchor() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let rotate_start = Point::new(320.0, 22.0);
    let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()));
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(rotate_start),
    )
    .expect("rotate press captured");
    // Top (-90°) -> left (+180°, -90° delta) -> exact anchor -> leave towards left again.
    let anchor = Point::new(320.0, 180.0);
    for point in [Point::new(162.0, 180.0), anchor, Point::new(162.0, 180.0)] {
        let _ = update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
            bounds,
            mouse::Cursor::Available(point),
        );
        let _ = update_overlay(
            &program,
            &mut state,
            redraw.clone(),
            bounds,
            mouse::Cursor::Unavailable,
        );
    }
    let release = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(Point::new(162.0, 180.0)),
    )
    .expect("rotate release captured");
    let _ = app.update(release.0.expect("commit"));
    let snapshot = app.snapshot();
    let clip = snapshot.project().find_clip(&clip_id).expect("clip").2;
    assert!(
        matches!(clip.transform.rotation, Animated::Static(value) if (value + 90.0).abs() < 1.0),
        "cursor at anchor must not inject a false turn, got {:?}",
        clip.transform.rotation
    );
    Ok(())
}

#[test]
fn gizmo_playhead_and_keyframes_are_frame_quantized() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = track.clip_mut(0).expect("clip");
        clip.transform.position = Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::ZERO, Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(1.0, 0.0), Interpolation::Linear),
        ]);
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id.clone())));
    // 50_001 us lies inside 30 FPS frame 1, whose canonical boundary is 33_333 us.
    let target = find_gizmo_target(
        app.snapshot().project(),
        &BTreeSet::from([clip_id.clone()]),
        50_001,
        64.0,
        36.0,
    )
    .expect("target");
    assert_eq!(target.local_time_us, 33_333);
    let snapshot = app.snapshot();
    let edit = GizmoEdit {
        snapshot_id: snapshot.identity(),
        revision: snapshot.revision(),
        clip_id: clip_id.clone(),
        local_time_us: 50_001,
        value: GizmoEditValue::Position(Vec2::new(0.3, 0.2)),
    };
    let _ = app.update(Message::CommitGizmoEdit(Box::new(edit)));
    let snapshot = app.snapshot();
    let clip = snapshot.project().find_clip(&clip_id).expect("clip").2;
    let Animated::Keyframed(keyframes) = &clip.transform.position else {
        panic!("expected keyframed position");
    };
    assert_eq!(keyframes.len(), 3);
    assert_eq!(keyframes[1].time_us, 33_333);
    Ok(())
}

#[test]
fn overlay_unfocused_cancels_drag_without_capturing_event() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = test_app_with_project(gizmo_project())?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id)));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let center = Point::new(320.0, 180.0);
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let _ = update_overlay(
        &program,
        &mut state,
        iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(center),
    )
    .expect("press starts drag");
    assert!(app.active_interactive_edit().is_some());
    let unfocused = update_overlay(
        &program,
        &mut state,
        iced::Event::Window(iced::window::Event::Unfocused),
        bounds,
        mouse::Cursor::Unavailable,
    )
    .expect("redraw requested");
    assert_eq!(
        unfocused.1,
        iced::event::Status::Ignored,
        "Unfocused must reach other widgets"
    );
    assert!(app.active_interactive_edit().is_none());
    assert!(app.preview_controller.preview_override().is_none());
    Ok(())
}

#[test]
fn gizmo_fully_offscreen_clip_has_no_drawn_handles_or_press_capture()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = gizmo_project();
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = track.clip_mut(0).expect("clip");
        clip.transform.scale = Animated::Static(0.5);
        clip.transform.position = Animated::Static(Vec2::new(3.0, 0.0));
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::Select(Some(clip_id)));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 360.0,
    };
    let program = build_overlay_program(&app);
    let mut state = OverlayState::default();
    let edge = Point::new(635.0, 180.0);
    assert!(
        update_overlay(
            &program,
            &mut state,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            bounds,
            mouse::Cursor::Available(edge),
        )
        .is_none(),
        "offscreen clip handles must not intercept clicks"
    );
    assert!(app.active_interactive_edit().is_none());
    let primitive = <PlayerOverlayProgram<Message> as shader::Program<Message>>::draw(
        &program,
        &state,
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(
        primitive.instances().is_empty(),
        "no frame or handles are drawn for a fully offscreen clip"
    );
    Ok(())
}
