//! Command palette events.

#[derive(Clone, Debug, PartialEq)]
pub enum CommandPaletteEvent {
    Toggle,
    Close,
    Query(String),
    Move(i32),
    Edge(bool),
    Scroll(f32),
    Run,
    Click(String),
    Rebind,
}
