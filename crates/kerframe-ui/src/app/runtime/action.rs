//! User-invoked editing actions shared by menus, shortcuts and widgets.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    CopyAttributes,
    PasteAttributes,
    Delete,
    Toggle,
    Forward,
    In,
    Out,
    Clear,
    Close,
    Export,
    ExportStill,
    Whole,
}
