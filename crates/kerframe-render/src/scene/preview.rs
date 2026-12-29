//! Transient preview override placements, trim boundaries and video fades.

use kerframe_core::{
    Clip, ClipId, Crop, FitMode, Project, Rational, TimeUs, TrackId, TrackKind, Vec2,
};

/// Transient placement/geometry of a clip for the preview compositor.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewOverride {
    pub trim: Option<(kerframe_core::TrimEdge, TimeUs)>,
    pub clip_id: ClipId,
    /// Original start in the immutable snapshot, for binary lookup while dragging.
    pub source_start: TimeUs,
    pub target_track_id: TrackId,
    pub timeline_start: TimeUs,
    /// Transient video fade edge override for live fade-handle previews.
    pub video_fade: Option<(kerframe_core::TrimEdge, TimeUs)>,
    /// Additional selected clips moved together with the primary placement.
    pub group: Vec<PreviewOverride>,
    /// Transient sampled transform overrides for on-canvas gizmo drags.
    pub position: Option<Vec2>,
    pub scale: Option<f32>,
    pub rotation: Option<f32>,
    pub crop: Option<Crop>,
    pub fit: Option<FitMode>,
}

impl PreviewOverride {
    /// Rounded frame timestamp sampled for a transient trim preview.
    ///
    /// The preview renderer quantizes `playhead_us` to `frame_to_us_round`, so the returned
    /// timestamp is already on that grid: the first frame at or after a start boundary and the
    /// last frame strictly before an end boundary.
    pub fn boundary_frame(&self, fps: Rational) -> Option<TimeUs> {
        self.trim.map(|(edge, t)| {
            if edge == kerframe_core::TrimEdge::End {
                let frame = fps.us_to_rounded_frame_floor(t.saturating_sub(1).max(0));
                fps.frame_to_us_round(frame).max(0)
            } else {
                let t = t.max(0);
                let frame = fps.us_to_rounded_frame_floor(t);
                let boundary = fps.frame_to_us_round(frame);
                if boundary >= t {
                    boundary
                } else {
                    fps.frame_to_us_round(frame.saturating_add(1))
                }
            }
        })
    }
    pub(super) fn resolve<'a>(
        &self,
        project: &'a Project,
    ) -> Option<(&'a Clip, TrackKind, TrackKind)> {
        if self.timeline_start < 0 {
            return None;
        }
        let (_, target) = project.find_track(&self.target_track_id)?;
        project.timeline.tracks.iter().find_map(|track| {
            let index = track
                .clips
                .partition_point(|clip| clip.timeline_start < self.source_start);
            let clip = track.clips.get(index)?;
            (clip.timeline_start == self.source_start
                && clip.id == self.clip_id
                && self.timeline_start.checked_add(clip.duration).is_some())
            .then_some((clip.as_ref(), track.kind, target.kind))
        })
    }

    fn affects_preview_single(&self, project: &Project, paused_frame_us: Option<TimeUs>) -> bool {
        let Some((clip, source, target)) = self.resolve(project) else {
            return false;
        };
        let visible = |kind, start: TimeUs| {
            kind != TrackKind::Audio
                && paused_frame_us
                    .is_none_or(|time| (start..start.saturating_add(clip.duration)).contains(&time))
        };
        clip.enabled && (visible(source, self.source_start) || visible(target, self.timeline_start))
    }

    /// Returns the primary placement followed by every group placement in depth-first order.
    ///
    /// Group nesting is flattened once here so scene preparation, preview cache hashing and
    /// `affects_preview` all observe the same placement list.
    pub fn placements(&self) -> impl Iterator<Item = &PreviewOverride> {
        let mut stack = vec![self];
        std::iter::from_fn(move || {
            let next = stack.pop()?;
            stack.extend(next.group.iter().rev());
            Some(next)
        })
    }

    /// During playback the worker can reach either interval before the next UI event.
    /// A paused preview only needs the override for its quantized frame time.
    #[must_use]
    pub fn affects_preview(&self, project: &Project, paused_frame_us: Option<TimeUs>) -> bool {
        self.placements()
            .any(|placement| placement.affects_preview_single(project, paused_frame_us))
    }
}

#[cfg(test)]
pub(super) fn video_fade_factor(clip: &Clip, local_time: TimeUs) -> f32 {
    video_fade_factor_with_override(clip, local_time, None)
}

pub(super) fn video_fade_factor_with_override(
    clip: &Clip,
    local_time: TimeUs,
    fade_override: Option<(kerframe_core::TrimEdge, TimeUs)>,
) -> f32 {
    let (fade_in_us, fade_out_us) = match fade_override {
        Some((kerframe_core::TrimEdge::Start, duration)) => {
            (duration.max(0), clip.video_fade_out_us)
        }
        Some((kerframe_core::TrimEdge::End, duration)) => (clip.video_fade_in_us, duration.max(0)),
        None => (clip.video_fade_in_us, clip.video_fade_out_us),
    };
    let mut factor = 1.0_f32;
    if fade_in_us > 0 {
        let progress = (local_time.max(0) as f64 / fade_in_us as f64).clamp(0.0, 1.0) as f32;
        factor *= progress;
    }
    if fade_out_us > 0 {
        let remaining = clip.duration.saturating_sub(local_time).max(0);
        let progress = (remaining as f64 / fade_out_us as f64).clamp(0.0, 1.0) as f32;
        factor *= progress;
    }
    factor
}
