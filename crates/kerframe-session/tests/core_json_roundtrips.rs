//! Extended persistence and JSON coverage: rich full-project round-trips, validation failures
//! on decoded JSON, relative/parent/Unicode paths and atomic-save I/O errors, plus JSON
//! round-trips for every `EffectParam`, edit command edge cases and shared DTOs.

#[path = "../../kerframe-core/tests/deep_cases/support.rs"]
mod support;

use std::fs;
use support::*;

use kerframe_core::export::{
    EncoderInfo, EncoderKind, EncoderSelection, ExportBottleneck, ExportCommand, ExportConfig,
    ExportPixelFormat, ExportStage, ExportStatus, RateControl,
};
use kerframe_core::frames::{AudioPeak, AudioPeaks};
use kerframe_core::{TextAlign, from_json_str, to_json_string};
use kerframe_session::{load_project_file, resolve_asset_path, save_project_atomic};

fn rich_effects() -> Vec<Effect> {
    let mut blur = blur_effect("fx_blur");
    if let EffectKind::DualKawaseBlur { radius } = &mut blur.kind {
        *radius = Animated::Keyframed(vec![
            Keyframe::new(0, 2.0, Interpolation::EaseIn),
            Keyframe::new(4_000_000, 8.0, Interpolation::Linear),
        ]);
    }
    let mut shadow = shadow_effect("fx_shadow");
    if let EffectKind::DropShadow {
        offset_x,
        offset_y,
        blur,
        opacity,
    } = &mut shadow.kind
    {
        *offset_x = Animated::Static(4.0);
        *offset_y = Animated::Static(-2.0);
        *blur = Animated::Static(8.0);
        *opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 0.25, Interpolation::EaseOut),
            Keyframe::new(4_000_000, 0.75, Interpolation::Linear),
        ]);
    }
    let mut grade = color_grade_effect("fx_grade");
    if let EffectKind::ColorGrade {
        exposure,
        contrast,
        saturation,
        temperature,
        tint,
        lift,
        gamma,
        gain,
        lut_asset_id,
    } = &mut grade.kind
    {
        *exposure = Animated::Keyframed(vec![
            Keyframe::new(0, -1.0, Interpolation::EaseIn),
            Keyframe::new(4_000_000, 1.5, Interpolation::Linear),
        ]);
        *contrast = Animated::Static(1.1);
        *saturation = Animated::Static(1.2);
        *temperature = Animated::Static(-0.1);
        *tint = Animated::Static(0.05);
        *lift = Animated::Static([-0.02; 3]);
        *gamma = Animated::Static([1.05; 3]);
        *gain = Animated::Static([1.1; 3]);
        *lut_asset_id = Some(AssetId::from("film_lut"));
    }
    let mut key = chroma_key_effect("fx_key");
    if let EffectKind::ChromaKey {
        key_color,
        similarity,
        smoothness,
        spill,
    } = &mut key.kind
    {
        *key_color = Rgba::new(0.1, 0.9, 0.2, 1.0);
        *similarity = Animated::Static(0.2);
        *smoothness = Animated::Keyframed(vec![
            Keyframe::new(0, 0.1, Interpolation::Linear),
            Keyframe::new(4_000_000, 0.4, Interpolation::EaseOut),
        ]);
        *spill = Animated::Static(0.4);
    }

    vec![blur, shadow, grade, key]
}

fn rich_video_clip() -> Clip {
    let mut c1 = media_clip("c1", "v1", 0, 1_000_000, 4_000_000);
    c1.time_remap = TimeRemap::Constant {
        speed: 1.5,
        reverse: false,
    };
    c1.enabled = false;
    c1.transform.position = Animated::Keyframed(vec![
        Keyframe::new(
            0,
            Vec2::new(-1.5, 2.0),
            Interpolation::CubicBezier {
                x1: 0.1,
                y1: 1.5,
                x2: 0.2,
                y2: -0.3,
            },
        ),
        Keyframe::new(4_000_000, Vec2::new(0.5, 0.5), Interpolation::EaseInOut),
    ]);
    c1.transform.scale = Animated::Static(1.25);
    c1.transform.rotation = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Interpolation::EaseIn),
        Keyframe::new(4_000_000, 90.0, Interpolation::Linear),
    ]);
    c1.transform.anchor = Vec2::new(0.25, 0.75);
    c1.transform.opacity = Animated::Keyframed(vec![
        Keyframe::new(0, 0.2, Interpolation::EaseOut),
        Keyframe::new(4_000_000, 1.0, Interpolation::Linear),
    ]);
    c1.transform.blend_mode = BlendMode::Multiply;
    c1.crop = Crop {
        left: 0.1,
        right: 0.2,
        top: 0.05,
        bottom: 0.15,
    };
    c1.layer_params.corner_radius = Animated::Keyframed(vec![
        Keyframe::new(0, 0.1, Interpolation::EaseInOut),
        Keyframe::new(4_000_000, 0.25, Interpolation::Linear),
    ]);
    c1.layer_params.border_width = Animated::Static(0.05);
    c1.layer_params.border_color = Rgba::new(1.0, 0.5, 0.0, 0.8);
    c1.effects = rich_effects();
    c1.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.5, Interpolation::EaseIn),
        Keyframe::new(4_000_000, 1.0, Interpolation::Linear),
    ]);
    c1.audio.pan = -0.25;
    c1.audio.stream_index = 1;

    c1
}

fn rich_audio_clip() -> Clip {
    let mut ca = media_clip("ca", "a1", 0, 500_000, 2_000_000);
    ca.audio.stream_index = 1;
    ca.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.25, Interpolation::EaseIn),
        Keyframe::new(2_000_000, 1.0, Interpolation::Linear),
    ]);
    ca.audio.pan = 0.25;
    ca.audio.fade_in_us = 100_000;
    ca.audio.fade_out_us = 200_000;

    ca
}

fn rich_text_clip() -> Clip {
    let text_data = TextClipData {
        text: "hello brave world".to_owned(),
        style: TextStyle {
            font_family: Some("Geist".to_owned()),
            font_size: 0.08,
            color: Rgba::new(1.0, 0.95, 0.9, 1.0),
            bold: true,
            italic: true,
            outline_width: 0.03,
            background_color: Rgba::new(0.0, 0.0, 0.0, 0.6),
            align: TextAlign::Right,
        },
        words: vec![
            WordTiming {
                text: "hello".to_owned(),
                start_us: 0,
                end_us: 400_000,
            },
            WordTiming {
                text: "brave".to_owned(),
                start_us: 400_000,
                end_us: 1_200_000,
            },
            WordTiming {
                text: "world".to_owned(),
                start_us: 1_200_000,
                end_us: 2_000_000,
            },
        ],
    };
    let mut ct = Clip::new_text(ClipId::from("ct"), text_data, 0, 2_000_000);
    ct.crop = Crop {
        left: 0.0,
        right: 0.0,
        top: 0.1,
        bottom: 0.1,
    };

    ct
}

fn rich_project() -> Project {
    let mut project = Project::new(canvas());
    project.metadata = ProjectMetadata {
        name: "Rich project".to_owned(),
        author: Some("Test Author".to_owned()),
        description: Some("All serializable features".to_owned()),
    };
    for asset in [
        multi_stream_video_asset("v1", 10_000_000, &[1, 2]),
        audio_asset("a1", 10_000_000, 1),
        image_asset("img"),
        image_sequence_asset("seq", 5_000_000),
        lut_asset("film_lut"),
    ] {
        project.insert_asset(asset);
    }

    let mut cseq = media_clip("cseq", "seq", 4_000_000, 1_000_000, 1_000_000);
    cseq.transform.position = Animated::Static(Vec2::new(0.0, 0.0));
    let cimg = media_clip("cimg", "img", 0, 0, 1_000_000);

    let mut video_track = track("t1", TrackKind::Video);
    video_track.clips = vec![Arc::new(rich_video_clip()), Arc::new(cseq)];
    let mut image_track = track("t2", TrackKind::Video);
    image_track.clips = vec![Arc::new(cimg)];
    image_track.mute = true;
    let mut audio_track = track("ta", TrackKind::Audio);
    audio_track.clips = vec![Arc::new(rich_audio_clip())];
    audio_track.solo = true;
    let mut text_track = track("tt", TrackKind::OverlayText);
    text_track.clips = vec![Arc::new(rich_text_clip())];
    project.timeline.tracks = vec![
        Arc::new(video_track),
        Arc::new(image_track),
        Arc::new(audio_track),
        Arc::new(text_track),
    ];

    project
}

#[test]
fn rich_project_json_roundtrip_preserves_all_features() {
    let project = rich_project();
    assert!(project.validate().is_ok());

    let dir = TempDir::new("rich-persistence");
    let path = dir.join("rich.kerframe.json");
    save_project_atomic(&project, &path).unwrap();
    let loaded = load_project_file(&path).unwrap();
    assert_eq!(loaded, project);

    let json = to_json_string(&loaded).unwrap();
    for marker in [
        "\"keyframed\"",
        "\"cubic_bezier\"",
        "\"multiply\"",
        "\"dual_kawase_blur\"",
        "\"drop_shadow\"",
        "\"color_grade\"",
        "\"chroma_key\"",
        "\"film_lut\"",
        "\"lut\"",
        "\"image_sequence\"",
        "\"words\"",
        "\"fade_in_us\": 100000",
        "\"stream_index\": 1",
        "\"solo\": true",
        "\"mute\": true",
    ] {
        assert!(json.contains(marker), "serialized JSON missing {marker}");
    }
    let parsed = from_json_str(&json).unwrap();
    assert_eq!(parsed, loaded);
    assert_eq!(to_json_string(&parsed).unwrap(), json);
}

#[test]
fn from_json_str_rejects_broken_clip_invariants() {
    let engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("subs", TrackKind::OverlayText),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
        add_clip("t1", media_clip("c2", "v1", 5_000_000, 0, 1_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx"),
            index: None,
        },
    ]);
    let base = serde_json::to_value(engine.project()).unwrap();
    let parsed_base = from_json_str(&serde_json::to_string(&base).unwrap()).unwrap();
    assert_eq!(
        to_json_string(&parsed_base).unwrap(),
        to_json_string(engine.project()).unwrap()
    );
    assert!(
        parsed_base
            .assets
            .values()
            .all(|asset| asset.status == AssetStatus::MissingMedia)
    );

    let clips_path = |value: &serde_json::Value| -> Vec<serde_json::Value> {
        value["timeline"]["tracks"][0]["clips"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };

    // Overlapping clips.
    let mut overlap = base.clone();
    overlap["timeline"]["tracks"][0]["clips"][1]["timeline_start"] = serde_json::json!(3_500_000);
    let error = from_json_str(&serde_json::to_string(&overlap).unwrap()).unwrap_err();
    assert!(matches!(error, CoreError::Overlap { .. }), "{error}");

    // Unsorted clip array (non-overlapping clips swapped).
    let mut unsorted = base.clone();
    let mut swapped = clips_path(&unsorted);
    swapped.swap(0, 1);
    unsorted["timeline"]["tracks"][0]["clips"] = serde_json::Value::Array(swapped);
    let error = from_json_str(&serde_json::to_string(&unsorted).unwrap()).unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)), "{error}");

    // Unknown asset reference.
    let mut unknown_asset = base.clone();
    unknown_asset["timeline"]["tracks"][0]["clips"][0]["content"]["asset_id"] =
        serde_json::json!("ghost");
    let error = from_json_str(&serde_json::to_string(&unknown_asset).unwrap()).unwrap_err();
    assert!(matches!(error, CoreError::UnknownAsset(_)), "{error}");

    // Keyframe beyond clip duration.
    let mut late_keyframe = base.clone();
    late_keyframe["timeline"]["tracks"][0]["clips"][0]["transform"]["opacity"] = serde_json::json!({
        "mode": "keyframed",
        "value": [{"time_us": 5_000_000, "value": 0.5, "interpolation": {"type": "linear"}}]
    });
    let error = from_json_str(&serde_json::to_string(&late_keyframe).unwrap()).unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)), "{error}");

    // Duplicate effect IDs inside one clip.
    let mut duplicate_effect = base;
    let effect_copy = duplicate_effect["timeline"]["tracks"][0]["clips"][0]["effects"][0].clone();
    duplicate_effect["timeline"]["tracks"][0]["clips"][0]["effects"]
        .as_array_mut()
        .unwrap()
        .push(effect_copy);
    let error = from_json_str(&serde_json::to_string(&duplicate_effect).unwrap()).unwrap_err();
    assert!(
        matches!(error, CoreError::DuplicateId { kind: "effect", .. }),
        "{error}"
    );

    // load_project_file surfaces the same validation error without panicking or mutating state.
    let dir = TempDir::new("broken-json-load");
    let broken_path = dir.join("broken.kerframe.json");
    fs::write(&broken_path, serde_json::to_string(&overlap).unwrap()).unwrap();
    let error = load_project_file(&broken_path).unwrap_err();
    assert!(matches!(error, CoreError::Overlap { .. }), "{error}");
    // Failed load/parse operations never mutate the in-memory engine project.
    assert!(engine.project().find_clip(&ClipId::from("c1")).is_some());
    assert!(engine.project().find_clip(&ClipId::from("c2")).is_some());
}

#[test]
fn relative_parent_unicode_paths_and_atomic_save_errors() {
    let dir = TempDir::new("paths-unicode");
    let project_dir = dir.join("проект с пробелами");
    fs::create_dir_all(project_dir.join("media")).unwrap();
    fs::create_dir_all(dir.join("shared")).unwrap();
    let local_file = project_dir.join("media/клип 01.mp4");
    let shared_file = dir.join("shared/общий клип.mp4");
    fs::write(&local_file, b"local").unwrap();
    fs::write(&shared_file, b"shared").unwrap();

    let local_asset = Asset::new(
        AssetId::from("local"),
        AssetKind::Video,
        "media/клип 01.mp4",
        "",
        video_metadata(1_000_000),
    );
    let resolved = resolve_asset_path(&project_dir, &local_asset).unwrap();
    assert_eq!(resolved, local_file);

    let parent_asset = Asset::new(
        AssetId::from("parent"),
        AssetKind::Video,
        "../shared/общий клип.mp4",
        "",
        video_metadata(1_000_000),
    );
    let resolved = resolve_asset_path(&project_dir, &parent_asset).unwrap();
    assert!(resolved.is_file());
    assert_eq!(
        fs::canonicalize(&resolved).unwrap(),
        fs::canonicalize(&shared_file).unwrap()
    );

    let fallback_asset = Asset::new(
        AssetId::from("fallback"),
        AssetKind::Video,
        "media/нет файла.mp4",
        shared_file.to_string_lossy().into_owned(),
        video_metadata(1_000_000),
    );
    assert_eq!(
        resolve_asset_path(&project_dir, &fallback_asset),
        Some(shared_file)
    );

    // Saving over an existing directory fails with I/O error and leaves no temp files.
    let project = Project::new(canvas());
    let existing_dir = dir.join("existing_dir");
    fs::create_dir_all(&existing_dir).unwrap();
    let error = save_project_atomic(&project, &existing_dir).unwrap_err();
    assert!(matches!(error, CoreError::Io(_)), "{error}");
    assert!(existing_dir.is_dir());
    let entries: BTreeSet<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from([
            "existing_dir".to_owned(),
            "shared".to_owned(),
            "проект с пробелами".to_owned(),
        ]),
        "failed atomic save must not leave temp files"
    );

    // Unicode directory/file paths work for atomic save and load round-trip.
    let unicode_path = dir.join("новый каталог").join("файл.kerframe.json");
    save_project_atomic(&project, &unicode_path).unwrap();
    assert!(unicode_path.is_file());
    assert_eq!(load_project_file(&unicode_path).unwrap(), project);
    let entries: BTreeSet<String> = fs::read_dir(unicode_path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from(["файл.kerframe.json".to_owned()]),
        "atomic save must leave exactly the destination file"
    );
}

#[test]
fn json_roundtrip_effect_params_and_trim_commands() {
    let clip_id = ClipId::from("c1");
    let effect_id = EffectId::from("fx");
    let params = [
        EffectParam::Radius,
        EffectParam::OffsetX,
        EffectParam::OffsetY,
        EffectParam::Blur,
        EffectParam::Opacity,
        EffectParam::Exposure,
        EffectParam::Contrast,
        EffectParam::Saturation,
        EffectParam::Temperature,
        EffectParam::Similarity,
        EffectParam::Smoothness,
        EffectParam::Spill,
    ];

    for param in params {
        let animated_prop = AnimatedProperty::EffectParam {
            effect_id: effect_id.clone(),
            param,
        };
        let json = serde_json::to_string(&animated_prop).unwrap();
        assert_eq!(
            serde_json::from_str::<AnimatedProperty>(&json).unwrap(),
            animated_prop
        );
        let change = PropertyChange::EffectParam {
            clip_id: clip_id.clone(),
            effect_id: effect_id.clone(),
            param,
            value: 0.5,
        };
        let json = serde_json::to_string(&change).unwrap();
        assert_eq!(
            serde_json::from_str::<PropertyChange>(&json).unwrap(),
            change
        );
    }

    let json = serde_json::to_string(&TrimEdge::End).unwrap();
    assert_eq!(
        serde_json::from_str::<TrimEdge>(&json).unwrap(),
        TrimEdge::End
    );
    let add_effect = EditCommand::AddEffect {
        clip_id: clip_id.clone(),
        effect: blur_effect("fx"),
        index: None,
    };
    let json = serde_json::to_string(&add_effect).unwrap();
    assert_eq!(
        serde_json::from_str::<EditCommand>(&json).unwrap(),
        add_effect
    );
    let transaction = Transaction::new(
        "agent edits",
        EditSource::Agent,
        vec![
            trim("c1", TrimEdge::End, 2_000_000),
            set_prop(PropertyChange::TimeRemap {
                clip_id,
                value: TimeRemap::Constant {
                    speed: 1.25,
                    reverse: false,
                },
            }),
        ],
    );
    let json = serde_json::to_string(&transaction).unwrap();
    assert!(!json.contains("restore_asset"));
    assert!(!json.contains("replace_clip"));
    assert_eq!(
        serde_json::from_str::<Transaction>(&json).unwrap(),
        transaction
    );
}

#[test]
fn json_roundtrip_export_config_and_commands() {
    for rate_control in [
        RateControl::Cqp { qp: 24 },
        RateControl::Vbr {
            target_kbps: 6_000,
            max_kbps: Some(8_000),
        },
        RateControl::Crf { crf: 18.5 },
    ] {
        let config = ExportConfig {
            output_path: "out.mp4".to_owned(),
            codec: "hevc".to_owned(),
            encoder_id: EncoderSelection::Specific("hevc_nvenc".to_owned()),
            rate_control,
            preset: Some("medium".to_owned()),
            profile: Some("main10".to_owned()),
            pixel_format: ExportPixelFormat::Yuv420p10le,
            color_space: ColorSpace::Bt709,
            encoder_options: std::collections::BTreeMap::from([(
                "tune".to_owned(),
                "animation".to_owned(),
            )]),
            include_audio: false,
            ..ExportConfig::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<ExportConfig>(&json).unwrap(), config);
        for command in [
            ExportCommand::StartExport(config),
            ExportCommand::CancelExport,
        ] {
            let json = serde_json::to_string(&command).unwrap();
            assert_eq!(
                serde_json::from_str::<ExportCommand>(&json).unwrap(),
                command
            );
        }
    }
}

#[test]
fn json_roundtrip_export_status_encoder_and_audio_peaks() {
    let status = ExportStatus {
        job_id: "job-42".to_owned(),
        stage: ExportStage::Rendering,
        progress: 0.75,
        current_fps: 59.94,
        speed: 1.5,
        eta_us: Some(2_000_000),
        bottleneck: Some(ExportBottleneck::Gpu),
        ..ExportStatus::default()
    };
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(serde_json::from_str::<ExportStatus>(&json).unwrap(), status);

    let encoder = EncoderInfo {
        id: "h264_videotoolbox".to_owned(),
        codec: "h264".to_owned(),
        kind: EncoderKind::Hardware,
        available: true,
        reason: None,
        measured_ms: Some(23.5),
        capabilities: Default::default(),
    };
    let json = serde_json::to_string(&encoder).unwrap();
    assert_eq!(serde_json::from_str::<EncoderInfo>(&json).unwrap(), encoder);
    let unavailable = EncoderInfo {
        id: "h264_nvenc".to_owned(),
        codec: "h264".to_owned(),
        kind: EncoderKind::Hardware,
        available: false,
        reason: Some("No capable devices found".to_owned()),
        measured_ms: None,
        capabilities: Default::default(),
    };
    let json = serde_json::to_string(&unavailable).unwrap();
    assert_eq!(
        serde_json::from_str::<EncoderInfo>(&json).unwrap(),
        unavailable
    );

    let peaks = AudioPeaks {
        asset_id: AssetId::from("a1"),
        step_ms: 50,
        duration_us: 1_000_000,
        peaks: vec![
            AudioPeak {
                min: -0.5,
                max: 0.25,
            },
            AudioPeak { min: 0.0, max: 0.0 },
        ],
    };
    let json = serde_json::to_string(&peaks).unwrap();
    assert_eq!(serde_json::from_str::<AudioPeaks>(&json).unwrap(), peaks);
}
