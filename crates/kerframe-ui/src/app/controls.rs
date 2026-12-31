//! App-bound adapters over the standalone design controls.

use iced::widget::button;
use iced::{Element, Length};
use kerframe_design::icons::Icon;
use kerframe_design::style;
use kerframe_design::widgets::controls;
use kerframe_design::widgets::controls::{ButtonSize, ButtonVariant};

use crate::app::App;
use crate::app::Message;

impl App {
    pub(crate) fn playback_button(&self) -> Element<'_, Message> {
        let playing = self.transport.is_playing();
        let (icon, label) = if playing {
            (Icon::Pause, "Pause")
        } else {
            (Icon::Play, "Play")
        };

        self.icon_tooltip(
            self.compact_icon(icon, playing, Message::TogglePlayback),
            label,
        )
    }

    pub(crate) fn compact_icon(
        &self,
        icon: Icon,
        active: bool,
        msg: Message,
    ) -> Element<'_, Message> {
        controls::compact_icon(&self.tokens, icon, active, msg)
    }

    pub(crate) fn compact_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::compact_button(&self.tokens, label, active, msg)
    }

    pub(crate) fn icon_tooltip<'a>(
        &'a self,
        content: impl Into<Element<'a, Message>>,
        label: impl Into<String>,
    ) -> Element<'a, Message> {
        controls::icon_tooltip(&self.tokens, content, label)
    }

    pub(crate) fn segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::segment_button(&self.tokens, label, active, msg)
    }

    pub(crate) fn segment_button_enabled<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
        tip: impl Into<String>,
    ) -> Element<'a, Message> {
        controls::segment_button_enabled(&self.tokens, label, active, enabled, msg, tip)
    }

    pub(crate) fn bypass_fx_button<'a>(
        &'a self,
        active: bool,
        enabled: bool,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let label = if active { "Bypass FX" } else { "FX" };
        let control = button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            Some(kerframe_design::fonts::GEIST),
            false,
        ))
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press_maybe(enabled.then_some(Message::ToggleBypassAllFx))
        .style(move |_, status| {
            let status = if enabled {
                status
            } else {
                button::Status::Disabled
            };
            style::button_warning_toggle(&self.tokens, active, status)
        });
        self.icon_tooltip(
            control,
            if active {
                "Bypass All FX: on (preview only)"
            } else {
                "Bypass All FX: off (preview only)"
            },
        )
    }

    pub(crate) fn control_button<'a>(
        &'a self,
        label: &'a str,
        variant: ButtonVariant,
        size: ButtonSize,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::control_button(&self.tokens, label, variant, size, enabled, msg)
    }

    pub(crate) fn segment<'a>(&'a self, items: Element<'a, Message>) -> Element<'a, Message> {
        controls::segment(&self.tokens, items)
    }

    pub(crate) fn owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::owned_compact_button(&self.tokens, label, active, msg)
    }
}

impl App {
    pub(crate) fn menu_hint(label: &str, hint_override: Option<&str>) -> String {
        if let Some(hint) = hint_override {
            return hint.to_owned();
        }
        let key = match label {
            "New Project" => "N",
            "Open…" => "O",
            "Save" => "S",
            "Save As…" => "⇧S",
            "Undo" => "Z",
            "Redo" => "⇧Z",
            "Copy" => "C",
            "Cut" => "X",
            "Paste" => "V",
            _ => "",
        };
        if key.is_empty() {
            match label {
                "Set In" => "I",
                "Set Out" => "O",
                "Add Marker" => "M",
                "Enable / Disable" => "D",
                "Delete" => "Del",
                _ => "",
            }
            .to_owned()
        } else if cfg!(target_os = "macos") {
            format!("⌘{key}")
        } else {
            format!("Ctrl+{}", key.replace('⇧', "Shift+"))
        }
    }
}

struct ScrolledRightClickArea<'a, Message> {
    track_top: f32,
    content: Element<'a, Message>,
    on_right_press: Box<dyn Fn(iced::Point) -> Message + 'a>,
}

impl<Message> iced::advanced::Widget<Message, iced::Theme, iced::Renderer>
    for ScrolledRightClickArea<'_, Message>
{
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::of::<ScrollClickState>()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::new(ScrollClickState)
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> iced::Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &iced::Rectangle,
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
        if shell.is_event_captured() {
            return;
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
                iced::mouse::Button::Right
            ))
        ) && cursor.is_over(layout.bounds())
            && let Some(position) = cursor.position()
        {
            if !viewport.contains(position) || !position.x.is_finite() || !position.y.is_finite() {
                return;
            }
            let origin = layout.bounds().y - self.track_top;
            let scroll_y = (viewport.y - origin).max(0.);
            shell.publish((self.on_right_press)(
                position - iced::Vector::new(0., scroll_y),
            ));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
        renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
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
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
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
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &iced::Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[derive(Default)]
struct ScrollClickState;

pub(crate) fn scrolled_right_click_area<'a, Message: 'a>(
    track_top: f32,
    content: impl Into<Element<'a, Message>>,
    on_right_press: impl Fn(iced::Point) -> Message + 'a,
) -> Element<'a, Message> {
    Element::new(ScrolledRightClickArea {
        track_top,
        content: content.into(),
        on_right_press: Box::new(on_right_press),
    })
}
