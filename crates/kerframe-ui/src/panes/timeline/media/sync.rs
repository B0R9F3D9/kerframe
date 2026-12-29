use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kerframe_core::{Asset, AssetId, AssetStatus, Project, TimeUs, TrackKind};
use kerframe_session::media::{
    AssetFingerprint, PeaksLevelRequest, ThumbnailBatchRequest, ThumbnailCache,
    select_peaks_level_for_span,
};

use super::visibility::{VisibleClip, filmstrip_slot_plans};
use super::{
    AssetMediaState, AssetSourceIdentity, MAX_FILMSTRIP_SLOTS_TOTAL, MAX_PENDING_PEAKS,
    MAX_PENDING_THUMBNAILS, MAX_THUMBNAIL_TARGETS_PER_BATCH, MediaEvent, PeakJobStart,
    PeaksLevelKey, PendingPeak, PendingThumbnail, SyncPlan, TIMELINE_PEAK_STEP_MS, ThumbJobStart,
    ThumbResolution, TileKey, TimelineMediaState, TimelineViewport, VisibleAsset,
};
use kerframe_session::timeline_media::{clip_source_range, resolve_keyframe_pts};

impl TimelineMediaState {
    pub(crate) fn sync_visible(
        &mut self,
        session: u64,
        project: &Project,
        project_dir: Option<&Path>,
        viewport: &TimelineViewport,
        visible: &[VisibleClip<'_>],
        show_thumbnails: bool,
        cache_dir: Option<&Path>,
        thumbnail_cache: Option<&ThumbnailCache>,
        ui_scale: f32,
    ) -> (Vec<PeakJobStart>, Vec<ThumbJobStart>) {
        if self.session != session {
            self.reset_locked(session);
        }
        self.prune_offline_assets(project);
        if visible.is_empty() {
            self.wanted_peaks.clear();
            if !self.wanted_thumbnails.is_empty() {
                self.wanted_thumbnails.clear();
                self.cancel_unwanted_thumbnails();
            }
            return (Vec::new(), Vec::new());
        }
        let mut plan = SyncPlan::default();
        for item in visible {
            self.plan_visible_clip(
                item,
                project,
                viewport,
                show_thumbnails,
                ui_scale,
                &mut plan,
            );
        }
        self.wanted_thumbnails = plan.wanted_thumbs;
        self.wanted_peaks = plan.wanted_peaks;
        self.cancel_unwanted_thumbnails();
        let peak_jobs = self.launch_peak_jobs(plan.needed_peaks, session, project_dir, cache_dir);
        let thumb_jobs =
            self.launch_thumb_jobs(plan.needed_thumbs, session, project_dir, thumbnail_cache);
        (peak_jobs, thumb_jobs)
    }

    pub(crate) fn prune_offline_assets(&mut self, project: &Project) {
        let offline_assets: Vec<AssetId> = project
            .assets
            .iter()
            .filter(|(_, asset)| asset.status != AssetStatus::Online)
            .map(|(id, _)| id.clone())
            .collect();
        for asset_id in offline_assets {
            let has_pending = self
                .pending_peaks
                .values()
                .any(|pending| pending.asset_id == asset_id)
                || self
                    .pending_thumbnails
                    .values()
                    .any(|pending| pending.asset_id == asset_id);
            if has_pending
                || self.states.get(&asset_id).is_some_and(|asset| {
                    asset.fingerprint.is_some()
                        || !asset.peaks.is_empty()
                        || !asset.thumb_resolved.is_empty()
                })
            {
                let source_identity = self
                    .states
                    .get(&asset_id)
                    .and_then(|asset| asset.source_identity.clone());
                self.reset_asset_state(&asset_id, source_identity, None);
            }
        }
    }

    pub(crate) fn plan_visible_clip(
        &mut self,
        item: &VisibleClip<'_>,
        project: &Project,
        viewport: &TimelineViewport,
        show_thumbnails: bool,
        ui_scale: f32,
        plan: &mut SyncPlan,
    ) {
        let Some(asset_id) = item.clip.asset_id() else {
            return;
        };
        let Some(asset) = project.assets.get(asset_id) else {
            return;
        };
        if asset.status != AssetStatus::Online || item.clip.is_text() {
            return;
        }
        let source_identity = AssetSourceIdentity::from_asset(asset);
        let identity_changed = self
            .states
            .get(asset_id)
            .and_then(|asset_state| asset_state.source_identity.as_ref())
            .is_some_and(|current| current != &source_identity);
        if identity_changed {
            self.reset_asset_state(asset_id, Some(source_identity.clone()), None);
        }
        let asset_clock = {
            let next = self.asset_clock.saturating_add(1);
            self.asset_clock = next;
            next
        };
        let (generation, expected_fingerprint) = {
            let asset_state = self
                .states
                .entry(asset_id.clone())
                .or_insert_with(|| AssetMediaState::new(1));
            if asset_state.source_identity.is_none() {
                asset_state.source_identity = Some(source_identity);
            }
            asset_state.last_used = asset_clock;
            (asset_state.generation, asset_state.fingerprint)
        };
        let visible_asset = VisibleAsset {
            id: asset_id,
            asset,
            generation,
            expected_fingerprint,
        };
        if item.track_kind == TrackKind::Audio {
            self.plan_visible_peaks(item, &visible_asset, plan);
            return;
        }
        if !show_thumbnails
            || !matches!(
                asset.kind,
                kerframe_core::AssetKind::Video | kerframe_core::AssetKind::Image
            )
            || plan.planned_thumb_slots >= MAX_FILMSTRIP_SLOTS_TOTAL
        {
            return;
        }
        self.plan_visible_thumbnails(item, &visible_asset, viewport, ui_scale, plan);
    }

    pub(crate) fn plan_visible_peaks(
        &mut self,
        item: &VisibleClip<'_>,
        visible_asset: &VisibleAsset<'_>,
        plan: &mut SyncPlan,
    ) {
        let asset = visible_asset.asset;
        let asset_id = visible_asset.id;
        if !asset
            .metadata
            .has_audio_stream(item.clip.audio.stream_index)
        {
            return;
        }
        let Some((source_start, source_end)) = clip_source_range(
            item.clip,
            item.clip_visible_start_us,
            item.clip_visible_end_us,
        ) else {
            return;
        };
        let columns = (item.content_rect.width.ceil() as i64).clamp(1, 4096) as u32;
        let desired =
            select_peaks_level_for_span(TIMELINE_PEAK_STEP_MS, source_start, source_end, columns);
        let key = PeaksLevelKey {
            stream_index: item.clip.audio.stream_index,
            step_ms: TIMELINE_PEAK_STEP_MS,
            desired_level: desired,
        };
        plan.wanted_peaks.insert((asset_id.clone(), key));
        let satisfied = self.states.get(asset_id).is_some_and(|asset_state| {
            asset_state.peaks.contains_key(&key) || asset_state.peaks_failed.contains(&key)
        });
        if satisfied {
            return;
        }
        let pending_key = (
            asset_id.clone(),
            visible_asset.generation,
            key.stream_index,
            key.step_ms,
            key.desired_level,
        );
        if self.pending_peak_keys.contains(&pending_key) {
            return;
        }
        plan.needed_peaks
            .entry((asset_id.clone(), key))
            .or_insert_with(|| {
                (
                    asset.clone(),
                    visible_asset.generation,
                    visible_asset.expected_fingerprint,
                )
            });
    }

    pub(crate) fn plan_visible_thumbnails(
        &mut self,
        item: &VisibleClip<'_>,
        visible_asset: &VisibleAsset<'_>,
        viewport: &TimelineViewport,
        ui_scale: f32,
        plan: &mut SyncPlan,
    ) {
        let asset_id = visible_asset.id;
        let asset = visible_asset.asset;
        let remaining_slots = MAX_FILMSTRIP_SLOTS_TOTAL.saturating_sub(plan.planned_thumb_slots);
        let plans = filmstrip_slot_plans(
            item.clip,
            item.clip_visible_start_us,
            item.clip_visible_end_us,
            viewport,
            item.content_rect,
            ui_scale,
            asset.kind == kerframe_core::AssetKind::Image,
        );
        let keyframes = self
            .states
            .get(asset_id)
            .and_then(|asset_state| asset_state.keyframes.clone());
        for plan_item in plans.into_iter().take(remaining_slots) {
            plan.planned_thumb_slots = plan.planned_thumb_slots.saturating_add(1);
            let (request_target, expected_tile_key) =
                match (keyframes.as_ref(), visible_asset.expected_fingerprint) {
                    (Some(keyframes), Some(fingerprint)) => {
                        let Some(keyframe_pts) =
                            resolve_keyframe_pts(&keyframes.pts, plan_item.target_source_pts_us)
                        else {
                            continue;
                        };
                        (
                            keyframe_pts,
                            Some(TileKey {
                                asset_fingerprint: fingerprint.0,
                                stream_index: keyframes.stream_index,
                                pts_us: keyframe_pts,
                            }),
                        )
                    }
                    _ => (plan_item.target_source_pts_us, None),
                };
            plan.wanted_thumbs
                .insert((asset_id.clone(), request_target));
            let resolved = self
                .states
                .get(asset_id)
                .and_then(|asset_state| asset_state.thumb_resolved.get(&request_target))
                .copied();
            let satisfied = match &expected_tile_key {
                Some(tile_key) => {
                    matches!(resolved, Some(ThumbResolution::Failed))
                        || self.atlas.contains(tile_key)
                }
                None => match (visible_asset.expected_fingerprint, resolved) {
                    (_, Some(ThumbResolution::Failed)) => true,
                    (
                        Some(fingerprint),
                        Some(ThumbResolution::Ready {
                            stream_index,
                            keyframe_pts,
                        }),
                    ) => self.atlas.contains(&TileKey {
                        asset_fingerprint: fingerprint.0,
                        stream_index,
                        pts_us: keyframe_pts,
                    }),
                    _ => false,
                },
            };
            if satisfied {
                continue;
            }
            let pending_key = (asset_id.clone(), visible_asset.generation, request_target);
            if self.pending_thumbnail_targets.contains(&pending_key) {
                continue;
            }
            plan.needed_thumbs
                .entry(asset_id.clone())
                .or_insert_with(|| {
                    (
                        asset.clone(),
                        visible_asset.generation,
                        visible_asset.expected_fingerprint,
                        BTreeSet::new(),
                    )
                })
                .3
                .insert(request_target);
        }
    }

    pub(crate) fn launch_peak_jobs(
        &mut self,
        needed_peaks: BTreeMap<(AssetId, PeaksLevelKey), (Asset, u64, Option<AssetFingerprint>)>,
        session: u64,
        project_dir: Option<&Path>,
        cache_dir: Option<&Path>,
    ) -> Vec<PeakJobStart> {
        let mut peak_jobs = Vec::new();
        for ((asset_id, key), (asset, generation, expected_fingerprint)) in needed_peaks {
            if self.pending_peaks.len() >= MAX_PENDING_PEAKS {
                break;
            }
            if expected_fingerprint.is_none()
                && self
                    .pending_peaks
                    .values()
                    .any(|pending| pending.asset_id == asset_id)
            {
                continue;
            }
            let pending_key = (
                asset_id.clone(),
                generation,
                key.stream_index,
                key.step_ms,
                key.desired_level,
            );
            if !self.pending_peak_keys.insert(pending_key.clone()) {
                continue;
            }
            let batch_id = self.next_batch();
            self.pending_peaks.insert(
                batch_id,
                PendingPeak {
                    session,
                    asset_id,
                    generation,
                    expected_fingerprint,
                    key,
                },
            );
            peak_jobs.push(PeakJobStart {
                batch_id,
                request: PeaksLevelRequest {
                    asset,
                    project_dir: project_dir.map(Path::to_path_buf),
                    cache_dir: cache_dir.map(Path::to_path_buf),
                    stream_index: key.stream_index,
                    step_ms: key.step_ms,
                    level: key.desired_level,
                },
                pending_key,
            });
        }
        peak_jobs
    }

    pub(crate) fn launch_thumb_jobs(
        &mut self,
        needed_thumbs: BTreeMap<AssetId, (Asset, u64, Option<AssetFingerprint>, BTreeSet<TimeUs>)>,
        session: u64,
        project_dir: Option<&Path>,
        thumbnail_cache: Option<&ThumbnailCache>,
    ) -> Vec<ThumbJobStart> {
        let mut thumb_jobs = Vec::new();
        for (asset_id, (asset, generation, expected_fingerprint, targets)) in needed_thumbs {
            let mut remaining: Vec<TimeUs> = targets.into_iter().collect();
            while !remaining.is_empty() && self.pending_thumbnails.len() < MAX_PENDING_THUMBNAILS {
                if expected_fingerprint.is_none()
                    && self
                        .pending_thumbnails
                        .values()
                        .any(|pending| pending.asset_id == asset_id)
                {
                    break;
                }
                let chunk_len = remaining.len().min(MAX_THUMBNAIL_TARGETS_PER_BATCH);
                let chunk: Vec<TimeUs> = remaining.drain(..chunk_len).collect();
                let batch_id = self.next_batch();
                for target in &chunk {
                    self.pending_thumbnail_targets
                        .insert((asset_id.clone(), generation, *target));
                }
                self.pending_thumbnails.insert(
                    batch_id,
                    PendingThumbnail {
                        session,
                        asset_id: asset_id.clone(),
                        generation,
                        expected_fingerprint,
                        targets: chunk.clone(),
                        cancel: None,
                    },
                );
                thumb_jobs.push(ThumbJobStart {
                    batch_id,
                    req: ThumbnailBatchRequest {
                        asset: asset.clone(),
                        project_dir: project_dir.map(Path::to_path_buf),
                        stream_index: None,
                        target_pts_us: chunk,
                        cache: thumbnail_cache.cloned(),
                    },
                });
            }
            if self.pending_thumbnails.len() >= MAX_PENDING_THUMBNAILS {
                break;
            }
        }
        thumb_jobs
    }

    pub(crate) fn apply_ready_batch(&mut self, events: Vec<MediaEvent>) -> bool {
        let empty = self.peaks_lru.is_empty();
        for event in events {
            self.process_event(event);
        }
        empty && !self.peaks_lru.is_empty()
    }

    pub(crate) fn process_event(&mut self, event: MediaEvent) {
        match event {
            MediaEvent::Peaks { batch_id, result } => self.apply_peak_event(batch_id, result),
            MediaEvent::Thumbnails { batch_id, result } => {
                self.apply_thumbnail_event(batch_id, result)
            }
        }
    }
}
