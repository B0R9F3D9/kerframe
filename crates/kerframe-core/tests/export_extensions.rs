//! Regression coverage for the extended export DTOs (`CORE_SCHEMA.md` 3.7.1), presets,
//! encoder capabilities and the shared `settings.json.hardware` types.

use kerframe_core::Rational;
use kerframe_core::export::{
    AudioCodec, EncoderCapabilities, EncoderInfo, EncoderKind, EncoderSelection, EncoderSpeed,
    ExportConfig, ExportContainer, ExportPixelFormat, ExportPreset, KeyframeInterval, RateControl,
    RateControlKind, ResampleQuality,
};

fn valid_config() -> ExportConfig {
    ExportConfig {
        output_path: "out.mp4".to_owned(),
        ..ExportConfig::default()
    }
}

fn encoder(codec: &str) -> EncoderInfo {
    EncoderInfo {
        id: "test_enc".to_owned(),
        codec: codec.to_owned(),
        kind: EncoderKind::Hardware,
        available: true,
        reason: None,
        measured_ms: Some(1.0),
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
            max_width: 4096,
            max_height: 4096,
            supports_alpha: false,
            supported_profiles: Vec::new(),
            supported_levels: Vec::new(),
            supports_b_frames: true,
            supports_lookahead: true,
            supports_aq: true,
        },
    }
}

fn hevc_encoder_config() -> (EncoderInfo, ExportConfig) {
    let base = encoder("hevc");
    let config = ExportConfig {
        codec: "hevc".to_owned(),
        encoder_id: EncoderSelection::Specific("test_enc".to_owned()),
        output_width: Some(1280),
        output_height: Some(720),
        pixel_format: ExportPixelFormat::Nv12,
        profile: Some("main10".to_owned()),
        level: Some("5.1".to_owned()),
        ..valid_config()
    };
    (base, config)
}

#[test]
fn export_config_defaults_roundtrip() {
    let config = ExportConfig::default();
    assert_eq!(config.container, ExportContainer::Mp4);
    assert_eq!(config.codec, "h264");
    assert_eq!(config.encoder_id, EncoderSelection::AutoHw);
    assert_eq!(config.rate_control, RateControl::Crf { crf: 18.0 });
    assert_eq!(config.encoder_speed, EncoderSpeed::Fast);
    assert_eq!(config.preset.as_deref(), Some("medium"));
    assert_eq!(config.export_preset, None);
    assert_eq!(config.profile, None);
    assert_eq!(config.level, None);
    assert_eq!(config.output_width, None);
    assert_eq!(config.output_height, None);
    assert_eq!(config.output_fps, None);
    assert_eq!(config.pixel_format, ExportPixelFormat::Yuv420p);
    assert!(config.validate().is_ok());
}

#[test]
fn export_config_default_audio_and_flags_roundtrip() {
    let config = ExportConfig::default();
    assert!(config.include_video);
    assert!(!config.include_audio);
    assert!(!config.export_alpha);
    assert_eq!(config.audio_codec, None);
    assert_eq!(config.audio_bitrate_kbps, None);
    assert_eq!(config.target_lufs, Some(-14.0));
    assert_eq!(config.resample_quality, ResampleQuality::Fast);
    assert_eq!(config.keyframe_interval, KeyframeInterval::Auto);
    assert_eq!(config.b_frames, None);
    assert_eq!(config.lookahead_frames, None);
    assert_eq!(config.aq_strength, None);
    assert!(config.progressive_download);
    assert!(!config.chapters_from_markers);
    assert!(config.smart_cut);
    assert!(!config.use_render_cache);
    assert!(config.encoder_options.is_empty());

    let empty: ExportConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, config);
}

#[test]
fn export_config_custom_roundtrip_and_rate_control_modes() {
    let custom = ExportConfig {
        output_path: "master.mov".to_owned(),
        container: ExportContainer::Mov,
        codec: "hevc".to_owned(),
        encoder_id: EncoderSelection::Specific("hevc_nvenc".to_owned()),
        rate_control: RateControl::Cbr {
            bitrate_kbps: 20_000,
        },
        encoder_speed: EncoderSpeed::Quality,
        preset: Some("slow".to_owned()),
        export_preset: Some(ExportPreset::Master10Bit),
        profile: Some("main10".to_owned()),
        level: Some("5.1".to_owned()),
        output_width: Some(3840),
        output_height: Some(2160),
        output_fps: Some(Rational::new(30000, 1001)),
        pixel_format: ExportPixelFormat::P010le,
        include_audio: true,
        export_alpha: false,
        audio_codec: Some(AudioCodec::Aac),
        audio_bitrate_kbps: Some(256),
        range: Some((0, 5_000_000)),
        resample_quality: ResampleQuality::HighQuality,
        keyframe_interval: KeyframeInterval::Frames(60),
        b_frames: Some(2),
        lookahead_frames: Some(16),
        aq_strength: Some(8),
        progressive_download: false,
        chapters_from_markers: true,
        smart_cut: false,
        use_render_cache: true,
        encoder_options: std::collections::BTreeMap::from([("tune".to_owned(), "film".to_owned())]),
        ..ExportConfig::default()
    };
    let json = serde_json::to_string(&custom).unwrap();
    assert_eq!(serde_json::from_str::<ExportConfig>(&json).unwrap(), custom);

    for rate_control in [
        RateControl::Cbr {
            bitrate_kbps: 12_000,
        },
        RateControl::Vbr {
            target_kbps: 6_000,
            max_kbps: Some(8_000),
        },
        RateControl::Vbr {
            target_kbps: 6_000,
            max_kbps: None,
        },
        RateControl::Cqp { qp: 24 },
        RateControl::Crf { crf: 18.5 },
    ] {
        let json = serde_json::to_string(&rate_control).unwrap();
        assert_eq!(
            serde_json::from_str::<RateControl>(&json).unwrap(),
            rate_control
        );
    }
    assert_eq!(
        RateControl::Cbr { bitrate_kbps: 1 }.kind(),
        RateControlKind::Cbr
    );
}

#[test]
fn youtube_and_discord_presets_use_8bit_sdr() {
    let yt1080 = ExportPreset::YouTube1080p60
        .build_config("yt1080.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(yt1080.export_preset, Some(ExportPreset::YouTube1080p60));
    assert_eq!(yt1080.output_width, Some(1920));
    assert_eq!(yt1080.output_height, Some(1080));
    assert_eq!(yt1080.output_fps, Some(Rational::new(60, 1)));
    assert!(!yt1080.pixel_format.is_10bit());
    assert!(matches!(yt1080.rate_control, RateControl::Vbr { .. }));
    assert!(yt1080.validate().is_ok());

    let yt4k = ExportPreset::YouTube4k60
        .build_config("yt4k.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(yt4k.output_width, Some(3840));
    assert_eq!(yt4k.output_height, Some(2160));
    assert_eq!(yt4k.output_fps, Some(Rational::new(60, 1)));
    assert!(!yt4k.pixel_format.is_10bit());
    assert!(yt4k.validate().is_ok());

    let discord = ExportPreset::Discord10Mb
        .build_config("discord.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(discord.codec, "hevc");
    assert!(!discord.pixel_format.is_10bit());
    assert!(matches!(discord.rate_control, RateControl::Vbr { .. }));
    assert_eq!(discord.audio_bitrate_kbps, Some(96));
    assert!(discord.validate().is_ok());
    let discord_mute = ExportPreset::Discord10Mb
        .build_config("discord_mute.mp4", 60_000_000, false)
        .unwrap();
    assert_eq!(discord_mute.audio_bitrate_kbps, None);
    assert!(discord_mute.validate().is_ok());
}

#[test]
fn master_preset_uses_10bit_and_roundtrips() {
    let master = ExportPreset::Master10Bit
        .build_config("master.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(master.export_preset, Some(ExportPreset::Master10Bit));
    assert!(master.pixel_format.is_10bit());
    assert_eq!(master.encoder_speed, EncoderSpeed::Quality);
    assert!(master.validate().is_ok());

    let json = serde_json::to_string(&ExportPreset::Master10Bit).unwrap();
    assert_eq!(
        serde_json::from_str::<ExportPreset>(&json).unwrap(),
        ExportPreset::Master10Bit
    );
}

#[test]
fn export_config_rejects_invalid_stream_geometry_and_fps() {
    // Stream selection.
    assert!(
        ExportConfig {
            include_video: false,
            include_audio: false,
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    let audio_only = ExportConfig {
        include_video: false,
        include_audio: true,
        ..valid_config()
    };
    assert!(audio_only.validate().is_ok());
    assert_eq!(audio_only.resolved_audio_codec(), AudioCodec::Aac);

    // Geometry and FPS.
    for (width, height) in [
        (Some(0), Some(720)),
        (Some(1919), Some(720)),
        (Some(1280), Some(1)),
    ] {
        assert!(
            ExportConfig {
                output_width: width,
                output_height: height,
                ..valid_config()
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        ExportConfig {
            output_width: Some(1280),
            output_height: Some(720),
            output_fps: Some(Rational::new(30000, 1001)),
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
    for fps in [
        Rational::new(0, 1),
        Rational::new(30, 0),
        Rational::new(-30, 1),
    ] {
        assert!(
            ExportConfig {
                output_fps: Some(fps),
                ..valid_config()
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn export_config_rejects_blank_encoder_profile_and_level() {
    assert!(
        ExportConfig {
            encoder_id: EncoderSelection::Specific("   ".to_owned()),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            profile: Some(String::new()),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            level: Some(" ".to_owned()),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn export_config_validates_alpha_and_codec_for_containers() {
    assert!(
        ExportConfig {
            export_alpha: true,
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            output_path: "out.webm".into(),
            container: ExportContainer::Webm,
            codec: "vp9".to_owned(),
            export_alpha: true,
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
    assert!(
        ExportConfig {
            output_path: "out.mov".into(),
            container: ExportContainer::Mov,
            codec: "prores".to_owned(),
            export_alpha: true,
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
    assert!(
        ExportConfig {
            output_path: "out.webm".into(),
            container: ExportContainer::Webm,
            codec: "h264".to_owned(),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            output_path: "out.webm".into(),
            container: ExportContainer::Webm,
            codec: "av1".into(),
            include_audio: true,
            audio_codec: Some(AudioCodec::Aac),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn export_config_validates_audio_codec_chapters_and_audio_only_alpha() {
    assert!(
        ExportConfig {
            container: ExportContainer::Mp4,
            include_audio: true,
            audio_codec: Some(AudioCodec::Opus),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            output_path: "out.mkv".into(),
            container: ExportContainer::Mkv,
            include_audio: true,
            audio_codec: Some(AudioCodec::Opus),
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
    assert!(
        ExportConfig {
            output_path: "out.webm".into(),
            container: ExportContainer::Webm,
            codec: "av1".to_owned(),
            chapters_from_markers: true,
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            chapters_from_markers: true,
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
    assert!(
        ExportConfig {
            include_video: false,
            include_audio: true,
            export_alpha: true,
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            codec: "unknown".to_owned(),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn export_config_rejects_invalid_range_audio_loudness_and_keyframes() {
    for range in [Some((-1, 100)), Some((100, 100)), Some((200, 100))] {
        assert!(
            ExportConfig {
                range,
                ..valid_config()
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        ExportConfig {
            audio_bitrate_kbps: Some(0),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    for lufs in [Some(-70.1), Some(0.1), Some(f32::NAN)] {
        assert!(
            ExportConfig {
                target_lufs: lufs,
                ..valid_config()
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        ExportConfig {
            keyframe_interval: KeyframeInterval::Frames(0),
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportConfig {
            keyframe_interval: KeyframeInterval::Frames(1),
            ..valid_config()
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn export_config_rejects_invalid_rate_controls() {
    for rate_control in [
        RateControl::Cbr { bitrate_kbps: 0 },
        RateControl::Vbr {
            target_kbps: 0,
            max_kbps: None,
        },
        RateControl::Vbr {
            target_kbps: 1000,
            max_kbps: Some(0),
        },
        RateControl::Vbr {
            target_kbps: 1000,
            max_kbps: Some(900),
        },
        RateControl::Cqp { qp: 64 },
        RateControl::Crf { crf: -0.1 },
        RateControl::Crf { crf: f32::NAN },
        RateControl::Crf { crf: f32::INFINITY },
    ] {
        assert!(
            ExportConfig {
                rate_control,
                ..valid_config()
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn export_config_accepts_valid_rate_controls_and_rejects_blank_option_key() {
    for rate_control in [
        RateControl::Cbr {
            bitrate_kbps: 5_000,
        },
        RateControl::Vbr {
            target_kbps: 1_000,
            max_kbps: Some(1_000),
        },
        RateControl::Vbr {
            target_kbps: 1_000,
            max_kbps: None,
        },
        RateControl::Cqp { qp: 63 },
        RateControl::Crf { crf: 0.0 },
    ] {
        assert!(
            ExportConfig {
                rate_control,
                ..valid_config()
            }
            .validate()
            .is_ok()
        );
    }

    let mut options = valid_config();
    options
        .encoder_options
        .insert("  ".to_owned(), "value".to_owned());
    assert!(options.validate().is_err());
}

#[test]
fn encoder_capabilities_validate_identity_codec_and_pixel_formats() {
    let (base, config) = hevc_encoder_config();
    assert!(config.validate_against_encoder(&base, 1280, 720).is_ok());

    let mut wrong_id = config.clone();
    wrong_id.encoder_id = EncoderSelection::Specific("other".to_owned());
    assert!(wrong_id.validate_against_encoder(&base, 1280, 720).is_err());

    let mut unavailable = base.clone();
    unavailable.available = false;
    assert!(
        config
            .validate_against_encoder(&unavailable, 1280, 720)
            .is_err()
    );

    let mut wrong_codec = base.clone();
    wrong_codec.codec = "h264".to_owned();
    assert!(
        config
            .validate_against_encoder(&wrong_codec, 1280, 720)
            .is_err()
    );

    let mut restricted = base;
    restricted.capabilities.supported_pixel_formats = vec![ExportPixelFormat::Yuv420p];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_err()
    );
}

#[test]
fn encoder_capabilities_validate_rate_controls_profiles_and_levels() {
    let (base, config) = hevc_encoder_config();
    let mut restricted = base.clone();
    restricted.capabilities.supported_rate_controls = vec![RateControlKind::Cbr];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_err()
    );
    let cbr = ExportConfig {
        rate_control: RateControl::Cbr {
            bitrate_kbps: 8_000,
        },
        ..config.clone()
    };
    assert!(cbr.validate_against_encoder(&restricted, 1280, 720).is_ok());

    let mut restricted = base.clone();
    restricted.capabilities.supported_profiles = vec!["main".to_owned()];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_err()
    );
    restricted.capabilities.supported_profiles = vec!["main10".to_owned()];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_ok()
    );
    restricted.capabilities.supported_profiles.clear();
    assert!(
        ExportConfig {
            profile: Some("high".to_owned()),
            ..config.clone()
        }
        .validate_against_encoder(&restricted, 1280, 720)
        .is_ok()
    );

    let mut restricted = base;
    restricted.capabilities.supported_levels = vec!["4.1".to_owned()];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_err()
    );
    restricted.capabilities.supported_levels = vec!["5.1".to_owned()];
    assert!(
        config
            .validate_against_encoder(&restricted, 1280, 720)
            .is_ok()
    );
}

#[test]
fn encoder_capabilities_validate_alpha_and_advanced_features() {
    let alpha_config = ExportConfig {
        codec: "prores".to_owned(),
        output_path: "out.mov".into(),
        container: ExportContainer::Mov,
        include_audio: false,
        export_alpha: true,
        pixel_format: ExportPixelFormat::Yuv420p10le,
        ..valid_config()
    };
    let prores = encoder("prores");
    assert!(
        alpha_config
            .validate_against_encoder(&prores, 1280, 720)
            .is_err()
    );
    let mut alpha_caps = prores.capabilities.clone();
    alpha_caps.supports_alpha = true;
    let alpha_encoder = EncoderInfo {
        capabilities: alpha_caps,
        ..prores
    };
    assert!(
        alpha_config
            .validate_against_encoder(&alpha_encoder, 1280, 720)
            .is_ok()
    );

    let advanced = ExportConfig {
        b_frames: Some(2),
        lookahead_frames: Some(16),
        aq_strength: Some(8),
        ..valid_config()
    };
    assert!(
        advanced
            .validate_against_encoder(&encoder("h264"), 1280, 720)
            .is_ok()
    );
    let mut no_advanced = encoder("h264");
    no_advanced.capabilities.supports_b_frames = false;
    assert!(
        advanced
            .validate_against_encoder(&no_advanced, 1280, 720)
            .is_err()
    );
    no_advanced.capabilities.supports_b_frames = true;
    no_advanced.capabilities.supports_lookahead = false;
    assert!(
        advanced
            .validate_against_encoder(&no_advanced, 1280, 720)
            .is_err()
    );
    no_advanced.capabilities.supports_lookahead = true;
    no_advanced.capabilities.supports_aq = false;
    assert!(
        advanced
            .validate_against_encoder(&no_advanced, 1280, 720)
            .is_err()
    );
}

#[test]
fn encoder_capabilities_defaults_and_audio_only_exports() {
    let unspecified = EncoderInfo {
        capabilities: EncoderCapabilities::default(),
        ..encoder("h264")
    };
    let exotic = ExportConfig {
        codec: "h264".to_owned(),
        pixel_format: ExportPixelFormat::Yuv420p10le,
        rate_control: RateControl::Cqp { qp: 63 },
        profile: Some("high".to_owned()),
        level: Some("6.2".to_owned()),
        ..valid_config()
    };
    assert!(
        exotic
            .validate_against_encoder(&unspecified, 4096, 2160)
            .is_ok()
    );

    let advanced = ExportConfig {
        b_frames: Some(2),
        lookahead_frames: Some(16),
        aq_strength: Some(8),
        ..valid_config()
    };
    assert!(
        advanced
            .validate_against_encoder(&unspecified, 1280, 720)
            .is_err()
    );

    // Audio-only exports skip video encoder checks.
    let audio_only = ExportConfig {
        include_video: false,
        include_audio: true,
        codec: "av1".to_owned(),
        ..valid_config()
    };
    assert!(
        audio_only
            .validate_against_encoder(&encoder("h264"), 1280, 720)
            .is_ok()
    );
}

#[test]
fn encoder_limits_apply_to_output_in_both_scaling_directions() {
    let mut enc = encoder("hevc");
    enc.capabilities.max_width = 1920;
    enc.capabilities.max_height = 1080;
    let mut cfg = ExportPreset::YouTube4k60
        .build_config("out.mp4", 1_000_000, false)
        .unwrap();
    assert!(cfg.validate_against_encoder(&enc, 1920, 1080).is_err());
    enc.capabilities.max_width = 4096;
    assert!(
        cfg.validate_capabilities(&enc.id, &enc.capabilities, 1920, 1080)
            .is_err()
    );
    cfg.output_width = Some(1920);
    cfg.output_height = Some(1080);
    assert!(cfg.validate_against_encoder(&enc, 3840, 2160).is_ok());
}

#[test]
fn audio_only_ignores_unavailable_and_mismatched_video_encoder() {
    let mut enc = encoder("hevc");
    let mut cfg = ExportConfig {
        include_video: false,
        include_audio: true,
        encoder_id: EncoderSelection::Specific("missing".into()),
        ..valid_config()
    };
    assert!(cfg.validate_against_encoder(&enc, 1920, 1080).is_ok());
    enc.available = false;
    assert!(cfg.validate_against_encoder(&enc, 1920, 1080).is_ok());
    cfg.audio_bitrate_kbps = Some(0);
    assert!(cfg.validate_against_encoder(&enc, 1920, 1080).is_err());
}

#[test]
fn container_and_preset_follow_output_extension() {
    let cfg = ExportPreset::YouTube1080p60
        .build_config("out.MKV", 1_000_000, true)
        .unwrap();
    assert_eq!(cfg.container, ExportContainer::Mkv);
    assert_eq!(cfg.resolved_audio_codec(), AudioCodec::Opus);
    assert!(cfg.validate().is_ok());
    assert!(
        ExportConfig {
            output_path: "out.mp4".into(),
            ..cfg
        }
        .validate()
        .is_err()
    );
    assert_eq!(
        ExportContainer::from_output_path("out.M4V"),
        ExportContainer::Mp4
    );
    assert!(
        ExportConfig {
            output_path: "out.m4v".into(),
            container: ExportContainer::Mov,
            codec: "prores".into(),
            export_alpha: true,
            ..valid_config()
        }
        .validate()
        .is_err()
    );
    assert!(
        ExportPreset::Master10Bit
            .build_config("out.webm", 1_000_000, false)
            .is_err()
    );
}

#[test]
fn rejects_partial_geometry_and_blank_preset() {
    for cfg in [
        ExportConfig {
            output_width: Some(1280),
            ..valid_config()
        },
        ExportConfig {
            output_height: Some(720),
            ..valid_config()
        },
        ExportConfig {
            preset: Some("   ".into()),
            ..valid_config()
        },
    ] {
        assert!(cfg.validate().is_err(), "{cfg:?}");
    }
}

#[test]
fn hardware_json_is_portable_and_reads_alternate_spellings() {
    use kerframe_core::settings::HardwareSettings;
    let mut settings: HardwareSettings = serde_json::from_value(serde_json::json!({
        "l1_vram_limit": {"mi_b": 512}, "hw_decode": {"backend": "video_toolbox"}
    }))
    .unwrap();
    let json = serde_json::to_value(&settings).unwrap();
    assert_eq!(json["l1_vram_limit"], serde_json::json!({"mib":512}));
    assert_eq!(json["hw_decode"]["backend"], "videotoolbox");
    assert!(json.get("l3_cache_dir").is_none());
    settings = serde_json::from_value(serde_json::json!({"l3_cache_dir": "local-cache"})).unwrap();
    assert_eq!(
        serde_json::to_value(&settings).unwrap()["l3_cache_dir"],
        "local-cache"
    );
}

#[test]
fn av1_cpu_preset_uses_ten_bit_quality() {
    let av1 = ExportPreset::Av1Cpu10Bit
        .build_config("av1.mp4", 60_000_000, false)
        .unwrap();

    assert_eq!(av1.codec, "av1");
    assert_eq!(
        av1.encoder_id,
        EncoderSelection::Specific("libsvtav1".into())
    );
    assert_eq!(av1.pixel_format, ExportPixelFormat::Yuv420p10le);
    assert_eq!(av1.encoder_speed, EncoderSpeed::Quality);
}
