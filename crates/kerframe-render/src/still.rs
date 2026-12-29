//! Full-resolution still-frame export (`export_still_frame`) through the shared `Compositor`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::ExtendedColorType;
use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use kerframe_core::frames::FrameProvider;
use kerframe_core::{Project, TimeUs};
use serde::{Deserialize, Serialize};

use crate::compositor::Compositor;
use crate::error::RenderError;

/// Output image format for `export_still_frame`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StillFormat {
    Png,
    Jpeg,
}

impl StillFormat {
    /// Infers the format from a `.png`/`.jpg`/`.jpeg` path extension.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }

    /// Canonical lowercase extension.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// Metadata returned after an atomic still-frame write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StillFrameResult {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub format: StillFormat,
    pub bytes_written: u64,
}

static STILL_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolves the requested still format and rejects extension mismatches before rendering.
pub fn resolve_still_format(
    path: &Path,
    requested: Option<StillFormat>,
) -> Result<StillFormat, RenderError> {
    let from_path = StillFormat::from_path(path);
    match (requested, from_path) {
        (Some(format), Some(extension_format)) if format != extension_format => {
            Err(RenderError::InvalidConfig(format!(
                "still frame format {:?} does not match path extension .{}",
                format,
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
            )))
        }
        (Some(format), _) => Ok(format),
        (None, Some(format)) => Ok(format),
        (None, None) => Err(RenderError::InvalidConfig(format!(
            "still frame path {} must end with .png, .jpg or .jpeg",
            path.display()
        ))),
    }
}

/// Renders `time_us` at full canvas resolution through `compositor` and atomically writes
/// PNG (straight-alpha sRGB) or JPEG (opaque, alpha composited over black, quality 90).
pub fn export_still_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    compositor: &Compositor,
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    path: &Path,
    format: Option<StillFormat>,
) -> Result<StillFrameResult, RenderError> {
    let format = resolve_still_format(path, format)?;
    let width = project.canvas.width;
    let height = project.canvas.height;
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidConfig(
            "still frame canvas dimensions must be positive".to_owned(),
        ));
    }
    let frame =
        compositor.render_rgba8_frame(device, queue, project, time_us, provider, width, height)?;
    if frame.width != width || frame.height != height {
        return Err(RenderError::Readback(format!(
            "compositor returned {}x{}, expected full canvas {}x{}",
            frame.width, frame.height, width, height
        )));
    }
    let encoded = encode_still(&frame.data, width, height, format)?;
    atomic_write(path, &encoded)?;
    Ok(StillFrameResult {
        path: path.to_path_buf(),
        width,
        height,
        format,
        bytes_written: encoded.len() as u64,
    })
}

/// Encodes straight-alpha RGBA8 pixels into PNG or opaque JPEG bytes.
pub fn encode_still(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: StillFormat,
) -> Result<Vec<u8>, RenderError> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| RenderError::InvalidConfig("still frame dimensions overflow".to_owned()))?;
    if rgba.len() != expected {
        return Err(RenderError::InvalidConfig(format!(
            "still frame buffer has {} bytes, expected {expected}",
            rgba.len()
        )));
    }
    let mut output = Vec::new();
    match format {
        StillFormat::Png => {
            let encoder = PngEncoder::new(&mut output);
            encoder
                .write_image(rgba, width, height, ExtendedColorType::Rgba8)
                .map_err(|error| RenderError::Readback(format!("PNG encode failed: {error}")))?;
        }
        StillFormat::Jpeg => {
            let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
            let (pixels, _) = rgba.as_chunks::<4>();
            for pixel in pixels {
                let alpha = u16::from(pixel[3]);
                for channel in &pixel[..3] {
                    let value = (u16::from(*channel) * alpha + 127) / 255;
                    rgb.push(value as u8);
                }
            }
            let mut encoder = JpegEncoder::new_with_quality(&mut output, 90);
            encoder
                .encode(&rgb, width, height, ExtendedColorType::Rgb8)
                .map_err(|error| RenderError::Readback(format!("JPEG encode failed: {error}")))?;
        }
    }
    Ok(output)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), RenderError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| RenderError::InvalidConfig("still frame path has no file name".to_owned()))?
        .to_string_lossy()
        .into_owned();
    let sequence = STILL_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{sequence}",
        std::process::id()
    ));
    let write_result = (|| -> Result<(), RenderError> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    write_result?;
    #[cfg(unix)]
    let _ = std::fs::File::open(parent).and_then(|directory| directory.sync_all());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{StillFormat, encode_still, export_still_frame, resolve_still_format};
    use crate::{Compositor, RenderDevice, RenderError};
    use kerframe_core::frames::{FrameError, FrameProvider, FrameRequest, FrameSet};
    use kerframe_core::{CanvasSettings, Project};
    use std::path::Path;

    struct NoFrames;
    impl FrameProvider for NoFrames {
        fn frames(&mut self, _request: &FrameRequest<'_>) -> Result<FrameSet, FrameError> {
            Err(FrameError::Decode("no media".to_owned()))
        }
    }

    #[test]
    fn format_inference_and_mismatch_are_rejected_before_write() {
        assert_eq!(
            resolve_still_format(Path::new("/tmp/a.PNG"), None).unwrap(),
            StillFormat::Png
        );
        assert_eq!(
            resolve_still_format(Path::new("a.jpeg"), None).unwrap(),
            StillFormat::Jpeg
        );
        assert_eq!(
            resolve_still_format(Path::new("a.jpg"), Some(StillFormat::Jpeg)).unwrap(),
            StillFormat::Jpeg
        );
        assert!(resolve_still_format(Path::new("a.jpg"), Some(StillFormat::Png)).is_err());
        assert!(resolve_still_format(Path::new("a.bmp"), None).is_err());
        assert!(matches!(
            resolve_still_format(Path::new("a.png"), Some(StillFormat::Jpeg)),
            Err(RenderError::InvalidConfig(_))
        ));
    }

    #[test]
    fn png_keeps_straight_alpha_and_jpeg_composites_on_black() {
        let rgba = vec![
            255, 128, 0, 255, // opaque orange
            255, 255, 255, 128, // 50% white
            10, 20, 30, 0, // transparent
            0, 255, 64, 255,
        ];
        let png = encode_still(&rgba, 2, 2, StillFormat::Png).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.as_raw(), &rgba);

        let jpeg = encode_still(&rgba, 2, 2, StillFormat::Jpeg).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (2, 2));
        // Fully transparent pixels are composited over black before JPEG encoding.
        let clear = encode_still(&[0; 64], 4, 4, StillFormat::Jpeg).unwrap();
        let clear = image::load_from_memory(&clear).unwrap().to_rgb8();
        assert!(
            clear
                .pixels()
                .all(|pixel| { pixel[0] < 8 && pixel[1] < 8 && pixel[2] < 8 })
        );

        assert!(encode_still(&rgba[..4], 2, 2, StillFormat::Png).is_err());
    }

    #[test]
    fn export_still_frame_renders_full_canvas_and_overwrites_atomically() {
        let Ok(gpu) = RenderDevice::new_headless() else {
            return;
        };
        let compositor = Compositor::new(&gpu.device).unwrap();
        let project = Project::new(CanvasSettings {
            width: 64,
            height: 36,
            ..CanvasSettings::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("frame.png");
        let mut provider = NoFrames;
        let result = export_still_frame(
            &gpu.device,
            &gpu.queue,
            &compositor,
            &project,
            0,
            &mut provider,
            &png_path,
            None,
        )
        .unwrap();
        assert_eq!((result.width, result.height), (64, 36));
        assert_eq!(result.format, StillFormat::Png);
        assert_eq!(result.path, png_path);
        let bytes = std::fs::read(&png_path).unwrap();
        assert_eq!(bytes.len() as u64, result.bytes_written);
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (64, 36));
        // Empty timeline renders the transparent canvas as straight-alpha RGBA.
        assert_eq!(&decoded.as_raw()[..4], &[0, 0, 0, 0]);

        let jpg_path = dir.path().join("frame.jpg");
        let result = export_still_frame(
            &gpu.device,
            &gpu.queue,
            &compositor,
            &project,
            0,
            &mut provider,
            &jpg_path,
            Some(StillFormat::Jpeg),
        )
        .unwrap();
        assert_eq!(result.format, StillFormat::Jpeg);
        assert!(result.bytes_written > 0);
        assert!(image::load_from_memory(&std::fs::read(&jpg_path).unwrap()).is_ok());

        // Mismatched explicit format must fail before replacing an existing file.
        let before = std::fs::read(&png_path).unwrap();
        let error = export_still_frame(
            &gpu.device,
            &gpu.queue,
            &compositor,
            &project,
            0,
            &mut provider,
            &png_path,
            Some(StillFormat::Jpeg),
        );
        assert!(error.is_err());
        assert_eq!(std::fs::read(&png_path).unwrap(), before);
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 2, "no temp files remain: {entries:?}");
    }
}
