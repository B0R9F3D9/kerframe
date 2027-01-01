//! Reference pixel decoding and color conversion tests.

use kerframe_core::{ColorRange, PixelFormat};
use kerframe_media::{MediaEngine, probe_file};

use crate::common::{TestDir, path_str, run_ffmpeg};
use crate::media_sync_audit::support::{
    ColorBarsFixture, TestResult, assert_color_bars_lumas_and_colors,
    assert_yuv420p_frame_matches_reference, encode_color_bars_clip, probe_asset, rgb_at,
    run_ffmpeg_stdout, write_color_bars_rgb,
};

#[test]
fn rgba_png_pixels_match_translucent_red_and_opaque_blue() -> TestResult {
    let dir = TestDir::new("reference-png")?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);

    // Exact RGBA for translucent red PNG and opaque blue PNG.
    let alpha_png = dir.join("alpha.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=red@0.5:s=32x32,format=rgba",
        "-frames:v",
        "1",
        path_str(&alpha_png)?,
    ])?;
    let alpha_asset = probe_asset(&dir, "alpha-png", &alpha_png)?;
    let alpha_frame = engine.decode_frame_at(&alpha_asset, 0)?;
    assert_eq!(alpha_frame.meta.format, PixelFormat::Rgba);
    for pixel in alpha_frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing alpha plane 0"))?
        .data
        .as_chunks::<4>()
        .0
    {
        assert_eq!([pixel[0], pixel[1], pixel[2]], [255, 0, 0]);
        assert!((126..=128).contains(&pixel[3]), "alpha {}", pixel[3]);
    }

    let opaque_png = dir.join("opaque.png");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=32x32,format=rgb24",
        "-frames:v",
        "1",
        path_str(&opaque_png)?,
    ])?;
    let opaque_asset = probe_asset(&dir, "opaque-png", &opaque_png)?;
    let opaque_frame = engine.decode_frame_at(&opaque_asset, 0)?;
    assert_eq!(opaque_frame.meta.format, PixelFormat::Rgba);
    for pixel in opaque_frame
        .plane(0)
        .ok_or_else(|| std::io::Error::other("missing opaque plane 0"))?
        .data
        .as_chunks::<4>()
        .0
    {
        assert_eq!([pixel[0], pixel[1], pixel[2], pixel[3]], [0, 0, 255, 255]);
    }
    Ok(())
}

#[test]
fn jpeg_red_decodes_full_range_yuv420p_planes() -> TestResult {
    let dir = TestDir::new("reference-jpeg")?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);

    // Solid red JPEG: normalized to Yuv420p Full and plausible red via planes.
    let red_jpeg = dir.join("red.jpg");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=red:s=32x32,format=yuv420p",
        "-frames:v",
        "1",
        path_str(&red_jpeg)?,
    ])?;
    let jpeg_probe = probe_file(&red_jpeg)?;
    assert_eq!(jpeg_probe.metadata.color.range, ColorRange::Full);
    assert_eq!(jpeg_probe.metadata.pixel_format, PixelFormat::Yuv420p);
    let jpeg_asset = probe_asset(&dir, "red-jpg", &red_jpeg)?;
    let jpeg_frame = engine.decode_frame_at(&jpeg_asset, 0)?;
    assert_eq!(jpeg_frame.meta.format, PixelFormat::Yuv420p);
    assert_eq!(jpeg_frame.meta.color.range, ColorRange::Full);
    let (r, g, b) =
        rgb_at(&jpeg_frame, 16, 16).ok_or_else(|| std::io::Error::other("missing jpeg pixel"))?;
    assert!(
        r > 220.0 && g < 50.0 && b < 50.0,
        "JPEG red got {r},{g},{b}"
    );
    Ok(())
}
#[test]
fn yuv420p_limited_and_full_color_bars_match_ffmpeg_reference() -> TestResult {
    let dir = TestDir::new("reference-bars")?;
    let mut engine = MediaEngine::new().with_hardware_decode(false);
    let bars_raw = dir.join("bars.rgb");
    write_color_bars_rgb(&bars_raw)?;
    let fixtures = [
        ColorBarsFixture {
            name: "bars_limited.mp4",
            range: "tv",
            pix_fmt: "yuv420p",
            expected_range: ColorRange::Limited,
            black_y: 16,
            white_y: 235,
        },
        ColorBarsFixture {
            name: "bars_full.mp4",
            range: "pc",
            pix_fmt: "yuvj420p",
            expected_range: ColorRange::Full,
            black_y: 0,
            white_y: 255,
        },
    ];
    for fixture in &fixtures {
        let path = encode_color_bars_clip(&dir, &bars_raw, fixture)?;
        let probe = probe_file(&path)?;
        assert_eq!(
            probe.metadata.pixel_format,
            PixelFormat::Yuv420p,
            "{}",
            fixture.name
        );
        assert_eq!(
            probe.metadata.color.range, fixture.expected_range,
            "{}",
            fixture.name
        );
        let asset = probe_asset(&dir, fixture.name, &path)?;
        let frame = engine.decode_frame_at(&asset, 0)?;
        assert_eq!(frame.meta.format, PixelFormat::Yuv420p);
        assert_eq!(frame.meta.color.range, fixture.expected_range);
        assert_eq!((frame.meta.width, frame.meta.height), (80, 16));
        let reference = run_ffmpeg_stdout(&[
            "-i",
            path_str(&path)?,
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ])?;
        assert_yuv420p_frame_matches_reference(&frame, &reference, fixture.name)?;
        assert_color_bars_lumas_and_colors(&frame, fixture)?;
    }
    Ok(())
}
