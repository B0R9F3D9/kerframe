use super::*;
use std::sync::Arc;

use kerframe_core::{
    CanvasSettings, Clip, ClipId, EncoderCapabilities, EncoderInfo, EncoderKind, ExportConfig,
    ExportDefaults, ExportPixelFormat, ExportPreset, Project, RateControl, RateControlKind,
    Rational, TextClipData, Track, TrackKind,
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
        ExportModalMessage::EncoderChanged(kerframe_core::EncoderSelection::Specific(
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
        container: kerframe_core::ExportContainer::Mkv,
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
    let registry = crate::theme::ThemeRegistry::builtin();
    for id in ["shadcn-zinc", "catppuccin-latte"] {
        let tokens = registry.resolve(id, &crate::theme::ThemeOverrides::default())?;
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
        ExportModalMessage::ContainerChanged(kerframe_core::ExportContainer::Mkv),
        &project,
        &encoders,
    );
    assert!(state.config.output_path.ends_with(".mkv"));
    assert_eq!(state.config.container, kerframe_core::ExportContainer::Mkv);
    assert_eq!(
        state.config.resolved_audio_codec(),
        kerframe_core::AudioCodec::Opus
    );
    let _ = update(
        &mut state,
        ExportModalMessage::ContainerChanged(kerframe_core::ExportContainer::Mov),
        &project,
        &encoders,
    );
    assert!(state.config.output_path.ends_with(".mov"));
    assert_eq!(
        state.config.resolved_audio_codec(),
        kerframe_core::AudioCodec::Aac
    );
    state.config.output_path = "custom.foreign".to_owned();
    let _ = update(
        &mut state,
        ExportModalMessage::ContainerChanged(kerframe_core::ExportContainer::Mp4),
        &project,
        &encoders,
    );
    assert_eq!(state.config.output_path, "custom.foreign");
}

#[test]
fn encoder_switch_clears_unsupported_fields_and_validates_output_size() {
    use kerframe_core::EncoderSelection;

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
        kerframe_render::export::resolve_export_config(&project, &state.config, &encoders).is_err()
    );
}

#[test]
fn webm_switch_preserves_audio_range_and_selects_compatible_video() {
    use kerframe_core::{EncoderSelection, ExportContainer};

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

#[test]
fn base_form_fits_full_hd_with_audio_and_pipeline() -> Result<(), Box<dyn std::error::Error>> {
    use iced::Size;
    use iced::advanced::{layout::Limits, widget::Tree};

    crate::app::tests::ensure_test_fonts();
    let renderer = crate::app::tests::test_renderer()?;
    let tokens = crate::theme::ThemeRegistry::builtin()
        .resolve("shadcn-zinc", &crate::theme::ThemeOverrides::default())?;
    let project = work_project(Some((0, 2_000_000)));
    let encoders = encoders();
    let mut state = open(&project, None, &ExportDefaults::default(), &encoders);
    state.config.include_audio = true;
    state.config.target_lufs = Some(-14.0);

    let mut body = view::build_body(&state, &tokens, &project, &encoders);
    let mut tree = Tree::new(&body);
    let bounds = Limits::new(Size::ZERO, Size::new(820.0 - 32.0, f32::INFINITY));
    let node = body.as_widget_mut().layout(&mut tree, &renderer, &bounds);
    assert!(
        node.size().height <= 1080.0 - 160.0 - 24.0,
        "{:?}",
        node.size()
    );
    Ok(())
}
