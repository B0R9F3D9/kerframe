use super::*;
use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::{
    Clipboard, Layout, Overlay, Renderer as _, Shell, layout, overlay,
    widget::{Tree, Widget, tree},
};
use iced::{Point, Rectangle, Size, mouse, widget::canvas};
use std::time::{Duration, Instant};

const HOVER_OPEN_DELAY: Duration = Duration::from_millis(120);
const HOVER_PREFETCH_DELAY: Duration = Duration::from_millis(60);
const HOVER_DEBOUNCE: Duration = Duration::from_millis(270);
const FAST_THROTTLE: Duration = Duration::from_millis(30);
const FAST_HOLD: Duration = Duration::from_millis(80);
const FADE_DURATION: Duration = Duration::from_millis(100);
const FRAME_STEP: Duration = Duration::from_millis(16);
const FAST_BUCKET_US: TimeUs = 100_000;

pub(super) struct SourceScrubber<'a>(pub &'a App, pub &'a Source);

impl canvas::Program<Message> for SourceScrubber<'_> {
    type State = bool;

    fn update(
        &self,
        drag: &mut bool,
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(bounds) =>
            {
                *drag = true;
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) if *drag => (),
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if *drag => {
                *drag = false;
                return Some(
                    canvas::Action::publish(Message::Browser(Event::SeekRelease)).and_capture(),
                );
            }
            iced::Event::Window(iced::window::Event::RedrawRequested(_))
                if self.0.transport.is_playing() =>
            {
                return Some(canvas::Action::request_redraw());
            }
            _ => return None,
        }
        let ratio = ((cursor.position()?.x - bounds.x) / bounds.width.max(1.0)).clamp(0.0, 1.0);
        Some(
            canvas::Action::publish(Message::Browser(Event::Seek(
                (ratio as f64 * self.1.len as f64).round() as i64,
            )))
            .and_capture(),
        )
    }

    fn draw(
        &self,
        _: &bool,
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let source = self.1;
        let scale = self.0.tokens.ui_scale;
        let ui = &self.0.tokens.ui;
        let position = self.0.transport.playhead_us().clamp(0, source.len);
        let x = |time: i64| bounds.width * time as f32 / source.len.max(1) as f32;
        let center = bounds.height * 0.5;
        let trimmed = source.start > 0 || source.end < source.len;
        if trimmed {
            for edge in [source.start, source.end] {
                let edge_x = x(edge).clamp(0.0, (bounds.width - scale).max(0.0));
                frame.fill_rectangle(
                    Point::new(edge_x, center - 5.0 * scale),
                    Size::new(scale, 10.0 * scale),
                    ui.text_secondary.to_iced(),
                );
            }
        }
        let marker_x = x(position).clamp(0.0, (bounds.width - 2.0 * scale).max(0.0));
        for (left, right, height, color) in [
            (0.0, bounds.width, 3.0, ui.border_subtle),
            (
                x(source.start),
                x(source.end),
                4.0,
                if trimmed {
                    ui.text_muted
                } else {
                    ui.border_strong
                },
            ),
            (0.0, marker_x, 3.0, ui.text_muted),
            (
                marker_x,
                marker_x + 2.0 * scale,
                12.0,
                self.0.tokens.nle.playhead,
            ),
        ] {
            frame.fill_rectangle(
                Point::new(left, center - height * scale * 0.5),
                Size::new((right - left).max(0.0), height * scale),
                color.to_iced(),
            );
        }
        vec![frame.into_geometry()]
    }
}

fn format_timecode(us: TimeUs) -> String {
    let total_ms = us.max(0) / 1000;
    let milliseconds = total_ms % 1000;
    let total_seconds = total_ms / 1000;
    format!(
        "{:02}:{:02}.{:03}",
        total_seconds / 60,
        total_seconds % 60,
        milliseconds
    )
}

pub(super) fn source_timecode_label(position: TimeUs, start: TimeUs, end: TimeUs) -> String {
    format!(
        "{} • {} – {}",
        format_timecode(position),
        format_timecode(start),
        format_timecode(end)
    )
}

pub(super) struct SourceTimecode<'a>(pub &'a App, pub &'a Source);

#[derive(Default)]
struct TimecodeState;

impl Widget<Message, Theme, iced::Renderer> for SourceTimecode<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<TimecodeState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(TimecodeState)
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(16.0 * self.0.tokens.ui_scale))
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Fill, self.size().height)
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &iced::Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        if matches!(
            event,
            iced::Event::Window(iced::window::Event::RedrawRequested(_))
        ) && self.0.transport.is_playing()
        {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut iced::Renderer,
        _: &Theme,
        _: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let scale = self.0.tokens.ui_scale;
        let position = self.0.transport.playhead_us().clamp(0, self.1.len);
        let label = source_timecode_label(position, self.1.start, self.1.end);
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_text(canvas::Text {
            content: label,
            position: Point::new(0.0, 2.0 * scale),
            font: fonts::GEIST_MONO,
            size: (style::FONT_HUD * scale).into(),
            color: self.0.tokens.ui.text_secondary.to_iced(),
            ..Default::default()
        });
        renderer.with_layer(bounds, |renderer| {
            renderer.with_translation(iced::Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, frame.into_geometry());
            });
        });
    }
}

struct Wave<'a>(&'a App, &'a Source);

impl canvas::Program<Message> for Wave<'_> {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let scale = self.0.tokens.ui_scale;
        let color = self.0.tokens.ui.accent.to_iced();
        let icon = canvas::Path::new(|builder| {
            let x = bounds.width / 2.0;
            builder.move_to(Point::new(x - 18.0 * scale, 15.0 * scale));
            for (dx, y) in [
                (-10.0, 15.0),
                (0.0, 6.0),
                (0.0, 36.0),
                (-10.0, 27.0),
                (-18.0, 27.0),
            ] {
                builder.line_to(Point::new(x + dx * scale, y * scale));
            }
            builder.close();
        });
        frame.fill(&icon, color);
        for radius in [6.0, 12.0] {
            let wave = canvas::Path::new(|builder| {
                let x = bounds.width / 2.0 + 5.0 * scale;
                builder.move_to(Point::new(x, (21.0 - radius) * scale));
                builder.quadratic_curve_to(
                    Point::new(x + radius * scale, 21.0 * scale),
                    Point::new(x, (21.0 + radius) * scale),
                );
            });
            frame.stroke(
                &wave,
                canvas::Stroke::default()
                    .with_width(2.0 * scale)
                    .with_color(color),
            );
        }
        let target_blocks = (280.0 * scale).round().max(1.0) as usize;
        if let Some(level) = self.1.peaks.load_full().or_else(|| {
            self.0
                .timeline_media
                .cached_waveform(&self.1.asset.id, target_blocks)
        }) {
            let width = bounds.width.max(1.0);
            let block_count = level.blocks.len();
            if block_count > 0 {
                let chunk = block_count.div_ceil(width as usize).max(1);
                let bar_count = block_count.div_ceil(chunk);
                let bar_width = (width / bar_count as f32).max(1.0);
                let baseline = 72.0 * scale;
                let amplitude = 22.0 * scale;
                for (index, blocks) in level.blocks.chunks(chunk).enumerate() {
                    let peak = blocks
                        .iter()
                        .map(|value| value.max.unsigned_abs().max(value.min.unsigned_abs()))
                        .max()
                        .unwrap_or_default() as f32
                        / 32768.0
                        * amplitude;
                    frame.fill_rectangle(
                        Point::new(index as f32 * bar_width, baseline - peak),
                        Size::new(bar_width, peak * 2.0),
                        color,
                    );
                }
            }
        }
        vec![frame.into_geometry()]
    }
}

impl App {
    pub(in crate::app) fn audio_view<'a>(
        &'a self,
        src: &'a Source,
    ) -> Option<Element<'a, Message>> {
        let asset = &src.asset;
        if asset.kind.is_visual() {
            return None;
        }
        let name = Path::new(&asset.relative_path)
            .file_name()
            .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
            .unwrap_or_default()
            .to_string_lossy();
        let info = asset
            .metadata
            .audio_streams
            .first()
            .map(|stream| {
                format!(
                    "{} • {} Hz • {} ch",
                    stream.codec, stream.sample_rate, stream.channels
                )
            })
            .unwrap_or_else(|| "Audio".into());
        let scale = self.tokens.ui_scale;
        Some(
            container(
                iced::widget::column![
                    canvas(Wave(self, src))
                        .width(280.0 * scale)
                        .height(96.0 * scale),
                    text(name)
                        .size(style::FONT_CONTROL * scale)
                        .color(self.tokens.ui.text_primary.to_iced()),
                    text(format!("{info} • {:.3} s", src.len as f64 / 1e6))
                        .size(style::FONT_HUD * scale)
                        .font(fonts::GEIST_MONO)
                        .color(self.tokens.ui.text_secondary.to_iced())
                ]
                .spacing(6.0 * scale)
                .align_x(Alignment::Center),
            )
            .center(Fill)
            .style(|_| panel_container(&self.tokens))
            .into(),
        )
    }
}

#[derive(Clone, Copy)]
struct ScrubHover {
    source: u64,
    point: Point,
    time: TimeUs,
    open_due: Instant,
    prefetch_due: Instant,
    decode_due: Instant,
}

impl ScrubHover {
    fn moved(old: Option<Self>, source: u64, point: Point, time: TimeUs, now: Instant) -> Self {
        let (open_due, prefetch_due) = old.filter(|value| value.source == source).map_or(
            (now + HOVER_OPEN_DELAY, now + HOVER_PREFETCH_DELAY),
            |value| (value.open_due, value.prefetch_due),
        );
        Self {
            source,
            point,
            time,
            open_due,
            prefetch_due,
            decode_due: now + HOVER_DEBOUNCE,
        }
    }

    fn visible(self, source: u64, now: Instant) -> bool {
        source == self.source && now >= self.open_due
    }

    fn opacity(self, now: Instant) -> f32 {
        now.saturating_duration_since(self.open_due).as_secs_f32() / FADE_DURATION.as_secs_f32()
    }
}

#[derive(Clone)]
struct InFlight {
    key: cards::PreviewKey,
    fast: bool,
    started: Instant,
}

#[derive(Default)]
pub(super) struct ScrubPacer {
    next_fast: Option<Instant>,
    in_flight: Option<InFlight>,
}

pub(super) enum Pace {
    CachedExact,
    CachedFast,
    Send(cards::PreviewKey, bool),
    Pending,
    Wait(Instant),
}

impl ScrubPacer {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn in_flight_key(&self) -> Option<&cards::PreviewKey> {
        self.in_flight.as_ref().map(|flight| &flight.key)
    }

    pub(super) fn mark_done(&mut self) {
        self.in_flight = None;
    }

    #[cfg(test)]
    fn in_flight_is_empty(&self) -> bool {
        self.in_flight.is_none()
    }

    /// Returns true when the caller must cancel the current request before pacing the next one.
    /// In-flight fast decodes for the same file are allowed to finish while the pointer moves;
    /// exact decodes are canceled as soon as movement resumes, and both are canceled on file
    /// changes or when settling switches from fast to exact.
    pub(super) fn should_cancel(
        &mut self,
        exact: &cards::PreviewKey,
        _fast: &cards::PreviewKey,
        settled: bool,
        _now: Instant,
    ) -> bool {
        let Some(flight) = &self.in_flight else {
            return false;
        };
        if !flight.fast {
            let cancel = !settled || flight.key != *exact;
            if cancel {
                self.in_flight = None;
            }
            return cancel;
        }
        let different_file = flight.key.path != exact.path || flight.key.source != exact.source;
        if different_file || settled {
            self.in_flight = None;
            return true;
        }
        false
    }

    pub(super) fn step(
        &mut self,
        exact: cards::PreviewKey,
        fast: cards::PreviewKey,
        settled: bool,
        has_exact: bool,
        has_fast: bool,
        now: Instant,
    ) -> Pace {
        if has_exact {
            self.in_flight = None;
            return Pace::CachedExact;
        }
        if !settled {
            if has_fast {
                self.in_flight = None;
                return Pace::CachedFast;
            }
            if let Some(flight) = &self.in_flight {
                if flight.fast && now.saturating_duration_since(flight.started) < FAST_HOLD {
                    return Pace::Pending;
                }
                self.in_flight = None;
            }
            if let Some(next) = self.next_fast
                && now < next
            {
                return Pace::Wait(next);
            }
            self.next_fast = Some(now + FAST_THROTTLE);
            self.in_flight = Some(InFlight {
                key: fast.clone(),
                fast: true,
                started: now,
            });
            return Pace::Send(fast, true);
        }
        if let Some(flight) = &self.in_flight
            && !flight.fast
            && flight.key == exact
        {
            return Pace::Pending;
        }
        self.in_flight = Some(InFlight {
            key: exact.clone(),
            fast: false,
            started: now,
        });
        Pace::Send(exact, false)
    }
}

#[derive(Default)]
struct ScrubState {
    source: u64,
    drag: bool,
    hover: Option<ScrubHover>,
    requested: Option<cards::PreviewRequest>,
    displayed_picture: Option<(cards::CardSource, cards::Picture)>,
    pacer: ScrubPacer,
}

impl ScrubState {
    fn sync_source(&mut self, source: u64) -> bool {
        if self.source == source {
            return false;
        }
        *self = Self {
            source,
            ..Self::default()
        };
        true
    }

    fn clear_preview(&mut self) {
        self.hover = None;
        self.requested = None;
        self.pacer.reset();
    }

    fn schedule(
        &mut self,
        service: &CardsService,
        path: PathBuf,
        hover: ScrubHover,
        now: Instant,
    ) -> Option<Instant> {
        let exact = cards::PreviewKey {
            path,
            source: hover.source,
            time: hover.time,
            fast: false,
            max_width: cards::PREVIEW_FAST_MAX_WIDTH,
            max_height: cards::PREVIEW_FAST_MAX_HEIGHT,
        };
        let fast = cards::PreviewKey {
            time: hover.time.div_euclid(FAST_BUCKET_US) * FAST_BUCKET_US,
            fast: true,
            ..exact.clone()
        };
        if let Some(flight_key) = self.pacer.in_flight_key().cloned()
            && let Some(picture) = service.full_preview_for(&flight_key)
        {
            if flight_key.path == exact.path && flight_key.source == exact.source {
                self.displayed_picture =
                    Some((cards::CardSource::File(flight_key.path.clone()), picture));
            }
            self.pacer.mark_done();
        }
        let settled = now >= hover.decode_due;
        if self.pacer.should_cancel(&exact, &fast, settled, now) {
            self.requested = None;
        }
        let has_exact = service.full_preview_for(&exact).is_some();
        let has_fast = service.full_preview_for(&fast).is_some();
        let exact_lookup = exact.clone();
        let fast_lookup = fast.clone();
        match self
            .pacer
            .step(exact, fast, settled, has_exact, has_fast, now)
        {
            Pace::CachedExact => {
                if let Some(picture) = service.full_preview_for(&exact_lookup) {
                    self.displayed_picture =
                        Some((cards::CardSource::File(exact_lookup.path.clone()), picture));
                }
                self.requested = None;
                None
            }
            Pace::CachedFast => {
                if let Some(picture) = service.full_preview_for(&fast_lookup) {
                    self.displayed_picture =
                        Some((cards::CardSource::File(fast_lookup.path.clone()), picture));
                }
                self.requested = None;
                Some(hover.decode_due)
            }
            Pace::Send(key, fast) => {
                self.requested = Some(service.request_full_preview(key));
                (fast || !settled).then_some(hover.decode_due)
            }
            Pace::Pending => (!settled).then_some(hover.decode_due),
            Pace::Wait(at) => Some(at.min(hover.decode_due)),
        }
    }
}

fn source_preview_keys(
    source: &Source,
    project_dir: Option<&Path>,
    time: TimeUs,
) -> (cards::PreviewKey, cards::PreviewKey) {
    let path = list::asset_path(&source.asset, project_dir);
    let exact = cards::PreviewKey {
        path,
        source: source.snapshot.identity(),
        time,
        fast: false,
        max_width: cards::PREVIEW_FAST_MAX_WIDTH,
        max_height: cards::PREVIEW_FAST_MAX_HEIGHT,
    };
    let fast = cards::PreviewKey {
        time: time.div_euclid(FAST_BUCKET_US) * FAST_BUCKET_US,
        fast: true,
        ..exact.clone()
    };
    (exact, fast)
}

impl Widget<Message, Theme, iced::Renderer> for SourceScrubber<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ScrubState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ScrubState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(18.0 * self.0.tokens.ui_scale))
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Fill, self.size().height)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_mut::<ScrubState>();
        let source = self.1.snapshot.identity();
        state.sync_source(source);
        if let Some(action) = canvas::Program::update(self, &mut state.drag, event, bounds, cursor)
        {
            let (message, redraw, status) = action.into_inner();
            shell.request_redraw_at(redraw);
            if let Some(message) = message {
                shell.publish(message);
            }
            if status == iced::event::Status::Captured {
                shell.capture_event();
            }
        }
        match event {
            iced::Event::Mouse(mouse::Event::CursorMoved { position })
                if !state.drag
                    && cursor.is_over(bounds)
                    && self.1.asset.kind == AssetKind::Video =>
            {
                let time = (((position.x - bounds.x) / bounds.width.max(1.0)) as f64
                    * self.1.len as f64)
                    .round() as i64;
                let hover = ScrubHover::moved(
                    state.hover,
                    source,
                    *position,
                    time.clamp(0, self.1.len.saturating_sub(1).max(0)),
                    Instant::now(),
                );
                state.hover = Some(hover);
                shell.request_redraw();
            }
            iced::Event::Mouse(
                mouse::Event::CursorMoved { .. }
                | mouse::Event::CursorLeft
                | mouse::Event::ButtonPressed(mouse::Button::Left),
            ) => {
                if state.hover.take().is_some() || state.requested.is_some() {
                    state.clear_preview();
                    shell.request_redraw();
                }
            }
            iced::Event::Window(iced::window::Event::Unfocused) => {
                if state.hover.take().is_some() || state.requested.is_some() {
                    state.clear_preview();
                    shell.request_redraw();
                }
                if std::mem::take(&mut state.drag) {
                    shell.publish(Message::Browser(Event::CancelScrub));
                    shell.request_redraw();
                }
            }
            iced::Event::Window(iced::window::Event::RedrawRequested(now)) => {
                let Some(hover) = state
                    .hover
                    .filter(|hover| hover.source == source && !state.drag)
                else {
                    return;
                };
                if *now < hover.open_due {
                    shell.request_redraw_at(hover.open_due);
                } else if *now < hover.open_due + FADE_DURATION {
                    shell.request_redraw_at(*now + FRAME_STEP);
                }
                if *now < hover.prefetch_due {
                    shell.request_redraw_at(hover.prefetch_due);
                    return;
                }
                if self.1.asset.kind != AssetKind::Video {
                    return;
                }
                let service = &self.0.browser.cards;
                let path = list::asset_path(&self.1.asset, self.0.project_dir.as_deref());
                if let Some(next) = state.schedule(service, path, hover, *now) {
                    shell.request_redraw_at(next);
                }
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        _: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let drag = tree.state.downcast_ref::<ScrubState>().drag;
        renderer.with_layer(bounds, |renderer| {
            for geometry in canvas::Program::draw(self, &drag, renderer, theme, bounds, cursor) {
                renderer.with_translation(iced::Vector::new(bounds.x, bounds.y), |renderer| {
                    GeometryRenderer::draw_geometry(renderer, geometry);
                });
            }
        });
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        _: &iced::Renderer,
        _: &Rectangle,
        translation: iced::Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, iced::Renderer>> {
        let state = tree.state.downcast_ref::<ScrubState>();
        let hover = state.hover?;
        let now = Instant::now();
        if state.drag || !hover.visible(self.1.snapshot.identity(), now) {
            return None;
        }
        let service = &self.0.browser.cards;
        let (exact, fast) = source_preview_keys(self.1, self.0.project_dir.as_deref(), hover.time);
        let picture = service
            .full_preview_for(&exact)
            .or_else(|| service.full_preview_for(&fast))
            .or_else(|| {
                state
                    .displayed_picture
                    .as_ref()
                    .map(|(_, picture)| picture.clone())
            });
        Some(overlay::Element::new(Box::new(ScrubPreview {
            anchor: Point::new(hover.point.x, layout.bounds().y) + translation,
            time: hover.time,
            picture,
            opacity: hover.opacity(now).clamp(0.0, 1.0),
            tokens: &self.0.tokens,
        })))
    }
}

struct ScrubPreview<'a> {
    anchor: Point,
    time: i64,
    picture: Option<cards::Picture>,
    opacity: f32,
    tokens: &'a ThemeTokens,
}

impl Overlay<Message, Theme, iced::Renderer> for ScrubPreview<'_> {
    fn layout(&mut self, _: &iced::Renderer, bounds: Size) -> layout::Node {
        let scale = self.tokens.ui_scale;
        let width = (192.0 * scale)
            .min(bounds.width)
            .min(((bounds.height - 22.0 * scale).max(0.0) * 16.0 / 9.0).max(0.0));
        let height = (width * 9.0 / 16.0 + 22.0 * scale).min(bounds.height);
        layout::Node::new(Size::new(width, height)).move_to(Point::new(
            (self.anchor.x - width / 2.0).clamp(0.0, (bounds.width - width).max(0.0)),
            (self.anchor.y - height - 4.0 * scale).clamp(0.0, (bounds.height - height).max(0.0)),
        ))
    }

    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        _: &Theme,
        _: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
    ) {
        let bounds = layout.bounds();
        let scale = self.tokens.ui_scale;
        let height = bounds.width * 9.0 / 16.0;
        let ui = &self.tokens.ui;
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds,
                border: iced::Border {
                    color: ui.border_strong.to_iced().scale_alpha(self.opacity),
                    width: scale,
                    radius: self.tokens.metrics.radius_md.into(),
                },
                shadow: iced::Shadow {
                    color: self
                        .tokens
                        .viewport_background(true)
                        .to_iced()
                        .scale_alpha(0.35 * self.opacity),
                    offset: iced::Vector::new(0.0, 3.0 * scale),
                    blur_radius: 10.0 * scale,
                },
                ..Default::default()
            },
            ui.context_menu_bg.to_iced().scale_alpha(self.opacity),
        );
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let milliseconds = self.time / 1000;
        let label = format!(
            "{:02}:{:02}.{:03}",
            milliseconds / 60_000,
            milliseconds / 1000 % 60,
            milliseconds % 1000
        );
        let estimated = elided::measure_text(&label, 11.0 * scale, fonts::GEIST_MONO);
        list::draw_text_line(
            &mut frame,
            &label,
            Point::new((bounds.width - estimated) * 0.5, height + 3.0 * scale),
            bounds.width,
            11.0 * scale,
            fonts::GEIST_MONO,
            ui.text_primary.to_iced().scale_alpha(self.opacity),
        );
        let content = Rectangle {
            x: bounds.x + 2.0 * scale,
            y: bounds.y + 2.0 * scale,
            width: (bounds.width - 4.0 * scale).max(0.0),
            height: (height - 2.0 * scale).max(0.0),
        };
        if self.picture.is_none() {
            let icon_scale = (content.height / 40.0).max(scale);
            let size = 16.0 * icon_scale;
            let origin = Point::new(
                content.x - bounds.x + (content.width - size) * 0.5,
                content.y - bounds.y + (content.height - size) * 0.5,
            );
            list::asset_icon(
                &mut frame,
                AssetKind::Video,
                origin,
                icon_scale,
                self.tokens,
            );
        }
        renderer.with_layer(bounds, |renderer| {
            renderer.with_translation(iced::Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, frame.into_geometry())
            });
            if let Some(picture) = &self.picture {
                picture.draw(renderer, content, self.opacity);
            }
        });
    }
}

#[cfg(test)]
mod layout_probe {
    use super::*;
    #[derive(Default)]
    pub(crate) struct PlayerTag;
    #[derive(Default)]
    pub(crate) struct SourceControlsTag;
    #[derive(Default)]
    pub(crate) struct SourceButtonsTag;
    #[derive(Default)]
    pub(crate) struct SourceScrubberTag;
    #[derive(Default)]
    pub(crate) struct SourceTimecodeTag;
    #[derive(Default)]
    pub(crate) struct TimelineAreaTag;

    pub(crate) struct Tagged<'a, T> {
        content: Element<'a, Message>,
        marker: std::marker::PhantomData<T>,
    }

    impl<'a, T> Tagged<'a, T> {
        pub(crate) fn new(content: impl Into<Element<'a, Message>>) -> Self {
            Self {
                content: content.into(),
                marker: std::marker::PhantomData,
            }
        }
    }

    impl<T: 'static> Widget<Message, Theme, iced::Renderer> for Tagged<'_, T> {
        fn tag(&self) -> tree::Tag {
            tree::Tag::of::<T>()
        }

        fn state(&self) -> tree::State {
            tree::State::None
        }

        fn children(&self) -> Vec<Tree> {
            vec![Tree::new(&self.content)]
        }

        fn diff(&self, tree: &mut Tree) {
            tree.diff_children(std::slice::from_ref(&self.content));
        }

        fn size(&self) -> Size<Length> {
            self.content.as_widget().size()
        }

        fn layout(
            &mut self,
            tree: &mut Tree,
            renderer: &iced::Renderer,
            limits: &layout::Limits,
        ) -> layout::Node {
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, limits)
        }

        fn operate(
            &mut self,
            tree: &mut Tree,
            layout: Layout<'_>,
            renderer: &iced::Renderer,
            operation: &mut dyn iced::advanced::widget::Operation,
        ) {
            operation.custom(None, layout.bounds(), &mut self.marker);
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                layout,
                renderer,
                operation,
            );
        }

        fn update(
            &mut self,
            tree: &mut Tree,
            event: &iced::Event,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            renderer: &iced::Renderer,
            clipboard: &mut dyn Clipboard,
            shell: &mut Shell<'_, Message>,
            viewport: &Rectangle,
        ) {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }

        fn mouse_interaction(
            &self,
            tree: &Tree,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            viewport: &Rectangle,
            renderer: &iced::Renderer,
        ) -> mouse::Interaction {
            self.content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            )
        }

        fn draw(
            &self,
            tree: &Tree,
            renderer: &mut iced::Renderer,
            theme: &Theme,
            style: &iced::advanced::renderer::Style,
            layout: Layout<'_>,
            cursor: mouse::Cursor,
            viewport: &Rectangle,
        ) {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
            );
        }

        fn overlay<'b>(
            &'b mut self,
            tree: &'b mut Tree,
            layout: Layout<'b>,
            renderer: &iced::Renderer,
            viewport: &Rectangle,
            translation: iced::Vector,
        ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
            self.content.as_widget_mut().overlay(
                &mut tree.children[0],
                layout,
                renderer,
                viewport,
                translation,
            )
        }
    }
}

#[cfg(test)]
pub(crate) use layout_probe::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn preview_key(path: &str, time: TimeUs, fast: bool) -> cards::PreviewKey {
        cards::PreviewKey {
            path: PathBuf::from(path),
            source: 1,
            time,
            fast,
            max_width: cards::PREVIEW_FAST_MAX_WIDTH,
            max_height: cards::PREVIEW_FAST_MAX_HEIGHT,
        }
    }

    #[test]
    fn moving_inside_scrubber_preserves_open_preview() {
        let now = Instant::now();
        let first = ScrubHover::moved(None, 1, Point::ORIGIN, 0, now);
        assert_eq!(first.prefetch_due, now + HOVER_PREFETCH_DELAY);
        let later = now + HOVER_OPEN_DELAY + Duration::from_millis(5);
        let moved = ScrubHover::moved(Some(first), 1, Point::new(30.0, 4.0), 500_000, later);
        assert!(moved.visible(1, later));
        assert!(moved.decode_due > later);
        assert!(!moved.visible(2, later));
        assert_eq!(moved.time, 500_000);
    }

    #[test]
    fn scrub_pacer_throttles_fast_requests_and_debounces_exact_frame() {
        let start = Instant::now();
        let mut pacer = ScrubPacer::default();
        let exact = preview_key("clip.mp4", 400_000, false);
        let fast = preview_key("clip.mp4", 400_000, true);
        let decode_due = start + HOVER_DEBOUNCE;

        assert!(matches!(
            pacer.step(exact.clone(), fast.clone(), false, false, false, start),
            Pace::Send(key, true) if key == fast
        ));
        assert!(matches!(
            pacer.step(
                exact.clone(),
                fast.clone(),
                false,
                false,
                false,
                start + Duration::from_millis(10)
            ),
            Pace::Pending
        ));
        pacer.mark_done();
        assert!(matches!(
            pacer.step(
                exact.clone(),
                fast.clone(),
                false,
                false,
                false,
                start + Duration::from_millis(12)
            ),
            Pace::Wait(_)
        ));
        assert!(matches!(
            pacer.step(exact.clone(), fast, true, false, false, decode_due),
            Pace::Send(key, false) if key == exact
        ));
    }

    #[test]
    fn scrub_pacer_keeps_fast_in_flight_on_moves_but_cancels_exact() {
        let start = Instant::now();
        let mut pacer = ScrubPacer::default();
        let exact_one = preview_key("clip.mp4", 400_000, false);
        let fast_one = preview_key("clip.mp4", 400_000, true);
        assert!(matches!(
            pacer.step(
                exact_one,
                fast_one.clone(),
                false,
                false,
                false,
                start
            ),
            Pace::Send(key, true) if key == fast_one
        ));

        let moved = start + Duration::from_millis(5);
        let exact_two = preview_key("clip.mp4", 900_000, false);
        let fast_two = preview_key("clip.mp4", 900_000, true);
        assert!(
            !pacer.should_cancel(&exact_two, &fast_two, false, moved),
            "fast decode for the same file must finish instead of being canceled"
        );
        assert_eq!(pacer.in_flight_key(), Some(&fast_one));
        assert!(matches!(
            pacer.step(
                exact_two.clone(),
                fast_two.clone(),
                false,
                false,
                false,
                moved
            ),
            Pace::Pending
        ));
        pacer.mark_done();
        assert!(matches!(
            pacer.step(
                exact_two.clone(),
                fast_two.clone(),
                false,
                false,
                false,
                moved + Duration::from_millis(1)
            ),
            Pace::Wait(_)
        ));
        let after_throttle = start + FAST_THROTTLE + Duration::from_millis(1);
        assert!(matches!(
            pacer.step(
                exact_two.clone(),
                fast_two.clone(),
                false,
                false,
                false,
                after_throttle
            ),
            Pace::Send(key, true) if key == fast_two
        ));
        assert!(
            pacer.should_cancel(&exact_two, &fast_two, true, after_throttle),
            "settling cancels the in-flight fast decode"
        );
        assert!(pacer.in_flight_is_empty());
        assert!(matches!(
            pacer.step(
                exact_two.clone(),
                fast_two.clone(),
                true,
                false,
                true,
                after_throttle
            ),
            Pace::Send(key, false) if key == exact_two
        ));

        let moved_again = after_throttle + Duration::from_millis(5);
        let exact_three = preview_key("clip.mp4", 1_200_000, false);
        let fast_three = preview_key("clip.mp4", 1_200_000, true);
        assert!(
            pacer.should_cancel(&exact_three, &fast_three, false, moved_again),
            "resuming movement cancels the in-flight exact decode"
        );
        assert!(pacer.in_flight_is_empty());

        let other_exact = preview_key("other.mp4", 1_200_000, false);
        let other_fast = preview_key("other.mp4", 1_200_000, true);
        pacer.next_fast = None;
        let _ = pacer.step(
            exact_three.clone(),
            fast_three.clone(),
            false,
            false,
            false,
            moved_again,
        );
        assert!(
            pacer.should_cancel(&other_exact, &other_fast, false, moved_again),
            "changing files cancels an in-flight fast decode immediately"
        );
    }

    #[test]
    fn source_change_clears_preview_state() {
        let now = Instant::now();
        let mut state = ScrubState {
            source: 7,
            displayed_picture: Some((
                cards::CardSource::File(PathBuf::from("clip.mp4")),
                cards::test_picture(),
            )),
            hover: Some(ScrubHover::moved(None, 7, Point::ORIGIN, 0, now)),
            ..Default::default()
        };
        state.pacer.next_fast = Some(now);
        assert!(!state.sync_source(7));
        assert!(state.sync_source(8));
        assert!(state.displayed_picture.is_none());
        assert!(state.hover.is_none());
        assert!(state.pacer.next_fast.is_none());
    }

    #[test]
    fn unimported_sources_with_same_asset_id_use_distinct_preview_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        let metadata = kerframe_core::AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        };
        let first = Source::new(
            Asset::new(
                "browser".into(),
                AssetKind::Video,
                "first.mp4",
                "/tmp/first.mp4",
                metadata.clone(),
            ),
            CanvasSettings::default(),
        )?;
        let second = Source::new(
            Asset::new(
                "browser".into(),
                AssetKind::Video,
                "second.mp4",
                "/tmp/second.mp4",
                metadata,
            ),
            CanvasSettings::default(),
        )?;
        let (exact_a, fast_a) = source_preview_keys(&first, None, 1_250_000);
        let (exact_b, fast_b) = source_preview_keys(&second, None, 1_250_000);
        assert_ne!(exact_a.source, exact_b.source);
        assert_ne!(exact_a.path, exact_b.path);
        assert_ne!(fast_a, fast_b);
        assert_ne!(exact_a, exact_b);
        assert_eq!(fast_a.time, 1_200_000);
        Ok(())
    }
}
