use std::collections::BTreeSet;
use std::sync::Arc;

use iced::widget::canvas;
use iced::{Point, Rectangle, Size};
use kerframe_core::TrackKind;

use crate::panes::timeline::geometry::{TimelineGeometry, TimelineViewport, visible_clips};
use crate::panes::timeline::media::TimelineGpuFrame;
use kerframe_design::fonts;

use super::draw;
use super::draw::{badge_background_width, clip_badge_text, draw_move_overlay, timeline_label};
use super::handles;
use super::{TimelineHit, TimelineTool, hit_test_timeline};
use super::{TimelineMode, TimelineProgram, TimelineState, format_timecode_us, ruler_step_us};

impl<'a> TimelineProgram<'a> {
    pub(crate) fn draw_static_geometry(
        &self,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        self.cache.draw(renderer, bounds.size(), |frame| {
            self.draw_static(frame, &viewport)
        })
    }

    fn razor_warning(
        &self,
        viewport: &TimelineViewport,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<Rectangle> {
        if self.tool != TimelineTool::Razor {
            return None;
        }
        let p = cursor.position_in(bounds)?;
        let project = self.snapshot.project();
        let scale = self.tokens.ui_scale;
        let hit = hit_test_timeline(
            project,
            viewport,
            scale,
            p.x,
            p.y,
            bounds.height,
            &self.locked_tracks,
        );
        let TimelineHit::Clip { clip, .. } = hit else {
            return None;
        };
        let (_, at) = hit.split_target(project.canvas.fps)?;
        let geometry = TimelineGeometry::new(viewport, scale);
        let index = geometry.track_index_at_y(p.y);
        let track = project.timeline.tracks.get(index)?;
        if track.kind != TrackKind::Audio
            || track.mute
            || !self.media.as_ref()?.audible_cut(clip, at)
        {
            return None;
        }

        let (top, bottom) = geometry.clip_content_range(index);
        let width = self.tokens.metrics.border_width * scale;
        (bottom > top).then_some(Rectangle {
            x: viewport.time_to_x(at) - width * 0.5,
            y: top,
            width,
            height: bottom - top,
        })
    }

    pub(crate) fn draw_overlay_geometry(
        &self,
        state: &TimelineState,
        renderer: &iced::Renderer,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        let mut overlay = canvas::Frame::new(renderer, bounds.size());
        if let Some(drag) = &state.clip_drag
            && self.allows_clip_drag(drag)
            && !drag.is_stale(self.snapshot.revision(), self.snapshot.identity())
            && let Some(candidate) = &drag.candidate
        {
            draw_move_overlay(
                &mut overlay,
                bounds.size(),
                &viewport,
                &self.tokens,
                self.snapshot.project(),
                drag,
                candidate,
                &self.selected,
            );
        }
        self.draw_volume_lines(&mut overlay, &viewport, state);
        self.draw_handles(&mut overlay, &viewport, state);
        if let Some(rect) = self.razor_warning(&viewport, bounds, cursor) {
            overlay.fill_rectangle(
                rect.position(),
                rect.size(),
                self.tokens.ui.warning.to_iced(),
            );
        }
        if let Some(marquee) = state.marquee
            && marquee.exceeded_threshold(self.tokens.ui_scale)
        {
            let (x0, y0, x1, y1) = marquee.rect_bounds();
            let rect_x = x0.clamp(0.0, bounds.width);
            let rect_y = y0.clamp(0.0, bounds.height);
            let rect_w = x1.clamp(0.0, bounds.width) - rect_x;
            let rect_h = y1.clamp(0.0, bounds.height) - rect_y;
            if rect_w > 0.0 && rect_h > 0.0 {
                overlay.fill_rectangle(
                    Point::new(rect_x, rect_y),
                    Size::new(rect_w, rect_h),
                    self.tokens.nle.selection_ring.to_iced().scale_alpha(0.12),
                );
                overlay.stroke_rectangle(
                    Point::new(rect_x, rect_y),
                    Size::new(rect_w, rect_h),
                    canvas::Stroke::default()
                        .with_color(self.tokens.nle.selection_ring.to_iced())
                        .with_width(self.tokens.metrics.border_width),
                );
            }
        }
        if let Some(drag) = &state.handle
            && let handles::Handle::Marker(id) = &drag.handle
            && let Some(kerframe_core::EditCommand::MoveMarker { time_us, .. }) = &drag.command
            && let Some((_, marker)) = self.snapshot.project().find_marker(id)
        {
            let x = viewport.time_to_x(*time_us);
            let color = draw::marker_color(&self.tokens, marker.color).to_iced();
            let (top, flag_width, flag_height) = draw::marker_flag_geometry(&self.tokens);
            overlay.fill_rectangle(
                Point::new(x, top),
                Size::new(
                    self.tokens.metrics.border_width.max(0.5),
                    (bounds.height - top).max(0.0),
                ),
                color.scale_alpha(0.85),
            );
            let path = canvas::Path::new(|builder| {
                builder.move_to(Point::new(x, top));
                builder.line_to(Point::new(x + flag_width, top));
                builder.line_to(Point::new(x, top + flag_height));
                builder.close();
            });
            overlay.fill(&path, color);
        }
        let playhead_x = viewport.time_to_x((self.playhead)());
        if (0.0..=bounds.width).contains(&playhead_x) {
            overlay.fill_rectangle(
                Point::new(playhead_x - 0.5, 0.0),
                Size::new(1.0, bounds.height),
                self.tokens.nle.playhead.to_iced(),
            );
        }
        overlay.into_geometry()
    }

    pub(crate) fn label_geometry(
        &self,
        renderer: &iced::Renderer,
        bounds: Rectangle,
    ) -> canvas::Geometry {
        let viewport = self.viewport_for_bounds(bounds);
        if let Some(cache) = self.label_cache {
            cache.draw(renderer, bounds.size(), |frame| {
                self.draw_clip_foreground(frame, &viewport)
            })
        } else {
            let mut frame = canvas::Frame::new(renderer, bounds.size());
            self.draw_clip_foreground(&mut frame, &viewport);
            frame.into_geometry()
        }
    }

    pub(crate) fn gpu_frame(&self, bounds: Rectangle) -> Option<Arc<TimelineGpuFrame>> {
        if self.mode == TimelineMode::RulerOnly {
            return None;
        }
        let media = self.media.as_ref()?;
        let viewport = self.viewport_for_bounds(bounds);
        Some(media.build_gpu_frame(
            &self.snapshot,
            &self.tokens,
            &viewport,
            bounds.width,
            bounds.height,
        ))
    }

    pub(crate) fn draw_clip_foreground(
        &self,
        frame: &mut canvas::Frame,
        viewport: &TimelineViewport,
    ) {
        let size = frame.size();
        let tokens = &self.tokens;
        let project = self.snapshot.project();
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let scale = geometry.scale;
        if self.mode != TimelineMode::RulerOnly {
            let selected_link_groups: BTreeSet<_> = self
                .selected
                .iter()
                .filter_map(|id| project.find_clip(id))
                .filter_map(|(_, _, clip)| clip.link_group.clone())
                .collect();
            for (track_index, track) in project.timeline.tracks.iter().enumerate() {
                let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
                if clip_bottom <= 0.0 || clip_top >= size.height {
                    continue;
                }
                for clip in visible_clips(track, viewport.start_us, viewport.end_us) {
                    let x0 = viewport.time_to_x(clip.timeline_start);
                    let x1 = viewport.time_to_x(clip.timeline_end());
                    let visible_x0 = x0.max(0.0);
                    let visible_x1 = x1.min(size.width);
                    let rect_width = (visible_x1 - visible_x0).max(0.0);
                    if rect_width <= 0.0 {
                        continue;
                    }
                    let rect = Rectangle {
                        x: visible_x0,
                        y: clip_top,
                        width: rect_width,
                        height: (clip_bottom - clip_top).max(0.0),
                    };
                    draw::draw_clip_frame(
                        frame,
                        rect,
                        tokens,
                        track,
                        clip,
                        &self.selected,
                        &selected_link_groups,
                    );
                    let plate_height = geometry
                        .clip_header_height()
                        .min((clip_bottom - clip_top).max(0.0));
                    frame.fill_rectangle(
                        Point::new(visible_x0, clip_top),
                        Size::new(rect_width, plate_height),
                        tokens.ui.bg_base.to_iced().scale_alpha(0.72),
                    );
                    if self.show_clip_badges {
                        let badge_text = clip_badge_text(project, clip, &self.proxy_assets);
                        let badge_area = (rect_width - 8.0 * scale).max(0.0);
                        let badge_height = 14.0 * scale;
                        let badge_y = (clip_bottom - badge_height - 4.0 * scale).max(clip_top);
                        if let Some(s) = timeline_label(&badge_text, badge_area, scale) {
                            let mut badge = canvas::Text::from(s);
                            let badge_x = visible_x0 + 4.0 * scale;
                            let badge_width =
                                badge_background_width(&badge.content, rect_width, scale);
                            badge.position =
                                Point::new(badge_x + 2.0 * scale, badge_y + 2.0 * scale);
                            badge.size = (10.0 * scale).into();
                            badge.color = tokens.ui.text_primary.to_iced();
                            badge.font = fonts::GEIST_MONO;
                            frame.fill_rectangle(
                                Point::new(badge_x, badge_y),
                                Size::new(badge_width, badge_height),
                                tokens.nle.badge_bg.to_iced(),
                            );
                            frame.fill_text(badge);
                        }
                    }
                    if self.agent_clips.is_some_and(|ids| ids.contains(&clip.id)) {
                        draw::agent_outline(frame, rect, tokens);
                    }
                    let Some(name) = timeline_label(
                        clip.id.as_str(),
                        (rect_width - 8.0 * scale).max(0.0),
                        scale,
                    ) else {
                        continue;
                    };
                    let mut label = canvas::Text::from(name);
                    label.position = Point::new(visible_x0 + 12.0 * scale, clip_top + 1.5 * scale);
                    label.color = tokens.ui.text_primary.to_iced();
                    label.size = (11.0 * scale).into();
                    label.font = fonts::GEIST_MONO;
                    frame.fill_text(label);
                }
            }
        }
        draw::draw_markers(
            frame,
            viewport,
            tokens,
            project,
            self.mode,
            geometry.ruler_height,
            size,
        );
    }

    pub(crate) fn draw_ruler(
        &self,
        frame: &mut canvas::Frame,
        viewport: &TimelineViewport,
        geometry: &TimelineGeometry,
        size: Size,
    ) {
        let tokens = &self.tokens;
        let scale = geometry.scale;
        let ruler_height = geometry.ruler_height;
        let ruler_color = tokens.nle.ruler_tick.to_iced();
        if self.mode != TimelineMode::TracksOnly && ruler_height > 0.0 {
            frame.fill_rectangle(
                Point::ORIGIN,
                Size::new(size.width, ruler_height),
                tokens.ui.bg_panel.to_iced(),
            );
            let tick_step = ruler_step_us(viewport, scale);
            let mut tick = viewport
                .start_us
                .saturating_add((tick_step - viewport.start_us % tick_step) % tick_step);
            while tick <= viewport.end_us {
                let x = viewport.time_to_x(tick);
                frame.fill_rectangle(
                    Point::new(x, ruler_height - 6.0 * scale),
                    Size::new(1.0, 6.0 * scale),
                    ruler_color,
                );
                if x + 88.0 * scale <= size.width {
                    let mut label = canvas::Text::from(format_timecode_us(tick));
                    label.position = Point::new(x + 4.0 * scale, 5.0 * scale);
                    label.color = tokens.nle.ruler_text.to_iced();
                    label.size = (11.0 * scale).into();
                    label.font = fonts::GEIST_MONO;
                    label.max_width = 84.0 * scale;
                    frame.fill_text(label);
                }
                let Some(next) = tick.checked_add(tick_step) else {
                    break;
                };
                tick = next;
            }
        }
    }

    pub(crate) fn draw_static(&self, frame: &mut canvas::Frame, viewport: &TimelineViewport) {
        let size = frame.size();
        let tokens = &self.tokens;
        let background = tokens.ui.bg_base.to_iced();
        frame.fill_rectangle(Point::ORIGIN, size, background);

        let project = self.snapshot.project();
        let geometry = TimelineGeometry::new(viewport, tokens.ui_scale);
        let scale = geometry.scale;
        self.draw_ruler(frame, viewport, &geometry, size);
        if self.mode == TimelineMode::RulerOnly {
            return;
        }

        for (track_index, track) in project.timeline.tracks.iter().enumerate() {
            let y = geometry.track_top(track_index);
            if y >= size.height {
                continue;
            }
            let height = geometry.track_height_at(track_index);
            frame.fill_rectangle(
                Point::new(0.0, y),
                Size::new(size.width, 1.0),
                tokens.ui.border_subtle.to_iced(),
            );
            let track_tint = if track.mute {
                tokens.ui.bg_surface.to_iced()
            } else if track_index % 2 == 0 {
                tokens.ui.bg_base.to_iced()
            } else {
                tokens.ui.bg_panel.to_iced()
            };
            frame.fill_rectangle(
                Point::new(0.0, y + 1.0),
                Size::new(size.width, (height - 1.0).max(0.0)),
                track_tint,
            );
            let visible = visible_clips(track, viewport.start_us, viewport.end_us);
            for clip in visible {
                let x0 = viewport.time_to_x(clip.timeline_start);
                let x1 = viewport.time_to_x(clip.timeline_end());
                let visible_x0 = x0.max(0.0);
                let visible_x1 = x1.min(size.width);
                let rect_width = (visible_x1 - visible_x0).max(0.0);
                if rect_width <= 0.0 {
                    continue;
                }
                let is_text = clip.is_text();
                let fill_hex = if is_text {
                    tokens.nle.clip_text_bg
                } else if track.kind == TrackKind::Audio {
                    tokens.nle.clip_audio_bg
                } else {
                    tokens.nle.clip_video_bg
                };
                let (clip_top, clip_bottom) = geometry.clip_vertical_range(track_index);
                let rect = Rectangle {
                    x: visible_x0,
                    y: clip_top,
                    width: rect_width,
                    height: (clip_bottom - clip_top).max(0.0),
                };
                let fill = if clip.enabled {
                    fill_hex.to_iced()
                } else {
                    fill_hex.to_iced().scale_alpha(0.4)
                };
                frame.fill_rectangle(rect.position(), rect.size(), fill);
            }
            if geometry.track_heights.divider(track_index) {
                frame.fill_rectangle(
                    Point::new(0., y),
                    Size::new(size.width, 2. * scale),
                    tokens.ui.border_strong.to_iced(),
                );
            }
        }
    }
}
