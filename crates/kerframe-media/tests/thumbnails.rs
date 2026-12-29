//! Real-media regression tests for strict I-frame filmstrip thumbnails, `.tpack` L3 cache,
//! Thumbnails quota/corruption handling and `.peaks` i16 mip-level selection.
#[expect(
    dead_code,
    reason = "shared test fixture helpers are used by sibling integration tests"
)]
mod common;

use std::error::Error;
use std::fs;
use std::time::Duration;

use common::{TestDir, path_str, run_ffmpeg, strs};
use kerframe_core::{AssetId, AssetStatus};
use kerframe_media::{
    THUMBNAIL_BYTES, ThumbnailBatchRequest, ThumbnailCache, asset_from_probe,
    decode_thumbnail_tile, load_or_compute_peaks_level_in_cache_dir, probe_file,
    select_peaks_level_for_span, spawn_thumbnail_batch,
};

type TestResult = Result<(), Box<dyn Error>>;

fn encode_h264_fixture(output: &std::path::Path) -> TestResult {
    let candidates: &[&[&str]] = &[
        &["-c:v", "libx264", "-preset", "ultrafast"],
        &["-c:v", "libopenh264", "-b:v", "2M"],
        &["-c:v", "h264_videotoolbox", "-b:v", "2M"],
    ];
    let mut last_error: Option<String> = None;
    for candidate in candidates {
        let mut args = strs(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=4",
            "-g",
            "30",
            "-keyint_min",
            "30",
            "-pix_fmt",
            "yuv420p",
        ]);
        args.extend(strs(candidate));
        args.push(path_str(output)?.to_owned());
        match run_ffmpeg(&args) {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error.to_string()),
        }
    }
    Err(last_error
        .unwrap_or_else(|| "no H.264 encoder".to_owned())
        .into())
}

fn probe_asset(path: &std::path::Path) -> Result<kerframe_core::Asset, Box<dyn Error>> {
    let probe = probe_file(path)?;
    let mut asset = asset_from_probe(
        AssetId::from("thumb-video"),
        path,
        path.parent().unwrap_or(std::path::Path::new(".")),
        &probe,
    );
    asset.status = AssetStatus::Online;
    Ok(asset)
}

fn ffmpeg_reference_rgba(video: &std::path::Path, time: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let out = common::ffmpeg_command()
        .arg("-i")
        .arg(video)
        .args([
            "-ss",
            time,
            "-frames:v",
            "1",
            "-s",
            "160x90",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), THUMBNAIL_BYTES);
    Ok(out.stdout)
}

#[test]
fn strict_iframe_thumbnails_decode_preceding_keyframes_and_cache_tile() -> TestResult {
    let dir = TestDir::new("thumbnails")?;
    let video = dir.join("clip.mp4");
    encode_h264_fixture(&video)?;
    let asset = probe_asset(&video)?;
    let cache = ThumbnailCache::new(dir.join("cache"));
    let first = decode_thumbnail_tile(&asset, None, 0, 500_000, Some(cache.clone()))?;
    assert_eq!(first.entries.len(), 1, "one thumbnail entry");
    assert_eq!(first.failures, Vec::new());
    let entry = &first.entries[0];
    assert_eq!(entry.tile.rgba.len(), THUMBNAIL_BYTES);
    assert_eq!(
        (entry.tile.pts_us % 1_000_000),
        0,
        "preceding keyframe is 0 or 1s"
    );
    assert_eq!(entry.keyframe_pts_us, entry.tile.pts_us);
    assert_eq!(first.decoded_keyframes, 1);
    assert_eq!(first.cached_keyframes, 0);
    assert_ne!(
        ffmpeg_reference_rgba(&video, "0")?,
        ffmpeg_reference_rgba(&video, "0.4")?,
        "fixture must change within the first GOP"
    );
    let key = decode_thumbnail_tile(&asset, None, 0, 0, None)?;
    assert_eq!(key.entries.len(), 1);
    assert_eq!(entry.tile.rgba, key.entries[0].tile.rgba);
    let uncached = decode_thumbnail_tile(&asset, None, 0, 400_000, None)?;
    assert_eq!(uncached.entries.len(), 1);
    assert_eq!(uncached.entries[0].keyframe_pts_us, 0);
    assert_eq!(
        uncached.entries[0].tile.rgba, entry.tile.rgba,
        "mid-GOP target must show the preceding I-frame, not a P/B frame"
    );
    let next_gop = decode_thumbnail_tile(&asset, None, 0, 1_250_000, None)?;
    assert_eq!(next_gop.entries.len(), 1);
    assert_eq!(next_gop.entries[0].keyframe_pts_us, 1_000_000);
    assert_ne!(
        next_gop.entries[0].tile.rgba, entry.tile.rgba,
        "fixture frames must differ between GOP keyframes"
    );
    assert!(
        first.keyframe_pts.len() >= 4,
        "batch result exposes sorted keyframe PTS for local UI lookup"
    );
    assert!(first.keyframe_pts.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!entry.from_cache);
    let tile_path = cache.tile_path(entry.tile.asset_fingerprint, 0, entry.keyframe_pts_us);
    assert!(tile_path.is_file());
    assert_eq!(
        tile_path.extension().and_then(|value| value.to_str()),
        Some("tpack")
    );
    Ok(())
}

#[test]
fn strict_iframe_thumbnails_cache_reopen_and_batch_keyframes() -> TestResult {
    let dir = TestDir::new("thumbnails-reopen")?;
    let video = dir.join("clip.mp4");
    encode_h264_fixture(&video)?;
    let asset = probe_asset(&video)?;
    let cache = ThumbnailCache::new(dir.join("cache"));
    let first = decode_thumbnail_tile(&asset, None, 0, 0, Some(cache.clone()))?;
    assert_eq!(first.decoded_keyframes, 1);
    assert_eq!(first.entries[0].keyframe_pts_us, 0);

    // Reopening with the same cache must read the tile without decoding any keyframe.
    let second = decode_thumbnail_tile(&asset, None, 0, 600_000, Some(cache.clone()))?;
    assert_eq!(second.decoded_keyframes, 0);
    assert_eq!(second.cached_keyframes, 1);
    assert_eq!(second.entries.len(), 1);
    assert!(second.entries[0].from_cache);
    assert_eq!(
        second.entries[0].keyframe_pts_us,
        first.entries[0].keyframe_pts_us
    );
    assert_eq!(second.entries[0].tile.rgba, first.entries[0].tile.rgba);

    // Multiple targets inside one GOP resolve to the same single keyframe tile.
    let batch = decode_thumbnail_tile(&asset, None, 0, 1_750_000, Some(cache))?;
    let keyframe = batch.entries[0].keyframe_pts_us;
    assert_eq!(keyframe, 1_000_000);
    assert_eq!(batch.entries[0].tile.rgba.len(), THUMBNAIL_BYTES);
    Ok(())
}

#[test]
fn thumbnails_quota_prunes_oldest_and_corrupt_tpack_redecodes() -> TestResult {
    let dir = TestDir::new("thumbnail-cache")?;
    let video = dir.join("clip.mp4");
    encode_h264_fixture(&video)?;
    let asset = probe_asset(&video)?;
    // Quota fits two tiles; storing three keyframe tiles evicts the oldest.
    let cache =
        ThumbnailCache::new(dir.join("cache")).with_quota_bytes((THUMBNAIL_BYTES as u64 + 80) * 2);
    let mut tiles = Vec::new();
    for target in [250_000, 1_250_000, 2_250_000] {
        let result = decode_thumbnail_tile(&asset, None, 0, target, Some(cache.clone()))?;
        let entry = result.entries.into_iter().next().ok_or("entry")?;
        tiles.push((entry.keyframe_pts_us, entry.tile.asset_fingerprint));
    }
    let mut pack_files: Vec<_> = fs::read_dir(cache.cache_dir())?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("tpack"))
        .collect();
    pack_files.sort();
    assert!(pack_files.len() <= 2, "quota should prune oldest packs");
    let newest = cache.tile_path(tiles[2].1, 0, tiles[2].0);
    assert!(newest.is_file());

    // Corrupt the newest pack; loading must discard it and decode it again.
    let mut corrupt = fs::read(&newest)?;
    corrupt[80 + 5] ^= 0xff;
    fs::write(&newest, &corrupt)?;
    let retry = decode_thumbnail_tile(&asset, None, 0, 2_250_000, Some(cache.clone()))?;
    assert_eq!(retry.entries.len(), 1);
    assert_eq!(retry.decoded_keyframes, 1);
    assert!(!fs::read(&newest)?.is_empty());

    // Truncated packs are also rejected cleanly and recomputed.
    fs::write(&newest, &fs::read(&newest)?[..128])?;
    let truncated = decode_thumbnail_tile(&asset, None, 0, 2_250_000, Some(cache.clone()))?;
    assert_eq!(truncated.entries.len(), 1);
    assert_eq!(truncated.decoded_keyframes, 1);

    // MissingMedia/offline assets return a typed error instead of panicking.
    let mut offline = asset.clone();
    offline.status = AssetStatus::MissingMedia;
    assert!(matches!(
        decode_thumbnail_tile(&offline, None, 0, 0, None),
        Err(kerframe_media::MediaError::AssetOffline(_))
    ));

    // Dedicated preview decode bypasses the filmstrip atlas and distinguishes keyframe fast mode
    // from the exact frame covering the requested PTS.
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (width, height, exact) = kerframe_media::thumbnails::preview_rgba(
        &video,
        &asset.metadata,
        400_000,
        false,
        768,
        432,
        &cancel,
    )?;
    assert_eq!((width, height), (320, 180), "preview never upscales");
    assert_eq!(exact.len(), 320 * 180 * 4);
    let (fast_width, fast_height, fast) = kerframe_media::thumbnails::preview_rgba(
        &video,
        &asset.metadata,
        400_000,
        true,
        384,
        216,
        &cancel,
    )?;
    assert_eq!((fast_width, fast_height), (320, 180));
    assert!(fast_width <= 384 && fast_height <= 216);
    assert_eq!(fast.len(), fast_width as usize * fast_height as usize * 4);
    assert_ne!(
        exact, fast,
        "exact preview must not be the preceding keyframe"
    );
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        kerframe_media::thumbnails::preview_rgba(
            &video,
            &asset.metadata,
            400_000,
            false,
            768,
            432,
            &cancel,
        )
        .is_err()
    );

    // Source fingerprint change invalidates the tile key.
    let old_fingerprint = tiles[2].1;
    let replacement = dir.join("replacement.mp4");
    encode_h264_fixture(&replacement)?;
    let replacement_probe = probe_file(&replacement)?;
    let changed_asset = asset_from_probe(asset.id, &replacement, dir.path(), &replacement_probe);
    let changed_fingerprint =
        kerframe_media::asset_fingerprint_path(&replacement).ok_or("replacement fingerprint")?;
    assert_ne!(changed_fingerprint, old_fingerprint);
    let result = decode_thumbnail_tile(&changed_asset, None, 0, 2_250_000, Some(cache))?;
    assert_eq!(
        result.entries[0].tile.asset_fingerprint,
        changed_fingerprint
    );
    Ok(())
}

#[test]
fn thumbnail_background_batch_is_bounded_and_reports_partial_errors() -> TestResult {
    let dir = TestDir::new("thumbnail-batch")?;
    let video = dir.join("clip.mp4");
    encode_h264_fixture(&video)?;
    let asset = probe_asset(&video)?;
    let cache = ThumbnailCache::new(dir.join("cache"));
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let asset_for_batch = asset.clone();
    let request = ThumbnailBatchRequest {
        asset: asset_for_batch,
        project_dir: None,
        stream_index: Some(0),
        target_pts_us: (0..8).map(|index| index * 200_000).collect(),
        cache: Some(cache),
    };
    let _handle = spawn_thumbnail_batch(request, move |result| {
        let _ = sender.send(result);
    })?;
    let result = receiver
        .recv_timeout(Duration::from_secs(30))
        .map_err(|error| format!("batch timeout: {error}"))??;
    assert_eq!(result.asset_id, asset.id);
    assert!(!result.entries.is_empty());
    assert!(result.entries.len() + result.failures.len() >= 4);
    assert!(result.decoded_keyframes <= 4);

    let too_many = ThumbnailBatchRequest {
        asset,
        project_dir: None,
        stream_index: Some(0),
        target_pts_us: vec![0; 65],
        cache: None,
    };
    let (error_sender, error_receiver) = crossbeam_channel::bounded(1);
    let _handle = spawn_thumbnail_batch(too_many, move |result| {
        let _ = error_sender.send(result);
    })?;
    let error = error_receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("batch error timeout: {error}"))?
        .err()
        .ok_or("oversized batch must fail")?;
    assert!(matches!(error, kerframe_media::MediaError::InvalidData(_)));
    Ok(())
}

#[test]
fn preview_rgba_respects_explicit_max_dimensions() -> TestResult {
    let dir = TestDir::new("preview-max-size")?;
    let image = dir.join("large.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1280x720:rate=30:duration=0.1",
        "-frames:v",
        "1",
        path_str(&image)?,
    ])?;
    let probe = probe_file(&image)?;
    let mut asset = asset_from_probe(AssetId::from("large"), &image, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (width, height, frame) = kerframe_media::thumbnails::preview_rgba(
        &image,
        &asset.metadata,
        0,
        false,
        768,
        432,
        &cancel,
    )?;
    assert_eq!((width, height), (768, 432));
    assert_eq!(frame.len(), 768 * 432 * 4);
    let (width, height, capped) = kerframe_media::thumbnails::preview_rgba(
        &image,
        &asset.metadata,
        0,
        false,
        1920,
        1080,
        &cancel,
    )?;
    assert_eq!((width, height), (1280, 720), "no upscale beyond source");
    assert_eq!(capped.len(), 1280 * 720 * 4);
    let (width, height, small) = kerframe_media::thumbnails::preview_rgba(
        &image,
        &asset.metadata,
        0,
        false,
        256,
        144,
        &cancel,
    )?;
    assert_eq!((width, height), (256, 144));
    assert_eq!(small.len(), 256 * 144 * 4);
    Ok(())
}

#[test]
fn peaks_level_uses_i16_mipmap_for_visible_span() -> TestResult {
    let dir = TestDir::new("peaks-level")?;
    let wav = dir.join("tone.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(&wav)?,
    ])?;
    let probe = probe_file(&wav)?;
    let mut asset = asset_from_probe(AssetId::from("tone"), &wav, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let cache = dir.join("cache");
    let base = load_or_compute_peaks_level_in_cache_dir(&asset, None, &cache, 0, 10, 0)?;
    assert_eq!(base.level, 0);
    assert!(base.blocks.len() >= 190);
    let level = select_peaks_level_for_span(10, 0, 2_000_000, 20);
    assert!(level > 0);
    let coarse = load_or_compute_peaks_level_in_cache_dir(&asset, None, &cache, 0, 10, level)?;
    assert_eq!(coarse.level, level);
    assert!(coarse.blocks.len() <= 20);
    assert!(
        coarse
            .blocks
            .iter()
            .any(|block| block.max > 1000 || block.min < -1000)
    );
    let header = coarse.header;
    let duration = header.total_samples as i64 / i64::from(header.sample_rate) * 1_000_000;
    assert!((duration - 2_000_000).abs() <= 100_000);
    Ok(())
}

#[test]
fn peaks_level_falls_back_in_memory_when_cache_write_fails() -> TestResult {
    let dir = TestDir::new("peaks-write-failure")?;
    let wav = dir.join("tone.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path_str(&wav)?,
    ])?;
    let probe = probe_file(&wav)?;
    let mut asset = asset_from_probe(AssetId::from("tone"), &wav, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let blocker = dir.join("cache-blocker");
    fs::write(&blocker, b"not a directory")?;
    let level = load_or_compute_peaks_level_in_cache_dir(&asset, None, &blocker, 0, 10, 2)?;
    assert_eq!(level.level, 2);
    assert!(!level.blocks.is_empty());
    Ok(())
}

#[test]
fn still_image_thumbnail_is_scaled_cached_and_reused() -> TestResult {
    let dir = TestDir::new("thumbnail-image")?;
    let image = dir.join("still.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x36:rate=30:duration=0.1",
        "-frames:v",
        "1",
        path_str(&image)?,
    ])?;
    let probe = probe_file(&image)?;
    let mut asset = asset_from_probe(AssetId::from("still"), &image, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let cache = ThumbnailCache::new(dir.join("cache"));
    let first = decode_thumbnail_tile(&asset, None, 0, 750_000, Some(cache.clone()))?;
    assert_eq!(first.entries.len(), 1);
    assert!(first.failures.is_empty());
    assert_eq!(first.entries[0].tile.rgba.len(), THUMBNAIL_BYTES);
    assert_eq!(first.entries[0].tile.pts_us, 0);
    assert_eq!(first.decoded_keyframes, 1);
    let playing = std::sync::atomic::AtomicBool::new(true);
    let second = kerframe_media::thumbnails::load_or_decode_batch_paced(
        &ThumbnailBatchRequest {
            asset,
            project_dir: None,
            stream_index: Some(0),
            target_pts_us: vec![0],
            cache: Some(cache),
        },
        &std::sync::atomic::AtomicBool::new(false),
        || {
            assert!(
                !playing.load(std::sync::atomic::Ordering::Acquire),
                "a disk hit must bypass the playback gate"
            )
        },
    )?;
    assert_eq!(second.decoded_keyframes, 0);
    assert_eq!(second.cached_keyframes, 1);
    assert!(second.entries[0].from_cache);
    assert_eq!(second.entries[0].tile.rgba, first.entries[0].tile.rgba);
    Ok(())
}
