use std::sync::Arc;

use kerframe_core::{ProjectSnapshot, TimeUs, TrackKind};
use kerframe_session::media::{PeaksLevel, select_peaks_level_for_span};

use crate::gpu_primitives::{
    FilmstripInstance, FilmstripPrimitive, PeakInstance, PeaksPrimitive, encode_filmstrip_slots,
    encode_peak_bars_i16_with_style,
};
use crate::panes::timeline::geometry::TimelineGeometry;
use kerframe_design::theme::ThemeTokens;

use super::visibility::{VisibleClip, filmstrip_slot_plans, visible_timeline_clips};
use super::{
    AssetMediaState, GpuFrameKey, MAX_FILMSTRIP_SLOTS_TOTAL, MAX_TOTAL_PEAK_BARS, PeaksLevelKey,
    TIMELINE_PEAK_STEP_MS, ThumbResolution, TileKey, TimelineGpuFrame, TimelineMediaState,
    TimelineViewport,
};
use kerframe_session::timeline_media::{clip_source_range, resolve_keyframe_pts};

fn select_cached_peak_level(
    asset_state: &AssetMediaState,
    key: PeaksLevelKey,
    source_start_us: TimeUs,
    source_end_us: TimeUs,
) -> Option<Arc<PeaksLevel>> {
    if let Some(level) = asset_state.peaks.get(&key) {
        return Some(Arc::clone(level));
    }
    let step_us = i64::from(key.step_ms).saturating_mul(1_000);
    if step_us <= 0 {
        return None;
    }
    let mut best: Option<(u32, u32, u16, Arc<PeaksLevel>)> = None;
    for (candidate_key, level) in &asset_state.peaks {
        if candidate_key.stream_index != key.stream_index || candidate_key.step_ms != key.step_ms {
            continue;
        }
        let shift = u32::from(level.level.min(30));
        let block_span = step_us.saturating_mul(1i64 << shift);
        if block_span <= 0 {
            continue;
        }
        let first = source_start_us.max(0) / block_span;
        let last = source_end_us.max(0).saturating_add(block_span - 1) / block_span;
        if last.saturating_sub(first) > 8192 {
            continue;
        }
        let distance = u32::from(level.level.abs_diff(key.desired_level));
        let coarse_penalty = u32::from(level.level < key.desired_level);
        let replace = best
            .as_ref()
            .is_none_or(|(best_distance, best_penalty, best_level, _)| {
                (distance, coarse_penalty, level.level)
                    < (*best_distance, *best_penalty, *best_level)
            });
        if replace {
            best = Some((distance, coarse_penalty, level.level, Arc::clone(level)));
        }
    }
    best.map(|(_, _, _, level)| level)
}

impl TimelineMediaState {
    pub(crate) fn build_gpu_frame(
        &mut self,
        snapshot: &ProjectSnapshot,
        tokens: &ThemeTokens,
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
        show_thumbnails: bool,
    ) -> Arc<TimelineGpuFrame> {
        self.prune_acked_tile_updates();
        let key = GpuFrameKey {
            session: self.session,
            snapshot_identity: snapshot.identity(),
            revision: snapshot.revision(),
            viewport_start_us: viewport.start_us,
            viewport_end_us: viewport.end_us,
            width_bits: canvas_width.to_bits(),
            height_bits: canvas_height.to_bits(),
            track_layout_hash: viewport.track_heights.cache_key(),
            base_track_height_bits: viewport.track_height.to_bits(),
            ruler_height_bits: viewport.ruler_height.to_bits(),
            ui_scale_bits: tokens.ui_scale.to_bits(),
            border_width_bits: tokens.metrics.border_width.to_bits(),
            warning_rgba: [
                tokens.ui.warning.r,
                tokens.ui.warning.g,
                tokens.ui.warning.b,
                tokens.ui.warning.a,
            ],
            waveform_rgba: [
                tokens.nle.waveform_fill.r,
                tokens.nle.waveform_fill.g,
                tokens.nle.waveform_fill.b,
                tokens.nle.waveform_fill.a,
            ],
            waveform_style: self.waveform_style,
            media_generation: self.media_generation,
        };
        if let Some((cached_key, frame)) = &self.gpu_frame
            && *cached_key == key
        {
            return Arc::clone(frame);
        }
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let visible = visible_timeline_clips(
            snapshot.project(),
            viewport,
            &geometry,
            canvas_height,
            tokens.ui_scale,
            tokens.metrics.border_width,
        );

        let bars = self.build_peak_bars(&visible, viewport, canvas_width, canvas_height, tokens);
        let filmstrip_instances = if show_thumbnails {
            self.build_filmstrip_instances(
                &visible,
                viewport,
                canvas_width,
                canvas_height,
                tokens.ui_scale,
            )
        } else {
            Vec::new()
        };
        let peaks = if bars.is_empty() {
            None
        } else {
            Some(PeaksPrimitive::new_with_style(bars, self.waveform_style))
        };
        let filmstrip = if filmstrip_instances.is_empty() {
            None
        } else {
            Some(FilmstripPrimitive::new(
                filmstrip_instances,
                Some(self.atlas_snapshot.clone()),
            ))
        };
        let frame = Arc::new(TimelineGpuFrame { peaks, filmstrip });
        self.gpu_frame = Some((key, Arc::clone(&frame)));
        frame
    }

    pub(crate) fn build_peak_bars(
        &self,
        visible: &[VisibleClip<'_>],
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
        tokens: &ThemeTokens,
    ) -> Vec<PeakInstance> {
        let waveform_color = tokens.nle.waveform_fill.to_iced();
        let mut bars = Vec::new();
        for item in visible {
            let Some(asset_id) = item.clip.asset_id() else {
                continue;
            };
            if item.clip.is_text() {
                continue;
            }
            let Some(asset_state) = self.states.get(asset_id) else {
                continue;
            };
            if asset_state.fingerprint.is_none() || item.track_kind != TrackKind::Audio {
                continue;
            }
            if bars.len() >= MAX_TOTAL_PEAK_BARS {
                continue;
            }
            let Some((source_start, source_end)) = clip_source_range(
                item.clip,
                item.clip_visible_start_us,
                item.clip_visible_end_us,
            ) else {
                continue;
            };
            let columns = (item.content_rect.width.ceil() as i64).clamp(1, 4096) as u32;
            let desired = select_peaks_level_for_span(
                TIMELINE_PEAK_STEP_MS,
                source_start,
                source_end,
                columns,
            );
            let key = PeaksLevelKey {
                stream_index: item.clip.audio.stream_index,
                step_ms: TIMELINE_PEAK_STEP_MS,
                desired_level: desired,
            };
            let Some(level) = select_cached_peak_level(asset_state, key, source_start, source_end)
            else {
                continue;
            };
            let shift = u32::from(level.level.min(30));
            let block_span_us = i64::from(TIMELINE_PEAK_STEP_MS)
                .saturating_mul(1_000)
                .saturating_mul(1i64 << shift);
            let color = if item.clip.enabled && item.clip.audio.enabled {
                waveform_color
            } else {
                waveform_color.scale_alpha(0.4)
            };
            let clip_bars = encode_peak_bars_i16_with_style(
                &level.blocks,
                block_span_us,
                item.clip,
                viewport.start_us,
                viewport.end_us,
                canvas_width,
                canvas_height,
                item.content_rect,
                color,
                self.waveform_style,
            );
            let remaining = MAX_TOTAL_PEAK_BARS.saturating_sub(bars.len());
            bars.extend(clip_bars.into_iter().take(remaining));

            if !item.clip.enabled || !item.clip.audio.enabled || source_end <= source_start {
                continue;
            }
            let rect = item.content_rect;
            let width = (tokens.metrics.border_width * tokens.ui_scale).min(rect.width);
            for (visible_edge, local, x) in [
                (
                    item.clip_visible_start_us == item.clip.timeline_start,
                    0,
                    rect.x,
                ),
                (
                    item.clip_visible_end_us == item.clip.timeline_end(),
                    item.clip.duration,
                    rect.x + rect.width - width,
                ),
            ] {
                if visible_edge
                    && bars.len() < MAX_TOTAL_PEAK_BARS
                    && item
                        .clip
                        .source_time_at(local)
                        .is_some_and(|t| level.rms.crosses_cut(t))
                {
                    bars.push(PeakInstance::new(
                        x / canvas_width * 2.0 - 1.0,
                        1.0 - rect.y / canvas_height * 2.0,
                        (x + width) / canvas_width * 2.0 - 1.0,
                        1.0 - (rect.y + rect.height) / canvas_height * 2.0,
                        tokens.ui.warning.to_iced(),
                    ));
                }
            }
        }
        bars
    }

    pub(crate) fn build_filmstrip_instances(
        &mut self,
        visible: &[VisibleClip<'_>],
        viewport: &TimelineViewport,
        canvas_width: f32,
        canvas_height: f32,
        ui_scale: f32,
    ) -> Vec<FilmstripInstance> {
        let mut filmstrip_instances = Vec::new();
        for item in visible {
            let Some(asset_id) = item.clip.asset_id() else {
                continue;
            };
            if item.clip.is_text() {
                continue;
            }
            let Some(asset_state) = self.states.get(asset_id) else {
                continue;
            };
            let Some(fingerprint) = asset_state.fingerprint else {
                continue;
            };
            if item.track_kind == TrackKind::Audio {
                continue;
            }
            if filmstrip_instances.len() >= MAX_FILMSTRIP_SLOTS_TOTAL {
                continue;
            }
            if !matches!(
                item.asset_kind,
                kerframe_core::AssetKind::Video | kerframe_core::AssetKind::Image
            ) {
                continue;
            }
            let plans = filmstrip_slot_plans(
                item.clip,
                item.clip_visible_start_us,
                item.clip_visible_end_us,
                viewport,
                item.content_rect,
                ui_scale,
                item.asset_kind == kerframe_core::AssetKind::Image,
            );
            let mut slots = Vec::new();
            let keyframes = asset_state.keyframes.as_ref();
            for plan in plans {
                let tile = if let Some(keyframes) = keyframes {
                    resolve_keyframe_pts(&keyframes.pts, plan.target_source_pts_us).and_then(
                        |keyframe_pts| {
                            self.atlas.get(&TileKey {
                                asset_fingerprint: fingerprint.0,
                                stream_index: keyframes.stream_index,
                                pts_us: keyframe_pts,
                            })
                        },
                    )
                } else {
                    match asset_state.thumb_resolved.get(&plan.target_source_pts_us) {
                        Some(ThumbResolution::Ready {
                            stream_index,
                            keyframe_pts,
                        }) => self.atlas.get(&TileKey {
                            asset_fingerprint: fingerprint.0,
                            stream_index: *stream_index,
                            pts_us: *keyframe_pts,
                        }),
                        _ => None,
                    }
                };
                if let Some(tile) = tile {
                    slots.push((plan.timeline_start_us, plan.timeline_end_us, tile));
                }
            }
            if !slots.is_empty() {
                let remaining = MAX_FILMSTRIP_SLOTS_TOTAL.saturating_sub(filmstrip_instances.len());
                let instances = encode_filmstrip_slots(
                    &slots,
                    item.clip_visible_start_us,
                    item.clip_visible_end_us,
                    canvas_width,
                    canvas_height,
                    item.content_rect,
                );
                filmstrip_instances.extend(instances.into_iter().take(remaining));
            }
        }
        filmstrip_instances
    }
}
