use super::*;
use crate::panes::timeline::widget::clipped_bounds;
use iced::advanced::Shell;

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

fn fade_project(in_us: TimeUs, out_us: TimeUs) -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut track = text_track("t1", &[("clip", 1_000_000, 2_000_000)]);
    {
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.video_fade_in_us = in_us;
        clip.video_fade_out_us = out_us;
    }
    project.push_track(track);
    project
}

fn fade_bounds() -> Rectangle {
    Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    }
}

#[test]
fn fade_handles_follow_envelope_ends_across_zoom_and_scroll()
-> Result<(), Box<dyn std::error::Error>> {
    let project = fade_project(500_000, 400_000);
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let in_x = viewport.time_to_x(1_500_000);
    let out_x = viewport.time_to_x(2_600_000);
    assert!(matches!(
        program.handle_at(bounds, Point::new(in_x, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(out_x, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(viewport.time_to_x(1_000_000), 28.0)),
        Some(handles::Handle::Trim(_, kerframe_core::TrimEdge::Start))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(viewport.time_to_x(3_000_000), 28.0)),
        Some(handles::Handle::Trim(_, kerframe_core::TrimEdge::End))
    ));

    // Zoom and scroll shift handle x coordinates together with the envelope ends.
    let zoomed = TimelineViewport::new(1_200_000, 3_000_000, 1_000.0)?;
    let zoomed_program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &zoomed,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(matches!(
        zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(1_500_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(2_600_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));

    // A scrolled-out fade-in handle stays outside the viewport instead of snapping to x=0.
    let scrolled = TimelineViewport::new(1_600_000, 2_600_000, 1_000.0)?;
    let scrolled_program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens,
        &scrolled,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(
        scrolled_program
            .handle_at(bounds, Point::new(0.0, 28.0))
            .is_none()
    );
    Ok(())
}

#[test]
fn coincident_fade_handles_tie_break_by_pointer_side() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let coincident_snapshot = Arc::new(ProjectSnapshot::new(2, fade_project(1_000_000, 1_000_000)));
    let coincident_program = TimelineProgram::new(
        coincident_snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let middle = viewport.time_to_x(2_000_000);
    assert!(matches!(
        coincident_program.handle_at(bounds, Point::new(middle - 1.0, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        coincident_program.handle_at(bounds, Point::new(middle + 1.0, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));
    Ok(())
}

#[test]
fn audio_fade_handles_use_audio_params_not_video_fields() -> Result<(), Box<dyn std::error::Error>>
{
    let mut audio_project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    let mut audio_clip = Clip::new_text(
        ClipId::from("audio-clip"),
        TextClipData::plain("audio"),
        1_000_000,
        2_000_000,
    );
    audio_clip.video_fade_in_us = 100_000;
    audio_clip.video_fade_out_us = 100_000;
    audio_clip.audio.fade_in_us = 300_000;
    audio_clip.audio.fade_out_us = 250_000;
    audio_track.push_clip(audio_clip);
    audio_project.push_track(audio_track);
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let audio_snapshot = Arc::new(ProjectSnapshot::new(3, audio_project));
    let audio_program = TimelineProgram::new(
        audio_snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(matches!(
        audio_program.handle_at(bounds, Point::new(viewport.time_to_x(1_300_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::AudioIn))
    ));
    assert!(matches!(
        audio_program.handle_at(bounds, Point::new(viewport.time_to_x(2_750_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::AudioOut))
    ));
    Ok(())
}
