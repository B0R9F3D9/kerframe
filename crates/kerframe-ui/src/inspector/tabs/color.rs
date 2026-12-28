//! Color inspector tab: numeric ColorGrade controls and LUT selection.

use super::super::InspectorHost;
use iced::widget::{column, row, text};
use iced::{Alignment, Element, Fill};
use kerframe_core::{AssetId, EffectKind, EffectParam, PropertyChange};

use super::super::model::InspectorField;
use crate::app::Message;
use crate::{fonts, style};

use super::{
    inspector_empty_state, pick_list_control, scrub_row, section, selector_row, wheel_pick,
};
pub(crate) fn inspector_color_tab<'a>(host: &'a impl InspectorHost) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let Some(clip_id) = host.insp_primary_selected_clip() else {
        return inspector_empty_state(host, "Select a video or text clip");
    };
    let Some((track, _, clip)) = project.find_clip(&clip_id) else {
        return inspector_empty_state(host, "Select a video or text clip");
    };
    if track.kind == kerframe_core::TrackKind::Audio {
        return inspector_empty_state(host, "Select a video or text clip");
    }
    let color_grade = clip.effects.iter().find_map(|effect| match &effect.kind {
        EffectKind::ColorGrade { lut_asset_id, .. } => {
            Some((effect.id.clone(), effect.enabled, lut_asset_id.clone()))
        }
        _ => None,
    });
    let Some((effect_id, enabled, lut_id)) = color_grade else {
        return column![section(
            host,
            "color.enable",
            "Color Grade",
            vec![
                text("No Color Grade effect on this clip")
                    .size(style::FONT_HUD * s)
                    .color(host.insp_tokens().ui.text_secondary.to_iced())
                    .into(),
                host.insp_control_button(
                    "Enable Color Grade",
                    true,
                    true,
                    Message::InspectorAddColorGrade(clip_id.clone()),
                ),
            ],
        )]
        .spacing(6. * s)
        .width(Fill)
        .into();
    };
    let header = row![
        iced::widget::container(
            text(clip_id.to_string())
                .size(style::FONT_CONTROL * s)
                .wrapping(text::Wrapping::None)
                .color(host.insp_tokens().ui.text_primary.to_iced())
        )
        .width(Fill)
        .clip(true),
        host.insp_segment_button(
            if enabled { "On" } else { "Off" },
            enabled,
            Message::Property(Box::new(PropertyChange::EffectEnabled {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                enabled: !enabled,
            })),
        ),
        iced::widget::tooltip(
            host.insp_compact_button(
                "Reset",
                false,
                Message::InspectorColorReset {
                    clip_id: clip_id.clone(),
                    effect_id: effect_id.clone(),
                },
            ),
            text("Reset Color Grade").size(style::FONT_HUD * s),
            iced::widget::tooltip::Position::Bottom
        )
        .style(move |_| style::tooltip_box(host.insp_tokens())),
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center);
    let scalar = |label: &'a str, param: EffectParam, step: f32| {
        scrub_row(
            host,
            label,
            InspectorField::EffectParam {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param,
            },
            step,
        )
    };
    let lift_rows = vec![
        scrub_row(
            host,
            "Lift R",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Lift,
                channel: 0,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Lift G",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Lift,
                channel: 1,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Lift B",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Lift,
                channel: 2,
            },
            0.02,
        ),
    ];
    let gamma_rows = vec![
        scrub_row(
            host,
            "Gamma R",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gamma,
                channel: 0,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Gamma G",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gamma,
                channel: 1,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Gamma B",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gamma,
                channel: 2,
            },
            0.02,
        ),
    ];
    let gain_rows = vec![
        scrub_row(
            host,
            "Gain R",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gain,
                channel: 0,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Gain G",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gain,
                channel: 1,
            },
            0.02,
        ),
        scrub_row(
            host,
            "Gain B",
            InspectorField::EffectColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                param: EffectParam::Gain,
                channel: 2,
            },
            0.02,
        ),
    ];
    let lut_assets: Vec<(String, Option<AssetId>)> =
        std::iter::once(("LUT: None".to_owned(), None::<AssetId>))
            .chain(
                project
                    .assets
                    .values()
                    .filter(|asset| asset.kind == kerframe_core::AssetKind::Lut)
                    .map(|asset| {
                        let name = std::path::Path::new(&asset.relative_path)
                            .file_name()
                            .map_or_else(
                                || asset.id.to_string(),
                                |name| name.to_string_lossy().into_owned(),
                            );
                        let missing = if asset.status == kerframe_core::AssetStatus::MissingMedia {
                            " · Missing"
                        } else {
                            ""
                        };
                        (format!("LUT: {name}{missing}"), Some(asset.id.clone()))
                    }),
            )
            .collect();
    let options: Vec<String> = lut_assets.iter().map(|(label, _)| label.clone()).collect();
    let current_index = lut_id
        .as_ref()
        .and_then(|id| {
            lut_assets
                .iter()
                .position(|(_, candidate)| candidate.as_ref() == Some(id))
        })
        .unwrap_or(0);
    let current_label = lut_assets
        .get(current_index)
        .map(|(label, _)| label.clone())
        .unwrap_or_else(|| "LUT: None".to_owned());
    let lut_for_select = lut_assets.clone();
    let clip_for_select = clip_id.clone();
    let effect_for_select = effect_id.clone();
    let select = pick_list_control(host, options, Some(current_label), move |label| {
        let asset_id = lut_for_select
            .iter()
            .find(|(candidate, _)| *candidate == label)
            .and_then(|(_, id)| id.clone());
        Message::Property(Box::new(PropertyChange::EffectLutAssetId {
            clip_id: clip_for_select.clone(),
            effect_id: effect_for_select.clone(),
            asset_id,
        }))
    });
    let lut_for_wheel = lut_assets;
    let clip_for_wheel = clip_id.clone();
    let effect_for_wheel = effect_id.clone();
    let lut_wheel = wheel_pick(
        select,
        Box::new(move |forward| {
            if lut_for_wheel.len() <= 1 {
                return None;
            }
            let next = if forward {
                (current_index + 1) % lut_for_wheel.len()
            } else {
                (current_index + lut_for_wheel.len() - 1) % lut_for_wheel.len()
            };
            Some(Message::Property(Box::new(
                PropertyChange::EffectLutAssetId {
                    clip_id: clip_for_wheel.clone(),
                    effect_id: effect_for_wheel.clone(),
                    asset_id: lut_for_wheel[next].1.clone(),
                },
            )))
        }),
    );
    let lut_row = if lut_id
        .as_ref()
        .and_then(|id| project.assets.get(id))
        .is_some_and(|asset| asset.status == kerframe_core::AssetStatus::MissingMedia)
    {
        let missing = row![
            selector_row(host, "3D LUT", lut_wheel),
            text("LUT source is missing")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(host.insp_tokens().ui.danger.to_iced()),
        ]
        .spacing(4. * s)
        .align_y(Alignment::Center);
        missing.into()
    } else {
        selector_row(host, "3D LUT", lut_wheel)
    };
    let mut tab = column![header].spacing(6. * s).width(Fill);
    tab = tab.push(section(
        host,
        "color.light",
        "Light & Color",
        vec![
            scalar("Exposure", EffectParam::Exposure, 0.02),
            scalar("Contrast", EffectParam::Contrast, 0.02),
            scalar("Saturation", EffectParam::Saturation, 0.02),
            scalar("Temperature", EffectParam::Temperature, 0.01),
            scalar("Tint", EffectParam::Tint, 0.01),
        ],
    ));
    tab = tab.push(section(host, "color.lift", "Lift", lift_rows));
    tab = tab.push(section(host, "color.gamma", "Gamma", gamma_rows));
    tab = tab.push(section(host, "color.gain", "Gain", gain_rows));
    tab = tab.push(section(host, "color.lut", "3D LUT", vec![lut_row]));
    tab.into()
}
