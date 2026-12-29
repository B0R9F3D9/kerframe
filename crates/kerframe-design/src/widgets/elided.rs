use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::text::{self, Paragraph, Text};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Overlay, renderer};
use iced::widget::container;
use iced::{
    Color, Element, Length, Pixels, Point, Rectangle, Size, Vector, alignment, mouse, overlay,
};
use unicode_segmentation::UnicodeSegmentation;

type IcedParagraph = <iced::Renderer as text::Renderer>::Paragraph;

pub const TOOLTIP_DELAY: Duration = Duration::from_millis(450);

#[derive(Clone)]
pub struct TooltipConfig {
    font: iced::Font,
    size: f32,
    color: Color,
    style: container::Style,
    padding: f32,
    gap: f32,
    delay: Duration,
}

impl TooltipConfig {
    pub fn new(
        font: iced::Font,
        size: f32,
        color: Color,
        style: container::Style,
        padding: f32,
        gap: f32,
    ) -> Self {
        Self {
            font,
            size,
            color,
            style,
            padding,
            gap,
            delay: TOOLTIP_DELAY,
        }
    }

    #[cfg(test)]
    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

#[derive(Clone, Copy, Default)]
enum HoverState {
    #[default]
    Idle,
    Hovered {
        at: Instant,
    },
    Open,
}

#[derive(Default)]
struct ElidedState {
    source: String,
    content: String,
    bounded: bool,
    max_width: f32,
    size: f32,
    font: Option<iced::Font>,
    height: f32,
    display_width: f32,
    truncated: bool,
    full_paragraph: Option<IcedParagraph>,
    ellipsis_width: f32,
    paragraph: Option<IcedParagraph>,
    tooltip_paragraph: Option<IcedParagraph>,
    tooltip_source: String,
    tooltip_max_width: f32,
    tooltip_size: f32,
    tooltip_font: Option<iced::Font>,
    hover: HoverState,
}

/// Single-line text clipped at a character boundary with a trailing ellipsis.
pub struct ElidedText {
    text: String,
    single_line: String,
    size: f32,
    font: iced::Font,
    color: Color,
    tooltip: Option<TooltipConfig>,
}

fn normalize_single_line(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                output.push(' ');
            }
            '\n' => output.push(' '),
            _ => output.push(ch),
        }
    }
    output
}

impl ElidedText {
    pub fn new(text: impl Into<String>, size: f32, font: iced::Font, color: Color) -> Self {
        let text = text.into();
        let single_line = normalize_single_line(&text);
        Self {
            text,
            single_line,
            size,
            font,
            color,
            tooltip: None,
        }
    }

    pub fn with_tooltip(mut self, tooltip: TooltipConfig) -> Self {
        self.tooltip = Some(tooltip);
        self
    }

    fn rebuild_state(
        &self,
        state: &mut ElidedState,
        bounded: bool,
        bounded_width: f32,
        line_bounds: f32,
        full_changed: bool,
    ) {
        if full_changed {
            let full = build_paragraph(
                &self.single_line,
                full_bounds_for(self.size),
                self.size,
                self.font,
                alignment::Vertical::Top,
                text::Wrapping::None,
            );
            state.ellipsis_width = measure_text("…", self.size, self.font);
            state.full_paragraph = Some(full);
        }
        let Some(full) = state.full_paragraph.as_ref() else {
            return;
        };
        let full_width = full.min_bounds().width;
        let (content, display_width, truncated, paragraph) =
            if !bounded || full_width <= bounded_width {
                (self.single_line.clone(), full_width, false, full.clone())
            } else if state.ellipsis_width > bounded_width {
                (
                    String::new(),
                    0.0,
                    true,
                    build_paragraph(
                        "",
                        Size::new(bounded_width.max(1.0), line_bounds),
                        self.size,
                        self.font,
                        alignment::Vertical::Top,
                        text::Wrapping::None,
                    ),
                )
            } else {
                let bounds = Size::new(bounded_width.max(1.0), line_bounds);
                let mut content = elided_candidate(
                    &self.single_line,
                    full,
                    bounded_width - state.ellipsis_width,
                );
                let mut paragraph = build_paragraph(
                    &content,
                    bounds,
                    self.size,
                    self.font,
                    alignment::Vertical::Top,
                    text::Wrapping::None,
                );
                while paragraph.min_bounds().width > bounded_width && content != "…" {
                    let prefix = &content[..content.len().saturating_sub("…".len())];
                    let shorter = remove_last_grapheme(prefix).trim_end();
                    content = format!("{shorter}…");
                    paragraph = build_paragraph(
                        &content,
                        bounds,
                        self.size,
                        self.font,
                        alignment::Vertical::Top,
                        text::Wrapping::None,
                    );
                }
                let width = paragraph.min_bounds().width.min(bounded_width);
                (content, width, true, paragraph)
            };
        state.height = paragraph.min_bounds().height.max(1.0);
        state.display_width = display_width.max(0.0);
        state.truncated = truncated;
        state.source.clone_from(&self.single_line);
        state.content = content;
        state.bounded = bounded;
        state.max_width = bounded_width;
        state.size = self.size;
        state.font = Some(self.font);
        state.paragraph = Some(paragraph);
    }
}

fn line_bounds_for(size: f32) -> f32 {
    (size * 2.0).max(1.0)
}

fn full_bounds_for(size: f32) -> Size {
    Size::new(1_000_000.0, line_bounds_for(size))
}

fn build_paragraph(
    content: &str,
    bounds: Size,
    size: f32,
    font: iced::Font,
    align_y: alignment::Vertical,
    wrapping: text::Wrapping,
) -> IcedParagraph {
    <IcedParagraph as Paragraph>::with_text(Text {
        content,
        bounds,
        size: Pixels(size),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y,
        shaping: text::Shaping::Advanced,
        wrapping,
    })
}

thread_local! {
    static MEASURE_CACHE: RefCell<BTreeMap<(u64, usize, u32, usize), f32>> =
        const { RefCell::new(BTreeMap::new()) };
}

pub fn measure_text(content: &str, size: f32, font: iced::Font) -> f32 {
    if content.is_empty() {
        return 0.0;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    iced_wgpu::graphics::text::version().hash(&mut hasher);
    content.hash(&mut hasher);
    font.hash(&mut hasher);
    let key = (
        hasher.finish(),
        content.len(),
        size.to_bits(),
        content.chars().count(),
    );
    if let Some(width) = MEASURE_CACHE.with(|cache| cache.borrow().get(&key).copied()) {
        return width;
    }
    let paragraph = build_paragraph(
        content,
        full_bounds_for(size),
        size,
        font,
        alignment::Vertical::Top,
        text::Wrapping::None,
    );
    let width = paragraph.min_bounds().width;
    MEASURE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 2048 {
            cache.clear();
        }
        cache.insert(key, width);
    });
    width
}

fn grapheme_boundary_at_or_before(source: &str, byte_limit: usize) -> usize {
    let mut boundary = 0;
    for (start, grapheme) in source.grapheme_indices(true) {
        let end = start + grapheme.len();
        if end <= byte_limit {
            boundary = end;
        } else {
            break;
        }
    }
    boundary
}

fn remove_last_grapheme(prefix: &str) -> &str {
    prefix
        .grapheme_indices(true)
        .next_back()
        .map_or("", |(index, _)| &prefix[..index])
}

fn elided_candidate(source: &str, full: &IcedParagraph, available: f32) -> String {
    let byte_limit = if !available.is_finite() || available <= 0.0 {
        0
    } else {
        full.hit_test(Point::new(available, 0.0))
            .map_or(source.len(), text::Hit::cursor)
            .min(source.len())
    };
    let boundary = grapheme_boundary_at_or_before(source, byte_limit);
    let prefix = source[..boundary].trim_end();
    let mut output = String::with_capacity(prefix.len() + "…".len());
    output.push_str(prefix);
    output.push('…');
    output
}

/// Elides a single line at a grapheme boundary using one full-string shaping pass.
pub fn elide_text(content: &str, size: f32, font: iced::Font, max_width: f32) -> String {
    if max_width <= 0.0 || content.is_empty() {
        return String::new();
    }
    let full = build_paragraph(
        content,
        full_bounds_for(size),
        size,
        font,
        alignment::Vertical::Top,
        text::Wrapping::None,
    );
    if full.min_bounds().width <= max_width {
        return content.to_owned();
    }
    let ellipsis_width = measure_text("…", size, font);
    if ellipsis_width > max_width {
        return String::new();
    }
    let mut candidate = elided_candidate(content, &full, max_width - ellipsis_width);
    loop {
        let width = measure_text(&candidate, size, font);
        if width <= max_width || candidate == "…" {
            return candidate;
        }
        let prefix = &candidate[..candidate.len().saturating_sub("…".len())];
        let shorter = remove_last_grapheme(prefix).trim_end();
        let mut next = String::with_capacity(shorter.len() + "…".len());
        next.push_str(shorter);
        next.push('…');
        candidate = next;
    }
}

impl<Message, Theme> Widget<Message, Theme, iced::Renderer> for ElidedText
where
    Message: 'static,
{
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ElidedState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ElidedState::default())
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<ElidedState>();
        let requested = limits.max().width;
        let bounded = requested.is_finite();
        let bounded_width = if bounded { requested.max(0.0) } else { 0.0 };
        let line_bounds = line_bounds_for(self.size);
        let meta_bounds = if bounded {
            Size::new(bounded_width.max(1.0), line_bounds)
        } else {
            Size::new(state.display_width.max(1.0), line_bounds)
        };
        let meta = Text {
            content: (),
            bounds: meta_bounds,
            size: Pixels(self.size),
            line_height: text::LineHeight::default(),
            font: self.font,
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        };
        let source_changed = state.source != self.single_line
            || state.size != self.size
            || state.font != Some(self.font);
        let bounds_changed = state.bounded != bounded
            || (bounded && (state.max_width - bounded_width).abs() > f32::EPSILON);
        let font_changed = state
            .paragraph
            .as_ref()
            .is_some_and(|paragraph| matches!(paragraph.compare(meta), text::Difference::Shape));
        if state.paragraph.is_none() || source_changed || bounds_changed || font_changed {
            let full_changed = source_changed || font_changed || state.full_paragraph.is_none();
            self.rebuild_state(state, bounded, bounded_width, line_bounds, full_changed);
            state.hover = HoverState::Idle;
        }
        layout::Node::new(limits.resolve(
            Length::Shrink,
            Length::Shrink,
            Size::new(state.display_width.max(0.0), state.height.max(1.0)),
        ))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let Some(tooltip) = self.tooltip.as_ref() else {
            return;
        };
        let state = tree.state.downcast_mut::<ElidedState>();
        if matches!(event, iced::Event::Window(iced::window::Event::Unfocused)) {
            if !matches!(state.hover, HoverState::Idle) {
                let was_open = matches!(state.hover, HoverState::Open);
                state.hover = HoverState::Idle;
                shell.invalidate_layout();
                if was_open {
                    shell.request_redraw();
                }
            }
            return;
        }
        if !state.truncated || state.display_width <= 0.0 {
            if !matches!(state.hover, HoverState::Idle) {
                state.hover = HoverState::Idle;
                shell.invalidate_layout();
            }
            return;
        }
        if !matches!(
            event,
            iced::Event::Mouse(_) | iced::Event::Window(iced::window::Event::RedrawRequested(_))
        ) {
            return;
        }
        let now = Instant::now();
        let bounds = layout.bounds();
        let text_bounds = Rectangle {
            x: bounds.x,
            y: bounds.y,
            width: state.display_width,
            height: bounds.height,
        };
        let over = cursor
            .position()
            .filter(|position| viewport.contains(*position))
            .filter(|position| text_bounds.contains(*position));
        match (state.hover, over) {
            (HoverState::Idle, Some(_)) => {
                state.hover = HoverState::Hovered { at: now };
                shell.request_redraw_at(now + tooltip.delay);
            }
            (HoverState::Hovered { .. }, None) => {
                state.hover = HoverState::Idle;
            }
            (HoverState::Hovered { at }, Some(_))
                if now.saturating_duration_since(at) < tooltip.delay =>
            {
                shell.request_redraw_at(
                    now + tooltip
                        .delay
                        .saturating_sub(now.saturating_duration_since(at)),
                );
            }
            (HoverState::Hovered { .. }, Some(_)) => {
                state.hover = HoverState::Open;
                shell.invalidate_layout();
                shell.request_redraw();
            }
            (HoverState::Open, Some(_)) => {}
            (HoverState::Open, None) => {
                state.hover = HoverState::Idle;
                shell.invalidate_layout();
                if !matches!(
                    event,
                    iced::Event::Window(iced::window::Event::RedrawRequested(_))
                ) {
                    shell.request_redraw();
                }
            }
            (HoverState::Idle, None) => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::text::Renderer as _;
        let state = tree.state.downcast_ref::<ElidedState>();
        let Some(paragraph) = state.paragraph.as_ref() else {
            return;
        };
        let bounds = layout.bounds();
        let anchor = bounds.anchor(
            paragraph.min_bounds(),
            paragraph.align_x(),
            paragraph.align_y(),
        );
        renderer.fill_paragraph(paragraph, anchor, self.color, *viewport);
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        let state = tree.state.downcast_ref::<ElidedState>();
        operation.text(None, layout.bounds(), state.content.as_str());
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let tooltip = self.tooltip.clone()?;
        let state = tree.state.downcast_mut::<ElidedState>();
        if !state.truncated || !matches!(state.hover, HoverState::Open) {
            return None;
        }
        let bounds = layout.bounds();
        let position = bounds.position() + translation;
        let max_text_width = (viewport.width - tooltip.padding * 2.0).max(1.0);
        let tooltip_bounds = Size::new(max_text_width, 100_000.0);
        let meta = Text {
            content: (),
            bounds: tooltip_bounds,
            size: Pixels(tooltip.size),
            line_height: text::LineHeight::default(),
            font: tooltip.font,
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::WordOrGlyph,
        };
        let cache_miss = state.tooltip_paragraph.is_none()
            || state.tooltip_source != self.text
            || state.tooltip_size != tooltip.size
            || state.tooltip_font != Some(tooltip.font)
            || (state.tooltip_max_width - max_text_width).abs() > f32::EPSILON
            || state.tooltip_paragraph.as_ref().is_some_and(|paragraph| {
                !matches!(paragraph.compare(meta), text::Difference::None)
            });
        if cache_miss {
            let paragraph = build_paragraph(
                &self.text,
                tooltip_bounds,
                tooltip.size,
                tooltip.font,
                alignment::Vertical::Top,
                text::Wrapping::WordOrGlyph,
            );
            state.tooltip_paragraph = Some(paragraph);
            state.tooltip_source.clone_from(&self.text);
            state.tooltip_max_width = max_text_width;
            state.tooltip_size = tooltip.size;
            state.tooltip_font = Some(tooltip.font);
        }
        // The renderer records paragraphs weakly, so keep an owned paragraph in the
        // persistent widget tree until the frame is submitted.
        let paragraph = state.tooltip_paragraph.as_ref()?.clone();
        Some(overlay::Element::new(Box::new(TooltipOverlay {
            tooltip,
            anchor: Rectangle {
                x: position.x,
                y: position.y,
                width: bounds.width,
                height: bounds.height,
            },
            paragraph,
            bounds: viewport.size(),
            max_text_width,
        })))
    }
}

struct TooltipOverlay {
    tooltip: TooltipConfig,
    anchor: Rectangle,
    paragraph: IcedParagraph,
    bounds: Size,
    max_text_width: f32,
}

impl<Message, Theme> Overlay<Message, Theme, iced::Renderer> for TooltipOverlay {
    fn layout(&mut self, _renderer: &iced::Renderer, bounds: Size) -> layout::Node {
        self.bounds = bounds;
        let padding = self.tooltip.padding;
        let min = self.paragraph.min_bounds();
        let text_width = min.width.clamp(1.0, self.max_text_width);
        let text_height = min.height.max(1.0);
        let box_width = text_width + padding * 2.0;
        let box_height = text_height + padding * 2.0;
        let x_center = self.anchor.x + (self.anchor.width - text_width) / 2.0;
        let mut x = x_center - padding;
        let mut y = self.anchor.y + self.anchor.height + self.tooltip.gap;
        if x < 0.0 {
            x = 0.0;
        } else if x + box_width > bounds.width {
            x = (bounds.width - box_width).max(0.0);
        }
        if y < 0.0 {
            y = 0.0;
        } else if y + box_height > bounds.height {
            y = (bounds.height - box_height).max(0.0);
        }
        layout::Node::new(Size::new(box_width, box_height)).translate(Vector::new(x, y))
    }

    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
    ) {
        use iced::advanced::text::Renderer as _;
        let bounds = layout.bounds();
        container::draw_background(renderer, &self.tooltip.style, bounds);
        renderer.fill_paragraph(
            &self.paragraph,
            Point::new(
                bounds.x + self.tooltip.padding,
                bounds.y + self.tooltip.padding,
            ),
            self.tooltip.color,
            Rectangle::with_size(self.bounds),
        );
    }
}

impl<'a, Message, Theme> From<ElidedText> for Element<'a, Message, Theme, iced::Renderer>
where
    Message: 'a + 'static,
    Theme: 'a,
{
    fn from(widget: ElidedText) -> Self {
        Element::new(widget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::renderer::Headless;
    use std::sync::OnceLock;

    fn fonts() {
        static FONTS: OnceLock<()> = OnceLock::new();
        FONTS.get_or_init(|| {
            if let Ok(mut font_system) = iced::advanced::graphics::text::font_system().write() {
                for font in crate::fonts::EMBEDDED_FONTS {
                    font_system.load_font(std::borrow::Cow::Borrowed(font));
                }
            }
        });
    }

    fn renderer() -> iced::Renderer {
        iced::futures::executor::block_on(iced::Renderer::new(
            crate::fonts::GEIST,
            Pixels(16.),
            Some("tiny-skia"),
        ))
        .expect("renderer")
    }

    type TestElement<'a> = Element<'a, (), (), iced::Renderer>;

    fn layout_element(
        element: &mut TestElement<'_>,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        max_width: f32,
    ) -> layout::Node {
        element.as_widget_mut().layout(
            tree,
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(max_width, 40.0)),
        )
    }

    fn update_element(
        element: &mut TestElement<'_>,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        node: &layout::Node,
        viewport: &Rectangle,
        cursor: mouse::Cursor,
        event: &iced::Event,
    ) -> Vec<()> {
        let mut messages = Vec::new();
        let mut shell = iced::advanced::Shell::new(&mut messages);
        element.as_widget_mut().update(
            tree,
            event,
            Layout::new(node),
            cursor,
            renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            viewport,
        );
        messages
    }

    #[test]
    fn elision_preserves_combining_marks_and_joined_emoji() {
        for cluster in ["é", "👩‍💻"] {
            let source = format!("a{cluster}b");
            let end = 1 + cluster.len();

            for limit in 1..end {
                assert_eq!(grapheme_boundary_at_or_before(&source, limit), 1);
            }
            assert_eq!(grapheme_boundary_at_or_before(&source, end), end);
        }
    }

    #[test]
    fn unbounded_limits_return_finite_natural_width() {
        fonts();
        let renderer = renderer();
        let mut element: TestElement<'_> = ElidedText::new(
            "Audio: no playback device",
            11.0,
            crate::fonts::GEIST_MONO,
            Color::BLACK,
        )
        .into();
        let mut tree = Tree::new(element.as_widget());
        let node = layout_element(&mut element, &mut tree, &renderer, f32::INFINITY);
        assert!(node.size().width.is_finite());
        assert!(node.size().width > 20.0);
        assert_eq!(
            node.size().width,
            measure_text("Audio: no playback device", 11.0, crate::fonts::GEIST_MONO)
        );
    }

    fn tooltip_text(text: &'static str, delay: Option<Duration>) -> TestElement<'static> {
        let style = container::Style::default();
        let mut config = TooltipConfig::new(
            crate::fonts::GEIST_MONO,
            11.0,
            Color::BLACK,
            style,
            4.0,
            4.0,
        );
        if let Some(delay) = delay {
            config = config.with_delay(delay);
        }
        ElidedText::new(text, 11.0, crate::fonts::GEIST_MONO, Color::BLACK)
            .with_tooltip(config)
            .into()
    }

    #[test]
    fn untruncated_text_has_no_overlay() {
        fonts();
        let renderer = renderer();
        let mut untruncated = tooltip_text("Audio: ready", None);
        let mut tree = Tree::new(untruncated.as_widget());
        let node = layout_element(&mut untruncated, &mut tree, &renderer, 400.0);
        let viewport = Rectangle::with_size(Size::new(400.0, 40.0));
        let cursor = mouse::Cursor::Available(Point::new(5.0, node.size().height / 2.0));
        let hover = iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(5.0, 10.0),
        });
        let _ = update_element(
            &mut untruncated,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &hover,
        );
        assert!(
            untruncated
                .as_widget_mut()
                .overlay(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &viewport,
                    Vector::ZERO
                )
                .is_none()
        );
        assert!(matches!(
            tree.state.downcast_ref::<ElidedState>().hover,
            HoverState::Idle
        ));
    }

    #[test]
    fn truncation_requires_delay_and_shows_overlay() {
        fonts();
        let renderer = renderer();
        let mut truncated = tooltip_text(
            "Audio unavailable: very long async device failure message",
            Some(Duration::from_millis(20)),
        );
        let mut tree = Tree::new(truncated.as_widget());
        let node = layout_element(&mut truncated, &mut tree, &renderer, 80.0);
        let viewport = Rectangle::with_size(Size::new(400.0, 40.0));
        assert!(tree.state.downcast_ref::<ElidedState>().truncated);
        let cursor = mouse::Cursor::Available(Point::new(5.0, node.size().height / 2.0));
        let hover = iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(5.0, 10.0),
        });
        let _ = update_element(
            &mut truncated,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &hover,
        );
        assert!(matches!(
            tree.state.downcast_ref::<ElidedState>().hover,
            HoverState::Hovered { .. }
        ));
        assert!(
            truncated
                .as_widget_mut()
                .overlay(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &viewport,
                    Vector::ZERO
                )
                .is_none()
        );
        let HoverState::Hovered { at } = tree.state.downcast_ref::<ElidedState>().hover else {
            panic!("truncated hover must wait for its delay");
        };
        crate::test_support::pause(Duration::from_millis(25));
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(at));
        let _ = update_element(
            &mut truncated,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &redraw,
        );
        assert!(matches!(
            tree.state.downcast_ref::<ElidedState>().hover,
            HoverState::Open
        ));
        assert!(
            truncated
                .as_widget_mut()
                .overlay(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &viewport,
                    Vector::ZERO
                )
                .is_some()
        );
    }

    #[test]
    fn font_generation_change_rebuilds_paragraph() {
        assert_eq!(TOOLTIP_DELAY, Duration::from_millis(450));
        fonts();
        let renderer = renderer();
        let mut element: TestElement<'_> =
            ElidedText::new("Timeline QA", 13.0, crate::fonts::GEIST, Color::BLACK).into();
        let mut tree = Tree::new(element.as_widget());
        let first = layout_element(&mut element, &mut tree, &renderer, 200.0);
        assert!(first.size().width > 0.0);
        let _ = layout_element(&mut element, &mut tree, &renderer, 200.0);
        let meta_for = |paragraph: &IcedParagraph| Text {
            content: (),
            bounds: paragraph.bounds(),
            size: Pixels(13.0),
            line_height: text::LineHeight::default(),
            font: crate::fonts::GEIST,
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        };
        {
            let state = tree.state.downcast_ref::<ElidedState>();
            let paragraph = state.paragraph.as_ref().expect("paragraph");
            assert!(matches!(
                paragraph.compare(meta_for(paragraph)),
                text::Difference::None
            ));
        }
        {
            let mut font_system = iced::advanced::graphics::text::font_system()
                .write()
                .expect("font system");
            font_system.load_font(std::borrow::Cow::Owned(
                crate::fonts::GEIST_MONO_BYTES.to_vec(),
            ));
        }
        {
            let state = tree.state.downcast_ref::<ElidedState>();
            let paragraph = state.paragraph.as_ref().expect("paragraph");
            assert!(matches!(
                paragraph.compare(meta_for(paragraph)),
                text::Difference::Shape
            ));
        }
        let _ = layout_element(&mut element, &mut tree, &renderer, 200.0);
        let state = tree.state.downcast_ref::<ElidedState>();
        let paragraph = state.paragraph.as_ref().expect("paragraph");
        assert!(matches!(
            paragraph.compare(meta_for(paragraph)),
            text::Difference::None
        ));
    }

    #[test]
    fn window_unfocused_closes_open_tooltip() {
        fonts();
        let renderer = renderer();
        let style = container::Style::default();
        let mut element: TestElement<'_> = ElidedText::new(
            "Audio unavailable: very long async device failure message",
            11.0,
            crate::fonts::GEIST_MONO,
            Color::BLACK,
        )
        .with_tooltip(
            TooltipConfig::new(
                crate::fonts::GEIST_MONO,
                11.0,
                Color::BLACK,
                style,
                4.0,
                4.0,
            )
            .with_delay(Duration::from_millis(5)),
        )
        .into();
        let mut tree = Tree::new(element.as_widget());
        let node = layout_element(&mut element, &mut tree, &renderer, 80.0);
        let viewport = Rectangle::with_size(Size::new(400.0, 40.0));
        let cursor = mouse::Cursor::Available(Point::new(5.0, node.size().height / 2.0));
        let hover = iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(5.0, 10.0),
        });
        let _ = update_element(
            &mut element,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &hover,
        );
        let HoverState::Hovered { at } = tree.state.downcast_ref::<ElidedState>().hover else {
            panic!("truncated hover must wait for its delay");
        };
        crate::test_support::pause(Duration::from_millis(10));
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(at));
        let _ = update_element(
            &mut element,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &redraw,
        );
        assert!(matches!(
            tree.state.downcast_ref::<ElidedState>().hover,
            HoverState::Open
        ));
        let _ = update_element(
            &mut element,
            &mut tree,
            &renderer,
            &node,
            &viewport,
            cursor,
            &iced::Event::Window(iced::window::Event::Unfocused),
        );
        assert!(matches!(
            tree.state.downcast_ref::<ElidedState>().hover,
            HoverState::Idle
        ));
        assert!(
            element
                .as_widget_mut()
                .overlay(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &viewport,
                    Vector::ZERO
                )
                .is_none()
        );
    }

    #[test]
    fn minimum_width_constraint_is_respected() {
        fonts();
        let renderer = renderer();
        let mut element: TestElement<'_> =
            ElidedText::new("Hi", 13.0, crate::fonts::GEIST, Color::BLACK).into();
        let mut tree = Tree::new(element.as_widget());
        let limits = layout::Limits::new(Size::ZERO, Size::new(200.0, 40.0)).min_width(100.0);
        let node = element
            .as_widget_mut()
            .layout(&mut tree, &renderer, &limits);
        assert!((node.size().width - 100.0).abs() < f32::EPSILON);
    }

    #[test]
    fn multiline_input_is_normalized_for_single_line_display() {
        fonts();
        let renderer = renderer();
        let mut element: TestElement<'_> = ElidedText::new(
            "Timeline\r\nQA\nProject",
            13.0,
            crate::fonts::GEIST,
            Color::BLACK,
        )
        .into();
        let mut tree = Tree::new(element.as_widget());
        let node = layout_element(&mut element, &mut tree, &renderer, 200.0);
        let state = tree.state.downcast_ref::<ElidedState>();
        assert_eq!(state.content, "Timeline QA Project");
        assert_eq!(state.source, "Timeline QA Project");
        assert!(node.size().height <= 26.0);
    }
}
