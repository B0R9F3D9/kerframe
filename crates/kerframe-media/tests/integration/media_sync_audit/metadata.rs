//! Probe metadata conventions, encoder detection and asset path resolution tests.

use std::fs;
use std::path::Path;

use kerframe_core::export::EncoderKind;
use kerframe_core::{AssetId, AssetKind};
use kerframe_media::{
    asset_from_probe, detect_encoders, detect_software_encoders, probe_file, resolve_asset_file_in,
};

use crate::common::{TestDir, path_str, run_ffmpeg, strs};
use crate::common_extra::encode_one_frame;
use crate::media_sync_audit::support::{
    ENCODER_IDS, TestResult, assert_meaningful_encoder_reason, h264_choice, write_test_png,
};

#[test]
fn encoder_autodetect_lists_candidates_and_meaningful_reasons() -> TestResult {
    let cached = detect_encoders();
    let fresh = detect_software_encoders();
    assert_eq!(
        cached.len(),
        kerframe_media::encoder_candidate_ids().count()
    );
    assert_eq!(fresh.len(), cached.len());
    for info in &cached {
        assert!(ENCODER_IDS.contains(&info.id.as_str()));
        assert!(matches!(
            info.kind,
            EncoderKind::Hardware | EncoderKind::Software
        ));
        assert!(
            info.measured_ms
                .is_some_and(|ms| ms.is_finite() && ms >= 0.0)
        );
    }
    for (cached_info, fresh_info) in cached.iter().zip(fresh.iter()) {
        assert_eq!(cached_info.id, fresh_info.id);
        assert_eq!(cached_info.codec, fresh_info.codec);
        assert_eq!(cached_info.kind, fresh_info.kind);
        assert_eq!(cached_info.available, fresh_info.available);
        assert_eq!(cached_info.reason.is_some(), fresh_info.reason.is_some());
        if !cached_info.available {
            assert_meaningful_encoder_reason(
                "cached",
                cached_info.reason.as_deref(),
                &cached_info.id,
            );
            assert_meaningful_encoder_reason(
                "fresh",
                fresh_info.reason.as_deref(),
                &cached_info.id,
            );
        }
    }
    Ok(())
}

#[test]
fn encoder_autodetect_uses_cached_results_and_encodes_real_frame() -> TestResult {
    let cached = detect_encoders();
    let available: Vec<&str> = cached
        .iter()
        .filter(|info| info.available)
        .map(|info| info.id.as_str())
        .collect();
    assert!(!available.is_empty(), "no available encoders: {cached:?}");
    let chosen = available
        .iter()
        .find(|id| {
            !id.ends_with("_vaapi")
                && matches!(**id, "libx264" | "libopenh264" | "libx265" | "libsvtav1")
        })
        .or_else(|| available.iter().find(|id| !id.ends_with("_vaapi")))
        .or_else(|| available.first())
        .copied()
        .ok_or_else(|| std::io::Error::other("no available encoder for encode"))?;
    let dir = TestDir::new("encoder-encode")?;
    let out = dir.join("one_frame.mkv");
    encode_one_frame(chosen, &out)?;
    let probe = probe_file(&out)?;
    assert_eq!(probe.kind, AssetKind::Video);
    assert_eq!((probe.metadata.width, probe.metadata.height), (64, 64));
    Ok(())
}
#[test]
fn rotation_canonical_side_data_and_matroska_tag_conventions() -> TestResult {
    let dir = TestDir::new("rotation-convention")?;
    let base = dir.join("base.mp4");
    let encoder = h264_choice()?;
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=32x32:d=0.1",
        "-pix_fmt",
        "yuv420p",
    ]);
    args.extend(encoder.encoder_args());
    args.push(path_str(&base)?.to_owned());
    run_ffmpeg(&args)?;
    for (degrees, expected) in [(90i32, 90i32), (-90, 270), (270, 270), (-270, 90)] {
        let rotated = dir.join(format!("side_{degrees}.mp4"));
        let rotation = degrees.to_string();
        run_ffmpeg(&[
            "-display_rotation",
            rotation.as_str(),
            "-i",
            path_str(&base)?,
            "-c",
            "copy",
            path_str(&rotated)?,
        ])?;
        let probe = probe_file(&rotated)?;
        assert_eq!(
            probe.metadata.rotation_deg, expected,
            "side_data rotation {degrees}"
        );
        assert!((0..360).contains(&probe.metadata.rotation_deg));
    }
    for (tag, expected) in [("90", 270), ("270", 90)] {
        let mkv = dir.join(format!("tag_{tag}.mkv"));
        let metadata = format!("rotate={tag}");
        run_ffmpeg(&[
            "-i",
            path_str(&base)?,
            "-c",
            "copy",
            "-metadata:s:v:0",
            metadata.as_str(),
            path_str(&mkv)?,
        ])?;
        let probe = probe_file(&mkv)?;
        assert_eq!(
            probe.metadata.rotation_deg, expected,
            "Matroska ROTATE tag {tag}"
        );
    }
    Ok(())
}
#[test]
fn asset_from_probe_uses_forward_slashes_and_absolute_fallback_outside_project() -> TestResult {
    let dir = TestDir::new("asset-paths")?;
    let project = dir.join("project");
    fs::create_dir_all(project.join("media/sub"))?;
    let outside_dir = dir.join("outside");
    fs::create_dir_all(&outside_dir)?;
    let source = dir.join("source.png");
    write_test_png(&source, "red", "16x16")?;

    let nested = project.join("media").join("sub").join("clip.png");
    fs::copy(&source, &nested)?;
    let probe = probe_file(&nested)?;
    let asset = asset_from_probe(AssetId::from("nested"), &nested, &project, &probe);
    assert_eq!(asset.relative_path, "media/sub/clip.png");
    assert!(!asset.relative_path.contains('\\'));
    let abs_nested = std::path::absolute(&nested)?;
    assert_eq!(
        Path::new(&asset.fallback_absolute_path),
        abs_nested.as_path()
    );
    assert_eq!(
        resolve_asset_file_in(&asset, Some(&project)),
        Some(nested.clone())
    );
    assert_eq!(
        kerframe_session::resolve_asset_path(&project, &asset),
        Some(nested)
    );

    let outside = outside_dir.join("clip.png");
    fs::copy(&source, &outside)?;
    let outside_probe = probe_file(&outside)?;
    let outside_asset =
        asset_from_probe(AssetId::from("outside"), &outside, &project, &outside_probe);
    assert!(
        outside_asset.relative_path.is_empty(),
        "outside project path leaked relative_path {:?}",
        outside_asset.relative_path
    );
    assert!(Path::new(&outside_asset.fallback_absolute_path).is_absolute());
    assert_eq!(
        resolve_asset_file_in(&outside_asset, Some(&project)),
        Some(outside.clone())
    );
    assert_eq!(
        kerframe_session::resolve_asset_path(&project, &outside_asset),
        Some(outside)
    );

    let dotted = project.join("..").join("outside").join("clip.png");
    let dotted_probe = probe_file(&dotted)?;
    let dotted_asset = asset_from_probe(AssetId::from("dotted"), &dotted, &project, &dotted_probe);
    assert!(
        dotted_asset.relative_path.is_empty(),
        "dotted outside path leaked relative_path {:?}",
        dotted_asset.relative_path
    );
    assert!(Path::new(&dotted_asset.fallback_absolute_path).is_absolute());
    assert!(resolve_asset_file_in(&dotted_asset, Some(&project)).is_some());
    Ok(())
}
