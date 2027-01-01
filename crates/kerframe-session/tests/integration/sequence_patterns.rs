//! Regression tests for printf-style image-sequence pattern resolution in persistence:
//! padding width semantics, accepted/rejected pattern forms, deterministic tie-breaking,
//! garbage-neighbour filtering, literal `%` handling, fallback paths, `load_project_file`,
//! and non-sequence asset kinds.

#![expect(clippy::panic, reason = "test fixture setup reports failures")]

use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, CanvasSettings, PixelFormat, Project,
};
use kerframe_session::{load_project_file, resolve_asset_path, save_project_atomic};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kerframe-core-seq-{tag}-{}-{unique}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap_or_else(|error| {
            panic!("failed to create temp dir {}: {error}", path.display())
        });
        Self { path }
    }

    fn touch(&self, relative: &str) {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|error| panic!("failed to create {}: {error}", parent.display()));
        }
        fs::write(&path, b"frame")
            .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sequence_asset_with_kind(relative_path: &str, kind: AssetKind) -> Asset {
    Asset::new(
        AssetId::from("seq"),
        kind,
        relative_path,
        "",
        AssetMetadata {
            duration_us: 1_000_000,
            width: 320,
            height: 180,
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    )
}

fn sequence_asset(relative_path: &str) -> Asset {
    sequence_asset_with_kind(relative_path, AssetKind::ImageSequence)
}

#[test]
fn printf_pattern_resolves_lowest_existing_frame_from_any_start_index() {
    let dir = TempDir::new("lowest");
    for (folder, names) in [
        ("zero", ["frame_0000.png", "frame_0001.png"].as_slice()),
        ("ten", ["shot_0010.png", "shot_0011.png"].as_slice()),
        ("unpadded", ["img_2.png", "img_10.png"].as_slice()),
    ] {
        for name in names {
            dir.touch(&format!("{folder}/{name}"));
        }
    }

    let zero = sequence_asset("zero/frame_%04d.png");
    assert_eq!(
        resolve_asset_path(&dir, &zero),
        Some(dir.join("zero/frame_0000.png"))
    );

    let ten = sequence_asset("ten/shot_%04d.png");
    assert_eq!(
        resolve_asset_path(&dir, &ten),
        Some(dir.join("ten/shot_0010.png"))
    );

    let unpadded = sequence_asset("unpadded/img_%d.png");
    assert_eq!(
        resolve_asset_path(&dir, &unpadded),
        Some(dir.join("unpadded/img_2.png"))
    );

    let concrete = sequence_asset("zero/frame_0001.png");
    assert_eq!(
        resolve_asset_path(&dir, &concrete),
        Some(dir.join("zero/frame_0001.png"))
    );
}

#[test]
fn padding_width_is_enforced_with_overflow_rule() {
    let dir = TempDir::new("width");
    dir.touch("mixed/frame_1.png");
    dir.touch("mixed/frame_0002.png");
    dir.touch("too_short/frame_1.png");
    dir.touch("extra_zero/frame_00001.png");
    dir.touch("overflow/frame_10000.png");
    dir.touch("zero_and_overflow/frame_10000.png");
    dir.touch("zero_and_overflow/frame_0000.png");

    // %04d rejects 1-digit frames and picks the 4-digit sibling.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("mixed/frame_%04d.png")),
        Some(dir.join("mixed/frame_0002.png"))
    );
    // A lone short frame does not satisfy %04d.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("too_short/frame_%04d.png")),
        None
    );
    // Digits beyond width must not carry redundant leading zeroes.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("extra_zero/frame_%04d.png")),
        None
    );
    // Numeric overflow beyond width is accepted without a leading zero.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("overflow/frame_%04d.png")),
        Some(dir.join("overflow/frame_10000.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("zero_and_overflow/frame_%04d.png")),
        Some(dir.join("zero_and_overflow/frame_0000.png"))
    );
}

#[test]
fn two_digit_zero_padded_widths_and_invalid_pattern_forms() {
    let dir = TempDir::new("patterns");
    dir.touch("i10/frame_0000000001.png");
    dir.touch("i10/frame_0000000002.png");
    dir.touch("i12/frame_000000000123.png");
    dir.touch("plain4/frame_0003.png");
    dir.touch("i10/frame_0003.png");

    // %010d and %10d both accept exactly ten digits; %012d accepts twelve digits.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("i10/frame_%010d.png")),
        Some(dir.join("i10/frame_0000000001.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("i10/frame_%10d.png")),
        Some(dir.join("i10/frame_0000000001.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("i12/frame_%012d.png")),
        Some(dir.join("i12/frame_000000000123.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("plain4/frame_%4d.png")),
        Some(dir.join("plain4/frame_0003.png"))
    );

    for invalid in [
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
        assert_eq!(
            resolve_asset_path(&dir, &sequence_asset(&format!("i10/{invalid}"))),
            None,
            "pattern {invalid} must be rejected"
        );
    }
}

#[test]
fn tie_breaking_between_equal_numbers_is_deterministic() {
    let dir = TempDir::new("tie");
    dir.touch("tie/img_2.png");
    dir.touch("tie/img_02.png");
    dir.touch("tie/img_0002.png");
    let asset = sequence_asset("tie/img_%d.png");
    // `%d` accepts unpadded digits only, so img_2.png is the sole valid match.
    for _ in 0..8 {
        assert_eq!(
            resolve_asset_path(&dir, &asset),
            Some(dir.join("tie/img_2.png"))
        );
    }

    // Only zero-padded names: `%d` must not match them (FFmpeg image2 treats `02`/`0002`
    // as invalid for the unpadded `%d` pattern).
    dir.touch("zero_padded/img_02.png");
    dir.touch("zero_padded/img_0002.png");
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("zero_padded/img_%d.png")),
        None
    );
    // While `%02d` / `%04d` do match them.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("zero_padded/img_%02d.png")),
        Some(dir.join("zero_padded/img_02.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("zero_padded/img_%04d.png")),
        Some(dir.join("zero_padded/img_0002.png"))
    );
}

#[test]
fn garbage_neighbours_and_directories_are_ignored() {
    let dir = TempDir::new("garbage");
    fs::create_dir_all(dir.join("mixed/frame_0000.png")).unwrap();
    for name in [
        "frame_abc.png",
        "frame_.png",
        "frame_-1.png",
        "frame_1234567890123.png",
        "frame_0000.jpg",
    ] {
        dir.touch(&format!("mixed/{name}"));
    }
    dir.touch("mixed/frame_0001.png");

    fs::create_dir_all(dir.join("only/frame_0000.png")).unwrap();
    for name in ["frame_abc.png", "frame_1234567890123.png", "frame_0000.jpg"] {
        dir.touch(&format!("only/{name}"));
    }

    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("mixed/frame_%04d.png")),
        Some(dir.join("mixed/frame_0001.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("only/frame_%04d.png")),
        None
    );
}

#[test]
fn empty_and_nonexistent_directories_return_none() {
    let dir = TempDir::new("empty");
    fs::create_dir_all(dir.join("empty")).unwrap();
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("empty/frame_%04d.png")),
        None
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("missing/frame_%04d.png")),
        None
    );
}

#[test]
fn literal_percent_in_parent_and_file_names_is_supported() {
    let dir = TempDir::new("percent");
    dir.touch("100%/50%_frame_0003.png");
    dir.touch("100%/frame_50%_0004.png");
    dir.touch("escaped/50%discount_0001.png");
    // Lenient handling of a lone `%` before the conversion is still supported.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("100%/50%_frame_%04d.png")),
        Some(dir.join("100%/50%_frame_0003.png"))
    );
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("100%/frame_50%_%04d.png")),
        Some(dir.join("100%/frame_50%_0004.png"))
    );
    // `%%` is decoded as a literal `%` in prefix/suffix, matching FFmpeg pattern syntax.
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("escaped/50%%discount_%04d.png")),
        Some(dir.join("escaped/50%discount_0001.png"))
    );
    // A second conversion specification in the suffix is matched literally (no file matches).
    assert_eq!(
        resolve_asset_path(&dir, &sequence_asset("escaped/50%%discount_%04d_%02d.png")),
        None
    );
}

#[test]
fn fallback_absolute_path_and_load_project_file_resolve_sequences() {
    let dir = TempDir::new("fallback");
    let project_dir = dir.join("project");
    let fallback_dir = dir.join("fallback");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(&fallback_dir).unwrap();
    fs::write(fallback_dir.join("shot_0010.png"), b"frame").unwrap();
    fs::write(fallback_dir.join("shot_0011.png"), b"frame").unwrap();

    let mut asset = Asset::new(
        AssetId::from("seq"),
        AssetKind::ImageSequence,
        "missing/shot_%04d.png",
        fallback_dir
            .join("shot_%04d.png")
            .to_string_lossy()
            .into_owned(),
        AssetMetadata {
            duration_us: 1_000_000,
            width: 320,
            height: 180,
            pixel_format: PixelFormat::Rgba,
            ..AssetMetadata::default()
        },
    );
    assert_eq!(
        resolve_asset_path(&project_dir, &asset),
        Some(fallback_dir.join("shot_0010.png"))
    );

    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(asset.clone());
    let project_path = project_dir.join("project.kerframe.json");
    save_project_atomic(&project, &project_path).unwrap();
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("seq")).unwrap().status,
        AssetStatus::Online
    );

    // Removing the fallback frames makes both the resolver and loader report MissingMedia.
    fs::remove_file(fallback_dir.join("shot_0010.png")).unwrap();
    fs::remove_file(fallback_dir.join("shot_0011.png")).unwrap();
    assert_eq!(resolve_asset_path(&project_dir, &asset), None);
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("seq")).unwrap().status,
        AssetStatus::MissingMedia
    );

    // refresh_asset_statuses keeps MissingMedia for an in-memory asset whose fallback is gone.
    asset.status = AssetStatus::MissingMedia;
    let mut in_memory = Project::new(CanvasSettings::default());
    in_memory.insert_asset(asset);
    kerframe_session::refresh_asset_statuses(&mut in_memory, Some(&project_dir));
    assert_eq!(
        in_memory.assets.get(&AssetId::from("seq")).unwrap().status,
        AssetStatus::MissingMedia
    );
}

#[test]
fn non_sequence_assets_do_not_resolve_printf_patterns_or_directories() {
    let dir = TempDir::new("kinds");
    dir.touch("frames/frame_0001.png");
    dir.touch("frames/frame_0002.png");
    for kind in [AssetKind::Video, AssetKind::Image, AssetKind::Audio] {
        let asset = sequence_asset_with_kind("frames/frame_%04d.png", kind);
        assert_eq!(
            resolve_asset_path(&dir, &asset),
            None,
            "{kind:?} must not resolve a printf pattern"
        );
    }
    let sequence = sequence_asset("frames/frame_%04d.png");
    assert_eq!(
        resolve_asset_path(&dir, &sequence),
        Some(dir.join("frames/frame_0001.png"))
    );

    // Directories are only resolved for ImageSequence, never for plain Image assets.
    let dir_sequence = sequence_asset("frames");
    assert_eq!(
        resolve_asset_path(&dir, &dir_sequence),
        Some(dir.join("frames"))
    );
    let dir_image = sequence_asset_with_kind("frames", AssetKind::Image);
    assert_eq!(resolve_asset_path(&dir, &dir_image), None);
    let missing_for_video = sequence_asset_with_kind("frames/missing_%04d.png", AssetKind::Video);
    assert_eq!(resolve_asset_path(&dir, &missing_for_video), None);
}
