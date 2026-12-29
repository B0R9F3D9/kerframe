//! Timeline trim and ripple-trim handle calculations and drawing.

use super::{
    ClipId, Cmd, Point, PreviewOverride, Project, Rectangle, RippleScope, Size, TimeUs,
    TimelineProgram, TimelineViewport, TrackLayout, TrimEdge, canvas,
};

impl TimelineProgram<'_> {
    pub(super) fn linked_trim_ids(
        &self,
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
    ) -> Vec<ClipId> {
        let mut ids = vec![id.clone()];
        let Some((_, _, clip)) = project.find_clip(id) else {
            return ids;
        };
        let Some(group) = clip.link_group.clone() else {
            return ids;
        };
        let boundary = if edge == TrimEdge::Start {
            clip.timeline_start
        } else {
            clip.timeline_end()
        };
        for track in &project.timeline.tracks {
            if track.locked || self.locked_tracks.contains(&track.id) {
                continue;
            }
            for other in &track.clips {
                if &other.id == id || other.link_group.as_ref() != Some(&group) {
                    continue;
                }
                let other_boundary = if edge == TrimEdge::Start {
                    other.timeline_start
                } else {
                    other.timeline_end()
                };
                if other_boundary == boundary {
                    ids.push(other.id.clone());
                }
            }
        }
        ids
    }

    pub(super) fn ripple_trim_ids(
        &self,
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
    ) -> Vec<ClipId> {
        let Some((_, _, clip)) = project.find_clip(id) else {
            return vec![id.clone()];
        };
        let end = clip.timeline_end();
        let mut ids = self.linked_trim_ids(project, id, edge);
        ids.retain(|target| {
            target == id
                || project
                    .find_clip(target)
                    .is_some_and(|(_, _, other)| other.timeline_end() == end)
        });
        ids
    }

    pub(super) fn clamp_trim_targets(
        project: &Project,
        ids: &[ClipId],
        edge: TrimEdge,
        desired: TimeUs,
    ) -> Option<TimeUs> {
        let mut candidate = desired;
        for _ in 0..=ids.len() {
            let mut changed = false;
            for id in ids {
                let (clamped, _) = project.clamp_trim_boundary(id, edge, candidate).ok()?;
                if clamped != candidate {
                    candidate = clamped;
                    changed = true;
                }
            }
            if !changed {
                return Some(candidate);
            }
        }
        Some(candidate)
    }

    pub(super) fn trim_motion(
        &self,
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
        boundary: TimeUs,
        independent: bool,
        ripple: bool,
    ) -> (Option<Cmd>, Option<PreviewOverride>, Vec<Cmd>) {
        if ripple {
            self.ripple_trim_motion(project, id, edge, boundary, independent)
        } else {
            self.direct_trim_motion(project, id, edge, boundary, independent)
        }
    }

    pub(super) fn ripple_trim_motion(
        &self,
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
        boundary: TimeUs,
        independent: bool,
    ) -> (Option<Cmd>, Option<PreviewOverride>, Vec<Cmd>) {
        let targets = if independent || !self.link_selection {
            vec![id.clone()]
        } else {
            self.ripple_trim_ids(project, id, edge)
        };
        let ripple_scope = if independent {
            RippleScope::TrackOnly
        } else {
            RippleScope::AllUnlockedTracks
        };
        let Ok((clamped, _trimmed, _delta)) =
            project.clamp_ripple_trim_boundary(&targets, edge, boundary, ripple_scope)
        else {
            return (None, None, Vec::new());
        };
        let Some((t, _, c)) = project.find_clip(id) else {
            return (None, None, Vec::new());
        };
        let original_boundary = if edge == TrimEdge::Start {
            c.timeline_start
        } else {
            c.timeline_end()
        };
        if clamped == original_boundary {
            return (None, None, Vec::new());
        }
        let Ok((_trimmed_clips, delta)) =
            project.ripple_trim_clips_preview_in_scope(&targets, edge, clamped, ripple_scope)
        else {
            return (None, None, Vec::new());
        };
        let Some(mut group) =
            Self::ripple_trim_linked_overrides(project, id, edge, clamped, &targets)
        else {
            return (None, None, Vec::new());
        };
        if delta != 0 {
            group.extend(self.ripple_trim_shifted_overrides(
                project,
                &targets,
                c.timeline_end(),
                delta,
                ripple_scope,
                &t.id,
            ));
        }
        let preview = Some(PreviewOverride {
            video_fade: None,
            group,
            clip_id: id.clone(),
            source_start: c.timeline_start,
            target_track_id: t.id.clone(),
            timeline_start: c.timeline_start,
            trim: Some((edge, clamped)),
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        });
        let command = Some(if targets.len() == 1 {
            Cmd::RippleTrimClip {
                clip_id: id.clone(),
                edge,
                new_boundary: clamped,
                ripple_scope,
            }
        } else {
            Cmd::RippleTrimClips {
                clip_ids: targets,
                edge,
                new_boundary: clamped,
                ripple_scope,
            }
        });
        (command, preview, Vec::new())
    }

    pub(super) fn ripple_trim_linked_overrides(
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
        clamped: TimeUs,
        targets: &[ClipId],
    ) -> Option<Vec<PreviewOverride>> {
        let mut group = Vec::new();
        for target in targets {
            if target == id {
                continue;
            }
            let (target_track, _, target_clip) = project.find_clip(target)?;
            group.push(PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: Some((edge, clamped)),
                clip_id: target.clone(),
                source_start: target_clip.timeline_start,
                target_track_id: target_track.id.clone(),
                timeline_start: target_clip.timeline_start,
                position: None,
                scale: None,
                rotation: None,
                crop: None,
                fit: None,
            });
        }
        Some(group)
    }

    pub(super) fn ripple_trim_shifted_overrides(
        &self,
        project: &Project,
        targets: &[ClipId],
        cutoff: TimeUs,
        delta: TimeUs,
        ripple_scope: RippleScope,
        primary_track: &kerframe_core::TrackId,
    ) -> Vec<PreviewOverride> {
        let mut group = Vec::new();
        for track in &project.timeline.tracks {
            if track.locked
                || self.locked_tracks.contains(&track.id)
                || (ripple_scope == RippleScope::TrackOnly && &track.id != primary_track)
            {
                continue;
            }
            for other in &track.clips {
                if targets.contains(&other.id) || other.timeline_start < cutoff {
                    continue;
                }
                let Some(new_start) = other.timeline_start.checked_add(delta) else {
                    continue;
                };
                if new_start < 0 {
                    continue;
                }
                group.push(PreviewOverride {
                    video_fade: None,
                    group: Vec::new(),
                    trim: None,
                    clip_id: other.id.clone(),
                    source_start: other.timeline_start,
                    target_track_id: track.id.clone(),
                    timeline_start: new_start,
                    position: None,
                    scale: None,
                    rotation: None,
                    crop: None,
                    fit: None,
                });
            }
        }
        group
    }

    pub(super) fn direct_trim_motion(
        &self,
        project: &Project,
        id: &ClipId,
        edge: TrimEdge,
        boundary: TimeUs,
        independent: bool,
    ) -> (Option<Cmd>, Option<PreviewOverride>, Vec<Cmd>) {
        let targets = if independent || !self.link_selection {
            vec![id.clone()]
        } else {
            self.linked_trim_ids(project, id, edge)
        };
        let Some(clamped) = Self::clamp_trim_targets(project, &targets, edge, boundary) else {
            return (None, None, Vec::new());
        };
        let Some((t, _, c)) = project.find_clip(id) else {
            return (None, None, Vec::new());
        };
        let original_boundary = if edge == TrimEdge::Start {
            c.timeline_start
        } else {
            c.timeline_end()
        };
        if clamped == original_boundary {
            return (None, None, Vec::new());
        }
        let Ok(trimmed) = project.preview_trim(id, edge, clamped) else {
            return (None, None, Vec::new());
        };
        let mut group = Vec::new();
        let mut commands = Vec::with_capacity(targets.len());
        commands.push(Cmd::TrimClip {
            clip_id: id.clone(),
            edge,
            new_boundary: clamped,
        });
        for target in &targets {
            if target == id {
                continue;
            }
            let Some((partner_track, _, partner_clip)) = project.find_clip(target) else {
                return (None, None, Vec::new());
            };
            let Ok(partner_trimmed) = project.preview_trim(target, edge, clamped) else {
                return (None, None, Vec::new());
            };
            group.push(PreviewOverride {
                video_fade: None,
                group: Vec::new(),
                trim: Some((edge, clamped)),
                clip_id: target.clone(),
                source_start: partner_clip.timeline_start,
                target_track_id: partner_track.id.clone(),
                timeline_start: partner_trimmed.timeline_start,
                position: None,
                scale: None,
                rotation: None,
                crop: None,
                fit: None,
            });
            commands.push(Cmd::TrimClip {
                clip_id: target.clone(),
                edge,
                new_boundary: clamped,
            });
        }
        let preview = Some(PreviewOverride {
            video_fade: None,
            group,
            clip_id: id.clone(),
            source_start: c.timeline_start,
            target_track_id: t.id.clone(),
            timeline_start: trimmed.timeline_start,
            trim: Some((edge, clamped)),
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        });
        let command = Some(Cmd::TrimClip {
            clip_id: id.clone(),
            edge,
            new_boundary: clamped,
        });
        let extra_commands = commands.into_iter().skip(1).collect();
        (command, preview, extra_commands)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "trim overlay draws target outlines, shifted ghosts and snap guide in one canvas pass"
    )]
    pub(super) fn draw_trim_overlay(
        &self,
        frame: &mut canvas::Frame,
        v: &TimelineViewport,
        g: &TrackLayout,
        n: &kerframe_design::theme::NleTokens,
        clip_ids: &[ClipId],
        edge: TrimEdge,
        new_boundary: TimeUs,
        ripple: bool,
        ripple_scope: RippleScope,
    ) {
        let project = self.snapshot.project();
        let ripple_preview = if ripple {
            project
                .ripple_trim_clips_preview_in_scope(clip_ids, edge, new_boundary, ripple_scope)
                .ok()
        } else {
            None
        };
        for target in clip_ids {
            let Some((track_index, original)) = project
                .timeline
                .tracks
                .iter()
                .enumerate()
                .find_map(|(index, track)| {
                    track
                        .clips
                        .iter()
                        .find(|clip| &clip.id == target)
                        .map(|clip| (index, clip))
                })
            else {
                continue;
            };
            let (start, end) = if let Some((trimmed, _)) = &ripple_preview {
                if let Some((_, trimmed)) = trimmed.iter().find(|(id, _)| id == target) {
                    (
                        trimmed.timeline_start,
                        trimmed.timeline_start.saturating_add(trimmed.duration),
                    )
                } else {
                    continue;
                }
            } else {
                match edge {
                    TrimEdge::Start => (new_boundary, original.timeline_end()),
                    TrimEdge::End => (original.timeline_start, new_boundary),
                }
            };
            let x0 = v.time_to_x(start).max(0.0);
            let x1 = v.time_to_x(end).min(frame.width());
            let (top, bottom) = g.clip_vertical_range(track_index);
            if x1 > x0 {
                let rect = Rectangle {
                    x: x0,
                    y: top.clamp(0.0, frame.height()),
                    width: x1 - x0,
                    height: (bottom - top).max(0.0),
                };
                frame.fill_rectangle(
                    rect.position(),
                    rect.size(),
                    n.selection_ring.to_iced().scale_alpha(0.16),
                );
                frame.stroke_rectangle(
                    rect.position(),
                    rect.size(),
                    canvas::Stroke::default()
                        .with_color(n.selection_ring.to_iced())
                        .with_width(2.0 * self.tokens.metrics.border_width),
                );
            }
        }
        if let Some((_, delta)) = &ripple_preview
            && *delta != 0
        {
            self.draw_ripple_shifted_ghosts(frame, v, g, project, clip_ids, *delta, ripple_scope);
        }
        frame.fill_rectangle(
            Point::new(v.time_to_x(new_boundary), 0.),
            Size::new(2. * g.scale, frame.height()),
            n.snap_guide.to_iced(),
        );
    }

    pub(super) fn draw_ripple_shifted_ghosts(
        &self,
        frame: &mut canvas::Frame,
        v: &TimelineViewport,
        g: &TrackLayout,
        project: &Project,
        clip_ids: &[ClipId],
        delta: TimeUs,
        ripple_scope: RippleScope,
    ) {
        let n = &self.tokens.nle;
        let Some(first) = clip_ids
            .first()
            .and_then(|id| project.find_clip(id))
            .map(|(_, _, clip)| clip)
        else {
            return;
        };
        let cutoff = first.timeline_end();
        let target_tracks: std::collections::BTreeSet<_> = clip_ids
            .iter()
            .filter_map(|id| project.find_clip(id).map(|(track, _, _)| track.id.clone()))
            .collect();
        for (other_index, track) in project.timeline.tracks.iter().enumerate() {
            if track.locked
                || self.locked_tracks.contains(&track.id)
                || (ripple_scope == RippleScope::TrackOnly && !target_tracks.contains(&track.id))
            {
                continue;
            }
            let (top, bottom) = g.clip_vertical_range(other_index);
            for other in &track.clips {
                if clip_ids.contains(&other.id) || other.timeline_start < cutoff {
                    continue;
                }
                let Some(new_start) = other.timeline_start.checked_add(delta) else {
                    continue;
                };
                if new_start < 0 {
                    continue;
                }
                let x0 = v.time_to_x(new_start).max(0.0);
                let x1 = v
                    .time_to_x(new_start.saturating_add(other.duration))
                    .min(frame.width());
                if x1 <= x0 {
                    continue;
                }
                let ghost = Rectangle {
                    x: x0,
                    y: top.clamp(0.0, frame.height()),
                    width: x1 - x0,
                    height: (bottom - top).max(0.0),
                };
                frame.fill_rectangle(ghost.position(), ghost.size(), n.work_area_fill.to_iced());
                frame.stroke_rectangle(
                    ghost.position(),
                    ghost.size(),
                    canvas::Stroke::default()
                        .with_color(n.linked_ring.to_iced())
                        .with_width(self.tokens.metrics.border_width),
                );
            }
        }
    }
}
