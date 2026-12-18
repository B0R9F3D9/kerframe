//! Conversion from Kerframe theme tokens to `iced` palettes.

use iced::theme::Palette;

use super::tokens::ThemeTokens;

#[must_use]
pub fn iced_palette(tokens: &ThemeTokens) -> Palette {
    Palette {
        background: tokens.ui.bg_panel.to_iced(),
        text: tokens.ui.text_primary.to_iced(),
        primary: tokens.ui.accent.to_iced(),
        success: tokens.ui.success.to_iced(),
        warning: tokens.ui.warning.to_iced(),
        danger: tokens.ui.danger.to_iced(),
    }
}

#[must_use]
pub fn iced_theme(tokens: &ThemeTokens) -> iced::Theme {
    iced::Theme::custom(tokens.name.clone(), iced_palette(tokens))
}
