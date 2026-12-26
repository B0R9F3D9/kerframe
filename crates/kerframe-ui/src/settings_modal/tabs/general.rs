//! General tab: autosave, default project canvas, Match First Clip, language and startup.

use iced::Element;
use iced::Length;
use iced::widget::Column;

use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::theme::ThemeTokens;
use kerframe_core::{ColorSpace, MatchFirstClipPolicy, StartupBehavior};

pub(super) fn view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;

    let autosave = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Autosave interval",
            "Seconds between background project autosaves (5–3600).",
            layout::text_field(state, tokens, SettingsField::AutosaveInterval, "60", 140.0),
        ))
        .push(layout::row(
            tokens,
            "Autosave depth",
            "Keep up to this many recovery snapshots (1–100).",
            layout::text_field(state, tokens, SettingsField::AutosaveDepth, "10", 140.0),
        ))
        .into();

    let color_options = vec!["BT.709"];
    let color_label = match settings.general.default_canvas.color_space {
        ColorSpace::Bt709 => "BT.709",
    };
    let canvas = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Default width",
            "Even canvas width for new projects.",
            layout::text_field(state, tokens, SettingsField::DefaultWidth, "1920", 140.0),
        ))
        .push(layout::row(
            tokens,
            "Default height",
            "Even canvas height for new projects.",
            layout::text_field(state, tokens, SettingsField::DefaultHeight, "1080", 140.0),
        ))
        .push(layout::row(
            tokens,
            "Frame rate",
            "Rational FPS numerator / denominator.",
            iced::widget::row![
                layout::text_field(state, tokens, SettingsField::DefaultFpsNum, "30", 72.0),
                layout::text_field(state, tokens, SettingsField::DefaultFpsDen, "1", 72.0),
            ]
            .spacing(6.0 * s)
            .into(),
        ))
        .push(layout::row(
            tokens,
            "Sample rate",
            "Default audio sample rate in Hz.",
            layout::text_field(
                state,
                tokens,
                SettingsField::DefaultSampleRate,
                "48000",
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Color space",
            "Default canvas color matrix.",
            layout::pick(
                tokens,
                color_options,
                Some(color_label),
                |label: &'static str| {
                    let _ = label;
                    SettingsMessage::SetColorSpace(ColorSpace::Bt709)
                },
                140.0,
            ),
        ))
        .into();

    let behaviors = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Match First Clip",
            "Ask, Always or Never fit the canvas to the first video clip.",
            layout::pick(
                tokens,
                vec!["Ask", "Always", "Never"],
                Some(match settings.general.match_first_clip {
                    MatchFirstClipPolicy::Ask => "Ask",
                    MatchFirstClipPolicy::Always => "Always",
                    MatchFirstClipPolicy::Never => "Never",
                }),
                |label: &'static str| {
                    SettingsMessage::SetMatchFirstClip(match label {
                        "Always" => MatchFirstClipPolicy::Always,
                        "Never" => MatchFirstClipPolicy::Never,
                        _ => MatchFirstClipPolicy::Ask,
                    })
                },
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Interface language",
            "Empty uses the system locale; otherwise a non-empty language tag.",
            layout::text_field(state, tokens, SettingsField::UiLanguage, "system", 140.0),
        ))
        .push(layout::row(
            tokens,
            "Startup",
            "Show Welcome or reopen the latest available recent project.",
            layout::pick(
                tokens,
                vec!["Welcome", "Last Project"],
                Some(match settings.general.startup {
                    StartupBehavior::Welcome => "Welcome",
                    StartupBehavior::LastProject => "Last Project",
                }),
                |label: &'static str| {
                    SettingsMessage::SetStartup(if label == "Last Project" {
                        StartupBehavior::LastProject
                    } else {
                        StartupBehavior::Welcome
                    })
                },
                140.0,
            ),
        ))
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Autosave",
            "Applies to the next autosave pass.",
            autosave,
        ))
        .push(layout::card(
            tokens,
            "Default New Project",
            "Applied when creating the next blank project.",
            canvas,
        ))
        .push(layout::card(
            tokens,
            "Behavior",
            "Applied immediately to import prompts and the next launch.",
            behaviors,
        ))
        .into()
}
