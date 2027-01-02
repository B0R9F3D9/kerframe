use super::*;
use crate::protocol::export_presets as presets;
use crate::test_support::ensure_test_fonts;
use crate::test_support::test_renderer;
use std::sync::Arc;

use kerframe_core::export::{
    EncoderCapabilities, EncoderInfo, EncoderKind, ExportConfig, ExportPixelFormat, ExportPreset,
    RateControl, RateControlKind,
};
use kerframe_core::settings::ExportDefaults;
use kerframe_core::{
    CanvasSettings, Clip, ClipId, Project, Rational, TextClipData, Track, TrackKind,
};

fn openh264() -> EncoderInfo {
    EncoderInfo {
        id: "libopenh264".to_owned(),
        codec: "h264".to_owned(),
        kind: EncoderKind::Software,
        available: true,
        reason: None,
        measured_ms: Some(12.0),
        capabilities: EncoderCapabilities {
            supported_pixel_formats: vec![ExportPixelFormat::Yuv420p],
            supported_rate_controls: vec![
                RateControlKind::Cbr,
                RateControlKind::Vbr,
                RateControlKind::Cqp,
            ],
            max_width: 4096,
            max_height: 2304,
            supports_alpha: false,
            supported_profiles: Vec::new(),
            supported_levels: Vec::new(),
            supports_b_frames: false,
            supports_lookahead: false,
            supports_aq: false,
        },
    }
}

fn hevc_hw() -> EncoderInfo {
    EncoderInfo {
        id: "hevc_nvenc".to_owned(),
        codec: "hevc".to_owned(),
        kind: EncoderKind::Hardware,
        available: true,
        reason: None,
        measured_ms: Some(9.0),
        capabilities: EncoderCapabilities {
            supported_pixel_formats: vec![
                ExportPixelFormat::Nv12,
                ExportPixelFormat::P010le,
                ExportPixelFormat::Yuv420p,
                ExportPixelFormat::Yuv420p10le,
            ],
            supported_rate_controls: vec![
                RateControlKind::Cbr,
                RateControlKind::Vbr,
                RateControlKind::Cqp,
                RateControlKind::Crf,
            ],
            max_width: 8192,
            max_height: 8192,
            supports_alpha: false,
            supported_profiles: Vec::new(),
            supported_levels: Vec::new(),
            supports_b_frames: true,
            supports_lookahead: true,
            supports_aq: true,
        },
    }
}

fn encoders() -> Vec<EncoderInfo> {
    vec![openh264(), hevc_hw()]
}

fn work_project(work_area: Option<(i64, i64)>) -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        ..CanvasSettings::default()
    });
    let mut track = Track::new(kerframe_core::TrackId::from("v"), TrackKind::Video, "V");
    track.push_clip(Clip::new_text(
        ClipId::from("clip"),
        TextClipData::plain("clip"),
        0,
        4_000_000,
    ));
    project.timeline.tracks.push(Arc::new(track));
    project.timeline.work_area = work_area;
    project
}

#[test]
fn open_prefills_work_area_and_whole_timeline_resets() -> Result<(), Box<dyn std::error::Error>> {
    let project = work_project(Some((1_000_000, 3_000_000)));
    let defaults = ExportDefaults::default();
    let encoders = encoders();
    let mut state = open(&project, None, &defaults, &encoders);
    assert_eq!(state.config.range, Some((1_000_000, 3_000_000)));
    assert_eq!(state.active_preset, Some(ExportPreset::YouTube1080p60));

    let action = update(
        &mut state,
        ExportModalMessage::RangeWhole,
        &project,
        &encoders,
    );
    assert_eq!(action, ExportModalAction::None);
    assert_eq!(state.config.range, None);

    let _ = update(
        &mut state,
        ExportModalMessage::RangeWorkArea,
        &project,
        &encoders,
    );
    assert_eq!(state.config.range, Some((1_000_000, 3_000_000)));
    Ok(())
}

#[test]
fn switching_builtin_presets_updates_bit_depth_and_geometry() {
    let project = work_project(None);
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    assert_eq!(
        state.config.export_preset,
        Some(ExportPreset::YouTube1080p60)
    );
    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv420p);
    assert!(!state.config.pixel_format.is_10bit());

    let _ = update(
        &mut state,
        ExportModalMessage::SelectPreset(ExportPreset::Master10Bit),
        &project,
        &encoders,
    );
    assert_eq!(state.active_preset, Some(ExportPreset::Master10Bit));
    assert_eq!(state.config.codec, "hevc");
    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv420p10le);
    assert!(state.config.pixel_format.is_10bit());
    assert_eq!(state.config.export_preset, Some(ExportPreset::Master10Bit));

    let _ = update(
        &mut state,
        ExportModalMessage::SelectPreset(ExportPreset::YouTube4k60),
        &project,
        &encoders,
    );
    assert_eq!(state.config.output_width, Some(3840));
    assert_eq!(state.config.output_height, Some(2160));
    assert_eq!(state.config.output_fps.map(|fps| fps.num), Some(60));
    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv420p);
}

#[test]
fn capability_gating_disables_unsupported_fields_with_reasons() {
    let project = work_project(None);
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    let _ = update(
        &mut state,
        ExportModalMessage::EncoderChanged(kerframe_core::export::EncoderSelection::Specific(
            "libopenh264".to_owned(),
        )),
        &project,
        &encoders,
    );
    assert!(!state.is_10bit_allowed(&encoders));
    assert!(!state.is_rate_control_allowed(RateControlKind::Crf, &encoders));
    assert!(state.is_rate_control_allowed(RateControlKind::Cbr, &encoders));
    assert!(!state.is_alpha_allowed(&encoders));
    for field in [
        ExportField::BitDepth10,
        ExportField::RateControl(RateControlKind::Crf),
        ExportField::ExportAlpha,
        ExportField::BFrames,
        ExportField::Lookahead,
        ExportField::AqStrength,
    ] {
        let reason = state.disabled_reason(field, &encoders);
        assert!(
            reason.as_deref().is_some_and(|r| !r.trim().is_empty()),
            "expected disabled tooltip reason for {field:?}"
        );
    }
}

#[test]
fn estimated_size_tracks_range_and_bitrate_and_stays_out_of_config() {
    let project = work_project(Some((0, 2_000_000)));
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    let _ = update(
        &mut state,
        ExportModalMessage::RateControlKindChanged(RateControlKind::Cbr),
        &project,
        &encoders,
    );
    let _ = update(
        &mut state,
        ExportModalMessage::BitrateChanged("4000".to_owned()),
        &project,
        &encoders,
    );
    let _ = update(
        &mut state,
        ExportModalMessage::RangeWorkArea,
        &project,
        &encoders,
    );
    assert_eq!(state.estimated_file_size_bytes(&project), Some(1_000_000));

    let _ = update(
        &mut state,
        ExportModalMessage::RangeWhole,
        &project,
        &encoders,
    );
    assert_eq!(state.estimated_file_size_bytes(&project), Some(2_000_000));

    let _ = update(
        &mut state,
        ExportModalMessage::BitrateChanged("8000".to_owned()),
        &project,
        &encoders,
    );
    assert_eq!(state.estimated_file_size_bytes(&project), Some(4_000_000));

    let json = serde_json::to_value(&state.config).expect("serialize config");
    assert!(json.get("estimated_file_size").is_none());
    assert!(json.get("estimated_file_size_bytes").is_none());
}

#[test]
fn custom_templates_round_trip_and_skip_corrupt_json() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = ExportConfig {
        output_path: "out.mkv".to_owned(),
        container: kerframe_core::export::ExportContainer::Mkv,
        codec: "h264".to_owned(),
        pixel_format: ExportPixelFormat::Yuv420p10le,
        ..ExportConfig::default()
    };
    let saved = presets::save_export_template_in(dir.path(), "My Preset", &config)?;
    assert!(saved.path.exists());
    assert_eq!(saved.name, "My Preset");

    std::fs::write(dir.path().join("broken.json"), b"{not valid json")?;
    let loaded = presets::load_export_templates_in(dir.path());
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "My Preset");
    assert_eq!(loaded[0].config, config);

    presets::delete_export_template(&saved.path)?;
    assert!(!saved.path.exists());
    assert!(presets::load_export_templates_in(dir.path()).is_empty());
    Ok(())
}

#[test]
fn view_builds_on_dark_and_light_themes() -> Result<(), Box<dyn std::error::Error>> {
    let project = work_project(None);
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    let _ = update(
        &mut state,
        ExportModalMessage::ToggleAdvanced,
        &project,
        &encoders,
    );
    let registry = kerframe_design::theme::ThemeRegistry::builtin();
    for id in ["shadcn-zinc", "catppuccin-latte"] {
        let tokens = registry.resolve(id, &kerframe_design::theme::ThemeOverrides::default())?;
        let _view = view(&state, &tokens, &project, &encoders);
    }
    Ok(())
}

#[test]
fn rate_control_default_vbr_serializes() {
    let config = ExportConfig {
        rate_control: RateControl::Vbr {
            target_kbps: 8_000,
            max_kbps: Some(10_000),
        },
        ..ExportConfig::default()
    };
    let text = serde_json::to_string(&config).expect("serialize");
    assert!(text.contains("\"vbr\""));
}

#[test]
fn container_change_updates_extension_and_default_audio_codec() {
    let project = work_project(None);
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    assert!(state.config.output_path.ends_with(".mp4"));
    let _ = update(
        &mut state,
        ExportModalMessage::ContainerChanged(kerframe_core::export::ExportContainer::Mkv),
        &project,
        &encoders,
    );
    assert!(state.config.output_path.ends_with(".mkv"));
    assert_eq!(
        state.config.container,
        kerframe_core::export::ExportContainer::Mkv
    );
    assert_eq!(
        state.config.resolved_audio_codec(),
        kerframe_core::export::AudioCodec::Opus
    );
    let _ = update(
        &mut state,
        ExportModalMessage::ContainerChanged(kerframe_core::export::ExportContainer::Mov),
        &project,
        &encoders,
    );
    assert!(state.config.output_path.ends_with(".mov"));
    assert_eq!(
        state.config.resolved_audio_codec(),
        kerframe_core::export::AudioCodec::Aac
    );
    state.config.output_path = "custom.foreign".to_owned();
    let _ = update(
        &mut state,
        ExportModalMessage::ContainerChanged(kerframe_core::export::ExportContainer::Mp4),
        &project,
        &encoders,
    );
    assert_eq!(state.config.output_path, "custom.foreign");
}

#[test]
fn encoder_switch_clears_unsupported_fields_and_validates_output_size() {
    use kerframe_core::export::EncoderSelection;

    let project = work_project(None);
    let mut hardware = hevc_hw();
    hardware.id = "h264_nvenc".to_owned();
    hardware.codec = "h264".to_owned();
    let encoders = [hardware, openh264()];
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);

    for message in [
        ExportModalMessage::BitDepthChanged(true),
        ExportModalMessage::RateControlKindChanged(RateControlKind::Crf),
        ExportModalMessage::BFramesChanged("2".into()),
        ExportModalMessage::LookaheadChanged("8".into()),
        ExportModalMessage::AqChanged("5".into()),
        ExportModalMessage::EncoderChanged(EncoderSelection::Specific("libopenh264".into())),
    ] {
        update(&mut state, message, &project, &encoders);
    }

    assert_eq!(state.validation_error, None);
    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv420p);
    assert_eq!(state.config.rate_control.kind(), RateControlKind::Cbr);
    assert_eq!(state.config.b_frames, None);
    assert_eq!(state.config.lookahead_frames, None);
    assert_eq!(state.config.aq_strength, None);
    assert!(state.b_frames_text.is_empty());
    assert!(state.lookahead_text.is_empty());
    assert!(state.aq_text.is_empty());

    update(
        &mut state,
        ExportModalMessage::WidthChanged("5000".into()),
        &project,
        &encoders,
    );
    assert!(state.validation_error.is_some());
    assert!(
        kerframe_session::export::resolve_export_config(&project, &state.config, &encoders)
            .is_err()
    );
}

#[test]
fn webm_switch_preserves_audio_range_and_selects_compatible_video() {
    use kerframe_core::export::{EncoderSelection, ExportContainer};

    let project = work_project(Some((0, 2_000_000)));
    let mut vp9 = openh264();
    vp9.codec = "vp9".into();
    vp9.id = "libvpx-vp9".into();
    vp9.capabilities.supports_alpha = true;
    let encoders = [openh264(), vp9];
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);

    for message in [
        ExportModalMessage::EncoderChanged(EncoderSelection::Specific("libopenh264".into())),
        ExportModalMessage::ChaptersToggled(true),
        ExportModalMessage::IncludeAudioToggled(true),
        ExportModalMessage::IncludeVideoToggled(false),
        ExportModalMessage::ContainerChanged(ExportContainer::Webm),
        ExportModalMessage::RangeWhole,
    ] {
        update(&mut state, message, &project, &encoders);
    }

    assert_eq!(state.validation_error, None);
    assert_eq!(state.config.range, None);
    assert!(!state.config.chapters_from_markers);
    assert!(!state.config.progressive_download);
    assert_eq!(state.config.codec, "vp9");
    assert_eq!(state.config.encoder_id, EncoderSelection::AutoHw);

    update(
        &mut state,
        ExportModalMessage::IncludeVideoToggled(true),
        &project,
        &encoders,
    );
    update(
        &mut state,
        ExportModalMessage::ExportAlphaToggled(true),
        &project,
        &encoders,
    );
    assert!(state.config.export_alpha);
    assert_eq!(state.validation_error, None);
}

#[derive(Default)]
struct Positions {
    pipeline: Option<f32>,
    footer: Option<f32>,
    shortcut_center: Option<f32>,
    close_center: Option<f32>,
    advanced: Option<f32>,
    overflow: Option<f32>,
}

impl iced::advanced::widget::Operation for Positions {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        visit(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&iced::widget::Id>,
        bounds: iced::Rectangle,
        content: iced::Rectangle,
        _: iced::Vector,
        _: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if bounds.width > 500. {
            self.overflow = Some(content.height - bounds.height);
        }
    }

    fn text(&mut self, _: Option<&iced::widget::Id>, bounds: iced::Rectangle, value: &str) {
        if value == "Esc  Close" {
            self.shortcut_center = Some(bounds.center_y());
        } else if value == "Close" {
            self.close_center = Some(bounds.center_y());
        } else if value == "Rendering" {
            self.pipeline = Some(bounds.y);
        } else if value.starts_with('~') {
            self.footer = Some(bounds.y);
        } else if value == "AQ strength" {
            self.advanced = Some(bounds.y);
        }
    }
}

#[test]
fn advanced_form_scrolls_with_fixed_pipeline_and_footer() -> Result<(), Box<dyn std::error::Error>>
{
    use iced::Size;
    use iced::advanced::{layout::Limits, widget::Tree};

    ensure_test_fonts();
    let renderer = test_renderer()?;
    let tokens = kerframe_design::theme::ThemeRegistry::builtin().resolve(
        "shadcn-zinc",
        &kerframe_design::theme::ThemeOverrides::default(),
    )?;
    let project = work_project(Some((0, 2_000_000)));
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    state.config.include_audio = true;
    state.config.target_lufs = Some(-14.0);

    let size = Size::new(1920., 1080.);
    state.active_status = Some(kerframe_core::export::ExportStatus {
        stage: kerframe_core::export::ExportStage::Rendering,
        progress: 0.76,
        audio_pass: Some(2),
        current_fps: 395.7,
        speed: 13.2,
        eta_us: Some(200_000),
        bottleneck: Some(kerframe_core::export::ExportBottleneck::Encode),
        ..Default::default()
    });
    let mut positions = Vec::new();
    for expanded in [false, true] {
        state.advanced_open = expanded;
        let mut card = view::card(&state, &tokens, &project, &encoders, size);
        let mut tree = Tree::new(&card);
        let node =
            card.as_widget_mut()
                .layout(&mut tree, &renderer, &Limits::new(Size::ZERO, size));
        assert_eq!(node.size(), Size::new(960., 760.));

        let mut probe = Positions::default();
        card.as_widget_mut().operate(
            &mut tree,
            iced::advanced::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let shortcut = probe.shortcut_center.ok_or("missing Esc shortcut")?;
        let close = probe.close_center.ok_or("missing Close button")?;
        assert!(
            (shortcut - close).abs() <= 1.,
            "shortcut {shortcut}, Close {close}"
        );

        let pipeline = probe.pipeline.ok_or("missing pipeline")?;
        let footer = probe.footer.ok_or("missing summary")?;
        assert!(pipeline < footer && footer < node.size().height);
        let overflow = probe.overflow.ok_or("missing video viewport")?;
        assert_eq!(overflow > 0., expanded, "Video overflow: {overflow}px");
        if expanded {
            assert!(probe.advanced.is_some_and(|y| y > pipeline));
        }
        positions.push((pipeline, footer));
    }
    assert_eq!(positions[0], positions[1]);
    Ok(())
}

#[test]
fn encoder_choices_filter_by_codec_and_rank_available_hardware_first() {
    let mut available = hevc_hw();
    available.codec = "h264".into();
    available.id = "h264_nvenc".into();
    let mut missing = available.clone();
    missing.available = false;
    missing.id = "h264_videotoolbox".into();

    let list = [missing, openh264(), hevc_hw(), available];
    let ids: Vec<_> = fields::encoder_choices("h264", &list)
        .into_iter()
        .map(|info| info.id.as_str())
        .collect();
    assert_eq!(ids, ["h264_nvenc", "libopenh264"]);
}

#[test]
fn summary_tracks_streams_and_project_geometry() {
    let project = work_project(None);
    let list = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    update(
        &mut state,
        ExportModalMessage::MatchProjectToggled(true),
        &project,
        &list,
    );
    assert_eq!(
        view::summary(&state, &project),
        ["640×360", "30 fps", "H.264"]
    );

    state.config.include_video = false;
    state.config.include_audio = true;
    state.config.audio_bitrate_kbps = Some(192);
    assert_eq!(view::summary(&state, &project), ["Audio only", "AAC 192k"]);
}

#[test]
fn tabs_preserve_preset_and_output_edits_preserve_the_other_component() {
    use ExportModalMessage as M;
    use std::path::Path;

    let project = work_project(None);
    let list = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    let preset = state.active_preset;
    assert_eq!(state.active_tab, ExportTab::Video);

    for tab in [ExportTab::Audio, ExportTab::File, ExportTab::Video] {
        update(&mut state, M::TabChanged(tab), &project, &list);
        assert_eq!(state.active_tab, tab);
        assert_eq!(state.active_preset, preset);
    }

    let directory = Path::new("Exports").join("New folder");
    update(
        &mut state,
        M::LocationChanged(directory.clone()),
        &project,
        &list,
    );
    update(
        &mut state,
        M::FileNameChanged(String::new()),
        &project,
        &list,
    );
    assert!(state.validation_error.is_some());
    assert_eq!(Path::new(state.output_parts().0), directory);

    update(
        &mut state,
        M::FileNameChanged("Clip 01.mp4".into()),
        &project,
        &list,
    );
    assert_eq!(
        Path::new(&state.config.output_path),
        directory.join("Clip 01.mp4")
    );

    update(
        &mut state,
        M::LocationChanged("Movies".into()),
        &project,
        &list,
    );
    assert_eq!(
        Path::new(&state.config.output_path),
        Path::new("Movies").join("Clip 01.mp4")
    );
}

#[test]
fn auto_label_tracks_available_encoders_and_svt_ignores_hidden_max() {
    let project = work_project(None);
    let mut software = openh264();
    software.codec = "av1".into();
    software.id = "libsvtav1".into();
    let mut hardware = hevc_hw();
    hardware.codec = "av1".into();
    hardware.id = "av1_nvenc".into();

    let mut list = [software, hardware];
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    state.config.codec = "av1".into();
    state.config.encoder_id = kerframe_core::export::EncoderSelection::Specific("libsvtav1".into());
    assert_eq!(fields::auto_label(&state, &list), "Auto (Hardware)");

    list[1].available = false;
    assert_eq!(fields::auto_label(&state, &list), "Auto (Software)");
    state.config.encoder_id = kerframe_core::export::EncoderSelection::AutoHw;
    state.config.rate_control = RateControl::Vbr {
        target_kbps: 2000,
        max_kbps: Some(4000),
    };
    state.bitrate_text = "5000".into();
    state.max_bitrate_text = "4000".into();
    state.refresh_validation(&project, &list);
    assert_eq!(
        state.config.rate_control,
        RateControl::Vbr {
            target_kbps: 5000,
            max_kbps: None
        }
    );

    list[0].available = false;
    assert_eq!(fields::auto_label(&state, &list), "Auto");
}

fn hevc_with_profiles() -> EncoderInfo {
    let mut info = hevc_hw();
    info.capabilities.supported_profiles = vec!["main".into(), "main10".into()];
    info.capabilities.supported_levels = vec!["4.0".into(), "4.1".into(), "5.1".into()];
    info
}

#[test]
fn profile_and_level_lists_follow_capabilities_bit_depth_and_auto() {
    let project = work_project(None);
    let list = [hevc_with_profiles(), openh264()];
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    update(
        &mut state,
        ExportModalMessage::CodecChanged("hevc".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::EncoderChanged(kerframe_core::export::EncoderSelection::Specific(
            "hevc_nvenc".into(),
        )),
        &project,
        &list,
    );

    assert_eq!(state.profile_options(&list), ["main"]);
    assert_eq!(state.level_options(&list), ["4.0", "4.1", "5.1"]);
    assert_eq!(state.profile_disabled_reason(&list), None);
    assert_eq!(state.level_disabled_reason(&list), None);

    update(
        &mut state,
        ExportModalMessage::ProfileChanged("main".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::LevelChanged("4.1".into()),
        &project,
        &list,
    );
    assert_eq!(state.config.profile.as_deref(), Some("main"));
    assert_eq!(state.config.level.as_deref(), Some("4.1"));

    update(
        &mut state,
        ExportModalMessage::BitDepthChanged(true),
        &project,
        &list,
    );
    assert!(state.config.pixel_format.is_10bit());
    assert_eq!(state.profile_options(&list), ["main10"]);
    assert_eq!(state.config.profile, None);
    assert_eq!(state.config.level.as_deref(), Some("4.1"));

    update(
        &mut state,
        ExportModalMessage::ProfileChanged("main10".into()),
        &project,
        &list,
    );
    assert_eq!(state.config.profile.as_deref(), Some("main10"));
    update(
        &mut state,
        ExportModalMessage::BitDepthChanged(false),
        &project,
        &list,
    );
    assert_eq!(state.profile_options(&list), ["main"]);
    assert_eq!(state.config.profile, None);

    update(
        &mut state,
        ExportModalMessage::ProfileChanged("Auto".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::LevelChanged("Auto".into()),
        &project,
        &list,
    );
    assert_eq!(state.config.profile, None);
    assert_eq!(state.config.level, None);
    update(
        &mut state,
        ExportModalMessage::ProfileChanged("main".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::LevelChanged("5.1".into()),
        &project,
        &list,
    );
    assert_eq!(state.config.profile.as_deref(), Some("main"));
    assert_eq!(state.config.level.as_deref(), Some("5.1"));
}

#[test]
fn profile_and_level_reset_when_switching_encoder_or_alpha_changes() {
    let project = work_project(None);
    let mut nvenc = openh264();
    nvenc.id = "h264_nvenc".into();
    nvenc.kind = EncoderKind::Hardware;
    nvenc.capabilities.supported_profiles = vec!["baseline".into(), "main".into(), "high".into()];
    nvenc.capabilities.supported_levels = vec!["4.0".into(), "4.1".into()];
    let list = [nvenc, openh264()];
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    update(
        &mut state,
        ExportModalMessage::EncoderChanged(kerframe_core::export::EncoderSelection::Specific(
            "h264_nvenc".into(),
        )),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::ProfileChanged("baseline".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::LevelChanged("4.1".into()),
        &project,
        &list,
    );
    update(
        &mut state,
        ExportModalMessage::EncoderChanged(kerframe_core::export::EncoderSelection::Specific(
            "libopenh264".into(),
        )),
        &project,
        &list,
    );
    assert_eq!(state.config.profile, None);
    assert_eq!(state.config.level, None);
    assert!(state.profile_options(&list).is_empty());
    assert!(state.level_options(&list).is_empty());
    assert!(state.profile_disabled_reason(&list).is_some());
    assert!(state.level_disabled_reason(&list).is_some());

    let mut prores = openh264();
    prores.id = "prores_ks".into();
    prores.codec = "prores".into();
    prores.capabilities.supports_alpha = true;
    prores.capabilities.supported_profiles = vec![
        "proxy".into(),
        "lt".into(),
        "standard".into(),
        "hq".into(),
        "4444".into(),
    ];
    prores.capabilities.supported_levels.clear();
    let prores_list = [prores];
    state.config.codec = "prores".into();
    state.config.encoder_id = kerframe_core::export::EncoderSelection::Specific("prores_ks".into());
    state.config.export_alpha = true;
    assert_eq!(state.profile_options(&prores_list), ["4444"]);
    state.config.export_alpha = false;
    assert_eq!(state.profile_options(&prores_list).len(), 5);
}

#[test]
fn profile_lists_filter_vp9_and_hevc_still_picture_and_canonicalize_case() {
    let project = work_project(None);
    let mut vp9 = openh264();
    vp9.id = "libvpx-vp9".into();
    vp9.codec = "vp9".into();
    vp9.capabilities.supported_pixel_formats =
        vec![ExportPixelFormat::Yuv420p, ExportPixelFormat::Yuv420p10le];
    vp9.capabilities.supported_profiles = vec!["0".into(), "2".into()];
    vp9.capabilities.supported_levels.clear();
    let vp9_list = [vp9];
    let mut state = open(&project, None, &ExportDefaults::default(), &vp9_list);
    state.config.codec = "vp9".into();
    state.config.encoder_id =
        kerframe_core::export::EncoderSelection::Specific("libvpx-vp9".into());
    state.config.pixel_format = ExportPixelFormat::Yuv420p;
    assert_eq!(state.profile_options(&vp9_list), ["0"]);
    state.config.pixel_format = ExportPixelFormat::Yuv420p10le;
    assert_eq!(state.profile_options(&vp9_list), ["2"]);

    let mut hevc = hevc_with_profiles();
    hevc.capabilities.supported_profiles =
        vec!["main".into(), "main10".into(), "mainstillpicture".into()];
    let hevc_list = [hevc];
    state.config.codec = "hevc".into();
    state.config.encoder_id =
        kerframe_core::export::EncoderSelection::Specific("hevc_nvenc".into());
    state.config.pixel_format = ExportPixelFormat::Yuv420p;
    assert_eq!(
        state.profile_options(&hevc_list),
        ["main", "mainstillpicture"]
    );
    state.config.pixel_format = ExportPixelFormat::Yuv420p10le;
    assert_eq!(state.profile_options(&hevc_list), ["main10"]);

    state.config.pixel_format = ExportPixelFormat::Yuv420p;
    state.config.profile = Some("MAIN".into());
    state.config.level = Some("4.1".into());
    update(
        &mut state,
        ExportModalMessage::EncoderChanged(kerframe_core::export::EncoderSelection::Specific(
            "hevc_nvenc".into(),
        )),
        &project,
        &hevc_list,
    );
    assert_eq!(state.config.profile.as_deref(), Some("main"));
    assert_eq!(state.config.level.as_deref(), Some("4.1"));
}

#[test]
fn dropdown_dismisses_before_modal_close() {
    let project = work_project(None);
    let list = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &list);
    update(
        &mut state,
        ExportModalMessage::Dropdown(true),
        &project,
        &list,
    );
    assert!(state.dropdown_open);
    assert!(state.dismiss_dropdown());
    assert!(!state.dropdown_open);
    assert_eq!(state.menu_epoch, 1);
    assert!(!state.dismiss_dropdown());
}

#[test]
fn x264_precedes_openh264_and_filters_422_profiles() {
    let project = work_project(None);
    let mut x264 = openh264();
    x264.id = "libx264".into();
    x264.capabilities.supported_pixel_formats.extend([
        ExportPixelFormat::Yuv420p10le,
        ExportPixelFormat::Yuv422p10le,
    ]);
    x264.capabilities.supported_profiles = vec!["main".into(), "high10".into(), "high422".into()];
    let encoders = [openh264(), x264];
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);

    let _ = update(
        &mut state,
        ExportModalMessage::Select422,
        &project,
        &encoders,
    );

    assert_eq!(
        state
            .effective_encoder(&encoders)
            .map(|info| info.id.as_str()),
        Some("libx264")
    );
    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv422p10le);
    assert_eq!(state.profile_options(&encoders), ["high422"]);

    let _ = update(
        &mut state,
        ExportModalMessage::BitDepthChanged(true),
        &project,
        &encoders,
    );

    assert_eq!(state.config.pixel_format, ExportPixelFormat::Yuv420p10le);
    assert_eq!(state.profile_options(&encoders), ["high10"]);
}
