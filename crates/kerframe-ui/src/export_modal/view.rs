//! Progressive-disclosure export modal view.

use iced::widget::{
    Column, Row, button, column, container, mouse_area, opaque, pick_list, row, scrollable, space,
    stack, text, text_input, tooltip,
};
use iced::{Alignment, Element, Fill, Length};

use kerframe_core::{
    EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed, ExportContainer, KeyframeInterval,
    Project, RateControl, RateControlKind, ResampleQuality,
};

use super::monitor;
use super::state::{BUILTIN_PRESETS, ExportField, ExportModalMessage, ExportModalState};
use crate::style;
use crate::theme::ThemeTokens;

type View<'a> = Element<'a, ExportModalMessage>;

pub(super) fn view<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
) -> View<'a> {
    let overlay =
        iced::widget::responsive(move |size| build_overlay(state, t, project, encoders, size));
    overlay.into()
}

fn build_overlay<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
    size: iced::Size,
) -> View<'a> {
    let s = t.ui_scale;
    let width = (820. * s).min((size.width - 32. * s).max(360. * s));
    let max_body = (size.height - 160. * s).max(200. * s);
    let body = build_body(state, t, project, encoders);
    let footer = build_footer(state, t);
    let card = container(column![
        header(t),
        rule(t),
        container(
            scrollable(body).style(move |theme, status| style::thin_scrollbar(t, theme, status))
        )
        .height(Fill)
        .max_height(max_body)
        .padding([12. * s, 16. * s]),
        rule(t),
        container(footer).padding([10. * s, 16. * s]),
    ])
    .width(Length::Fixed(width))
    .max_height((size.height - 32. * s).max(240. * s))
    .clip(true)
    .style(move |_| style::modal_card(t));

    let backdrop =
        opaque(mouse_area(space().width(Fill).height(Fill)).on_press(ExportModalMessage::Close));
    let layer = container(opaque(card))
        .width(Fill)
        .height(Fill)
        .center(Fill)
        .style(move |_| style::modal_backdrop(t));
    stack![backdrop, layer].width(Fill).height(Fill).into()
}

fn header(t: &ThemeTokens) -> View<'_> {
    let s = t.ui_scale;
    container(
        row![
            text("Export")
                .size(style::FONT_PRIMARY * s)
                .color(t.ui.text_primary.to_iced()),
            space::horizontal(),
            ghost_button(t, "×", Some(ExportModalMessage::Close), false, false),
        ]
        .align_y(Alignment::Center),
    )
    .padding([10. * s, 16. * s])
    .width(Fill)
    .into()
}

fn rule(t: &ThemeTokens) -> View<'_> {
    container(space().width(Fill).height(t.metrics.border_width))
        .style(move |_| container::Style {
            background: Some(t.ui.border_subtle.to_iced().into()),
            ..Default::default()
        })
        .into()
}

fn section_title<'a>(t: &'a ThemeTokens, title: &'a str) -> View<'a> {
    let s = t.ui_scale;
    text(title)
        .size(style::FONT_PRIMARY * s)
        .color(t.ui.text_primary.to_iced())
        .into()
}

fn label<'a>(t: &'a ThemeTokens, value: impl Into<String>) -> View<'a> {
    let s = t.ui_scale;
    text(value.into())
        .size(style::FONT_CONTROL * s)
        .color(t.ui.text_secondary.to_iced())
        .into()
}

fn build_body<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
) -> View<'a> {
    let s = t.ui_scale;
    let video_enabled = state.config.include_video;
    let video_reason = (!video_enabled).then_some("Video stream is disabled");
    let audio_enabled = state.config.include_audio;
    let audio_reason = (!audio_enabled).then_some("Audio stream is disabled");

    let mut body: Column<'a, ExportModalMessage> = Column::new().spacing(14. * s).width(Fill);

    // 1. Preset strip.
    body = body.push(preset_strip(state, t));
    body = body.push(custom_template_row(state, t));

    // 2. Basic form.
    body = body.push(section_title(t, "Output"));
    body = body.push(field_row(
        t,
        "Output Path",
        row![
            text_input::<ExportModalMessage, iced::Theme, iced::Renderer>(
                "output.mp4",
                &state.config.output_path,
            )
            .size(style::FONT_CONTROL * s)
            .padding([5. * s, 8. * s])
            .width(Fill)
            .on_input(ExportModalMessage::OutputPathChanged)
            .style(move |_: &iced::Theme, status| {
                style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
            }),
            secondary_button(t, "Browse…", ExportModalMessage::BrowseOutputPath)
        ]
        .spacing(6. * s)
        .align_y(Alignment::Center)
        .into(),
    ));
    body = body.push(
        container(
            column![
                row![
                    label(t, "Container"),
                    container_choices(state, t, video_enabled, video_reason),
                ]
                .spacing(8. * s)
                .align_y(Alignment::Center),
                row![
                    label(t, "Codec"),
                    codec_pick(state, t, video_enabled, video_reason),
                    label(t, "Encoder"),
                    encoder_pick(state, t, encoders, video_enabled, video_reason),
                ]
                .spacing(8. * s)
                .align_y(Alignment::Center),
                encoder_detail(state, t, encoders),
            ]
            .spacing(8. * s),
        )
        .padding(12. * s)
        .width(Fill)
        .style(move |_| style::card_surface(t)),
    );

    body = body.push(section_title(t, "Resolution & FPS"));
    body = body.push(resolution_row(
        state,
        t,
        project,
        video_enabled,
        video_reason,
    ));

    body = body.push(section_title(t, "Bit Depth"));
    body = body.push(bit_depth_row(
        state,
        t,
        encoders,
        video_enabled,
        video_reason,
    ));

    body = body.push(section_title(t, "Rate Control"));
    body = body.push(rate_control_section(
        state,
        t,
        encoders,
        video_enabled,
        video_reason,
    ));

    body = body.push(section_title(t, "Range"));
    body = body.push(range_row(state, t, project, video_enabled, video_reason));

    body = body.push(section_title(t, "Streams"));
    body = body.push(streams_row(state, t, encoders, video_enabled, video_reason));

    body = body.push(section_title(t, "Audio"));
    body = body.push(audio_section(state, t, audio_enabled, audio_reason));

    body = body.push(section_title(t, "Options"));
    body = body.push(options_section(state, t, encoders));

    body = body.push(
        row![
            label(t, "Estimated File Size"),
            text(state.estimated_file_size_label(project))
                .size(style::FONT_CONTROL * s)
                .color(t.ui.accent.to_iced()),
        ]
        .spacing(8. * s)
        .align_y(Alignment::Center),
    );

    body = body.push(monitor::section(state, t, encoders));

    body = body.push(advanced_toggle(state, t));
    if state.advanced_open {
        body = body.push(advanced_section(state, t, encoders));
    }

    body.into()
}

fn preset_strip<'a>(state: &'a ExportModalState, t: &'a ThemeTokens) -> View<'a> {
    let s = t.ui_scale;
    let mut strip: Row<'a, ExportModalMessage> = Row::new().spacing(4. * s);
    for (preset, name) in BUILTIN_PRESETS {
        let active = state.active_preset == Some(preset) && state.selected_template.is_none();
        strip = strip.push(preset_button(
            t,
            name,
            active,
            ExportModalMessage::SelectPreset(preset),
        ));
    }
    container(strip)
        .width(Fill)
        .style(move |_| style::card_surface(t))
        .padding(4. * s)
        .into()
}

fn preset_button<'a>(
    t: &'a ThemeTokens,
    name: &'a str,
    active: bool,
    msg: ExportModalMessage,
) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        name,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 8. * s])
    .on_press(msg)
    .style(move |_, status| style::button_segment(t, active, status))
    .into()
}

fn custom_template_row<'a>(state: &'a ExportModalState, t: &'a ThemeTokens) -> View<'a> {
    let s = t.ui_scale;
    let names: Vec<String> = state.templates.iter().map(|t| t.name.clone()).collect();
    let selected = state
        .selected_template
        .clone()
        .filter(|name| names.contains(name));
    let picker: View<'a> = if names.is_empty() {
        label(t, "No custom templates yet")
    } else {
        pick_list(names, selected, ExportModalMessage::SelectTemplate)
            .text_size(style::FONT_CONTROL * s)
            .padding([5. * s, 8. * s])
            .width(Length::Fixed(180. * s))
            .style(move |_: &iced::Theme, status| {
                style::pick_list_style(t, !matches!(status, pick_list::Status::Active))
            })
            .into()
    };
    let can_delete = state.selected_template.is_some();
    let mut row_items: Row<'a, ExportModalMessage> = Row::new()
        .spacing(6. * s)
        .align_y(Alignment::Center)
        .push(picker)
        .push(
            text_input("Template name", &state.custom_preset_name)
                .size(style::FONT_CONTROL * s)
                .padding([5. * s, 8. * s])
                .width(Length::Fixed(180. * s))
                .on_input(ExportModalMessage::CustomPresetName)
                .style(move |_: &iced::Theme, status| {
                    style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                }),
        )
        .push(secondary_button(
            t,
            "Save Template",
            ExportModalMessage::SaveTemplate,
        ));
    let delete = secondary_button(t, "Delete Template", ExportModalMessage::DeleteTemplate);
    row_items = row_items.push(if can_delete {
        delete
    } else {
        disabled_tooltip(t, delete, "Select a custom template first")
    });
    let mut column: Column<'a, ExportModalMessage> = column![row_items].spacing(4. * s);
    if let Some(notice) = &state.template_notice {
        column = column.push(
            text(notice.clone())
                .size(style::FONT_HUD * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }
    column.into()
}

fn field_row<'a>(t: &'a ThemeTokens, title: &'a str, control: View<'a>) -> View<'a> {
    let s = t.ui_scale;
    row![
        container(label(t, title)).width(Length::Fixed(110. * s)),
        control,
    ]
    .spacing(8. * s)
    .align_y(Alignment::Center)
    .into()
}

fn container_choices<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let mut choices: Row<'a, ExportModalMessage> = Row::new().spacing(2. * s);
    for (container, label) in [
        (ExportContainer::Mp4, "MP4"),
        (ExportContainer::Mkv, "MKV"),
        (ExportContainer::Mov, "MOV"),
        (ExportContainer::Webm, "WebM"),
    ] {
        let active = state.config.container == container;
        let control = segment_button(
            t,
            label,
            active,
            enabled.then_some(ExportModalMessage::ContainerChanged(container)),
        );
        choices = choices.push(with_disabled_reason(t, control, enabled, reason));
    }
    choices.into()
}

fn codec_pick<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let options = vec!["h264".to_owned(), "hevc".to_owned(), "av1".to_owned()];
    let selected = state.config.codec.clone();
    let control: View<'a> = if enabled {
        pick_list(options, Some(selected), ExportModalMessage::CodecChanged)
            .text_size(style::FONT_CONTROL * t.ui_scale)
            .padding([5. * t.ui_scale, 8. * t.ui_scale])
            .width(Length::Fixed(110. * t.ui_scale))
            .style(move |_: &iced::Theme, status| {
                style::pick_list_style(t, !matches!(status, pick_list::Status::Active))
            })
            .into()
    } else {
        pick_list(options, Some(selected), |_| ExportModalMessage::Noop)
            .text_size(style::FONT_CONTROL * t.ui_scale)
            .padding([5. * t.ui_scale, 8. * t.ui_scale])
            .width(Length::Fixed(110. * t.ui_scale))
            .style(move |_, _| style::pick_list_style(t, false))
            .into()
    };
    with_disabled_reason(t, control, enabled, reason)
}

fn encoder_label(info: &EncoderInfo) -> String {
    let kind = match info.kind {
        EncoderKind::Hardware => "HW",
        EncoderKind::Software => "SW",
    };
    if info.available {
        match info.measured_ms {
            Some(ms) => format!("{} · {kind} · {:.0} ms", info.id, ms),
            None => format!("{} · {kind}", info.id),
        }
    } else {
        format!("{} · {kind} · unavailable", info.id)
    }
}

fn encoder_pick<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let auto_label = "Auto (HW)";
    let options: Vec<String> = std::iter::once(auto_label.to_owned())
        .chain(encoders.iter().map(encoder_label))
        .collect();
    let selected = match &state.config.encoder_id {
        EncoderSelection::AutoHw => auto_label.to_owned(),
        EncoderSelection::Specific(id) => encoders
            .iter()
            .find(|info| info.id.eq_ignore_ascii_case(id.trim()))
            .map_or_else(|| id.clone(), encoder_label),
    };
    let control: View<'a> = if enabled {
        pick_list(options, Some(selected), move |label: String| {
            if label == auto_label {
                ExportModalMessage::EncoderChanged(EncoderSelection::AutoHw)
            } else {
                let id = encoders
                    .iter()
                    .find(|info| encoder_label(info) == label)
                    .map_or(label, |info| info.id.clone());
                ExportModalMessage::EncoderChanged(EncoderSelection::Specific(id))
            }
        })
        .text_size(style::FONT_CONTROL * t.ui_scale)
        .padding([5. * t.ui_scale, 8. * t.ui_scale])
        .width(Length::Fixed(210. * t.ui_scale))
        .style(move |_: &iced::Theme, status| {
            style::pick_list_style(t, !matches!(status, pick_list::Status::Active))
        })
        .into()
    } else {
        pick_list(options, Some(selected), |_| ExportModalMessage::Noop)
            .text_size(style::FONT_CONTROL * t.ui_scale)
            .padding([5. * t.ui_scale, 8. * t.ui_scale])
            .width(Length::Fixed(210. * t.ui_scale))
            .style(move |_, _| style::pick_list_style(t, false))
            .into()
    };
    with_disabled_reason(t, control, enabled, reason)
}

fn encoder_detail<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
) -> View<'a> {
    let s = t.ui_scale;
    let Some(info) = state.effective_encoder(encoders) else {
        return text("No encoder available — waiting for encoder probes")
            .size(style::FONT_HUD * s)
            .color(t.ui.warning.to_iced())
            .into();
    };
    let content = if info.available {
        format!(
            "{} · {}{}",
            info.id,
            info.measured_ms.map_or_else(
                || "measured speed unavailable".to_owned(),
                |ms| format!("{ms:.0} ms one-frame probe"),
            ),
            info.reason
                .as_deref()
                .map_or_else(String::new, |r| format!(" · {r}"))
        )
    } else {
        format!(
            "Unavailable: {} — {}",
            info.id,
            info.reason.as_deref().unwrap_or("unknown reason")
        )
    };
    let detail = text(content)
        .size(style::FONT_HUD * s)
        .color(if info.available {
            t.ui.text_secondary.to_iced()
        } else {
            t.ui.danger.to_iced()
        });
    if info.available {
        detail.into()
    } else {
        tooltip(
            detail,
            container(
                text(
                    info.reason
                        .clone()
                        .unwrap_or_else(|| "Unavailable".to_owned()),
                )
                .size(style::FONT_HUD * s)
                .color(t.ui.text_primary.to_iced()),
            )
            .padding([3. * s, 6. * s])
            .style(move |_| style::tooltip_box(t)),
            tooltip::Position::Top,
        )
        .into()
    }
}

fn resolution_row<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    project: &'a Project,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let fields_enabled = enabled && !state.match_project;
    let fields_reason =
        reason.or_else(|| state.match_project.then_some("Match Project is enabled"));
    let mut content: Row<'a, ExportModalMessage> =
        Row::new().spacing(6. * s).align_y(Alignment::Center);
    content = content.push(with_disabled_reason(
        t,
        toggle_control(
            t,
            "Match Project",
            state.match_project,
            enabled.then_some(ExportModalMessage::MatchProjectToggled(
                !state.match_project,
            )),
        ),
        enabled,
        reason,
    ));
    content = content.push(label(t, "W"));
    content = content.push(with_disabled_reason(
        t,
        numeric_input(
            t,
            &state.width_text,
            fields_enabled.then_some(ExportModalMessage::WidthChanged(String::new())),
            64.,
        ),
        enabled,
        fields_reason,
    ));
    content = content.push(label(t, "×"));
    content = content.push(with_disabled_reason(
        t,
        numeric_input(
            t,
            &state.height_text,
            fields_enabled.then_some(ExportModalMessage::HeightChanged(String::new())),
            64.,
        ),
        enabled,
        fields_reason,
    ));
    content = content.push(label(t, "FPS"));
    content = content.push(with_disabled_reason(
        t,
        numeric_input(
            t,
            &state.fps_text,
            fields_enabled.then_some(ExportModalMessage::FpsChanged(String::new())),
            64.,
        ),
        enabled,
        fields_reason,
    ));
    content
        .push(label(
            t,
            format!("Project {}×{}", project.canvas.width, project.canvas.height),
        ))
        .into()
}

fn bit_depth_row<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let ten_bit = state.config.pixel_format.is_10bit();
    let ten_reason = state.disabled_reason(ExportField::BitDepth10, encoders);
    let ten_reason = ten_reason.as_deref().or(reason);
    let eight_enabled = enabled;
    let ten_enabled = enabled && ten_reason.is_none();
    row![
        with_disabled_reason(
            t,
            segment_button(
                t,
                "8-bit",
                !ten_bit,
                eight_enabled.then_some(ExportModalMessage::BitDepthChanged(false)),
            ),
            eight_enabled,
            reason,
        ),
        with_disabled_reason(
            t,
            segment_button(
                t,
                "10-bit",
                ten_bit,
                ten_enabled.then_some(ExportModalMessage::BitDepthChanged(true)),
            ),
            ten_enabled,
            ten_reason,
        ),
    ]
    .spacing(4. * t.ui_scale)
    .align_y(Alignment::Center)
    .into()
}

fn rate_control_section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let kind = state.config.rate_control.kind();
    let mut modes: Row<'a, ExportModalMessage> = Row::new().spacing(4. * s);
    for (label, mode) in [
        ("CBR", RateControlKind::Cbr),
        ("VBR", RateControlKind::Vbr),
        ("CQP", RateControlKind::Cqp),
        ("CRF", RateControlKind::Crf),
    ] {
        let disabled = state.disabled_reason(ExportField::RateControl(mode), encoders);
        let allowed = enabled && disabled.is_none();
        let active = kind == mode;
        let control = segment_button(
            t,
            label,
            active,
            allowed.then_some(ExportModalMessage::RateControlKindChanged(mode)),
        );
        let reason_for_mode = disabled.as_deref().or(reason);
        modes = modes.push(with_disabled_reason(t, control, allowed, reason_for_mode));
    }

    let mut mode_fields: Row<'a, ExportModalMessage> =
        Row::new().spacing(6. * s).align_y(Alignment::Center);
    match &state.config.rate_control {
        RateControl::Cbr { .. } => {
            mode_fields = mode_fields
                .push(label(t, "Bitrate (kbps)"))
                .push(with_disabled_reason(
                    t,
                    numeric_input(
                        t,
                        &state.bitrate_text,
                        enabled.then(|| ExportModalMessage::BitrateChanged(String::new())),
                        110.,
                    ),
                    enabled,
                    reason,
                ));
        }
        RateControl::Vbr { .. } => {
            mode_fields = mode_fields
                .push(label(t, "Target (kbps)"))
                .push(with_disabled_reason(
                    t,
                    numeric_input(
                        t,
                        &state.bitrate_text,
                        enabled.then(|| ExportModalMessage::BitrateChanged(String::new())),
                        100.,
                    ),
                    enabled,
                    reason,
                ))
                .push(label(t, "Max (kbps)"))
                .push(with_disabled_reason(
                    t,
                    numeric_input(
                        t,
                        &state.max_bitrate_text,
                        enabled.then(|| ExportModalMessage::MaxBitrateChanged(String::new())),
                        100.,
                    ),
                    enabled,
                    reason,
                ));
        }
        RateControl::Cqp { .. } => {
            mode_fields = mode_fields.push(label(t, "QP")).push(with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.qp_text,
                    enabled.then(|| ExportModalMessage::QpChanged(String::new())),
                    80.,
                ),
                enabled,
                reason,
            ));
        }
        RateControl::Crf { .. } => {
            mode_fields = mode_fields.push(label(t, "CRF")).push(with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.crf_text,
                    enabled.then(|| ExportModalMessage::CrfChanged(String::new())),
                    80.,
                ),
                enabled,
                reason,
            ));
        }
    }

    column![modes, mode_fields].spacing(6. * s).into()
}

fn range_row<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    project: &'a Project,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let whole = state.config.range.is_none();
    let work_area = project.timeline.work_area;
    let work_reason = if enabled && work_area.is_none() {
        Some("Set work area (I/O) first")
    } else {
        reason
    };
    row![
        with_disabled_reason(
            t,
            segment_button(
                t,
                "Whole Timeline",
                whole,
                enabled.then_some(ExportModalMessage::RangeWhole),
            ),
            enabled,
            reason,
        ),
        with_disabled_reason(
            t,
            segment_button(
                t,
                "Work Area In/Out",
                !whole,
                (work_reason.is_none()).then_some(ExportModalMessage::RangeWorkArea),
            ),
            work_reason.is_none(),
            work_reason,
        ),
        text(match work_area {
            Some((start, end)) => format!(
                "{} – {}",
                crate::timeline::format_timecode_us(start),
                crate::timeline::format_timecode_us(end)
            ),
            None => "No work area".to_owned(),
        })
        .size(style::FONT_HUD * s)
        .color(t.ui.text_muted.to_iced()),
    ]
    .spacing(6. * s)
    .align_y(Alignment::Center)
    .into()
}

fn streams_row<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
    video_enabled: bool,
    video_reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let alpha_disabled = state.disabled_reason(ExportField::ExportAlpha, encoders);
    let alpha_reason = alpha_disabled.as_deref().or(video_reason);
    let alpha_enabled = video_enabled && alpha_reason.is_none();
    row![
        toggle_control(
            t,
            "Include Video",
            state.config.include_video,
            Some(ExportModalMessage::IncludeVideoToggled(
                !state.config.include_video
            )),
        ),
        toggle_control(
            t,
            "Include Audio",
            state.config.include_audio,
            Some(ExportModalMessage::IncludeAudioToggled(
                !state.config.include_audio
            )),
        ),
        with_disabled_reason(
            t,
            toggle_control(
                t,
                "Export Alpha",
                state.config.export_alpha,
                alpha_enabled.then_some(ExportModalMessage::ExportAlphaToggled(
                    !state.config.export_alpha
                )),
            ),
            alpha_enabled,
            alpha_reason,
        ),
    ]
    .spacing(12. * s)
    .align_y(Alignment::Center)
    .into()
}

fn audio_section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    let s = t.ui_scale;
    let codec = state.config.resolved_audio_codec();
    let codec_options = vec!["AAC".to_owned(), "Opus".to_owned()];
    let selected_codec = match codec {
        kerframe_core::AudioCodec::Aac => "AAC",
        kerframe_core::AudioCodec::Opus => "Opus",
    };
    let codec_pick: View<'a> = if enabled {
        pick_list(
            codec_options,
            Some(selected_codec.to_owned()),
            |label: String| {
                let codec = if label == "Opus" {
                    kerframe_core::AudioCodec::Opus
                } else {
                    kerframe_core::AudioCodec::Aac
                };
                ExportModalMessage::AudioCodecChanged(codec)
            },
        )
        .text_size(style::FONT_CONTROL * s)
        .padding([5. * s, 8. * s])
        .width(Length::Fixed(110. * s))
        .style(move |_: &iced::Theme, status| {
            style::pick_list_style(t, !matches!(status, pick_list::Status::Active))
        })
        .into()
    } else {
        pick_list(codec_options, Some(selected_codec.to_owned()), |_| {
            ExportModalMessage::Noop
        })
        .text_size(style::FONT_CONTROL * s)
        .padding([5. * s, 8. * s])
        .width(Length::Fixed(110. * s))
        .style(move |_, _| style::pick_list_style(t, false))
        .into()
    };
    let normalize = state.config.target_lufs.is_some();
    let mut content: Row<'a, ExportModalMessage> =
        Row::new().spacing(8. * s).align_y(Alignment::Center);
    content = content
        .push(label(t, "Codec"))
        .push(with_disabled_reason(t, codec_pick, enabled, reason))
        .push(label(t, "Bitrate (kbps)"))
        .push(with_disabled_reason(
            t,
            numeric_input(
                t,
                &state.audio_bitrate_text,
                enabled.then(|| ExportModalMessage::AudioBitrateChanged(String::new())),
                90.,
            ),
            enabled,
            reason,
        ))
        .push(with_disabled_reason(
            t,
            toggle_control(
                t,
                "Loudness Normalization (LUFS)",
                normalize,
                enabled.then_some(ExportModalMessage::NormalizeLufsToggled(!normalize)),
            ),
            enabled,
            reason,
        ));
    if normalize {
        content = content.push(with_disabled_reason(
            t,
            numeric_input(
                t,
                &state.lufs_text,
                enabled.then(|| ExportModalMessage::LufsChanged(String::new())),
                70.,
            ),
            enabled,
            reason,
        ));
    }
    content.into()
}

fn options_section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    _encoders: &'a [EncoderInfo],
) -> View<'a> {
    let s = t.ui_scale;
    let chapters_allowed = state.config.container.supports_chapters();
    let chapter_control = toggle_control(
        t,
        "Chapters from Markers",
        state.config.chapters_from_markers,
        chapters_allowed.then_some(ExportModalMessage::ChaptersToggled(
            !state.config.chapters_from_markers,
        )),
    );
    let chapters_reason = (!chapters_allowed).then_some("This container does not support chapters");
    let mut controls: Row<'a, ExportModalMessage> =
        Row::new().spacing(12. * s).align_y(Alignment::Center);
    controls = controls
        .push(with_disabled_reason(
            t,
            chapter_control,
            chapters_allowed,
            chapters_reason,
        ))
        .push(toggle_control(
            t,
            "Use Render Cache (opt-in)",
            state.config.use_render_cache,
            Some(ExportModalMessage::UseRenderCacheToggled(
                !state.config.use_render_cache,
            )),
        ));
    let smart = toggle_control(t, "Smart Cut (v1.1)", false, None);
    controls = controls.push(disabled_tooltip(t, smart, "Smart Cut is planned for v1.1"));
    controls.into()
}

fn advanced_toggle<'a>(state: &'a ExportModalState, t: &'a ThemeTokens) -> View<'a> {
    let s = t.ui_scale;
    let marker = if state.advanced_open { "▾" } else { "▸" };
    let label = format!("{marker} Advanced");
    button(
        container(
            text(label)
                .size(style::FONT_CONTROL * s)
                .wrapping(text::Wrapping::None)
                .color(t.ui.text_secondary.to_iced()),
        )
        .height(Fill)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 8. * s])
    .on_press(ExportModalMessage::ToggleAdvanced)
    .style(move |_: &iced::Theme, status| style::button_ghost(t, status))
    .into()
}

fn advanced_section<'a>(
    state: &'a ExportModalState,
    t: &'a ThemeTokens,
    encoders: &'a [EncoderInfo],
) -> View<'a> {
    let s = t.ui_scale;
    let video_enabled = state.config.include_video;
    let video_reason = (!video_enabled).then_some("Video stream is disabled");
    let profile = state.config.profile.clone().unwrap_or_default();
    let level = state.config.level.clone().unwrap_or_default();
    let mut col: Column<'a, ExportModalMessage> = Column::new().spacing(8. * s).width(Fill);

    col = col.push(
        row![
            label(t, "Profile"),
            text_input("auto", &profile)
                .size(style::FONT_CONTROL * s)
                .padding([5. * s, 8. * s])
                .width(Length::Fixed(110. * s))
                .on_input(ExportModalMessage::ProfileChanged)
                .style(move |_: &iced::Theme, status| {
                    style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                }),
            label(t, "Level"),
            text_input("auto", &level)
                .size(style::FONT_CONTROL * s)
                .padding([5. * s, 8. * s])
                .width(Length::Fixed(90. * s))
                .on_input(ExportModalMessage::LevelChanged)
                .style(move |_: &iced::Theme, status| {
                    style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                }),
        ]
        .spacing(6. * s)
        .align_y(Alignment::Center),
    );
    col = col.push(
        row![
            label(t, "Encoder Speed"),
            segment_button(
                t,
                "Fast",
                state.config.encoder_speed == EncoderSpeed::Fast,
                Some(ExportModalMessage::EncoderSpeedChanged(EncoderSpeed::Fast)),
            ),
            segment_button(
                t,
                "Quality",
                state.config.encoder_speed == EncoderSpeed::Quality,
                Some(ExportModalMessage::EncoderSpeedChanged(
                    EncoderSpeed::Quality
                )),
            ),
            label(t, "Resample Quality"),
            segment_button(
                t,
                "Fast",
                state.config.resample_quality == ResampleQuality::Fast,
                Some(ExportModalMessage::ResampleQualityChanged(
                    ResampleQuality::Fast,
                )),
            ),
            segment_button(
                t,
                "High Quality",
                state.config.resample_quality == ResampleQuality::HighQuality,
                Some(ExportModalMessage::ResampleQualityChanged(
                    ResampleQuality::HighQuality,
                )),
            ),
        ]
        .spacing(4. * s)
        .align_y(Alignment::Center),
    );
    col = col.push(toggle_control(
        t,
        "Progressive Download (faststart)",
        state.config.progressive_download,
        Some(ExportModalMessage::ProgressiveDownloadToggled(
            !state.config.progressive_download,
        )),
    ));
    let keyframe_enabled = matches!(state.config.keyframe_interval, KeyframeInterval::Frames(_));
    col = col.push(
        row![
            toggle_control(
                t,
                "Keyframe Interval (Frames)",
                keyframe_enabled,
                Some(ExportModalMessage::KeyframeEnabledToggled(
                    !keyframe_enabled
                )),
            ),
            with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.keyframe_text,
                    keyframe_enabled.then(|| ExportModalMessage::KeyframeChanged(String::new())),
                    80.,
                ),
                keyframe_enabled,
                (!keyframe_enabled).then_some("Auto keyframe interval"),
            ),
        ]
        .spacing(6. * s)
        .align_y(Alignment::Center),
    );
    let b_disabled = state.disabled_reason(ExportField::BFrames, encoders);
    let b_reason = b_disabled.as_deref().or(video_reason);
    let l_disabled = state.disabled_reason(ExportField::Lookahead, encoders);
    let l_reason = l_disabled.as_deref().or(video_reason);
    let a_disabled = state.disabled_reason(ExportField::AqStrength, encoders);
    let a_reason = a_disabled.as_deref().or(video_reason);
    col = col.push(
        row![
            label(t, "B-frames"),
            with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.b_frames_text,
                    (b_reason.is_none()).then(|| ExportModalMessage::BFramesChanged(String::new())),
                    70.,
                ),
                b_reason.is_none(),
                b_reason,
            ),
            label(t, "Lookahead"),
            with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.lookahead_text,
                    (l_reason.is_none())
                        .then(|| ExportModalMessage::LookaheadChanged(String::new())),
                    70.,
                ),
                l_reason.is_none(),
                l_reason,
            ),
            label(t, "AQ Strength"),
            with_disabled_reason(
                t,
                numeric_input(
                    t,
                    &state.aq_text,
                    (a_reason.is_none()).then(|| ExportModalMessage::AqChanged(String::new())),
                    70.,
                ),
                a_reason.is_none(),
                a_reason,
            ),
        ]
        .spacing(6. * s)
        .align_y(Alignment::Center),
    );

    let mut options: Column<'a, ExportModalMessage> = Column::new().spacing(4. * s).width(Fill);
    options = options.push(label(t, "encoder_options (key = value)"));
    for (index, (key, value)) in state.encoder_options_rows.iter().enumerate() {
        let entry: Row<'a, ExportModalMessage> = Row::new()
            .spacing(4. * s)
            .align_y(Alignment::Center)
            .push(
                text_input("key", key)
                    .size(style::FONT_HUD * s)
                    .padding([4. * s, 6. * s])
                    .width(Length::Fixed(160. * s))
                    .on_input(move |text| ExportModalMessage::EncoderOptionKeyChanged(index, text))
                    .style(move |_: &iced::Theme, status| {
                        style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                    }),
            )
            .push(label(t, "="))
            .push(
                text_input("value", value)
                    .size(style::FONT_HUD * s)
                    .padding([4. * s, 6. * s])
                    .width(Length::Fixed(180. * s))
                    .on_input(move |text| {
                        ExportModalMessage::EncoderOptionValueChanged(index, text)
                    })
                    .style(move |_: &iced::Theme, status| {
                        style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                    }),
            )
            .push(ghost_button(
                t,
                "×",
                Some(ExportModalMessage::RemoveEncoderOption(index)),
                false,
                false,
            ));
        options = options.push(entry);
    }
    options = options.push(
        row![
            secondary_button(t, "+ Add", ExportModalMessage::AddEncoderOption),
            secondary_button(
                t,
                "Copy Export Config (JSON)",
                ExportModalMessage::CopyConfigJson
            ),
        ]
        .spacing(6. * s),
    );
    col = col.push(options);
    col.into()
}

fn build_footer<'a>(state: &'a ExportModalState, t: &'a ThemeTokens) -> View<'a> {
    let s = t.ui_scale;
    let running = state.is_running();
    let validation = state.validation_error.as_deref();
    let can_export = validation.is_none() && !running;
    let export = primary_button(
        t,
        "Export",
        can_export.then_some(ExportModalMessage::StartExport),
    );
    let close = secondary_button(t, "Close", ExportModalMessage::Close);
    let mut actions: Row<'a, ExportModalMessage> =
        Row::new().spacing(6. * s).align_y(Alignment::Center);
    if running {
        actions = actions.push(primary_button(
            t,
            "Cancel",
            Some(ExportModalMessage::CancelExport),
        ));
    }
    actions = actions.push(export).push(close);
    let mut footer: Column<'a, ExportModalMessage> = Column::new().spacing(6. * s).width(Fill);
    if let Some(error) = validation {
        footer = footer.push(
            text(error)
                .size(style::FONT_HUD * s)
                .color(t.ui.danger.to_iced()),
        );
    }
    footer = footer.push(row![space::horizontal(), actions].align_y(Alignment::Center));
    footer.into()
}

fn segment_button<'a>(
    t: &'a ThemeTokens,
    name: &'a str,
    active: bool,
    msg: Option<ExportModalMessage>,
) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        name,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 8. * s])
    .on_press_maybe(msg)
    .style(move |_, status| style::button_segment(t, active, status))
    .into()
}

fn toggle_control<'a>(
    t: &'a ThemeTokens,
    name: &'a str,
    value: bool,
    msg: Option<ExportModalMessage>,
) -> View<'a> {
    let s = t.ui_scale;
    let marker = if value { "✓" } else { " " };
    button(
        row![
            text(marker)
                .size(style::FONT_CONTROL * s)
                .font(crate::fonts::GEIST_MONO)
                .color(t.ui.accent.to_iced()),
            text(name).size(style::FONT_CONTROL * s).color(if value {
                t.ui.text_primary.to_iced()
            } else {
                t.ui.text_secondary.to_iced()
            }),
        ]
        .spacing(5. * s)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 6. * s])
    .on_press_maybe(msg)
    .style(move |_, status| style::button_toggle(t, value, status))
    .into()
}

fn numeric_input<'a>(
    t: &'a ThemeTokens,
    value: &'a str,
    msg: Option<ExportModalMessage>,
    width: f32,
) -> View<'a> {
    let s = t.ui_scale;
    let enabled = msg.is_some();
    let input = text_input("", value)
        .size(style::FONT_CONTROL * s)
        .font(crate::fonts::GEIST_MONO)
        .padding([5. * s, 7. * s])
        .width(Length::Fixed(width * s))
        .style(move |_: &iced::Theme, status| {
            style::input_numeric(
                t,
                enabled && matches!(status, text_input::Status::Focused { .. }),
            )
        });
    match msg {
        Some(template) => input
            .on_input(move |text| replace_input_payload(&template, text))
            .into(),
        None => input.into(),
    }
}

fn replace_input_payload(template: &ExportModalMessage, text: String) -> ExportModalMessage {
    match template {
        ExportModalMessage::BitrateChanged(_) => ExportModalMessage::BitrateChanged(text),
        ExportModalMessage::MaxBitrateChanged(_) => ExportModalMessage::MaxBitrateChanged(text),
        ExportModalMessage::CrfChanged(_) => ExportModalMessage::CrfChanged(text),
        ExportModalMessage::QpChanged(_) => ExportModalMessage::QpChanged(text),
        ExportModalMessage::WidthChanged(_) => ExportModalMessage::WidthChanged(text),
        ExportModalMessage::HeightChanged(_) => ExportModalMessage::HeightChanged(text),
        ExportModalMessage::FpsChanged(_) => ExportModalMessage::FpsChanged(text),
        ExportModalMessage::AudioBitrateChanged(_) => ExportModalMessage::AudioBitrateChanged(text),
        ExportModalMessage::LufsChanged(_) => ExportModalMessage::LufsChanged(text),
        ExportModalMessage::KeyframeChanged(_) => ExportModalMessage::KeyframeChanged(text),
        ExportModalMessage::BFramesChanged(_) => ExportModalMessage::BFramesChanged(text),
        ExportModalMessage::LookaheadChanged(_) => ExportModalMessage::LookaheadChanged(text),
        ExportModalMessage::AqChanged(_) => ExportModalMessage::AqChanged(text),
        _ => ExportModalMessage::Noop,
    }
}

fn ghost_button<'a>(
    t: &'a ThemeTokens,
    name: &'a str,
    msg: Option<ExportModalMessage>,
    danger: bool,
    _primary: bool,
) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        name,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 8. * s])
    .on_press_maybe(msg)
    .style(move |_: &iced::Theme, status| {
        if danger {
            style::button_danger(t, status)
        } else {
            style::button_ghost(t, status)
        }
    })
    .into()
}

fn secondary_button<'a>(t: &'a ThemeTokens, name: &'a str, msg: ExportModalMessage) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        name,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 8. * s])
    .on_press(msg)
    .style(move |_, status| style::button_secondary(t, status))
    .into()
}

fn primary_button<'a>(
    t: &'a ThemeTokens,
    name: &'a str,
    msg: Option<ExportModalMessage>,
) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        name,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::MODAL_HEIGHT * s))
    .padding([0., 12. * s])
    .on_press_maybe(msg)
    .style(move |_, status| style::button_primary(t, status))
    .into()
}

fn disabled_tooltip<'a>(t: &'a ThemeTokens, content: View<'a>, reason: &'a str) -> View<'a> {
    let s = t.ui_scale;
    tooltip(
        content,
        container(
            text(reason)
                .size(style::FONT_HUD * s)
                .color(t.ui.text_primary.to_iced()),
        )
        .padding([3. * s, 6. * s])
        .style(move |_| style::tooltip_box(t)),
        tooltip::Position::Top,
    )
    .gap(4. * s)
    .into()
}

fn with_disabled_reason<'a>(
    t: &'a ThemeTokens,
    content: View<'a>,
    enabled: bool,
    reason: Option<&str>,
) -> View<'a> {
    if enabled {
        content
    } else {
        let reason = reason.unwrap_or("Unavailable");
        let s = t.ui_scale;
        tooltip(
            content,
            container(
                text(reason.to_owned())
                    .size(style::FONT_HUD * s)
                    .color(t.ui.text_primary.to_iced()),
            )
            .padding([3. * s, 6. * s])
            .style(move |_| style::tooltip_box(t)),
            tooltip::Position::Top,
        )
        .gap(4. * s)
        .into()
    }
}
