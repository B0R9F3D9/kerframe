use std::collections::BTreeSet;

use iced::mouse::ScrollDelta;
use iced::widget::canvas;
use iced::{Point, Rectangle};

use kerframe_core::{ClipId, Project, TrackId};

use super::handles;
use super::marquee;
use super::move_drag;
use super::move_drag::ClipDrag;
use super::{
    TimelineGeometry, TimelineHit, TimelineMessage, TimelineMode, TimelineProgram, TimelineState,
    TimelineTool, TimelineViewport, clamp_point_to_bounds, clip_drag_pointer, hit_test_timeline,
    nearest_frame_boundary_us, scrub_time_us,
};
use kerframe_session::playback::preview_control::InteractiveEditKind;

impl<'a> TimelineProgram<'a> {
    pub(crate) fn invalid_move(&self, drag: &ClipDrag) -> bool {
        drag.is_stale(self.snapshot.revision(), self.snapshot.identity())
            || !self.allows_clip_drag(drag)
            || (!drag.is_duplicate() && self.locked_tracks.contains(&drag.source_track_id))
            || drag.edit.is_some_and(|token| {
                self.preview_controller
                    .as_ref()
                    .is_none_or(|c| !c.is_edit_active(token))
            })
    }

    pub(crate) fn cancel_move_drag(&self, drag: &ClipDrag, submit_base: bool) {
        if let (Some(controller), Some(edit)) = (&self.preview_controller, drag.edit) {
            controller.finish_move_edit(edit, submit_base);
        }
    }

    pub(crate) fn begin_scrub<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        origin: Point,
    ) -> canvas::Action<Message> {
        let time = scrub_time_us(viewport, bounds.width, rel_x);
        state.scrubbing = true;
        state.resume_after_scrub = (self.is_playing)();
        state.scrub_dragged = false;
        state.scrub_origin = Some(origin);
        state.pending_cursor = None;
        if let Some(controller) = &self.preview_controller {
            let token = controller.begin_interactive_edit(
                InteractiveEditKind::Scrub,
                self.snapshot.identity(),
                self.snapshot.revision(),
            );
            state.scrub_edit = Some(token);
            controller.scrub_begin(token, time);
        } else {
            state.scrub_edit = None;
        }
        canvas::Action::request_redraw().and_capture()
    }

    pub(crate) fn handle_razor_press<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        rel_y: f32,
    ) -> canvas::Action<Message> {
        let hit = hit_test_timeline(
            self.snapshot.project(),
            viewport,
            self.tokens.ui_scale,
            rel_x,
            rel_y,
            bounds.height,
            &self.locked_tracks,
        );
        if matches!(hit, TimelineHit::Ruler) {
            return self.begin_scrub(
                state,
                bounds,
                viewport,
                rel_x,
                Point::new(bounds.x + rel_x, bounds.y + rel_y),
            );
        }
        if let Some((clip_id, at_us)) = hit.split_target(self.snapshot.project().canvas.fps) {
            let message = if state.ctrl || !self.link_selection {
                Message::split_clip_independent(clip_id.clone(), at_us)
            } else {
                Message::split_clip(clip_id.clone(), at_us)
            };
            if let Some(message) = message {
                return canvas::Action::publish(message).and_capture();
            }
        }
        canvas::Action::capture()
    }

    pub(crate) fn handle_move_press<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        viewport: &TimelineViewport,
        rel_x: f32,
        rel_y: f32,
    ) -> canvas::Action<Message> {
        let project = self.snapshot.project();
        let empty_locked = BTreeSet::new();
        let locked = if state.alt {
            &empty_locked
        } else {
            &self.locked_tracks
        };
        let hit = hit_test_timeline(
            project,
            viewport,
            self.tokens.ui_scale,
            rel_x,
            rel_y,
            bounds.height,
            locked,
        );
        match hit {
            TimelineHit::Ruler => self.begin_scrub(
                state,
                bounds,
                viewport,
                rel_x,
                Point::new(bounds.x + rel_x, bounds.y + rel_y),
            ),
            TimelineHit::Clip { clip, time_us } => {
                let geometry = TimelineGeometry::new(viewport, self.tokens.ui_scale);
                let Some(track_index) =
                    move_drag::exact_track_index(rel_y, &geometry, project.timeline.tracks.len())
                else {
                    return canvas::Action::capture();
                };
                let Some(track) = project.timeline.tracks.get(track_index) else {
                    return canvas::Action::capture();
                };
                if track.locked && !state.alt {
                    return canvas::Action::capture();
                }
                let edit = self.preview_controller.as_ref().map(|controller| {
                    controller.begin_interactive_edit(
                        if state.alt {
                            InteractiveEditKind::DuplicateClips
                        } else {
                            InteractiveEditKind::MoveClip
                        },
                        self.snapshot.identity(),
                        self.snapshot.revision(),
                    )
                });
                let independent = state.ctrl && !state.shift;
                let group_ids = self.move_group_ids(project, state, independent, clip);
                state.clip_drag = Some(ClipDrag {
                    base_revision: self.snapshot.revision(),
                    base_identity: self.snapshot.identity(),
                    edit,
                    duplicate: state.alt,
                    independent,
                    group_ids,
                    clip_id: clip.id.clone(),
                    source_track_id: track.id.clone(),
                    source_track_index: track_index,
                    source_track_kind: track.kind,
                    source_start: clip.timeline_start,
                    duration: clip.duration,
                    grab_offset_us: time_us
                        .saturating_sub(clip.timeline_start)
                        .clamp(0, clip.duration.max(0)),
                    press_x: rel_x,
                    press_y: rel_y,
                    clip_is_text: clip.is_text(),
                    last_position: Point::new(bounds.x + rel_x, bounds.y + rel_y),
                    candidate: None,
                });
                canvas::Action::capture()
            }
            TimelineHit::Empty => {
                state.marquee = Some(marquee::MarqueeDrag {
                    origin: Point::new(rel_x, rel_y),
                    current: Point::new(rel_x, rel_y),
                    additive: false,
                });
                canvas::Action::request_redraw().and_capture()
            }
            TimelineHit::LockedTrack { .. } | TimelineHit::Outside => canvas::Action::capture(),
        }
    }
    pub(crate) fn move_group_ids(
        &self,
        project: &Project,
        state: &TimelineState,
        independent: bool,
        clip: &kerframe_core::Clip,
    ) -> BTreeSet<ClipId> {
        let mut group_ids = BTreeSet::new();
        if !state.alt && !independent && self.selected.contains(&clip.id) && self.selected.len() > 1
        {
            group_ids.extend(self.selected.iter().cloned());
        } else {
            group_ids.insert(clip.id.clone());
        }
        if self.link_selection
            && !state.alt
            && !independent
            && let Some(group) = &clip.link_group
        {
            for other_track in &project.timeline.tracks {
                if other_track.locked || self.locked_tracks.contains(&other_track.id) {
                    continue;
                }
                for other in &other_track.clips {
                    if other.link_group.as_ref() == Some(group) {
                        group_ids.insert(other.id.clone());
                    }
                }
            }
        }
        group_ids
    }

    pub(crate) fn update_clip_drag_cursor(
        &self,
        state: &mut TimelineState,
        position: Point,
        bounds: Rectangle,
    ) {
        let Some(mut drag) = state.clip_drag.take() else {
            return;
        };
        let position = clip_drag_pointer(position, bounds);
        let rel_x = position.x - bounds.x;
        let rel_y = position.y - bounds.y;
        if drag.candidate.is_none() && !drag.exceeds_threshold(rel_x, rel_y, self.tokens.ui_scale) {
            state.clip_drag = Some(drag);
            return;
        }
        let project = self.snapshot.project();
        let Some((_, source_clip)) = move_drag::locate_drag_clip(project, &drag) else {
            self.cancel_move_drag(&drag, true);
            return;
        };
        let viewport = self.viewport_for_bounds(bounds);
        let candidate = move_drag::compute_clip_move(
            project,
            &viewport,
            self.tokens.ui_scale,
            &self.locked_tracks,
            &project.timeline.markers,
            (self.playhead)(),
            &drag,
            source_clip,
            &self.selected,
            rel_x,
            rel_y,
        );
        let changed = drag.candidate.as_ref() != Some(&candidate);
        let edit = drag.edit;
        drag.last_position = position;
        drag.candidate = Some(candidate);
        state.clip_drag = Some(drag);
        if changed
            && let (Some(controller), Some(token), Some(drag)) =
                (&self.preview_controller, edit, state.clip_drag.as_ref())
        {
            let preview = drag
                .candidate
                .as_ref()
                .and_then(|candidate| move_drag::preview_override_for(drag, candidate, project));
            controller.move_preview(token, preview);
        }
    }

    pub(crate) fn take_bounds_message<Message: TimelineMessage>(
        state: &mut TimelineState,
        bounds: Rectangle,
    ) -> Option<Message> {
        let key = (bounds.width.to_bits(), bounds.height.to_bits());
        if bounds.width > 0.0 && bounds.height > 0.0 && state.last_bounds != Some(key) {
            state.last_bounds = Some(key);
            return Message::timeline_bounds_changed(bounds.width, bounds.height);
        }
        None
    }

    pub(crate) fn process_pending_cursor(&self, state: &mut TimelineState, bounds: Rectangle) {
        let Some(position) = state.pending_cursor.take() else {
            return;
        };
        let position = clamp_point_to_bounds(position, bounds);
        let rel = Point::new(position.x - bounds.x, position.y - bounds.y);
        if let Some(d) = state.handle.as_mut() {
            self.handle_motion(d, rel, bounds);
            return;
        }
        if state.clip_drag.is_some() {
            self.update_clip_drag_cursor(state, position, bounds);
            return;
        }
        if let Some(marquee) = state.marquee.as_mut() {
            marquee.current = Point::new(position.x - bounds.x, position.y - bounds.y);
            return;
        }
        if state.scrubbing {
            let threshold = 3.0 * self.tokens.ui_scale;
            let exceeds = state.scrub_origin.is_none_or(|origin| {
                (position.x - origin.x).abs() > threshold
                    || (position.y - origin.y).abs() > threshold
            });
            if !state.scrub_dragged && !exceeds {
                return;
            }
            state.scrub_dragged = true;
            let viewport = self.viewport_for_bounds(bounds);
            let time = scrub_time_us(&viewport, bounds.width, rel.x);
            if let (Some(controller), Some(token)) = (&self.preview_controller, state.scrub_edit) {
                controller.scrub_update(token, time);
            }
        }
    }

    pub(crate) fn finish_clip_drag_release<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        cursor: iced::mouse::Cursor,
        bounds: Rectangle,
    ) -> canvas::Action<Message> {
        let pending = state.pending_cursor.take();
        let Some(mut drag) = state.clip_drag.take() else {
            return canvas::Action::capture();
        };
        if self.invalid_move(&drag) {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        let raw_position = match cursor {
            iced::mouse::Cursor::Unavailable => pending,
            _ => cursor.position().or(pending),
        };
        let Some(raw_position) = raw_position else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let position = clip_drag_pointer(raw_position, bounds);
        if drag.candidate.is_none()
            && !drag.exceeds_threshold(
                position.x - bounds.x,
                position.y - bounds.y,
                self.tokens.ui_scale,
            )
        {
            self.cancel_move_drag(&drag, true);
            let message = if drag.independent {
                Message::select_toggle(drag.clip_id)
            } else {
                Message::select(Some(drag.clip_id))
            };
            return message.map_or_else(canvas::Action::capture, |m| {
                canvas::Action::publish(m).and_capture()
            });
        }
        let candidate = match self.resolve_release_candidate(&mut drag, bounds, position) {
            Ok(candidate) => candidate,
            Err(action) => return action,
        };
        if candidate.validity == move_drag::ClipMoveValidity::NewTrack {
            return self.release_new_track_move(&drag, &candidate);
        }
        let Some(target_track_id) = candidate
            .target_track_id
            .as_ref()
            .filter(|id| candidate.is_valid() && !self.locked_tracks.contains(*id))
        else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        if target_track_id == &drag.source_track_id && candidate.timeline_start == drag.source_start
        {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        if drag.is_duplicate() {
            return self.release_duplicate_move(&drag, &candidate);
        }
        if !drag.independent && drag.group_ids.len() > 1 {
            return self.release_group_move(&drag, &candidate);
        }
        if candidate.validity == move_drag::ClipMoveValidity::Overwrite {
            return self.release_overwrite_move(&drag, &candidate, target_track_id);
        }
        let Some(message) = Message::move_clip(
            drag.base_identity,
            drag.clip_id.clone(),
            target_track_id.clone(),
            candidate.timeline_start,
        ) else {
            self.cancel_move_drag(&drag, true);
            return canvas::Action::capture();
        };
        self.cancel_move_drag(&drag, false);
        canvas::Action::publish(message).and_capture()
    }

    pub(crate) fn resolve_release_candidate<Message: TimelineMessage>(
        &self,
        drag: &mut ClipDrag,
        bounds: Rectangle,
        position: Point,
    ) -> Result<move_drag::ClipMoveCandidate, canvas::Action<Message>> {
        if let Some(candidate) = drag
            .candidate
            .take()
            .filter(|_| position == drag.last_position)
        {
            return Ok(candidate);
        }
        let project = self.snapshot.project();
        let Some((_, source_clip)) = move_drag::locate_drag_clip(project, drag) else {
            self.cancel_move_drag(drag, true);
            return Err(canvas::Action::request_redraw().and_capture());
        };
        Ok(move_drag::compute_clip_move(
            project,
            &self.viewport_for_bounds(bounds),
            self.tokens.ui_scale,
            &self.locked_tracks,
            &project.timeline.markers,
            (self.playhead)(),
            drag,
            source_clip,
            &self.selected,
            position.x - bounds.x,
            position.y - bounds.y,
        ))
    }

    pub(crate) fn release_new_track_move<Message: TimelineMessage>(
        &self,
        drag: &ClipDrag,
        candidate: &move_drag::ClipMoveCandidate,
    ) -> canvas::Action<Message> {
        let Some(kind) = candidate.new_track_kind else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let Some(message) = Message::move_clip_to_new_track(
            drag.base_identity,
            drag.base_revision,
            drag.clip_id.clone(),
            kind,
            candidate.timeline_start,
        ) else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::capture();
        };
        self.cancel_move_drag(drag, false);
        canvas::Action::publish(message).and_capture()
    }

    pub(crate) fn release_duplicate_move<Message: TimelineMessage>(
        &self,
        drag: &ClipDrag,
        candidate: &move_drag::ClipMoveCandidate,
    ) -> canvas::Action<Message> {
        let Some(index) = candidate.target_track_index else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let ids = if self.selected.contains(&drag.clip_id) {
            self.selected.iter().cloned().collect()
        } else {
            vec![drag.clip_id.clone()]
        };
        let cmd = kerframe_core::EditCommand::DuplicateClips {
            clip_ids: ids,
            delta_us: candidate.timeline_start - drag.source_start,
            target_track_offset: index as i32 - drag.source_track_index as i32,
        };
        self.cancel_move_drag(drag, true);
        Message::edit(drag.base_identity, drag.base_revision, cmd)
            .map_or_else(canvas::Action::capture, |m| {
                canvas::Action::publish(m).and_capture()
            })
    }

    pub(crate) fn release_group_move<Message: TimelineMessage>(
        &self,
        drag: &ClipDrag,
        candidate: &move_drag::ClipMoveCandidate,
    ) -> canvas::Action<Message> {
        let project = self.snapshot.project();
        let Some(target_index) = candidate.target_track_index else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let offset = target_index as i64 - drag.source_track_index as i64;
        let delta = candidate.timeline_start - drag.source_start;
        let overwrite = candidate.validity == move_drag::ClipMoveValidity::Overwrite;
        let mut commands = Vec::with_capacity(drag.group_ids.len() * 2);
        if overwrite {
            commands.extend(
                drag.group_ids
                    .iter()
                    .cloned()
                    .map(|clip_id| kerframe_core::EditCommand::RemoveClip { clip_id }),
            );
        }
        let mut valid = true;
        for id in &drag.group_ids {
            let Some((source_track, _, clip)) = project.find_clip(id) else {
                valid = false;
                break;
            };
            let Some(source_index) = project
                .timeline
                .tracks
                .iter()
                .position(|track| track.id == source_track.id)
            else {
                valid = false;
                break;
            };
            let Ok(target_index) = usize::try_from(source_index as i64 + offset) else {
                valid = false;
                break;
            };
            let Some(target_track) = project.timeline.tracks.get(target_index) else {
                valid = false;
                break;
            };
            let Some(new_start) = clip.timeline_start.checked_add(delta) else {
                valid = false;
                break;
            };
            if overwrite {
                let mut copy = clip.clone();
                copy.timeline_start = new_start;
                commands.push(kerframe_core::EditCommand::OverwriteClip {
                    track_id: target_track.id.clone(),
                    clip: Box::new(copy),
                });
            } else {
                commands.push(kerframe_core::EditCommand::MoveClip {
                    clip_id: id.clone(),
                    target_track_id: target_track.id.clone(),
                    timeline_start: new_start,
                });
            }
        }
        if !valid || commands.is_empty() {
            self.cancel_move_drag(drag, true);
            return canvas::Action::request_redraw().and_capture();
        }
        let Some(message) = Message::move_clips(drag.base_identity, drag.base_revision, commands)
        else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::capture();
        };
        self.cancel_move_drag(drag, false);
        canvas::Action::publish(message).and_capture()
    }

    pub(crate) fn release_overwrite_move<Message: TimelineMessage>(
        &self,
        drag: &ClipDrag,
        candidate: &move_drag::ClipMoveCandidate,
        target_track_id: &TrackId,
    ) -> canvas::Action<Message> {
        let project = self.snapshot.project();
        let Some((_, _, clip)) = project.find_clip(&drag.clip_id) else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::request_redraw().and_capture();
        };
        let mut copy = clip.clone();
        copy.timeline_start = candidate.timeline_start;
        let commands = vec![
            kerframe_core::EditCommand::RemoveClip {
                clip_id: drag.clip_id.clone(),
            },
            kerframe_core::EditCommand::OverwriteClip {
                track_id: target_track_id.clone(),
                clip: Box::new(copy),
            },
        ];
        let Some(message) = Message::move_clips(drag.base_identity, drag.base_revision, commands)
        else {
            self.cancel_move_drag(drag, true);
            return canvas::Action::capture();
        };
        self.cancel_move_drag(drag, false);
        canvas::Action::publish(message).and_capture()
    }

    pub(crate) fn pan_action<M: TimelineMessage>(dx: f32, width: f32) -> canvas::Action<M> {
        if dx != 0.
            && let Some(message) =
                M::timeline_wheel(ScrollDelta::Pixels { x: dx, y: 0. }, 0., width)
        {
            return canvas::Action::publish(message);
        }
        canvas::Action::request_redraw()
    }
    pub(crate) fn handle_mouse<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        mouse_event: &iced::mouse::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        use iced::mouse::{Button, Event};
        if state.pan.is_some() {
            return Self::handle_pan_event(state, mouse_event, bounds, cursor);
        }
        if let Event::ButtonPressed(b) = mouse_event
            && (*b == Button::Middle || (*b == Button::Left && state.space_down))
            && !state.scrubbing
            && state.clip_drag.is_none()
            && state.handle.is_none()
            && state.marquee.is_none()
        {
            state.pan = Some((*b, cursor.position_over(bounds)?.x));
            return Some(canvas::Action::request_redraw().and_capture());
        }
        match mouse_event {
            Event::ButtonPressed(Button::Right) => self.handle_right_press(state, bounds, cursor),
            Event::CursorLeft => {
                if state.handle.is_some()
                    || state.clip_drag.is_some()
                    || state.scrubbing
                    || state.marquee.is_some()
                {
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::ButtonPressed(Button::Left) => self.handle_left_press(state, bounds, cursor),
            Event::CursorMoved { position } => {
                if state.handle.is_some()
                    || state.clip_drag.is_some()
                    || state.scrubbing
                    || state.marquee.is_some()
                {
                    let position = cursor.position().unwrap_or(*position + state.scroll_offset);
                    state.pending_cursor = Some(position);
                    return Some(canvas::Action::request_redraw().and_capture());
                }
                (self.tool == TimelineTool::Razor).then(canvas::Action::request_redraw)
            }
            Event::ButtonReleased(Button::Left) => {
                if state.handle.is_some() {
                    return self.release_active_handle(state, bounds, cursor);
                }
                if state.clip_drag.is_some() {
                    return Some(
                        self.finish_clip_drag_release(state, cursor, bounds)
                            .and_capture(),
                    );
                }
                if state.marquee.is_some() {
                    return self.release_marquee(state, bounds, cursor);
                }
                if state.scrubbing {
                    return self.release_scrub(state, bounds, cursor);
                }
                None
            }
            Event::WheelScrolled { delta } => {
                if let Some(position) = cursor.position_over(bounds) {
                    if let Some(message) =
                        Message::timeline_wheel(*delta, position.x - bounds.x, bounds.width)
                    {
                        return Some(canvas::Action::publish(message).and_capture());
                    }
                    return Some(canvas::Action::capture());
                }
                None
            }
            _ => None,
        }
    }

    pub(crate) fn handle_pan_event<Message: TimelineMessage>(
        state: &mut TimelineState,
        mouse_event: &iced::mouse::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        use iced::mouse::Event;
        let (button, last) = state.pan?;
        match mouse_event {
            Event::CursorMoved { position } => {
                state.pending_cursor = Some(*position);
                Some(canvas::Action::request_redraw().and_capture())
            }
            Event::ButtonReleased(b) if *b == button => {
                state.pan = None;
                let x = cursor
                    .position()
                    .or(state.pending_cursor.take())
                    .map_or(last, |p| p.x);
                Some(Self::pan_action(x - last, bounds.width).and_capture())
            }
            _ => Some(canvas::Action::capture()),
        }
    }

    pub(crate) fn handle_right_press<Message: TimelineMessage>(
        &self,
        state: &TimelineState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let p = cursor.position_over(bounds)?;
        let v = self.viewport_for_bounds(bounds);
        let project = self.snapshot.project();
        let rel_x = p.x - bounds.x;
        let rel_y = p.y - bounds.y;
        let hit = hit_test_timeline(
            project,
            &v,
            self.tokens.ui_scale,
            rel_x,
            rel_y,
            bounds.height,
            &BTreeSet::new(),
        );
        let geometry = TimelineGeometry::new(&v, self.tokens.ui_scale);
        if self.mode != TimelineMode::TracksOnly
            && rel_y < geometry.ruler_height
            && let Some(marker) = self.marker_at(&v, Point::new(rel_x, rel_y))
            && let Some(message) = Message::marker_menu(p - state.scroll_offset, marker.id.clone())
        {
            return Some(canvas::Action::publish(message).and_capture());
        }
        let raw_time = v.x_to_time(rel_x);
        let clip_time = nearest_frame_boundary_us(project.canvas.fps, raw_time);
        if let TimelineHit::Clip { clip, .. } = hit {
            return Message::menu(p - state.scroll_offset, Some(clip.id.clone()), clip_time)
                .map(|m| canvas::Action::publish(m).and_capture());
        }
        let track = (rel_y >= geometry.ruler_height && rel_x >= 0.0 && rel_x < v.width)
            .then(|| {
                project
                    .timeline
                    .tracks
                    .get(geometry.track_index_at_y(rel_y))
                    .map(|track| track.id.clone())
            })
            .flatten();
        if track.is_some()
            && let Some(message) = Message::empty_menu(p - state.scroll_offset, track, raw_time)
        {
            return Some(canvas::Action::publish(message).and_capture());
        }
        Message::menu(p - state.scroll_offset, None, clip_time)
            .map(|m| canvas::Action::publish(m).and_capture())
    }

    pub(crate) fn handle_left_press<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        state.pending_cursor = None;
        if state.clip_drag.is_some() {
            return Some(canvas::Action::capture());
        }
        let position = cursor.position_over(bounds)?;
        let rel_x = position.x - bounds.x;
        let rel_y = position.y - bounds.y;
        let viewport = self.viewport_for_bounds(bounds);
        let p = Point::new(rel_x, rel_y);
        let ctrl_trim = state.ctrl
            && !state.shift
            && self
                .handle_at(bounds, p)
                .is_some_and(|h| matches!(h, handles::Handle::Trim(..)));
        if !state.alt
            && (state.ctrl || state.shift)
            && self.tool != TimelineTool::Razor
            && !ctrl_trim
        {
            let project = self.snapshot.project();
            let hit = hit_test_timeline(
                project,
                &viewport,
                self.tokens.ui_scale,
                rel_x,
                rel_y,
                bounds.height,
                &BTreeSet::new(),
            );
            if let TimelineHit::Clip { clip, .. } = hit {
                if state.ctrl && !state.shift {
                    if !self.selected.contains(&clip.id) {
                        return Message::select_toggle(clip.id.clone()).map_or_else(
                            || Some(canvas::Action::capture()),
                            |m| Some(canvas::Action::publish(m).and_capture()),
                        );
                    }
                } else {
                    return Message::select_range(clip.id.clone()).map_or_else(
                        || Some(canvas::Action::capture()),
                        |m| Some(canvas::Action::publish(m).and_capture()),
                    );
                }
            } else if matches!(hit, TimelineHit::Empty) {
                state.marquee = Some(marquee::MarqueeDrag {
                    origin: p,
                    current: p,
                    additive: true,
                });
                return Some(canvas::Action::request_redraw().and_capture());
            }
        }
        if let Some(h) = self.handle_at(bounds, p)
            && let Some(mut d) = self.begin_handle(h, p)
        {
            d.ripple = state.alt && matches!(d.handle, handles::Handle::Trim(..));
            d.independent = state.ctrl && !state.shift;
            state.handle = Some(d);
            return Some(canvas::Action::capture());
        }
        Some(match self.tool {
            TimelineTool::Razor => self.handle_razor_press(state, bounds, &viewport, rel_x, rel_y),
            TimelineTool::Move => self.handle_move_press(state, bounds, &viewport, rel_x, rel_y),
        })
    }

    pub(crate) fn release_active_handle<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let mut d = state.handle.take()?;
        state.pending_cursor = None;
        let controller = self.preview_controller.as_ref()?;
        let volume_id = match &d.handle {
            handles::Handle::Volume(id, ..) => Some(id.clone()),
            _ => None,
        };
        let marker_origin_us = match &d.handle {
            handles::Handle::Marker(_) => d.marker_origin_us,
            _ => None,
        };
        if controller.is_edit_active(d.token) {
            let p = match cursor.position() {
                Some(raw) => {
                    let clamped = clamp_point_to_bounds(raw, bounds);
                    Point::new(clamped.x - bounds.x, clamped.y - bounds.y)
                }
                None => d.point,
            };
            if p != d.point {
                self.handle_motion(&mut d, p, bounds);
            }
            controller.finish_move_edit(d.token, true);
            let mut commands = Vec::new();
            if let Some(cmd) = d.command {
                commands.push(cmd);
            }
            commands.extend(d.extra_commands);
            if commands.is_empty() {
                if let Some(time_us) = marker_origin_us
                    && let Some(m) = Message::seek(time_us)
                {
                    return Some(canvas::Action::publish(m).and_capture());
                }
            } else if commands.len() == 1 {
                if let Some(m) =
                    Message::edit(d.token.identity, d.token.revision, commands.remove(0))
                {
                    return Some(canvas::Action::publish(m).and_capture());
                }
            } else if let Some(m) =
                Message::move_clips(d.token.identity, d.token.revision, commands)
            {
                return Some(canvas::Action::publish(m).and_capture());
            }
        }
        if let Some(id) = volume_id {
            controller.clear_clip_volume_preview(&id);
        }
        Some(canvas::Action::request_redraw().and_capture())
    }

    pub(crate) fn release_marquee<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let marquee = state.marquee.take()?;
        state.pending_cursor = None;
        let current = cursor
            .position()
            .map(|position| {
                let clamped = clamp_point_to_bounds(position, bounds);
                Point::new(clamped.x - bounds.x, clamped.y - bounds.y)
            })
            .unwrap_or(marquee.current);
        let mut marquee = marquee;
        marquee.current = current;
        let drag = marquee.exceeded_threshold(self.tokens.ui_scale);
        if drag {
            let viewport = self.viewport_for_bounds(bounds);
            let ids = marquee::clips_in_marquee(
                self.snapshot.project(),
                &viewport,
                self.tokens.ui_scale,
                &self.locked_tracks,
                marquee.origin,
                marquee.current,
            );
            if let Some(message) = Message::box_select(ids, marquee.additive) {
                return Some(canvas::Action::publish(message).and_capture());
            }
        } else if !marquee.additive
            && let Some(message) = Message::select(None)
        {
            return Some(canvas::Action::publish(message).and_capture());
        }
        Some(canvas::Action::request_redraw().and_capture())
    }

    pub(crate) fn release_scrub<Message: TimelineMessage>(
        &self,
        state: &mut TimelineState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        state.scrubbing = false;
        let resume = std::mem::take(&mut state.resume_after_scrub);
        let dragged = state.scrub_dragged;
        state.scrub_dragged = false;
        state.scrub_origin = None;
        let pending = state.pending_cursor.take();
        let raw = cursor.position().or(pending);
        let final_time = raw.map(|position| {
            let position = clamp_point_to_bounds(position, bounds);
            let viewport = self.viewport_for_bounds(bounds);
            scrub_time_us(&viewport, bounds.width, position.x - bounds.x)
        });
        if let Some(token) = state.scrub_edit.take()
            && let Some(controller) = &self.preview_controller
        {
            if dragged {
                controller.scrub_end(token, final_time, resume);
            } else {
                controller.scrub_end_click(token, final_time, resume);
            }
        }
        Some(canvas::Action::request_redraw().and_capture())
    }
}
