//! Export pipeline diagram and live render monitor section.

use iced::widget::{column, container, progress_bar, row, text};
use iced::{Alignment, Element, Fill};
use kerframe_core::{EncoderInfo, ExportBottleneck, ExportStage, ExportStatus};

use super::state::{ExportModalMessage, ExportModalState};
use crate::style;
use crate::theme::ThemeTokens;

fn stage_label(stage: ExportStage) -> &'static str {
    match stage {
        ExportStage::Idle => "Idle",
        ExportStage::Preparing => "Preparing",
        ExportStage::Rendering => "Decode → Composite → Encode",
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
        ExportBottleneck::AudioMix => "AudioMix",
    }
}

pub(super) fn pipeline_chain(state: &ExportModalState, encoders: &[EncoderInfo]) -> String {
    if !state.config.include_video {
        let audio = state.config.resolved_audio_codec().as_str();
        return format!("Decode [...] → Audio Mix [{audio}] → Encode + Mux [rsmpeg]");
    }
    let encoder = state
        .effective_encoder(encoders)
        .map_or_else(|| "Auto".to_owned(), |info| info.id.clone());
    if state.config.include_audio {
        format!(
            "Decode [...] → Composite [Isolated Export GpuContext · Tier 3] → Encode + Mux [{encoder} · rsmpeg + audio mix]"
        )
    } else {
        format!(
            "Decode [...] → Composite [Isolated Export GpuContext · Tier 3] → Encode + Mux [{encoder} · rsmpeg]"
        )
    }
}

pub(super) fn section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &[EncoderInfo],
) -> Element<'a, ExportModalMessage> {
    let s = t.ui_scale;
    let chain = pipeline_chain(state, encoders);
    let mut content = column![
        text("Pipeline")
            .size(style::FONT_PRIMARY * s)
            .color(t.ui.text_primary.to_iced()),
        text(chain)
            .size(style::FONT_HUD * s)
            .color(t.ui.text_secondary.to_iced()),
    ]
    .spacing(6. * s);

    if let Some(status) = &state.active_status {
        content = content.push(status_view(status, t));
    }

    container(content)
        .padding(12. * s)
        .width(Fill)
        .style(move |_| style::card_surface(t))
        .into()
}

fn status_view<'a>(
    status: &'a ExportStatus,
    t: &'a ThemeTokens,
) -> Element<'a, ExportModalMessage> {
    let s = t.ui_scale;
    let progress = status.progress.clamp(0.0, 1.0);
    let bar = progress_bar(0.0..=1.0, progress)
        .girth(4. * s)
        .style(move |_| progress_bar::Style {
            background: t.ui.border_subtle.to_iced().into(),
            bar: if status.stage == ExportStage::Failed {
                t.ui.danger.to_iced().into()
            } else {
                t.ui.accent.to_iced().into()
            },
            border: Default::default(),
        });
    let mut info = row![
        text(format!("{}%", (progress * 100.0).round() as u32))
            .size(style::FONT_HUD * s)
            .color(t.ui.text_primary.to_iced()),
        text(stage_label(status.stage))
            .size(style::FONT_HUD * s)
            .color(t.ui.text_secondary.to_iced()),
    ]
    .spacing(10. * s)
    .align_y(Alignment::Center);

    if let Some(pass) = status.audio_pass {
        info = info.push(
            text(format!("Audio Pass {pass}/2"))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }
    if status.current_fps > 0.0 {
        info = info.push(
            text(format!("{:.1} FPS", status.current_fps))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }
    if status.speed > 0.0 {
        info = info.push(
            text(format!("{:.2}x", status.speed))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }
    if let Some(eta_us) = status.eta_us {
        info = info.push(
            text(format!("ETA {:.1}s", eta_us as f64 / 1_000_000.0))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }
    if let Some(bottleneck) = status.bottleneck {
        info = info.push(
            text(format!("Bottleneck: {}", bottleneck_label(bottleneck)))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }

    let mut content = column![bar, info].spacing(6. * s);
    match &status.smart_cut {
        Some(stats) => {
            content = content.push(
                text(format!(
                    "Smart Cut: v1.1 ({})",
                    stats
                        .fallback_reason
                        .as_deref()
                        .unwrap_or("fallback to GPU encode")
                ))
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
            );
        }
        None => {
            if !status.progress.is_finite() {
                content = content.push(
                    text("Smart Cut: off")
                        .size(style::FONT_HUD * s)
                        .color(t.ui.text_secondary.to_iced()),
                );
            }
        }
    }
    if let Some(error) = &status.error {
        content = content.push(
            text(error)
                .size(style::FONT_HUD * s)
                .width(Fill)
                .color(t.ui.danger.to_iced()),
        );
    }
    content.into()
}
