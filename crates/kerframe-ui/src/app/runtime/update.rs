//! Central message coordinator for the application.

use super::*;

impl App {
    pub(super) fn update(&mut self, message: Message) -> Task<Message> {
        if !matches!(
            message,
            Message::Browser(..)
                | Message::TransportEvent(_)
                | Message::TransportStatus
                | Message::PreviewInitialized
                | Message::PlaybackInitialized
                | Message::TimelineMediaReady
                | Message::ToastTick
                | Message::ToastHover(_)
                | Message::Reveal
                | Message::Revealed(_)
                | Message::DismissActionError
                | Message::Frame
                | Message::ColorSpaceChecked { .. }
                | Message::WindowOpened(_)
                | Message::WindowResized(_)
                | Message::SystemFontsScan
                | Message::SystemFontsLoaded
                | Message::TopMenuCursor(_)
                | Message::SubmenuGraceElapsed { .. }
        ) {
            self.browser.set_options_closed();
        }
        if matches!(message, Message::Action(Action::Close)) && self.active_menu.is_some() {
            self.dismiss_top_menu();
            return Task::none();
        }
        if self.active_menu.is_some()
            && matches!(
                message,
                Message::NewProject
                    | Message::OpenProject
                    | Message::RequestSave
                    | Message::RequestSaveAs
                    | Message::OpenProjectSettings
                    | Message::OpenRecent(_)
                    | Message::Action(_)
                    | Message::Undo
                    | Message::Redo
                    | Message::TogglePanel(_)
                    | Message::SetPreviewScale(_)
                    | Message::ResetLayout
            )
        {
            self.close_top_menu();
        }
        if matches!(
            message,
            Message::Action(_)
                | Message::Edit(..)
                | Message::MoveClips(..)
                | Message::MoveClipToNewTrack { .. }
                | Message::AddTrack(_)
                | Message::SplitClip { .. }
                | Message::Property(_)
        ) {
            self.menu = None;
            self.gap_menu = None;
        }
        let was_renaming = self.rename_active();
        let keep_rename = match &message {
            Message::Rename(..) | Message::RenameFocus { .. } => true,
            Message::Property(change) => matches!(**change, PropertyChange::TrackName { .. }),
            Message::Undo | Message::Redo => true,
            Message::Menu(..)
            | Message::GapMenu(..)
            | Message::BeginRename(_)
            | Message::Edit(..)
            | Message::MoveClips(..)
            | Message::MoveClipToNewTrack { .. }
            | Message::Select(_)
            | Message::SelectToggle(_)
            | Message::SelectRange(_)
            | Message::SelectMany(..)
            | Message::AddTrack(_)
            | Message::SplitClip { .. }
            | Message::MoveClip { .. } => false,
            _ => true,
        };
        if !keep_rename {
            self.clear_rename_state();
        }
        match message {
            Message::Browser(event) => self.browser_event(event),
            Message::Action(a) => {
                if a == Action::Close {
                    self.browser.clear_drag();
                }
                if matches!(a, Action::In | Action::Out)
                    && self
                        .browser
                        .mark_active_source_in_out(a, self.transport.playhead_us())
                {
                    return Task::none();
                }
                if a == Action::ExportStill {
                    self.clear_rename_state();
                    return self.export_still_frame();
                }
                if a == Action::Close {
                    self.clear_rename_state();
                    self.action(a);
                    if was_renaming {
                        return iced::advanced::widget::operate(
                            iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                        );
                    }
                } else if !self.rename_active() && self.active_interactive_edit().is_none() {
                    self.action(a);
                }
                Task::none()
            }
            Message::Menu(point, c, t, time) => {
                self.clear_rename_state();
                self.gap_menu = None;
                if let Some(id) = &c
                    && !self.selected_clips.contains(id)
                {
                    self.selected_clips = BTreeSet::from([id.clone()]);
                    self.selection_anchor = Some(id.clone());
                    self.clear_timeline_caches();
                } else if let Some(id) = &c {
                    self.selection_anchor = Some(id.clone());
                }
                self.menu = Some((point, c, t, time));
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
                self.gap_menu = Some((point, track, time));
                if was_renaming {
                    return iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus::<Message>(),
                    );
                }
                Task::none()
            }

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
            Message::Edit(i, r, c) => {
                if self.snapshot.identity() == i && self.snapshot.revision() == r {
                    let _ = self.apply_gesture_transaction(Transaction::new(
                        "Timeline edit",
                        EditSource::Human,
                        vec![*c],
                    ));
                }
                Task::none()
            }
            Message::MoveClips(snapshot_id, revision, commands) => {
                if snapshot_id == self.snapshot.identity()
                    && revision == self.snapshot.revision()
                    && !commands.is_empty()
                    && self
                        .apply_gesture_transaction(Transaction::new(
                            "Move clips",
                            EditSource::Human,
                            commands,
                        ))
                        .is_err()
                {
                    self.preview_controller.cancel_interactions(true);
                }
                Task::none()
            }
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
                let input_id = headers::track_name_input_id(&track_id);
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

            Message::WindowOpened(window) => {
                self.window = Some(window);
                self.color_space_attempts = 0;
                if !cfg!(target_os = "macos") {
                    self.srgb_configured = true;
                    return Task::none();
                }
                self.srgb_configured = false;
                self.color_space_attempts = 1;
                macos::configure_window_task(window)
                    .map(move |applied| Message::ColorSpaceChecked { window, applied })
            }
            Message::Frame => {
                if !cfg!(target_os = "macos") || self.srgb_configured {
                    return Task::none();
                }
                if self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS {
                    return Task::none();
                }
                self.color_space_attempts = self.color_space_attempts.saturating_add(1);
                match self.window {
                    Some(window) => macos::configure_window_task(window)
                        .map(move |applied| Message::ColorSpaceChecked { window, applied }),
                    None => Task::none(),
                }
            }
            Message::ColorSpaceChecked { window, applied } => {
                if self.window == Some(window) && applied {
                    self.srgb_configured = true;
                } else if self.window == Some(window)
                    && self.color_space_attempts >= MAX_COLOR_SPACE_ATTEMPTS
                {
                    tracing::warn!(
                        "could not configure CAMetalLayer sRGB before first-present budget"
                    );
                }
                Task::none()
            }
            Message::TogglePlayback | Message::StepFrame(_)
                if self.browser.active_source_is_still() =>
            {
                Task::none()
            }
            Message::TogglePlayback => {
                self.reset_scrub();
                self.preview_controller.toggle_playback();
                self.browser.wake_cards_workers();
                if !self.transport.is_playing() {
                    self.browser
                        .sync_active_source_to_playhead(self.transport.playhead_us());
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
            Message::Seek(time_us) => {
                self.preview_controller.programmatic_seek(time_us);
                Task::none()
            }
            Message::StepFrame(delta) => {
                if self.browser.active_source_exists() {
                    return self.browser_event(browser::Event::StepSource(delta));
                }
                self.reset_scrub();
                self.transport.pause();
                let current_us = self.transport.playhead_us();
                let fps = self.snapshot.project().canvas.fps;
                let current_frame = fps.us_to_rounded_frame_floor(current_us);
                let target_frame = current_frame.saturating_add(delta).max(0);
                let target_us = fps.frame_to_us_round(target_frame);
                self.transport.seek(target_us);
                self.submit_preview_request();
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
                let ended = matches!(event.event, kerframe_audio::PlaybackEvent::EndOfInput);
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
                Task::none()
            }
            Message::PlaybackInitialized => {
                self.install_playback_result();
                Task::none()
            }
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
                self.set_timeline_tool(tool);
                Task::none()
            }
            Message::ToastTick => {
                if !self.toast_hover {
                    self.toast_ticks = self.toast_ticks.saturating_sub(1);
                    if self.toast_ticks == 0 {
                        self.status_notice = None;
                        self.toast_path = None;
                    }
                }
                Task::none()
            }
            Message::ToastHover(h) => {
                self.toast_hover = h;
                Task::none()
            }
            Message::Reveal => {
                let Some(path) = self.toast_path.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || panels::reveal(&path))
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())
                    },
                    Message::Revealed,
                )
            }
            Message::Revealed(result) => {
                if let Err(err) = result {
                    self.record_action_error(err);
                }
                Task::none()
            }
            Message::DismissActionError => {
                self.toast_ticks = 0;
                self.toast_hover = false;
                self.status_notice = None;
                self.toast_path = None;
                self.action_error = None;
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
                let (dx, factor) = crate::timeline::wheel_parameters(delta);
                let bound = timeline_bound_us(self.snapshot.project());
                self.set_timeline_view(self.timeline_view.wheel(dx, factor, x, width, bound));
                Task::none()
            }
            Message::SplitClip { clip_id, at_us } => {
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
            Message::TimelineBounds { width, height } => {
                self.timeline_bounds = (width, height);
                self.sync_timeline_media();
                Task::none()
            }
            Message::TimelineMediaReady => {
                let _ = self.timeline_media.process_ready_events();
                self.sync_timeline_media();
                Task::none()
            }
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
            Message::NewProject => self.request_destructive(DestructiveIntent::NewProject),
            Message::OpenProject => self.request_destructive(DestructiveIntent::Open),
            Message::OpenRecent(path) => {
                self.request_destructive(DestructiveIntent::OpenRecent(path))
            }
            Message::RequestSave => self.request_save(),
            Message::RequestSaveAs => self.request_save_as(),
            Message::OpenProjectSettings => {
                self.open_project_settings();
                Task::none()
            }
            Message::ProjectSettingsInput(field, value) => {
                self.project_settings_input(field, value);
                Task::none()
            }
            Message::DismissWelcome => {
                self.show_welcome = false;
                Task::none()
            }
            Message::Fps(label) => {
                if let Some(d) = self.project_settings.as_mut() {
                    d.custom = label == "Custom";
                    if let Some((_, n, k)) = panels::FPS.iter().find(|v| v.0 == label) {
                        d.fps_num = n.to_string();
                        d.fps_den = k.to_string();
                    }
                }
                Task::none()
            }
            Message::ProjectSettingsAspect(preset) => {
                self.project_settings_aspect(preset);
                Task::none()
            }
            Message::ApplyProjectSettings => {
                self.apply_project_settings();
                Task::none()
            }
            Message::CancelProjectSettings => {
                self.project_settings = None;
                Task::none()
            }
            Message::UnsavedDecision(decision) => self.apply_unsaved_decision(decision),
            Message::SavePickFinished { token, path } => self.handle_save_pick(token, path),
            Message::OpenPickFinished { token, path } => self.handle_open_pick(token, path),
            Message::SaveFinished {
                token,
                path,
                project,
                result,
            } => self.handle_save_finished(token, path, project, result),
            Message::OpenFinished {
                token,
                path,
                result,
            } => self.handle_open_finished(token, path, result),
            Message::CloseRequested => self.request_destructive(DestructiveIntent::CloseWindow),
            Message::WindowResized(size) => {
                self.viewport_size = size;
                self.clamp_layout_to_viewport();
                Task::none()
            }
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
                self.commit_splitter(kind, size);
                Task::none()
            }
            Message::SetLeftTab(tab) => {
                let mut refresh = Task::none();
                if self.layout.active_left_tab != tab {
                    self.browser.clear_drag();
                    self.layout.active_left_tab = tab;
                    self.schedule_layout_save();
                    if tab == LeftTab::Explorer && self.browser.has_dir() {
                        let path = self.browser.dir_path();
                        refresh = self.browser_event(browser::Event::Refresh(path));
                    }
                }
                refresh
            }
            Message::SetInspectorTab(tab) => {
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
                self.panel_menu = Some((point, kind));
                Task::none()
            }
            Message::TopMenu(menu) => {
                self.toggle_top_menu(menu);
                Task::none()
            }
            Message::TopMenuHover(menu) => {
                self.hover_top_menu(menu);
                Task::none()
            }
            Message::TopMenuCursor(point) => self.handle_top_menu_cursor(point),
            Message::SubmenuGraceElapsed { generation } => {
                self.handle_submenu_grace_elapsed(generation);
                Task::none()
            }
            Message::CloseTopMenu => {
                self.close_top_menu();
                Task::none()
            }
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
                self.safe_zones = !self.safe_zones;
                self.native_zoom = false;
                Task::none()
            }
            Message::ToggleZoom => {
                self.native_zoom = !self.native_zoom;
                self.safe_zones = false;
                Task::none()
            }
            Message::ToggleSnap => {
                self.snap_enabled = !self.snap_enabled;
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
            Message::FileDropped(path) => self.handle_file_dropped(path),
            #[cfg(test)]
            Message::ImportFinished {
                generation,
                path,
                result,
            } => self.handle_import_finished(
                generation,
                path,
                result,
                browser::Destination::Timeline(self.transport.playhead_us(), None),
            ),
            Message::MatchFirstClip => self.accept_match_first_clip(),
            Message::DismissMatchBanner => self.dismiss_match_first_clip(),
            Message::SetMatchFirstClipPolicy(policy) => self.set_match_first_clip_policy(policy),
            Message::CreateBin => self.create_bin_action(None),
            Message::CreateChildBin(parent) => self.create_bin_action(Some(parent)),
            Message::BeginRenameBin(bin_id) => {
                self.bin_rename = self
                    .snapshot
                    .project()
                    .bins
                    .iter()
                    .find(|bin| bin.id == bin_id)
                    .map(|bin| (bin_id, bin.name.clone()));
                self.media_menu = None;
                Task::none()
            }
            Message::BinRenameInput(value) => {
                if let Some((_, current)) = self.bin_rename.as_mut() {
                    *current = value;
                }
                Task::none()
            }
            Message::CommitBinRename => {
                self.commit_bin_rename();
                Task::none()
            }
            Message::CancelBinRename => {
                self.bin_rename = None;
                Task::none()
            }
            Message::RemoveBin(bin_id) => {
                self.remove_bin_action(bin_id);
                Task::none()
            }
            Message::MoveAssetToBin(asset_id, bin_id) => {
                self.move_asset_to_bin_action(asset_id, bin_id);
                Task::none()
            }
            Message::SelectAsset(asset_id) => {
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::OpenAssetSource(asset_id) => {
                if let Some(asset) = self.snapshot.project().find_asset(&asset_id) {
                    self.open_source(asset.clone());
                }
                self.asset_selection = Some(asset_id);
                Task::none()
            }
            Message::SelectBin(bin_id) => {
                self.browser.toggle_selected_bin(bin_id);
                Task::none()
            }
            Message::MediaMenu(point, target) => {
                self.menu = None;
                self.gap_menu = None;
                self.panel_menu = None;
                self.close_top_menu();
                self.media_menu = Some((point, target));
                Task::none()
            }
            Message::RelinkMissingMedia => self.begin_relink_dialog(),
            Message::RelinkPickFinished { generation, path } => {
                self.handle_relink_pick(generation, path)
            }
            Message::RelinkPicked(path) => self.begin_relink_path(path),
            Message::RelinkFinished { generation, result } => {
                self.handle_relink_finished(generation, result)
            }
            Message::StillPickFinished { token, path } => self.handle_still_pick(token, path),
            Message::StillExportFinished { path, result } => {
                self.handle_still_finished(path, result)
            }
        }
    }
}
