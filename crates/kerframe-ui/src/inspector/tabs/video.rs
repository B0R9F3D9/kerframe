//! Video inspector tab: transform, crop, compositing, style, speed and text.

use super::super::InspectorHost;
use iced::widget::{column, row, text_input};
use iced::{Alignment, Element, Fill};
use kerframe_core::{BlendMode, FitMode, PropertyChange, TextAlign, TimeRemap};

use super::super::model::{HexColorTarget, InspectorField};
use super::super::{
    blend_from_label, blend_label, text_clip_data, text_style_command, time_remap_label,
};
use crate::app::Message;
use crate::style;

use super::{
    hex_color_row, info_row, inspector_empty_state, pick_list_control, scrub_row, section,
    segmented_row, selector_row, wheel_pick,
};
pub(crate) fn inspector_video_tab<'a>(host: &'a impl InspectorHost) -> Element<'a, Message> {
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
    let id = clip_id.clone();
    let enabled = clip.enabled;
    let fit = clip.transform.fit;
    let flip_x = clip.transform.flip_x;
    let flip_y = clip.transform.flip_y;
    let blend = clip.transform.blend_mode;
    let remap = clip.time_remap.clone();
    let border_color = clip.layer_params.border_color;
    let mut sections: Vec<Element<'a, Message>> = Vec::new();
    sections.push(section(
        host,
        "video.transform",
        "Transform",
        vec![
            scrub_row(
                host,
                "Position X",
                InspectorField::PositionX(id.clone()),
                0.005,
            ),
            scrub_row(
                host,
                "Position Y",
                InspectorField::PositionY(id.clone()),
                0.005,
            ),
            scrub_row(host, "Scale", InspectorField::Scale(id.clone()), 0.5),
            scrub_row(host, "Rotation", InspectorField::Rotation(id.clone()), 0.5),
            scrub_row(host, "Anchor X", InspectorField::AnchorX(id.clone()), 0.005),
            scrub_row(host, "Anchor Y", InspectorField::AnchorY(id.clone()), 0.005),
            selector_row(
                host,
                "Fit",
                segmented_row(
                    host,
                    vec![
                        host.insp_segment_button(
                            "Contain",
                            fit == FitMode::Contain,
                            Message::Property(Box::new(PropertyChange::TransformFit {
                                clip_id: id.clone(),
                                value: FitMode::Contain,
                            })),
                        ),
                        host.insp_segment_button(
                            "Cover",
                            fit == FitMode::Cover,
                            Message::Property(Box::new(PropertyChange::TransformFit {
                                clip_id: id.clone(),
                                value: FitMode::Cover,
                            })),
                        ),
                    ],
                ),
            ),
            selector_row(
                host,
                "Flip",
                segmented_row(
                    host,
                    vec![
                        host.insp_segment_button(
                            "Flip H",
                            flip_x,
                            Message::Property(Box::new(PropertyChange::TransformFlip {
                                clip_id: id.clone(),
                                flip_x: !flip_x,
                                flip_y,
                            })),
                        ),
                        host.insp_segment_button(
                            "Flip V",
                            flip_y,
                            Message::Property(Box::new(PropertyChange::TransformFlip {
                                clip_id: id.clone(),
                                flip_x,
                                flip_y: !flip_y,
                            })),
                        ),
                    ],
                ),
            ),
        ],
    ));
    sections.push(section(
        host,
        "video.crop",
        "Crop",
        vec![
            scrub_row(host, "Left", InspectorField::CropLeft(id.clone()), 0.2),
            scrub_row(host, "Right", InspectorField::CropRight(id.clone()), 0.2),
            scrub_row(host, "Top", InspectorField::CropTop(id.clone()), 0.2),
            scrub_row(host, "Bottom", InspectorField::CropBottom(id.clone()), 0.2),
        ],
    ));
    let blend_labels = ["Normal", "Add", "Screen", "Multiply"];
    let blend_current = blend_label(blend).to_owned();
    let blend_clip = id.clone();
    let options: Vec<String> = blend_labels.iter().map(|v| (*v).to_owned()).collect();
    let pick = pick_list_control(host, options, Some(blend_current), {
        let clip_id = id.clone();
        move |label| {
            Message::Property(Box::new(PropertyChange::BlendMode {
                clip_id: clip_id.clone(),
                value: blend_from_label(&label),
            }))
        }
    });
    let current_blend = blend;
    let blend_wheel = wheel_pick(
        pick,
        Box::new(move |forward| {
            let next = match (current_blend, forward) {
                (BlendMode::Normal, true) => BlendMode::Add,
                (BlendMode::Add, true) => BlendMode::Screen,
                (BlendMode::Screen, true) => BlendMode::Multiply,
                (BlendMode::Multiply, true) => BlendMode::Normal,
                (BlendMode::Normal, false) => BlendMode::Multiply,
                (BlendMode::Add, false) => BlendMode::Normal,
                (BlendMode::Screen, false) => BlendMode::Add,
                (BlendMode::Multiply, false) => BlendMode::Screen,
            };
            Some(Message::Property(Box::new(PropertyChange::BlendMode {
                clip_id: blend_clip.clone(),
                value: next,
            })))
        }),
    );
    sections.push(section(
        host,
        "video.compositing",
        "Compositing & Fades",
        vec![
            scrub_row(host, "Opacity", InspectorField::Opacity(id.clone()), 0.5),
            selector_row(host, "Blend Mode", blend_wheel),
            scrub_row(
                host,
                "Fade In",
                InspectorField::VideoFadeIn(id.clone()),
                100.0,
            ),
            scrub_row(
                host,
                "Fade Out",
                InspectorField::VideoFadeOut(id.clone()),
                100.0,
            ),
            selector_row(
                host,
                "Enabled",
                host.insp_segment_button(
                    "Clip Enabled",
                    enabled,
                    Message::Property(Box::new(PropertyChange::ClipEnabled {
                        clip_id: id.clone(),
                        enabled: !enabled,
                    })),
                ),
            ),
        ],
    ));
    sections.push(section(
        host,
        "video.style",
        "Style",
        vec![
            scrub_row(
                host,
                "Corner Radius",
                InspectorField::CornerRadius(id.clone()),
                0.002,
            ),
            scrub_row(
                host,
                "Border Width",
                InspectorField::BorderWidth(id.clone()),
                0.002,
            ),
            hex_color_row(
                host,
                "Border Color",
                HexColorTarget::Border(id.clone()),
                border_color,
            ),
        ],
    ));
    let mut speed_rows = vec![info_row(host, "Mode", time_remap_label(&remap), None)];
    if let TimeRemap::Constant { .. } = &remap {
        speed_rows.push(scrub_row(
            host,
            "Speed",
            InspectorField::TimeRemapSpeed(id.clone()),
            0.01,
        ));
    }
    let reverse_active = match &remap {
        TimeRemap::Constant { reverse, .. } | TimeRemap::SpeedCurve { reverse, .. } => *reverse,
        TimeRemap::FreezeFrame { .. } => false,
    };
    let frozen = matches!(remap, TimeRemap::FreezeFrame { .. });
    speed_rows.push(selector_row(
        host,
        "Playback",
        segmented_row(
            host,
            vec![
                host.insp_segment_button_enabled(
                    "Reverse",
                    reverse_active,
                    !frozen,
                    Message::InspectorTimeRemapReverse(id.clone()),
                    "Unfreeze first",
                ),
                host.insp_segment_button(
                    if frozen { "Unfreeze" } else { "Freeze" },
                    frozen,
                    Message::InspectorFreezeFrame(id.clone()),
                ),
            ],
        ),
    ));
    sections.push(section(host, "video.speed", "Speed", speed_rows));
    if let Some(data) = text_clip_data(clip) {
        let key = super::super::text_content_key(&id);
        let draft = host
            .insp_inspector()
            .draft(&key)
            .map(str::to_owned)
            .unwrap_or_else(|| data.text.clone());
        let clip_for_input = id.clone();
        let clip_for_submit = id.clone();
        let tokens = host.insp_tokens().clone();
        let text_input = text_input("Text", &draft)
            .size(style::FONT_HUD * s)
            .padding([3. * s, 5. * s])
            .on_input(move |text| Message::InspectorTextContentInput {
                clip_id: clip_for_input.clone(),
                text,
            })
            .on_submit(Message::InspectorTextContentSubmit(clip_for_submit))
            .style(move |_, status| {
                style::input_numeric(
                    &tokens,
                    matches!(status, text_input::Status::Focused { .. }),
                )
            });
        let bold = data.style.bold;
        let italic = data.style.italic;
        let align = data.style.align;
        let bold_cmd = text_style_command(project, &id, |style| style.bold = !bold);
        let italic_cmd = text_style_command(project, &id, |style| style.italic = !italic);
        let align_left = text_style_command(project, &id, |style| style.align = TextAlign::Left);
        let align_center =
            text_style_command(project, &id, |style| style.align = TextAlign::Center);
        let align_right = text_style_command(project, &id, |style| style.align = TextAlign::Right);
        let mut style_row = row![].spacing(2. * s).align_y(Alignment::Center);
        if let Some(command) = bold_cmd {
            style_row = style_row.push(host.insp_segment_button(
                "Bold",
                bold,
                Message::InspectorCommand {
                    label: "Text style",
                    command: Box::new(command),
                },
            ));
        }
        if let Some(command) = italic_cmd {
            style_row = style_row.push(host.insp_segment_button(
                "Italic",
                italic,
                Message::InspectorCommand {
                    label: "Text style",
                    command: Box::new(command),
                },
            ));
        }
        let mut align_row = row![].spacing(2. * s).align_y(Alignment::Center);
        if let Some(command) = align_left {
            align_row = align_row.push(host.insp_segment_button(
                "Left",
                align == TextAlign::Left,
                Message::InspectorCommand {
                    label: "Text style",
                    command: Box::new(command),
                },
            ));
        }
        if let Some(command) = align_center {
            align_row = align_row.push(host.insp_segment_button(
                "Center",
                align == TextAlign::Center,
                Message::InspectorCommand {
                    label: "Text style",
                    command: Box::new(command),
                },
            ));
        }
        if let Some(command) = align_right {
            align_row = align_row.push(host.insp_segment_button(
                "Right",
                align == TextAlign::Right,
                Message::InspectorCommand {
                    label: "Text style",
                    command: Box::new(command),
                },
            ));
        }
        sections.push(section(
            host,
            "video.text",
            "Text",
            vec![
                selector_row(host, "Content", text_input.into()),
                scrub_row(
                    host,
                    "Font Size",
                    InspectorField::TextFontSize(id.clone()),
                    0.002,
                ),
                scrub_row(
                    host,
                    "Outline",
                    InspectorField::TextOutlineWidth(id.clone()),
                    0.002,
                ),
                hex_color_row(host, "Color", HexColorTarget::Text(id), data.style.color),
                selector_row(host, "Style", segmented_row(host, vec![style_row.into()])),
                selector_row(host, "Align", segmented_row(host, vec![align_row.into()])),
            ],
        ));
    }
    column(sections).spacing(6. * s).width(Fill).into()
}
