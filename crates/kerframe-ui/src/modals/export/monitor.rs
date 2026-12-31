//! Export pipeline diagram and live render monitor section.

use iced::widget::{column, container, progress_bar, row, space, text};
use iced::{Element, Fill};
use kerframe_core::export::{EncoderInfo, ExportBottleneck, ExportStage};
use kerframe_design::icons::Icon;

use super::state::{ExportModalMessage, ExportModalState};
use kerframe_design::fonts::GEIST_MONO;
use kerframe_design::theme::ThemeTokens;

fn stage_label(stage: ExportStage) -> &'static str {
    match stage {
        ExportStage::Idle => "Idle",
        ExportStage::Preparing => "Preparing",
        ExportStage::Rendering => "Rendering",
        ExportStage::Finalizing => "Finalizing",
        ExportStage::Completed => "Completed",
        ExportStage::Failed => "Failed",
        ExportStage::Cancelled => "Cancelled",
    }
}

fn bottleneck_label(bottleneck: ExportBottleneck) -> &'static str {
    match bottleneck {
        ExportBottleneck::Decode => "Decode",
        ExportBottleneck::Gpu => "Composite (GPU)",
        ExportBottleneck::Encode => "Encode",
        ExportBottleneck::AudioMix => "Audio Mix",
    }
}

pub(crate) fn section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &[EncoderInfo],
    compact: bool,
) -> Element<'a, ExportModalMessage> {
    let s = t.ui_scale;
    let metric = |label| metric_label(t, label);
    let mut content = column![].spacing(6. * s);

    if let Some(status) = &state.active_status {
        let mut title = row![
            text(stage_label(status.stage))
                .size(12. * s)
                .color(t.ui.text_primary.to_iced())
        ]
        .align_y(iced::Alignment::Center)
        .spacing(12. * s);
        if let Some(pass) = status.audio_pass {
            title = title.push(metric(format!("Audio Pass {pass}/2")));
        }

        let progress = status.progress.clamp(0., 1.);
        title = title
            .push(space::horizontal())
            .push(metric(format!("{:.0}%", progress * 100.)));

        let color = match status.stage {
            ExportStage::Completed => t.ui.success,
            ExportStage::Failed => t.ui.danger,
            ExportStage::Cancelled => t.ui.warning,
            _ => t.ui.accent,
        };
        let bar = progress_bar(0.0..=1.0, progress)
            .girth(4. * s)
            .style(move |_| progress_bar::Style {
                background: t.ui.border_subtle.to_iced().into(),
                bar: color.to_iced().into(),
                border: Default::default(),
            });
        let mut metrics = row![].spacing(14. * s);
        if status.current_fps > 0. {
            metrics = metrics.push(metric(format!("{:.0} FPS", status.current_fps)));
        }
        if status.speed > 0. {
            metrics = metrics.push(metric(format!("{:.1}x", status.speed)));
        }
        if let Some(eta) = status.eta_us
            && matches!(
                status.stage,
                ExportStage::Rendering | ExportStage::Preparing
            )
        {
            metrics = metrics.push(metric(format!("ETA {:.1}s", eta as f64 / 1_000_000.)));
        }
        if let Some(bottleneck) = status.bottleneck {
            metrics = metrics.push(space::horizontal()).push(metric(format!(
                "Bottleneck: {}",
                bottleneck_label(bottleneck)
            )));
        }

        content = content.push(title).push(bar).push(metrics);
        if let Some(error) = &status.error {
            content = content.push(text(error).size(11. * s).color(t.ui.danger.to_iced()));
        }
    } else {
        content = content.push(pipeline(state, t, encoders, compact));
    }

    container(content)
        .width(Fill)
        .padding([10. * s, 20. * s])
        .style(move |_| container::Style {
            background: Some(t.ui.bg_panel.to_iced().into()),
            ..Default::default()
        })
        .into()
}

fn metric_label(t: &ThemeTokens, label: String) -> iced::widget::Text<'static> {
    text(label)
        .font(GEIST_MONO)
        .size(11. * t.ui_scale)
        .color(t.ui.text_secondary.to_iced())
}

fn pipeline(
    state: &ExportModalState,
    t: &ThemeTokens,
    encoders: &[EncoderInfo],
    compact: bool,
) -> Element<'static, ExportModalMessage> {
    let s = t.ui_scale;
    let metric = |label| metric_label(t, label);
    let separator = |icon: Icon| icon.view(13. * s).color(t.ui.text_secondary.to_iced());
    let c = &state.config;
    let mut chain = row![]
        .align_y(iced::Center)
        .spacing(if compact { 5. } else { 10. } * s);
    if c.include_video || c.include_audio {
        chain = chain
            .push(metric("Decode".into()))
            .push(separator(Icon::ChevronRight));
    } else {
        chain = chain.push(metric("Select a stream to export".into()));
    }

    if c.include_video {
        let encoder = state
            .effective_encoder(encoders)
            .filter(|info| info.available)
            .map_or("Auto", |info| info.id.as_str());
        chain = chain
            .push(metric("GPU Composite".into()))
            .push(separator(Icon::ChevronRight))
            .push(metric(encoder.into()));
    } else if c.include_audio {
        chain = chain.push(metric("Audio Mix".into()));
    }
    if c.include_audio {
        let codec = match c.resolved_audio_codec() {
            kerframe_core::export::AudioCodec::Aac => "AAC",
            kerframe_core::export::AudioCodec::Opus => "Opus",
        };
        chain = chain
            .push(separator(if c.include_video {
                Icon::Plus
            } else {
                Icon::ChevronRight
            }))
            .push(metric(codec.into()));
    }

    chain.into()
}
