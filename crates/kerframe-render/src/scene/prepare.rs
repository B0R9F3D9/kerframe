//! CPU scene preparation: visible-layer collection, content resolution and layer assembly.

use std::time::{Duration, Instant};

use kerframe_core::{
    AssetKind, AssetStatus, BlendMode, Clip, Crop, EffectKind, PixelFormat, Project, Rational,
    SampledTransform, TimeUs, TrackKind,
};

use kerframe_core::frames::{FrameOffsets, FrameProvider, FrameRequest, VideoFrame};

use crate::color::linear_premultiplied;

use super::frame_key::LayerFrameKey;
use super::geometry::{
    LayerGeometry, compute_geometry_with_sar, displayed_source_dimensions,
    is_supported_input_format, rotation_quarters,
};
use super::occlusion::Rect;
use super::options::{
    LayerEffect, SampledColorGrade, SampledEffect, SampledMask, SceneRenderOptions,
};
use super::preview::{PreviewOverride, video_fade_factor_with_override};

/// Source content of a prepared layer.
pub enum LayerContent {
    /// Unsupported source color must abort delivery even when the decoder returns no pixels.
    UnsupportedConstantLuminance,
    /// A validated decoded frame rendered through the input path (Input Convert Pass, or a
    /// direct sRGB upload for fully opaque RGBA/BGRA).
    Frame(VideoFrame),
    /// Deterministic diagonal-stripe placeholder (MissingMedia, decode failure, text clip).
    Placeholder,
}

/// One layer ready for GPU draw: content, geometry, sampled layer parameters and blend mode.
pub struct PreparedLayer {
    /// Decoded frame or placeholder.
    pub content: LayerContent,
    /// Transform/crop affine geometry.
    pub geometry: LayerGeometry,
    /// Corner radius fraction of the cropped quad's minimum dimension (`0..=0.5`).
    pub corner_radius: f32,
    /// Border width fraction of the cropped quad's minimum dimension (`0..=0.5`).
    pub border_width: f32,
    /// Border color in linear-light premultiplied RGBA.
    pub border_color: [f32; 4],
    /// Layer opacity multiplier (`0..=1`).
    pub opacity: f32,
    /// Blend mode selecting the cached layer pipeline / Multiply path.
    pub blend_mode: BlendMode,
    /// Pixels in output space per logical local layer pixel: `transform.scale * output_scale`.
    /// Used by the layer shader to evaluate SDF anti-aliasing in output-pixel units.
    pub local_to_output_scale: f32,
    /// Counter-clockwise quarter turns (`0..=3`) mapping displayed crop UVs to coded-texture UVs.
    pub uv_rotation: u32,
    /// VRAM cache key for converted layer textures; `None` for placeholders (no input texture).
    pub cache_key: Option<LayerFrameKey>,
    pub effects: Vec<SampledEffect>,
    pub mask: Option<SampledMask>,
}

/// Result of CPU scene preparation: draw-ordered layers plus total provider decode time.
pub struct PreparedScene {
    /// Layers in draw order (bottom to top).
    pub layers: Vec<PreparedLayer>,
    /// Total wall time spent inside [`FrameProvider::frames`] calls.
    pub decode_time: Duration,
}

/// Prepares every visible layer of `project` at `time_us` in bottom-to-top draw order.
///
/// `output_w` / `output_h` are the target framebuffer dimensions used to derive the uniform
/// `output_scale`; geometry itself is always computed from `project.canvas` logical dimensions
/// so preview/`max_width` rounding never shifts contain-fit or normalized positions.
/// `max_texture_dimension_2d` is the active device limit: decoded frames larger than this are
/// rejected and degrade to the deterministic placeholder before any GPU texture is created.
///
/// Calls [`FrameProvider::frames`] synchronously for each online media clip and accumulates the
/// elapsed time in [`PreparedScene::decode_time`]. All decode/validation/limit failures degrade
/// to a placeholder instead of returning an error, guaranteeing deterministic output and no
/// panics.
pub fn prepare_scene(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
) -> PreparedScene {
    prepare_scene_with_override(
        project,
        time_us,
        provider,
        output_w,
        output_h,
        max_texture_dimension_2d,
        None,
    )
}

/// Prepares visible layers like [`prepare_scene`], optionally applying a transient
/// [`PreviewOverride`] (clip move/group placements, trim or video fade) without mutating the
/// project. Invalid placements are ignored and leave the base scene intact.
pub fn prepare_scene_with_override(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
    preview_override: Option<&PreviewOverride>,
) -> PreparedScene {
    prepare_scene_with_override_and_options(
        project,
        time_us,
        provider,
        output_w,
        output_h,
        max_texture_dimension_2d,
        preview_override,
        SceneRenderOptions::default(),
    )
}

fn cull_covered_layers(
    project: &Project,
    output: [u32; 2],
    visible: &mut Vec<VisibleLayer<'_>>,
    requests: &mut Vec<FrameRequest<'_>>,
) {
    if requests.len() < 2
        || project
            .timeline
            .tracks
            .iter()
            .any(|t| !t.transitions.is_empty())
    {
        return;
    }

    let mut covers = Vec::new();
    let mut keep = vec![true; visible.len()];
    let mut decode = vec![true; requests.len()];
    let mut request = requests.len();
    for (index, layer) in visible.iter().enumerate().rev() {
        if layer.source_time.is_none() {
            covers.clear();
            continue;
        }
        request -= 1;
        let clip = layer.clip;
        let params = clip.layer_params.sample(layer.local_time);
        if layer.sampled.blend_mode != BlendMode::Normal
            || clip.mask.is_some()
            || clip.effects.iter().any(|fx| fx.enabled)
            || params.corner_radius != 0.0
            || params.border_width != 0.0
        {
            covers.clear();
            continue;
        }
        let meta = &requests[request].asset.metadata;
        if meta.width == 0 || meta.height == 0 || layer.sampled.rotation != 0.0 {
            continue;
        }
        let (w, h) =
            displayed_source_dimensions(meta.width, meta.height, meta.rotation_deg, meta.sar);
        let Some(rect) = compute_geometry_with_sar(
            project.canvas.width as f32,
            project.canvas.height as f32,
            w,
            h,
            Rational::new(1, 1),
            &layer.sampled,
            &layer.crop,
        )
        .and_then(|quad| Rect::from_quad(quad, output)) else {
            continue;
        };

        if rect.covered_by(&covers) {
            keep[index] = false;
            decode[request] = false;
        } else if layer.opacity == 1.0
            && !meta.has_alpha
            && matches!(
                meta.pixel_format,
                PixelFormat::Nv12
                    | PixelFormat::Yuv420p
                    | PixelFormat::P010
                    | PixelFormat::Yuv420p10le
                    | PixelFormat::Gray
            )
        {
            covers.push(rect.opaque());
        }
    }

    let mut keep = keep.into_iter();
    visible.retain(|_| keep.next().unwrap_or(true));
    let mut decode = decode.into_iter();
    requests.retain(|_| decode.next().unwrap_or(true));
}

/// Prepares visible layers with both a transient preview override and scene render options
/// (preview-only `bypass_all_fx`). Export/MCP/still paths keep options at their defaults.
struct PlacementEntry<'a> {
    placement: &'a PreviewOverride,
    source: &'a Clip,
    trimmed: Option<std::sync::Arc<Clip>>,
}

struct VisibleLayer<'a> {
    clip: &'a Clip,
    local_time: TimeUs,
    sampled: SampledTransform,
    crop: Crop,
    opacity: f32,
    source_time: Option<TimeUs>,
}

fn collect_placements<'a>(
    project: &'a Project,
    preview_override: Option<&'a PreviewOverride>,
) -> Vec<PlacementEntry<'a>> {
    preview_override
        .into_iter()
        .flat_map(PreviewOverride::placements)
        .filter_map(|placement| {
            let (clip, _, _) = placement.resolve(project)?;
            let trimmed = placement
                .trim
                .and_then(|(edge, t)| project.preview_trim(&placement.clip_id, edge, t).ok());
            Some(PlacementEntry {
                placement,
                source: clip,
                trimmed,
            })
        })
        .collect()
}

fn collect_visible_layers<'a, 'b>(
    project: &'a Project,
    time_us: TimeUs,
    placements: &'b [PlacementEntry<'a>],
) -> (Vec<VisibleLayer<'b>>, Vec<FrameRequest<'a>>)
where
    'a: 'b,
{
    let mut visible = Vec::new();
    let mut requests = Vec::new();
    for track in &project.timeline.tracks {
        if track.hidden || track.kind == TrackKind::Audio {
            continue;
        }
        let first = track
            .clips
            .partition_point(|clip| clip.timeline_end() <= time_us);
        let original = track.clips[first..]
            .iter()
            .take_while(|clip| clip.timeline_start <= time_us)
            .filter(|clip| {
                !placements.iter().any(|entry| {
                    entry.source.id == clip.id && entry.source.timeline_start == clip.timeline_start
                })
            })
            .map(|clip| (clip.as_ref(), clip.timeline_start, None::<&PreviewOverride>));
        let inserted = placements
            .iter()
            .filter(|entry| entry.placement.target_track_id == track.id)
            .map(|entry| {
                (
                    entry.trimmed.as_deref().unwrap_or(entry.source),
                    entry.placement.timeline_start,
                    Some(entry.placement),
                )
            });
        let mut active_slot: u8 = 0;
        for (clip, timeline_start, placement_override) in original.chain(inserted) {
            if !clip.enabled {
                continue;
            }
            let timeline_end = timeline_start.saturating_add(clip.duration);
            if time_us < timeline_start || time_us >= timeline_end {
                continue;
            }
            let lane_slot = active_slot;
            active_slot = active_slot.saturating_add(1);
            let local_time = time_us.saturating_sub(timeline_start);
            let mut sampled = clip.transform.sample(local_time);
            let mut crop = clip.crop;
            if let Some(placement) = placement_override {
                if let Some(position) = placement.position {
                    sampled.position = position;
                }
                if let Some(scale) = placement.scale {
                    sampled.scale = scale;
                }
                if let Some(rotation) = placement.rotation {
                    sampled.rotation = rotation;
                }
                if let Some(override_crop) = placement.crop {
                    crop = override_crop;
                }
                if let Some(fit) = placement.fit {
                    sampled.fit = fit;
                }
            }
            let fade = video_fade_factor_with_override(
                clip,
                local_time,
                placement_override.and_then(|placement| placement.video_fade),
            );
            let opacity = (sampled.opacity.clamp(0.0, 1.0) * fade).clamp(0.0, 1.0);
            if opacity <= 0.0 || !opacity.is_finite() {
                continue;
            }
            let source_time = clip
                .asset_id()
                .and_then(|id| project.assets.get(id))
                .filter(|asset| asset.status == AssetStatus::Online)
                .and_then(|asset| {
                    let time = if asset.kind == AssetKind::Image {
                        0
                    } else {
                        clip.source_time_at(local_time)?
                    };
                    requests
                        .push(FrameRequest::new(asset, time).in_lane_slot(&track.id, lane_slot));
                    Some(time)
                });
            visible.push(VisibleLayer {
                clip,
                local_time,
                sampled,
                crop,
                opacity,
                source_time,
            });
        }
    }
    (visible, requests)
}

/// Prepares visible layers with both a transient preview override and scene render options
/// (preview-only `bypass_all_fx`). Export/MCP/still paths keep options at their defaults.
pub fn prepare_scene_with_override_and_options(
    project: &Project,
    time_us: TimeUs,
    provider: &mut dyn FrameProvider,
    output_w: u32,
    output_h: u32,
    max_texture_dimension_2d: u32,
    preview_override: Option<&PreviewOverride>,
    options: SceneRenderOptions,
) -> PreparedScene {
    let placements = collect_placements(project, preview_override);
    let (mut visible, mut requests) = collect_visible_layers(project, time_us, &placements);
    cull_covered_layers(project, [output_w, output_h], &mut visible, &mut requests);
    let logical_w = if project.canvas.width > 0 {
        project.canvas.width
    } else {
        output_w.max(1)
    };
    let logical_h = if project.canvas.height > 0 {
        project.canvas.height
    } else {
        output_h.max(1)
    };
    let scale_x = output_w.max(1) as f32 / logical_w as f32;
    let scale_y = output_h.max(1) as f32 / logical_h as f32;
    let output_scale = (scale_x * scale_y).sqrt();
    let canvas_wf = logical_w as f32;
    let canvas_hf = logical_h as f32;

    let (decode_time, frames) = if requests.is_empty() {
        (Duration::ZERO, Vec::new())
    } else {
        let started = Instant::now();
        let frames = provider.frames_batch(&requests);
        (started.elapsed(), frames)
    };
    let mut results = frames.into_iter();
    let mut layers = Vec::new();
    for layer in visible {
        let sampled_layer = layer.clip.layer_params.sample(layer.local_time);
        let decoded = layer.source_time.and_then(|time| {
            results.next().map(|set| {
                (
                    time,
                    set.and_then(|set| set.into_current(FrameOffsets::current())),
                )
            })
        });
        let (content, source_w, source_h, sar, uv_rotation, cache_key) = resolve_content(
            project,
            layer.clip,
            decoded,
            canvas_wf,
            canvas_hf,
            max_texture_dimension_2d,
        );
        let effects = if options.bypass_all_fx || matches!(content, LayerContent::Placeholder) {
            Vec::new()
        } else {
            sample_effects(layer.clip, layer.local_time)
        };
        let Some(geometry) = compute_geometry_with_sar(
            canvas_wf,
            canvas_hf,
            source_w,
            source_h,
            sar,
            &layer.sampled,
            &layer.crop,
        ) else {
            continue;
        };
        let local_to_output_scale = layer.sampled.scale * output_scale;
        if !local_to_output_scale.is_finite() || local_to_output_scale <= 0.0 {
            continue;
        }
        layers.push(PreparedLayer {
            content,
            geometry,
            corner_radius: sampled_layer.corner_radius.clamp(0.0, 0.5),
            border_width: sampled_layer.border_width.clamp(0.0, 0.5),
            border_color: linear_premultiplied(sampled_layer.border_color),
            opacity: layer.opacity,
            blend_mode: layer.sampled.blend_mode,
            local_to_output_scale,
            uv_rotation,
            cache_key,
            effects,
            mask: layer
                .clip
                .mask
                .as_ref()
                .map(|m| SampledMask::sample(m, layer.local_time, true)),
        });
    }

    PreparedScene {
        layers,
        decode_time,
    }
}

fn sample_effects(clip: &Clip, local_time: TimeUs) -> Vec<SampledEffect> {
    clip.effects
        .iter()
        .filter(|effect| effect.enabled)
        .filter_map(|effect| {
            let kind = match &effect.kind {
                EffectKind::Vignette {
                    amount,
                    midpoint,
                    feather,
                } => LayerEffect::Vignette {
                    amount: amount.sample(local_time).clamp(0., 1.),
                    midpoint: midpoint.sample(local_time).clamp(0., 2.),
                    feather: feather.sample(local_time).clamp(0., 2.),
                },
                EffectKind::ColorGrade {
                    exposure,
                    contrast,
                    saturation,
                    temperature,
                    tint,
                    lift,
                    gamma,
                    gain,
                    ..
                } => LayerEffect::Grade(SampledColorGrade {
                    exposure: exposure.sample(local_time),
                    contrast: contrast.sample(local_time),
                    saturation: saturation.sample(local_time),
                    temperature: temperature.sample(local_time),
                    tint: tint.sample(local_time),
                    lift: lift.sample(local_time),
                    gamma: gamma.sample(local_time),
                    gain: gain.sample(local_time),
                }),
                EffectKind::ChromaKey {
                    key_color,
                    similarity,
                    smoothness,
                    spill,
                } => LayerEffect::ChromaKey {
                    color: [key_color.r, key_color.g, key_color.b],
                    similarity: similarity.sample(local_time).clamp(0.0, 1.0),
                    smoothness: smoothness.sample(local_time).clamp(0.0, 1.0),
                    spill: spill.sample(local_time).clamp(0.0, 1.0),
                },
                _ => return None,
            };
            Some(SampledEffect {
                kind,
                mask: effect.mask.as_ref().map(|m| {
                    SampledMask::sample(m, local_time, matches!(kind, LayerEffect::Vignette { .. }))
                }),
            })
        })
        .collect()
}

fn placeholder_layer(
    source_w: f32,
    source_h: f32,
    uv_rotation: u32,
) -> (LayerContent, f32, f32, Rational, u32, Option<LayerFrameKey>) {
    (
        LayerContent::Placeholder,
        source_w,
        source_h,
        Rational::new(1, 1),
        uv_rotation,
        None,
    )
}

fn resolve_content(
    project: &Project,
    clip: &Clip,
    decoded: Option<(
        TimeUs,
        Result<VideoFrame, kerframe_core::frames::FrameError>,
    )>,
    canvas_w: f32,
    canvas_h: f32,
    max_texture_dimension_2d: u32,
) -> (LayerContent, f32, f32, Rational, u32, Option<LayerFrameKey>) {
    let sar_default = Rational::new(1, 1);
    let Some(asset_id) = clip.asset_id() else {
        // Text clips are rasterized in a later phase; Phase 1 draws the deterministic placeholder.
        return (
            LayerContent::Placeholder,
            canvas_w,
            canvas_h,
            sar_default,
            0,
            None,
        );
    };
    let Some(asset) = project.assets.get(asset_id) else {
        return (
            LayerContent::Placeholder,
            canvas_w,
            canvas_h,
            sar_default,
            0,
            None,
        );
    };
    // SAR is baked into the upright displayed dimensions here (including the swapped axis for
    // 90/270° display rotation), so geometry receives already-aspect-correct source dimensions.
    let sar_unit = Rational::new(1, 1);
    let asset_sar = asset.metadata.sar;
    let quarters = rotation_quarters(asset.metadata.rotation_deg);
    let meta_dims = (asset.metadata.width, asset.metadata.height);
    let has_meta_dims = meta_dims.0 > 0 && meta_dims.1 > 0;
    let fallback_dims = if has_meta_dims {
        displayed_source_dimensions(
            meta_dims.0,
            meta_dims.1,
            asset.metadata.rotation_deg,
            asset_sar,
        )
    } else {
        (canvas_w, canvas_h)
    };

    let Some((source_time, decoded)) = decoded else {
        return placeholder_layer(fallback_dims.0, fallback_dims.1, quarters);
    };

    match decoded {
        Ok(frame) if frame_is_usable(&frame, max_texture_dimension_2d) => {
            let dims = if has_meta_dims {
                fallback_dims
            } else {
                displayed_source_dimensions(
                    frame.meta.width,
                    frame.meta.height,
                    asset.metadata.rotation_deg,
                    asset_sar,
                )
            };
            let cache_key = Some(LayerFrameKey::new(asset.id.clone(), source_time, &frame));
            (
                LayerContent::Frame(frame),
                dims.0,
                dims.1,
                sar_unit,
                quarters,
                cache_key,
            )
        }
        Ok(frame) => {
            tracing::debug!(
                asset = %asset.id,
                format = %frame.meta.format,
                width = frame.meta.width,
                height = frame.meta.height,
                max_texture_dimension_2d,
                "frame rejected by renderer; drawing MissingMedia placeholder"
            );
            placeholder_layer(fallback_dims.0, fallback_dims.1, quarters)
        }
        Err(kerframe_core::frames::FrameError::UnsupportedConstantLuminance) => (
            LayerContent::UnsupportedConstantLuminance,
            fallback_dims.0,
            fallback_dims.1,
            sar_unit,
            quarters,
            None,
        ),
        Err(error) => {
            tracing::debug!(
                asset = %asset.id,
                error = %error,
                "frame provider failed; drawing MissingMedia placeholder"
            );
            placeholder_layer(fallback_dims.0, fallback_dims.1, quarters)
        }
    }
}

fn frame_is_usable(frame: &VideoFrame, max_texture_dimension_2d: u32) -> bool {
    frame.meta.width > 0
        && frame.meta.height > 0
        && frame.meta.width <= max_texture_dimension_2d
        && frame.meta.height <= max_texture_dimension_2d
        && frame.cpu_planes().is_some()
        && is_supported_input_format(&frame.meta.format)
        && frame.validate_layout().is_ok()
}
