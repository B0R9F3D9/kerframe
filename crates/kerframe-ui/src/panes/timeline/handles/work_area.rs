//! Timeline work-area and marker handle interactions and drawing.

use super::{
    Cmd, Drag, MarkerId, Point, Project, Size, TimeUs, TimelineProgram, TimelineViewport,
    TrackLayout, canvas, snap_marker_time,
};

impl TimelineProgram<'_> {
    pub(crate) fn marker_at(
        &self,
        view: &TimelineViewport,
        p: Point,
    ) -> Option<&kerframe_core::Marker> {
        let scale = self.tokens.ui_scale.max(0.25);
        let radius = 7.0 * scale;
        let project = self.snapshot.project();
        let markers = &project.timeline.markers;
        let mut best: Option<(&kerframe_core::Marker, f32)> = None;
        for marker in markers {
            let distance = (view.time_to_x(marker.time_us) - p.x).abs();
            if distance <= radius && best.is_none_or(|(_, best_distance)| distance < best_distance)
            {
                best = Some((marker, distance));
            }
        }
        best.map(|(marker, _)| marker)
    }

    pub(super) fn marker_motion(
        &self,
        d: &Drag,
        id: &MarkerId,
        project: &Project,
        v: &TimelineViewport,
        p: Point,
    ) -> Option<Cmd> {
        let threshold = ((v.span_us() as f64) * 6. / f64::from(v.width.max(1.0))) as i64;
        let playhead = (self.playhead)();
        let raw = v.x_to_clamped_time(p.x);
        let target = if v.track_heights.snap_enabled() {
            snap_marker_time(project, id, Some(playhead), raw, threshold)
        } else {
            raw
        };
        d.marker_origin_us.and_then(|origin| {
            (target != origin).then_some(Cmd::MoveMarker {
                marker_id: id.clone(),
                time_us: target,
            })
        })
    }

    pub(super) fn range_motion(project: &Project, left: bool, boundary: TimeUs) -> Option<Cmd> {
        project.timeline.work_area.and_then(|(a, b)| {
            let range = if left {
                (boundary.min(b.saturating_sub(1)), b)
            } else {
                (a, boundary.max(a.saturating_add(1)))
            };
            (range != (a, b)).then_some(Cmd::SetWorkArea { range: Some(range) })
        })
    }

    pub(super) fn draw_work_area_strip(
        &self,
        frame: &mut canvas::Frame,
        v: &TimelineViewport,
        g: &TrackLayout,
        range: (TimeUs, TimeUs),
    ) {
        let n = &self.tokens.nle;
        let (a, b) = range;
        let (x, y) = (v.time_to_x(a), v.time_to_x(b));
        frame.fill_rectangle(
            Point::new(x, 0.0),
            Size::new((y - x).max(0.0), 4. * g.scale),
            n.work_area_fill.to_iced(),
        );
        for p in [x, y] {
            frame.fill_rectangle(
                Point::new(p - 2. * g.scale, 0.0),
                Size::new(4. * g.scale, 4. * g.scale),
                n.snap_guide.to_iced(),
            );
        }
    }
}
