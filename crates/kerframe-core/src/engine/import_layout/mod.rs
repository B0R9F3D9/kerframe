//! Single-transaction multi-stream timeline layout for imported media.
//!
//! Multi-track OBS recordings (and any other media asset with several audio streams) map to one
//! `Video` track plus one linked `Audio` track per stream. IDs are allocated for the whole batch
//! before the transaction is applied, so several clips never share a freshly generated ID.

use std::collections::BTreeSet;

use super::ProjectEngine;
use crate::TimeUs;
use crate::command::EditCommand;
use crate::ids::{AssetId, ClipId, LinkGroupId, TrackId};
use crate::model::{AssetKind, AssetMetadata, AudioStreamInfo, Clip, Project, Track, TrackKind};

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
        LayoutPlanner::new(
            LayoutContext {
                project: &self.project,
                link_group_id: &|base| self.fresh_link_group_id(base),
                clip_id: &|base, pending| self.fresh_clip_id_avoiding(base, pending),
                track_id: &|base, pending| self.fresh_track_id_avoiding(base, pending),
            },
            request,
        )
        .plan()
    }
}

struct LayoutContext<'a> {
    project: &'a Project,
    link_group_id: &'a dyn Fn(&str) -> LinkGroupId,
    clip_id: &'a dyn Fn(&str, &BTreeSet<String>) -> ClipId,
    track_id: &'a dyn Fn(&str, &BTreeSet<String>) -> TrackId,
}

struct LayoutPlanner<'e, 'r> {
    context: LayoutContext<'e>,
    request: MediaLayoutRequest<'r>,
    link_group: Option<LinkGroupId>,
    commands: Vec<EditCommand>,
    pending_tracks: BTreeSet<String>,
    pending_clips: BTreeSet<String>,
    used_track_ids: BTreeSet<TrackId>,
    created_audio_tracks: usize,
    clip_count: usize,
}

impl<'e, 'r> LayoutPlanner<'e, 'r> {
    fn new(context: LayoutContext<'e>, request: MediaLayoutRequest<'r>) -> Self {
        let audio_streams = audio_streams_for(request.kind, request.metadata);
        let needs_link = (request.kind.is_visual() && !audio_streams.is_empty())
            || (!request.kind.is_visual() && audio_streams.len() > 1);
        let link_group = needs_link.then(|| (context.link_group_id)(request.link_base));
        LayoutPlanner {
            context,
            request,
            link_group,
            commands: Vec::new(),
            pending_tracks: BTreeSet::new(),
            pending_clips: BTreeSet::new(),
            used_track_ids: BTreeSet::new(),
            created_audio_tracks: 0,
            clip_count: 0,
        }
    }

    fn plan(mut self) -> MediaLayoutPlan {
        if self.request.kind.is_visual() {
            self.plan_visual();
        }
        let audio_target_anchor = self.request.target_track.and_then(|target| {
            self.context
                .project
                .timeline
                .tracks
                .iter()
                .position(|track| &track.id == target && track.kind == TrackKind::Audio)
        });
        let existing_audio_tracks = self
            .context
            .project
            .timeline
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .count();
        for stream in audio_streams_for(self.request.kind, self.request.metadata) {
            self.plan_audio_stream(stream, audio_target_anchor, existing_audio_tracks);
        }
        MediaLayoutPlan {
            commands: self.commands,
            clip_count: self.clip_count,
        }
    }

    fn plan_visual(&mut self) {
        let request = self.request;
        let start_us = request.start_us;
        let end_us = start_us.saturating_add(request.duration_us);
        let existing_track = self
            .context
            .project
            .timeline
            .tracks
            .iter()
            .filter(|track| {
                track.kind == TrackKind::Video
                    && !track.locked
                    && !self.used_track_ids.contains(&track.id)
                    && !clip_overlaps(track, start_us, end_us)
            })
            .min_by_key(|track| request.target_track != Some(&track.id))
            .map(|track| track.id.clone());
        let track_id = if let Some(id) = existing_track {
            id
        } else {
            let id = (self.context.track_id)("track_video", &self.pending_tracks);
            self.pending_tracks.insert(id.as_ref().to_owned());
            self.commands.push(EditCommand::AddTrack {
                track: Track::new(id.clone(), TrackKind::Video, "Video"),
            });
            id
        };
        self.used_track_ids.insert(track_id.clone());
        let clip_base = format!("{}_video", request.asset_base);
        let clip_id = (self.context.clip_id)(&clip_base, &self.pending_clips);
        self.pending_clips.insert(clip_id.as_ref().to_owned());
        let mut clip = Clip::new_media(
            clip_id,
            request.asset_id.clone(),
            start_us,
            0,
            request.duration_us,
        );
        if let Some(first_stream) = audio_streams_for(request.kind, request.metadata).first() {
            clip.audio.stream_index = first_stream.stream_index;
        }
        clip.link_group = self.link_group.clone();
        self.commands.push(EditCommand::AddClip {
            track_id,
            clip: Box::new(clip),
        });
        self.clip_count += 1;
    }

    fn plan_audio_stream(
        &mut self,
        stream: &AudioStreamInfo,
        target_anchor: Option<usize>,
        existing_audio_tracks: usize,
    ) {
        let request = self.request;
        let start_us = request.start_us;
        let end_us = start_us.saturating_add(request.duration_us);
        let existing_track = self
            .context
            .project
            .timeline
            .tracks
            .iter()
            .enumerate()
            .filter(|(track_index, track)| {
                track.kind == TrackKind::Audio
                    && !track.locked
                    && target_anchor.is_none_or(|anchor| *track_index >= anchor)
                    && !self.used_track_ids.contains(&track.id)
                    && !clip_overlaps(track, start_us, end_us)
            })
            .map(|(_, track)| track.id.clone())
            .next();
        let track_id = if let Some(id) = existing_track {
            id
        } else {
            let id = (self.context.track_id)("track_audio", &self.pending_tracks);
            self.pending_tracks.insert(id.as_ref().to_owned());
            self.created_audio_tracks += 1;
            self.commands.push(EditCommand::AddTrack {
                track: Track::new(
                    id.clone(),
                    TrackKind::Audio,
                    audio_track_name(existing_audio_tracks + self.created_audio_tracks, stream),
                ),
            });
            id
        };
        self.used_track_ids.insert(track_id.clone());
        let clip_base = format!("{}_audio_{}", request.asset_base, stream.stream_index);
        let clip_id = (self.context.clip_id)(&clip_base, &self.pending_clips);
        self.pending_clips.insert(clip_id.as_ref().to_owned());
        let mut clip = Clip::new_media(
            clip_id,
            request.asset_id.clone(),
            start_us,
            0,
            request.duration_us,
        );
        clip.audio.stream_index = stream.stream_index;
        clip.audio.micro_fade_us = request.audio_default_micro_fade_us;
        clip.link_group = self.link_group.clone();
        self.commands.push(EditCommand::AddClip {
            track_id,
            clip: Box::new(clip),
        });
        self.clip_count += 1;
    }
}

#[cfg(test)]
mod tests;
