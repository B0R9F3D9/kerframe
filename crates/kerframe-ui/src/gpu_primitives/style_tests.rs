//! Waveform style golden-pixel and encoding tests.

use crate::test_support::gpu_test_guard;
use std::time::Duration;

use iced::widget::shader::{Pipeline, Primitive, Viewport};
use iced::{Color, Rectangle, Size};
use kerframe_core::settings::WaveformStyle;
use kerframe_core::{AssetId, Clip, ClipId};
use kerframe_session::media::PeakBlock;

use super::{PeakInstance, PeaksPipeline, PeaksPrimitive, encode_peak_bars_i16_with_style};

fn style_bars(style: WaveformStyle) -> Vec<PeakInstance> {
    let clip = Clip::new_media(ClipId::from("clip"), AssetId::from("asset"), 0, 0, 100_000);
    let blocks = vec![PeakBlock::new(-16_384, 16_384)];
    encode_peak_bars_i16_with_style(
        &blocks,
        100_000,
        &clip,
        0,
        100_000,
        16.0,
        8.0,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 8.0,
        },
        Color::WHITE,
        style,
    )
}

/// Renders one encoded bar column into a 16×8 Rgba8Unorm target and returns center-column
/// alpha values for rows 0..8.
fn render_center_alpha(
    gpu: &kerframe_render::GpuContext,
    style: WaveformStyle,
) -> Result<[u8; 8], Box<dyn std::error::Error>> {
    let bars = style_bars(style);
    assert_eq!(bars.len(), 1, "single full-width bar");
    let primitive = PeaksPrimitive::new_with_style(bars, style);
    assert_eq!(primitive.style(), style);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut pipeline = PeaksPipeline::new(gpu.device(), gpu.queue(), format);
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 16.0,
        height: 8.0,
    };
    let viewport = Viewport::with_physical_size(Size::new(16, 8), 1.0);
    primitive.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    let target = gpu.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-waveform-style-golden"),
        size: wgpu::Extent3d {
            width: 16,
            height: 8,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = gpu
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kerframe-waveform-style-golden-encoder"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kerframe-waveform-style-golden-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        assert!(primitive.draw(&pipeline, &mut pass));
    }
    let padded = 256usize;
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-waveform-style-golden-readback"),
        size: (padded * 8) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded as u32),
                rows_per_image: Some(8),
            },
        },
        wgpu::Extent3d {
            width: 16,
            height: 8,
            depth_or_array_layers: 1,
        },
    );
    let submission = gpu.queue().submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    gpu.device().poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(Duration::from_secs(10)),
    })?;
    rx.recv_timeout(Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let mut alpha = [0u8; 8];
    for (row, slot) in alpha.iter_mut().enumerate() {
        let offset = row * padded + 8 * 4 + 3;
        *slot = mapped[offset];
    }
    drop(mapped);
    buffer.unmap();
    Ok(alpha)
}

#[test]
fn bipolar_and_rectified_waveforms_render_distinct_golden_pixels()
-> Result<(), Box<dyn std::error::Error>> {
    let _gpu_guard = gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return Ok(());
    };
    let bipolar = render_center_alpha(&gpu, WaveformStyle::Bipolar)?;
    let rectified = render_center_alpha(&gpu, WaveformStyle::Rectified)?;
    assert_eq!(
        bipolar,
        [0, 0, 255, 255, 255, 255, 0, 0],
        "bipolar half-amplitude bar stays centered around the waveform midline"
    );
    assert_eq!(
        rectified,
        [0, 0, 0, 0, 255, 255, 255, 255],
        "rectified half-amplitude bar is anchored to the waveform bottom"
    );
    Ok(())
}

#[test]
fn waveform_style_encoding_is_clamped_inside_content_rect() {
    for style in [WaveformStyle::Bipolar, WaveformStyle::Rectified] {
        let bars = style_bars(style);
        let bar = bars.first().expect("encoded bar");
        assert!(bar.rect[0] >= -1.0 && bar.rect[2] <= 1.0);
        assert!(bar.rect[1] >= -1.0 && bar.rect[3] <= 1.0);
        assert!(bar.rect[1] > bar.rect[3]);
    }
    let clip = Clip::new_media(ClipId::from("clip"), AssetId::from("asset"), 0, 0, 100_000);
    let silence = encode_peak_bars_i16_with_style(
        &[PeakBlock::new(0, 0)],
        100_000,
        &clip,
        0,
        100_000,
        16.0,
        8.0,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 8.0,
        },
        Color::WHITE,
        WaveformStyle::Rectified,
    );
    assert_eq!(silence.len(), 1);
}
