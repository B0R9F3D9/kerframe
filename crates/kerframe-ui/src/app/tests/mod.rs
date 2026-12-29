//! Tests for the parent module.

pub(crate) use super::*;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::panes::timeline::TimelineMode;
use iced::mouse;
use iced::widget::{canvas, text};
use iced::{Element, Point, Rectangle};
use kerframe_core::{
    ArcSwapOption, CanvasSettings, Clip, ClipId, EditCommand, EditSource, Project, Rational,
    TextClipData, TimeUs, Track, TrackId, TrackKind, Transaction,
};

use super::{Action, App, EditorOptions, Message, scale_label};
use crate::app::subscriptions::{
    DeviceLostSubscriptionKey, TimelineMediaSubscriptionKey, TransportStreamEvent,
    TransportSubscriptionKey, boot_editor_or_fallback, device_lost_event_stream,
    finish_application_run, runtime_event_message, timeline_media_event_stream,
    transport_event_stream,
};
use crate::panes::timeline::{
    MIN_VIEW_SPAN_US, TimelineProgram, TimelineState, TimelineTool, TimelineView, TimelineViewport,
    TimelineWidget, scrub_time_us, timeline_bound_us,
};
use kerframe_core::AppSettings as Settings;
use kerframe_design::theme::{HexColor, ThemeOverrides, ThemeRegistry};
use kerframe_render::{PreviewOverride, PreviewScale};
use kerframe_session::playback::preview_control::{
    ActiveInteractiveEdit, InteractiveEditKind, SCRUB_DEBOUNCE,
};
use kerframe_session::playback::transport::Transport;

/// Synthetic redraw timestamp for tests that only need a well-formed iced event payload.
pub(crate) fn test_redraw_instant() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

struct TestPreviewBackend {
    renderer: Arc<PreviewRenderer<kerframe_render::RgbaFrame>>,
}

impl PreviewBackend for TestPreviewBackend {
    fn request(&self, request: kerframe_render::PreviewRequest) {
        self.renderer.request(request);
    }

    fn clear(&self) {
        self.renderer.clear();
    }

    fn frame_for_current(
        &self,
        _playhead_us: TimeUs,
    ) -> Option<Arc<kerframe_render::PreviewFrame<kerframe_render::GpuPreviewImage>>> {
        None
    }

    fn current_view_key(&self) -> Option<[u8; 32]> {
        self.renderer.current_view_key()
    }

    fn is_current_complete(&self) -> bool {
        self.renderer.is_current_complete()
    }

    fn current_error(&self) -> Option<String> {
        self.renderer.current_error()
    }
}

fn test_preview_backend(
    renderer: &Arc<PreviewRenderer<kerframe_render::RgbaFrame>>,
) -> Arc<dyn PreviewBackend> {
    Arc::new(TestPreviewBackend {
        renderer: Arc::clone(renderer),
    })
}

fn paused_preview_request(
    app: &App,
    playhead_us: TimeUs,
    preview_override: Option<PreviewOverride>,
) -> kerframe_render::PreviewRequest {
    let snapshot = app.snapshot();
    kerframe_render::PreviewRequest {
        viewport_width: snapshot.project().canvas.width,
        viewport_height: snapshot.project().canvas.height,
        snapshot,
        playhead_us,
        preview_scale: app.preview_scale(),
        preview_override,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    }
}

pub(crate) fn test_app_with_project(project: Project) -> Result<App, Box<dyn std::error::Error>> {
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

fn text_clip(id: &str, start_us: TimeUs, duration_us: TimeUs) -> Arc<Clip> {
    Arc::new(Clip::new_text(
        ClipId::from(id),
        TextClipData::plain(id),
        start_us,
        duration_us,
    ))
}

fn push_text_track(project: &mut Project, track_id: &str, clips: &[(&str, TimeUs, TimeUs)]) {
    let mut track = Track::new(TrackId::from(track_id), TrackKind::OverlayText, track_id);
    for (clip_id, start_us, duration_us) in clips {
        track
            .clips
            .push(text_clip(clip_id, *start_us, *duration_us));
    }
    project.push_track(track);
}

fn project_with_clips(fps: Rational, clips: &[(&str, TimeUs, TimeUs)]) -> Project {
    let mut project = Project::new(CanvasSettings {
        fps,
        ..CanvasSettings::default()
    });
    push_text_track(&mut project, "t1", clips);
    project
}

fn timeline_program<'a>(app: &App, cache: &'a canvas::Cache) -> TimelineProgram<'a> {
    let viewport = app.timeline_viewport(1.0);
    let transport_playhead = Arc::clone(&app.transport);
    let transport_playing = Arc::clone(&app.transport);
    TimelineProgram::new(
        Arc::clone(&app.snapshot),
        app.tokens.clone(),
        &viewport,
        Arc::new(move || transport_playhead.playhead_us()),
        Arc::new(move || transport_playing.is_playing()),
        cache,
    )
    .with_tool(app.timeline_tool())
    .with_selection(&app.selected_clips)
    .with_proxy_assets(&app.proxy_assets)
    .with_preview_controller(Arc::clone(&app.preview_controller))
    .with_redraw_needed(app.preview_needs_redraw())
}

fn timeline_mouse_update(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    event: &canvas::Event,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    let action = <TimelineProgram<'_> as canvas::Program<Message>>::update(
        program,
        state,
        event,
        bounds,
        mouse::Cursor::Available(point),
    )?;
    let (message, _, status) = action.into_inner();
    Some((message, status))
}

fn timeline_press(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    timeline_mouse_update(
        program,
        state,
        &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        point,
    )
}

fn timeline_release(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    timeline_mouse_update(
        program,
        state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        point,
    )
}

fn timeline_interaction(
    program: &TimelineProgram<'_>,
    state: &TimelineState,
    bounds: Rectangle,
    point: Point,
) -> mouse::Interaction {
    <TimelineProgram<'_> as canvas::Program<Message>>::mouse_interaction(
        program,
        state,
        bounds,
        mouse::Cursor::Available(point),
    )
}

fn timeline_wheel(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    delta: mouse::ScrollDelta,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    timeline_mouse_update(
        program,
        state,
        &canvas::Event::Mouse(mouse::Event::WheelScrolled { delta }),
        bounds,
        point,
    )
}

pub(crate) fn move_test_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
    push_text_track(&mut project, "t2", &[]);
    project
}

fn move_drag_event(point: Point) -> canvas::Event {
    canvas::Event::Mouse(mouse::Event::CursorMoved { position: point })
}

fn timeline_redraw(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
    Some(
        timeline_mouse_update(program, state, &redraw, bounds, point)
            .unwrap_or((None, iced::event::Status::Ignored)),
    )
}

fn timeline_move_drag(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) -> Option<(Option<Message>, iced::event::Status)> {
    let pointer = timeline_mouse_update(program, state, &move_drag_event(point), bounds, point)?;
    assert_eq!(
        pointer.0, None,
        "CursorMoved must not publish per-move messages"
    );
    assert_eq!(pointer.1, iced::event::Status::Captured);
    timeline_redraw(program, state, bounds, point).or(Some((None, iced::event::Status::Ignored)))
}

fn seed_timeline_geometry(
    program: &TimelineProgram<'_>,
    state: &mut TimelineState,
    bounds: Rectangle,
    point: Point,
) {
    let _ = timeline_redraw(program, state, bounds, point);
}

fn begin_move_preview(app: &App, placement: PreviewOverride) -> ActiveInteractiveEdit {
    let snapshot = app.snapshot();
    let token = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::MoveClip,
        snapshot.identity(),
        snapshot.revision(),
    );
    app.preview_controller.move_preview(token, Some(placement));
    token
}

#[derive(Debug)]
struct WidgetEventResult {
    redraw: iced::window::RedrawRequest,
    captured: bool,
    widgets_invalid: bool,
    layout_invalid: bool,
}

fn widget_event(
    widget: &TimelineWidget<'_, Message>,
    state: &mut TimelineState,
    event: &iced::Event,
    bounds: Rectangle,
    cursor: mouse::Cursor,
    messages: &mut Vec<Message>,
) -> WidgetEventResult {
    let mut shell = iced::advanced::Shell::new(messages);
    widget.update_input(state, event, bounds, cursor, &mut shell);
    WidgetEventResult {
        redraw: shell.redraw_request(),
        captured: shell.is_event_captured(),
        widgets_invalid: shell.are_widgets_invalid(),
        layout_invalid: shell.is_layout_invalid(),
    }
}

fn redraw_event() -> iced::Event {
    iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()))
}

fn mouse_event(event: mouse::Event) -> iced::Event {
    iced::Event::Mouse(event)
}

fn canvas_escape_event() -> canvas::Event {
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

fn escape_key_event() -> iced::Event {
    iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
        location: iced::keyboard::Location::Standard,
        modifiers: iced::keyboard::Modifiers::NONE,
        text: None,
        repeat: false,
    })
}

type PreviewRequestLog = Arc<Mutex<Vec<kerframe_render::PreviewRequest>>>;

fn spawn_test_preview(
    app: &mut App,
) -> Result<
    (
        Arc<PreviewRenderer<kerframe_render::RgbaFrame>>,
        PreviewRequestLog,
    ),
    Box<dyn std::error::Error>,
> {
    let log: PreviewRequestLog = Arc::new(Mutex::new(Vec::new()));
    let render_log = Arc::clone(&log);
    let renderer = Arc::new(PreviewRenderer::spawn(
        move |request: &kerframe_render::PreviewRequest| {
            render_log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.clone());
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    Ok((renderer, log))
}

fn wait_logged_request(
    log: &PreviewRequestLog,
    timeout: Duration,
    predicate: impl Fn(&kerframe_render::PreviewRequest) -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        if log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(&predicate)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("preview worker did not receive the expected request".into());
        }
        crate::test_support::pause(Duration::from_millis(1));
    }
}

fn wait_rendered_at_least(
    renderer: &PreviewRenderer<kerframe_render::RgbaFrame>,
    count: u64,
    timeout: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    while renderer.rendered_count() < count {
        if Instant::now() >= deadline {
            return Err("preview worker did not render the expected frame".into());
        }
        crate::test_support::pause(Duration::from_millis(1));
    }
    Ok(())
}

fn seed_widget_geometry(
    widget: &TimelineWidget<'_, Message>,
    state: &mut TimelineState,
    app: &mut App,
    bounds: Rectangle,
    messages: &mut Vec<Message>,
) -> Result<(), Box<dyn std::error::Error>> {
    let result = widget_event(
        widget,
        state,
        &redraw_event(),
        bounds,
        mouse::Cursor::Unavailable,
        messages,
    );
    assert!(!result.captured);
    assert!(!result.widgets_invalid && !result.layout_invalid);
    for message in messages.drain(..) {
        assert!(
            matches!(message, Message::TimelineBounds { .. }),
            "geometry seeding publishes only the layout bounds: {message:?}"
        );
        let _ = app.update(message);
    }
    Ok(())
}

fn widget_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
    push_text_track(&mut project, "t2", &[]);
    project
}

fn widget_bounds() -> Rectangle {
    Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    }
}

fn write_test_wav(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let sample_rate = 48_000u32;
    let frames = 24_000u32;
    let data_bytes = frames * 4;
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for index in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * index as f32 / sample_rate as f32;
        let sample = (phase.sin() * 0.5 * 32767.0) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(&bytes)?;
    Ok(())
}

fn audio_move_project() -> Project {
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
    let mut project = move_test_project();
    let asset_id = AssetId::from("sound");
    project.assets.insert(
        asset_id.clone(),
        Arc::new(Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "sound.wav",
            "",
            AssetMetadata {
                duration_us: 7_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        )),
    );
    let mut audio = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    audio.push_clip(Clip::new_media(
        ClipId::from("sound-clip"),
        asset_id,
        0,
        0,
        7_000_000,
    ));
    project.push_track(audio);
    project
}
pub(crate) fn ensure_test_fonts() {
    use std::sync::OnceLock;
    static FONTS: OnceLock<()> = OnceLock::new();
    FONTS.get_or_init(|| {
        if let Ok(mut font_system) = iced::advanced::graphics::text::font_system().write() {
            for font in fonts::EMBEDDED_FONTS {
                font_system.load_font(std::borrow::Cow::Borrowed(font));
            }
        }
    });
}

pub(crate) fn test_renderer() -> Result<iced::Renderer, Box<dyn std::error::Error>> {
    use iced::advanced::renderer::Headless;
    pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("tiny-skia"),
    ))
    .ok_or_else(|| "missing renderer".into())
}

#[derive(Default)]
struct ScrollProbe {
    set_y: Option<f32>,
    translation: Option<iced::Vector>,
    bounds: Option<Rectangle>,
}

impl iced::advanced::widget::Operation for ScrollProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&iced::widget::Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: iced::Vector,
        state: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if id != Some(&iced::widget::Id::new("timeline-tracks")) {
            return;
        }
        self.translation = Some(translation);
        self.bounds = Some(bounds);
        if let Some(y) = self.set_y.take() {
            state.scroll_to(
                iced::advanced::widget::operation::scrollable::AbsoluteOffset {
                    x: Some(0.0),
                    y: Some(y),
                },
            );
        }
    }
}

#[derive(Default)]
struct TextProbe {
    texts: Vec<(String, Rectangle)>,
}

impl iced::advanced::widget::Operation for TextProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn text(&mut self, _id: Option<&iced::widget::Id>, bounds: Rectangle, text: &str) {
        self.texts.push((text.to_owned(), bounds));
    }
}

struct FocusBoundsProbe {
    target: iced::widget::Id,
    bounds: Option<Rectangle>,
}

impl iced::advanced::widget::Operation for FocusBoundsProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn focusable(
        &mut self,
        id: Option<&iced::widget::Id>,
        bounds: Rectangle,
        _state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        if id == Some(&self.target) {
            self.bounds = Some(bounds);
        }
    }
}

fn mount_view<'a>(
    app: &'a App,
    tree: &mut iced::advanced::widget::Tree,
    renderer: &iced::Renderer,
    size: iced::Size,
) -> (Element<'a, Message>, iced::advanced::layout::Node) {
    let mut element = app.view();
    tree.diff(element.as_widget());
    let node = element.as_widget_mut().layout(
        tree,
        renderer,
        &iced::advanced::layout::Limits::new(iced::Size::ZERO, size),
    );
    (element, node)
}

fn dispatch_view_event(
    element: &mut Element<'_, Message>,
    tree: &mut iced::advanced::widget::Tree,
    node: &iced::advanced::layout::Node,
    renderer: &iced::Renderer,
    size: iced::Size,
    cursor: mouse::Cursor,
    event: &iced::Event,
) -> (Vec<Message>, bool) {
    let mut messages = Vec::new();
    let captured = {
        let mut shell = iced::advanced::Shell::new(&mut messages);
        element.as_widget_mut().update(
            tree,
            event,
            iced::advanced::Layout::new(node),
            cursor,
            renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &Rectangle::new(Point::ORIGIN, size),
        );
        shell.is_event_captured()
    };
    (messages, captured)
}

struct WidgetHarness<'a> {
    widget: TimelineWidget<'a, Message>,
    state: TimelineState,
    bounds: Rectangle,
    messages: Vec<Message>,
}

impl<'a> WidgetHarness<'a> {
    fn new(
        widget: TimelineWidget<'a, Message>,
        app: &mut App,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut this = Self {
            widget,
            state: TimelineState::default(),
            bounds: widget_bounds(),
            messages: Vec::new(),
        };
        seed_widget_geometry(
            &this.widget,
            &mut this.state,
            app,
            this.bounds,
            &mut this.messages,
        )?;
        Ok(this)
    }

    fn send(&mut self, event: &iced::Event, cursor: mouse::Cursor) -> WidgetEventResult {
        widget_event(
            &self.widget,
            &mut self.state,
            event,
            self.bounds,
            cursor,
            &mut self.messages,
        )
    }

    fn press(&mut self, point: Point) -> WidgetEventResult {
        self.send(
            &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(point),
        )
    }

    fn release(&mut self, point: Point) -> WidgetEventResult {
        self.send(
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(point),
        )
    }

    fn release_outside(&mut self) -> WidgetEventResult {
        self.send(
            &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Unavailable,
        )
    }

    fn move_to(&mut self, point: Point) -> WidgetEventResult {
        self.send(
            &mouse_event(mouse::Event::CursorMoved { position: point }),
            mouse::Cursor::Available(point),
        )
    }

    fn redraw_at(&mut self, point: Point) -> WidgetEventResult {
        self.send(&redraw_event(), mouse::Cursor::Available(point))
    }

    fn unfocus(&mut self) -> WidgetEventResult {
        self.send(
            &iced::Event::Window(iced::window::Event::Unfocused),
            mouse::Cursor::Unavailable,
        )
    }
}

fn apply_messages(app: &mut App, messages: Vec<Message>) {
    for message in messages {
        let _ = app.update(message);
    }
}

fn video_project_with_work_area() -> Project {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
    project.metadata.name = "Rename QA".to_owned();
    project.timeline.work_area = Some((0, 1_000_000));
    project
}

fn focus_track_name_by_click(
    app: &mut App,
    tree: &mut iced::advanced::widget::Tree,
    renderer: &iced::Renderer,
    size: iced::Size,
) -> Result<(), Box<dyn std::error::Error>> {
    app.show_welcome = false;
    let track_id = TrackId::from("t1");
    let input_id = top_bar::track_name_input_id(&track_id);
    let (messages, captured) = {
        let (mut element, node) = mount_view(app, tree, renderer, size);
        let mut probe = FocusBoundsProbe {
            target: input_id,
            bounds: None,
        };
        element.as_widget_mut().operate(
            tree,
            iced::advanced::Layout::new(&node),
            renderer,
            &mut probe,
        );
        let bounds = probe.bounds.ok_or("rename input bounds")?;
        let point = Point::new(
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        );
        let cursor = mouse::Cursor::Available(point);
        dispatch_view_event(
            &mut element,
            tree,
            &node,
            renderer,
            size,
            cursor,
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        )
    };
    assert!(captured, "clicking the track name must be captured");
    assert!(
        messages.iter().any(|message| matches!(
            message,
            Message::RenameFocus {
                track_id: id,
                focused: true
            } if id == &track_id
        )),
        "first click must report real focus: {messages:?}"
    );
    apply_messages(app, messages);
    assert_eq!(app.rename_focus, Some(track_id.clone()));
    assert_eq!(app.rename, Some((track_id, "t1".to_owned())));
    Ok(())
}

struct ErrorPreviewBackend {
    error: Option<String>,
}

impl PreviewBackend for ErrorPreviewBackend {
    fn request(&self, _request: kerframe_render::PreviewRequest) {}
    fn clear(&self) {}
    fn frame_for_current(
        &self,
        _playhead_us: TimeUs,
    ) -> Option<Arc<kerframe_render::PreviewFrame<kerframe_render::GpuPreviewImage>>> {
        None
    }
    fn current_view_key(&self) -> Option<[u8; 32]> {
        None
    }
    fn is_current_complete(&self) -> bool {
        true
    }
    fn current_error(&self) -> Option<String> {
        self.error.clone()
    }
}

fn many_track_project() -> Project {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
    project.metadata.name = "Timeline QA".to_owned();
    for index in 2..10 {
        push_text_track(&mut project, &format!("t{index}"), &[]);
    }
    project
}

fn drive_group_drag(
    app: &mut App,
    cache: &canvas::Cache,
    bounds: Rectangle,
    press: Point,
    end: Point,
    check_group_preview: Option<(ClipId, ClipId)>,
) -> Result<Option<Message>, Box<dyn std::error::Error>> {
    let program = timeline_program(app, cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, press);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, press).ok_or("group press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("group motion")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    if let Some((primary, other)) = check_group_preview {
        let preview = app.preview_override().ok_or("group preview override")?;
        assert_eq!(preview.clip_id, primary);
        assert!(
            preview
                .group
                .iter()
                .any(|placement| placement.clip_id == other),
            "selected group placement missing from preview: {preview:?}"
        );
    }
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("group release")?;
    drop(program);
    if let Some(message) = message {
        let _ = app.update(message.clone());
        Ok(Some(message))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod part1;
#[cfg(test)]
mod part2;
#[cfg(test)]
mod part3;
#[cfg(test)]
mod part4;
#[cfg(test)]
mod part5;
#[cfg(test)]
mod part6;

mod settings_tests;
mod tests_312;
mod tests_34b;
mod tests_35;
mod tests_36;
mod tests_37;
mod tests_38;
mod tests_39;
