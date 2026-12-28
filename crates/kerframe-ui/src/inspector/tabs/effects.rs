//! Effects inspector tab: clip effect stack, bypass reminder and effect controls.

use super::super::InspectorHost;
use iced::widget::{column, row, text};
use iced::{Alignment, Element, Fill};
use kerframe_core::{EffectKind, EffectParam, PropertyChange};

use super::super::model::{HexColorTarget, InspectorEffectKind, InspectorField};
use super::super::{effect_stage, inspector_effect_kind_label};
use crate::app::Message;
use crate::{fonts, style};

use super::{hex_color_row, inspector_empty_state, scrub_row, section};
pub(crate) fn inspector_effects_tab<'a>(host: &'a impl InspectorHost) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let Some(clip_id) = host.insp_primary_selected_clip() else {
        return inspector_empty_state(host, "Select a clip to inspect effects");
    };
    let Some((track, _, clip)) = project.find_clip(&clip_id) else {
        return inspector_empty_state(host, "Select a clip to inspect effects");
    };
    if track.kind == kerframe_core::TrackKind::Audio {
        return inspector_empty_state(host, "Select a video or text clip");
    }
    let mut sections: Vec<Element<'a, Message>> = Vec::new();
    sections.push(
        row![
            host.insp_bypass_fx_button(host.insp_viewport_display().bypass_all_fx, true),
            if host.insp_viewport_display().bypass_all_fx {
                text("Bypass All FX is ON in player (preview only)")
                    .size(style::FONT_HUD * s)
                    .width(Fill)
                    .color(host.insp_tokens().ui.warning.to_iced())
            } else {
                text("Effects stack order")
                    .size(style::FONT_HUD * s)
                    .width(Fill)
                    .color(host.insp_tokens().ui.text_muted.to_iced())
            },
        ]
        .spacing(6. * s)
        .align_y(Alignment::Center)
        .into(),
    );
    if clip.effects.is_empty() {
        sections.push(
            text("No effects on this clip")
                .size(style::FONT_HUD * s)
                .color(host.insp_tokens().ui.text_secondary.to_iced())
                .into(),
        );
    }
    let has_color_grade = clip
        .effects
        .iter()
        .any(|effect| matches!(effect.kind, EffectKind::ColorGrade { .. }));
    let add_button = |kind: InspectorEffectKind| {
        host.insp_owned_compact_button(
            format!("+ {}", inspector_effect_kind_label(kind)),
            false,
            Message::InspectorAddEffect {
                clip_id: clip_id.clone(),
                kind,
            },
        )
    };
    let mut add_rows: Vec<Element<'a, Message>> = Vec::new();
    let mut row_items: Vec<Element<'a, Message>> = Vec::new();
    if !has_color_grade {
        row_items.push(add_button(InspectorEffectKind::ColorGrade));
    }
    row_items.push(add_button(InspectorEffectKind::DualKawaseBlur));
    let mut add_row = row![].spacing(2. * s).align_y(Alignment::Center);
    for item in row_items {
        add_row = add_row.push(item);
    }
    add_rows.push(add_row.into());
    add_rows.push(
        row![
            add_button(InspectorEffectKind::DropShadow),
            add_button(InspectorEffectKind::ChromaKey),
        ]
        .spacing(2. * s)
        .align_y(Alignment::Center)
        .into(),
    );
    sections.push(section(host, "effects.add", "Add Effect", add_rows));
    let mut last_stage = None;
    for (index, effect) in clip.effects.iter().enumerate() {
        let stage = effect_stage(&effect.kind);
        let stage_label = if stage == 0 {
            "Pre-Transform"
        } else {
            "Post-Transform"
        };
        if last_stage != Some(stage) {
            sections.push(
                text(stage_label)
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(host.insp_tokens().ui.text_muted.to_iced())
                    .into(),
            );
            last_stage = Some(stage);
        }
        let id = effect.id.clone();
        let enabled = effect.enabled;
        let type_name = match effect.kind {
            EffectKind::ColorGrade { .. } => "Color Grade",
            EffectKind::ChromaKey { .. } => "Chroma Key",
            EffectKind::DualKawaseBlur { .. } => "Dual Kawase Blur",
            EffectKind::DropShadow { .. } => "Drop Shadow",
        };
        let key = format!("fx.{clip_id}.{id}");
        let closed = host.insp_inspector().collapsed(&key);
        let has_prev = index > 0 && effect_stage(&clip.effects[index - 1].kind) == stage;
        let has_next = clip
            .effects
            .get(index + 1)
            .is_some_and(|next| effect_stage(&next.kind) == stage);
        let mut header_row = row![
            iced::widget::button(
                text(format!("{} {type_name}", if closed { "▸" } else { "▾" }))
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST)
                    .width(Fill)
                    .color(if enabled {
                        host.insp_tokens().ui.text_primary.to_iced()
                    } else {
                        host.insp_tokens().ui.text_muted.to_iced()
                    })
            )
            .width(Fill)
            .padding([2. * s, 1. * s])
            .on_press(Message::InspectorToggleSection(key))
            .style(move |_, status| style::button_ghost(host.insp_tokens(), status)),
            host.insp_compact_button(
                if enabled { "On" } else { "Off" },
                enabled,
                Message::Property(Box::new(PropertyChange::EffectEnabled {
                    clip_id: clip_id.clone(),
                    effect_id: id.clone(),
                    enabled: !enabled,
                })),
            ),
            host.insp_compact_button(
                "↺",
                false,
                Message::InspectorResetEffect {
                    clip_id: clip_id.clone(),
                    effect_id: id.clone(),
                },
            ),
        ]
        .spacing(2. * s)
        .align_y(Alignment::Center);
        if has_prev {
            header_row = header_row.push(host.insp_compact_button(
                "↑",
                false,
                Message::InspectorReorderEffect {
                    clip_id: clip_id.clone(),
                    effect_id: id.clone(),
                    direction: -1,
                },
            ));
        }
        if has_next {
            header_row = header_row.push(host.insp_compact_button(
                "↓",
                false,
                Message::InspectorReorderEffect {
                    clip_id: clip_id.clone(),
                    effect_id: id.clone(),
                    direction: 1,
                },
            ));
        }
        header_row = header_row.push(host.insp_compact_button(
            "×",
            false,
            Message::InspectorRemoveEffect {
                clip_id: clip_id.clone(),
                effect_id: id.clone(),
            },
        ));
        if closed {
            sections.push(header_row.into());
            continue;
        }
        let mut body: Vec<Element<'a, Message>> = vec![header_row.into()];
        match &effect.kind {
            EffectKind::DualKawaseBlur { .. } => {
                body.push(scrub_row(
                    host,
                    "Radius",
                    InspectorField::EffectParam {
                        clip_id: clip_id.clone(),
                        effect_id: id,
                        param: EffectParam::Radius,
                    },
                    0.1,
                ));
            }
            EffectKind::DropShadow { .. } => {
                for (label, param, step) in [
                    ("Offset X", EffectParam::OffsetX, 0.2),
                    ("Offset Y", EffectParam::OffsetY, 0.2),
                    ("Blur", EffectParam::Blur, 0.2),
                    ("Opacity", EffectParam::Opacity, 0.01),
                ] {
                    body.push(scrub_row(
                        host,
                        label,
                        InspectorField::EffectParam {
                            clip_id: clip_id.clone(),
                            effect_id: id.clone(),
                            param,
                        },
                        step,
                    ));
                }
            }
            EffectKind::ColorGrade { .. } => {
                for (label, param, step) in [
                    ("Exposure", EffectParam::Exposure, 0.02),
                    ("Contrast", EffectParam::Contrast, 0.02),
                    ("Saturation", EffectParam::Saturation, 0.02),
                    ("Temperature", EffectParam::Temperature, 0.01),
                    ("Tint", EffectParam::Tint, 0.01),
                ] {
                    body.push(scrub_row(
                        host,
                        label,
                        InspectorField::EffectParam {
                            clip_id: clip_id.clone(),
                            effect_id: id.clone(),
                            param,
                        },
                        step,
                    ));
                }
                for (prefix, param) in [
                    ("Lift", EffectParam::Lift),
                    ("Gamma", EffectParam::Gamma),
                    ("Gain", EffectParam::Gain),
                ] {
                    for (channel, channel_name) in ["R", "G", "B"].into_iter().enumerate() {
                        body.push(scrub_row(
                            host,
                            format!("{prefix} {channel_name}"),
                            InspectorField::EffectColor {
                                clip_id: clip_id.clone(),
                                effect_id: id.clone(),
                                param,
                                channel,
                            },
                            0.02,
                        ));
                    }
                }
            }
            EffectKind::ChromaKey { key_color, .. } => {
                body.push(hex_color_row(
                    host,
                    "Key Color",
                    HexColorTarget::EffectKey {
                        clip_id: clip_id.clone(),
                        effect_id: id.clone(),
                    },
                    *key_color,
                ));
                for (label, param, step) in [
                    ("Similarity", EffectParam::Similarity, 0.01),
                    ("Smoothness", EffectParam::Smoothness, 0.01),
                    ("Spill", EffectParam::Spill, 0.01),
                ] {
                    body.push(scrub_row(
                        host,
                        label,
                        InspectorField::EffectParam {
                            clip_id: clip_id.clone(),
                            effect_id: id.clone(),
                            param,
                        },
                        step,
                    ));
                }
            }
        }
        let mut block = column![].spacing(3. * s).width(Fill);
        for item in body {
            block = block.push(item);
        }
        sections.push(block.into());
    }
    column(sections).spacing(6. * s).width(Fill).into()
}
