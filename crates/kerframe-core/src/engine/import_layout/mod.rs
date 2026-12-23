//! Single-transaction multi-stream timeline layout for imported media.
//!
//! Multi-track OBS recordings (and any other media asset with several audio streams) map to one
//! `Video` track plus one linked `Audio` track per stream. IDs are allocated for the whole batch
//! before the transaction is applied, so several clips never share a freshly generated ID.

use std::collections::BTreeSet;

use super::ProjectEngine;
use crate::TimeUs;
use crate::command::EditCommand;
use crate::ids::{AssetId, LinkGroupId, TrackId};
use crate::model::{AssetKind, AssetMetadata, AudioStreamInfo, Clip, Track, TrackKind};

/// Inputs for planning the automatic timeline layout of one imported media asset.
#[derive(Clone, Copy)]
pub struct MediaLayoutRequest<'a> {
    pub asset_id: &'a AssetId,
    pub kind: AssetKind,
    pub metadata: &'a AssetMetadata,
    pub start_us: TimeUs,
    pub duration_us: TimeUs,
    pub target_track: Option<&'a TrackId>,
    pub asset_base: &'a str,
    pub link_base: &'a str,
    pub audio_default_micro_fade_us: TimeUs,
}

/// Planned track/clip commands for an imported media asset.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaLayoutPlan {
    pub commands: Vec<EditCommand>,
    pub clip_count: usize,
}

fn clip_overlaps(track: &Track, start: TimeUs, end: TimeUs) -> bool {
    let index = track
        .clips
        .partition_point(|clip| clip.timeline_end() <= start);
    track
        .clips
        .get(index)
        .is_some_and(|clip| clip.timeline_start < end)
}

fn audio_streams_for(kind: AssetKind, metadata: &AssetMetadata) -> &[AudioStreamInfo] {
    if matches!(kind, AssetKind::Video | AssetKind::Audio) {
        &metadata.audio_streams
    } else {
        &[]
    }
}

fn audio_track_name(ordinal: usize, stream: &AudioStreamInfo) -> String {
    let language = stream
        .language
        .as_deref()
        .map(str::trim)
        .filter(|language| !language.is_empty() && !language.eq_ignore_ascii_case("und"));
    let base = format!("Audio {ordinal} · S{}", stream.stream_index);
    match language {
        Some(language) => format!("{base} ({language})"),
        None => base,
    }
}

impl ProjectEngine {
    /// Plans the automatic track layout for one imported asset without mutating the project.
    ///
    /// Existing unlocked tracks with a free interval are reused. When `target_track` points at
    /// an audio track, streams fill that track and free audio tracks below it in document order,
    /// so audio stream order stays monotonic instead of jumping back to tracks above the target.
    /// When the asset produces more than one clip, all clips receive one fresh shared
    /// `link_group`.
    pub fn plan_media_layout(&self, request: MediaLayoutRequest<'_>) -> MediaLayoutPlan {
        let project = &self.project;
        let MediaLayoutRequest {
            asset_id,
            kind,
            metadata,
            start_us,
            duration_us,
            target_track,
            asset_base,
            link_base,
            audio_default_micro_fade_us,
        } = request;
        let end_us = start_us.saturating_add(duration_us);
        let is_visual = kind.is_visual();
        let audio_streams = audio_streams_for(kind, metadata);
        let needs_link =
            (is_visual && !audio_streams.is_empty()) || (!is_visual && audio_streams.len() > 1);
        let link_group: Option<LinkGroupId> =
            needs_link.then(|| self.fresh_link_group_id(link_base));
        let mut commands = Vec::new();
        let mut pending_tracks = BTreeSet::new();
        let mut pending_clips = BTreeSet::new();
        let mut used_track_ids: BTreeSet<TrackId> = BTreeSet::new();
        let mut clip_count = 0usize;

        if is_visual {
            let existing_track = project
                .timeline
                .tracks
                .iter()
                .filter(|track| {
                    track.kind == TrackKind::Video
                        && !track.locked
                        && !used_track_ids.contains(&track.id)
                        && !clip_overlaps(track, start_us, end_us)
                })
                .min_by_key(|track| target_track != Some(&track.id))
                .map(|track| track.id.clone());
            let track_id = if let Some(id) = existing_track {
                id
            } else {
                let id = self.fresh_track_id_avoiding("track_video", &pending_tracks);
                pending_tracks.insert(id.as_ref().to_owned());
                commands.push(EditCommand::AddTrack {
                    track: Track::new(id.clone(), TrackKind::Video, "Video"),
                });
                id
            };
            used_track_ids.insert(track_id.clone());
            let clip_base = format!("{asset_base}_video");
            let clip_id = self.fresh_clip_id_avoiding(&clip_base, &pending_clips);
            pending_clips.insert(clip_id.as_ref().to_owned());
            let mut clip = Clip::new_media(clip_id, asset_id.clone(), start_us, 0, duration_us);
            if let Some(first_stream) = audio_streams.first() {
                clip.audio.stream_index = first_stream.stream_index;
            }
            clip.link_group = link_group.clone();
            commands.push(EditCommand::AddClip {
                track_id,
                clip: Box::new(clip),
            });
            clip_count += 1;
        }

        let audio_target_anchor = target_track.and_then(|target| {
            project
                .timeline
                .tracks
                .iter()
                .position(|track| &track.id == target && track.kind == TrackKind::Audio)
        });
        let existing_audio_tracks = project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .count();
        let mut created_audio_tracks = 0usize;

        for stream in audio_streams {
            let existing_track = project
                .timeline
                .tracks
                .iter()
                .enumerate()
                .filter(|(track_index, track)| {
                    track.kind == TrackKind::Audio
                        && !track.locked
                        && audio_target_anchor.is_none_or(|anchor| *track_index >= anchor)
                        && !used_track_ids.contains(&track.id)
                        && !clip_overlaps(track, start_us, end_us)
                })
                .map(|(_, track)| track.id.clone())
                .next();
            let track_id = if let Some(id) = existing_track {
                id
            } else {
                let id = self.fresh_track_id_avoiding("track_audio", &pending_tracks);
                pending_tracks.insert(id.as_ref().to_owned());
                created_audio_tracks += 1;
                commands.push(EditCommand::AddTrack {
                    track: Track::new(
                        id.clone(),
                        TrackKind::Audio,
                        audio_track_name(existing_audio_tracks + created_audio_tracks, stream),
                    ),
                });
                id
            };
            used_track_ids.insert(track_id.clone());
            let clip_base = format!("{asset_base}_audio_{}", stream.stream_index);
            let clip_id = self.fresh_clip_id_avoiding(&clip_base, &pending_clips);
            pending_clips.insert(clip_id.as_ref().to_owned());
            let mut clip = Clip::new_media(clip_id, asset_id.clone(), start_us, 0, duration_us);
            clip.audio.stream_index = stream.stream_index;
            clip.audio.micro_fade_us = audio_default_micro_fade_us;
            clip.link_group = link_group.clone();
            commands.push(EditCommand::AddClip {
                track_id,
                clip: Box::new(clip),
            });
            clip_count += 1;
        }

        MediaLayoutPlan {
            commands,
            clip_count,
        }
    }
}

#[cfg(test)]
mod tests;
