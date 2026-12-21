//! Shared synthetic frames, project builders, mock frame provider, independent reference color
//! math and FFmpeg CLI/RAII test helpers for `kerframe-render` integration tests.
//!
//! Synthetic frames are constructed in memory with the frozen
//! `kerframe_media::{DecodedFrame, Plane}` contract and expected colors are computed analytically
//! from the sRGB EOTF/PQ/HLG formulas documented in `shaders/` (SDR inputs share the sRGB
//! transfer; no BT.709 camera OETF/EOTF inverse is used on the SDR path). Real export/decode
//! integration tests require FFmpeg 8 (`ffmpeg` and `ffprobe`, resolved from `KERFRAME_FFMPEG`,
//! `FFMPEG8_PREFIX`, the local setup-script install, Homebrew `ffmpeg@8`, or `PATH`); helpers
//! panic with a clear diagnostic instead of silently skipping when the tools are missing.

#![expect(
    dead_code,
    clippy::panic,
    clippy::disallowed_methods,
    reason = "shared test helpers are consumed selectively by multiple integration test binaries"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, ColorMatrix,
    ColorMetadata, ColorRange, ColorSpace, PixelFormat, Project, Rational, Track, TrackId,
    TrackKind, online_asset,
};
use kerframe_media::{FrameProvider, FrameRequest, FrameSet, MediaError, Plane, VideoFrame};
use kerframe_render::{Compositor, Nv12Frame, RenderDevice};

/// Standard small test canvas width.
pub(crate) const CANVAS_W: u32 = 320;
/// Standard small test canvas height.
pub(crate) const CANVAS_H: u32 = 180;

/// 30 fps rational used by synthetic projects.
pub(crate) fn fps30() -> Rational {
    Rational::new(30, 1)
}

/// Builds a 30 fps BT.709 canvas with 48 kHz audio.
pub(crate) fn canvas(width: u32, height: u32) -> CanvasSettings {
    CanvasSettings {
        width,
        height,
        fps: fps30(),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    }
}

/// Builds an online visual asset with the given logical metadata dimensions.
pub(crate) fn media_asset(
    id: &str,
    kind: AssetKind,
    width: u32,
    height: u32,
    duration_us: i64,
) -> Arc<Asset> {
    Arc::new(online_asset(Asset::new(
        AssetId::from(id),
        kind,
        format!("{id}.bin"),
        String::new(),
        AssetMetadata {
            duration_us,
            width,
            height,
            ..AssetMetadata::default()
        },
    )))
}

/// Builds a visual track from clips.
pub(crate) fn track(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Arc<Track> {
    let mut track = Track::new(TrackId::from(id), kind, id);
    track.clips = clips.into_iter().map(Arc::new).collect();
    Arc::new(track)
}

/// Returns a mutable reference to `project.timeline.tracks[track_idx].clips[clip_idx]` via CoW.
pub(crate) fn clip_mut(project: &mut Project, track_idx: usize, clip_idx: usize) -> &mut Clip {
    Arc::make_mut(&mut Arc::make_mut(&mut project.timeline.tracks[track_idx]).clips[clip_idx])
}

/// Builds a media clip starting at `timeline_start` for `duration` microseconds.
pub(crate) fn media_clip(id: &str, asset_id: &str, timeline_start: i64, duration: i64) -> Clip {
    Clip::new_media(
        ClipId::from(id),
        AssetId::from(asset_id),
        timeline_start,
        0,
        duration,
    )
}

/// Mock provider returning cloned frames keyed by asset id and recording every request.
pub(crate) struct MockProvider {
    frames: BTreeMap<String, VideoFrame>,
    fail_all: bool,
    /// Recorded `(asset_id, target_pts_us)` pairs in call order.
    pub(crate) calls: Vec<(String, i64)>,
}

impl MockProvider {
    /// Empty provider that fails every request with `AssetOffline`.
    pub(crate) fn new() -> Self {
        Self {
            frames: BTreeMap::new(),
            fail_all: false,
            calls: Vec::new(),
        }
    }

    /// Provider that fails every request with a decode error.
    pub(crate) fn failing() -> Self {
        Self {
            frames: BTreeMap::new(),
            fail_all: true,
            calls: Vec::new(),
        }
    }

    /// Registers a synthetic frame for `asset_id`.
    pub(crate) fn with(mut self, asset_id: &str, frame: VideoFrame) -> Self {
        self.frames.insert(asset_id.to_owned(), frame);
        self
    }
}

impl FrameProvider for MockProvider {
    fn frames(&mut self, request: &FrameRequest<'_>) -> Result<FrameSet, MediaError> {
        self.calls
            .push((request.asset.id.as_str().to_owned(), request.target_pts_us));
        if self.fail_all {
            return Err(MediaError::Decode("mock decode failure".to_owned()));
        }
        match self.frames.get(request.asset.id.as_str()) {
            Some(frame) => Ok(FrameSet::single(frame.clone())),
            None => Err(MediaError::AssetOffline(request.asset.id.clone())),
        }
    }
}

/// Color metadata with explicit matrix and range.
pub(crate) fn color_meta(matrix: ColorMatrix, range: ColorRange) -> ColorMetadata {
    ColorMetadata {
        matrix,
        range,
        ..ColorMetadata::default()
    }
}

/// Solid straight-alpha RGBA8 frame.
pub(crate) fn solid_rgba(width: u32, height: u32, rgba: [u8; 4]) -> VideoFrame {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        data.extend_from_slice(&rgba);
    }
    VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
}

/// RGBA8 frame split into four quadrants: top-left, top-right, bottom-left, bottom-right.
pub(crate) fn quadrant_rgba(width: u32, height: u32, colors: [[u8; 4]; 4]) -> VideoFrame {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let index = usize::from(y >= height / 2) * 2 + usize::from(x >= width / 2);
            data.extend_from_slice(&colors[index]);
        }
    }
    VideoFrame::rgba8(width, height, data, ColorMetadata::default(), 0)
}

/// Reorders straight RGBA8 bytes into BGRA / ARGB / ABGR memory order.
pub(crate) fn reorder_rgba_frame(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> VideoFrame {
    let mut data = Vec::with_capacity(rgba.len());
    let (pixels, _remainder) = rgba.as_chunks::<4>();
    for px in pixels {
        match format {
            PixelFormat::Rgba => data.extend_from_slice(px),
            PixelFormat::Bgra => data.extend_from_slice(&[px[2], px[1], px[0], px[3]]),
            PixelFormat::Argb => data.extend_from_slice(&[px[3], px[0], px[1], px[2]]),
            PixelFormat::Abgr => data.extend_from_slice(&[px[3], px[2], px[1], px[0]]),
            _ => data.extend_from_slice(px),
        }
    }
    let stride = (width * 4) as usize;
    VideoFrame::new(
        width,
        height,
        format,
        vec![Plane::new(data, stride)],
        ColorMetadata::default(),
        0,
    )
}

/// Solid NV12 frame with the given luma and chroma code values.
pub(crate) fn solid_nv12(
    width: u32,
    height: u32,
    y: u8,
    u: u8,
    v: u8,
    color: ColorMetadata,
) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let y_plane = vec![y; (width * height) as usize];
    let mut uv = Vec::with_capacity((chroma_w * chroma_h * 2) as usize);
    for _ in 0..(chroma_w * chroma_h) {
        uv.push(u);
        uv.push(v);
    }
    VideoFrame::new(
        width,
        height,
        PixelFormat::Nv12,
        vec![
            Plane::new(y_plane, width as usize),
            Plane::new(uv, (chroma_w * 2) as usize),
        ],
        color,
        0,
    )
}

/// Planar YUV420P frame with solid planes.
pub(crate) fn solid_yuv420p(
    width: u32,
    height: u32,
    y: u8,
    u: u8,
    v: u8,
    color: ColorMetadata,
) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    VideoFrame::new(
        width,
        height,
        PixelFormat::Yuv420p,
        vec![
            Plane::new(vec![y; (width * height) as usize], width as usize),
            Plane::new(vec![u; (chroma_w * chroma_h) as usize], chroma_w as usize),
            Plane::new(vec![v; (chroma_w * chroma_h) as usize], chroma_w as usize),
        ],
        color,
        0,
    )
}

/// YUVA420P frame with a solid full-resolution alpha plane.
pub(crate) fn solid_yuva420p(
    width: u32,
    height: u32,
    y: u8,
    u: u8,
    v: u8,
    alpha: u8,
    color: ColorMetadata,
) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    VideoFrame::new(
        width,
        height,
        PixelFormat::Yuva420p,
        vec![
            Plane::new(vec![y; (width * height) as usize], width as usize),
            Plane::new(vec![u; (chroma_w * chroma_h) as usize], chroma_w as usize),
            Plane::new(vec![v; (chroma_w * chroma_h) as usize], chroma_w as usize),
            Plane::new(vec![alpha; (width * height) as usize], width as usize),
        ],
        color,
        0,
    )
}

/// P010 10-bit semi-planar frame: the hand-off contract carries FFmpeg's raw MSB-aligned
/// little-endian words `code << 6` (low 6 bits padding/0). Arguments `y`, `u`, `v` are the
/// 10-bit code values (`0..=1023`).
pub(crate) fn solid_p010(
    width: u32,
    height: u32,
    y: u16,
    u: u16,
    v: u16,
    color: ColorMetadata,
) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let y_word = (y & 0x03ff) << 6;
    let u_word = (u & 0x03ff) << 6;
    let v_word = (v & 0x03ff) << 6;
    let mut y_bytes = Vec::with_capacity((width * height * 2) as usize);
    for _ in 0..(width * height) {
        y_bytes.extend_from_slice(&y_word.to_le_bytes());
    }
    let mut uv_bytes = Vec::with_capacity((chroma_w * chroma_h * 4) as usize);
    for _ in 0..(chroma_w * chroma_h) {
        uv_bytes.extend_from_slice(&u_word.to_le_bytes());
        uv_bytes.extend_from_slice(&v_word.to_le_bytes());
    }
    VideoFrame::new(
        width,
        height,
        PixelFormat::P010,
        vec![
            Plane::new(y_bytes, (width * 2) as usize),
            Plane::new(uv_bytes, (chroma_w * 4) as usize),
        ],
        color,
        0,
    )
}

/// Gray8 frame with a solid sample value.
pub(crate) fn solid_gray(width: u32, height: u32, value: u8) -> VideoFrame {
    VideoFrame::new(
        width,
        height,
        PixelFormat::Gray,
        vec![Plane::new(
            vec![value; (width * height) as usize],
            width as usize,
        )],
        ColorMetadata::default(),
        0,
    )
}

// ---------------------------------------------------------------------------
// Independent reference color math (f64, not shared with the crate under test).
// ---------------------------------------------------------------------------

/// Exact sRGB EOTF: encoded [0, 1] -> linear light.
pub(crate) fn srgb_decode(v: f64) -> f64 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact sRGB OETF: linear light -> encoded [0, 1].
pub(crate) fn srgb_encode(linear: f64) -> f64 {
    let l = linear.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// OETF reference used only for the current BT.709 NV12/10-bit export expectations.
///
/// Uses the exact continuous ITU-R BT.2020 constants (alpha = 1.0992968268,
/// beta = 0.0180539685, 4.5*beta = 0.0812428583) so there is no discontinuity at the
/// threshold. SDR input conversion no longer uses a BT.709 OETF inverse: every SDR input is
/// linearized with the exact sRGB EOTF above and RGBA8 preview output re-encodes with sRGB.
pub(crate) const BT709_ALPHA: f64 = 1.099_296_826_8;
/// Linear-region slope breakpoint beta.
pub(crate) const BT709_BETA: f64 = 0.018_053_968_5;
/// Continuous power-region breakpoint `4.5 * beta`.
pub(crate) const BT709_BETA_LINEAR: f64 = 4.5 * BT709_BETA;

pub(crate) fn bt709_oetf(linear: f64) -> f64 {
    let l = linear.clamp(0.0, 1.0);
    if l < BT709_BETA {
        4.5 * l
    } else {
        BT709_ALPHA * l.powf(0.45) - (BT709_ALPHA - 1.0)
    }
}

/// SMPTE ST.2084 PQ EOTF reference (f64): encoded [0, 1] -> SDR-white-linear
/// (`100 cd/m^2 = 1.0`).
pub(crate) fn pq_decode(encoded: f64) -> f64 {
    let n = encoded.clamp(0.0, 1.0);
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;
    let n_pow = n.powf(1.0 / m2);
    let num = (n_pow - c1).max(0.0);
    let den = (c2 - c3 * n_pow).max(1e-7);
    let ratio = (num / den).max(1e-7);
    (ratio.powf(1.0 / m1) * 100.0).clamp(0.0, 100.0)
}

/// BT.2100 HLG inverse OETF reference (f64): encoded [0, 1] -> scene-linear [0, 1].
fn hlg_inverse_oetf(encoded: f64) -> f64 {
    let e = encoded.clamp(0.0, 1.0);
    let a: f64 = 0.178_832_77;
    let b: f64 = 1.0 - 4.0 * a;
    let c: f64 = 0.5 - a * (4.0 * a).ln();
    if e <= 0.5 {
        (e * e / 3.0).clamp(0.0, 1.0)
    } else {
        ((((e - c) / a).exp() + b) / 12.0).clamp(0.0, 1.0)
    }
}

/// BT.2100 HLG inverse OETF + luminance-based reference OOTF (`Y_S^0.2` scalar gain, gamma
/// 1.2, BT.2100 luma weights) -> SDR-white-linear (nominal 1000 cd/m^2 peak = 10.0,
/// 100 cd/m^2 = 1.0).
pub(crate) fn hlg_decode_rgb(display_rgb: [f64; 3]) -> [f64; 3] {
    let scene = [
        hlg_inverse_oetf(display_rgb[0]),
        hlg_inverse_oetf(display_rgb[1]),
        hlg_inverse_oetf(display_rgb[2]),
    ];
    let ys = scene[0] * 0.2627 + scene[1] * 0.6780 + scene[2] * 0.0593;
    let gain = if ys > 0.0 { ys.powf(0.2) } else { 0.0 };
    [
        (scene[0] * gain * 10.0).clamp(0.0, 10.0),
        (scene[1] * gain * 10.0).clamp(0.0, 10.0),
        (scene[2] * gain * 10.0).clamp(0.0, 10.0),
    ]
}

/// Achromatic convenience wrapper around [`hlg_decode_rgb`].
pub(crate) fn hlg_decode(encoded: f64) -> f64 {
    hlg_decode_rgb([encoded; 3])[0]
}

/// Converts an sRGB 8-bit channel to linear light.
pub(crate) fn srgb8_to_linear(channel: u8) -> f64 {
    srgb_decode(f64::from(channel) / 255.0)
}

/// Converts linear light to an sRGB 8-bit channel using `floor(0.5 + 255 * x)` (round-half-up).
/// WGSL `pack4x8unorm` rounding can vary between round-to-even and round-half-up across
/// backends, so RGBA8 assertions keep a ±1 channel tolerance for exact half-way values.
pub(crate) fn linear_to_srgb8(linear: f64) -> u8 {
    (srgb_encode(linear) * 255.0 + 0.5)
        .floor()
        .clamp(0.0, 255.0) as u8
}

/// Converts an sRGB 8-bit straight RGBA color to linear premultiplied RGBA.
pub(crate) fn linear_premul(rgba: [u8; 4]) -> [f64; 4] {
    let a = f64::from(rgba[3]) / 255.0;
    [
        srgb8_to_linear(rgba[0]) * a,
        srgb8_to_linear(rgba[1]) * a,
        srgb8_to_linear(rgba[2]) * a,
        a,
    ]
}

/// Converts linear premultiplied RGBA over opaque content to sRGB8 straight bytes.
pub(crate) fn linear_to_straight_srgb8(premul: [f64; 4]) -> [u8; 4] {
    let a = premul[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        [0, 0, 0, 0]
    } else {
        [
            linear_to_srgb8(premul[0] / a),
            linear_to_srgb8(premul[1] / a),
            linear_to_srgb8(premul[2] / a),
            (a * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8,
        ]
    }
}

/// Encodes linear-light RGB into limited-range BT.709-matrix 8-bit Y, U, V codes (f64
/// reference). The SDR output contract is display-referred sRGB: R'G'B' = sRGB_OETF(linear)
/// before applying the BT.709 luma matrix and limited-range code scaling.
pub(crate) fn linear_rgb_to_nv12_codes(rgb_linear: [f64; 3]) -> (f64, f64, f64) {
    let r = srgb_encode(rgb_linear[0]);
    let g = srgb_encode(rgb_linear[1]);
    let b = srgb_encode(rgb_linear[2]);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    (16.0 + 219.0 * y, 128.0 + 224.0 * cb, 128.0 + 224.0 * cr)
}

// ---------------------------------------------------------------------------
// Assertions and pixel utilities.
// ---------------------------------------------------------------------------

/// Reads a straight RGBA8 pixel from tightly packed frame bytes.
pub(crate) fn pixel_rgba(data: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * width + x) * 4) as usize;
    [
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]
}

/// Peak signal-to-noise ratio over all bytes (in dB; infinite for identical buffers).
pub(crate) fn psnr(actual: &[u8], expected: &[u8]) -> f64 {
    assert_eq!(
        actual.len(),
        expected.len(),
        "PSNR buffers differ in length"
    );
    if actual.is_empty() {
        return f64::INFINITY;
    }
    let mut squared_error = 0.0_f64;
    for (a, b) in actual.iter().zip(expected.iter()) {
        let diff = f64::from(*a) - f64::from(*b);
        squared_error += diff * diff;
    }
    let mse = squared_error / actual.len() as f64;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    }
}

/// Maximum absolute per-channel difference between two equal-length buffers.
pub(crate) fn max_channel_diff(actual: &[u8], expected: &[u8]) -> u8 {
    actual
        .iter()
        .zip(expected.iter())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

/// Asserts that every byte is within `tolerance` and the overall PSNR meets `min_psnr`.
pub(crate) fn assert_frame_close(
    actual: &[u8],
    expected: &[u8],
    tolerance: u8,
    min_psnr: f64,
    label: &str,
) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
    let max_diff = max_channel_diff(actual, expected);
    let quality = psnr(actual, expected);
    assert!(
        max_diff <= tolerance,
        "{label}: max channel diff {max_diff} exceeds tolerance {tolerance} (PSNR {quality:.2} dB)"
    );
    assert!(
        quality >= min_psnr,
        "{label}: PSNR {quality:.2} dB below minimum {min_psnr:.2} dB"
    );
}

/// Asserts that one RGBA pixel is within `tolerance` of `expected` on every channel.
pub(crate) fn assert_pixel_close(
    data: &[u8],
    width: u32,
    x: u32,
    y: u32,
    expected: [u8; 4],
    tolerance: u8,
    label: &str,
) {
    let actual = pixel_rgba(data, width, x, y);
    for channel in 0..4 {
        assert!(
            actual[channel].abs_diff(expected[channel]) <= tolerance,
            "{label}: pixel ({x},{y}) channel {channel}: actual {actual:?}, expected {expected:?} (tol {tolerance})"
        );
    }
}

// ---------------------------------------------------------------------------
// RAII temporary directory and real FFmpeg CLI helpers (FFmpeg 8 on PATH).
// ---------------------------------------------------------------------------

fn configured_tool(env_var: &str) -> Option<PathBuf> {
    let configured = std::env::var_os(env_var)?;
    let path = PathBuf::from(configured);
    path.is_file().then_some(path)
}

fn resolve_tool(tool: &str) -> PathBuf {
    let name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    let mut prefixes = Vec::new();
    if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX")
        && !prefix.is_empty()
    {
        prefixes.push(PathBuf::from(prefix));
    }
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        prefixes.push(
            PathBuf::from(local_app_data)
                .join("kerframe")
                .join("ffmpeg8"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        prefixes.push(home.join(".local/share/kerframe/ffmpeg8"));
        prefixes.push(home.join("ffmpeg8"));
    }
    prefixes.push(PathBuf::from("/opt/ffmpeg8"));
    prefixes.push(PathBuf::from("/opt/homebrew/opt/ffmpeg@8"));
    prefixes.push(PathBuf::from("/usr/local/opt/ffmpeg@8"));
    for prefix in prefixes {
        let candidate = prefix.join("bin").join(&name);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

pub(crate) fn ffmpeg_bin() -> PathBuf {
    configured_tool("KERFRAME_FFMPEG").unwrap_or_else(|| resolve_tool("ffmpeg"))
}

pub(crate) fn ffprobe_bin() -> PathBuf {
    if let Some(path) = configured_tool("KERFRAME_FFPROBE") {
        return path;
    }
    let ffmpeg = ffmpeg_bin();
    if let Some(parent) = ffmpeg.parent() {
        let sibling = parent.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling;
        }
    }
    resolve_tool("ffprobe")
}

#[cfg(target_os = "linux")]
fn apply_linux_library_path(command: &mut Command, program: &Path) {
    let Some(bin_dir) = program.parent() else {
        return;
    };
    if bin_dir.file_name() != Some(std::ffi::OsStr::new("bin")) {
        return;
    }
    let Some(prefix) = bin_dir.parent() else {
        return;
    };
    if prefix.as_os_str().is_empty() {
        return;
    }
    let lib_dir = prefix.join("lib");
    if !lib_dir.is_dir()
        || lib_dir.as_path() == Path::new("/usr/lib")
        || lib_dir.as_path() == Path::new("/usr/lib64")
        || lib_dir.as_path() == Path::new("/usr/local/lib")
    {
        return;
    }
    let mut entries = vec![lib_dir];
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH")
        && !existing.is_empty()
    {
        entries.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(entries) {
        command.env("LD_LIBRARY_PATH", joined);
    }
}

fn tool_command(program: &Path) -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(program);
        apply_linux_library_path(&mut command, program);
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new(program)
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory removed recursively on drop (including during panics).
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique temporary directory for one test.
    pub(crate) fn new(prefix: &str) -> Self {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "kerframe_render_{prefix}_{}_{}",
            std::process::id(),
            counter
        ));
        if let Err(error) = std::fs::create_dir_all(&path) {
            panic!("failed to create temp dir {}: {error}", path.display());
        }
        Self { path }
    }

    /// Absolute path of the temporary directory.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Joins a file name inside the temporary directory.
    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Joins a file name inside the temporary directory and returns it as a string.
    pub(crate) fn join_string(&self, name: &str) -> String {
        self.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Panics with a clear diagnostic if the `ffmpeg` CLI is not available.
pub(crate) fn require_ffmpeg() {
    let program = ffmpeg_bin();
    let output = tool_command(&program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "{} -version failed with {}; install FFmpeg 8 (ffmpeg@8 or scripts/setup-ffmpeg-linux.sh)",
            program.display(),
            output.status
        ),
        Err(error) => panic!(
            "{} not found ({error}); install FFmpeg 8",
            program.display()
        ),
    }
}

/// Panics with a clear diagnostic if the `ffprobe` CLI is not available.
pub(crate) fn require_ffprobe() {
    let program = ffprobe_bin();
    let output = tool_command(&program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "{} -version failed with {}; install FFmpeg 8 (ffmpeg@8 or scripts/setup-ffmpeg-linux.sh)",
            program.display(),
            output.status
        ),
        Err(error) => panic!(
            "{} not found ({error}); install FFmpeg 8",
            program.display()
        ),
    }
}

/// Runs `ffmpeg` with `args` and optional stdin bytes; panics on non-zero exit with stderr.
pub(crate) fn run_ffmpeg(args: &[&str], stdin_bytes: Option<&[u8]>) -> Vec<u8> {
    let program = ffmpeg_bin();
    let mut command = tool_command(&program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => panic!("failed to spawn {}: {error}", program.display()),
    };
    if let Some(bytes) = stdin_bytes {
        let Some(mut stdin) = child.stdin.take() else {
            panic!("ffmpeg stdin pipe was not created");
        };
        use std::io::Write as _;
        if let Err(error) = stdin.write_all(bytes) {
            panic!("failed to write ffmpeg stdin: {error}");
        }
        drop(stdin);
    }
    let output = match child.wait_with_output() {
        Ok(output) => output,
        Err(error) => panic!("failed to wait for ffmpeg: {error}"),
    };
    assert!(
        output.status.success(),
        "ffmpeg failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// Probes the first video stream with `ffprobe`; returns an error string on any failure.
pub(crate) fn probe_video(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let program = ffprobe_bin();
    let output = tool_command(&program)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=width,height,codec_name,pix_fmt,nb_read_frames,avg_frame_rate,color_space,color_range,color_primaries,color_transfer",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .map_err(|error| format!("failed to run {}: {error}", program.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} exited with {}: {}",
            program.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    Ok(map)
}

/// Decodes one frame index from a video file to raw planar YUV (`yuv420p` or `yuv420p10le`).
pub(crate) fn decode_video_frame_raw(path: &Path, frame_index: u32, pixel_format: &str) -> Vec<u8> {
    let filter = format!("select=eq(n\\,{frame_index})");
    let path_string = path.to_string_lossy();
    run_ffmpeg(
        &[
            "-v",
            "error",
            "-i",
            &path_string,
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pixel_format,
            "-",
        ],
        None,
    )
}

/// Converts [`Nv12Frame`] bytes into planar `yuv420p` layout (Y, then U, then V) for decoded
/// rawvideo comparisons without any color conversion.
pub(crate) fn nv12_to_yuv420p(frame: &Nv12Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.y.len() + frame.uv.len());
    out.extend_from_slice(&frame.y);
    let (pairs, _remainder) = frame.uv.as_chunks::<2>();
    for pair in pairs {
        out.push(pair[0]);
    }
    for pair in pairs {
        out.push(pair[1]);
    }
    out
}

/// Creates a headless GPU device paired with a compiled [`Compositor`].
pub(crate) fn setup() -> (RenderDevice, Compositor) {
    let gpu = match RenderDevice::new_headless() {
        Ok(gpu) => gpu,
        Err(error) => panic!("headless wgpu device unavailable: {error}"),
    };
    let compositor = match Compositor::new(&gpu.device) {
        Ok(compositor) => compositor,
        Err(error) => panic!("compositor pipeline creation failed: {error}"),
    };
    (gpu, compositor)
}

/// Builds a [`Project`] with an empty asset table and explicit track list.
pub(crate) fn project_with_tracks(width: u32, height: u32, tracks: Vec<Arc<Track>>) -> Project {
    let mut project = Project::new(canvas(width, height));
    project.timeline.tracks = tracks;
    project
}

/// Builds a single-track, single-clip [`Project`] referencing synthetic asset `"src"`.
pub(crate) fn single_layer_project(size: u32) -> Project {
    let mut project = Project::new(canvas(size, size));
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, size, size, 0),
    );
    project.timeline.tracks = vec![track(
        "v",
        TrackKind::Video,
        vec![media_clip("clip", "src", 0, 1_000_000)],
    )];
    project
}

/// Renders one synthetic [`VideoFrame`] through [`Compositor::render_rgba8`].
pub(crate) fn render_single_frame(
    gpu: &RenderDevice,
    compositor: &Compositor,
    width: u32,
    height: u32,
    frame: VideoFrame,
) -> Vec<u8> {
    let mut project = project_with_tracks(
        width,
        height,
        vec![track(
            "v",
            TrackKind::Video,
            vec![media_clip("c", "src", 0, 1_000_000)],
        )],
    );
    project.assets.insert(
        AssetId::from("src"),
        media_asset("src", AssetKind::Image, width, height, 0),
    );
    let mut provider = MockProvider::new().with("src", frame);
    match compositor.render_rgba8(
        &gpu.device,
        &gpu.queue,
        &project,
        0,
        &mut provider,
        width,
        height,
    ) {
        Ok(rendered) => rendered,
        Err(error) => panic!("render failed: {error}"),
    }
}

/// Computes the analytical reference sRGB output byte triple for a YUV code tuple.
pub(crate) fn expected_yuv_display(
    y_code: f64,
    u_code: f64,
    v_code: f64,
    matrix_bt709: bool,
    limited: bool,
    bit_depth: u32,
) -> [u8; 3] {
    let scale = if bit_depth == 10 { 1023.0 } else { 255.0 };
    let (y_off, y_scale, uv_center, uv_scale) = if bit_depth == 10 {
        if limited {
            (64.0, 876.0, 512.0, 896.0)
        } else {
            (0.0, 1023.0, 512.0, 1023.0)
        }
    } else if limited {
        (16.0, 219.0, 128.0, 224.0)
    } else {
        (0.0, 255.0, 128.0, 255.0)
    };
    let y = (y_code / scale - y_off / scale) / (y_scale / scale);
    let cb = (u_code / scale - uv_center / scale) / (uv_scale / scale);
    let cr = (v_code / scale - uv_center / scale) / (uv_scale / scale);
    let (kr, kb) = if matrix_bt709 {
        (0.2126_f64, 0.0722_f64)
    } else {
        (0.299_f64, 0.114_f64)
    };
    let kg = 1.0 - kr - kb;
    // Unified SDR input transfer: exact sRGB EOTF; RGBA8 output uses the exact sRGB OETF.
    let r_lin = srgb_decode(y + 2.0 * (1.0 - kr) * cr);
    let g_lin = srgb_decode(y - 2.0 * (1.0 - kb) * kb / kg * cb - 2.0 * (1.0 - kr) * kr / kg * cr);
    let b_lin = srgb_decode(y + 2.0 * (1.0 - kb) * cb);
    [
        linear_to_srgb8(r_lin),
        linear_to_srgb8(g_lin),
        linear_to_srgb8(b_lin),
    ]
}

/// Computes the analytical W3C premultiplied `Multiply` composite result in straight sRGB8.
pub(crate) fn w3c_multiply_expected(bg: Option<[u8; 4]>, fg: [u8; 4], opacity: f32) -> [u8; 4] {
    let base = linear_premul(fg);
    let op = f64::from(opacity);
    let s = [base[0] * op, base[1] * op, base[2] * op, base[3] * op];
    let d = match bg {
        Some(color) => linear_premul(color),
        None => [0.0; 4],
    };
    let sa = s[3];
    let da = d[3];
    let mut out = [0.0; 4];
    for channel in 0..3 {
        out[channel] = s[channel] * (1.0 - da) + s[channel] * d[channel] + d[channel] * (1.0 - sa);
    }
    out[3] = sa + da * (1.0 - sa);
    linear_to_straight_srgb8(out)
}
