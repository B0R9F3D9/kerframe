//! Extract an independent audio voice while preserving source timing and links.
use super::{EditIds, clip::apply_add_clip, writable_track};
use crate::{Clip, ClipId, CoreError, Project, TimeRemap, Track, TrackId, TrackKind};

impl Project {
    /// Resolves the stream for an eligible video clip before choosing a destination.
    pub fn detachable_audio_stream(&self, id: &ClipId) -> Result<u32, CoreError> {
        let (track, _, source) = self
            .find_clip(id)
            .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
        if track.kind != TrackKind::Video
            || track.locked
            || matches!(source.time_remap, TimeRemap::FreezeFrame { .. })
        {
            return Err(CoreError::validation(
                "detach requires an unlocked video clip with moving source time",
            ));
        }
        let asset_id = source
            .asset_id()
            .ok_or_else(|| CoreError::validation("detach requires media"))?;
        let asset = self
            .find_asset(asset_id)
            .ok_or_else(|| CoreError::UnknownAsset(asset_id.clone()))?;
        if let Some(group) = &source.link_group
            && self
                .timeline
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Audio)
                .flat_map(|t| &t.clips)
                .any(|c| c.link_group.as_ref() == Some(group) && c.asset_id() == Some(asset_id))
        {
            return Err(CoreError::validation(
                "linked audio already exists for this asset",
            ));
        }

        let streams = &asset.metadata.audio_streams;
        streams
            .iter()
            .find(|s| s.stream_index == source.audio.stream_index)
            .or_else(|| streams.first())
            .map(|s| s.stream_index)
            .ok_or_else(|| CoreError::validation("video asset has no audio stream"))
    }
}

impl Track {
    /// Both timeline intervals are half-open, so a touching edge remains available.
    pub fn accepts_detached_audio(&self, source: &Clip) -> bool {
        if self.kind != TrackKind::Audio || self.locked {
            return false;
        }
        let index = self
            .clips
            .partition_point(|c| c.timeline_start < source.timeline_end());
        self.clips[..index]
            .iter()
            .all(|c| c.timeline_end() <= source.timeline_start)
    }
}

pub(super) fn apply(
    project: &mut Project,
    id: &ClipId,
    target: &TrackId,
    ids: &mut EditIds<'_>,
) -> Result<(), CoreError> {
    let stream = project.detachable_audio_stream(id)?;
    let (_, _, source) = project
        .find_clip(id)
        .ok_or_else(|| CoreError::UnknownClip(id.clone()))?;
    let asset = source
        .asset_id()
        .ok_or_else(|| CoreError::validation("detach requires media"))?;
    let track = &project.timeline.tracks[writable_track(project, target)?];
    if !track.accepts_detached_audio(source) {
        return Err(CoreError::validation(
            "detach requires a free interval on an audio track",
        ));
    }

    let retired = ids.retired;
    let new_id = ids.allocate(
        |suffix| ClipId::new(format!("{id}_audio_{suffix}")),
        |candidate| !project.clip_id_exists(candidate) && !retired.clips.contains(candidate),
    )?;
    let mut audio = Clip::new_media(
        new_id,
        asset.clone(),
        source.timeline_start,
        source.source_in,
        source.duration,
    );
    audio.time_remap.clone_from(&source.time_remap);
    audio.link_group.clone_from(&source.link_group);
    audio.audio.stream_index = stream;

    apply_add_clip(project, target, &audio)
}
