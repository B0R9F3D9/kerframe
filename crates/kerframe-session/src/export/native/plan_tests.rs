use super::*;

/// Minimal valid config helper for planning tests.
fn config_for(codec: &str, encoder: &str) -> ExportConfig {
    ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: codec.to_owned(),
        encoder_id: EncoderSelection::Specific(encoder.to_owned()),
        include_video: true,
        ..ExportConfig::default()
    }
}

fn spec_for(config: &ExportConfig) -> VideoEncodeSpec {
    let project = Project::new(kerframe_core::CanvasSettings::default());
    plan_export(&project, config)
        .map_err(|error| error.to_string())
        .and_then(|plan| plan.video.ok_or_else(|| "missing video spec".to_owned()))
        .unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn x264_defaults_and_encoder_options_are_canonical_native_keys() {
    let mut config = config_for("h264", "libx264");
    config.rate_control = RateControl::Crf { crf: 18.0 };
    config.preset = Some("fast".to_owned());
    config.profile = Some("high".to_owned());
    config
        .encoder_options
        .insert("tune".to_owned(), "film".to_owned());
    let spec = spec_for(&config);
    assert_eq!(
        spec.internal_options.get("crf").map(String::as_str),
        Some("18")
    );
    assert_eq!(
        spec.internal_options.get("preset").map(String::as_str),
        Some("fast")
    );
    assert_eq!(
        spec.internal_options.get("profile").map(String::as_str),
        Some("high")
    );
    assert_eq!(
        spec.user_options.get("tune").map(String::as_str),
        Some("film")
    );
}

#[test]
fn encoder_families_map_rate_control_and_presets() {
    let cases: Vec<(&str, &str, RateControl, &str, &str)> = vec![
        (
            "hevc",
            "hevc_nvenc",
            RateControl::Crf { crf: 21.0 },
            "rc",
            "vbr",
        ),
        (
            "h264",
            "h264_amf",
            RateControl::Vbr {
                target_kbps: 6000,
                max_kbps: Some(8000),
            },
            "rc",
            "vbr_peak",
        ),
        (
            "h264",
            "h264_qsv",
            RateControl::Crf { crf: 23.0 },
            "global_quality",
            "23",
        ),
        (
            "h264",
            "h264_vaapi",
            RateControl::Cqp { qp: 24 },
            "qp",
            "24",
        ),
        (
            "av1",
            "libsvtav1",
            RateControl::Crf { crf: 30.0 },
            "crf",
            "30",
        ),
    ];
    for (codec, encoder, rate, key, expected) in cases {
        let mut config = config_for(codec, encoder);
        config.rate_control = rate;
        config.preset = Some("slow".to_owned());
        let spec = spec_for(&config);
        assert_eq!(
            spec.internal_options.get(key).map(String::as_str),
            Some(expected),
            "{encoder}: {:?}",
            spec.internal_options
        );
    }
}

#[test]
fn nvenc_speed_defaults_follow_fast_and_quality_presets() {
    let mut fast = config_for("h264", "h264_nvenc");
    fast.preset = None;
    fast.encoder_speed = EncoderSpeed::Fast;
    let fast_spec = spec_for(&fast);
    assert_eq!(
        fast_spec.internal_options.get("preset").map(String::as_str),
        Some("p4")
    );
    assert_eq!(
        fast_spec
            .internal_options
            .get("multipass")
            .map(String::as_str),
        Some("disabled")
    );
    assert_eq!(
        fast_spec
            .internal_options
            .get("rc-lookahead")
            .map(String::as_str),
        Some("8")
    );
    assert_eq!(
        fast_spec.internal_options.get("bf").map(String::as_str),
        Some("2")
    );
    assert_eq!(
        fast_spec
            .internal_options
            .get("spatial-aq")
            .map(String::as_str),
        Some("1")
    );

    let mut quality = config_for("h264", "h264_nvenc");
    quality.preset = None;
    quality.encoder_speed = EncoderSpeed::Quality;
    let quality_spec = spec_for(&quality);
    assert_eq!(
        quality_spec
            .internal_options
            .get("preset")
            .map(String::as_str),
        Some("p6")
    );
    assert_eq!(
        quality_spec
            .internal_options
            .get("multipass")
            .map(String::as_str),
        Some("qres")
    );
    assert_eq!(
        quality_spec
            .internal_options
            .get("temporal-aq")
            .map(String::as_str),
        Some("1")
    );
}

#[test]
fn videotoolbox_quality_is_converted_to_global_quality_and_qscale() {
    let mut config = config_for("h264", "h264_videotoolbox");
    config.rate_control = RateControl::Crf { crf: 20.0 };
    let spec = spec_for(&config);
    assert_eq!(
        spec.internal_options
            .get("global_quality")
            .map(String::as_str),
        Some("7080")
    );
    assert_eq!(
        spec.internal_options.get("flags").map(String::as_str),
        Some("+qscale")
    );
    assert_eq!(
        spec.internal_options.get("realtime").map(String::as_str),
        Some("0")
    );
}

#[test]
fn hardware_encoders_use_supported_planar_pixel_formats() {
    let mut config = config_for("h264", "h264_nvenc");
    config.pixel_format = ExportPixelFormat::Yuv420p10le;
    let spec = build_video_spec(
        &config,
        "h264_nvenc",
        CodecFamily::H264,
        1920,
        1080,
        Rational::new(30, 1),
        30,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(spec.pixel_format, ExportPixelFormat::P010le);
    config.pixel_format = ExportPixelFormat::Yuv420p;
    let spec = build_video_spec(
        &config,
        "h264_nvenc",
        CodecFamily::H264,
        1920,
        1080,
        Rational::new(30, 1),
        30,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(spec.pixel_format, ExportPixelFormat::Nv12);
}

#[test]
fn profiles_and_presets_validate_per_family() {
    let mut bad_profile = config_for("hevc", "libx265");
    bad_profile.profile = Some("high".to_owned());
    assert!(matches!(
        plan_export(
            &Project::new(kerframe_core::CanvasSettings::default()),
            &bad_profile
        ),
        Err(RenderError::ExportConfig(_))
    ));
    bad_profile.profile = Some("main".to_owned());
    assert!(
        plan_export(
            &Project::new(kerframe_core::CanvasSettings::default()),
            &bad_profile
        )
        .is_ok()
    );

    let mut bad_preset = config_for("h264", "libx264");
    bad_preset.preset = Some("bogus".to_owned());
    assert!(matches!(
        plan_export(
            &Project::new(kerframe_core::CanvasSettings::default()),
            &bad_preset
        ),
        Err(RenderError::ExportConfig(_))
    ));
}

#[test]
fn user_encoder_options_merge_into_params_and_reject_cli_only_flags() {
    let mut config = config_for("h264", "libx264");
    config.rate_control = RateControl::Cbr { bitrate_kbps: 2000 };
    config
        .encoder_options
        .insert("-x264-params".to_owned(), "keyint=30".to_owned());
    let spec = spec_for(&config);
    assert_eq!(
        spec.user_options.get("x264-params").map(String::as_str),
        Some("nal-hrd=cbr:filler=1:keyint=30")
    );
    assert!(!spec.internal_options.contains_key("x264-params"));

    for invalid in ["-i", "vf", "flags", "movflags"] {
        let mut invalid_config = config_for("h264", "libx264");
        invalid_config
            .encoder_options
            .insert(invalid.to_owned(), "x".to_owned());
        assert!(
            plan_export(
                &Project::new(kerframe_core::CanvasSettings::default()),
                &invalid_config
            )
            .is_err(),
            "{invalid} must be rejected"
        );
    }
}

#[test]
fn auto_selection_excludes_vaapi_and_respects_probe_availability() {
    let available = vec!["h264_vaapi".to_owned(), "libx264".to_owned()];
    let auto = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "h264".to_owned(),
        encoder_id: EncoderSelection::AutoHw,
        ..ExportConfig::default()
    };
    assert_eq!(
        select_encoder_from_available(&auto, CodecFamily::H264, &available).unwrap(),
        "libx264"
    );
}

#[test]
fn auto_selection_skips_unavailable_and_vaapi_encoders() {
    let detected = vec![
        EncoderInfo {
            id: "h264_nvenc".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Hardware,
            available: false,
            reason: Some("No capable devices found".to_owned()),
            measured_ms: Some(5.0),
            capabilities: kerframe_core::export::EncoderCapabilities::default(),
        },
        EncoderInfo {
            id: "h264_vaapi".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Hardware,
            available: true,
            reason: None,
            measured_ms: Some(5.0),
            capabilities: kerframe_core::export::EncoderCapabilities::default(),
        },
        EncoderInfo {
            id: "libx264".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Software,
            available: true,
            reason: None,
            measured_ms: Some(12.0),
            capabilities: kerframe_core::export::EncoderCapabilities::default(),
        },
    ];
    let auto = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "h264".to_owned(),
        encoder_id: EncoderSelection::AutoHw,
        ..ExportConfig::default()
    };
    assert_eq!(
        select_encoder_from_detected(&auto, CodecFamily::H264, &detected).unwrap(),
        "libx264"
    );
}

#[test]
fn software_speed_and_controls_reach_native_dictionaries() {
    for (codec, id, fast, quality) in [
        ("h264", "libx264", "veryfast", "slow"),
        ("hevc", "libx265", "veryfast", "slow"),
        ("av1", "libsvtav1", "10", "4"),
    ] {
        let mut config = config_for(codec, id);
        let fast_spec = spec_for(&config);
        config.encoder_speed = EncoderSpeed::Quality;
        let quality_spec = spec_for(&config);

        assert_eq!(fast_spec.internal_options["preset"], fast);
        assert_eq!(quality_spec.internal_options["preset"], quality);
    }

    let mut config = config_for("hevc", "libx265");
    config.pixel_format = ExportPixelFormat::Yuv422p10le;
    config.profile = Some("main422-10".into());
    config.level = Some("4.1".into());
    config.b_frames = Some(3);
    config.lookahead_frames = Some(12);
    config.aq_strength = Some(2);
    config.rate_control = RateControl::Cbr { bitrate_kbps: 6000 };
    config
        .encoder_options
        .insert("x265-params".into(), "aq-strength=1".into());

    let spec = spec_for(&config);

    assert_eq!(spec.internal_options["bf"], "3");
    assert_eq!(
        spec.user_options["x265-params"],
        "strict-cbr=1:level-idc=4.1:rc-lookahead=12:aq-mode=1:aq-strength=2:aq-strength=1"
    );
    assert!(!spec.internal_options.contains_key("level"));
}
