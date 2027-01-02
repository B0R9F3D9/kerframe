use super::{
    ExportField, ExportModalMessage as M, ExportModalState as State, ExportTab,
    controls::{View, action, fps_label, heading},
};
use crate::panes::timeline::format_timecode_us;
use kerframe_design::icons::Icon;
use kerframe_design::{
    fonts,
    style::{self, divider, hint, segments, toggle, toggle_maybe},
    theme::ThemeTokens as Theme,
};
use std::rc::Rc;

use iced::{
    Alignment, Fill,
    widget::{Row, button, column, container, pick_list, row, text, text_input},
};
use kerframe_core::Project;
use kerframe_core::export::{
    AudioCodec, EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed, ExportContainer,
    ExportPixelFormat, KeyframeInterval, RateControlKind, ResampleQuality,
};

pub(crate) struct Form<'a> {
    pub state: &'a State,
    pub t: &'a Theme,
    pub project: &'a Project,
    pub encoders: &'a [EncoderInfo],
    pub compact: bool,
}

impl<'a> Form<'a> {
    fn line(&self) -> Row<'a, M> {
        Row::new()
            .align_y(Alignment::Center)
            .spacing(8. * self.t.ui_scale)
    }

    fn unit(&self, label: &'static str) -> View<'a> {
        text(label)
            .size(12. * self.t.ui_scale)
            .color(self.t.ui.text_secondary.to_iced())
            .into()
    }

    fn field(&self, title: &'static str, desc: &str, control: impl Into<View<'a>>) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let mut labels = column![text(title).size(13. * s).color(t.ui.text_primary.to_iced())]
            .width(Fill)
            .spacing(3. * s);
        if !desc.is_empty() {
            labels = labels.push(
                text(desc.to_owned())
                    .size(11.5 * s)
                    .color(t.ui.text_secondary.to_iced()),
            );
        }
        let control = control.into();
        let content: View<'a> = if self.compact {
            column![labels, container(control).align_right(Fill)]
                .spacing(8. * s)
                .into()
        } else {
            row![labels, control]
                .spacing(16. * s)
                .align_y(Alignment::Center)
                .into()
        };

        column![
            container(content).width(Fill).padding([5. * s, 0.]),
            divider(t, false)
        ]
        .into()
    }

    fn number(
        &self,
        value: &str,
        width: f32,
        edit: fn(String) -> M,
        reason: Option<String>,
    ) -> View<'a> {
        self.numeric_input("", value, width, edit, reason)
    }

    fn numeric_input(
        &self,
        placeholder: &str,
        value: &str,
        width: f32,
        edit: fn(String) -> M,
        reason: Option<String>,
    ) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let enabled = reason.is_none();
        let field = text_input(placeholder, value)
            .size(12. * s)
            .font(fonts::GEIST_MONO)
            .padding([6. * s, 7. * s])
            .width(width * s)
            .on_input_maybe(enabled.then_some(edit))
            .style(move |_, status| {
                let mut input =
                    style::input_numeric(t, matches!(status, text_input::Status::Focused { .. }));
                if !enabled {
                    input.value = t.ui.text_muted.to_iced();
                    input.border.color = t.ui.border_subtle.to_iced();
                }
                input
            });
        hint(t, field.into(), reason)
    }

    fn switch(&self, value: bool, edit: fn(bool) -> M, reason: Option<String>) -> View<'a> {
        hint(
            self.t,
            toggle_maybe(self.t, value, reason.is_none().then_some(edit)),
            reason,
        )
    }

    fn pick(
        &self,
        options: Vec<String>,
        selected: String,
        width: f32,
        select: impl Fn(String) -> M + 'a,
    ) -> View<'a> {
        self.pick_with_reason(options, selected, width, select, None)
    }

    fn pick_with_reason(
        &self,
        options: Vec<String>,
        selected: String,
        width: f32,
        select: impl Fn(String) -> M + 'a,
        reason: Option<String>,
    ) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let enabled = reason.is_none();
        let content: View<'a> = if enabled {
            let options: Rc<[String]> = options.into();
            let index = options.iter().position(|option| option == &selected);
            let select = Rc::new(select);
            let widget = pick_list(Rc::clone(&options), Some(selected), {
                let select = Rc::clone(&select);
                move |value| select(value)
            })
            .on_open(M::Dropdown(true))
            .on_close(M::Dropdown(false))
            .handle(Icon::pick_handle(13. * s))
            .text_size(12. * s)
            .padding([6. * s, 9. * s])
            .width(width * s)
            .style(move |_, status| {
                style::pick_list_style(t, !matches!(status, pick_list::Status::Active))
            })
            .menu_style(move |_| iced::overlay::menu::Style {
                background: t.ui.bg_panel.to_iced().into(),
                border: style::pick_list_style(t, false).border,
                text_color: t.ui.text_primary.to_iced(),
                selected_text_color: t.ui.text_primary.to_iced(),
                selected_background: t.ui.bg_hover.to_iced().into(),
                shadow: Default::default(),
            })
            .into();
            kerframe_design::widgets::wheel::attach_wheel(
                widget,
                options,
                index,
                true,
                move |value| select(value),
            )
        } else {
            container(
                text(selected)
                    .size(12. * s)
                    .color(t.ui.text_muted.to_iced()),
            )
            .width(width * s)
            .padding([6. * s, 9. * s])
            .style(move |_| container::Style {
                background: Some(t.ui.bg_surface.to_iced().into()),
                border: iced::Border {
                    color: t.ui.border_subtle.to_iced(),
                    width: t.metrics.border_width,
                    radius: t.metrics.radius_sm.into(),
                },
                ..Default::default()
            })
            .into()
        };
        hint(t, content, reason)
    }

    pub(crate) fn body(&self) -> View<'a> {
        match self.state.active_tab {
            ExportTab::Video if self.state.config.include_video => {
                column![self.video(), self.advanced()].into()
            }
            ExportTab::Video => self.video(),
            ExportTab::Audio => self.audio(),
            ExportTab::File => self.delivery(),
        }
    }

    pub(crate) fn output(&self) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let c = &self.state.config;
        let paths = self.output_paths();
        let formats = segments(
            t,
            [
                ("MP4", ExportContainer::Mp4, None),
                ("MKV", ExportContainer::Mkv, None),
                ("MOV", ExportContainer::Mov, None),
                ("WebM", ExportContainer::Webm, None),
            ],
            c.container,
            M::ContainerChanged,
        );
        let reason = self
            .project
            .timeline
            .work_area
            .is_none()
            .then(|| "Set work area (I/O) first".to_owned());
        let range = segments(
            t,
            [("Whole Timeline", false, None), ("Work Area", true, reason)],
            c.range.is_some(),
            |work| {
                if work {
                    M::RangeWorkArea
                } else {
                    M::RangeWhole
                }
            },
        );
        let duration = text(format_timecode_us(self.state.duration_us(self.project)))
            .size(11. * s)
            .font(fonts::GEIST_MONO)
            .color(t.ui.text_secondary.to_iced());

        let format = self.line().push(self.unit("Format")).push(formats);
        let range = self
            .line()
            .push(self.unit("Range"))
            .push(range)
            .push(duration);
        let choices: View = if self.compact {
            column![format, range].spacing(6. * s).into()
        } else {
            row![format, iced::widget::space::horizontal(), range].into()
        };

        column![paths, choices, divider(t, false), self.tabs()]
            .spacing(9. * s)
            .padding([10. * s, 20. * s])
            .width(Fill)
            .into()
    }
    fn output_paths(&self) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let (directory, name) = self.state.output_parts();
        let input = |placeholder: &str, value: &str| {
            text_input(placeholder, value)
                .size(12. * s)
                .padding([6. * s, 8. * s])
                .style(move |_, status| {
                    style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
                })
        };
        let file = self
            .line()
            .push(self.unit("File name"))
            .push(input("File name", name).on_input(M::FileNameChanged));
        let location_value = container(
            text(if directory.is_empty() {
                "Current directory"
            } else {
                directory
            })
            .size(12. * s)
            .wrapping(text::Wrapping::None)
            .color(if directory.is_empty() {
                t.ui.text_muted.to_iced()
            } else {
                t.ui.text_primary.to_iced()
            }),
        )
        .width(Fill)
        .padding([6. * s, 8. * s])
        .clip(true)
        .style(move |_| container::Style {
            background: Some(t.ui.bg_surface.to_iced().into()),
            border: iced::Border {
                color: t.ui.border_subtle.to_iced(),
                width: t.metrics.border_width,
                radius: t.metrics.radius_sm.into(),
            },
            ..Default::default()
        });
        let location = self
            .line()
            .push(self.unit("Location"))
            .push(location_value)
            .push(action(
                t,
                "Browse…",
                Some(M::BrowseOutputPath),
                style::button_secondary,
            ));
        let paths: View = if self.compact {
            column![file, location].spacing(6. * s).into()
        } else {
            row![
                file.width(iced::Length::FillPortion(2)),
                location.width(iced::Length::FillPortion(3))
            ]
            .spacing(16. * s)
            .into()
        };

        paths
    }

    fn tabs(&self) -> View<'a> {
        let t = self.t;
        let c = &self.state.config;
        let tabs = segments(
            t,
            [
                ("Video", ExportTab::Video, None),
                ("Audio", ExportTab::Audio, None),
                ("File", ExportTab::File, None),
            ],
            self.state.active_tab,
            M::TabChanged,
        );

        let (label, switch) = match self.state.active_tab {
            ExportTab::Video => (
                "Include Video",
                toggle(t, c.include_video, M::IncludeVideoToggled),
            ),
            ExportTab::Audio => (
                "Include Audio",
                toggle(t, c.include_audio, M::IncludeAudioToggled),
            ),
            ExportTab::File => return tabs,
        };

        self.line()
            .push(tabs)
            .push(iced::widget::space::horizontal())
            .push(self.unit(label))
            .push(switch)
            .into()
    }

    fn video(&self) -> View<'a> {
        let t = self.t;
        let a = self.state;
        let c = &a.config;
        if !c.include_video {
            return self.unit(if c.include_audio {
                "Audio-only export"
            } else {
                "Video disabled"
            });
        }

        let codecs = ["h264", "hevc", "av1", "prores", "dnxhr", "vp9"]
            .into_iter()
            .filter(|codec| c.container.supports_video_codec(codec))
            .map(str::to_owned)
            .collect();
        let codec = self.pick(codecs, c.codec.clone(), 130., M::CodecChanged);
        let encoder = match c.encoder_id {
            EncoderSelection::AutoHw => a
                .effective_encoder(self.encoders)
                .filter(|info| info.available)
                .map_or_else(
                    || "No matching encoder".to_owned(),
                    |info| format!("Selected: {}", encoder_label(info)),
                ),
            EncoderSelection::Specific(_) => String::new(),
        };

        let canvas = &self.project.canvas;
        let desc = format!(
            "Use canvas {}×{} @ {} fps",
            canvas.width,
            canvas.height,
            fps_label(canvas.fps)
        );
        let locked = a
            .match_project
            .then(|| "Match Project is enabled".to_owned());
        let size = self
            .line()
            .push(self.number(&a.width_text, 78., M::WidthChanged, locked.clone()))
            .push(self.unit("×"))
            .push(self.number(&a.height_text, 78., M::HeightChanged, locked.clone()))
            .push(self.unit("px"))
            .push(self.number(&a.fps_text, 100., M::FpsChanged, locked))
            .push(self.unit("fps"));

        let supports_422 = a.effective_encoder(self.encoders).is_some_and(|info| {
            info.capabilities
                .supported_pixel_formats
                .contains(&ExportPixelFormat::Yuv422p10le)
        });
        let depth = segments(
            t,
            [
                ("8-bit", Some(false), None),
                (
                    "10-bit",
                    Some(true),
                    a.disabled_reason(ExportField::BitDepth10, self.encoders),
                ),
            ]
            .into_iter()
            .chain(supports_422.then_some(("10-bit 4:2:2", None, None))),
            (c.pixel_format != ExportPixelFormat::Yuv422p10le).then_some(c.pixel_format.is_10bit()),
            |depth| depth.map_or(M::Select422, M::BitDepthChanged),
        );
        let alpha = self.switch(
            c.export_alpha,
            M::ExportAlphaToggled,
            a.disabled_reason(ExportField::ExportAlpha, self.encoders),
        );

        column![]
            .push(self.field("Codec", "", codec))
            .push(self.field("Encoder", &encoder, self.encoder_pick()))
            .push(self.field(
                "Match project",
                &desc,
                toggle(t, a.match_project, M::MatchProjectToggled),
            ))
            .push(self.field("Resolution & FPS", "", size))
            .push(self.field("Bit depth", "", depth))
            .push(self.field("Rate control", "", self.rates()))
            .push(self.field("Export alpha", "", alpha))
            .into()
    }

    fn encoder_pick(&self) -> View<'a> {
        let c = &self.state.config;
        let auto = auto_label(self.state, self.encoders);
        let mut entries: Vec<_> = encoder_choices(&c.codec, self.encoders)
            .into_iter()
            .map(|info| (encoder_label(info), info.id.clone()))
            .collect();

        let selected = match &c.encoder_id {
            EncoderSelection::AutoHw => auto.to_owned(),
            EncoderSelection::Specific(id) => {
                if let Some((label, _)) =
                    entries.iter().find(|(_, key)| key.eq_ignore_ascii_case(id))
                {
                    label.clone()
                } else {
                    let label = format!("{id} (Unavailable)");
                    entries.push((label.clone(), id.clone()));
                    label
                }
            }
        };

        let labels = std::iter::once(auto.to_owned())
            .chain(entries.iter().map(|(label, _)| label.clone()))
            .collect();
        self.pick(labels, selected, 290., move |label| {
            let selection = entries
                .iter()
                .find(|(name, _)| name == &label)
                .map_or(EncoderSelection::AutoHw, |(_, id)| {
                    EncoderSelection::Specific(id.clone())
                });
            M::EncoderChanged(selection)
        })
    }

    fn rates(&self) -> View<'a> {
        use RateControlKind::{Cbr, Cqp, Crf, Vbr};
        let a = self.state;
        let mode = a.config.rate_control.kind();
        let choices =
            [("CBR", Cbr), ("VBR", Vbr), ("CQP", Cqp), ("CRF", Crf)].map(|(label, kind)| {
                (
                    label,
                    kind,
                    a.disabled_reason(ExportField::RateControl(kind), self.encoders),
                )
            });
        let track = segments(self.t, choices, mode, M::RateControlKindChanged);
        let bitrate = || self.number(&a.bitrate_text, 82., M::BitrateChanged, None);
        let fields = match mode {
            Cbr => self
                .line()
                .push(self.unit("Bitrate"))
                .push(bitrate())
                .push(self.unit("kbps")),
            Vbr => {
                let mut fields = self.line().push(self.unit("Target")).push(bitrate());
                if !a.target_only_vbr(self.encoders) {
                    fields = fields.push(self.unit("Max")).push(self.number(
                        &a.max_bitrate_text,
                        82.,
                        M::MaxBitrateChanged,
                        None,
                    ));
                }
                fields.push(self.unit("kbps"))
            }
            Crf => self.line().push(self.unit("CRF")).push(self.number(
                &a.crf_text,
                76.,
                M::CrfChanged,
                None,
            )),
            Cqp => self.line().push(self.unit("QP")).push(self.number(
                &a.qp_text,
                76.,
                M::QpChanged,
                None,
            )),
        };
        column![track, fields]
            .align_x(Alignment::End)
            .spacing(8. * self.t.ui_scale)
            .into()
    }

    fn audio(&self) -> View<'a> {
        let a = self.state;
        let c = &a.config;
        if !c.include_audio {
            return self.unit(if c.include_video {
                "Video-only export"
            } else {
                "Audio disabled"
            });
        }

        let selected = match c.resolved_audio_codec() {
            AudioCodec::Aac => "AAC",
            AudioCodec::Opus => "Opus",
        };
        let codec = self.pick(
            vec!["AAC".into(), "Opus".into()],
            selected.into(),
            100.,
            |name| {
                M::AudioCodecChanged(if name == "AAC" {
                    AudioCodec::Aac
                } else {
                    AudioCodec::Opus
                })
            },
        );
        let bitrate = self
            .line()
            .push(codec)
            .push(self.number(&a.audio_bitrate_text, 76., M::AudioBitrateChanged, None))
            .push(self.unit("kbps"));
        let enabled = c.target_lufs.is_some();
        let mut loudness = self
            .line()
            .push(toggle(self.t, enabled, M::NormalizeLufsToggled));
        if enabled {
            loudness = loudness
                .push(self.number(&a.lufs_text, 72., M::LufsChanged, None))
                .push(self.unit("LUFS"));
        }

        column![]
            .push(self.field("Audio codec & bitrate", "", bitrate))
            .push(self.field("Loudness normalization", "", loudness))
            .into()
    }

    fn delivery(&self) -> View<'a> {
        let t = self.t;
        let c = &self.state.config;
        let reason = (!c.container.supports_chapters())
            .then(|| "This container does not support chapters".to_owned());
        let chapters = self.switch(c.chapters_from_markers, M::ChaptersToggled, reason);
        let cache = toggle(t, c.use_render_cache, M::UseRenderCacheToggled);
        let reason = (!matches!(c.container, ExportContainer::Mp4 | ExportContainer::Mov))
            .then(|| "Available for MP4 and MOV".to_owned());
        let progressive = self.switch(
            c.progressive_download,
            M::ProgressiveDownloadToggled,
            reason,
        );

        column![
            self.field(
                "Progressive download",
                "Move metadata to the beginning of the file (faststart)",
                progressive
            ),
            self.field(
                "Chapters from markers",
                "Embed timeline markers as container chapters",
                chapters
            ),
            self.field(
                "Use render cache",
                "Opt-in draft export from cached frames. Off by default.",
                cache
            ),
            self.options()
        ]
        .into()
    }
}

pub(crate) fn auto_label(state: &State, encoders: &[EncoderInfo]) -> &'static str {
    match state.auto_encoder(encoders).map(|info| info.kind) {
        Some(EncoderKind::Hardware) => "Auto (Hardware)",
        Some(EncoderKind::Software) => "Auto (Software)",
        None => "Auto",
    }
}

fn encoder_label(info: &EncoderInfo) -> String {
    let kind = match info.kind {
        EncoderKind::Hardware => "Hardware",
        EncoderKind::Software => "Software",
    };
    format!("{} ({kind})", info.id)
}

pub(crate) fn encoder_choices<'a>(
    codec: &str,
    encoders: &'a [EncoderInfo],
) -> Vec<&'a EncoderInfo> {
    let mut choices: Vec<_> = encoders
        .iter()
        .filter(|info| info.available && info.codec.eq_ignore_ascii_case(codec))
        .collect();
    choices.sort_by_key(|info| info.kind == EncoderKind::Software);
    choices
}

impl<'a> Form<'a> {
    fn advanced(&self) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let a = self.state;
        let c = &a.config;
        let header = button(
            row![
                Icon::disclosure(!a.advanced_open).view(14. * s),
                heading(t, "Advanced Encoding")
            ]
            .spacing(5. * s)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding([6. * s, 0.])
        .on_press(M::ToggleAdvanced)
        .style(move |_, status| style::button_ghost(t, status));
        let section = column![header, divider(t, false)];
        if !a.advanced_open {
            return section.into();
        }

        let disabled = (!c.include_video).then(|| "Video stream is disabled".to_owned());
        let profile_choices: Vec<String> = std::iter::once("Auto".to_owned())
            .chain(a.profile_options(self.encoders))
            .collect();
        let level_choices: Vec<String> = std::iter::once("Auto".to_owned())
            .chain(a.level_options(self.encoders))
            .collect();
        let profile = self
            .line()
            .push(self.unit("Profile"))
            .push(self.pick_with_reason(
                profile_choices,
                c.profile.clone().unwrap_or_else(|| "Auto".to_owned()),
                110.,
                M::ProfileChanged,
                a.profile_disabled_reason(self.encoders),
            ))
            .push(self.unit("Level"))
            .push(self.pick_with_reason(
                level_choices,
                c.level.clone().unwrap_or_else(|| "Auto".to_owned()),
                90.,
                M::LevelChanged,
                a.level_disabled_reason(self.encoders),
            ));
        let speed = segments(
            t,
            [
                ("Fast", EncoderSpeed::Fast, disabled.clone()),
                ("Quality", EncoderSpeed::Quality, disabled.clone()),
            ],
            c.encoder_speed,
            M::EncoderSpeedChanged,
        );
        let quality = segments(
            t,
            [
                ("Fast", ResampleQuality::Fast, disabled.clone()),
                ("High Quality", ResampleQuality::HighQuality, disabled),
            ],
            c.resample_quality,
            M::ResampleQualityChanged,
        );
        let interval = self.advanced_interval();
        let mut section = section
            .push(self.field("Profile & level", "", profile))
            .push(self.field("Encoder speed", "", speed))
            .push(self.field("Resample quality", "", quality))
            .push(self.field("Keyframe interval", "", interval));

        let b_frames: fn(String) -> M = M::BFramesChanged;
        for (title, field, value, edit) in [
            ("B-frames", ExportField::BFrames, &a.b_frames_text, b_frames),
            (
                "Lookahead",
                ExportField::Lookahead,
                &a.lookahead_text,
                M::LookaheadChanged,
            ),
            (
                "AQ strength",
                ExportField::AqStrength,
                &a.aq_text,
                M::AqChanged,
            ),
        ] {
            let reason = a.disabled_reason(field, self.encoders);
            section = section.push(self.field(
                title,
                "",
                self.numeric_input("auto", value, 64., edit, reason),
            ));
        }

        section.into()
    }

    fn advanced_interval(&self) -> View<'a> {
        let a = self.state;
        let c = &a.config;
        let disabled = (!c.include_video).then(|| "Video stream is disabled".to_owned());
        let custom = matches!(c.keyframe_interval, KeyframeInterval::Frames(_));
        let mut interval = self
            .line()
            .push(self.unit(if custom { "Custom" } else { "Auto" }))
            .push(self.switch(custom, M::KeyframeEnabledToggled, disabled.clone()));
        if custom {
            interval = interval
                .push(self.numeric_input(
                    "auto",
                    &a.keyframe_text,
                    76.,
                    M::KeyframeChanged,
                    disabled,
                ))
                .push(self.unit("frames"));
        }

        interval.into()
    }

    fn options(&self) -> View<'a> {
        let t = self.t;
        let s = t.ui_scale;
        let enabled = self.state.config.include_video;
        let add = action(
            t,
            "Add option",
            enabled.then_some(M::AddEncoderOption),
            style::button_secondary,
        );
        let mut table = column![self.field("Custom FFmpeg options", "", add)].spacing(6. * s);

        if enabled {
            for (index, (key, value)) in self.state.encoder_options_rows.iter().enumerate() {
                let input = |hint: &str, value: &str| {
                    text_input(hint, value)
                        .width(Fill)
                        .size(12. * s)
                        .padding([6. * s, 8. * s])
                        .font(fonts::GEIST_MONO)
                        .style(move |_, status| {
                            style::input_text(
                                t,
                                matches!(status, text_input::Status::Focused { .. }),
                            )
                        })
                };
                table = table.push(
                    self.line()
                        .push(
                            input("Key", key)
                                .on_input(move |v| M::EncoderOptionKeyChanged(index, v)),
                        )
                        .push(self.unit("="))
                        .push(
                            input("Value", value)
                                .on_input(move |v| M::EncoderOptionValueChanged(index, v)),
                        )
                        .push(
                            button(container(Icon::X.view(14. * s)).center(28. * s))
                                .padding(0)
                                .on_press(M::RemoveEncoderOption(index))
                                .style(move |_, status| style::button_ghost(t, status)),
                        ),
                );
            }
        }
        table.into()
    }
}
