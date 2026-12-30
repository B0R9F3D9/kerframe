//! Background timeline sampling on an existing GUI or headless GPU context.

use std::{path::PathBuf, sync::Arc};

use jpeg_encoder::{ColorType, Encoder};
use kerframe_core::model::render::{
    FrameImages, FrameOutput, FrameRenderRequest, RenderQuality, TileGrid,
};
use kerframe_core::settings::HardwareSettings;
use kerframe_core::{CanvasSettings, ProjectSnapshot, TimeUs};
use kerframe_media::{FrameCacheConfig, MediaEngine, MediaScheduler};
use kerframe_render::{GpuContext, RenderError, RgbaFrame};
use rayon::prelude::*;

/// Immutable project and decode resources for a background sampling job.
pub struct RenderSource {
    pub gpu: Arc<GpuContext>,
    pub snapshot: Arc<ProjectSnapshot>,
    pub project_dir: Option<PathBuf>,
    pub hardware: HardwareSettings,
    pub scheduler: Option<MediaScheduler>,
    pub export_active: bool,
}

#[derive(Debug, thiserror::Error)]
/// Failures while planning, compositing or encoding sampled frames.
pub enum SamplingError {
    #[error(transparent)]
    Request(#[from] kerframe_core::model::render::InvalidFrameRequest),
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Jpeg(#[from] jpeg_encoder::EncodingError),
}

struct Layout {
    width: u32,
    height: u32,
    columns: Option<u32>,
    rows: u32,
}

impl Layout {
    fn new(canvas: &CanvasSettings, request: &FrameRenderRequest) -> Result<Self, SamplingError> {
        request.validate()?;
        if canvas.width < 2 || canvas.height < 2 {
            return Err(SamplingError::Invalid("invalid canvas size"));
        }

        let (width, columns, rows) = match request.output {
            FrameOutput::Frames { max_width, .. } => {
                let width = max_width.unwrap_or(1280).max(64).min(canvas.width);
                (width, None, 1)
            }
            FrameOutput::ContactSheet {
                tile_width,
                columns,
            } => {
                let rows = (request.times_us.len() as u32)
                    .div_ceil(columns)
                    .max(columns);
                (tile_width.clamp(64, 1024), Some(columns), rows)
            }
        };
        let width = width & !1;
        let height = ((u64::from(canvas.height) * u64::from(width) + u64::from(canvas.width))
            / (2 * u64::from(canvas.width)))
        .max(1)
            * 2;
        if u64::from(width) * u64::from(columns.unwrap_or(1)) > u64::from(u16::MAX)
            || height > u64::from(u16::MAX) / u64::from(rows)
        {
            return Err(SamplingError::Invalid("output exceeds JPEG dimensions"));
        }

        Ok(Self {
            width,
            height: height as u32,
            columns,
            rows,
        })
    }

    fn images(&self, times_us: Vec<TimeUs>, jpeg: Vec<Vec<u8>>) -> FrameImages {
        let (width, height) = self.output_size();

        FrameImages {
            width,
            height,
            times_us,
            jpeg,
            grid: self.columns.map(|columns| TileGrid {
                columns,
                tile_width: self.width,
                tile_height: self.height,
            }),
        }
    }

    fn output_size(&self) -> (u32, u32) {
        (
            self.width * self.columns.unwrap_or(1),
            self.height * self.rows,
        )
    }
}

impl RenderSource {
    fn decoder(&self, quality: RenderQuality) -> MediaEngine {
        let preview = quality == RenderQuality::Preview;
        let cache = if preview {
            FrameCacheConfig::default()
        } else {
            FrameCacheConfig::new(0, 0)
        };
        let mut engine = MediaEngine::with_cache_config(cache)
            .with_hardware_settings(&self.hardware)
            .with_hardware_decode(!self.export_active);
        if let Some(dir) = &self.project_dir {
            engine = engine.with_project_dir(dir);
        }
        if let Some(root) = &self.hardware.l3_cache_dir {
            engine = engine.with_pts_index_cache_dir(root.join("ptsidx"));
        }
        if let Some(scheduler) = &self.scheduler {
            engine = scheduler.background_engine(engine, quality);
        }

        engine
    }

    /// Call on a blocking worker. Each unique timestamp consumes one foreground credit.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions, a failed GPU submission or a JPEG failure.
    pub fn render(&self, request: FrameRenderRequest) -> Result<FrameImages, SamplingError> {
        let layout = Layout::new(&self.snapshot.canvas, &request)?;
        let quality = match request.output {
            FrameOutput::Frames { quality, .. } => quality,
            FrameOutput::ContactSheet { .. } => RenderQuality::Preview,
        };

        let mut engine = self.decoder(quality);
        let render = self.gpu.background_renderer(
            self.snapshot.project(),
            &mut engine,
            layout.width,
            layout.height,
        )?;
        let jpeg = sample(&request.times_us, &layout, render)?;

        Ok(layout.images(request.times_us, jpeg))
    }
}

fn sample(
    times: &[TimeUs],
    layout: &Layout,
    mut render: impl FnMut(TimeUs) -> Result<RgbaFrame, RenderError>,
) -> Result<Vec<Vec<u8>>, SamplingError> {
    // One monotonically advancing MediaEngine keeps each lane's GOP cursor and seek cost model.
    let mut order: Vec<_> = (0..times.len()).collect();
    order.sort_unstable_by_key(|&index| times[index]);
    let groups = order.chunk_by(|&a, &b| times[a] == times[b]);

    if let Some(columns) = layout.columns {
        let (width, height) = layout.output_size();
        let mut sheet = RgbaFrame {
            width,
            height,
            data: vec![0; width as usize * height as usize * 4],
        };
        for indices in groups {
            let frame = render(times[indices[0]])?;
            for &index in indices {
                copy_tile(&mut sheet, &frame, index, columns as usize);
            }
        }
        return Ok(vec![rayon::scope(|_| encode(sheet))?]);
    }

    // Bound live readbacks even for a full-resolution batch.
    let mut output = vec![Vec::new(); times.len()];
    let chunk_size =
        (64 * 1024 * 1024 / (layout.width as usize * layout.height as usize * 4)).clamp(1, 4);
    let groups: Vec<_> = groups.collect();
    for chunk in groups.chunks(chunk_size) {
        let frames = chunk
            .iter()
            .map(|indices| render(times[indices[0]]))
            .collect::<Result<Vec<_>, _>>()?;
        let encoded = frames
            .into_par_iter()
            .map(encode)
            .collect::<Result<Vec<_>, _>>()?;
        for (indices, bytes) in chunk.iter().zip(encoded) {
            for &index in &indices[1..] {
                output[index] = bytes.clone();
            }
            output[indices[0]] = bytes;
        }
    }

    Ok(output)
}

fn copy_tile(sheet: &mut RgbaFrame, tile: &RgbaFrame, index: usize, columns: usize) {
    let stride = sheet.width as usize * 4;
    let row_len = tile.width as usize * 4;
    let offset = index / columns * tile.height as usize * stride + index % columns * row_len;
    for (row, pixels) in tile.data.chunks_exact(row_len).enumerate() {
        let start = offset + row * stride;
        sheet.data[start..start + row_len].copy_from_slice(pixels);
    }
}

fn encode(mut frame: RgbaFrame) -> Result<Vec<u8>, SamplingError> {
    // JPEG is opaque. Composite straight-alpha sRGB over black as in still export.
    frame.data.par_chunks_mut(64 * 1024).for_each(|rows| {
        for pixel in rows.as_chunks_mut::<4>().0 {
            let alpha = u16::from(pixel[3]);
            if alpha != 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
                }
            }
        }
    });
    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, 85).encode(
        &frame.data,
        frame.width as u16,
        frame.height as u16,
        ColorType::Rgba,
    )?;

    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_geometry_is_even_and_clamped_before_sampling() -> Result<(), SamplingError> {
        let canvas = CanvasSettings {
            width: 3840,
            height: 2160,
            ..Default::default()
        };
        for (max_width, expected) in [
            (None, (1280, 720)),
            (Some(0), (64, 36)),
            (Some(321), (320, 180)),
            (Some(u32::MAX), (3840, 2160)),
        ] {
            let request = FrameRenderRequest {
                times_us: vec![1; 32],
                output: FrameOutput::Frames {
                    max_width,
                    quality: RenderQuality::Preview,
                },
            };

            assert_eq!(Layout::new(&canvas, &request)?.output_size(), expected);
        }

        let small = CanvasSettings {
            width: 32,
            height: 18,
            ..canvas
        };
        let request = FrameRenderRequest {
            times_us: vec![0],
            output: FrameOutput::Frames {
                max_width: None,
                quality: RenderQuality::HighQuality,
            },
        };

        assert_eq!(Layout::new(&small, &request)?.output_size(), (32, 18));
        for (tile_width, columns, count, expected) in [
            (0, 3, 1, (192, 108)),
            (481, 4, 16, (1920, 1080)),
            (u32::MAX, 4, 64, (4096, 9216)),
            (320, 3, 10, (960, 720)),
        ] {
            let request = FrameRenderRequest {
                times_us: vec![0; count],
                output: FrameOutput::ContactSheet {
                    tile_width,
                    columns,
                },
            };

            assert_eq!(Layout::new(&small, &request)?.output_size(), expected);
        }

        Ok(())
    }

    #[test]
    fn sorted_samples_reuse_duplicates_and_restore_order() -> Result<(), SamplingError> {
        let times = [90, 50, 90, 0, 50, 70];
        let layout = Layout {
            width: 64,
            height: 36,
            columns: None,
            rows: 1,
        };
        let mut calls = Vec::new();

        let jpeg = sample(&times, &layout, |time| {
            calls.push(time);
            Ok(RgbaFrame {
                width: 64,
                height: 36,
                data: [time as u8, 0, 0, 255].repeat(64 * 36),
            })
        })?;

        assert_eq!(calls, [0, 50, 70, 90]);
        assert_eq!(jpeg.len(), times.len());
        assert_eq!(jpeg[0], jpeg[2]);
        assert_eq!(jpeg[1], jpeg[4]);
        assert_ne!(jpeg[1], jpeg[3]);
        Ok(())
    }
}
