//! Sequence probing, natural ordering and printf pattern tests.

use std::fs;

use kerframe_core::{AssetId, AssetKind, PixelFormat, Rational};
use kerframe_media::{
    MediaEngine, MediaError, ProbeOptions, asset_from_probe, probe_file, probe_file_with_options,
    probe_file_with_sequence_fps, sequence_frame_paths,
};

use crate::common::{TestDir, first_rgba};
use crate::media_sync_audit::support::{TestResult, copy_frame, write_test_png};

#[test]
fn concrete_first_frame_sequence_decodes_expected_sibling_frames() -> TestResult {
    let dir = TestDir::new("sequences")?;
    let seq_dir = dir.join("numbered");
    fs::create_dir_all(&seq_dir)?;
    let colors = ["red", "lime", "blue", "yellow", "cyan"];
    let mut frame_paths = Vec::new();
    for (index, color) in colors.iter().enumerate() {
        let path = seq_dir.join(format!("frame_{:04}.png", index + 1));
        write_test_png(&path, color, "16x16")?;
        frame_paths.push(path);
    }
    let first_frame = frame_paths
        .first()
        .ok_or_else(|| std::io::Error::other("missing first frame"))?;
    let probe = probe_file(first_frame)?;
    assert_eq!(
        probe.kind,
        AssetKind::ImageSequence,
        "concrete first frame not sequence"
    );
    assert_eq!((probe.metadata.width, probe.metadata.height), (16, 16));
    assert!(
        (probe.metadata.duration_us - 166_667).abs() <= 2,
        "unexpected sequence duration {}",
        probe.metadata.duration_us
    );

    let concrete_asset = asset_from_probe(
        AssetId::from("concrete-seq"),
        first_frame,
        dir.path(),
        &probe,
    );
    let mut manual_asset = concrete_asset.clone();
    manual_asset.id = AssetId::from("concrete-seq-manual");

    let mut engine = MediaEngine::new();
    let expected_rgba: [(i64, (u8, u8, u8)); 5] = [
        (0, (255, 0, 0)),
        (33_334, (0, 255, 0)),
        (66_667, (0, 0, 255)),
        (100_000, (255, 255, 0)),
        (133_334, (0, 255, 255)),
    ];
    for (index, (time_us, expected)) in expected_rgba.iter().enumerate() {
        let frame = engine.decode_frame_at(&concrete_asset, *time_us)?;
        assert_eq!(frame.meta.format, PixelFormat::Rgba);
        let [r, g, b, a] = first_rgba(&frame)?;
        assert_eq!(a, 255);
        assert_eq!(
            (r, g, b),
            *expected,
            "decoded wrong sibling frame index {index} (color {})",
            colors.get(index).copied().unwrap_or("?")
        );
    }
    let manual_frame = engine.decode_frame_at(&manual_asset, 66_667)?;
    let [r, g, b, _] = first_rgba(&manual_frame)?;
    assert_eq!((r, g, b), (0, 0, 255));

    let pattern_frames = sequence_frame_paths(&seq_dir.join("frame_%04d.png"));
    assert_eq!(pattern_frames, frame_paths);
    assert_eq!(sequence_frame_paths(first_frame), frame_paths);
    assert!(sequence_frame_paths(&seq_dir.join("missing_%04d.png")).is_empty());
    Ok(())
}

#[test]
fn unpadded_directory_sequence_sorts_naturally_and_decodes() -> TestResult {
    // Unpadded directory names sort numerically (frame_1, frame_2, ..., frame_10).
    let dir = TestDir::new("unpadded-sequences")?;
    let unpadded = dir.join("unpadded");
    fs::create_dir_all(&unpadded)?;
    let mut unpadded_paths = Vec::new();
    for index in 1..=10usize {
        let source = if index % 2 == 1 { "red" } else { "blue" };
        let path = unpadded.join(format!("frame_{index}.png"));
        write_test_png(&path, source, "16x16")?;
        unpadded_paths.push(path);
    }
    let sorted = sequence_frame_paths(&unpadded);
    assert_eq!(
        sorted, unpadded_paths,
        "directory sequence not naturally sorted"
    );
    let unpadded_probe = probe_file(&unpadded)?;
    assert_eq!(unpadded_probe.kind, AssetKind::ImageSequence);
    assert!(
        (unpadded_probe.metadata.duration_us - 333_333).abs() <= 2,
        "unexpected 10-frame duration {}",
        unpadded_probe.metadata.duration_us
    );
    let unpadded_asset = asset_from_probe(
        AssetId::from("unpadded-seq"),
        &unpadded,
        dir.path(),
        &unpadded_probe,
    );
    let mut engine = MediaEngine::new();
    // Index 1 must be frame_2 (blue), not frame_10 (lexicographic bug).
    let second = engine.decode_frame_at(&unpadded_asset, 33_334)?;
    let [r, g, b, _] = first_rgba(&second)?;
    assert_eq!(
        (r, g, b),
        (0, 0, 255),
        "natural sort picked frame_10 as second"
    );
    // Index 9 must be frame_10 (blue).
    let tenth = engine.decode_frame_at(&unpadded_asset, 300_001)?;
    let [r, g, b, _] = first_rgba(&tenth)?;
    assert_eq!((r, g, b), (0, 0, 255), "tenth frame mismatch");
    Ok(())
}
#[test]
fn sequence_patterns_match_exact_printf_width_and_escaped_percent() -> TestResult {
    let dir = TestDir::new("sequence-patterns")?;
    let src16 = dir.join("src16.png");
    write_test_png(&src16, "red", "16x16")?;

    let w4 = dir.join("w4");
    fs::create_dir_all(&w4)?;
    for name in [
        "frame_1.png",
        "frame_0002.png",
        "frame_00001.png",
        "frame_10000.png",
    ] {
        copy_frame(&w4.join(name), &src16)?;
    }
    let w4_pattern = w4.join("frame_%04d.png");
    let matched = sequence_frame_paths(&w4_pattern);
    let names: Vec<&str> = matched
        .iter()
        .filter_map(|path| path.file_name()?.to_str())
        .collect();
    assert_eq!(names, vec!["frame_0002.png", "frame_10000.png"]);
    let w4_probe = probe_file(&w4_pattern)?;
    assert_eq!(w4_probe.kind, AssetKind::ImageSequence);
    assert_eq!(w4_probe.metadata.fps, Some(Rational::new(30, 1)));
    assert_eq!(
        w4_probe.metadata.duration_us,
        Rational::new(30, 1).frame_to_us_round(2)
    );

    let d = dir.join("d");
    fs::create_dir_all(&d)?;
    for name in [
        "frame_02.png",
        "frame_2.png",
        "frame_0002.png",
        "frame_10.png",
    ] {
        copy_frame(&d.join(name), &src16)?;
    }
    let d_names: Vec<String> = sequence_frame_paths(&d.join("frame_%d.png"))
        .iter()
        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
        .collect();
    assert_eq!(d_names, vec!["frame_2.png", "frame_10.png"]);

    let w10 = dir.join("w10");
    fs::create_dir_all(&w10)?;
    copy_frame(&w10.join("frame_0000000001.png"), &src16)?;
    assert_eq!(sequence_frame_paths(&w10.join("frame_%010d.png")).len(), 1);
    assert!(sequence_frame_paths(&w10.join("frame_%012d.png")).is_empty());
    let w12 = dir.join("w12");
    fs::create_dir_all(&w12)?;
    copy_frame(&w12.join("frame_000000000001.png"), &src16)?;
    assert_eq!(sequence_frame_paths(&w12.join("frame_%012d.png")).len(), 1);

    let percent = dir.join("percent");
    fs::create_dir_all(&percent)?;
    for name in ["frame_%_0001.png", "frame_%_0002.png"] {
        copy_frame(&percent.join(name), &src16)?;
    }
    let percent_pattern = percent.join("frame_%%_%04d.png");
    assert_eq!(sequence_frame_paths(&percent_pattern).len(), 2);
    let percent_probe = probe_file(&percent_pattern)?;
    assert_eq!(percent_probe.kind, AssetKind::ImageSequence);
    assert_eq!(
        (percent_probe.metadata.width, percent_probe.metadata.height),
        (16, 16)
    );
    Ok(())
}

#[test]
fn sequence_probe_options_control_fps_and_concrete_auto_detection() -> TestResult {
    let dir = TestDir::new("sequence-probe-options")?;
    let src16 = dir.join("src16.png");
    write_test_png(&src16, "red", "16x16")?;
    let w4 = dir.join("w4");
    fs::create_dir_all(&w4)?;
    for name in [
        "frame_1.png",
        "frame_0002.png",
        "frame_00001.png",
        "frame_10000.png",
    ] {
        copy_frame(&w4.join(name), &src16)?;
    }
    let w4_pattern = w4.join("frame_%04d.png");
    let custom_options = ProbeOptions {
        sequence_fps: Rational::new(24, 1),
        auto_detect_concrete_sequence: true,
    };
    let custom = probe_file_with_options(&w4_pattern, custom_options)?;
    assert_eq!(custom.kind, AssetKind::ImageSequence);
    assert_eq!(custom.metadata.fps, Some(Rational::new(24, 1)));
    assert_eq!(
        custom.metadata.duration_us,
        Rational::new(24, 1).frame_to_us_round(2)
    );
    let wrapper = probe_file_with_sequence_fps(&w4_pattern, Rational::new(24, 1))?;
    assert_eq!(wrapper, custom);

    let defaults = ProbeOptions::default();
    assert_eq!(defaults.sequence_fps, Rational::new(30, 1));
    assert!(defaults.auto_detect_concrete_sequence);

    let auto = dir.join("auto");
    fs::create_dir_all(&auto)?;
    copy_frame(&auto.join("frame_0001.png"), &src16)?;
    copy_frame(&auto.join("frame_0002.png"), &src16)?;
    let first = auto.join("frame_0001.png");
    assert_eq!(probe_file(&first)?.kind, AssetKind::ImageSequence);
    let no_auto = ProbeOptions {
        sequence_fps: Rational::new(30, 1),
        auto_detect_concrete_sequence: false,
    };
    let image_probe = probe_file_with_options(&first, no_auto)?;
    assert_eq!(image_probe.kind, AssetKind::Image);
    assert_eq!(image_probe.metadata.duration_us, 0);
    assert!(image_probe.metadata.fps.is_none());
    let custom_auto = ProbeOptions {
        sequence_fps: Rational::new(24, 1),
        auto_detect_concrete_sequence: true,
    };
    let auto_custom = probe_file_with_options(&first, custom_auto)?;
    assert_eq!(auto_custom.kind, AssetKind::ImageSequence);
    assert_eq!(auto_custom.metadata.fps, Some(Rational::new(24, 1)));
    assert_eq!(
        auto_custom.metadata.duration_us,
        Rational::new(24, 1).frame_to_us_round(2)
    );
    Ok(())
}

#[test]
fn invalid_sequence_patterns_and_mismatched_dimensions_fail_typed() -> TestResult {
    let dir = TestDir::new("sequence-invalid")?;
    let src16 = dir.join("src16.png");
    write_test_png(&src16, "red", "16x16")?;
    let src32 = dir.join("src32.png");
    write_test_png(&src32, "blue", "32x16")?;

    let invalid_dir = dir.join("invalid");
    fs::create_dir_all(&invalid_dir)?;
    copy_frame(&invalid_dir.join("frame_0001.png"), &src16)?;
    for pattern in [
        "frame_%0d.png",
        "frame_%00d.png",
        "frame_%004d.png",
        "frame_%13d.png",
        "frame_%013d.png",
        "frame_%100d.png",
        "frame_%4s.png",
        "frame_%04",
        "frame_%-4d.png",
    ] {
        let path = invalid_dir.join(pattern);
        assert!(
            sequence_frame_paths(&path).is_empty(),
            "invalid pattern {pattern} matched frames"
        );
        let result = probe_file(&path);
        assert!(
            matches!(
                result,
                Err(MediaError::Probe { .. }) | Err(MediaError::Unsupported(_))
            ),
            "invalid pattern {pattern} did not fail typed: {result:?}"
        );
    }

    let mismatch = dir.join("mismatch");
    fs::create_dir_all(&mismatch)?;
    copy_frame(&mismatch.join("frame_0001.png"), &src16)?;
    copy_frame(&mismatch.join("frame_0002.png"), &src32)?;
    let mismatch_probe = probe_file(&mismatch.join("frame_0001.png"))?;
    assert_eq!(
        mismatch_probe.kind,
        AssetKind::Image,
        "mismatched sibling dimensions must not auto-detect a sequence"
    );
    Ok(())
}
