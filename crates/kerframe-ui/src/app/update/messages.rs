//! Message families for editor interaction, transport, timeline and layout.

use crate::boot::gpu_runtime::since_start_ms;
use crate::boot::platform::configure_window_task;
use crate::panes::browser::Event;
use crate::panes::timeline::wheel_parameters;
use kerframe_core::Project;
use std::collections::BTreeSet;

use crate::app::Action;
use crate::app::App;
use crate::app::Message;
use crate::app::PanelKind;
use crate::app::top_bar;
use crate::modals::settings::support::codec_probes_task;
use crate::panes::timeline::TimelineTool;
use crate::panes::timeline::ZOOM_BUTTON_FACTOR;
use crate::panes::timeline::timeline_bound_us;
use iced::Task;
use kerframe_core::{
    EditCommand, EditSource, Marker, PropertyChange, Track, TrackKind, Transaction,
};
use kerframe_session::audio::ShuttleRate;

impl App {
    fn edit_command_label(command: &EditCommand) -> &'static str {
        match command {
            EditCommand::AddMarker { .. } => "Add marker",
            EditCommand::RemoveMarker { .. } => "Remove marker",
            EditCommand::MoveMarker { .. } => "Move marker",
            EditCommand::SetMarkerLabel { .. } => "Rename marker",
            EditCommand::SetMarkerColor { .. } => "Marker color",
            EditCommand::TrimClip { .. } => "Trim clip",
            EditCommand::RippleTrimClip { .. } | EditCommand::RippleTrimClips { .. } => {
                "Ripple trim"
            }
            EditCommand::RippleDelete { .. }
            | EditCommand::RippleDeleteClips { .. }
            | EditCommand::RippleDeleteGap { .. } => "Ripple delete",
            _ => "Timeline edit",
        }
    }
    fn marker_command_is_noop(project: &Project, command: &EditCommand) -> bool {
        match command {
            EditCommand::MoveMarker { marker_id, time_us } => project
                .find_marker(marker_id)
                .is_some_and(|(_, marker)| marker.time_us == *time_us),
            EditCommand::SetMarkerLabel { marker_id, name } => project
                .find_marker(marker_id)
                .is_some_and(|(_, marker)| marker.name == *name),
            EditCommand::SetMarkerColor { marker_id, color } => project
                .find_marker(marker_id)
                .is_some_and(|(_, marker)| marker.color == *color),
            _ => false,
        }
    }
    pub(crate) fn handle_hud(&mut self, message: &Message) -> Task<Message> {
        match message {
            Message::ToggleTelemetry
            | Message::ToggleJobs
            | Message::CloseHud
            | Message::TelemetryTick
            | Message::PurgeMemory
            | Message::MemoryPurged(_)
            | Message::ClearFinished
            | Message::CancelJob(_) => self.hud_event(message),
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_shell(&mut self, message: Message, was_renaming: bool) -> Task<Message> {
        match message {
            Message::ExportModal(message) => self.export_modal_message(message),
            Message::Mcp(_) | Message::DismissAgentHighlight(_) => Task::none(),
            Message::OpenMcp => {
                let task = self.open_settings_modal(false);
                if let Some(modal) = &mut self.settings_modal {
                    modal.tab = crate::modals::settings::SettingsTab::Mcp;
                }
                task
            }
            Message::ExportStatus(status) => self.export_status_event(status),
            Message::Palette(event) => self.palette_event(event, Self::handle_message),
            Message::Settings(settings_message) => self.handle_settings_message(settings_message),
            Message::Browser(event) => self.browser_event(event),
            Message::Action(action) => self.handle_action_message(action, was_renaming),
            _ => Task::none(),
        }
    }

    fn handle_action_message(&mut self, action: Action, was_renaming: bool) -> Task<Message> {
        if action == Action::Close {
            self.browser.clear_drag();
        }
        if matches!(action, Action::In | Action::Out)
            && self
                .browser
                .mark_active_source_in_out(action, self.transport.playhead_us())
        {
            return Task::none();
        }
        if action == Action::ExportStill {
            self.clear_rename_state();
            return self.export_still_frame();
        }
        if action == Action::Export {
            self.clear_rename_state();
            return self.open_export_modal();
        }
        if action == Action::Close {
            self.clear_rename_state();
            self.action(action);
            if was_renaming {
                return iced::advanced::widget::operate(
                    iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                );
            }
        } else if !self.edit_input_blocked() {
            self.action(action);
        }
        Task::none()
    }

    pub(crate) fn handle_menu(&mut self, message: Message, was_renaming: bool) -> Task<Message> {
        match message {
            Message::Menu(point, clip, track, time) => {
                self.clear_rename_state();
                self.gap_menu = None;
                self.marker_menu = None;
                if let Some(id) = &clip
                    && !self.selected_clips.contains(id)
                {
                    self.selected_clips = BTreeSet::from([id.clone()]);
                    self.selection_anchor = Some(id.clone());
                    self.clear_timeline_caches();
                } else if let Some(id) = &clip {
                    self.selection_anchor = Some(id.clone());
                }
                self.menu = Some((point, clip, track, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::GapMenu(point, track, time) => {
                self.clear_rename_state();
                self.menu = None;
                self.marker_menu = None;
                self.gap_menu = Some((point, track, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::AddMarkerAt(time_us) => {
                self.menu = None;
                self.gap_menu = None;
                self.marker_menu = None;
                let marker = Marker {
                    id: self.engine.fresh_marker_id("marker"),
                    time_us: time_us.max(0),
                    name: Self::next_marker_name(self.snapshot.project()),
                    color: None,
                };
                let _ = self.apply_transaction(Transaction::new(
                    "Add marker",
                    EditSource::Human,
                    vec![EditCommand::AddMarker { marker }],
                ));
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_marker(&mut self, message: Message, was_renaming: bool) -> Task<Message> {
        match message {
            Message::MarkerMenu(point, marker_id) => {
                let had_rename_focus = was_renaming || self.marker_rename.is_some();
                self.clear_rename_state();
                self.marker_rename = None;
                self.menu = None;
                self.gap_menu = None;
                self.media_menu = None;
                self.panel_menu = None;
                self.close_top_menu();
                self.marker_menu = Some((point, marker_id));
                if had_rename_focus {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::BeginRenameMarker(marker_id) => {
                self.marker_menu = None;
                self.marker_rename = self
                    .snapshot
                    .project()
                    .find_marker(&marker_id)
                    .map(|(_, marker)| (marker_id, marker.name.clone()));
                self.menu = None;
                if self.marker_rename.is_some() {
                    let id = iced::widget::Id::from("marker-rename");
                    return Task::batch([
                        iced::widget::operation::focus(id.clone()),
                        iced::widget::operation::select_all(id),
                    ]);
                }
                Task::none()
            }
            Message::MarkerRenameInput(value) => {
                if let Some((_, current)) = self.marker_rename.as_mut() {
                    *current = value;
                }
                Task::none()
            }
            Message::CommitMarkerRename => {
                if let Some((marker_id, name)) = self.marker_rename.take() {
                    let unchanged = self
                        .snapshot
                        .project()
                        .find_marker(&marker_id)
                        .is_some_and(|(_, marker)| marker.name == name);
                    if !unchanged {
                        let _ = self.apply_transaction(Transaction::new(
                            "Rename marker",
                            EditSource::Human,
                            vec![EditCommand::SetMarkerLabel { marker_id, name }],
                        ));
                    }
                }
                Task::none()
            }
            Message::CancelMarkerRename => {
                self.marker_rename = None;
                Task::none()
            }
            Message::SetMarkerColor(marker_id, color) => {
                self.marker_menu = None;
                let unchanged = self
                    .snapshot
                    .project()
                    .find_marker(&marker_id)
                    .is_some_and(|(_, marker)| marker.color == color);
                if !unchanged {
                    let _ = self.apply_transaction(Transaction::new(
                        "Marker color",
                        EditSource::Human,
                        vec![EditCommand::SetMarkerColor { marker_id, color }],
                    ));
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_shuttle(&mut self, message: &Message) -> Task<Message> {
        match message {
            Message::ShuttleForward | Message::ShuttleReverse => {
                if self.edit_input_blocked() || self.browser.active_source_is_still() {
                    return Task::none();
                }
                let forward = matches!(message, Message::ShuttleForward);
                self.reset_scrub();
                let rate = next_shuttle_rate(
                    self.transport.playback_rate(),
                    self.transport.is_playing(),
                    forward,
                );
                self.preview_controller.shuttle(rate);
                self.browser.wake_cards_workers();
                Task::none()
            }
            Message::ShuttleStop => {
                if self.edit_input_blocked() {
                    return Task::none();
                }
                self.reset_scrub();
                self.preview_controller.shuttle(ShuttleRate::PAUSED);
                if !self.transport.is_playing() {
                    self.browser
                        .sync_active_source_to_playhead(self.transport.playhead_us());
                }
                Task::none()
            }
            Message::TogglePlayback | Message::StepFrame(_)
                if self.browser.active_source_is_still() =>
            {
                Task::none()
            }
            Message::TogglePlayback => {
                if self.active_interactive_edit().is_some_and(|edit| {
                    edit.kind == kerframe_session::playback::preview_control::InteractiveEditKind::Gizmo
                }) && !self.transport.is_playing()
                {
                    self.preview_controller.cancel_interactions(true);
                }
                self.reset_scrub();
                self.preview_controller.toggle_playback();
                self.browser.wake_cards_workers();
                if !self.transport.is_playing() {
                    self.browser
                        .sync_active_source_to_playhead(self.transport.playhead_us());
                }
                Task::none()
            }
            Message::StepFrame(delta) => {
                if self.browser.active_source_exists() {
                    return self.browser_event(Event::StepSource(*delta));
                }
                self.reset_scrub();
                self.transport.pause();
                let current_us = self.transport.playhead_us();
                let fps = self.snapshot.project().canvas.fps;
                let current_frame = fps.us_to_rounded_frame_floor(current_us);
                let target_frame = current_frame.saturating_add(*delta).max(0);
                let target_us = fps.frame_to_us_round(target_frame);
                self.transport.seek(target_us);
                self.submit_preview_request();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_transport(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Seek(time_us) => {
                self.preview_controller.programmatic_seek(time_us);
                Task::none()
            }
            Message::SetPreviewScale(scale) => {
                if self.preview_scale != scale || self.preview_controller.is_interactive_scrub() {
                    self.reset_scrub();
                    self.preview_scale = scale;
                    self.preview_controller.set_preview_scale(scale);
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportEvent(event) => {
                let ended = matches!(
                    event.event,
                    kerframe_session::audio::PlaybackEvent::EndOfInput
                );
                let refresh = self.transport.apply_transport_event(event);
                if refresh
                    && ended
                    && !self.transport.is_playing()
                    && let Some(pos) = self.browser.park_active_source_at_last_frame()
                {
                    self.transport.seek(pos);
                    self.browser.wake_cards_workers();
                }
                if refresh {
                    self.reset_scrub();
                    self.submit_preview_request();
                }
                Task::none()
            }
            Message::TransportStatus => Task::none(),
            Message::PreviewInitialized => {
                self.install_preview_result();
                if !self.hud.probing && self.encoders.is_empty() && self.preview.is_some() {
                    self.hud.probing = true;
                    codec_probes_task(self.hud.jobs.clone(), false, self.codec_probe_identity())
                } else {
                    Task::none()
                }
            }
            Message::PlaybackInitialized => {
                self.install_playback_result();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_window(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(window) => {
                let since_start_ms = since_start_ms();
                let metrics = iced::window::size(window).then(move |size| {
                    iced::window::scale_factor(window).map(move |scale_factor| {
                        tracing::info!(
                            since_start_ms,
                            width = size.width,
                            height = size.height,
                            scale_factor,
                            "window_opened"
                        );
                        Message::WindowScaleFactor(scale_factor)
                    })
                });
                self.window = Some(window);
                self.color_space_attempts = 0;
                if !cfg!(target_os = "macos") {
                    self.srgb_configured = true;
                    return metrics;
                }
                self.srgb_configured = false;
                self.color_space_attempts = 1;
                Task::batch([
                    metrics,
                    configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                ])
            }
            Message::Frame => {
                if !cfg!(target_os = "macos") || self.srgb_configured {
                    return Task::none();
                }
                if self.color_space_attempts >= crate::app::MAX_COLOR_SPACE_ATTEMPTS {
                    return Task::none();
                }
                self.color_space_attempts = self.color_space_attempts.saturating_add(1);
                match self.window {
                    Some(window) => configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                    None => Task::none(),
                }
            }
            Message::ColorSpaceChecked { window, applied } => {
                if self.window == Some(window) && applied {
                    self.srgb_configured = true;
                } else if self.window == Some(window)
                    && self.color_space_attempts >= crate::app::MAX_COLOR_SPACE_ATTEMPTS
                {
                    tracing::warn!(
                        "could not configure CAMetalLayer sRGB before first-present budget"
                    );
                }
                Task::none()
            }
            Message::WindowMoved => {
                self.sync_display_interval();
                Task::none()
            }
            Message::WindowResized(size) => {
                self.viewport_size = size;
                if let Some(state) = self.settings_modal.as_mut() {
                    state.fit_to_window(&self.tokens, self.viewport_size);
                }
                match self.window {
                    Some(window) => {
                        iced::window::scale_factor(window).map(Message::WindowScaleFactor)
                    }
                    None => Task::none(),
                }
            }
            Message::WindowScaleFactor(scale_factor) => {
                if scale_factor.is_finite() && scale_factor > 0.0 {
                    self.window_scale_factor = scale_factor;
                }
                Task::none()
            }
            Message::DeviceLost(info) => {
                if self.device_lost_handled {
                    return Task::none();
                }
                self.device_lost_handled = true;
                self.device_lost_monitor.acknowledge(&info);
                tracing::error!(
                    reason = %info.reason,
                    message = %info.message,
                    "UI GPU device lost; requesting recovery dump and controlled restart"
                );
                self.preview = None;
                self.preview_controller.set_backend(None);
                self.preview_error = Some(format!("GPU device lost: {}", info.message));
                if let Some(handler) = self.device_lost_handler.take() {
                    handler(&info);
                }
                iced::exit()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_selection(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Select(id) => {
                self.select_single(id);
                Task::none()
            }
            Message::SelectToggle(id) => {
                self.toggle_clip_selection(id);
                Task::none()
            }
            Message::SelectRange(id) => {
                self.select_clip_range(id);
                Task::none()
            }
            Message::SelectMany(ids, additive) => {
                self.select_box(ids, additive);
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_edit(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Edit(identity, revision, command) => {
                if self.snapshot.identity() == identity
                    && self.snapshot.revision() == revision
                    && !Self::marker_command_is_noop(self.snapshot.project(), &command)
                {
                    let label = Self::edit_command_label(&command);
                    let _ = self.apply_gesture_transaction(Transaction::new(
                        label,
                        EditSource::Human,
                        vec![*command],
                    ));
                }
                Task::none()
            }
            Message::MoveClips(snapshot_id, revision, commands) => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && !commands.is_empty()
                {
                    let label = if commands
                        .iter()
                        .all(|command| matches!(command, EditCommand::TrimClip { .. }))
                    {
                        "Trim clip"
                    } else if commands.iter().all(|command| {
                        matches!(
                            command,
                            EditCommand::RippleTrimClip { .. }
                                | EditCommand::RippleTrimClips { .. }
                        )
                    }) {
                        "Ripple trim"
                    } else {
                        "Move clips"
                    };
                    if self
                        .apply_gesture_transaction(Transaction::new(
                            label,
                            EditSource::Human,
                            commands,
                        ))
                        .is_err()
                    {
                        self.preview_controller.cancel_interactions(true);
                    }
                }
                Task::none()
            }
            Message::CommitGizmoEdit(edit) => {
                let _ = self.commit_gizmo_edit(&edit);
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_split(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SplitClip { clip_id, at_us } => {
                let project = self.snapshot.project();
                let Some((track, _, clip)) = project.find_clip(&clip_id) else {
                    return Task::none();
                };
                if track.locked || self.is_track_locked(&track.id) {
                    return Task::none();
                }
                let mut commands = vec![EditCommand::SplitClip {
                    clip_id: clip_id.clone(),
                    at_us,
                }];
                if self.link_selection
                    && let Some(group) = clip.link_group.clone()
                {
                    for other_track in &project.timeline.tracks {
                        if other_track.locked || self.is_track_locked(&other_track.id) {
                            continue;
                        }
                        for other in &other_track.clips {
                            if other.id != clip_id
                                && other.link_group.as_ref() == Some(&group)
                                && other.timeline_start < at_us
                                && at_us < other.timeline_end()
                            {
                                commands.push(EditCommand::SplitClip {
                                    clip_id: other.id.clone(),
                                    at_us,
                                });
                            }
                        }
                    }
                }
                let transaction = Transaction::new("Razor split", EditSource::Human, commands);
                let _ = self.apply_transaction(transaction);
                Task::none()
            }
            Message::SplitClipSingle { clip_id, at_us } => {
                if let Some((track, _, _)) = self.snapshot.project().find_clip(&clip_id)
                    && self.is_track_locked(&track.id)
                {
                    return Task::none();
                }
                let transaction = Transaction::new(
                    "Razor split",
                    EditSource::Human,
                    vec![EditCommand::SplitClip { clip_id, at_us }],
                );
                let _ = self.apply_transaction(transaction);
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_move(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::MoveClip {
                snapshot_id,
                clip_id,
                target_track_id,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    self.commit_clip_move(clip_id, target_track_id, timeline_start);
                }
                Task::none()
            }
            Message::MoveClipToNewTrack {
                snapshot_id,
                revision,
                clip_id,
                kind,
                timeline_start,
            } => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && self.timeline_tool == TimelineTool::Move
                {
                    self.reset_scrub();
                    let source_track = self
                        .snapshot
                        .project()
                        .find_clip(&clip_id)
                        .map(|(track, _, _)| track.id.clone());
                    if let Some(source_track) = source_track
                        && !self.is_track_locked(&source_track)
                    {
                        let (base, name) = match kind {
                            TrackKind::Video => ("track_video", "Video"),
                            TrackKind::Audio => ("track_audio", "Audio"),
                            TrackKind::OverlayText => ("track_text", "Text"),
                        };
                        let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                        let target_track_id = track.id.clone();
                        let transaction = Transaction::new(
                            "Move clip to new track",
                            EditSource::Human,
                            vec![
                                EditCommand::AddTrack { track },
                                EditCommand::MoveClip {
                                    clip_id,
                                    target_track_id,
                                    timeline_start,
                                },
                            ],
                        );
                        if self.apply_gesture_transaction(transaction).is_err() {
                            self.preview_controller.cancel_interactions(true);
                        }
                    } else {
                        self.preview_controller.cancel_interactions(true);
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_track(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SetTrackHeight { track_id, height } => {
                let _ = self.set_track_height(track_id, height);
                Task::none()
            }
            Message::ToggleLoop => {
                self.transport.toggle_loop();
                Task::none()
            }
            Message::Rename(id, name) => {
                self.rename = Some((id, name));
                Task::none()
            }
            Message::RenameFocus { track_id, focused } => {
                if focused {
                    let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                        return Task::none();
                    };
                    if self.rename.as_ref().is_none_or(|(id, _)| id != &track_id) {
                        self.rename = Some((track_id.clone(), track.name.clone()));
                    }
                    self.rename_focus = Some(track_id);
                } else if self.rename_focus.as_ref() == Some(&track_id)
                    || self.rename.as_ref().is_some_and(|(id, _)| id == &track_id)
                {
                    self.clear_rename_state();
                }
                Task::none()
            }
            Message::BeginRename(track_id) => {
                let Some((_, track)) = self.snapshot.project().find_track(&track_id) else {
                    return Task::none();
                };
                let name = track.name.clone();
                let input_id = top_bar::track_name_input_id(&track_id);
                self.rename = Some((track_id.clone(), name));
                self.rename_focus = Some(track_id);
                self.menu = None;
                Task::batch([
                    iced::widget::operation::focus(input_id.clone()),
                    iced::widget::operation::select_all(input_id),
                ])
            }
            Message::CommitTrackGain { track_id, gain_db } => {
                let result = self.apply_gesture_transaction(Transaction::new(
                    "Track gain",
                    EditSource::Human,
                    vec![EditCommand::SetProperty {
                        change: PropertyChange::TrackGain { track_id, gain_db },
                    }],
                ));
                if result.is_err() {
                    self.transport.clear_track_gain_preview();
                }
                Task::none()
            }
            Message::Property(change) => {
                let is_track_name = matches!(*change, PropertyChange::TrackName { .. });
                let result = self.apply_transaction(Transaction::new(
                    "Track settings",
                    EditSource::Human,
                    vec![EditCommand::SetProperty { change: *change }],
                ));
                if is_track_name && result.is_ok() {
                    self.clear_rename_state();
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }
            Message::AddTrack(kind) => {
                let (base, name) = match kind {
                    TrackKind::Video => ("track_video", "Video"),
                    TrackKind::Audio => ("track_audio", "Audio"),
                    TrackKind::OverlayText => ("track_text", "Text"),
                };
                let track = Track::new(self.engine.fresh_track_id(base), kind, name);
                let _ = self.apply_transaction(Transaction::new(
                    "Add track",
                    EditSource::Human,
                    vec![EditCommand::AddTrack { track }],
                ));
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_timeline(&mut self, message: &Message) -> Task<Message> {
        match message {
            Message::Undo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.undo();
                }
                Task::none()
            }
            Message::Redo => {
                if !self.rename_active() {
                    self.clear_rename_state();
                    let _ = self.redo();
                }
                Task::none()
            }
            Message::SetTimelineTool(tool) => {
                self.set_timeline_tool(*tool);
                Task::none()
            }
            Message::TimelineZoomIn => {
                let _ = self.zoom_timeline(ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineZoomOut => {
                let _ = self.zoom_timeline(1.0 / ZOOM_BUTTON_FACTOR);
                Task::none()
            }
            Message::TimelineFit => {
                self.fit_timeline();
                Task::none()
            }
            Message::TimelineWheel { delta, x, width } => {
                let (dx, factor) = wheel_parameters(*delta);
                let bound = timeline_bound_us(self.snapshot.project());
                self.set_timeline_view(self.timeline_view.wheel(dx, factor, *x, *width, bound));
                Task::none()
            }
            Message::TimelineBounds { width, height } => {
                self.timeline_bounds = (*width, *height);
                self.sync_timeline_media();
                Task::none()
            }
            Message::TimelineMediaReady => {
                if self.timeline_media.drain_ready_events() == Some(true) && self.notice.is_none() {
                    self.notify("Waveform ready".into(), None);
                }
                self.sync_timeline_media();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_env(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SetTheme(theme_id) => {
                let _ = self.set_theme(&theme_id);
                Task::none()
            }
            Message::SystemFontsScan => {
                if !self.system_fonts_scan_started {
                    self.system_fonts_scan_started = true;
                    self.system_fonts.start();
                }
                Task::none()
            }
            Message::SystemFontsLoaded => {
                if !self.system_fonts_reloaded {
                    self.system_fonts_reloaded = true;
                    self.clear_timeline_caches();
                    self.timeline_label_cache.clear();
                    *self.timeline_key.borrow_mut() = None;
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_layout(&mut self, message: &Message) -> Task<Message> {
        match message {
            Message::TogglePanel(kind) => {
                match kind {
                    PanelKind::Left => self.layout.left_collapsed = !self.layout.left_collapsed,
                    PanelKind::Inspector => {
                        self.layout.inspector_collapsed = !self.layout.inspector_collapsed;
                    }
                    PanelKind::Timeline => {
                        self.layout.timeline_collapsed = !self.layout.timeline_collapsed;
                    }
                }
                self.schedule_layout_save();
                Task::none()
            }
            Message::SplitterCommitted(kind, size) => {
                self.commit_splitter(*kind, *size);
                Task::none()
            }
            Message::SetLeftTab(tab) => {
                let tab = *tab;
                let mut refresh = Task::none();
                if self.layout.active_left_tab != tab {
                    self.browser.clear_drag();
                    self.layout.active_left_tab = tab;
                    self.schedule_layout_save();
                    if tab == crate::LeftTab::Explorer && self.browser.has_dir() {
                        let path = self.browser.dir_path();
                        refresh = self.browser_event(Event::Refresh(path));
                    }
                }
                refresh
            }
            Message::SetInspectorTab(tab) => {
                let tab = *tab;
                if self.layout.active_inspector_tab != tab {
                    self.layout.active_inspector_tab = tab;
                    self.schedule_layout_save();
                }
                Task::none()
            }
            Message::PanelMenu(point, kind) => {
                self.menu = None;
                self.gap_menu = None;
                self.close_top_menu();
                self.panel_menu = Some((*point, *kind));
                Task::none()
            }
            Message::TopMenu(menu) => {
                self.toggle_top_menu(*menu);
                Task::none()
            }
            Message::TopMenuHover(menu) => {
                self.hover_top_menu(*menu);
                Task::none()
            }
            Message::TopMenuCursor(point) => self.handle_top_menu_cursor(*point),
            Message::SubmenuGraceElapsed { generation } => {
                self.handle_submenu_grace_elapsed(*generation);
                Task::none()
            }
            Message::CloseTopMenu => {
                self.close_top_menu();
                Task::none()
            }
            Message::OpenRecentMenu => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.open_recent_submenu_at(self.cursor_pos);
                Task::none()
            }
            Message::ResetLayout => {
                self.panel_menu = None;
                self.reset_layout();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_view(&mut self, message: &Message) -> Task<Message> {
        match message {
            Message::SplitSelected => {
                if let Some(clip_id) = self.primary_selected_clip() {
                    self.update(Message::SplitClip {
                        clip_id,
                        at_us: self.transport.playhead_us(),
                    })
                } else {
                    Task::none()
                }
            }
            Message::ToggleLink => {
                self.link_selection = !self.link_selection;
                Task::none()
            }
            Message::ToggleSafe => {
                if !self.browser.is_active() {
                    let next = self.viewport_display.safe_zones.next();
                    self.set_safe_zone_mode(next);
                }
                Task::none()
            }
            Message::SetSafeZoneMode(mode) => {
                if !self.browser.is_active() {
                    self.set_safe_zone_mode(*mode);
                }
                Task::none()
            }
            Message::ToggleBypassAllFx => {
                if !self.browser.is_active() {
                    self.toggle_bypass_all_fx();
                }
                Task::none()
            }
            Message::SetClipFit(mode) => {
                if !self.browser.is_active() {
                    let _ = self.set_clip_fit(*mode);
                }
                Task::none()
            }
            Message::ToggleZoom => {
                self.native_zoom = !self.native_zoom;
                Task::none()
            }
            Message::ToggleSnap => {
                self.snap_enabled = !self.snap_enabled;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(crate) fn handle_toast(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::DismissToast(id) => {
                self.dismiss_toast(id);
                Task::none()
            }
            Message::ToastHover(id, hovered) => {
                self.update_toast_hover(id, hovered);
                Task::none()
            }
            Message::ToastAction(id) => self.run_toast_action(id),
            Message::SummaryCopied => {
                self.notify_copied();
                Task::none()
            }
            Message::Revealed(result) => {
                if let Err(err) = result {
                    self.record_action_error(err);
                }
                Task::none()
            }
            Message::DismissActionError => {
                self.dismiss_toast(self.notice_id);
                self.action_error = None;
                Task::none()
            }
            _ => Task::none(),
        }
    }
}

pub(crate) fn next_shuttle_rate(current: ShuttleRate, playing: bool, forward: bool) -> ShuttleRate {
    let rate = |numerator| ShuttleRate::new(numerator, 1).unwrap_or(ShuttleRate::PAUSED);
    if !playing || current.numerator() == 0 {
        return if forward {
            ShuttleRate::NORMAL
        } else {
            rate(-1)
        };
    }
    if forward {
        if current.numerator() < 0 {
            return ShuttleRate::NORMAL;
        }
        match (current.numerator(), current.denominator()) {
            (1, 1) => rate(2),
            (2, 1) => rate(4),
            (4, 1) => rate(8),
            _ => rate(8),
        }
    } else {
        if current.numerator() > 0 {
            return rate(-1);
        }
        match (-current.numerator(), current.denominator()) {
            (1, 1) => rate(-2),
            (2, 1) => rate(-4),
            (4, 1) => rate(-8),
            _ => rate(-8),
        }
    }
}
