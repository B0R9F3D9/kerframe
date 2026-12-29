//! Tests for the parent module.

use super::{PlayerFrameState, PlayerPipeline};
use iced::widget::canvas;
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use iced::Color;
use kerframe_render::GpuContext;
use kerframe_session::audio::{LoudnessReading, PlaybackMeters};
use kerframe_session::{GpuPreviewImage, PreviewFrame};

use super::{
    MetersProgram, MetersState, PlayerPrimitive, PlayerProgram, fit_vertices, meters_changed,
    visible_meters,
};
use kerframe_design::theme::{ThemeOverrides, ThemeRegistry};

fn detached_frame(
    gpu: &GpuContext,
    width: u32,
    height: u32,
    root_node_hash: [u8; 32],
    slot: usize,
    frame_id: u64,
) -> Arc<PreviewFrame> {
    let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kerframe-player-test-frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    Arc::new(PreviewFrame {
        pts_us: 0,
        root_node_hash,
        slot,
        image: GpuPreviewImage::new_detached(view, width, height, slot, frame_id),
    })
}

#[test]
fn square_source_in_widescreen_viewport() {
    let (w, h) = kerframe_session::playback::preview_control::fit_viewport((1280, 720), (540, 540));
    assert_eq!((w, h), (720, 720));
    let bounds = iced::Rectangle::with_size(iced::Size::new(1280., 720.));
    let v = fit_vertices(w, h, &bounds, Color::BLACK.into_linear());
    assert_eq!(
        v[0].position[0].abs() * 1280.,
        v[0].position[1].abs() * 720.
    );
}
#[test]
fn player_layout_preserves_aspect_ratio_and_updates_frame() -> Result<(), Box<dyn std::error::Error>>
{
    let bounds = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 200.0,
    };
    let vertices = fit_vertices(100, 100, &bounds, Color::BLACK.into_linear());
    assert!((vertices[0].position[0].abs() - 0.5).abs() < f32::EPSILON);
    assert!((vertices[0].position[1] - 1.0).abs() < f32::EPSILON);
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let frame = detached_frame(&gpu, 2, 2, [0; 32], 0, 1);
    let mut program = PlayerProgram::new(None, Color::BLACK);
    program.set_frame(Some(Arc::clone(&frame)));
    let primitive = PlayerPrimitive::new(Some(frame), Color::BLACK);
    let _ = format!("{primitive:?}");
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let meters = Arc::new(|| {
        Some(PlaybackMeters {
            vu_left: 0.5,
            vu_right: 0.25,
            loudness: LoudnessReading {
                momentary_lufs: Some(-14.0),
                ..LoudnessReading::default()
            },
        })
    });
    let _meters = MetersProgram::new(tokens, meters, Arc::new(|| false));
    Ok(())
}

#[test]
fn meters_comparison_treats_stable_nan_as_unchanged() {
    let nan_meters = PlaybackMeters {
        vu_left: f32::NAN,
        vu_right: 0.25,
        loudness: LoudnessReading {
            momentary_lufs: Some(f64::NAN),
            short_term_lufs: None,
            integrated_lufs: Some(-14.0),
            true_peak_dbtp: Some(f64::NAN),
        },
    };
    assert!(!meters_changed(Some(nan_meters), Some(nan_meters)));
    assert!(meters_changed(
        Some(nan_meters),
        Some(PlaybackMeters::default())
    ));
    assert!(!meters_changed(None, None));
    assert!(meters_changed(None, Some(nan_meters)));
}

#[test]
fn player_and_peaks_pipelines_compile_on_headless_device() -> Result<(), Box<dyn std::error::Error>>
{
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };
    let _player = PlayerPipeline::new(
        gpu.device(),
        gpu.queue(),
        wgpu::TextureFormat::Rgba8UnormSrgb,
    );
    let _player_non_srgb =
        PlayerPipeline::new(gpu.device(), gpu.queue(), wgpu::TextureFormat::Rgba8Unorm);
    let _peaks = crate::gpu_primitives::PeaksPipeline::new(
        gpu.device(),
        gpu.queue(),
        wgpu::TextureFormat::Rgba8UnormSrgb,
    );
    let _filmstrip = crate::gpu_primitives::FilmstripPipeline::<0>::new(
        gpu.device(),
        gpu.queue(),
        wgpu::TextureFormat::Rgba8UnormSrgb,
    );
    Ok(())
}

#[test]
fn player_holds_last_texture_while_waiting_and_clears_for_empty_or_new_session()
-> Result<(), Box<dyn std::error::Error>> {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let Ok(gpu) = GpuContext::new() else {
        return Ok(());
    };

    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut pipeline = PlayerPipeline::new(gpu.device(), gpu.queue(), format);
    let bounds = iced::Rectangle {
        x: 10.0,
        y: 20.0,
        width: 160.0,
        height: 90.0,
    };
    let viewport = Viewport::with_physical_size(iced::Size::new(160, 90), 1.0);
    let frame = detached_frame(&gpu, 2, 2, [7; 32], 0, 11);
    let show =
        PlayerPrimitive::from_state(PlayerFrameState::Frame(Arc::clone(&frame)), Color::BLACK)
            .with_session(7);
    show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_some());
    assert_eq!(pipeline.bind_group_count, 1);
    let key_after_first = pipeline.frame_key;
    drop(show);

    // Waiting keeps the bound GPU texture without rebuilding the bind group.
    let waiting =
        PlayerPrimitive::from_state(PlayerFrameState::Waiting, Color::BLACK).with_session(7);
    for _ in 0..4 {
        waiting.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
        assert_eq!(pipeline.frame_key, key_after_first);
    }
    assert_eq!(pipeline.bind_group_count, 1);

    let rerendered = Arc::new(PreviewFrame {
        image: frame.image.clone(),
        ..(*frame).clone()
    });
    let show_again = PlayerPrimitive::from_state(PlayerFrameState::Frame(rerendered), Color::BLACK)
        .with_session(7);
    show_again.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert_eq!(pipeline.bind_group_count, 1);
    // A new frame object with the same root_node_hash keeps the cached bind group.
    let same_hash_next_frame = detached_frame(&gpu, 2, 2, [7; 32], 1, 12);
    let same_hash_show =
        PlayerPrimitive::from_state(PlayerFrameState::Frame(same_hash_next_frame), Color::BLACK)
            .with_session(7);
    same_hash_show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert_eq!(pipeline.bind_group_count, 1);

    // Explicit clear (empty project) drops the bind group/lease; waiting stays cleared.
    let clear = PlayerPrimitive::from_state(PlayerFrameState::Clear, Color::BLACK).with_session(7);
    clear.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_none());
    assert!(pipeline.bind_group.is_none());
    assert!(pipeline.current_lease.is_none());
    waiting.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_none());

    // A session switch (project replacement) never shows the previous project's texture,
    // even if the frame hash/points match.
    show_again.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_some());
    let waiting_new =
        PlayerPrimitive::from_state(PlayerFrameState::Waiting, Color::BLACK).with_session(8);
    waiting_new.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_none());
    let new_session_show =
        PlayerPrimitive::from_state(PlayerFrameState::Frame(Arc::clone(&frame)), Color::BLACK)
            .with_session(8);
    new_session_show.prepare(&mut pipeline, gpu.device(), gpu.queue(), &bounds, &viewport);
    assert!(pipeline.frame_key.is_some());
    assert_eq!(pipeline.bind_group_count, 3);
    Ok(())
}

#[test]
fn player_program_requests_redraw_only_while_playing_or_waiting()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::widget::shader;
    let state = Arc::new(|_playhead: kerframe_core::TimeUs| PlayerFrameState::Clear);
    let playhead: Arc<dyn Fn() -> kerframe_core::TimeUs + Send + Sync> = Arc::new(|| 0);
    let playing = Arc::new(AtomicBool::new(false));
    let waiting = Arc::new(AtomicBool::new(false));
    let playing_flag = Arc::clone(&playing);
    let waiting_flag = Arc::clone(&waiting);
    let program = PlayerProgram::live_state(
        state,
        playhead,
        Arc::new(move || playing_flag.load(Ordering::Acquire)),
        Arc::new(move || waiting_flag.load(Ordering::Acquire)),
        1,
        Color::BLACK,
    );
    let mut widget_state = ();
    let bounds = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 50.0,
    };
    let event = iced::Event::Window(iced::window::Event::RedrawRequested(
        iced::time::Instant::now(),
    ));
    let paused_update = <PlayerProgram as shader::Program<()>>::update(
        &program,
        &mut widget_state,
        &event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert!(
        paused_update.is_none(),
        "paused, up-to-date player must not request redraws (0 FPS idle)"
    );
    waiting.store(true, Ordering::Release);
    let waiting_update = <PlayerProgram as shader::Program<()>>::update(
        &program,
        &mut widget_state,
        &event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert!(
        waiting_update.is_some(),
        "a pending paused frame keeps redraws scheduled until ready"
    );
    waiting.store(false, Ordering::Release);
    playing.store(true, Ordering::Release);
    let playing_update = <PlayerProgram as shader::Program<()>>::update(
        &program,
        &mut widget_state,
        &event,
        bounds,
        iced::mouse::Cursor::Unavailable,
    );
    assert!(
        playing_update.is_some(),
        "playback schedules the next redraw on RedrawRequested"
    );
    Ok(())
}

struct MetersHarness {
    program: MetersProgram,
    state: MetersState,
    bounds: iced::Rectangle,
    redraw: canvas::Event,
    playing: Arc<AtomicBool>,
    values: Arc<Mutex<Option<PlaybackMeters>>>,
}

impl MetersHarness {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let tokens = registry.resolve(
            kerframe_design::theme::DEFAULT_THEME_ID,
            &ThemeOverrides::default(),
        )?;
        let playing = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&playing);
        let values = Arc::new(Mutex::new(Some(PlaybackMeters {
            vu_left: 0.5,
            vu_right: 0.25,
            loudness: LoudnessReading {
                momentary_lufs: Some(-8.0),
                short_term_lufs: Some(-10.0),
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(-0.5),
            },
        })));
        let source = Arc::clone(&values);
        let program = MetersProgram::new(
            tokens,
            Arc::new(move || *source.lock().unwrap_or_else(PoisonError::into_inner)),
            Arc::new(move || flag.load(Ordering::Acquire)),
        );
        let bounds = iced::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 105.0,
        };
        let redraw = canvas::Event::Window(iced::window::Event::RedrawRequested(
            iced::time::Instant::now(),
        ));
        Ok(Self {
            program,
            state: MetersState::default(),
            bounds,
            redraw,
            playing,
            values,
        })
    }

    fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    fn set_values(&self, vu_left: f32, vu_right: f32) {
        *self.values.lock().unwrap_or_else(PoisonError::into_inner) = Some(PlaybackMeters {
            vu_left,
            vu_right,
            loudness: LoudnessReading {
                momentary_lufs: Some(-8.0),
                short_term_lufs: Some(-10.0),
                integrated_lufs: Some(-14.0),
                true_peak_dbtp: Some(-0.5),
            },
        });
    }

    fn update(
        &mut self,
        event: &canvas::Event,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<()>> {
        <MetersProgram as canvas::Program<()>>::update(
            &self.program,
            &mut self.state,
            event,
            self.bounds,
            cursor,
        )
    }

    fn update_redraw(&mut self) -> Option<canvas::Action<()>> {
        let redraw = self.redraw.clone();
        self.update(&redraw, iced::mouse::Cursor::Unavailable)
    }

    fn visible(&self) -> PlaybackMeters {
        visible_meters(self.state.last, self.playing.load(Ordering::Acquire))
    }

    fn interaction(&self, cursor: iced::mouse::Cursor) -> iced::mouse::Interaction {
        <MetersProgram as canvas::Program<()>>::mouse_interaction(
            &self.program,
            &self.state,
            self.bounds,
            cursor,
        )
    }
}

#[test]
fn meters_canvas_pauses_without_redraw_and_hides_unstable_levels()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = MetersHarness::new()?;
    assert!(harness.update_redraw().is_none());
    let visible = harness.visible();
    assert_eq!(visible.vu_left, 0.0);
    assert_eq!(visible.vu_right, 0.0);
    assert_eq!(visible.loudness.momentary_lufs, None);
    assert_eq!(visible.loudness.short_term_lufs, None);
    assert_eq!(visible.loudness.integrated_lufs, Some(-14.0));
    Ok(())
}

#[test]
fn meters_canvas_redraws_and_latches_clipping_during_playback()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = MetersHarness::new()?;
    harness.set_playing(true);
    harness.set_values(2.0, 0.25);
    assert!(harness.update_redraw().is_some());
    assert!(harness.state.clipped_left);
    assert!(!harness.state.clipped_right);
    let visible = harness.visible();
    assert_eq!(visible.vu_left, 2.0);
    assert_eq!(visible.loudness.momentary_lufs, Some(-8.0));
    assert_eq!(visible.loudness.short_term_lufs, Some(-10.0));
    assert_eq!(visible.loudness.integrated_lufs, Some(-14.0));
    Ok(())
}

#[test]
fn meters_canvas_stops_after_one_final_redraw() -> Result<(), Box<dyn std::error::Error>> {
    let mut harness = MetersHarness::new()?;
    harness.set_playing(true);
    harness.set_values(2.0, 0.25);
    assert!(harness.update_redraw().is_some());
    harness.set_playing(false);
    assert!(harness.update_redraw().is_some());
    assert!(
        harness.state.clipped_left,
        "clip latch survives pause/EndOfInput"
    );
    assert!(
        harness.update_redraw().is_none(),
        "paused meters must not keep scheduling redraws"
    );
    let paused_visible = harness.visible();
    assert_eq!(paused_visible.vu_left, 0.0);
    assert_eq!(paused_visible.vu_right, 0.0);
    assert_eq!(paused_visible.loudness.momentary_lufs, None);
    assert_eq!(paused_visible.loudness.short_term_lufs, None);
    assert_eq!(paused_visible.loudness.integrated_lufs, Some(-14.0));
    Ok(())
}

#[test]
fn meters_canvas_click_clears_clip_latches() -> Result<(), Box<dyn std::error::Error>> {
    let mut harness = MetersHarness::new()?;
    harness.set_playing(true);
    harness.set_values(2.0, 0.25);
    assert!(harness.update_redraw().is_some());
    harness.set_playing(false);
    assert!(harness.update_redraw().is_some());

    let layout = harness.program.layout(harness.bounds, &harness.state);
    let left_led = iced::Point::new(layout.left_bar_x + 1.0, layout.top + 1.0);
    let right_led = iced::Point::new(layout.right_bar_x + 1.0, layout.top + 1.0);
    assert_eq!(
        harness.interaction(iced::mouse::Cursor::Available(left_led)),
        iced::mouse::Interaction::Pointer
    );
    assert_eq!(
        harness.interaction(iced::mouse::Cursor::Available(right_led)),
        iced::mouse::Interaction::Pointer
    );
    assert_eq!(
        harness.interaction(iced::mouse::Cursor::Available(iced::Point::new(
            layout.left_bar_x + 1.0,
            layout.bars_top + 4.0,
        ))),
        iced::mouse::Interaction::None
    );
    assert_eq!(
        harness.interaction(iced::mouse::Cursor::Unavailable),
        iced::mouse::Interaction::None
    );

    let click = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    assert!(
        harness
            .update(&click, iced::mouse::Cursor::Available(left_led))
            .is_some()
    );
    assert!(!harness.state.clipped_left);
    assert!(!harness.state.clipped_right);
    assert!(harness.update_redraw().is_none());
    assert!(
        !harness.state.clipped_left,
        "old peak must not re-latch after reset while paused"
    );
    assert_eq!(harness.visible().loudness.integrated_lufs, Some(-14.0));
    Ok(())
}

#[test]
fn meters_canvas_latches_fresh_peak_after_reset_during_playback()
-> Result<(), Box<dyn std::error::Error>> {
    let mut harness = MetersHarness::new()?;
    harness.set_playing(true);
    harness.set_values(2.0, 0.25);
    assert!(harness.update_redraw().is_some());
    harness.set_playing(false);
    assert!(harness.update_redraw().is_some());
    let layout = harness.program.layout(harness.bounds, &harness.state);
    let left_led = iced::Point::new(layout.left_bar_x + 1.0, layout.top + 1.0);
    let click = canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
    assert!(
        harness
            .update(&click, iced::mouse::Cursor::Available(left_led))
            .is_some()
    );
    harness.set_playing(true);
    assert!(harness.update_redraw().is_some());
    assert!(harness.state.clipped_left);
    Ok(())
}
#[test]
fn compact_meter_layout_keeps_tick_divisions_at_small_heights()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{MetersProgram, MetersState};
    use kerframe_design::theme::{ThemeOverrides, ThemeRegistry};
    let registry = ThemeRegistry::builtin();
    for (height, scale, expect_compact) in [
        (105.0_f32, 1.0_f32, true),
        (147.0, 1.5, true),
        (240.0, 1.0, false),
    ] {
        let mut tokens = registry.resolve(
            kerframe_design::theme::DEFAULT_THEME_ID,
            &ThemeOverrides::default(),
        )?;
        tokens.ui_scale = scale;
        let program = MetersProgram::new(tokens, Arc::new(|| None), Arc::new(|| false));
        let state = MetersState::default();
        let layout = program.layout(
            iced::Rectangle::with_size(iced::Size::new(110.0 * scale, height)),
            &state,
        );
        assert_eq!(
            layout.compact, expect_compact,
            "height={height} scale={scale}"
        );
        assert!(
            layout.bar_height >= 24.0 * scale,
            "height={height} scale={scale} bar_height={}",
            layout.bar_height
        );
        let label_spacing = if layout.compact {
            12.0 * scale
        } else {
            14.0 * scale
        };
        let mut last_tick_y: Option<f32> = None;
        let mut ticks = 0;
        for db in [0.0_f32, -6.0, -12.0, -24.0, -48.0] {
            let y = layout.bars_top + layout.bar_height * ((-db) / 60.0);
            if last_tick_y.is_some_and(|previous| y - previous < label_spacing) {
                continue;
            }
            last_tick_y = Some(y);
            ticks += 1;
        }
        assert!(
            ticks >= 3,
            "height={height} scale={scale} ticks={ticks} bar_height={}",
            layout.bar_height
        );
    }
    Ok(())
}

fn render_player_midpoint(
    source_pixels: [u8; 8],
    background: Color,
    target_format: wgpu::TextureFormat,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let gpu = GpuContext::new()?;
    let device = gpu.device();
    let queue = gpu.queue();
    let source = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("player-color-source"),
        size: wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        source.as_image_copy(),
        &source_pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
    let frame = Arc::new(PreviewFrame {
        pts_us: 0,
        root_node_hash: [3; 32],
        slot: 0,
        image: GpuPreviewImage::new_detached(source_view, 2, 1, 0, 1),
    });
    let primitive =
        PlayerPrimitive::from_state(PlayerFrameState::Frame(frame), background).with_session(3);
    render_primitive_pixel(&gpu, &primitive, target_format)
}

fn render_primitive_pixel<P: Primitive>(
    gpu: &GpuContext,
    primitive: &P,
    target_format: wgpu::TextureFormat,
) -> Result<[u8; 4], Box<dyn std::error::Error>> {
    use iced::widget::shader::{Pipeline, Viewport};
    let device = gpu.device();
    let queue = gpu.queue();
    let mut pipeline = P::Pipeline::new(device, queue, target_format);
    let bounds = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let viewport = Viewport::with_physical_size(iced::Size::new(1, 1), 1.0);
    primitive.prepare(&mut pipeline, device, queue, &bounds, &viewport);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ui-color-target"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: target_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("ui-color-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ui-color-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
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
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ui-color-readback"),
        size: 256,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(1),
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit(Some(encoder.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(10))??;
    let mapped = buffer.slice(..).get_mapped_range();
    let mut pixels = [mapped[0], mapped[1], mapped[2], mapped[3]];
    if matches!(
        target_format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        pixels.swap(0, 2);
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}

#[test]
fn player_filters_bilinear_midpoint_in_linear_premultiplied_space()
-> Result<(), Box<dyn std::error::Error>> {
    // Black opaque + white opaque at 0.5: linear filtering yields 0.5 linear white, whose
    // sRGB target code is ~188 (not the ~128 from filtering encoded values).
    let black_white = render_player_midpoint(
        [0, 0, 0, 255, 255, 255, 255, 255],
        Color::TRANSPARENT,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    )?;
    let expected = (kerframe_render::color::linear_to_srgb(0.5) * 255.0).round() as i32;
    assert!(
        (i32::from(black_white[0]) - expected).abs() <= 1,
        "black/white 0.5 midpoint expected ~{expected}, got {black_white:?}"
    );
    assert!(
        black_white[0] >= 185,
        "double gamma/halo regression: {black_white:?}"
    );
    assert_eq!(black_white[3], 255);

    // White opaque + transparent black edge: stored premultiplied sRGB is decoded and
    // filtered linearly to premultiplied white*0.5 with alpha 0.5 (no dark halo).
    let edge = render_player_midpoint(
        [255, 255, 255, 255, 0, 0, 0, 0],
        Color::TRANSPARENT,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    )?;
    assert!(
        (i32::from(edge[0]) - expected).abs() <= 1,
        "white/transparent midpoint expected ~{expected}, got {edge:?}"
    );
    assert!(
        edge[0] >= 185,
        "dark halo from straight/sRGB filtering: {edge:?}"
    );
    assert!(
        (i32::from(edge[3]) - 128).abs() <= 1,
        "premultiplied alpha midpoint expected ~128, got {edge:?}"
    );
    Ok(())
}

#[test]
fn player_non_srgb_target_branch_encodes_once_without_double_gamma()
-> Result<(), Box<dyn std::error::Error>> {
    let black_white = render_player_midpoint(
        [0, 0, 0, 255, 255, 255, 255, 255],
        Color::TRANSPARENT,
        wgpu::TextureFormat::Rgba8Unorm,
    )?;
    let expected = (kerframe_render::color::linear_to_srgb(0.5) * 255.0).round() as i32;
    assert!(
        (i32::from(black_white[0]) - expected).abs() <= 1,
        "non-sRGB target black/white midpoint expected ~{expected}, got {black_white:?}"
    );
    let edge = render_player_midpoint(
        [255, 255, 255, 255, 0, 0, 0, 0],
        Color::TRANSPARENT,
        wgpu::TextureFormat::Rgba8Unorm,
    )?;
    assert!(
        (i32::from(edge[0]) - expected).abs() <= 1,
        "non-sRGB target white/transparent midpoint expected ~{expected}, got {edge:?}"
    );
    assert!((i32::from(edge[3]) - 128).abs() <= 1);
    Ok(())
}

fn assert_pixel(actual: [u8; 4], expected: [u8; 4], format: wgpu::TextureFormat) {
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(&x, y)| x.abs_diff(y) <= 1),
        "{format:?}: expected {expected:?}, got {actual:?}"
    );
}

#[test]
fn player_blends_over_light_theme_before_encoding() -> Result<(), Box<dyn std::error::Error>> {
    use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
    let background = Color::from_rgb8(242, 188, 128);
    let mut expected = background.into_rgba8();
    for (code, front) in expected[..3].iter_mut().zip([188_u8, 128, 64]) {
        let foreground = srgb_to_linear(f32::from(front) / 255.0);
        let behind = srgb_to_linear(f32::from(*code) / 255.0);
        *code = (linear_to_srgb((foreground + behind) * 0.5) * 255.0).round() as u8;
    }
    for format in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let edge = render_player_midpoint([188, 128, 64, 255, 0, 0, 0, 0], background, format)?;
        assert_pixel(edge, expected, format);
        let transparent = render_player_midpoint([0; 8], background, format)?;
        assert_pixel(transparent, background.into_rgba8(), format);
    }
    Ok(())
}

#[test]
fn player_partial_alpha_background_premultiplies_once_on_srgb_and_unorm_targets()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_render::color::{linear_to_srgb, srgb_to_linear};
    let alpha = 0.5_f32;
    let background = Color::from_rgba8(200, 100, 40, alpha);
    let background_linear = background.into_linear();
    let encode_byte = |linear: f32| (linear_to_srgb(linear.clamp(0.0, 1.0)) * 255.0).round() as u8;
    let encode_rgb = |rgb: [f32; 3], alpha: f32| {
        [
            encode_byte(rgb[0]),
            encode_byte(rgb[1]),
            encode_byte(rgb[2]),
            (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    };
    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        // Transparent frame: only the partially transparent background remains. The
        // background must be premultiplied exactly once (background.rgb * alpha), not
        // twice through Color::into_linear plus the shader's alpha multiply.
        let transparent = render_player_midpoint([0; 8], background, format)?;
        let expected_bg = encode_rgb(
            [
                background_linear[0] * alpha,
                background_linear[1] * alpha,
                background_linear[2] * alpha,
            ],
            alpha,
        );
        assert_pixel(transparent, expected_bg, format);
        let double_premultiplied = encode_rgb(
            [
                background_linear[0] * alpha * alpha,
                background_linear[1] * alpha * alpha,
                background_linear[2] * alpha * alpha,
            ],
            alpha,
        );
        assert!(
            transparent
                .iter()
                .zip(double_premultiplied)
                .any(|(actual, double)| actual.abs_diff(double) > 2),
            "{format:?}: background appears double-premultiplied: {transparent:?} vs {double_premultiplied:?}"
        );

        // Semi-transparent frame stored as sRGB-encoded premultiplied linear sample over
        // the same partial-alpha background.
        let source = [128_u8, 128, 128, 128];
        let mixed = render_player_midpoint(
            [
                source[0], source[1], source[2], source[3], source[0], source[1], source[2],
                source[3],
            ],
            background,
            format,
        )?;
        let sample_linear = srgb_to_linear(f32::from(source[0]) / 255.0);
        let sample_alpha = f32::from(source[3]) / 255.0;
        let background_premultiplied = [
            background_linear[0] * alpha,
            background_linear[1] * alpha,
            background_linear[2] * alpha,
        ];
        let expected_mixed = encode_rgb(
            [
                (sample_linear + background_premultiplied[0] * (1.0 - sample_alpha))
                    .clamp(0.0, 1.0),
                (sample_linear + background_premultiplied[1] * (1.0 - sample_alpha))
                    .clamp(0.0, 1.0),
                (sample_linear + background_premultiplied[2] * (1.0 - sample_alpha))
                    .clamp(0.0, 1.0),
            ],
            sample_alpha + alpha * (1.0 - sample_alpha),
        );
        assert_pixel(mixed, expected_mixed, format);
    }
    Ok(())
}

#[test]
fn timeline_midtones_match_on_srgb_and_unorm_targets() -> Result<(), Box<dyn std::error::Error>> {
    use crate::gpu_primitives::{
        ATLAS_TILE_BYTES, FilmstripAtlas, FilmstripInstance, FilmstripPrimitive,
        FilmstripTileUpdate, PeakInstance, PeaksPrimitive,
    };
    let _gpu_guard = crate::test_support::gpu_test_guard();
    let gpu = GpuContext::new()?;
    let color = Color::from_rgb8(64, 128, 192);
    let rgba = color.into_rgba8();
    let tile = FilmstripTileUpdate::new(0, 0, 1, rgba.repeat(ATLAS_TILE_BYTES / 4).into());
    let filmstrip = FilmstripPrimitive::new(
        vec![FilmstripInstance::new(
            -1.0,
            1.0,
            1.0,
            -1.0,
            [0.0, 0.0, 0.05, 0.04],
        )],
        Some(FilmstripAtlas::new(1, vec![tile])),
    );
    let peaks = PeaksPrimitive::new(vec![PeakInstance::new(-1.0, 1.0, 1.0, -1.0, color)]);
    for format in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        assert_pixel(
            render_primitive_pixel(&gpu, &filmstrip, format)?,
            rgba,
            format,
        );
        assert_pixel(render_primitive_pixel(&gpu, &peaks, format)?, rgba, format);
    }
    Ok(())
}

#[test]
fn ui_wgsl_shaders_parse_and_validate_with_naga() {
    for (name, source) in [
        ("player", super::PLAYER_WGSL),
        ("player_background", super::BACKGROUND_WGSL),
        ("peaks", crate::gpu_primitives::PEAKS_WGSL),
        ("filmstrip", crate::gpu_primitives::FILMSTRIP_WGSL),
    ] {
        let module = wgpu::naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{name} WGSL did not parse: {error:?}"));
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|error| panic!("{name} WGSL failed validation: {error:?}"));
    }
    // Both player fragment entry points are present in the standalone file.
    let module = wgpu::naga::front::wgsl::parse_str(super::PLAYER_WGSL)
        .unwrap_or_else(|error| panic!("player WGSL did not parse: {error:?}"));
    let entries: Vec<&str> = module
        .entry_points
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert!(entries.contains(&"fs_main"));
    assert!(entries.contains(&"fs_main_encode"));
    assert!(entries.contains(&"vs_main"));
}
