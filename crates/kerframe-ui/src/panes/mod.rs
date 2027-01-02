pub mod browser;
pub mod inspector;
pub mod telemetry;
pub mod timeline;
pub mod viewport;

#[derive(Default, Debug, Clone, Copy)]
struct ModifierState {
    alt: bool,
    ctrl: bool,
    shift: bool,
}

impl ModifierState {
    fn sync(&mut self, event: &iced::Event) {
        match event {
            iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)) => {
                self.alt = modifiers.alt();
                self.ctrl = modifiers.control() || modifiers.command();
                self.shift = modifiers.shift();
            }
            iced::Event::Window(iced::window::Event::Unfocused) => *self = Self::default(),
            _ => {}
        }
    }
}

fn local_point(bounds: iced::Rectangle, position: iced::Point) -> iced::Point {
    iced::Point::new(position.x - bounds.x, position.y - bounds.y)
}

fn apply_canvas_action<M>(
    shell: &mut iced::advanced::Shell<'_, M>,
    action: iced::widget::canvas::Action<M>,
) {
    let (message, redraw, status) = action.into_inner();
    shell.request_redraw_at(redraw);
    if let Some(message) = message {
        shell.publish(message);
    }
    if status == iced::event::Status::Captured {
        shell.capture_event();
    }
}
