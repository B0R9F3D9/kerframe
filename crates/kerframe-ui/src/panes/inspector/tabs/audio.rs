//! Audio inspector tab: Master bus, live LUFS, clip/track mix, ducking and audio FX.

use super::super::InspectorHost;
use kerframe_design::icons::Icon;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{canvas, column, container, row, space, text};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::{
    AudioChannelMode, AudioEffect, AudioTimeStretch, Clip, ClipId, EditCommand, Project,
    PropertyChange, Track, TrackId, TrackKind,
};

use super::super::model::{
    AudioEffectKind, AudioEffectTarget, InspectorField, audio_effect_params,
};
use super::super::{
    audio_channel_mode_from_label, audio_effect_kind_label, audio_effect_name, audio_stretch_label,
    ducking_source_label, ducking_would_cycle, pitch_preserved_compatible, selected_label_channel,
};
use crate::protocol::Message;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::ThemeTokens;
use kerframe_design::widgets::controls::{add_button, compact_icon};
use kerframe_session::playback::transport::Transport;

struct LufsMeter {
    tokens: ThemeTokens,
    transport: Arc<Transport>,
}

use super::{
    info_row, pick_list_control, scrub_row, section, segmented_row, selector_row, wheel_pick,
};
impl canvas::Program<Message> for LufsMeter {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        event: &canvas::Event,
        _bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if matches!(
            event,
            canvas::Event::Window(iced::window::Event::RedrawRequested(_))
        ) && self.transport.is_playing()
        {
            return Some(canvas::Action::request_redraw_at(
                Instant::now() + Duration::from_millis(100),
            ));
        }
        None
    }

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let s = self.tokens.ui_scale;
        frame.fill_rectangle(
            iced::Point::ORIGIN,
            bounds.size(),
            self.tokens.ui.bg_surface.to_iced(),
        );
        let reading = self.transport.try_meters();
        let format_lufs = |value: Option<f64>| -> String {
            value
                .filter(|value| value.is_finite())
                .map_or_else(|| "—".to_owned(), |value| format!("{value:.1}"))
        };
        let peak_db = reading.map_or_else(
            || "—".to_owned(),
            |meters| {
                let peak = meters.vu_left.max(meters.vu_right);
                if peak <= 1e-6 {
                    "-∞".to_owned()
                } else {
                    format!("{:.1}", 20.0 * peak.log10())
                }
            },
        );
        let rows = [
            ("M", reading.and_then(|r| r.loudness.momentary_lufs)),
            ("S", reading.and_then(|r| r.loudness.short_term_lufs)),
            ("I", reading.and_then(|r| r.loudness.integrated_lufs)),
        ];
        let row_height = bounds.height / 4.0;
        for (index, (label, value)) in rows.iter().enumerate() {
            let mut entry = canvas::Text::from(format!("LUFS {label}  {}", format_lufs(*value)));
            entry.position = iced::Point::new(6.0 * s, row_height * index as f32 + 2.0 * s);
            entry.size = (style::FONT_HUD * s).into();
            entry.font = fonts::GEIST_MONO;
            entry.color = match index {
                0 => self.tokens.ui.text_primary.to_iced(),
                1 => self.tokens.ui.text_secondary.to_iced(),
                _ => self.tokens.ui.text_muted.to_iced(),
            };
            entry.max_width = (bounds.width - 12.0 * s).max(1.0);
            frame.fill_text(entry);
        }
        let mut peak = canvas::Text::from(format!("Peak   {peak_db} dBFS"));
        peak.position = iced::Point::new(6.0 * s, row_height * 3.0 + 2.0 * s);
        peak.size = (style::FONT_HUD * s).into();
        peak.font = fonts::GEIST_MONO;
        peak.color = self.tokens.ui.text_secondary.to_iced();
        peak.max_width = (bounds.width - 12.0 * s).max(1.0);
        frame.fill_text(peak);
        vec![frame.into_geometry()]
    }
}

pub(crate) fn inspector_audio_tab<'a>(host: &'a impl InspectorHost) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let project = host.insp_snapshot().project();
    let selected = host.insp_primary_selected_clip().and_then(|id| {
        project
            .find_clip(&id)
            .map(|(track, _, clip)| (id, track, clip))
    });
    let mut sections: Vec<Element<'a, Message>> = Vec::new();
    if let Some((clip_id, track, clip)) = selected
        .as_ref()
        .filter(|(_, track, _)| track.kind == TrackKind::Audio)
    {
        let clip_rows = audio_clip_rows(host, clip_id, clip, project, s);
        sections.push(section(host, "audio.clip", "Clip Audio", clip_rows));
        let mut mix_rows = audio_track_rows(host, &track.id, track, s);
        if !track.audio_effects.is_empty() {
            mix_rows.extend(audio_effect_rows(
                host,
                &AudioEffectTarget::Track(track.id.clone()),
                &track.audio_effects,
            ));
        }
        sections.push(section(host, "audio.track", "Track Mix & FX", mix_rows));
        sections.push(audio_ducking_section(host, &track.id, track, project));
    } else if let Some((id, _, clip)) = selected
        && let Ok(stream) = project.detachable_audio_stream(&id)
    {
        let mut rows = vec![info_row(host, "Stream", stream.to_string(), None)];
        for target in project
            .timeline
            .tracks
            .iter()
            .filter(|t| t.accepts_detached_audio(clip))
        {
            rows.push(selector_row(
                host,
                &target.name,
                host.insp_segment_button(
                    "Detach Audio",
                    false,
                    Message::InspectorCommand {
                        label: "Detach Audio",
                        command: Box::new(EditCommand::DetachAudio {
                            video_clip_id: id.clone(),
                            target_audio_track_id: target.id.clone(),
                        }),
                    },
                ),
            ));
        }
        if rows.len() == 1 {
            rows.push(info_row(host, "Target", "No free audio track", None));
        }
        sections.push(section(host, "audio.detach", "Detach Audio", rows));
    } else {
        sections.push(section(
            host,
            "audio.clip",
            "Clip Audio",
            vec![
                text("Select an audio clip")
                    .size(style::FONT_HUD * s)
                    .color(host.insp_tokens().ui.text_secondary.to_iced())
                    .into(),
            ],
        ));
    }
    sections.push(audio_master_section(host, project, s));
    column(sections).spacing(6. * s).width(Fill).into()
}

fn audio_clip_rows<'a>(
    host: &'a impl InspectorHost,
    clip_id: &ClipId,
    clip: &Clip,
    project: &Project,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let mut clip_rows: Vec<Element<'a, Message>> = vec![
        selector_row(
            host,
            "Clip",
            host.insp_segment_button(
                "Enabled",
                clip.enabled,
                Message::Property(Box::new(PropertyChange::ClipEnabled {
                    clip_id: clip_id.clone(),
                    enabled: !clip.enabled,
                })),
            ),
        ),
        selector_row(
            host,
            "Audio",
            host.insp_segment_button(
                "Mute",
                !clip.audio.enabled,
                Message::Property(Box::new(PropertyChange::AudioEnabled {
                    clip_id: clip_id.clone(),
                    enabled: !clip.audio.enabled,
                })),
            ),
        ),
        selector_row(
            host,
            "Peak",
            host.insp_segment_button(
                "Normalize −3 dB",
                false,
                Message::InspectorNormalizePeak(clip_id.clone()),
            ),
        ),
        scrub_row(
            host,
            "Volume",
            InspectorField::AudioVolume(clip_id.clone()),
            0.1,
        ),
        scrub_row(
            host,
            "Pan",
            InspectorField::AudioPan(clip_id.clone()),
            0.005,
        ),
        scrub_row(
            host,
            "Fade In",
            InspectorField::AudioFadeIn(clip_id.clone()),
            50.0,
        ),
        scrub_row(
            host,
            "Fade Out",
            InspectorField::AudioFadeOut(clip_id.clone()),
            50.0,
        ),
        scrub_row(
            host,
            "Micro-fade",
            InspectorField::AudioMicroFade(clip_id.clone()),
            0.5,
        ),
    ];
    clip_rows.push(selector_row(
        host,
        "Channels",
        audio_channel_selector(host, clip_id, clip.audio.channel_mode),
    ));
    clip_rows.extend(audio_stretch_rows(host, clip_id, clip, s));
    if let Some(stream_selector) = audio_stream_selector(host, clip_id, clip, project) {
        clip_rows.push(selector_row(host, "Audio Stream", stream_selector));
    }
    if !clip.audio.effects.is_empty() {
        clip_rows.extend(audio_effect_rows(
            host,
            &AudioEffectTarget::Clip(clip_id.clone()),
            &clip.audio.effects,
        ));
    }
    clip_rows
}

fn audio_channel_selector<'a>(
    host: &'a impl InspectorHost,
    clip_id: &ClipId,
    current_mode: AudioChannelMode,
) -> Element<'a, Message> {
    let channel_labels = ["Stereo", "Mono Mix", "Left Only", "Right Only"];
    let options: Vec<String> = channel_labels.iter().map(|v| (*v).to_owned()).collect();
    let pick = pick_list_control(
        host,
        options,
        Some(selected_label_channel(current_mode).to_owned()),
        {
            let clip_id = clip_id.clone();
            move |label| {
                Message::Property(Box::new(PropertyChange::AudioChannelMode {
                    clip_id: clip_id.clone(),
                    value: audio_channel_mode_from_label(&label),
                }))
            }
        },
    );
    let clip_for_wheel = clip_id.clone();
    wheel_pick(
        pick,
        Box::new(move |forward| {
            let next = match (current_mode, forward) {
                (AudioChannelMode::Stereo, true) => AudioChannelMode::MonoMix,
                (AudioChannelMode::MonoMix, true) => AudioChannelMode::LeftOnly,
                (AudioChannelMode::LeftOnly, true) => AudioChannelMode::RightOnly,
                (AudioChannelMode::RightOnly, true) => AudioChannelMode::Stereo,
                (AudioChannelMode::Stereo, false) => AudioChannelMode::RightOnly,
                (AudioChannelMode::MonoMix, false) => AudioChannelMode::Stereo,
                (AudioChannelMode::LeftOnly, false) => AudioChannelMode::MonoMix,
                (AudioChannelMode::RightOnly, false) => AudioChannelMode::LeftOnly,
            };
            Some(Message::Property(Box::new(
                PropertyChange::AudioChannelMode {
                    clip_id: clip_for_wheel.clone(),
                    value: next,
                },
            )))
        }),
    )
}

fn audio_stretch_rows<'a>(
    host: &'a impl InspectorHost,
    clip_id: &ClipId,
    clip: &Clip,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let pitch_ok = pitch_preserved_compatible(&clip.time_remap);
    let mut rows: Vec<Element<'a, Message>> = vec![selector_row(
        host,
        "Time Stretch",
        segmented_row(
            host,
            vec![
                host.insp_segment_button(
                    audio_stretch_label(AudioTimeStretch::Varispeed),
                    clip.audio.time_stretch == AudioTimeStretch::Varispeed,
                    Message::Property(Box::new(PropertyChange::AudioTimeStretch {
                        clip_id: clip_id.clone(),
                        value: AudioTimeStretch::Varispeed,
                    })),
                ),
                host.insp_segment_button_enabled(
                    audio_stretch_label(AudioTimeStretch::PitchPreserved),
                    clip.audio.time_stretch == AudioTimeStretch::PitchPreserved,
                    pitch_ok,
                    Message::Property(Box::new(PropertyChange::AudioTimeStretch {
                        clip_id: clip_id.clone(),
                        value: AudioTimeStretch::PitchPreserved,
                    })),
                    "Requires constant speed 0.125×–8× without reverse",
                ),
            ],
        ),
    )];
    if !pitch_ok {
        rows.push(
            text("Pitch Preserved requires Constant speed 0.125–8× without reverse")
                .size(style::FONT_HUD * s)
                .color(host.insp_tokens().ui.warning.to_iced())
                .into(),
        );
    }
    rows
}

fn audio_stream_selector<'a>(
    host: &'a impl InspectorHost,
    clip_id: &ClipId,
    clip: &Clip,
    project: &Project,
) -> Option<Element<'a, Message>> {
    let asset_streams = clip
        .asset_id()
        .and_then(|asset_id| project.assets.get(asset_id))
        .map(|asset| asset.metadata.audio_streams.clone())
        .unwrap_or_default();
    if asset_streams.len() <= 1 {
        return None;
    }
    let labels: Vec<String> = asset_streams
        .iter()
        .map(|stream| {
            format!(
                "#{} {} | {} Hz | {} ch",
                stream.stream_index, stream.codec, stream.sample_rate, stream.channels
            )
        })
        .collect();
    let current_index = asset_streams
        .iter()
        .position(|stream| stream.stream_index == clip.audio.stream_index)
        .unwrap_or(0);
    let current_label = labels.get(current_index).cloned().unwrap_or_default();
    let stream_labels = labels.clone();
    let stream_for_select = asset_streams.clone();
    let clip_for_stream = clip_id.clone();
    let select = pick_list_control(host, labels, Some(current_label), move |label| {
        let stream_index = stream_labels
            .iter()
            .position(|candidate| *candidate == label)
            .and_then(|index| stream_for_select.get(index))
            .map_or(0, |stream| stream.stream_index);
        Message::Property(Box::new(PropertyChange::AudioStreamIndex {
            clip_id: clip_for_stream.clone(),
            stream_index,
        }))
    });
    let clip_for_wheel = clip_id.clone();
    Some(wheel_pick(
        select,
        Box::new(move |forward| {
            if asset_streams.len() <= 1 {
                return None;
            }
            let next = if forward {
                (current_index + 1) % asset_streams.len()
            } else {
                (current_index + asset_streams.len() - 1) % asset_streams.len()
            };
            Some(Message::Property(Box::new(
                PropertyChange::AudioStreamIndex {
                    clip_id: clip_for_wheel.clone(),
                    stream_index: asset_streams[next].stream_index,
                },
            )))
        }),
    ))
}

fn audio_track_rows<'a>(
    host: &'a impl InspectorHost,
    track_id: &TrackId,
    track: &Track,
    s: f32,
) -> Vec<Element<'a, Message>> {
    let mut mix_rows: Vec<Element<'a, Message>> = vec![
        info_row(host, "Track", track.name.clone(), None),
        scrub_row(
            host,
            "Track Gain",
            InspectorField::TrackGain(track_id.clone()),
            0.1,
        ),
        selector_row(
            host,
            "Mix",
            segmented_row(
                host,
                vec![
                    host.insp_segment_button(
                        "Mute",
                        track.mute,
                        Message::Property(Box::new(PropertyChange::TrackMute {
                            track_id: track_id.clone(),
                            mute: !track.mute,
                        })),
                    ),
                    host.insp_segment_button(
                        "Solo",
                        track.solo,
                        Message::Property(Box::new(PropertyChange::TrackSolo {
                            track_id: track_id.clone(),
                            solo: !track.solo,
                        })),
                    ),
                ],
            ),
        ),
    ];
    if track.audio_effects.len() < 16 {
        mix_rows.push(audio_track_add_fx(host, track_id, s));
    }
    mix_rows
}

fn audio_track_add_fx<'a>(
    host: &'a impl InspectorHost,
    track_id: &TrackId,
    s: f32,
) -> Element<'a, Message> {
    let button = |kind: AudioEffectKind| {
        add_button(
            host.insp_tokens(),
            audio_effect_kind_label(kind),
            Message::InspectorAddAudioEffect {
                target: AudioEffectTarget::Track(track_id.clone()),
                kind,
            },
        )
    };
    let add = column![
        row![
            button(AudioEffectKind::Eq3Band),
            button(AudioEffectKind::Compressor),
        ]
        .spacing(2. * s)
        .align_y(Alignment::Center),
        row![
            button(AudioEffectKind::NoiseGate),
            button(AudioEffectKind::PeakLimiter),
        ]
        .spacing(2. * s)
        .align_y(Alignment::Center),
    ]
    .spacing(2. * s)
    .width(Fill);
    row![
        text("Add FX")
            .size(12. * s)
            .width(Length::Fixed(84. * s))
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
        space().width(Length::Fixed(16. * s)),
        container(add).width(Fill),
    ]
    .spacing(4. * s)
    .align_y(iced::alignment::Vertical::Top)
    .into()
}

fn audio_ducking_section<'a>(
    host: &'a impl InspectorHost,
    track_id: &TrackId,
    track: &Track,
    project: &Project,
) -> Element<'a, Message> {
    let mut duck_sources: Vec<(String, Option<TrackId>)> = vec![("Off".to_owned(), None)];
    for candidate in project.timeline.tracks.iter().filter(|candidate| {
        candidate.kind == TrackKind::Audio
            && candidate.id != *track_id
            && !ducking_would_cycle(project, track_id, &candidate.id)
    }) {
        duck_sources.push((
            ducking_source_label(&candidate.name),
            Some(candidate.id.clone()),
        ));
    }
    let current_source = track
        .ducking
        .as_ref()
        .map(|ducking| &ducking.source_track_id);
    let current_index = duck_sources
        .iter()
        .position(|(_, id)| id.as_ref() == current_source)
        .unwrap_or(0);
    let options: Vec<String> = duck_sources
        .iter()
        .map(|(label, _)| label.clone())
        .collect();
    let current_label = duck_sources
        .get(current_index)
        .map(|(label, _)| label.clone())
        .unwrap_or_else(|| "Off".to_owned());
    let sources_for_select = duck_sources.clone();
    let track_for_select = track_id.clone();
    let select = pick_list_control(host, options, Some(current_label), move |label| {
        let source = sources_for_select
            .iter()
            .find(|(candidate, _)| *candidate == label)
            .and_then(|(_, id)| id.clone());
        Message::InspectorDucking {
            track_id: track_for_select.clone(),
            source_track_id: source,
        }
    });
    let sources_for_wheel = duck_sources;
    let track_for_wheel = track_id.clone();
    let duck_wheel = wheel_pick(
        select,
        Box::new(move |forward| {
            if sources_for_wheel.len() <= 1 {
                return None;
            }
            let next = if forward {
                (current_index + 1) % sources_for_wheel.len()
            } else {
                (current_index + sources_for_wheel.len() - 1) % sources_for_wheel.len()
            };
            Some(Message::InspectorDucking {
                track_id: track_for_wheel.clone(),
                source_track_id: sources_for_wheel[next].1.clone(),
            })
        }),
    );
    let mut duck_rows: Vec<Element<'a, Message>> =
        vec![selector_row(host, "Sidechain", duck_wheel)];
    if track.ducking.is_some() {
        duck_rows.extend([
            scrub_row(
                host,
                "Threshold",
                InspectorField::DuckingThreshold(track_id.clone()),
                0.2,
            ),
            scrub_row(
                host,
                "Ratio",
                InspectorField::DuckingRatio(track_id.clone()),
                0.05,
            ),
            scrub_row(
                host,
                "Attack",
                InspectorField::DuckingAttack(track_id.clone()),
                0.5,
            ),
            scrub_row(
                host,
                "Release",
                InspectorField::DuckingRelease(track_id.clone()),
                2.0,
            ),
        ]);
    }
    section(host, "audio.ducking", "Ducking", duck_rows)
}

fn audio_master_section<'a>(
    host: &'a impl InspectorHost,
    project: &Project,
    s: f32,
) -> Element<'a, Message> {
    let lufs = canvas(LufsMeter {
        tokens: host.insp_tokens().clone(),
        transport: Arc::clone(host.insp_transport()),
    })
    .width(Fill)
    .height(Length::Fixed(64. * s));
    let true_peak = project.audio_master.true_peak_dbtp;
    let mut master_rows: Vec<Element<'a, Message>> = vec![
        lufs.into(),
        scrub_row(host, "Master Gain", InspectorField::AudioMasterGain, 0.1),
        selector_row(
            host,
            "True Peak",
            host.insp_segment_button(
                "Limiter",
                true_peak.is_some(),
                Message::InspectorTruePeakEnabled(true_peak.is_none()),
            ),
        ),
    ];
    if true_peak.is_some() {
        master_rows.push(scrub_row(
            host,
            "Ceiling",
            InspectorField::AudioMasterTruePeak,
            0.1,
        ));
    }
    section(host, "audio.master", "Master Bus", master_rows)
}

fn audio_effect_rows<'a>(
    host: &'a impl InspectorHost,
    target: &AudioEffectTarget,
    effects: &[AudioEffect],
) -> Vec<Element<'a, Message>> {
    let s = host.insp_tokens().ui_scale;
    let mut rows: Vec<Element<'a, Message>> = Vec::new();
    for (index, effect) in effects.iter().enumerate() {
        rows.push(
            row![
                text(audio_effect_name(effect))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .width(Fill)
                    .color(host.insp_tokens().ui.text_secondary.to_iced()),
                compact_icon(
                    host.insp_tokens(),
                    Icon::X,
                    false,
                    Message::InspectorRemoveAudioEffect {
                        target: target.clone(),
                        index,
                    },
                ),
            ]
            .spacing(4. * s)
            .align_y(Alignment::Center)
            .into(),
        );
        for (param, spec) in audio_effect_params(effect).into_iter().enumerate() {
            rows.push(scrub_row(
                host,
                spec.label,
                InspectorField::AudioEffectParam {
                    target: target.clone(),
                    index,
                    param,
                },
                0.05,
            ));
        }
    }
    rows
}
