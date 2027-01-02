use super::*;
use crate::app::tests::test_redraw_instant;
use kerframe_core::{CanvasSettings, Project, ProjectSnapshot};
use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry};
use kerframe_session::PreviewScale;
use kerframe_session::playback::transport::Transport;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

fn update_height(
    program: &HeightHandleProgram,
    state: &mut HeightHandleState,
    event: &canvas::Event,
    bounds: Rectangle,
    point: Option<(f32, f32)>,
) -> Option<Option<Message>> {
    let cursor = point.map_or(mouse::Cursor::Unavailable, |(x, y)| {
        mouse::Cursor::Available(Point::new(x, y))
    });
    <HeightHandleProgram as canvas::Program<Message>>::update(program, state, event, bounds, cursor)
        .map(|action| action.into_inner().0)
}

fn update_gain(
    program: &GainSliderProgram,
    state: &mut GainSliderState,
    event: &canvas::Event,
    bounds: Rectangle,
    x: f32,
    y: f32,
) -> Option<(Option<Message>, iced::event::Status)> {
    let cursor = mouse::Cursor::Available(Point::new(x, y));
    let action = <GainSliderProgram as canvas::Program<Message>>::update(
        program, state, event, bounds, cursor,
    )?;
    let (message, _, status) = action.into_inner();
    Some((message, status))
}

fn height_fixture() -> (
    Rectangle,
    canvas::Event,
    HeightHandleProgram,
    HeightHandleProgram,
) {
    let tokens = ThemeRegistry::builtin()
        .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
        .expect("theme");
    let bounds = Rectangle {
        x: 0.0,
        y: 100.0,
        width: 200.0,
        height: 4.0,
    };
    let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
    let program_a = HeightHandleProgram {
        track_id: TrackId::from("t1"),
        height: 56.0,
        tokens: tokens.clone(),
    };
    let program_b = HeightHandleProgram {
        track_id: TrackId::from("t2"),
        height: 56.0,
        tokens,
    };
    (bounds, press, program_a, program_b)
}

#[test]
fn height_handle_ignores_outside_press_and_drags_independently() {
    let (bounds, press, program_a, program_b) = height_fixture();
    let mut state_a = HeightHandleState::default();
    let mut state_b = HeightHandleState::default();
    assert!(
        update_height(
            &program_a,
            &mut state_a,
            &press,
            bounds,
            Some((20.0, 130.0))
        )
        .is_none()
    );
    assert!(state_a.drag.is_none());
    for (program, state) in [(&program_a, &mut state_a), (&program_b, &mut state_b)] {
        let message =
            update_height(program, state, &press, bounds, Some((20.0, 102.0))).expect("press");
        assert!(message.is_none());
    }
    let motion_a = canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(20.0, 122.0),
    });
    let message = update_height(
        &program_a,
        &mut state_a,
        &motion_a,
        bounds,
        Some((20.0, 122.0)),
    )
    .expect("motion a");
    assert!(message.is_none());
    assert_eq!(state_a.preview, Some(76.0));
    assert_eq!(state_b.preview, Some(56.0));
    let motion_b = canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(20.0, 152.0),
    });
    let message = update_height(
        &program_b,
        &mut state_b,
        &motion_b,
        bounds,
        Some((20.0, 152.0)),
    )
    .expect("motion b");
    assert!(message.is_none());
    assert_eq!(state_b.preview, Some(106.0));
}

#[test]
fn height_handle_release_commits_preview_or_clamps_available_cursor() {
    let (bounds, press, program_a, program_b) = height_fixture();
    let motion_a = canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(20.0, 122.0),
    });
    let motion_b = canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(20.0, 152.0),
    });
    let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
    let mut state_a = HeightHandleState::default();
    let mut state_b = HeightHandleState::default();
    for (program, state) in [(&program_a, &mut state_a), (&program_b, &mut state_b)] {
        let _ = update_height(program, state, &press, bounds, Some((20.0, 102.0)));
    }
    let _ = update_height(
        &program_a,
        &mut state_a,
        &motion_a,
        bounds,
        Some((20.0, 122.0)),
    );
    let _ = update_height(
        &program_b,
        &mut state_b,
        &motion_b,
        bounds,
        Some((20.0, 152.0)),
    );
    let message =
        update_height(&program_a, &mut state_a, &release, bounds, None).expect("release a");
    let Some(Message::SetTrackHeight { track_id, height }) = message else {
        panic!("expected SetTrackHeight for track a");
    };
    assert_eq!(track_id, TrackId::from("t1"));
    assert_eq!(height, 76.0);
    assert!(state_a.drag.is_none());
    assert!(state_a.preview.is_none());
    let message =
        update_height(&program_b, &mut state_b, &release, bounds, None).expect("release b");
    let Some(Message::SetTrackHeight { track_id, height }) = message else {
        panic!("expected SetTrackHeight for track b");
    };
    assert_eq!(track_id, TrackId::from("t2"));
    assert_eq!(height, 106.0);
    let mut state_c = HeightHandleState::default();
    let _ = update_height(
        &program_a,
        &mut state_c,
        &press,
        bounds,
        Some((20.0, 102.0)),
    );
    let _ = update_height(
        &program_a,
        &mut state_c,
        &motion_a,
        bounds,
        Some((20.0, 122.0)),
    );
    let message = update_height(
        &program_a,
        &mut state_c,
        &release,
        bounds,
        Some((20.0, 900.0)),
    )
    .expect("release outside with cursor");
    let Some(Message::SetTrackHeight { height, .. }) = message else {
        panic!("expected clamped SetTrackHeight");
    };
    assert_eq!(height, 180.0);
}

#[test]
fn track_height_handle_drags_locally_and_commits_once_on_release() {
    let tokens = ThemeRegistry::builtin()
        .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
        .expect("theme");
    let program = HeightHandleProgram {
        track_id: TrackId::from("t1"),
        height: 56.0,
        tokens,
    };
    let mut state = HeightHandleState::default();
    let bounds = Rectangle {
        x: 0.0,
        y: 100.0,
        width: 200.0,
        height: 4.0,
    };
    let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
    let action = <HeightHandleProgram as canvas::Program<Message>>::update(
        &program,
        &mut state,
        &press,
        bounds,
        mouse::Cursor::Available(Point::new(20.0, 102.0)),
    )
    .expect("press captured");
    let (message, _, _) = action.into_inner();
    assert!(message.is_none());
    let move_event = canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(20.0, 132.0),
    });
    let action = <HeightHandleProgram as canvas::Program<Message>>::update(
        &program,
        &mut state,
        &move_event,
        bounds,
        mouse::Cursor::Available(Point::new(20.0, 132.0)),
    )
    .expect("move captured");
    let (message, _, _) = action.into_inner();
    assert!(message.is_none(), "drag motion must stay local");
    assert_eq!(state.preview, Some(86.0));
    let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
    let action = <HeightHandleProgram as canvas::Program<Message>>::update(
        &program,
        &mut state,
        &release,
        bounds,
        mouse::Cursor::Available(Point::new(20.0, 132.0)),
    )
    .expect("release captured");
    let (message, _, _) = action.into_inner();
    let Some(Message::SetTrackHeight { track_id, height }) = message else {
        panic!("expected SetTrackHeight, got {message:?}");
    };
    assert_eq!(track_id, TrackId::from("t1"));
    assert!((height - 86.0).abs() < 0.01);
    assert!(state.drag.is_none());
    assert!(state.preview.is_none());
}

#[test]
fn gain_label_rounds_signed_zero_to_zero_db() {
    assert_eq!(gain_db_label(-0.4), "0 dB");
    assert_eq!(gain_db_label(0.4), "0 dB");
    assert_eq!(gain_db_label(-0.0), "0 dB");
    assert_eq!(gain_db_label(-95.5), "-96 dB");
    assert_eq!(gain_db_label(-3.6), "-4 dB");
    assert_eq!(gain_db_label(3.4), "+3 dB");
}

struct GainFixture {
    program: GainSliderProgram,
    bounds: Rectangle,
    previews: Arc<Mutex<Vec<f32>>>,
    cancelled: Arc<AtomicBool>,
}

fn gain_fixture() -> GainFixture {
    let tokens = ThemeRegistry::builtin()
        .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
        .expect("theme");
    let previews = Arc::new(Mutex::new(Vec::new()));
    let previews_for_cb = Arc::clone(&previews);
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_for_cb = Arc::clone(&cancelled);
    let snapshot = Arc::new(ProjectSnapshot::new(
        0,
        Project::new(CanvasSettings::default()),
    ));
    let transport = Arc::new(Transport::new(None, None, 1_000_000));
    let controller = PreviewController::new(Arc::clone(&snapshot), PreviewScale::Full, transport);
    let program = GainSliderProgram {
        track_id: TrackId::from("audio"),
        value: 0.0,
        tokens,
        controller,
        identity: snapshot.identity(),
        revision: snapshot.revision(),
        on_preview: Arc::new(move |_, gain_db| {
            previews_for_cb
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(gain_db);
        }),
        on_cancel: Arc::new(move |_| {
            cancelled_for_cb.store(true, Ordering::Release);
        }),
    };
    GainFixture {
        program,
        bounds: Rectangle {
            x: 10.0,
            y: 10.0,
            width: GAIN_SLIDER_WIDTH,
            height: GAIN_SLIDER_HEIGHT,
        },
        previews,
        cancelled,
    }
}

fn gain_press() -> canvas::Event {
    canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
}

fn gain_move(x: f32, bounds: Rectangle) -> canvas::Event {
    canvas::Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(x, bounds.y + 9.0),
    })
}

fn gain_redraw() -> canvas::Event {
    canvas::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()))
}

fn gain_release() -> canvas::Event {
    canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
}

#[test]
fn gain_slider_drag_previews_once_and_commits_on_release() {
    let fixture = gain_fixture();
    let program = fixture.program;
    let bounds = fixture.bounds;
    let y = bounds.y + 9.0;
    let mut state = GainSliderState::default();
    let (message, status) = update_gain(
        &program,
        &mut state,
        &gain_press(),
        bounds,
        bounds.x + 45.2,
        y,
    )
    .expect("press");
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        program.controller.active_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::TrackGainDrag),
        "gain drag must register an interactive edit to block shortcuts/MCP"
    );
    let (message, status) = update_gain(
        &program,
        &mut state,
        &gain_move(bounds.x + 50.6, bounds),
        bounds,
        bounds.x + 50.6,
        y,
    )
    .expect("move");
    assert_eq!(message, None, "slider motion must not publish App messages");
    assert_eq!(status, iced::event::Status::Captured);
    assert!(
        fixture
            .previews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty(),
        "preview updates are coalesced until the redraw pass"
    );
    let action = update_gain(
        &program,
        &mut state,
        &gain_redraw(),
        bounds,
        bounds.x + 50.6,
        y,
    );
    assert!(action.is_none());
    let previews = fixture
        .previews
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(previews.len(), 1);
    assert!((previews[0] - 12.0).abs() < 0.2, "{previews:?}");
    let (message, status) = update_gain(
        &program,
        &mut state,
        &gain_release(),
        bounds,
        bounds.x + 50.6,
        y,
    )
    .expect("release");
    let Some(Message::CommitTrackGain { track_id, gain_db }) = message else {
        panic!("expected CommitTrackGain, got {message:?}");
    };
    assert_eq!(track_id, TrackId::from("audio"));
    assert!((gain_db - 12.0).abs() < 0.2);
    assert_eq!(status, iced::event::Status::Captured);
    assert!(program.controller.active_edit().is_none());
    assert!(!fixture.cancelled.load(Ordering::Acquire));
}

#[test]
fn gain_slider_return_to_origin_cancels_preview_without_commit() {
    let fixture = gain_fixture();
    let program = fixture.program;
    let bounds = fixture.bounds;
    let y = bounds.y + 9.0;
    let mut state = GainSliderState::default();
    assert!(
        update_gain(
            &program,
            &mut state,
            &gain_press(),
            bounds,
            bounds.x + 45.2,
            y
        )
        .is_some()
    );
    let _ = update_gain(
        &program,
        &mut state,
        &gain_move(bounds.x + 50.6, bounds),
        bounds,
        bounds.x + 50.6,
        y,
    );
    let _ = update_gain(
        &program,
        &mut state,
        &gain_redraw(),
        bounds,
        bounds.x + 50.6,
        y,
    );
    let _ = update_gain(
        &program,
        &mut state,
        &gain_move(bounds.x + 45.2, bounds),
        bounds,
        bounds.x + 45.2,
        y,
    );
    let _ = update_gain(
        &program,
        &mut state,
        &gain_redraw(),
        bounds,
        bounds.x + 45.2,
        y,
    );
    let (message, _) = update_gain(
        &program,
        &mut state,
        &gain_release(),
        bounds,
        bounds.x + 45.2,
        y,
    )
    .expect("release at origin");
    assert!(message.is_none());
    assert!(fixture.cancelled.load(Ordering::Acquire));
    assert!(program.controller.active_edit().is_none());
}
