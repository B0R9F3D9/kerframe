//! Tests for the parent module.

pub(crate) use super::*;
use iced::mouse::ScrollDelta;

use std::collections::BTreeSet;
use std::sync::Arc;

use iced::widget::canvas::{self};
use iced::{Point, Rectangle};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId,
    Interpolation, Keyframe, Marker, MarkerId, Project, Rational, TextClipData, TimeUs, Track,
    TrackId, TrackKind, Vec2,
};
use kerframe_render::PreviewOverride;
use kerframe_session::PreviewScale;

use kerframe_session::playback::preview_control::PreviewController;
use kerframe_session::playback::transport::Transport;

use super::{
    DEFAULT_TIMELINE_SPAN_US, DEFAULT_TRACK_HEIGHT, MIN_VIEW_SPAN_US, TimecodeProgram,
    TimelineGeometry, TimelineHit, TimelineMessage, TimelineProgram, TimelineTool, TimelineView,
    TimelineViewport, format_timecode_us, hit_test_timeline, nearest_frame_boundary_us,
    scrub_time_us, snap_time_us, timeline_bound_us, timeline_end_us, visible_clips,
};
use kerframe_design::theme::{ThemeOverrides, ThemeRegistry};

fn track_with_clips(count: usize) -> Track {
    let mut track = Track::new(TrackId::from("t"), TrackKind::Video, "Video");
    for index in 0..count {
        let start = index as TimeUs * 1_000_000;
        let clip = Clip::new_media(
            ClipId::from(format!("clip-{index}")),
            AssetId::from("a"),
            start,
            0,
            500_000,
        );
        track.clips.push(Arc::new(clip));
    }
    track
}

fn text_clip(id: &str, start_us: TimeUs, duration_us: TimeUs) -> Arc<Clip> {
    Arc::new(Clip::new_text(
        ClipId::from(id),
        TextClipData::plain(id),
        start_us,
        duration_us,
    ))
}

fn text_track(id: &str, clips: &[(&str, TimeUs, TimeUs)]) -> Track {
    let mut track = Track::new(TrackId::from(id), TrackKind::OverlayText, id);
    for (clip_id, start_us, duration_us) in clips {
        track
            .clips
            .push(text_clip(clip_id, *start_us, *duration_us));
    }
    track
}

fn hit_project(fps: Rational) -> Project {
    let mut project = Project::new(CanvasSettings {
        fps,
        ..CanvasSettings::default()
    });
    project.push_track(text_track(
        "t1",
        &[
            ("a", 0, 1_000_000),
            ("b", 1_000_000, 2_000_000),
            ("d", 4_000_000, 1_000_000),
        ],
    ));
    project.push_track(text_track("t2", &[("second", 0, 2_000_000)]));
    project
}

fn razor_split_target(
    project: &Project,
    viewport: &TimelineViewport,
    scale: f32,
    x: f32,
    y: f32,
    height: f32,
    locked: &BTreeSet<TrackId>,
) -> Option<(ClipId, TimeUs)> {
    hit_test_timeline(project, viewport, scale, x, y, height, locked)
        .split_target(project.canvas.fps)
        .map(|(id, at)| (id.clone(), at))
}

#[derive(Clone, Debug, PartialEq)]
enum TestAction {
    Wheel {
        delta: ScrollDelta,
        x: f32,
        width: f32,
    },
    Split {
        clip_id: ClipId,
        at_us: TimeUs,
    },
    Move {
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    },
    MoveClips(Vec<kerframe_core::EditCommand>),
    MoveToNewTrack {
        clip_id: ClipId,
        kind: TrackKind,
        timeline_start: TimeUs,
    },
}

impl TimelineMessage for TestAction {
    fn timeline_wheel(delta: ScrollDelta, x: f32, width: f32) -> Option<Self> {
        Some(Self::Wheel { delta, x, width })
    }

    fn split_clip(clip_id: ClipId, at_us: TimeUs) -> Option<Self> {
        Some(Self::Split { clip_id, at_us })
    }

    fn move_clip(
        _snapshot_id: u64,
        clip_id: ClipId,
        target_track_id: TrackId,
        timeline_start: TimeUs,
    ) -> Option<Self> {
        Some(Self::Move {
            clip_id,
            target_track_id,
            timeline_start,
        })
    }

    fn move_clips(
        _snapshot_id: u64,
        _revision: u64,
        commands: Vec<kerframe_core::EditCommand>,
    ) -> Option<Self> {
        Some(Self::MoveClips(commands))
    }

    fn move_clip_to_new_track(
        _snapshot_id: u64,
        _revision: u64,
        clip_id: ClipId,
        kind: TrackKind,
        timeline_start: TimeUs,
    ) -> Option<Self> {
        Some(Self::MoveToNewTrack {
            clip_id,
            kind,
            timeline_start,
        })
    }
}

fn tokens_for_timeline() -> Result<ThemeTokens, Box<dyn std::error::Error>> {
    let registry = ThemeRegistry::builtin();
    Ok(registry.resolve("shadcn-zinc", &ThemeOverrides::default())?)
}

fn move_bounds() -> Rectangle {
    Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1000.0,
        height: 300.0,
    }
}

fn point_at(bounds: Rectangle, rel_x: f32, rel_y: f32) -> Point {
    Point::new(bounds.x + rel_x, bounds.y + rel_y)
}

fn move_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.push_track(text_track("t1", &[("a", 1_000_000, 2_000_000)]));
    project.push_track(text_track("t2", &[]));
    project
}

fn move_program<'a>(
    snapshot: Arc<ProjectSnapshot>,
    tokens: &ThemeTokens,
    viewport: &TimelineViewport,
    cache: &'a canvas::Cache,
    locked: &BTreeSet<TrackId>,
    markers: Vec<Marker>,
    playhead_us: TimeUs,
) -> TimelineProgram<'a> {
    let snapshot = if markers.is_empty() {
        snapshot
    } else {
        let mut project = snapshot.project().clone();
        project.timeline.markers = markers;
        Arc::new(ProjectSnapshot::new(snapshot.revision(), project))
    };
    let controller = PreviewController::new(
        Arc::clone(&snapshot),
        PreviewScale::Full,
        Arc::new(Transport::new(
            None,
            None,
            timeline_end_us(snapshot.project()),
        )),
    );
    move_program_with_controller(
        snapshot,
        tokens,
        viewport,
        cache,
        locked,
        playhead_us,
        controller,
    )
}

fn move_program_with_controller<'a>(
    snapshot: Arc<ProjectSnapshot>,
    tokens: &ThemeTokens,
    viewport: &TimelineViewport,
    cache: &'a canvas::Cache,
    locked: &BTreeSet<TrackId>,
    playhead_us: TimeUs,
    controller: Arc<PreviewController>,
) -> TimelineProgram<'a> {
    TimelineProgram::new(
        snapshot,
        tokens.clone(),
        viewport,
        Arc::new(move || playhead_us),
        Arc::new(|| false),
        cache,
    )
    .with_tool(TimelineTool::Move)
    .with_locked_tracks(locked)
    .with_preview_controller(controller)
}

fn program_preview(program: &TimelineProgram<'_>) -> Option<PreviewOverride> {
    program
        .preview_controller
        .as_ref()
        .and_then(|controller| controller.preview_override())
}

fn assert_move_preview(program: &TimelineProgram<'_>, expected: &PreviewOverride) {
    assert_eq!(program_preview(program).as_ref(), Some(expected));
}

fn assert_no_move_preview(program: &TimelineProgram<'_>) {
    assert_eq!(program_preview(program), None);
}

fn test_update(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    event: &canvas::Event,
    bounds: Rectangle,
    cursor: iced::mouse::Cursor,
) -> Option<(Option<TestAction>, iced::event::Status)> {
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        program, state, event, bounds, cursor,
    )?;
    let (message, _, status) = action.into_inner();
    Some((message, status))
}

fn program_update(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    event: &canvas::Event,
    bounds: Rectangle,
    cursor: iced::mouse::Cursor,
) -> Option<(
    Option<TestAction>,
    iced::window::RedrawRequest,
    iced::event::Status,
)> {
    let action = <TimelineProgram<'_> as canvas::Program<TestAction>>::update(
        program, state, event, bounds, cursor,
    )?;
    Some(action.into_inner())
}

fn program_interaction(
    program: &TimelineProgram<'_>,
    state: &TimelineState,
    bounds: Rectangle,
    cursor: iced::mouse::Cursor,
) -> iced::mouse::Interaction {
    <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
        program, state, bounds, cursor,
    )
}

fn left_press_event() -> canvas::Event {
    canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
}

fn left_release_event() -> canvas::Event {
    canvas::Event::Mouse(iced::mouse::Event::ButtonReleased(
        iced::mouse::Button::Left,
    ))
}

fn cursor_moved_event(x: f32, y: f32) -> canvas::Event {
    canvas::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: Point::new(x, y),
    })
}

fn redraw_now_event() -> canvas::Event {
    canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ))
}

fn cursor_at(x: f32, y: f32) -> iced::mouse::Cursor {
    iced::mouse::Cursor::Available(Point::new(x, y))
}

fn escape_key_event() -> canvas::Event {
    canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
        location: iced::keyboard::Location::Standard,
        modifiers: iced::keyboard::Modifiers::NONE,
        text: None,
        repeat: false,
    })
}

fn move_mouse(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    event: iced::mouse::Event,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<TestAction>, iced::event::Status)> {
    test_update(
        program,
        state,
        &canvas::Event::Mouse(event),
        bounds,
        iced::mouse::Cursor::Available(point),
    )
}

fn move_press(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<TestAction>, iced::event::Status)> {
    move_mouse(
        program,
        state,
        iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left),
        bounds,
        point,
    )
}

fn move_move(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<TestAction>, iced::event::Status)> {
    let cursor_action = move_mouse(
        program,
        state,
        iced::mouse::Event::CursorMoved { position: point },
        bounds,
        point,
    )?;
    assert_eq!(
        cursor_action.0, None,
        "CursorMoved must not publish drag/snap messages before RedrawRequested"
    );
    if cursor_action.1 != iced::event::Status::Captured {
        return Some(cursor_action);
    }
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    test_update(
        program,
        state,
        &redraw,
        bounds,
        iced::mouse::Cursor::Available(point),
    )
    .or(Some((None, iced::event::Status::Ignored)))
}

fn move_release(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<TestAction>, iced::event::Status)> {
    move_mouse(
        program,
        state,
        iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left),
        bounds,
        point,
    )
}

fn snap_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.push_track(text_track(
        "t1",
        &[("drag", 0, 2_000_000), ("other", 4_000_000, 1_000_000)],
    ));
    project
}

fn keyed_project() -> Result<Project, Box<dyn std::error::Error>> {
    let mut project = snap_project();
    let mut keyed = Clip::new_text(
        ClipId::from("keyed"),
        TextClipData::plain("keyed"),
        6_000_000,
        2_000_000,
    );
    keyed.transform.position = Animated::Keyframed(vec![
        Keyframe::new(500_000, Vec2::new(0.0, 0.0), Interpolation::Linear),
        Keyframe::new(1_500_000, Vec2::new(1.0, 0.0), Interpolation::Linear),
    ]);
    let mut track = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "t2");
    track.clips.push(Arc::new(keyed));
    project.timeline.tracks.push(Arc::new(track));
    Ok(project)
}

mod move_gestures;
mod move_targets;
mod scrub_and_razor;
mod snapping;
mod track_layout;
mod viewport_navigation;

#[test]
fn foreground_shades_locked_media_and_refreshes_markers_and_selection()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::graphics::geometry::Renderer as _;
    use iced::advanced::renderer::{Headless, Renderer as _};
    let mut renderer = pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("tiny-skia"),
    ))
    .ok_or("missing renderer")?;
    let mut project = Project::new(CanvasSettings::default());
    let mut track = track_with_clips(1);
    track.locked = true;
    project.push_track(track);
    let tokens = ThemeRegistry::builtin().resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let viewport = TimelineViewport::new(0, 1_000_000, 240.)?;
    let base = canvas::Cache::new();
    let foreground = canvas::Cache::new();
    let mut program = TimelineProgram::new(
        Arc::new(ProjectSnapshot::new(1, project)),
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &base,
    )
    .with_mode(TimelineMode::TracksOnly)
    .with_label_cache(&foreground);
    let mut render = |program: &TimelineProgram<'_>| {
        let bounds = Rectangle::with_size(Size::new(240., 60.));
        renderer.reset(bounds);
        let layer = program.label_geometry(&renderer, bounds);
        renderer.draw_geometry(layer);
        renderer.screenshot(Size::new(240, 60), 1., iced::Color::WHITE)
    };
    let pixel = |data: &[u8], x: usize| {
        let i = (36 * 240 + x) * 4;
        [data[i], data[i + 1], data[i + 2]]
    };
    let initial = render(&program);
    assert_ne!(pixel(&initial, 60), pixel(&initial, 180));
    let marked_project = {
        let mut project = program.snapshot.project().clone();
        project
            .timeline
            .markers
            .push(Marker::new(MarkerId::from("cut"), 250_000, "cut"));
        project
    };
    program.update_view(
        Arc::new(ProjectSnapshot::new(2, marked_project)),
        program.tokens.clone(),
        &viewport,
    );
    let marked = render(&program);
    assert_ne!(pixel(&initial, 60), pixel(&marked, 60));
    program.set_selection(Some(ClipId::from("clip-0")));
    let selected = render(&program);
    assert_ne!(pixel(&marked, 119), pixel(&selected, 119));

    let ids = BTreeSet::from([ClipId::from("clip-0")]);
    let color = program.tokens.nle.agent_highlight;
    let highlighted = program.with_agent_highlight(&ids);
    foreground.clear();
    let pixels = render(&highlighted);

    let is_highlight = |pixel: &[u8]| pixel[..3] == [color.r, color.g, color.b];
    let dashes = pixels.as_chunks::<{ 240 * 4 }>().0.iter().any(|row| {
        let line = &row.as_chunks::<4>().0[10..110];
        let count = line.iter().filter(|pixel| is_highlight(*pixel)).count();
        let transitions = line
            .windows(2)
            .filter(|pair| is_highlight(&pair[0]) != is_highlight(&pair[1]))
            .count();
        (40..70).contains(&count) && transitions >= 20
    });
    assert!(
        dashes,
        "missing dashed theme-colored outline on selected clip"
    );
    assert_eq!(pixel(&pixels, 180), pixel(&selected, 180));
    Ok(())
}
