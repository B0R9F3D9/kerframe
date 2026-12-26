//! Appearance & Typography tab: theme, scale, fonts, timeline display and favorites.

use iced::Element;
use iced::widget::{Column, button, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;
use kerframe_core::WaveformStyle;

pub(super) fn view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;

    let mut themes = state.theme_ids.clone();
    if !themes.iter().any(|id| id == &settings.theme) {
        themes.push(settings.theme.clone());
    }
    let appearance = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Theme",
            "Built-in and user themes from the theme directory.",
            layout::pick(
                tokens,
                themes,
                Some(settings.theme.clone()),
                SettingsMessage::SetTheme,
                190.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Lock viewport neutral",
            "Keep the player background neutral instead of the theme viewport color.",
            layout::toggle(
                tokens,
                settings.lock_viewport_neutral,
                SettingsMessage::SetLockViewportNeutral(!settings.lock_viewport_neutral),
            ),
        ))
        .push(layout::row(
            tokens,
            "UI scale",
            "Effective UI scale, range 0.5–4.0; clears Canvas caches immediately.",
            layout::text_field(state, tokens, SettingsField::UiScale, "1.0", 140.0),
        ))
        .push(layout::row(
            tokens,
            "UI font",
            "Empty uses embedded Geist; otherwise a loaded/system family name.",
            layout::text_field(state, tokens, SettingsField::UiFont, "Geist", 180.0),
        ))
        .push(layout::row(
            tokens,
            "Mono font",
            "Empty uses embedded Geist Mono.",
            layout::text_field(state, tokens, SettingsField::MonoFont, "Geist Mono", 180.0),
        ))
        .push(layout::row(
            tokens,
            "Base font size",
            "Base typography size in pixels (9–24).",
            layout::text_field(state, tokens, SettingsField::BaseFontSize, "12.0", 140.0),
        ))
        .into();

    let timeline = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Timeline thumbnails",
            "Decode and show filmstrip thumbnails for video/image clips.",
            layout::toggle(
                tokens,
                settings.appearance.show_timeline_thumbnails,
                SettingsMessage::SetShowTimelineThumbnails(
                    !settings.appearance.show_timeline_thumbnails,
                ),
            ),
        ))
        .push(layout::row(
            tokens,
            "Clip badges",
            "Draw FX, proxy, audio and status badges on timeline clips.",
            layout::toggle(
                tokens,
                settings.appearance.show_clip_badges,
                SettingsMessage::SetShowClipBadges(!settings.appearance.show_clip_badges),
            ),
        ))
        .push(layout::row(
            tokens,
            "Waveform style",
            "Bipolar is centered around the clip midline; Rectified is bottom-anchored.",
            row![
                layout::option_button(
                    tokens,
                    "Bipolar",
                    settings.appearance.waveform_style == WaveformStyle::Bipolar,
                    SettingsMessage::SetWaveformStyle(WaveformStyle::Bipolar),
                ),
                layout::option_button(
                    tokens,
                    "Rectified",
                    settings.appearance.waveform_style == WaveformStyle::Rectified,
                    SettingsMessage::SetWaveformStyle(WaveformStyle::Rectified),
                ),
            ]
            .spacing(4.0 * s)
            .into(),
        ))
        .into();

    let mut favorites = Column::new().spacing(6.0 * s).width(Length::Fill);
    if settings.appearance.effect_favorites.is_empty() {
        favorites = favorites.push(
            text("No favorite effects yet.")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_muted.to_iced()),
        );
    }
    for favorite in &settings.appearance.effect_favorites {
        favorites = favorites.push(
            row![
                text(favorite)
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST_MONO)
                    .color(tokens.ui.text_primary.to_iced())
                    .width(Length::Fill),
                button(text("Remove").size(style::FONT_HUD * s).font(fonts::GEIST),)
                    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
                    .padding([0.0, 6.0 * s])
                    .on_press(SettingsMessage::RemoveEffectFavorite(favorite.clone()))
                    .style(move |_, status| style::button_secondary(tokens, status)),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    }
    let favorite_controls = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Add favorite",
            "Unique non-empty effect/transition/generator ID from the catalog.",
            row![
                layout::text_field(
                    state,
                    tokens,
                    SettingsField::EffectFavoriteInput,
                    "blur",
                    160.0,
                ),
                button(text("Add").size(style::FONT_CONTROL * s).font(fonts::GEIST),)
                    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                    .padding([0.0, 8.0 * s])
                    .on_press(SettingsMessage::AddEffectFavorite)
                    .style(move |_, status| style::button_secondary(tokens, status)),
            ]
            .spacing(6.0 * s)
            .align_y(Alignment::Start)
            .into(),
        ))
        .push(favorites)
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Appearance & Typography",
            "Applied immediately; theme and scale hot-reload and clear Canvas caches.",
            appearance,
        ))
        .push(layout::card(
            tokens,
            "Timeline Display",
            "Applied immediately to the timeline and media service caches.",
            timeline,
        ))
        .push(layout::card(
            tokens,
            "Favorite Effects",
            "Pinned IDs appear first in the Effects tab in Phase 3.10b.",
            favorite_controls,
        ))
        .into()
}
