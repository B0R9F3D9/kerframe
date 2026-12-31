//! View composition and toolbar rendering.

pub(crate) mod browser;
pub(crate) mod chrome;
pub(crate) mod command_palette;
pub(crate) mod dialogs;
pub(crate) mod inspector_host;
pub(crate) mod shell;
pub(crate) mod telemetry;

use kerframe_design::icons::Icon;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::UiLayout;
use crate::app::Action;
use crate::app::App;
use crate::app::EditorLayoutMetrics;
use crate::app::Message;
use crate::app::PREVIEW_SCALES;
use crate::app::PanelKind;

use crate::app::SaveState;
use crate::app::SplitterKind;
use crate::app::TimelineKey;
use crate::app::TopMenu;
use crate::app::editor_layout_metrics;
use crate::app::importing;
use crate::app::project_is_empty;
use crate::app::scale_label;
use crate::modals::settings::SettingsMessage;
use crate::panes::browser as browser_pane;
use crate::panes::timeline::TimecodeProgram;
use crate::panes::timeline::TimelineMode;
use crate::panes::timeline::TimelineProgram;
use crate::panes::timeline::TimelineTool;
use crate::panes::timeline::TimelineWidget;
use crate::panes::timeline::geometry::TimelineViewport;
use crate::panes::viewport::MetersProgram;
use crate::panes::viewport::PlayerFrameState;
use crate::panes::viewport::PlayerProgram;
use crate::panes::viewport::overlay::{PlayerOverlayProgram, SafeZoneMode};
use iced::widget::column;
use iced::widget::{button, canvas, container, row, shader, space, stack, text};
use iced::{Alignment, Element, Fill, Length, Theme};
use kerframe_core::TimeUs;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::style::panel_container;
use kerframe_design::theme::iced_theme;
use kerframe_design::widgets::controls::{ButtonSize, ButtonVariant};
use kerframe_design::widgets::elided;
use kerframe_design::widgets::elided::ElidedText;
use kerframe_design::widgets::menu;

struct EditorScene {
    size: iced::Size,
    scale: f32,
    viewport: TimelineViewport,
    layout: UiLayout,
    metrics: EditorLayoutMetrics,
    transport_playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    timeline_playhead: Arc<dyn Fn() -> TimeUs + Send + Sync>,
    is_playing: Arc<dyn Fn() -> bool + Send + Sync>,
    needs_redraw: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl App {
    pub(crate) fn view<'a>(&'a self) -> Element<'a, Message> {
        let cache_changed = {
            let mut key = self.timeline_key.borrow_mut();
            let changed = key.as_ref().is_none_or(|previous| {
                previous.identity != self.snapshot.identity()
                    || previous.revision != self.snapshot.revision()
                    || previous.view != self.timeline_view
                    || previous.theme_generation != self.theme_generation
            });
            if changed {
                *key = Some(TimelineKey {
                    identity: self.snapshot.identity(),
                    revision: self.snapshot.revision(),
                    view: self.timeline_view,
                    theme_generation: self.theme_generation,
                });
            }
            changed
        };
        if cache_changed {
            self.clear_timeline_caches();
            self.timeline_label_cache.clear();
        }
        let base = iced::widget::responsive(move |size| self.editor_view(size));
        let base = self.overlay(base.into());
        let base = self.shell_overlays(base);
        let editor = crate::panes::inspector::color_picker_overlay(self, base);
        let drag_guard = canvas(browser_pane::list::DragOverlay {
            cursor_tracker: Arc::clone(&self.cursor_tracker),
            drag: self.browser.drag_handle(),
            tokens: &self.tokens,
        })
        .width(Fill)
        .height(Fill);
        let editor: Element<'_, Message> = iced::widget::stack![editor, drag_guard]
            .width(Fill)
            .height(Fill)
            .into();
        let editor = self.toast(editor);
        if self.palette.open {
            iced::widget::stack![editor, self.palette_view()]
                .width(Fill)
                .height(Fill)
                .into()
        } else {
            editor
        }
    }

    pub(crate) fn editor_view<'a>(&'a self, size: iced::Size) -> Element<'a, Message> {
        let started = std::time::Instant::now();
        let scene = self.editor_scene(size);
        let center_column = self.center_panel(&scene);
        let mid_row = self.workspace_row(&scene, center_column);
        let editor = self.editor_frame(&scene, mid_row);
        let explorer = (!scene.layout.left_collapsed
            && scene.layout.active_left_tab == crate::LeftTab::Explorer)
            .then(|| {
                iced::Point::new(
                    scene.layout.left_width_px * scene.scale,
                    (crate::protocol::ui_layout::TOP_MENU_BAR_HEIGHT
                        + crate::protocol::ui_layout::PANEL_HEADER_HEIGHT)
                        * scene.scale
                        + self.tokens.metrics.border_width,
                )
            });
        let view = self.hud_layer(self.explorer_options_layer(editor, size, explorer));
        self.hud
            .store
            .record_ui(started.elapsed().as_secs_f32() * 1e6);
        view
    }

    fn editor_scene(&self, size: iced::Size) -> EditorScene {
        let viewport =
            self.with_track_heights(&self.timeline_view.viewport(self.timeline_bounds.0.max(1.0)));
        let scale = self.tokens.ui_scale;
        let metrics = editor_layout_metrics(size, scale, self.tokens.metrics.panel_gap);
        let layout = self.effective_layout(size);
        let transport_playhead: Arc<dyn Fn() -> TimeUs + Send + Sync> = {
            let transport = Arc::clone(&self.transport);
            Arc::new(move || transport.playhead_us())
        };
        let is_playing: Arc<dyn Fn() -> bool + Send + Sync> = {
            let transport = Arc::clone(&self.transport);
            Arc::new(move || transport.is_playing())
        };
        let needs_redraw = self.preview_needs_redraw();
        let timeline_playhead: Arc<dyn Fn() -> TimeUs + Send + Sync> = if self.browser.is_active() {
            let saved = self.browser.program_playhead();
            Arc::new(move || saved)
        } else {
            Arc::clone(&transport_playhead)
        };
        EditorScene {
            size,
            scale,
            viewport,
            layout,
            metrics,
            transport_playhead,
            timeline_playhead,
            is_playing,
            needs_redraw,
        }
    }

    fn center_panel<'a>(&'a self, scene: &EditorScene) -> Element<'a, Message> {
        let program_bar = self.program_bar(scene);
        let player_widget = self.preview_panel(scene);
        let source = self.browser.active_source();
        let transport_panel: Element<'a, Message> = match source {
            Some(src) => self.source_controls(src),
            None => self.transport_bar(scene),
        };
        let player_widget: Element<'a, Message> = match source.and_then(|src| self.audio_view(src))
        {
            Some(audio) => container(audio).width(Fill).height(Fill).clip(true).into(),
            None => player_widget,
        };
        #[cfg(test)]
        let player_widget: Element<'a, Message> = Element::new(browser_pane::Tagged::<
            browser_pane::PlayerTag,
        >::new(player_widget));
        #[cfg(test)]
        let transport_panel: Element<'a, Message> = Element::new(browser_pane::Tagged::<
            browser_pane::SourceControlsTag,
        >::new(transport_panel));
        let mut center_column = column![program_bar, player_widget, transport_panel];
        if let Some(banner) = self.match_banner(scene) {
            center_column = center_column.push(banner);
        }
        center_column.into()
    }

    fn preview_panel<'a>(&'a self, scene: &EditorScene) -> Element<'a, Message> {
        let needs_redraw = Arc::clone(&scene.needs_redraw);
        let player_background = self
            .tokens
            .viewport_background(self.settings.lock_viewport_neutral)
            .to_iced();
        let preview_for_frame = self.preview.clone();
        let source = self.browser.active_source();
        let empty_project = source.is_none() && project_is_empty(self.snapshot.project());
        let preview_failure = self.preview_failure();
        let controller = Arc::clone(&self.preview_controller);
        let canvas_settings = source.map_or(&self.snapshot.project().canvas, |src| {
            &src.snapshot.project().canvas
        });
        let preview_fps = canvas_settings.fps;
        let last = source.map(browser_pane::Source::last_frame);
        let frame_state = Arc::new(move |playhead_us: TimeUs| -> PlayerFrameState {
            let playhead_us = last.map_or(playhead_us, |end| playhead_us.min(end));
            if empty_project {
                return PlayerFrameState::Clear;
            }
            let Some(preview) = &preview_for_frame else {
                return PlayerFrameState::Clear;
            };
            match preview.frame_for_current(
                controller
                    .preview_override()
                    .and_then(|p| p.boundary_frame(preview_fps))
                    .unwrap_or(playhead_us),
            ) {
                Some(frame) => PlayerFrameState::Frame(frame),
                None => PlayerFrameState::Waiting,
            }
        });
        let player = PlayerProgram::live_state(
            frame_state,
            Arc::clone(&scene.transport_playhead),
            Arc::clone(&scene.is_playing),
            Arc::clone(&needs_redraw),
            self.project_generation,
            player_background,
        );
        let dimensions = (canvas_settings.width, canvas_settings.height);
        let player_widget = shader(player.with_canvas(dimensions, self.native_zoom))
            .width(Fill)
            .height(Fill);
        let on_gizmo_commit: Arc<
            dyn Fn(crate::panes::viewport::GizmoEdit) -> Message + Send + Sync,
        > = Arc::new(|edit| Message::CommitGizmoEdit(Box::new(edit)));
        let overlay_program = PlayerOverlayProgram::new(
            self.tokens.clone(),
            Arc::clone(&self.snapshot),
            Arc::clone(&self.preview_controller),
            Arc::clone(&scene.timeline_playhead),
            Arc::clone(&scene.is_playing),
            on_gizmo_commit,
        )
        .with_selection(&self.selected_clips)
        .with_display(self.viewport_display)
        .with_source_active(self.browser.is_active())
        .with_native_zoom(self.native_zoom)
        .with_scale_factor(self.window_scale_factor)
        .with_primitive_id(self.overlay_primitive_id);
        let overlay_widget = shader(overlay_program).width(Fill).height(Fill);
        let mut player_widget = iced::widget::stack![player_widget, overlay_widget]
            .width(Fill)
            .height(Fill);
        if let Some(error) = preview_failure {
            player_widget = player_widget.push(self.preview_error_overlay(error, scene.scale));
        }
        let player_widget = iced::widget::stack![player_widget, self.viewport_reporter()];
        container(player_widget)
            .width(Fill)
            .height(Fill)
            .clip(true)
            .into()
    }

    fn preview_error_overlay(&self, error: String, scale: f32) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let error_width = (280.0 * scale).max(80.0);
        let card = container(
            column![
                Icon::MonitorOff
                    .view(24. * scale)
                    .color(tokens.ui.danger.to_iced()),
                text("Preview unavailable")
                    .size(style::FONT_CONTROL * scale)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_primary.to_iced()),
                container(ElidedText::new(
                    error,
                    style::FONT_HUD * scale,
                    fonts::GEIST_MONO,
                    tokens.ui.text_secondary.to_iced(),
                ))
                .width(Length::Fixed(error_width))
                .center_x(Length::Fixed(error_width)),
            ]
            .spacing(4.0 * scale)
            .align_x(Alignment::Center),
        )
        .padding([10.0 * scale, 14.0 * scale])
        .style(move |_| container::Style {
            background: Some(tokens.ui.bg_surface.to_iced().scale_alpha(0.92).into()),
            border: iced::Border {
                color: tokens.ui.danger.to_iced(),
                width: tokens.metrics.border_width,
                radius: tokens.metrics.radius_md.into(),
            },
            ..Default::default()
        });
        container(card).center(Fill).into()
    }

    fn viewport_reporter(&self) -> Element<'_, Message> {
        let viewport_tracker = Arc::clone(&self.player_viewport);
        let viewport_controller = Arc::clone(&self.preview_controller);
        iced::widget::responsive(move |size| {
            let width = size.width.max(1.0).round() as u32;
            let height = size.height.max(1.0).round() as u32;
            let changed = if let Ok(mut guard) = viewport_tracker.lock() {
                if *guard != (width, height) {
                    *guard = (width, height);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                viewport_controller.set_viewport_size(width, height);
            }
            space().into()
        })
        .width(Fill)
        .height(Fill)
        .into()
    }

    fn transport_bar(&self, scene: &EditorScene) -> Element<'_, Message> {
        let scale = scene.scale;
        let shuttle = self.transport.playback_rate();
        let shuttle_label = if shuttle.numerator() == 0 {
            "1×".to_owned()
        } else if shuttle.denominator() == 1 {
            format!("{}×", shuttle.numerator())
        } else {
            format!(
                "{:.2}×",
                shuttle.numerator() as f32 / shuttle.denominator() as f32
            )
        };
        let speed_label = container(
            text(shuttle_label)
                .size(style::FONT_HUD * scale)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.text_secondary.to_iced()),
        )
        .width(Length::Fixed(34.0 * scale))
        .height(Fill)
        .padding([0., 3. * scale])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center);
        let transport_group = row![
            self.icon_tooltip(
                self.compact_icon(Icon::SkipBack, false, Message::Seek(0)),
                "Go to start"
            ),
            self.icon_tooltip(
                self.compact_icon(Icon::StepBack, false, Message::StepFrame(-1)),
                "Previous frame"
            ),
            self.playback_button(),
            self.icon_tooltip(
                self.compact_icon(Icon::StepForward, false, Message::StepFrame(1)),
                "Next frame"
            ),
            self.icon_tooltip(
                self.compact_icon(
                    Icon::Repeat,
                    self.transport.loop_enabled(),
                    Message::ToggleLoop
                ),
                "Loop"
            ),
            self.compact_button("J", shuttle.numerator() < 0, Message::ShuttleReverse),
            self.compact_button("K", false, Message::ShuttleStop),
            self.compact_button("L", shuttle.numerator() > 0, Message::ShuttleForward),
            speed_label,
        ]
        .spacing(2. * scale)
        .align_y(Alignment::Center);
        let timecode = TimecodeProgram::new(
            self.tokens.clone(),
            Arc::clone(&scene.transport_playhead),
            Arc::clone(&scene.is_playing),
        );
        let transport_row = row![
            transport_group,
            self.divider(),
            canvas(timecode)
                .width(Length::Fixed(109.0 * scale))
                .height(Length::Fixed(style::CONTROL_HEIGHT * scale)),
            self.compact_button("Still", false, Message::Action(Action::ExportStill)),
        ]
        .spacing(5. * scale)
        .align_y(Alignment::Center);
        container(transport_row)
            .center_x(Fill)
            .center_y(32. * scale)
            .clip(true)
            .style(|_| panel_container(&self.tokens))
            .into()
    }

    fn meters_panel(&self, scene: &EditorScene) -> Element<'_, Message> {
        let transport_for_meters = Arc::clone(&self.transport);
        let meter_generation = Arc::clone(&self.meter_generation);
        let meters = MetersProgram::new(
            self.tokens.clone(),
            Arc::new(move || transport_for_meters.try_meters()),
            Arc::clone(&scene.is_playing),
        )
        .with_generation(Arc::new(move || meter_generation.load(Ordering::Acquire)));
        let scale = scene.scale;
        let meter_title = container(
            text("dB")
                .size(10. * scale)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.text_muted.to_iced()),
        )
        .center_x(Fill)
        .center_y(crate::panes::timeline::RULER_HEIGHT * scale);
        container(column![
            meter_title,
            canvas(meters).width(Fill).height(Fill)
        ])
        .width(scene.metrics.meter_width)
        .height(Fill)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into()
    }

    fn timeline_controls(&self, scene: &EditorScene) -> Element<'_, Message> {
        let scale = scene.scale;
        let tool_button = |tool: TimelineTool| {
            let label = match tool {
                TimelineTool::Razor => "Razor",
                TimelineTool::Move => "Select",
            };
            self.segment_button(
                label,
                self.timeline_tool == tool,
                Message::SetTimelineTool(tool),
            )
        };
        let inner = container(
            row![
                self.segment(
                    row![
                        tool_button(TimelineTool::Move),
                        tool_button(TimelineTool::Razor),
                    ]
                    .spacing(scale)
                    .align_y(Alignment::Center)
                    .into()
                ),
                self.divider(),
                self.toolbar_toggle("Snap", self.snap_enabled, Message::ToggleSnap),
                self.toolbar_toggle("Link", self.link_selection, Message::ToggleLink),
                self.divider(),
                self.control_button(
                    "Split",
                    ButtonVariant::Ghost,
                    ButtonSize::Control,
                    self.primary_selected_clip().is_some(),
                    Message::SplitSelected
                ),
                space::horizontal(),
                row![
                    self.icon_tooltip(
                        self.compact_icon(Icon::Minus, false, Message::TimelineZoomOut),
                        "Zoom out"
                    ),
                    self.icon_tooltip(
                        self.compact_icon(Icon::Plus, false, Message::TimelineZoomIn),
                        "Zoom in"
                    ),
                    self.compact_button("Fit", false, Message::TimelineFit),
                ]
                .spacing(4.0 * scale)
                .align_y(Alignment::Center),
            ]
            .spacing(6.0 * scale)
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .width(Fill)
        .padding([0., 6. * scale])
        .center_y(28. * scale)
        .clip(true)
        .style({
            let tokens = &self.tokens;
            move |_theme| panel_container(tokens)
        });
        menu::right_click_area(inner, |point| {
            Message::PanelMenu(point, PanelKind::Timeline)
        })
    }

    fn program_bar(&self, scene: &EditorScene) -> Element<'_, Message> {
        let scale = scene.scale;
        let source_active = self.browser.is_active();
        let fit_target = self.fit_control_target();
        let fit_enabled = fit_target.is_some();
        let current_fit = fit_target.map(|(_, fit)| fit);
        let fit_controls = row![
            self.segment_button_enabled(
                "Contain",
                current_fit == Some(kerframe_core::FitMode::Contain),
                fit_enabled,
                Message::SetClipFit(kerframe_core::FitMode::Contain),
                "Contain — fit the clip inside the canvas",
            ),
            self.segment_button_enabled(
                "Cover",
                current_fit == Some(kerframe_core::FitMode::Cover),
                fit_enabled,
                Message::SetClipFit(kerframe_core::FitMode::Cover),
                "Cover — fill the frame (Заполнить кадр)",
            ),
        ]
        .spacing(scale)
        .align_y(Alignment::Center);
        let mut safe_controls = row![].spacing(scale).align_y(Alignment::Center);
        for (mode, label) in [
            (SafeZoneMode::Off, "Off"),
            (SafeZoneMode::Broadcast16x9, "16:9"),
            (SafeZoneMode::VerticalShorts9x16, "9:16"),
        ] {
            safe_controls = safe_controls.push(self.segment_button_enabled(
                label,
                self.viewport_display.safe_zones == mode,
                !source_active,
                Message::SetSafeZoneMode(mode),
                mode.full_name(),
            ));
        }
        container(
            row![
                self.toolbar_toggle(
                    "Source",
                    self.browser.is_active(),
                    Message::Browser(browser_pane::Event::Program(true))
                ),
                self.toolbar_toggle(
                    "Program",
                    !self.browser.is_active(),
                    Message::Browser(browser_pane::Event::Program(false))
                ),
                self.divider(),
                fit_controls,
                self.divider(),
                safe_controls,
                self.divider(),
                self.bypass_fx_button(self.viewport_display.bypass_all_fx, !source_active),
                space::horizontal(),
                self.toolbar_toggle(
                    if self.native_zoom {
                        "100%"
                    } else {
                        "Fit to frame"
                    },
                    self.native_zoom,
                    Message::ToggleZoom
                )
            ]
            .align_y(Alignment::Center),
        )
        .padding([0., 8. * scale])
        .center_y(28. * scale)
        .width(Fill)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into()
    }

    fn match_banner(&self, scene: &EditorScene) -> Option<Element<'_, Message>> {
        let canvas = self.match_banner.as_ref()?;
        let scale = scene.scale;
        let summary = importing::canvas_summary(canvas);
        Some(
            container(
                row![
                    text(format!("Match canvas to first clip? {summary}"))
                        .size(style::FONT_HUD * scale)
                        .font(fonts::GEIST_MONO)
                        .color(self.tokens.ui.text_primary.to_iced())
                        .width(Fill),
                    self.compact_button("Match Canvas", true, Message::MatchFirstClip),
                    self.compact_button("Keep Current", false, Message::DismissMatchBanner),
                ]
                .spacing(6.0 * scale)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([4.0 * scale, 6.0 * scale])
            .style({
                let tokens = &self.tokens;
                move |_| container::Style {
                    background: Some(tokens.ui.bg_surface.to_iced().into()),
                    border: iced::Border {
                        color: tokens.ui.warning.to_iced(),
                        width: tokens.metrics.border_width,
                        radius: tokens.metrics.radius_sm.into(),
                    },
                    ..container::Style::default()
                }
            })
            .into(),
        )
    }

    fn timeline_top_strip(&self, scene: &EditorScene) -> Element<'_, Message> {
        let scale = scene.scale;
        let ruler_program = TimelineProgram::new(
            Arc::clone(&self.snapshot),
            self.tokens.clone(),
            &scene.viewport,
            Arc::clone(&scene.timeline_playhead),
            Arc::clone(&scene.is_playing),
            &self.ruler_cache,
        )
        .with_tool(self.timeline_tool)
        .with_selection(&self.selected_clips)
        .with_proxy_assets(&self.proxy_assets)
        .with_preview_controller(Arc::clone(&self.preview_controller))
        .with_redraw_needed(Arc::clone(&scene.needs_redraw))
        .with_clip_badges(self.settings.appearance.show_clip_badges)
        .without_bounds_message()
        .with_mode(TimelineMode::RulerOnly);
        let ruler_widget: Element<'_, Message> = TimelineWidget::new(ruler_program)
            .width(Fill)
            .height(Length::Fixed(crate::panes::timeline::RULER_HEIGHT * scale))
            .into();
        let header_width = self.headers_width();
        let ruler_height = crate::panes::timeline::RULER_HEIGHT * scale;
        let fixed_header_cell: Element<'_, Message> = container(
            canvas(TimecodeProgram::new(
                self.tokens.clone(),
                Arc::clone(&scene.timeline_playhead),
                Arc::clone(&scene.is_playing),
            ))
            .width(128. * scale)
            .height(ruler_height),
        )
        .padding([0., 6. * scale])
        .width(header_width)
        .height(ruler_height)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into();
        row![fixed_header_cell, ruler_widget]
            .width(Fill)
            .height(Length::Fixed(ruler_height))
            .into()
    }

    fn timeline_tracks_scroll<'a>(&'a self, scene: &EditorScene) -> Element<'a, Message> {
        let scale = scene.scale;
        let viewport = scene.viewport.clone();
        let playhead = Arc::clone(&scene.timeline_playhead);
        let is_playing = Arc::clone(&scene.is_playing);
        let needs_redraw = Arc::clone(&scene.needs_redraw);
        let tracks_height = (self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|track| self.track_height(&track.id))
            .sum::<f32>()
            * scale)
            .max(150. * scale);
        iced::widget::responsive(move |size| {
            let timeline = TimelineProgram::new(
                Arc::clone(&self.snapshot),
                self.tokens.clone(),
                &viewport,
                Arc::clone(&playhead),
                Arc::clone(&is_playing),
                &self.timeline_cache,
            )
            .with_tool(self.timeline_tool)
            .with_link_selection(self.link_selection)
            .with_agent_highlight(&self.agent_clips)
            .with_selection(&self.selected_clips)
            .with_proxy_assets(&self.proxy_assets)
            .with_label_cache(&self.timeline_label_cache)
            .with_media(Arc::clone(&self.timeline_media))
            .with_preview_controller(Arc::clone(&self.preview_controller))
            .with_redraw_needed(Arc::clone(&needs_redraw))
            .with_clip_badges(self.settings.appearance.show_clip_badges)
            .with_mode(TimelineMode::TracksOnly);
            let timeline_widget: Element<'a, Message> = TimelineWidget::new(timeline)
                .width(Fill)
                .height(Fill)
                .into();
            container(
                iced::widget::scrollable(
                    row![
                        self.headers(),
                        container(iced::widget::stack![
                            timeline_widget,
                            canvas(browser_pane::DropTarget::timeline(
                                self.browser.drag_handle(),
                                &self.tokens,
                                browser_pane::TimelineDropTarget {
                                    view: self.timeline_view,
                                    project: self.snapshot.project(),
                                    track_heights: &self.track_heights,
                                    snap_enabled: self.snap_enabled,
                                    playhead_us: self.transport.playhead_us(),
                                },
                            ))
                            .width(Fill)
                            .height(Fill)
                        ])
                        .width(Fill)
                        .height(Fill)
                        .clip(true)
                    ]
                    .height(Length::Fixed(tracks_height.max(size.height))),
                )
                .id("timeline-tracks")
                .width(Fill)
                .height(Fill),
            )
            .width(Fill)
            .height(Fill)
            .clip(true)
            .into()
        })
        .into()
    }

    fn timeline_area<'a>(&'a self, scene: &EditorScene) -> Element<'a, Message> {
        let header_width = self.headers_width();
        let footer: Element<'_, Message> = container(self.headers_footer())
            .width(Length::Fixed(header_width))
            .into();
        let footer_row: Element<'_, Message> =
            container(row![footer, space::horizontal()].align_y(Alignment::Center))
                .clip(true)
                .width(Fill)
                .style(|_| panel_container(&self.tokens))
                .into();
        let timeline_area: Element<'_, Message> = row![
            column![
                self.timeline_top_strip(scene),
                self.timeline_tracks_scroll(scene),
                footer_row
            ]
            .clip(true)
            .width(Fill)
            .height(Fill),
            container(space())
                .width(self.tokens.metrics.border_width)
                .height(Fill)
                .style(|_| container::Style {
                    background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                    ..Default::default()
                }),
            self.meters_panel(scene),
        ]
        .width(Fill)
        .height(Length::Fixed(scene.layout.timeline_height_px * scene.scale))
        .into();
        #[cfg(test)]
        let timeline_area: Element<'a, Message> = Element::new(browser_pane::Tagged::<
            browser_pane::TimelineAreaTag,
        >::new(timeline_area));
        timeline_area
    }

    fn workspace_row<'a>(
        &'a self,
        scene: &EditorScene,
        center_column: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let scale = scene.scale;
        let layout = &scene.layout;
        let logical_width = scene.size.width / scale.max(0.01);
        let logical_height = scene.size.height / scale.max(0.01);
        let (max_left, _, _) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            1_000_000.0,
            layout.inspector_width_px,
            layout.timeline_height_px,
        );
        let (_, max_inspector, _) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            layout.left_width_px,
            1_000_000.0,
            layout.timeline_height_px,
        );
        let mut mid_row = row![].width(Fill).height(Fill).align_y(Alignment::Start);
        if !layout.left_collapsed {
            mid_row = mid_row
                .push(
                    container(self.left_panel(layout))
                        .clip(true)
                        .width(Length::Fixed(layout.left_width_px * scale))
                        .height(Fill),
                )
                .push(self.splitter_handle(
                    SplitterKind::LeftWidth,
                    chrome::SplitterOrientation::Vertical,
                    layout.left_width_px,
                    crate::MIN_LEFT_WIDTH_PX,
                    max_left,
                ));
        }
        mid_row = mid_row.push(
            container(center_column)
                .clip(true)
                .width(Fill)
                .height(Fill)
                .style({
                    let tokens = &self.tokens;
                    move |_| panel_container(tokens)
                }),
        );
        if !layout.inspector_collapsed {
            mid_row = mid_row
                .push(self.splitter_handle(
                    SplitterKind::InspectorWidth,
                    chrome::SplitterOrientation::Vertical,
                    layout.inspector_width_px,
                    crate::MIN_INSPECTOR_WIDTH_PX,
                    max_inspector,
                ))
                .push(
                    container(crate::panes::inspector::inspector_panel(self, layout))
                        .clip(true)
                        .width(Length::Fixed(layout.inspector_width_px * scale))
                        .height(Fill),
                );
        }
        mid_row.into()
    }

    fn editor_frame<'a>(
        &'a self,
        scene: &EditorScene,
        mid_row: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let scale = scene.scale;
        let layout = &scene.layout;
        let logical_width = scene.size.width / scale.max(0.01);
        let logical_height = scene.size.height / scale.max(0.01);
        let (_, _, max_timeline) = crate::clamp_layout_values(
            logical_width,
            logical_height,
            layout.left_width_px,
            layout.inspector_width_px,
            1_000_000.0,
        );
        let toolbar = self.toolbar(scene.size);
        let timeline_controls = self.timeline_controls(scene);
        let timeline_area = self.timeline_area(scene);
        let seam = || space().height(self.tokens.metrics.border_width).width(Fill);
        let mut content = column![toolbar, seam(), mid_row];
        if !layout.timeline_collapsed {
            content = content
                .push(self.splitter_handle(
                    SplitterKind::TimelineHeight,
                    chrome::SplitterOrientation::Horizontal,
                    layout.timeline_height_px,
                    crate::MIN_TIMELINE_HEIGHT_PX,
                    max_timeline,
                ))
                .push(timeline_controls)
                .push(seam())
                .push(timeline_area);
        }
        container(content.push(seam()).push(self.status_bar()))
            .clip(true)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }

    pub(crate) fn history_button(&self, msg: Message, enabled: bool) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let color = if enabled {
            self.tokens.ui.text_primary
        } else {
            self.tokens.ui.text_muted
        };
        button(
            container(
                (if matches!(msg, Message::Redo) {
                    Icon::Redo2
                } else {
                    Icon::Undo2
                })
                .view(16. * s)
                .color(color.to_iced()),
            )
            .center(Fill),
        )
        .width(style::CONTROL_HEIGHT * s)
        .height(style::CONTROL_HEIGHT * s)
        .padding(0)
        .on_press_maybe(enabled.then_some(msg))
        .style(|_, st| button_ghost(&self.tokens, st))
        .into()
    }

    pub(crate) fn top_menu_button(&self, menu: TopMenu) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let tokens = &self.tokens;
        let active = self.active_menu == Some(menu);
        let button = button(style::button_label(
            menu.label(),
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press(Message::TopMenu(menu))
        .style(move |_, status| {
            if active {
                button_ghost(tokens, button::Status::Hovered)
            } else {
                button_ghost(tokens, status)
            }
        });
        if self.active_menu.is_some() {
            iced::widget::mouse_area(button)
                .on_enter(Message::TopMenuHover(menu))
                .into()
        } else {
            button.into()
        }
    }

    pub(crate) fn toolbar_toggle<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press(msg)
        .style(move |_, status| style::button_toggle(&self.tokens, active, status))
        .into()
    }

    fn toolbar_title(&self, size: iced::Size, scale: f32) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let full_title = self.snapshot.project().metadata.name.clone();
        let (status_label, status_color) = match self.save_state() {
            SaveState::Saved => ("Saved", tokens.ui.text_muted.to_iced()),
            SaveState::Unsaved => ("Unsaved", tokens.ui.warning.to_iced()),
            SaveState::Recovered => ("Recovered", tokens.ui.warning.to_iced()),
        };
        let title_cap = if size.width <= 640.0 {
            (size.width * 0.10).max(28.0)
        } else {
            184.0 * scale
        };
        button(
            container(
                container(
                    row![
                        ElidedText::new(
                            full_title,
                            style::FONT_PRIMARY * scale,
                            fonts::GEIST,
                            tokens.ui.text_primary.to_iced(),
                        )
                        .with_tooltip(elided::TooltipConfig::new(
                            fonts::GEIST,
                            style::FONT_PRIMARY * scale,
                            tokens.ui.text_primary.to_iced(),
                            style::tooltip_box(tokens),
                            4.0 * scale,
                            4.0 * scale,
                        )),
                        text(status_label)
                            .size(style::FONT_HUD * scale)
                            .font(fonts::GEIST_MONO)
                            .color(status_color),
                    ]
                    .spacing(6.0 * scale)
                    .align_y(Alignment::Center),
                )
                .width(Length::Shrink)
                .max_width(title_cap)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
            )
            .width(Length::Shrink)
            .height(Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
        )
        .width(Length::Shrink)
        .height(Length::Fixed(style::CONTROL_HEIGHT * scale))
        .padding([0., 10. * scale])
        .on_press(Message::OpenProjectSettings)
        .style(|_, st| button_ghost(&self.tokens, st))
        .into()
    }

    fn toolbar_left(&self, scale: f32, narrow: bool) -> Element<'_, Message> {
        let mut left = row![
            self.top_menu_button(TopMenu::File),
            self.top_menu_button(TopMenu::Edit),
            self.top_menu_button(TopMenu::View)
        ]
        .spacing(3. * scale)
        .align_y(Alignment::Center);
        if !narrow {
            left = left
                .push(self.history_button(Message::Undo, self.can_undo()))
                .push(self.history_button(Message::Redo, self.can_redo()));
        }
        left.into()
    }

    fn toolbar_right(&self, scale: f32, narrow: bool) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let mut right = row![].align_y(Alignment::Center).spacing(5. * scale);
        if !narrow {
            let mut scales = row![].spacing(scale);
            for option in PREVIEW_SCALES {
                scales = scales.push(self.segment_button(
                    scale_label(option),
                    option == self.preview_scale,
                    Message::SetPreviewScale(option),
                ));
            }
            right = right.push(self.segment(scales.into()));
            for (name, kind, shown) in [
                ("Left", PanelKind::Left, !self.layout.left_collapsed),
                (
                    "Timeline",
                    PanelKind::Timeline,
                    !self.layout.timeline_collapsed,
                ),
                (
                    "Inspector",
                    PanelKind::Inspector,
                    !self.layout.inspector_collapsed,
                ),
            ] {
                let icon = match kind {
                    PanelKind::Left => Icon::PanelLeft,
                    PanelKind::Timeline => Icon::PanelBottom,
                    PanelKind::Inspector => Icon::PanelRight,
                }
                .view(17. * scale)
                .color(
                    if shown {
                        tokens.ui.text_primary
                    } else {
                        tokens.ui.text_muted
                    }
                    .to_iced(),
                );
                let toggle = button(container(icon).center(Fill))
                    .width(Length::Fixed(style::CONTROL_HEIGHT * scale))
                    .height(Length::Fixed(style::CONTROL_HEIGHT * scale))
                    .padding(0)
                    .on_press(Message::TogglePanel(kind))
                    .style(move |_, st| style::button_toggle(&self.tokens, shown, st));
                right = right.push(
                    iced::widget::tooltip(
                        toggle,
                        text(name).size(11. * scale),
                        iced::widget::tooltip::Position::Bottom,
                    )
                    .style(|_| style::tooltip_box(&self.tokens)),
                );
            }
        }
        right = right
            .push(
                iced::widget::tooltip(
                    button(
                        container(Icon::Terminal.view(16. * scale))
                            .center(style::CONTROL_HEIGHT * scale),
                    )
                    .padding(0)
                    .style(|_, st| button_ghost(&self.tokens, st))
                    .on_press(Message::Palette(
                        crate::modals::command_palette::Event::Toggle,
                    )),
                    text("Command Palette").size(11. * scale),
                    iced::widget::tooltip::Position::Bottom,
                )
                .style(|_| style::tooltip_box(&self.tokens)),
            )
            .push(self.control_button(
                "Export",
                ButtonVariant::Primary,
                ButtonSize::Control,
                true,
                Message::Action(Action::Export),
            ))
            .push(self.control_button(
                "Settings",
                ButtonVariant::Ghost,
                ButtonSize::Control,
                true,
                Message::Settings(SettingsMessage::Open),
            ));
        right.into()
    }

    pub(crate) fn toolbar(&self, size: iced::Size) -> Element<'_, Message> {
        let scale = self.tokens.ui_scale;
        let narrow = size.width / scale < 810.;
        let title = self.toolbar_title(size, scale);
        let left = self.toolbar_left(scale, narrow);
        let right = self.toolbar_right(scale, narrow);
        container(
            row![
                container(left).width(Fill).clip(true),
                title,
                container(right).align_right(Fill).clip(true)
            ]
            .align_y(Alignment::Center),
        )
        .center_y(crate::protocol::ui_layout::TOP_MENU_BAR_HEIGHT * scale)
        .padding([0., 6. * scale])
        .width(Fill)
        .clip(true)
        .style(|_| panel_container(&self.tokens))
        .into()
    }

    pub(crate) fn divider(&self) -> Element<'_, Message> {
        container(space())
            .width(self.tokens.metrics.border_width)
            .height(12. * self.tokens.ui_scale)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }

    pub(crate) fn theme(&self) -> Theme {
        let generation = self.theme_generation;
        if let Some((cached_generation, theme)) = self.cached_theme.borrow().as_ref()
            && *cached_generation == generation
        {
            return theme.clone();
        }
        let theme = iced_theme(&self.tokens);
        *self.cached_theme.borrow_mut() = Some((generation, theme.clone()));
        theme
    }
}

pub(crate) fn stacked<'a>(
    base: Element<'a, Message>,
    layer: Element<'a, Message>,
) -> Element<'a, Message> {
    stack![base, layer].width(Fill).height(Fill).into()
}
