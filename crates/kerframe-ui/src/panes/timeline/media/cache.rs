use std::sync::atomic::Ordering;

use kerframe_core::{AssetId, TimeUs};
use kerframe_session::media::{AssetFingerprint, MediaError, PeaksLevel};

use super::{
    ATLAS_TILE_BYTES, AssetKeyframes, AssetMediaState, AssetSourceIdentity, FilmstripAtlas,
    FilmstripTileUpdate, MAX_PEAKS_CACHE_BYTES, MAX_RESOLVED_TARGETS_PER_ASSET, PendingThumbnail,
    ThumbResolution, TileKey, TimelineMediaState,
};
use kerframe_session::timeline_media::resolve_keyframe_pts;
use std::sync::Arc;

impl TimelineMediaState {
    pub(crate) fn cancel_unwanted_thumbnails(&mut self) {
        let mut remove = Vec::new();
        for (batch_id, pending) in &self.pending_thumbnails {
            let wanted = pending.targets.iter().any(|target| {
                self.wanted_thumbnails
                    .contains(&(pending.asset_id.clone(), *target))
            });
            let generation_ok = self
                .states
                .get(&pending.asset_id)
                .is_some_and(|asset| asset.generation == pending.generation);
            if !wanted || !generation_ok || pending.session != self.session {
                remove.push(*batch_id);
            }
        }
        for batch_id in remove {
            if let Some(pending) = self.pending_thumbnails.remove(&batch_id) {
                if let Some(cancel) = pending.cancel {
                    cancel.cancel();
                }
                for target in pending.targets {
                    self.pending_thumbnail_targets.remove(&(
                        pending.asset_id.clone(),
                        pending.generation,
                        target,
                    ));
                }
            }
        }
    }

    pub(crate) fn clear_asset_peaks(&mut self, asset_id: &AssetId) {
        if let Some(asset_state) = self.states.get_mut(asset_id) {
            let mut removed_bytes = 0usize;
            for level in asset_state.peaks.values() {
                removed_bytes = removed_bytes.saturating_add(level.blocks.len() * 4);
            }
            asset_state.peaks.clear();
            asset_state.peaks_failed.clear();
            self.peaks_bytes = self.peaks_bytes.saturating_sub(removed_bytes);
        }
        self.peaks_lru.retain(|_, (id, _)| id != asset_id);
    }

    pub(crate) fn reset_asset_state(
        &mut self,
        asset_id: &AssetId,
        source_identity: Option<AssetSourceIdentity>,
        fingerprint: Option<AssetFingerprint>,
    ) {
        let pending_thumb_ids: Vec<u64> = self
            .pending_thumbnails
            .iter()
            .filter(|(_, pending)| &pending.asset_id == asset_id)
            .map(|(batch_id, _)| *batch_id)
            .collect();
        for batch_id in pending_thumb_ids {
            if let Some(pending) = self.pending_thumbnails.remove(&batch_id) {
                if let Some(cancel) = pending.cancel {
                    cancel.cancel();
                }
                for target in pending.targets {
                    self.pending_thumbnail_targets.remove(&(
                        pending.asset_id.clone(),
                        pending.generation,
                        target,
                    ));
                }
            }
        }
        let pending_peak_ids: Vec<u64> = self
            .pending_peaks
            .iter()
            .filter(|(_, pending)| &pending.asset_id == asset_id)
            .map(|(batch_id, _)| *batch_id)
            .collect();
        for batch_id in pending_peak_ids {
            if let Some(pending) = self.pending_peaks.remove(&batch_id) {
                self.pending_peak_keys.remove(&(
                    pending.asset_id,
                    pending.generation,
                    pending.key.stream_index,
                    pending.key.step_ms,
                    pending.key.desired_level,
                ));
            }
        }
        self.clear_asset_peaks(asset_id);
        self.wanted_thumbnails.retain(|(id, _)| id != asset_id);
        self.wanted_peaks.retain(|(id, _)| id != asset_id);
        let next_generation = self
            .states
            .get(asset_id)
            .map_or(1, |asset| asset.generation.saturating_add(1));
        let mut replacement = AssetMediaState::new(next_generation);
        replacement.source_identity = source_identity;
        replacement.fingerprint = fingerprint;
        self.states.insert(asset_id.clone(), replacement);
        self.gpu_frame = None;
        self.bump_media();
    }

    pub(crate) fn invalidate_asset_fingerprint(
        &mut self,
        asset_id: &AssetId,
        new_fingerprint: AssetFingerprint,
    ) {
        let source_identity = self
            .states
            .get(asset_id)
            .and_then(|asset| asset.source_identity.clone());
        self.reset_asset_state(asset_id, source_identity, Some(new_fingerprint));
    }

    pub(crate) fn apply_peak_event(
        &mut self,
        batch_id: u64,
        result: Result<PeaksLevel, MediaError>,
    ) {
        let Some(pending) = self.pending_peaks.remove(&batch_id) else {
            return;
        };
        let pending_key = (
            pending.asset_id.clone(),
            pending.generation,
            pending.key.stream_index,
            pending.key.step_ms,
            pending.key.desired_level,
        );
        self.pending_peak_keys.remove(&pending_key);
        if pending.session != self.session {
            return;
        }
        let state_generation = self
            .states
            .get(&pending.asset_id)
            .map_or(0, |asset| asset.generation);
        if state_generation != pending.generation {
            return;
        }
        match result {
            Ok(level) => {
                let current_fingerprint = self
                    .states
                    .get(&pending.asset_id)
                    .and_then(|asset| asset.fingerprint);
                if pending
                    .expected_fingerprint
                    .zip(current_fingerprint)
                    .is_some_and(|(expected, current)| expected != current)
                {
                    return;
                }
                let fingerprint_changed = pending
                    .expected_fingerprint
                    .is_some_and(|expected| expected != level.asset_fingerprint)
                    || current_fingerprint
                        .is_some_and(|current| current != level.asset_fingerprint);
                if fingerprint_changed {
                    self.invalidate_asset_fingerprint(&pending.asset_id, level.asset_fingerprint);
                    return;
                }
                let level_fingerprint = level.asset_fingerprint;
                let bytes = level.blocks.len() * 4;
                let previous_bytes = {
                    let Some(asset_state) = self.states.get_mut(&pending.asset_id) else {
                        return;
                    };
                    if asset_state.fingerprint.is_none() {
                        asset_state.fingerprint = Some(level_fingerprint);
                    }
                    asset_state.peaks_failed.remove(&pending.key);
                    asset_state
                        .peaks
                        .insert(pending.key, Arc::new(level))
                        .map(|old| old.blocks.len() * 4)
                };
                self.peaks_bytes = self
                    .peaks_bytes
                    .saturating_sub(previous_bytes.unwrap_or(0))
                    .saturating_add(bytes);
                self.peaks_lru
                    .retain(|_, (asset, key)| !(asset == &pending.asset_id && *key == pending.key));
                self.peaks_clock = self.peaks_clock.saturating_add(1);
                self.peaks_lru
                    .insert(self.peaks_clock, (pending.asset_id.clone(), pending.key));
                while self.peaks_bytes > MAX_PEAKS_CACHE_BYTES {
                    let candidate = self.peaks_lru.iter().find_map(|(clock, (asset, key))| {
                        if self.wanted_peaks.contains(&(asset.clone(), *key)) {
                            None
                        } else {
                            Some(*clock)
                        }
                    });
                    let Some(clock) = candidate else {
                        break;
                    };
                    let Some((old_asset, old_key)) = self.peaks_lru.remove(&clock) else {
                        break;
                    };
                    let mut removed = 0usize;
                    if let Some(old_state) = self.states.get_mut(&old_asset)
                        && let Some(level) = old_state.peaks.remove(&old_key)
                    {
                        removed = level.blocks.len() * 4;
                    }
                    self.peaks_bytes = self.peaks_bytes.saturating_sub(removed);
                }
                self.bump_media();
            }
            Err(error) => {
                tracing::debug!(%error, "peaks level background load failed");
                if let Some(asset_state) = self.states.get_mut(&pending.asset_id)
                    && asset_state.generation == pending.generation
                {
                    asset_state.peaks_failed.insert(pending.key);
                }
            }
        }
    }

    pub(crate) fn apply_thumbnail_event(
        &mut self,
        batch_id: u64,
        result: Result<kerframe_session::media::ThumbnailBatchResult, MediaError>,
    ) {
        let Some(pending) = self.pending_thumbnails.remove(&batch_id) else {
            return;
        };
        for target in &pending.targets {
            self.pending_thumbnail_targets.remove(&(
                pending.asset_id.clone(),
                pending.generation,
                *target,
            ));
        }
        if pending.session != self.session {
            return;
        }
        let state_generation = self
            .states
            .get(&pending.asset_id)
            .map_or(0, |asset| asset.generation);
        if state_generation != pending.generation {
            return;
        }
        match result {
            Ok(batch) => self.apply_thumbnail_success(&pending, batch),
            Err(error) => self.apply_thumbnail_failure(&pending, &error),
        }
    }

    pub(crate) fn apply_thumbnail_success(
        &mut self,
        pending: &PendingThumbnail,
        batch: kerframe_session::media::ThumbnailBatchResult,
    ) {
        if batch.asset_id != pending.asset_id {
            return;
        }
        let current_fingerprint = self
            .states
            .get(&pending.asset_id)
            .and_then(|asset| asset.fingerprint);
        if pending
            .expected_fingerprint
            .zip(current_fingerprint)
            .is_some_and(|(expected, current)| expected != current)
        {
            return;
        }
        let fingerprint_changed = pending
            .expected_fingerprint
            .is_some_and(|expected| expected != batch.asset_fingerprint)
            || current_fingerprint.is_some_and(|current| current != batch.asset_fingerprint);
        if fingerprint_changed {
            self.invalidate_asset_fingerprint(&pending.asset_id, batch.asset_fingerprint);
            return;
        }
        let keyframes_changed = self.update_thumbnail_keyframes(&pending.asset_id, &batch);
        let (atlas_changed, entries_resolved) = self.apply_thumbnail_entries(&batch);
        let resolved_changed = keyframes_changed || entries_resolved;
        self.apply_thumbnail_failures(&pending.asset_id, batch.failures);
        if atlas_changed {
            self.publish_atlas();
        }
        if atlas_changed || resolved_changed {
            self.bump_media();
        }
    }

    pub(crate) fn update_thumbnail_keyframes(
        &mut self,
        asset_id: &AssetId,
        batch: &kerframe_session::media::ThumbnailBatchResult,
    ) -> bool {
        let new_keyframes = (!batch.keyframe_pts.is_empty()).then(|| AssetKeyframes {
            stream_index: batch.stream_index,
            pts: Arc::from(batch.keyframe_pts.clone().into_boxed_slice()),
        });
        let Some(asset_state) = self.states.get_mut(asset_id) else {
            return false;
        };
        if asset_state.fingerprint.is_none() {
            asset_state.fingerprint = Some(batch.asset_fingerprint);
        }
        let Some(keyframes) = new_keyframes else {
            return false;
        };
        let changed = asset_state.keyframes.as_ref().is_none_or(|previous| {
            previous.stream_index != keyframes.stream_index
                || previous.pts.as_ref() != keyframes.pts.as_ref()
        });
        asset_state.keyframes = Some(keyframes);
        changed
    }

    pub(crate) fn apply_thumbnail_entries(
        &mut self,
        batch: &kerframe_session::media::ThumbnailBatchResult,
    ) -> (bool, bool) {
        let mut atlas_changed = false;
        let mut resolved_changed = false;
        for entry in &batch.entries {
            let target = entry.requested_pts_us;
            if !self
                .wanted_thumbnails
                .contains(&(batch.asset_id.clone(), target))
                || entry.tile.rgba.len() != ATLAS_TILE_BYTES
            {
                continue;
            }
            let resolution = ThumbResolution::Ready {
                stream_index: batch.stream_index,
                keyframe_pts: entry.keyframe_pts_us,
            };
            if self.record_thumb_resolution(&batch.asset_id, entry.keyframe_pts_us, resolution) {
                resolved_changed = true;
            }
            let tile_key = TileKey {
                asset_fingerprint: batch.asset_fingerprint.0,
                stream_index: batch.stream_index,
                pts_us: entry.keyframe_pts_us,
            };
            if self.atlas.contains(&tile_key) {
                let _ = self.atlas.get(&tile_key);
                continue;
            }
            let tile = self.atlas.allocate(tile_key);
            let update = FilmstripTileUpdate::new(
                tile.x,
                tile.y,
                tile.generation,
                Arc::clone(&entry.tile.rgba),
            );
            self.tile_updates_by_slot.insert(tile.slot, update);
            self.tile_generation_high = self.tile_generation_high.max(tile.generation);
            atlas_changed = true;
        }
        (atlas_changed, resolved_changed)
    }

    pub(crate) fn apply_thumbnail_failures(
        &mut self,
        asset_id: &AssetId,
        failures: Vec<kerframe_session::media::ThumbnailFailure>,
    ) {
        let keyframes_for_resolve = self
            .states
            .get(asset_id)
            .and_then(|asset_state| asset_state.keyframes.clone());
        for failure in failures {
            let requested = failure.requested_pts_us;
            if self
                .wanted_thumbnails
                .contains(&(asset_id.clone(), requested))
            {
                let canonical = keyframes_for_resolve
                    .as_ref()
                    .and_then(|keyframes| resolve_keyframe_pts(keyframes.pts.as_ref(), requested))
                    .unwrap_or(requested);
                let _ = self.record_thumb_resolution(asset_id, canonical, ThumbResolution::Failed);
            }
        }
    }

    pub(crate) fn apply_thumbnail_failure(
        &mut self,
        pending: &PendingThumbnail,
        error: &MediaError,
    ) {
        tracing::debug!(%error, "thumbnail background batch failed");
        let keyframes_for_resolve = self
            .states
            .get(&pending.asset_id)
            .and_then(|asset_state| asset_state.keyframes.clone());
        for target in &pending.targets {
            if self
                .wanted_thumbnails
                .contains(&(pending.asset_id.clone(), *target))
            {
                let canonical = keyframes_for_resolve
                    .as_ref()
                    .and_then(|keyframes| resolve_keyframe_pts(keyframes.pts.as_ref(), *target))
                    .unwrap_or(*target);
                let _ = self.record_thumb_resolution(
                    &pending.asset_id,
                    canonical,
                    ThumbResolution::Failed,
                );
            }
        }
    }

    pub(crate) fn publish_atlas(&mut self) {
        self.prune_acked_tile_updates();
        let ack = self.tile_upload_ack.load(Ordering::Acquire);
        let tiles: Vec<FilmstripTileUpdate> = self
            .tile_updates_by_slot
            .values()
            .filter(|update| update.generation > ack)
            .cloned()
            .collect();
        self.atlas_snapshot = FilmstripAtlas::new(self.tile_generation_high, tiles)
            .with_ack(Arc::clone(&self.tile_upload_ack));
    }

    pub(crate) fn prune_acked_tile_updates(&mut self) {
        let ack = self.tile_upload_ack.load(Ordering::Acquire);
        if ack == 0 {
            return;
        }
        self.tile_updates_by_slot
            .retain(|_, update| update.generation > ack);
        if !self.atlas_snapshot.tiles.is_empty() && self.atlas_snapshot.generation <= ack {
            let generation = self.atlas_snapshot.generation;
            self.atlas_snapshot = FilmstripAtlas::new(generation, Vec::new())
                .with_ack(Arc::clone(&self.tile_upload_ack));
            // The cached frame also holds a clone of the uploaded snapshot; rebuild it without
            // retaining the CPU tile copies.
            self.gpu_frame = None;
        }
    }

    pub(crate) fn record_thumb_resolution(
        &mut self,
        asset_id: &AssetId,
        target: TimeUs,
        resolution: ThumbResolution,
    ) -> bool {
        let Some(asset_state) = self.states.get_mut(asset_id) else {
            return false;
        };
        let changed = asset_state.thumb_resolved.insert(target, resolution) != Some(resolution);
        if asset_state.thumb_resolved.len() > MAX_RESOLVED_TARGETS_PER_ASSET {
            let excess = asset_state.thumb_resolved.len() - MAX_RESOLVED_TARGETS_PER_ASSET;
            let mut remove = Vec::new();
            for key in asset_state.thumb_resolved.keys() {
                if remove.len() >= excess {
                    break;
                }
                if !self.wanted_thumbnails.contains(&(asset_id.clone(), *key)) {
                    remove.push(*key);
                }
            }
            for key in remove {
                asset_state.thumb_resolved.remove(&key);
            }
        }
        changed
    }
}
