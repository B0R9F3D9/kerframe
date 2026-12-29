use super::*;
use kerframe_core::{CanvasSettings, ColorSpace, ExportConfig, Project, Rational};

const SAMPLE_ENCODERS: &str = "Encoders:\n ------\n V..... = Video\n ------\n V....D libx264              libx264 H.264\n V....D h264_videotoolbox    VideoToolbox H.264\n V..... libsvtav1            SVT-AV1\n A..... aac                  AAC\n ------";

use kerframe_core::EncoderCapabilities;

fn sample_project(width: u32, height: u32, fps: Rational, duration_us: TimeUs) -> Project {
    let mut project = Project::new(CanvasSettings {
        width,
        height,
        fps,
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    });
    project
        .timeline
        .tracks
        .push(std::sync::Arc::new(kerframe_core::Track {
            id: kerframe_core::TrackId::from("t1"),
            kind: kerframe_core::TrackKind::Video,
            name: "V1".to_owned(),
            clips: vec![std::sync::Arc::new(kerframe_core::Clip::new_media(
                kerframe_core::ClipId::from("c1"),
                kerframe_core::AssetId::from("a1"),
                0,
                0,
                duration_us,
            ))],
            mute: false,
            solo: false,
            locked: false,
            hidden: false,
            gain_db: 0.,
            color: None,
            audio_effects: Vec::new(),
            ducking: None,
            transitions: Vec::new(),
        }));
    project
}

fn config_for(codec: &str, encoder: &str) -> ExportConfig {
    ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: codec.to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific(encoder.to_owned()),
        ..ExportConfig::default()
    }
}

#[test]
fn parses_encoder_listing_and_skips_audio_and_headers() {
    let encoders = parse_encoder_list(SAMPLE_ENCODERS);
    assert!(encoders.contains(&"libx264".to_owned()));
    assert!(encoders.contains(&"h264_videotoolbox".to_owned()));
    assert!(encoders.contains(&"libsvtav1".to_owned()));
    assert!(!encoders.contains(&"Video".to_owned()));
    assert!(!encoders.contains(&"Encoders:".to_owned()));
}

#[test]
fn duration_and_frame_count_use_ceil_and_minimum_one() {
    let empty = Project::new(CanvasSettings {
        width: 320,
        height: 180,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    });
    let plan = plan_export(&empty, &config_for("h264", "libx264")).unwrap();
    assert_eq!(plan.total_frames, 1);
    assert_eq!(
        plan.duration_us,
        project_duration_us(&empty).max(0),
        "empty timeline duration is 0"
    );

    let project = sample_project(320, 180, Rational::new(30, 1), 333_333);
    let plan = plan_export(&project, &config_for("h264", "libx264")).unwrap();
    assert_eq!(plan.duration_us, 333_333);
    assert_eq!(plan.total_frames, 10);

    let ntsc = sample_project(320, 180, Rational::new(30000, 1001), 1_000_000);
    let plan = plan_export(&ntsc, &config_for("h264", "libx264")).unwrap();
    assert_eq!(plan.total_frames, 30);
}

#[test]
fn libx264_args_include_color_flags_rate_control_and_extra_args() {
    let project = sample_project(320, 180, Rational::new(30, 1), 333_333);
    let mut config = config_for("h264", "libx264");
    config.rate_control = RateControl::Crf { crf: 18.0 };
    config.preset = Some("fast".to_owned());
    config.profile = Some("high".to_owned());
    config
        .encoder_options
        .insert("tune".to_owned(), "film".to_owned());
    let plan = plan_export(&project, &config).unwrap();
    let args = &plan.ffmpeg_args;
    let joined = args.join(" ");
    assert!(
        joined.contains(
            "-f rawvideo -pix_fmt yuv420p -s 320x180 -r 30/1 -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -i pipe:0 -an -c:v libx264"
        ),
        "{joined}"
    );
    assert!(joined.contains("-crf 18"));
    assert!(joined.contains("-preset fast"));
    assert!(joined.contains("-profile:v high"));
    assert!(joined.contains("-pix_fmt yuv420p"));
    assert!(
        joined
            .contains("-colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv")
    );
    assert!(joined.contains("-movflags +faststart"));
    assert!(joined.contains("-tune film out.mp4"));
    assert_eq!(args.last().map(String::as_str), Some("out.mp4"));

    config.pixel_format = ExportPixelFormat::Yuv420p10le;
    let plan = plan_export(&project, &config).unwrap();
    let joined = plan.ffmpeg_args.join(" ");
    assert!(joined.contains("-f rawvideo -pix_fmt yuv420p10le"));
    assert!(joined.contains("-pix_fmt yuv420p10le"));
}

#[test]
fn encoder_family_rate_control_and_preset_mapping() {
    let project = sample_project(1920, 1080, Rational::new(30, 1), 1_000_000);
    let matrix = [
        ("hevc", "libx265", RateControl::Cqp { qp: 20 }),
        ("hevc", "hevc_videotoolbox", RateControl::Crf { crf: 20.0 }),
        ("hevc", "hevc_nvenc", RateControl::Crf { crf: 21.0 }),
        (
            "h264",
            "h264_amf",
            RateControl::Vbr {
                target_kbps: 6000,
                max_kbps: Some(8000),
            },
        ),
        ("h264", "h264_qsv", RateControl::Crf { crf: 23.0 }),
        ("h264", "h264_vaapi", RateControl::Cqp { qp: 24 }),
        ("av1", "libsvtav1", RateControl::Crf { crf: 30.0 }),
        (
            "h264",
            "libopenh264",
            RateControl::Vbr {
                target_kbps: 4000,
                max_kbps: None,
            },
        ),
    ];
    for (codec, encoder, rate) in matrix {
        let mut config = config_for(codec, encoder);
        config.rate_control = rate;
        config.preset = Some("slow".to_owned());
        let plan = plan_export(&project, &config).unwrap();
        let joined = plan.ffmpeg_args.join(" ");
        assert!(joined.contains("-c:v"), "{encoder}: missing encoder flag");
        assert!(joined.contains("-colorspace bt709"), "{encoder}");
        assert!(joined.contains("-color_range tv"), "{encoder}");
        match encoder {
            "hevc_nvenc" => {
                assert!(joined.contains("-rc vbr -cq 21 -b:v 0"), "{joined}");
                assert!(joined.contains("-preset p6"), "{joined}");
            }
            "hevc_videotoolbox" => assert!(joined.contains("-q:v 60"), "{joined}"),
            "h264_amf" => {
                assert!(
                    joined.contains("-rc vbr_peak -b:v 6000k -maxrate 8000k -bufsize 16000k"),
                    "{joined}"
                );
                assert!(joined.contains("-quality quality"), "{joined}");
            }
            "h264_qsv" => assert!(
                joined.contains("-global_quality 23 -preset slow"),
                "{joined}"
            ),
            "h264_vaapi" => assert!(joined.contains("-qp 24"), "{joined}"),
            "libsvtav1" => assert!(joined.contains("-crf 30 -preset 4"), "{joined}"),
            "libopenh264" => assert!(
                joined.contains("-b:v") && !joined.contains("-crf"),
                "{joined}"
            ),
            "libx265" => assert!(joined.contains("-qp 20 -preset slow"), "{joined}"),
            other => panic!("unexpected encoder {other}"),
        }
    }
}

#[test]
fn rejects_odd_canvas_empty_path_and_bad_rate_control() {
    let mut project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let config = config_for("h264", "libx264");

    let mut empty_path = config.clone();
    empty_path.output_path = "  ".to_owned();
    assert!(matches!(
        plan_export(&project, &empty_path),
        Err(RenderError::ExportConfig(_))
    ));

    let mut bad_codec = config.clone();
    bad_codec.codec = "vp9".to_owned();
    assert!(matches!(
        plan_export(&project, &bad_codec),
        Err(RenderError::ExportConfig(_))
    ));

    let mut bad_rate = config.clone();
    bad_rate.rate_control = RateControl::Vbr {
        target_kbps: 0,
        max_kbps: None,
    };
    assert!(matches!(
        plan_export(&project, &bad_rate),
        Err(RenderError::ExportConfig(_))
    ));

    let mut bad_qp = config.clone();
    bad_qp.rate_control = RateControl::Cqp { qp: 99 };
    assert!(matches!(
        plan_export(&project, &bad_qp),
        Err(RenderError::ExportConfig(_))
    ));

    project.canvas.width = 321;
    assert!(matches!(
        plan_export(&project, &config),
        Err(RenderError::OddDimensions {
            width: 321,
            height: 180
        })
    ));
}

#[test]
fn mkv_output_omits_faststart() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let mut config = config_for("h264", "libx264");
    config.output_path = "out.mkv".to_owned();
    config.container = ExportContainer::Mkv;
    let plan = plan_export(&project, &config).unwrap();
    assert!(!plan.ffmpeg_args.iter().any(|arg| arg == "+faststart"));
}

#[test]
fn input_color_flags_precede_input_and_output_flags_are_retained() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    for (codec, encoder) in [("h264", "libx264"), ("hevc", "libx265")] {
        for pixel_format in [ExportPixelFormat::Yuv420p, ExportPixelFormat::Yuv420p10le] {
            let mut config = config_for(codec, encoder);
            config.pixel_format = pixel_format;
            let plan = plan_export(&project, &config).unwrap();
            let args = &plan.ffmpeg_args;
            let input_index = args.iter().position(|arg| arg == "-i").unwrap();
            for flag in [
                "-color_range",
                "-colorspace",
                "-color_primaries",
                "-color_trc",
            ] {
                let input_pos = args[..input_index]
                    .iter()
                    .position(|arg| arg == flag)
                    .unwrap_or_else(|| panic!("{flag} missing before -i in {args:?}"));
                assert!(input_pos + 1 < input_index);
                let expected_value = if flag == "-color_range" {
                    "tv"
                } else {
                    "bt709"
                };
                assert_eq!(args[input_pos + 1], expected_value);
                let output_pos = args[input_index..]
                    .iter()
                    .position(|arg| arg == flag)
                    .map(|pos| pos + input_index)
                    .unwrap_or_else(|| panic!("{flag} missing after -i in {args:?}"));
                assert!(output_pos > input_index);
            }
        }
    }
}

#[test]
fn build_ffmpeg_args_validates_dimensions_and_output_path() {
    let config = config_for("h264", "libx264");
    let mut project = sample_project(321, 180, Rational::new(30, 1), 1_000_000);
    assert!(matches!(
        build_ffmpeg_args(
            &project,
            &config,
            "libx264",
            CodecFamily::H264,
            RawVideoFormat::Nv12
        ),
        Err(RenderError::OddDimensions {
            width: 321,
            height: 180
        })
    ));
    project.canvas.width = 0;
    assert!(matches!(
        build_ffmpeg_args(
            &project,
            &config,
            "libx264",
            CodecFamily::H264,
            RawVideoFormat::Nv12
        ),
        Err(RenderError::ExportConfig(_))
    ));
    let mut zero_height = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    zero_height.canvas.height = 0;
    assert!(matches!(
        build_ffmpeg_args(
            &zero_height,
            &config,
            "libx264",
            CodecFamily::H264,
            RawVideoFormat::Nv12
        ),
        Err(RenderError::ExportConfig(_))
    ));
    let mut bad_path = config;
    bad_path.output_path = "   ".to_owned();
    let valid = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    assert!(matches!(
        build_ffmpeg_args(
            &valid,
            &bad_path,
            "libx264",
            CodecFamily::H264,
            RawVideoFormat::Nv12
        ),
        Err(RenderError::ExportConfig(_))
    ));
}

#[test]
fn qsv_rate_control_never_emits_amf_options() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let cases = [
        (RateControl::Crf { crf: 23.0 }, "-global_quality 23"),
        (RateControl::Cqp { qp: 24 }, "-global_quality 24"),
        (
            RateControl::Vbr {
                target_kbps: 4000,
                max_kbps: Some(6000),
            },
            "-b:v 4000k -maxrate 6000k -bufsize 12000k",
        ),
    ];
    for (rate, expected) in cases {
        let mut config = config_for("h264", "h264_qsv");
        config.rate_control = rate;
        config.preset = Some("slow".to_owned());
        let plan = plan_export(&project, &config).unwrap();
        let joined = plan.ffmpeg_args.join(" ");
        assert!(joined.contains(expected), "{joined}");
        assert!(
            !joined.contains("-rc "),
            "QSV must not receive -rc: {joined}"
        );
        assert!(
            !joined.contains("-qp_i"),
            "QSV must not receive -qp_i: {joined}"
        );
        assert!(
            !joined.contains("-qp_p"),
            "QSV must not receive -qp_p: {joined}"
        );
    }
}

#[test]
fn vaapi_is_never_auto_selected_and_explicit_args_upload_hardware_frames() {
    for codec in [CodecFamily::H264, CodecFamily::Hevc, CodecFamily::Av1] {
        for candidate in codec.candidates() {
            assert!(
                !candidate.contains("vaapi"),
                "{codec:?} auto candidates must exclude VAAPI, found {candidate}"
            );
        }
    }
    let available = vec![
        "h264_vaapi".to_owned(),
        "hevc_vaapi".to_owned(),
        "libx264".to_owned(),
    ];
    let auto_config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::AutoHw,
        ..ExportConfig::default()
    };
    assert_eq!(
        select_encoder_from_available(&auto_config, CodecFamily::H264, &available).unwrap(),
        "libx264"
    );
    let explicit_vaapi = ExportConfig {
        encoder_id: kerframe_core::EncoderSelection::Specific("h264_vaapi".to_owned()),
        ..config_for("h264", "h264_vaapi")
    };
    assert_eq!(
        select_encoder_from_available(&explicit_vaapi, CodecFamily::H264, &available).unwrap(),
        "h264_vaapi"
    );

    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let mut config = config_for("h264", "h264_vaapi");
    config.rate_control = RateControl::Cqp { qp: 24 };
    let plan = plan_export(&project, &config).unwrap();
    let joined = plan.ffmpeg_args.join(" ");
    assert!(joined.contains("-init_hw_device vaapi=va:"), "{joined}");
    assert!(joined.contains("-filter_hw_device va"), "{joined}");
    assert!(joined.contains("-vf format=nv12,hwupload"), "{joined}");
    assert!(joined.contains("-qp 24"), "{joined}");
    let output_side = joined.split("-i pipe:0").nth(1).unwrap_or("");
    assert!(!output_side.contains("-pix_fmt"), "{joined}");

    let mut config10 = config_for("hevc", "hevc_vaapi");
    config10.pixel_format = ExportPixelFormat::Yuv420p10le;
    config10.rate_control = RateControl::Crf { crf: 24.0 };
    let plan10 = plan_export(&project, &config10).unwrap();
    let joined10 = plan10.ffmpeg_args.join(" ");
    assert!(joined10.contains("-pix_fmt yuv420p10le"), "{joined10}");
    assert!(
        joined10.contains("-vf format=p010le,hwupload"),
        "{joined10}"
    );
    assert!(joined10.contains("-global_quality 24"), "{joined10}");
    let out10 = joined10.split("-i pipe:0").nth(1).unwrap_or("");
    assert!(!out10.contains("-pix_fmt"), "{joined10}");

    let mut config_p010 = config_for("hevc", "hevc_vaapi");
    config_p010.pixel_format = ExportPixelFormat::P010le;
    let plan_p010 = plan_export(&project, &config_p010).unwrap();
    let joined_p010 = plan_p010.ffmpeg_args.join(" ");
    assert!(
        joined_p010.contains("-f rawvideo -pix_fmt p010le"),
        "{joined_p010}"
    );
    assert!(
        joined_p010.contains("-vf format=p010le,hwupload"),
        "{joined_p010}"
    );
}

#[test]
fn hevc_encoders_reject_h264_high_profile_and_accept_main() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // HEVC encoders must reject H.264's `high` profile.
    for encoder in [
        "libx265",
        "hevc_nvenc",
        "hevc_qsv",
        "hevc_vaapi",
        "hevc_amf",
    ] {
        let mut config = config_for("hevc", encoder);
        config.profile = Some("high".to_owned());
        config.preset = Some("slow".to_owned());
        assert!(
            matches!(
                plan_export(&project, &config),
                Err(RenderError::ExportConfig(_))
            ),
            "{encoder} must reject profile high"
        );
        config.profile = Some("main".to_owned());
        assert!(plan_export(&project, &config).is_ok(), "{encoder} main");
    }
}

#[test]
fn h264_profiles_are_canonical_and_incompatible_pixel_formats_are_rejected() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // libx264 valid profiles are accepted and emitted canonically.
    for profile in ["baseline", "main", "high"] {
        let mut config = config_for("h264", "libx264");
        config.profile = Some(profile.to_owned());
        let plan = plan_export(&project, &config).unwrap();
        assert!(
            plan.ffmpeg_args
                .windows(2)
                .any(|pair| pair == ["-profile:v", profile]),
            "missing -profile:v {profile} in {:?}",
            plan.ffmpeg_args
        );
    }
    // 10-bit profiles require 10-bit pixel format; 4:2:2/4:4:4 and AV1 high/professional
    // profiles are impossible with the fixed 4:2:0 pipeline.
    for (codec, encoder, profile, pixel_format) in [
        ("h264", "libx264", "high10", ExportPixelFormat::Yuv420p),
        ("h264", "libx264", "high422", ExportPixelFormat::Yuv420p10le),
        ("h264", "libx264", "high444", ExportPixelFormat::Yuv420p10le),
        ("hevc", "libx265", "main10", ExportPixelFormat::Yuv420p),
        ("av1", "libsvtav1", "high", ExportPixelFormat::Yuv420p),
        (
            "av1",
            "libsvtav1",
            "professional",
            ExportPixelFormat::Yuv420p10le,
        ),
        (
            "hevc",
            "hevc_videotoolbox",
            "main10",
            ExportPixelFormat::Yuv420p,
        ),
    ] {
        let mut config = config_for(codec, encoder);
        config.profile = Some(profile.to_owned());
        config.pixel_format = pixel_format;
        assert!(
            matches!(
                plan_export(&project, &config),
                Err(RenderError::ExportConfig(_))
            ),
            "{encoder} must reject profile {profile} with {pixel_format:?}"
        );
    }
    let mut ten_bit = config_for("hevc", "libx265");
    ten_bit.profile = Some("main10".to_owned());
    ten_bit.pixel_format = ExportPixelFormat::Yuv420p10le;
    assert!(plan_export(&project, &ten_bit).is_ok());
    let mut ten_bit_x264 = config_for("h264", "libx264");
    ten_bit_x264.profile = Some("high10".to_owned());
    ten_bit_x264.pixel_format = ExportPixelFormat::Yuv420p10le;
    assert!(plan_export(&project, &ten_bit_x264).is_ok());
}

#[test]
fn preset_validation_rejects_invalid_per_family() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // Invalid presets are rejected per family.
    for (codec, encoder, preset) in [
        ("h264", "libx264", "bogus"),
        ("hevc", "libx265", "bogus"),
        ("h264", "h264_qsv", "bogus"),
        ("h264", "h264_qsv", "p4"),
        ("h264", "h264_nvenc", "bogus"),
        ("h264", "h264_amf", "bogus"),
        ("av1", "libsvtav1", "bogus"),
    ] {
        let mut config = config_for(codec, encoder);
        config.preset = Some(preset.to_owned());
        assert!(
            matches!(
                plan_export(&project, &config),
                Err(RenderError::ExportConfig(_))
            ),
            "{encoder} must reject preset {preset}"
        );
    }
}

#[test]
fn cqp_rate_control_bounds_are_enforced_per_family() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // QP upper bounds are per encoder family.
    for (codec, encoder, ok_qp, bad_qp) in [
        ("h264", "libx264", 51, 52),
        ("hevc", "libx265", 51, 52),
        ("av1", "libsvtav1", 63, 64),
        ("h264", "h264_amf", 51, 52),
        ("h264", "h264_vaapi", 52, 53),
        ("h264", "h264_qsv", 51, 52),
    ] {
        let mut ok = config_for(codec, encoder);
        ok.rate_control = RateControl::Cqp { qp: ok_qp };
        assert!(plan_export(&project, &ok).is_ok(), "{encoder} qp {ok_qp}");
        let mut bad = config_for(codec, encoder);
        bad.rate_control = RateControl::Cqp { qp: bad_qp };
        assert!(
            matches!(
                plan_export(&project, &bad),
                Err(RenderError::ExportConfig(_))
            ),
            "{encoder} must reject qp {bad_qp}"
        );
    }
}

#[test]
fn crf_rate_control_bounds_and_finiteness_are_enforced_per_family() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // CRF ranges: x264/x265 0..=51, SVT-AV1 0..=63, finite/non-negative.
    for (codec, encoder, ok_crf, bad_crf) in [
        ("h264", "libx264", 51.0, 51.5),
        ("hevc", "libx265", 51.0, 52.0),
        ("av1", "libsvtav1", 63.0, 64.0),
        ("h264", "h264_qsv", 51.0, 52.0),
        ("h264", "h264_amf", 51.0, 52.0),
        ("h264", "h264_vaapi", 51.0, 52.0),
    ] {
        let mut ok = config_for(codec, encoder);
        ok.rate_control = RateControl::Crf { crf: ok_crf };
        assert!(plan_export(&project, &ok).is_ok(), "{encoder} crf {ok_crf}");
        let mut bad = config_for(codec, encoder);
        bad.rate_control = RateControl::Crf { crf: bad_crf };
        assert!(
            matches!(
                plan_export(&project, &bad),
                Err(RenderError::ExportConfig(_))
            ),
            "{encoder} must reject crf {bad_crf}"
        );
    }
    let mut negative = config_for("h264", "libx264");
    negative.rate_control = RateControl::Crf { crf: -1.0 };
    assert!(matches!(
        plan_export(&project, &negative),
        Err(RenderError::ExportConfig(_))
    ));
    let mut nan = config_for("h264", "libx264");
    nan.rate_control = RateControl::Crf { crf: f32::NAN };
    assert!(matches!(
        plan_export(&project, &nan),
        Err(RenderError::ExportConfig(_))
    ));
}
#[test]
fn auto_selection_uses_functional_probe_and_explicit_encoder_must_match_codec() {
    use kerframe_core::{EncoderInfo, EncoderKind};

    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let auto_config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::AutoHw,
        ..ExportConfig::default()
    };
    let detected = vec![
        EncoderInfo {
            id: "h264_nvenc".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Hardware,
            available: false,
            reason: Some("No capable devices found".to_owned()),
            measured_ms: Some(5.0),
            capabilities: EncoderCapabilities::default(),
        },
        EncoderInfo {
            id: "h264_vaapi".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Hardware,
            available: true,
            reason: None,
            measured_ms: Some(5.0),
            capabilities: EncoderCapabilities::default(),
        },
        EncoderInfo {
            id: "libx264".to_owned(),
            codec: "h264".to_owned(),
            kind: EncoderKind::Software,
            available: true,
            reason: None,
            measured_ms: Some(12.0),
            capabilities: EncoderCapabilities::default(),
        },
        EncoderInfo {
            id: "libx265".to_owned(),
            codec: "hevc".to_owned(),
            kind: EncoderKind::Software,
            available: true,
            reason: None,
            measured_ms: Some(20.0),
            capabilities: EncoderCapabilities::default(),
        },
    ];
    assert_eq!(
        select_encoder_from_detected(&auto_config, CodecFamily::H264, &detected).unwrap(),
        "libx264"
    );
    let only_hevc: Vec<EncoderInfo> = detected
        .iter()
        .filter(|info| info.id == "libx265")
        .cloned()
        .collect();
    assert!(matches!(
        select_encoder_from_detected(&auto_config, CodecFamily::H264, &only_hevc),
        Err(RenderError::EncoderUnavailable(_))
    ));

    let mismatched = config_for("hevc", "libx264");
    assert!(matches!(
        plan_export(&project, &mismatched),
        Err(RenderError::ExportConfig(_))
    ));
    let mismatched_hw = config_for("h264", "hevc_videotoolbox");
    assert!(matches!(
        plan_export(&project, &mismatched_hw),
        Err(RenderError::ExportConfig(_))
    ));
    // Known-good pairs still plan.
    for (codec, encoder) in [
        ("h264", "libx264"),
        ("h264", "h264_videotoolbox"),
        ("hevc", "hevc_videotoolbox"),
        ("av1", "libsvtav1"),
    ] {
        assert!(plan_export(&project, &config_for(codec, encoder)).is_ok());
    }
}

#[test]
fn encoder_capabilities_options_range_and_speed_are_enforced() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    let mut crf_openh264 = config_for("h264", "libopenh264");
    crf_openh264.rate_control = RateControl::Crf { crf: 20.0 };
    assert!(matches!(
        plan_export(&project, &crf_openh264),
        Err(RenderError::ExportConfig(_))
    ));

    let mut tenbit_openh264 = config_for("h264", "libopenh264");
    tenbit_openh264.rate_control = RateControl::Cqp { qp: 22 };
    tenbit_openh264.pixel_format = ExportPixelFormat::Yuv420p10le;
    assert!(matches!(
        plan_export(&project, &tenbit_openh264),
        Err(RenderError::ExportConfig(_))
    ));

    let mut nv12_hw = config_for("hevc", "hevc_videotoolbox");
    nv12_hw.pixel_format = ExportPixelFormat::P010le;
    let hw_plan = plan_export(&project, &nv12_hw).unwrap();
    assert_eq!(hw_plan.raw_pixel_format, RawVideoFormat::P010le);
    let joined_hw = hw_plan.ffmpeg_args.join(" ");
    assert!(joined_hw.contains("-f rawvideo -pix_fmt p010le"));
    assert!(joined_hw.contains("-pix_fmt p010le"));

    let mut ranged = config_for("h264", "libx264");
    ranged.range = Some((500_000, 1_500_000));
    ranged
        .encoder_options
        .insert("tune".to_owned(), "film".to_owned());
    let ranged_plan = plan_export(&project, &ranged).unwrap();
    assert_eq!(ranged_plan.start_us, 500_000);
    assert_eq!(ranged_plan.duration_us, 1_000_000);
    assert_eq!(ranged_plan.total_frames, 30);
    assert!(
        ranged_plan
            .ffmpeg_args
            .windows(2)
            .any(|pair| pair == ["-tune", "film"])
    );

    let mut bad_range = config_for("h264", "libx264");
    bad_range.range = Some((500_000, 500_000));
    assert!(matches!(
        plan_export(&project, &bad_range),
        Err(RenderError::ExportConfig(_))
    ));

    let mut quality_nvenc = config_for("hevc", "hevc_nvenc");
    quality_nvenc.encoder_speed = EncoderSpeed::Quality;
    quality_nvenc.preset = None;
    let nvenc_args = plan_export(&project, &quality_nvenc)
        .unwrap()
        .ffmpeg_args
        .join(" ");
    assert!(nvenc_args.contains("-preset p6"), "{nvenc_args}");
    assert!(nvenc_args.contains("-multipass qres"), "{nvenc_args}");
    assert!(nvenc_args.contains("-rc-lookahead 24"), "{nvenc_args}");

    // Leading-dash keys in encoder_options suppress duplicate Quality defaults.
    let mut override_nvenc = quality_nvenc;
    override_nvenc
        .encoder_options
        .insert("-multipass".to_owned(), "disabled".to_owned());
    override_nvenc
        .encoder_options
        .insert("-rc-lookahead".to_owned(), "12".to_owned());
    override_nvenc
        .encoder_options
        .insert("-preset".to_owned(), "p5".to_owned());
    let override_args = plan_export(&project, &override_nvenc).unwrap().ffmpeg_args;
    assert_eq!(
        override_args
            .iter()
            .filter(|arg| arg.as_str() == "-multipass")
            .count(),
        1
    );
    assert_eq!(
        override_args
            .iter()
            .filter(|arg| arg.as_str() == "-rc-lookahead")
            .count(),
        1
    );
    assert_eq!(
        override_args
            .iter()
            .filter(|arg| arg.as_str() == "-preset")
            .count(),
        1
    );
}

#[test]
fn export_presets_plan_for_standard_encoders() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // ExportPreset::*.build_config keeps ExportConfig::preset valid for FFmpeg encoders.
    for (preset, encoder_id, out_name) in [
        (
            kerframe_core::ExportPreset::YouTube1080p60,
            "libx264",
            "yt1080.mp4",
        ),
        (
            kerframe_core::ExportPreset::YouTube4k60,
            "libx265",
            "yt4k.mp4",
        ),
        (
            kerframe_core::ExportPreset::Discord10Mb,
            "libopenh264",
            "discord.mp4",
        ),
    ] {
        let mut preset_cfg = preset
            .build_config(out_name, 10_000_000, false)
            .expect("preset config");
        preset_cfg.encoder_id = kerframe_core::EncoderSelection::Specific(encoder_id.to_owned());
        let preset_plan = plan_export(&project, &preset_cfg).expect("preset plan_export");
        assert_eq!(preset_plan.encoder, encoder_id);
    }
}

#[test]
fn ultrafast_and_medium_presets_map_across_lgpl_and_hardware_encoders() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    for (codec, encoder, rc) in [
        ("av1", "libsvtav1", RateControl::Crf { crf: 18.0 }),
        (
            "h264",
            "libopenh264",
            RateControl::Vbr {
                target_kbps: 4_000,
                max_kbps: None,
            },
        ),
        ("h264", "h264_nvenc", RateControl::Crf { crf: 21.0 }),
        ("hevc", "hevc_nvenc", RateControl::Crf { crf: 21.0 }),
        (
            "h264",
            "h264_videotoolbox",
            RateControl::Vbr {
                target_kbps: 4_000,
                max_kbps: None,
            },
        ),
        ("hevc", "hevc_videotoolbox", RateControl::Crf { crf: 20.0 }),
        (
            "h264",
            "h264_amf",
            RateControl::Vbr {
                target_kbps: 4_000,
                max_kbps: None,
            },
        ),
        ("h264", "h264_qsv", RateControl::Crf { crf: 23.0 }),
    ] {
        for preset in ["ultrafast", "medium"] {
            let mut cfg = config_for(codec, encoder);
            cfg.rate_control = rc.clone();
            cfg.preset = Some(preset.to_owned());
            let args = plan_export(&project, &cfg)
                .unwrap_or_else(|e| panic!("{encoder} preset={preset} failed: {e}"))
                .ffmpeg_args;
            let joined = args.join(" ");
            match encoder {
                "libsvtav1" => {
                    let expected = if preset == "ultrafast" { "12" } else { "6" };
                    assert!(joined.contains(&format!("-preset {expected}")), "{joined}");
                }
                "libopenh264" | "h264_videotoolbox" | "hevc_videotoolbox" => {
                    assert!(!joined.contains("-preset "), "{joined}");
                }
                "h264_nvenc" | "hevc_nvenc" => {
                    let expected = if preset == "ultrafast" { "p1" } else { "p5" };
                    assert!(joined.contains(&format!("-preset {expected}")), "{joined}");
                }
                "h264_amf" => {
                    let expected = if preset == "ultrafast" {
                        "speed"
                    } else {
                        "balanced"
                    };
                    assert!(joined.contains(&format!("-quality {expected}")), "{joined}");
                }
                "h264_qsv" => {
                    let expected = if preset == "ultrafast" {
                        "veryfast"
                    } else {
                        "medium"
                    };
                    assert!(joined.contains(&format!("-preset {expected}")), "{joined}");
                }
                other => panic!("unexpected encoder {other}"),
            }
        }
    }
}

#[test]
fn export_presets_plan_for_lgpl_and_hardware_encoders() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);

    // ExportPreset::build_config works end-to-end with LGPL and hardware encoders too.
    for (preset, codec, encoder_id, out_name) in [
        (
            kerframe_core::ExportPreset::YouTube1080p60,
            "av1",
            "libsvtav1",
            "yt1080.mp4",
        ),
        (
            kerframe_core::ExportPreset::YouTube4k60,
            "hevc",
            "hevc_videotoolbox",
            "yt4k.mp4",
        ),
        (
            kerframe_core::ExportPreset::Discord10Mb,
            "h264",
            "libopenh264",
            "discord.mp4",
        ),
        (
            kerframe_core::ExportPreset::Discord10Mb,
            "h264",
            "h264_qsv",
            "discord_qsv.mp4",
        ),
    ] {
        let mut cfg = preset
            .build_config(out_name, 10_000_000, false)
            .expect("preset config");
        cfg.codec = codec.to_owned();
        cfg.encoder_id = kerframe_core::EncoderSelection::Specific(encoder_id.to_owned());
        let plan = plan_export(&project, &cfg)
            .unwrap_or_else(|e| panic!("{preset:?} / {encoder_id} failed: {e}"));
        assert_eq!(plan.encoder, encoder_id);
    }
}

#[test]
fn native_nvenc_uses_split_defaults_and_explicit_overrides() -> Result<(), RenderError> {
    let project = Project::new(CanvasSettings::default());
    let mut config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific("h264_nvenc".to_owned()),
        rate_control: RateControl::Vbr {
            target_kbps: 6_000,
            max_kbps: None,
        },
        ..ExportConfig::default()
    };
    let first = native_video_spec(&plan_export(&project, &config)?, &config)?;
    let option = |spec: &kerframe_media::VideoEncodeSpec, key: &str| {
        spec.user_options
            .get(key)
            .or_else(|| spec.internal_options.get(key))
            .cloned()
    };
    assert!(first.internal_options.contains_key("rc-lookahead"));
    assert_eq!(option(&first, "preset").as_deref(), Some("p4"));
    assert_eq!(option(&first, "multipass").as_deref(), Some("disabled"));
    assert_eq!(option(&first, "rc-lookahead").as_deref(), Some("8"));
    assert_eq!(option(&first, "bf").as_deref(), Some("2"));
    config.encoder_speed = EncoderSpeed::Quality;
    config
        .encoder_options
        .insert("bf".to_owned(), "4".to_owned());
    let quality = native_video_spec(&plan_export(&project, &config)?, &config)?;
    assert_eq!(option(&quality, "preset").as_deref(), Some("p6"));
    assert_eq!(option(&quality, "multipass").as_deref(), Some("qres"));
    assert_eq!(option(&quality, "rc-lookahead").as_deref(), Some("24"));
    assert_eq!(option(&quality, "temporal-aq").as_deref(), Some("1"));
    assert_eq!(option(&quality, "bf").as_deref(), Some("4"));
    assert_eq!(
        quality.user_options.get("bf").map(String::as_str),
        Some("4")
    );
    assert!(!quality.internal_options.contains_key("bf"));
    Ok(())
}

#[test]
fn nvenc_uses_hardware_planes_cqp_disables_multipass_and_fast_omits_aq_strength()
-> Result<(), RenderError> {
    let project = Project::new(CanvasSettings::default());
    let mut config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "hevc".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific("hevc_nvenc".to_owned()),
        pixel_format: ExportPixelFormat::Yuv420p10le,
        rate_control: RateControl::Cqp { qp: 20 },
        encoder_speed: EncoderSpeed::Quality,
        ..ExportConfig::default()
    };
    let quality = native_video_spec(&plan_export(&project, &config)?, &config)?;
    assert_eq!(quality.pixel_format, ExportPixelFormat::P010le);
    assert_eq!(
        quality
            .internal_options
            .get("multipass")
            .map(String::as_str),
        Some("disabled")
    );
    assert_eq!(
        quality
            .internal_options
            .get("spatial-aq")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        quality
            .internal_options
            .get("temporal-aq")
            .map(String::as_str),
        Some("1")
    );

    config.rate_control = RateControl::Vbr {
        target_kbps: 6_000,
        max_kbps: None,
    };
    config.encoder_speed = EncoderSpeed::Fast;
    let fast = native_video_spec(&plan_export(&project, &config)?, &config)?;
    assert_eq!(fast.pixel_format, ExportPixelFormat::P010le);
    assert!(!fast.internal_options.contains_key("aq-strength"));
    assert_eq!(
        fast.internal_options.get("spatial-aq").map(String::as_str),
        Some("1")
    );

    config.pixel_format = ExportPixelFormat::Yuv420p;
    let eight_bit = native_video_spec(&plan_export(&project, &config)?, &config)?;
    assert_eq!(eight_bit.pixel_format, ExportPixelFormat::Nv12);
    Ok(())
}

#[test]
fn user_flags_codec_option_is_rejected() {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let mut config = config_for("h264", "libx264");
    config
        .encoder_options
        .insert("flags".to_owned(), "+global_header".to_owned());
    assert!(matches!(
        plan_export(&project, &config),
        Err(RenderError::ExportConfig(_))
    ));
}

#[test]
fn cbr_sets_encoder_specific_limits_in_diagnostic_and_native_options() -> Result<(), RenderError> {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    for (codec, encoder) in [
        ("h264", "libx264"),
        ("hevc", "libx265"),
        ("av1", "libsvtav1"),
        ("h264", "h264_nvenc"),
        ("h264", "h264_amf"),
        ("h264", "h264_qsv"),
        ("h264", "h264_vaapi"),
        ("h264", "h264_videotoolbox"),
        ("h264", "libopenh264"),
    ] {
        let mut config = config_for(codec, encoder);
        config.rate_control = RateControl::Cbr { bitrate_kbps: 4000 };
        let plan = plan_export(&project, &config)?;
        let spec = native_video_spec(&plan, &config)?;
        for (flag, value) in [
            ("-b:v", "4000k"),
            ("-minrate", "4000k"),
            ("-maxrate", "4000k"),
            ("-bufsize", "8000k"),
        ] {
            if encoder == "libsvtav1" && flag != "-b:v" {
                assert!(!plan.ffmpeg_args.iter().any(|arg| arg == flag));
                assert!(!spec.internal_options.contains_key(&flag[1..]));
                continue;
            }

            assert!(
                plan.ffmpeg_args.windows(2).any(|p| p == [flag, value]),
                "{encoder}: {flag}"
            );
            let key = flag.trim_start_matches('-').trim_end_matches(":v");
            assert_eq!(spec.internal_options[key], value, "{encoder}: {key}");
        }
        let options = &spec.internal_options;
        match encoder {
            "h264_nvenc" | "h264_amf" => assert_eq!(options["rc"], "cbr"),
            "h264_videotoolbox" => assert_eq!(options["constant_bit_rate"], "1"),
            "libsvtav1" => assert!(options["svtav1-params"].contains("rc=2")),
            "libx264" => assert_eq!(options["x264-params"], "nal-hrd=cbr:filler=1"),
            "libx265" => assert_eq!(options["x265-params"], "strict-cbr=1"),
            "libopenh264" => assert_eq!(options["rc_mode"], "bitrate"),
            "h264_vaapi" => assert_eq!(options["rc_mode"], "CBR"),
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn youtube_4k_preset_drives_plan_and_native_stream_on_a_1080p_canvas() {
    let project = sample_project(1920, 1080, Rational::new(30, 1), 1_000_000);
    let mut config = kerframe_core::ExportPreset::YouTube4k60
        .build_config("out.mp4", 1_000_000, false)
        .unwrap();
    config.encoder_id = kerframe_core::EncoderSelection::Specific("libx265".into());
    let plan = plan_export(&project, &config).unwrap();
    let spec = native_video_spec(&plan, &config).unwrap();
    assert_eq!((spec.width, spec.height), (3840, 2160));
    assert_eq!(spec.fps, Rational::new(60, 1));
    assert_eq!(spec.expected_frames, 60);
    assert_eq!(super::super::frame_time(&plan, 30), 500_000);
}

#[test]
fn cbr_preserves_defaults_and_appends_user_params_in_both_paths() -> Result<(), RenderError> {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    for (codec, encoder, key, custom, expected) in [
        (
            "h264",
            "libx264",
            "x264-params",
            "ref=1:filler=0",
            "nal-hrd=cbr:filler=1:ref=1:filler=0",
        ),
        (
            "hevc",
            "libx265",
            "x265-params",
            "ref=2",
            "strict-cbr=1:ref=2",
        ),
        (
            "av1",
            "libsvtav1",
            "svtav1-params",
            "lp=2",
            "rc=2:pred-struct=1:lp=2",
        ),
    ] {
        let mut config = config_for(codec, encoder);
        config.rate_control = RateControl::Cbr { bitrate_kbps: 1000 };
        config
            .encoder_options
            .insert(format!("-{key}:v"), custom.into());
        let plan = plan_export(&project, &config)?;
        let spec = native_video_spec(&plan, &config)?;
        assert!(!spec.internal_options.contains_key(key));
        assert_eq!(spec.user_options[key], expected);
        let flag = format!("-{key}");
        let values: Vec<_> = plan
            .ffmpeg_args
            .windows(2)
            .filter(|pair| pair[0].trim_end_matches(":v") == flag)
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(values, [expected]);
    }
    Ok(())
}

#[test]
fn typed_advanced_fields_map_to_canonical_keys_and_user_options_override_last()
-> Result<(), RenderError> {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    let mut config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        codec: "h264".to_owned(),
        encoder_id: kerframe_core::EncoderSelection::Specific("h264_nvenc".to_owned()),
        rate_control: RateControl::Vbr {
            target_kbps: 6_000,
            max_kbps: None,
        },
        encoder_speed: EncoderSpeed::Quality,
        keyframe_interval: KeyframeInterval::Frames(48),
        b_frames: Some(1),
        lookahead_frames: Some(12),
        aq_strength: Some(5),
        profile: Some("high".to_owned()),
        level: Some("4.1".to_owned()),
        ..ExportConfig::default()
    };
    config
        .encoder_options
        .insert("rc-lookahead".to_owned(), "6".to_owned());
    config
        .encoder_options
        .insert("-bf".to_owned(), "0".to_owned());
    config
        .encoder_options
        .insert("aq-strength".to_owned(), "9".to_owned());
    let spec = native_video_spec(&plan_export(&project, &config)?, &config)?;
    let internal = &spec.internal_options;
    assert_eq!(internal.get("preset").map(String::as_str), Some("p6"));
    assert_eq!(internal.get("multipass").map(String::as_str), Some("qres"));
    assert_eq!(internal.get("gop_size").map(String::as_str), Some("48"));
    assert_eq!(internal.get("max_b_frames").map(String::as_str), Some("1"));
    assert!(!internal.contains_key("rc-lookahead"));
    assert!(!internal.contains_key("aq-strength"));
    assert_eq!(internal.get("profile").map(String::as_str), Some("high"));
    assert_eq!(internal.get("level").map(String::as_str), Some("4.1"));
    assert!(!internal.contains_key("bf"));
    assert_eq!(
        spec.user_options.get("rc-lookahead").map(String::as_str),
        Some("6")
    );
    assert_eq!(spec.user_options.get("bf").map(String::as_str), Some("0"));
    assert_eq!(
        spec.user_options.get("aq-strength").map(String::as_str),
        Some("9")
    );
    Ok(())
}

#[test]
fn native_spec_passes_profile_and_level_for_every_encoder_family() -> Result<(), RenderError> {
    let project = sample_project(320, 180, Rational::new(30, 1), 1_000_000);
    for (codec, encoder, pixel_format, profile, level) in [
        (
            "h264",
            "libopenh264",
            ExportPixelFormat::Yuv420p,
            "main",
            Some("4.1"),
        ),
        (
            "av1",
            "libsvtav1",
            ExportPixelFormat::Yuv420p,
            "main",
            Some("5.1"),
        ),
        (
            "prores",
            "prores_ks",
            ExportPixelFormat::Yuv420p,
            "hq",
            None,
        ),
        (
            "dnxhr",
            "dnxhd",
            ExportPixelFormat::Yuv420p,
            "dnxhr_hq",
            None,
        ),
        ("vp9", "libvpx-vp9", ExportPixelFormat::Yuv420p, "0", None),
        (
            "h264",
            "h264_vulkan",
            ExportPixelFormat::Yuv420p,
            "main",
            Some("4.0"),
        ),
        (
            "hevc",
            "hevc_nvenc",
            ExportPixelFormat::Yuv420p10le,
            "main10",
            Some("5.1"),
        ),
    ] {
        let mut config = config_for(codec, encoder);
        config.container = match encoder {
            "prores_ks" | "dnxhd" => {
                config.output_path = "out.mov".to_owned();
                ExportContainer::Mov
            }
            "libvpx-vp9" => {
                config.output_path = "out.webm".to_owned();
                ExportContainer::Webm
            }
            _ => ExportContainer::Mp4,
        };
        config.pixel_format = pixel_format;
        config.rate_control = if matches!(encoder, "prores_ks" | "dnxhd") {
            RateControl::Vbr {
                target_kbps: 10_000,
                max_kbps: None,
            }
        } else {
            RateControl::Cbr {
                bitrate_kbps: 2_000,
            }
        };
        config.profile = Some(profile.to_owned());
        config.level = level.map(str::to_owned);
        let spec = native_video_spec(&plan_export(&project, &config)?, &config)?;
        assert_eq!(
            spec.internal_options.get("profile").map(String::as_str),
            Some(profile),
            "{encoder} profile"
        );
        assert_eq!(
            spec.internal_options.get("level").map(String::as_str),
            level,
            "{encoder} level"
        );
    }
    Ok(())
}
