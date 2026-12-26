//! Audio Hardware tab: host/device, sample rate, buffer, latency, test tone and reconnect.

use iced::Element;
use iced::widget::{Column, button, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;

fn host_options(state: &SettingsModalState) -> Vec<String> {
    let mut options = vec!["System default".to_owned()];
    for host in &state.audio_hosts {
        if !options.contains(&host.name) {
            options.push(host.name.clone());
        }
    }
    if let Some(current) = &state.draft.hardware.audio_host
        && !options.contains(current)
    {
        options.push(current.clone());
    }
    options
}

fn device_options(state: &SettingsModalState) -> Vec<String> {
    let mut options = vec!["System default".to_owned()];
    let selected_host = state.draft.hardware.audio_host.as_deref();
    for host in &state.audio_hosts {
        if selected_host.is_some_and(|selected| selected != host.name) {
            continue;
        }
        for device in &host.devices {
            if !options.contains(&device.name) {
                options.push(device.name.clone());
            }
        }
    }
    if let Some(current) = &state.draft.hardware.audio_device
        && !options.contains(current)
    {
        options.push(current.clone());
    }
    options
}

fn latency_label(state: &SettingsModalState) -> String {
    let hardware = &state.draft.hardware;
    match (hardware.audio_buffer_frames, hardware.audio_sample_rate) {
        (Some(frames), Some(rate)) => {
            format!(
                "Output buffer latency: {:.1} ms",
                f64::from(frames) * 1_000.0 / f64::from(rate)
            )
        }
        (Some(frames), None) => format!(
            "Output buffer: {frames} frames (latency ≈ {:.1} ms at 48 kHz)",
            f64::from(frames) * 1_000.0 / 48_000.0
        ),
        _ => "Output buffer: device default".to_owned(),
    }
}

pub(super) fn view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;
    let host_selected = settings
        .hardware
        .audio_host
        .clone()
        .unwrap_or_else(|| "System default".to_owned());
    let device_selected = settings
        .hardware
        .audio_device
        .clone()
        .unwrap_or_else(|| "System default".to_owned());

    let device_card = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Audio host",
            "WASAPI, CoreAudio, ALSA or PipeWire via cpal; unavailable hosts fall back with WARN.",
            layout::pick(
                tokens,
                host_options(state),
                Some(host_selected),
                |label: String| {
                    SettingsMessage::SetAudioHost((label != "System default").then_some(label))
                },
                240.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Output device",
            if state.audio_loading {
                "Enumerating output devices…"
            } else {
                "Output device name; unavailable devices fall back to the host default."
            },
            layout::pick(
                tokens,
                device_options(state),
                Some(device_selected),
                |label: String| {
                    SettingsMessage::SetAudioDevice((label != "System default").then_some(label))
                },
                240.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Sample rate",
            "Empty uses the device rate; explicit target within 8000–192000 Hz.",
            layout::text_field(
                state,
                tokens,
                SettingsField::AudioSampleRate,
                "device default",
                160.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Buffer frames",
            "Empty uses the device buffer; explicit fixed size in 32–8192 frames.",
            layout::text_field(
                state,
                tokens,
                SettingsField::AudioBufferFrames,
                "device default",
                160.0,
            ),
        ))
        .push(
            text(latency_label(state))
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(tokens.ui.text_secondary.to_iced()),
        )
        .into();

    let behavior = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Automatic reconnect",
            "Reopen the cpal stream with backoff on disconnect; disabled waits for manual ReconfigureAudio.",
            layout::toggle(
                tokens,
                settings.hardware.audio_reconnect,
                SettingsMessage::SetAudioReconnect(!settings.hardware.audio_reconnect),
            ),
        ))
        .push(layout::row(
            tokens,
            "Default micro-fade (µs)",
            "Default AudioParams.micro_fade_us for new clips: 0 or 5000–20000.",
            layout::text_field(
                state,
                tokens,
                SettingsField::AudioMicroFade,
                "5000",
                160.0,
            ),
        ))
        .into();

    let test_tone_label = if state.test_tone_active {
        "Stop Test Tone"
    } else {
        "Play Test Tone"
    };
    let controls = Column::new()
        .spacing(8.0 * s)
        .push(
            row![
                button(
                    text("Apply Audio Settings")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::ApplyAudio)
                .style(move |_, status| style::button_primary(tokens, status)),
                button(
                    text(test_tone_label)
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::ToggleTestTone)
                .style(move |_, status| style::button_secondary(tokens, status)),
            ]
            .spacing(8.0 * s)
            .align_y(Alignment::Center),
        )
        .push(
            text("Test tone is a deterministic 440 Hz sine at −18 dBFS synthesized by the existing DevicePlayback on the same cpal stream while the timeline stays paused. No second stream is opened.")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        );
    let controls = if let Some(status) = &state.status {
        controls.push(
            text(status.as_str())
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(tokens.ui.text_secondary.to_iced()),
        )
    } else {
        controls
    };

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Output Device",
            "Changes send ReconfigureAudio to the existing DevicePlayback without losing project or position.",
            device_card,
        ))
        .push(layout::card(
            tokens,
            "Reconnect & Clips",
            "Reconnect policy and default clip micro-fade.",
            behavior,
        ))
        .push(layout::card(
            tokens,
            "Test Tone & Apply",
            "Headless environments report device unavailability without crashing.",
            controls.into(),
        ))
        .into()
}
