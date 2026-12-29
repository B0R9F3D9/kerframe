//! Compact drag/scrub/wheel numeric channel field for the color picker.

use std::marker::PhantomData;
use std::sync::Arc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{Element, Length, Rectangle, Size, Theme, mouse};

use super::{ChannelId, ChannelMode, ColorPickerEvent, Hsva};
use crate::theme::ThemeTokens;
use crate::widgets::scrub_number::{ScrubNumber, ScrubNumberEvent};

#[must_use]
pub fn channel_input_id(channel: ChannelId) -> iced::widget::Id {
    iced::widget::Id::from(format!("color-picker-channel:{}", channel.label()))
}

fn channel_bounds(channel: ChannelId, mode: ChannelMode) -> (f32, f32) {
    match (mode, channel) {
        (ChannelMode::Rgb, ChannelId::R | ChannelId::G | ChannelId::B) => (0.0, 255.0),
        (ChannelMode::Hsv, ChannelId::H) => (0.0, 360.0),
        (_, ChannelId::A | ChannelId::S | ChannelId::V) => (0.0, 100.0),
        _ => (0.0, 255.0),
    }
}

pub struct ChannelField<'a, M, Target> {
    inner: ScrubNumber<'a, M>,
    _target: PhantomData<fn() -> Target>,
}

impl<'a, M: 'a, Target: 'a> ChannelField<'a, M, Target> {
    #[must_use]
    pub fn new(
        tokens: &'a ThemeTokens,
        channel: ChannelId,
        mode: ChannelMode,
        hsva: Hsva,
        value: f32,
        editing: bool,
        input: Element<'a, M>,
        on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
    ) -> Self {
        let (min, max) = channel_bounds(channel, mode);
        let mapped: Arc<dyn Fn(ScrubNumberEvent) -> M + Send + Sync + 'a> =
            Arc::new(move |event: ScrubNumberEvent| match event {
                ScrubNumberEvent::Preview { value } => {
                    (on_event)(ColorPickerEvent::ChannelPreview {
                        channel,
                        hsva: channel.apply_display_value(hsva, mode, value),
                    })
                }
                ScrubNumberEvent::Commit { value, gesture } => {
                    (on_event)(ColorPickerEvent::ChannelCommit {
                        channel,
                        hsva: channel.apply_display_value(hsva, mode, value),
                        gesture,
                    })
                }
                ScrubNumberEvent::Cancel => (on_event)(ColorPickerEvent::ChannelCancel),
                ScrubNumberEvent::BeginText => {
                    (on_event)(ColorPickerEvent::ChannelBeginText { channel })
                }
                ScrubNumberEvent::TextCancel => (on_event)(ColorPickerEvent::ChannelTextCancel),
                ScrubNumberEvent::TextSubmit => {
                    (on_event)(ColorPickerEvent::ChannelTextSubmit { channel })
                }
            });
        Self {
            inner: ScrubNumber {
                tokens,
                label: channel.label(),
                value,
                min,
                max,
                step_per_pixel: channel.step_per_pixel(mode),
                wheel_step: 1.0,
                quantization: 1.0,
                decimals: 0,
                editing,
                input,
                on_event: mapped,
            },
            _target: PhantomData,
        }
    }
}

impl<M, Target> Widget<M, Theme, iced::Renderer> for ChannelField<'_, M, Target> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.inner.tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.inner.state()
    }

    fn children(&self) -> Vec<Tree> {
        self.inner.children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.inner.diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.inner.size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.inner.layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.inner.operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.inner.update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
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
        self.inner
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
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
        self.inner
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }
}
