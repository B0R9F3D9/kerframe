//! Central message coordinator for the application.

mod actions;
mod helpers;
mod messages;
mod session;

use crate::app::Action;
use crate::app::App;
use crate::app::Message;
use crate::app::Message as M;
use crate::app::PanelKind;
#[cfg(target_os = "macos")]
use crate::boot::platform;
pub(crate) use crate::commands::keymap::custom_shortcut;
use crate::modals::settings::SettingsMessage;
use crate::panes::browser;
use crate::panes::timeline::TimelineTool;
pub(crate) use helpers::next_shuttle_rate;
use iced::Task;
use iced::keyboard::{
    Event, Key, Modifiers,
    key::{Code, Named, Physical},
};
use kerframe_core::PropertyChange;
use kerframe_design::widgets::toast::ToastLifetime;
use kerframe_render::PreviewScale;

pub(crate) fn shortcut(event: iced::Event) -> Option<Message> {
    const NONE: Modifiers = Modifiers::empty();
    const CMD: Modifiers = Modifiers::COMMAND;
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const CMD_SHIFT: Modifiers = Modifiers::COMMAND.union(Modifiers::SHIFT);

    let iced::Event::Keyboard(Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat: false,
        ..
    }) = event
    else {
        return None;
    };

    match (key, modifiers) {
        (Key::Named(Named::Escape), NONE) => return Some(Message::Action(Action::Close)),
        (Key::Named(Named::Delete | Named::Backspace), SHIFT) => {
            return Some(Message::Action(Action::RippleDelete));
        }
        (Key::Named(Named::Delete | Named::Backspace), NONE) => {
            return Some(Message::Action(Action::Delete));
        }
        _ => {}
    }

    let Physical::Code(code) = physical_key else {
        return None;
    };

    #[cfg(target_os = "macos")]
    let modifiers = if modifiers.contains(Modifiers::CTRL) && !modifiers.contains(CMD) {
        (modifiers - Modifiers::CTRL) | CMD
    } else {
        modifiers
    };
    let msg = match (code, modifiers) {
        (Code::Enter, NONE) => Message::Browser(browser::Event::OpenSelection),
        (Code::Space, NONE) => Message::TogglePlayback,
        (Code::KeyC, NONE) => Message::SetTimelineTool(TimelineTool::Razor),
        (Code::KeyV, NONE) => Message::SetTimelineTool(TimelineTool::Move),
        (Code::KeyC, CMD) => Message::Action(Action::Copy),
        (Code::KeyX, CMD) => Message::Action(Action::Cut),
        (Code::KeyV, CMD) => Message::Action(Action::Paste),
        (Code::KeyX, ALT) => Message::Action(Action::Clear),
        (Code::KeyA, NONE) => Message::Action(Action::Forward),
        (Code::KeyD, NONE) => Message::Action(Action::Toggle),
        (Code::KeyL, CMD) => Message::Action(Action::ToggleLinkGroup),
        (Code::KeyI, NONE) => Message::Action(Action::In),
        (Code::KeyO, NONE) => Message::Action(Action::Out),
        (Code::KeyS, CMD) => Message::RequestSave,
        (Code::KeyS, CMD_SHIFT) => Message::RequestSaveAs,
        (Code::KeyO, CMD) => Message::OpenProject,
        (Code::KeyN, CMD) => Message::NewProject,
        (Code::KeyZ, CMD) => Message::Undo,
        (Code::KeyZ, CMD_SHIFT) => Message::Redo,
        (Code::Comma, CMD) => Message::Settings(SettingsMessage::Open),
        (Code::Digit1, CMD) => Message::SetPreviewScale(PreviewScale::Full),
        (Code::Digit2, CMD) => Message::SetPreviewScale(PreviewScale::Half),
        (Code::Digit3, CMD) => Message::SetPreviewScale(PreviewScale::Quarter),
        (Code::Digit4, CMD) => Message::SetPreviewScale(PreviewScale::Eighth),
        (Code::KeyJ, NONE) => Message::ShuttleReverse,
        (Code::KeyK, NONE) => Message::ShuttleStop,
        (Code::KeyL, NONE) => Message::ShuttleForward,
        (Code::KeyM, NONE) => Message::Action(Action::AddMarker),
        (Code::KeyM, SHIFT) => Message::Action(Action::NextMarker),
        (Code::KeyM, CMD_SHIFT) => Message::Action(Action::PreviousMarker),
        (Code::Digit1, SHIFT) => Message::TogglePanel(PanelKind::Left),
        (Code::Digit2, SHIFT) => Message::TogglePanel(PanelKind::Inspector),
        (Code::Digit3, SHIFT) => Message::TogglePanel(PanelKind::Timeline),
        _ => return None,
    };

    Some(msg)
}

impl App {
    /// Opens the modal Settings window and starts background discovery tasks.
    pub fn open_settings(&mut self) -> Task<Message> {
        self.update(Message::Settings(SettingsMessage::Open))
    }

    pub(crate) fn update(&mut self, message: Message) -> Task<Message> {
        if self.recovery_prompt.is_some()
            && !matches!(
                message,
                Message::Mcp(_)
                    | Message::RecoveryLoaded { .. }
                    | Message::RecoveryDiscarded { .. }
                    | Message::RecoveryRecover(_)
                    | Message::RecoveryDiscard(_)
                    | Message::RecoveryDiscardAll
                    | Message::AutosaveEvent(_)
                    | Message::WindowOpened(_)
                    | Message::WindowResized(_)
                    | Message::WindowScaleFactor(_)
                    | Message::DeviceLost(_)
                    | Message::DismissToast(_)
                    | Message::ToastHover(..)
                    | Message::PreviewInitialized
                    | Message::PlaybackInitialized
                    | Message::TransportEvent(_)
                    | Message::TransportStatus
                    | Message::TimelineMediaReady
                    | Message::SystemFontsScan
                    | Message::SystemFontsLoaded
                    | Message::ExportStatus(_)
                    | Message::DiagnosticsFinished(_)
                    | Message::Frame
                    | Message::ColorSpaceChecked { .. }
                    | Message::CloseRequested
            )
        {
            return Task::none();
        }
        if self.hud.panel.is_some() && matches!(message, Message::Action(Action::Close)) {
            self.hud.panel = None;
            return Task::none();
        }

        if matches!(
            message,
            Message::WindowOpened(_)
                | Message::WindowScaleFactor(_)
                | Message::PreviewInitialized
                | Message::WindowResized(_)
                | Message::ToggleTelemetry
        ) {
            self.hud.store.set_budget(self.gpu_slot.frame_budget_us());
        }

        let was_hidden = self.toast_hidden();
        if crate::panes::inspector::pre_update(self, &message) {
            return Task::none();
        }

        let discrete = matches!(&message, Message::TransportEvent(e) if matches!(e.event, kerframe_audio::PlaybackEvent::Device { .. }))
            || matches!(message, Message::PreviewInitialized);
        let task = self.handle_message(message);

        if discrete {
            self.hud.refresh()
        }

        if self.palette.open || self.settings_modal.is_some() || self.color_picker.is_open() {
            self.hud.panel = None
        }

        if was_hidden != self.toast_hidden() {
            self.handle_toast_visibility(was_hidden);
        }

        #[cfg(target_os = "macos")]
        macos::set_dirty(self.is_project_dirty());

        task
    }

    fn handle_message(&mut self, message: Message) -> Task<Message> {
        if let Message::Mcp(delivery) = &message {
            self.mcp_delivery(delivery);
            return Task::none();
        }
        if matches!(message, Message::TelemetryTick | Message::MemoryPurged(_)) {
            return self.hud_event(&message);
        }
        if let Some(task) = self.handle_message_close_input_guards(&message) {
            return task;
        }
        if let Some(task) = self.handle_message_close_toast_guard(&message) {
            return task;
        }
        if let Some(task) = self.handle_settings_modal_guard(&message) {
            return task;
        }
        self.close_browser_options_for_message(&message);
        if let Some(task) = self.handle_message_overlay_guards(&message) {
            return task;
        }
        self.reset_selection_editing_for_message(&message);
        self.clear_transient_menus_for_message(&message);
        let was_renaming = self.prepare_rename_for_message(&message);
        self.dispatch_message(message, was_renaming)
    }

    fn handle_message_close_input_guards(&mut self, message: &Message) -> Option<Task<Message>> {
        if matches!(message, Message::Action(Action::Close))
            && !self.toast_hidden()
            && self.inspector.cancel_active_input()
        {
            return Some(Task::none());
        }
        if self.export_modal.is_some() && matches!(message, Message::Action(Action::Close)) {
            if let Some(state) = self.export_modal.as_mut()
                && state.dismiss_dropdown()
            {
                return Some(Task::none());
            }
            self.export_modal = None;
            return Some(Task::none());
        }
        None
    }

    fn handle_message_close_toast_guard(&mut self, message: &Message) -> Option<Task<Message>> {
        if matches!(message, Message::Action(Action::Close))
            && self.selected_clips.is_empty()
            && !self.toast_hidden()
            && !self.edit_input_blocked()
            && self.active_menu.is_none()
            && self.menu.is_none()
            && self.panel_menu.is_none()
            && self.media_menu.is_none()
            && self.gap_menu.is_none()
            && self.marker_menu.is_none()
            && self.bin_rename.is_none()
            && !self.browser.options_open()
            && self
                .notice
                .as_ref()
                .is_some_and(|toast| matches!(toast.lifetime, ToastLifetime::Persistent))
        {
            self.dismiss_toast(self.notice_id);
            return Some(Task::none());
        }
        None
    }

    fn handle_settings_modal_guard(&mut self, message: &Message) -> Option<Task<Message>> {
        if self.settings_modal.is_some() && !matches!(message, Message::Settings(_)) {
            if matches!(message, Message::Action(Action::Close)) {
                return Some(self.handle_settings_message(SettingsMessage::Close));
            }
            let background_event = matches!(
                message,
                Message::Browser(_)
                    | Message::TransportEvent(_)
                    | Message::TransportStatus
                    | Message::PreviewInitialized
                    | Message::ExportStatus(_)
                    | Message::PlaybackInitialized
                    | Message::TimelineMediaReady
                    | Message::DismissToast(_)
                    | Message::ToastHover(..)
                    | Message::ToastAction(_)
                    | Message::SummaryCopied
                    | Message::Revealed(_)
                    | Message::DismissActionError
                    | Message::Frame
                    | Message::ColorSpaceChecked { .. }
                    | Message::WindowOpened(_)
                    | Message::WindowResized(_)
                    | Message::WindowScaleFactor(_)
                    | Message::SystemFontsScan
                    | Message::SystemFontsLoaded
                    | Message::DeviceLost(_)
                    | Message::AutosaveEvent(_)
                    | Message::DiagnosticsFinished(_)
                    | Message::CloseRequested
            );
            if !background_event {
                return Some(Task::none());
            }
        }
        None
    }

    fn close_browser_options_for_message(&mut self, message: &Message) {
        if !matches!(
            message,
            Message::Browser(..)
                | Message::TransportEvent(_)
                | Message::TransportStatus
                | Message::PreviewInitialized
                | Message::PlaybackInitialized
                | Message::TimelineMediaReady
                | Message::DismissToast(_)
                | Message::ToastHover(..)
                | Message::ToastAction(_)
                | Message::SummaryCopied
                | Message::Revealed(_)
                | Message::DismissActionError
                | Message::Frame
                | Message::ColorSpaceChecked { .. }
                | Message::WindowOpened(_)
                | Message::WindowResized(_)
                | Message::WindowScaleFactor(_)
                | Message::SystemFontsScan
                | Message::SystemFontsLoaded
                | Message::TopMenuCursor(_)
                | Message::SubmenuGraceElapsed { .. }
        ) {
            self.browser.set_options_closed();
        }
    }

    fn handle_message_overlay_guards(&mut self, message: &Message) -> Option<Task<Message>> {
        if matches!(message, Message::Action(Action::Close))
            && self.active_interactive_edit().is_some_and(|edit| {
                edit.kind == kerframe_session::playback::preview_control::InteractiveEditKind::Gizmo
            })
        {
            self.preview_controller.cancel_interactions(true);
            return Some(Task::none());
        }
        if matches!(message, Message::Action(Action::Close)) && self.active_menu.is_some() {
            self.dismiss_top_menu();
            return Some(Task::none());
        }
        if self.active_menu.is_some()
            && matches!(
                message,
                Message::NewProject
                    | Message::OpenProject
                    | Message::RequestSave
                    | Message::RequestSaveAs
                    | Message::OpenLogs
                    | Message::ExportDiagnostics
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
        None
    }

    fn reset_selection_editing_for_message(&mut self, message: &Message) {
        if matches!(
            message,
            Message::Select(_)
                | Message::SelectToggle(_)
                | Message::SelectRange(_)
                | Message::SelectMany(..)
                | Message::SetInspectorTab(_)
        ) {
            crate::panes::inspector::reset_inspector_editing(self);
        }
    }

    fn clear_transient_menus_for_message(&mut self, message: &Message) {
        if matches!(
            message,
            Message::Action(_)
                | Message::Edit(..)
                | Message::MoveClips(..)
                | Message::MoveClipToNewTrack { .. }
                | Message::AddTrack(_)
                | Message::SplitClip { .. }
                | Message::SplitClipSingle { .. }
                | Message::Property(_)
                | Message::AddMarkerAt(_)
                | Message::MarkerMenu(..)
                | Message::SetMarkerColor(..)
        ) {
            self.menu = None;
            self.gap_menu = None;
            self.marker_menu = None;
        }
    }

    fn prepare_rename_for_message(&mut self, message: &Message) -> bool {
        let was_renaming = self.rename_active();
        let keep_rename = match message {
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
            | Message::SplitClipSingle { .. }
            | Message::MoveClip { .. } => false,
            _ => true,
        };
        if !keep_rename {
            self.clear_rename_state();
        }
        was_renaming
    }

    fn dispatch_message(&mut self, message: M, renaming: bool) -> Task<Message> {
        match message {
            m @ (M::ToggleTelemetry | M::ToggleJobs | M::CloseHud) => self.handle_hud(&m),
            m @ (M::TelemetryTick | M::PurgeMemory | M::MemoryPurged(_)) => self.handle_hud(&m),
            m @ (M::ClearFinished | M::CancelJob(_)) => self.handle_hud(&m),
            m @ (M::ExportModal(_) | M::Mcp(_) | M::OpenMcp) => self.handle_shell(m, renaming),
            m @ (M::ExportStatus(_) | M::Palette(_)) => self.handle_shell(m, renaming),
            m @ (M::Settings(_) | M::Browser(_) | M::Action(_)) => self.handle_shell(m, renaming),
            m @ (M::Menu(..) | M::GapMenu(..) | M::AddMarkerAt(_)) => self.handle_menu(m, renaming),
            m @ (M::MarkerMenu(..) | M::BeginRenameMarker(_)) => self.handle_marker(m, renaming),
            m @ M::MarkerRenameInput(_) => self.handle_marker(m, renaming),
            m @ (M::CommitMarkerRename | M::CancelMarkerRename) => self.handle_marker(m, renaming),
            m @ M::SetMarkerColor(..) => self.handle_marker(m, renaming),
            m @ (M::ShuttleForward | M::ShuttleReverse | M::ShuttleStop) => self.handle_shuttle(&m),
            m @ (M::TogglePlayback | M::StepFrame(_)) => self.handle_shuttle(&m),
            m @ (M::Seek(_) | M::SetPreviewScale(_)) => self.handle_transport(m),
            m @ (M::TransportEvent(_) | M::TransportStatus) => self.handle_transport(m),
            m @ (M::PreviewInitialized | M::PlaybackInitialized) => self.handle_transport(m),
            m @ (M::WindowOpened(_) | M::DeviceLost(_) | M::Frame) => self.handle_window(m),
            m @ (M::ColorSpaceChecked { .. } | M::WindowResized(_)) => self.handle_window(m),
            m @ M::WindowScaleFactor(_) => self.handle_window(m),
            m @ (M::Select(_) | M::SelectToggle(_) | M::SelectRange(_)) => self.handle_selection(m),
            m @ M::SelectMany(..) => self.handle_selection(m),
            m @ (M::Edit(..) | M::MoveClips(..) | M::CommitGizmoEdit(_)) => self.handle_edit(m),
            m @ (M::SplitClip { .. } | M::SplitClipSingle { .. }) => self.handle_split(m),
            m @ (M::MoveClip { .. } | M::MoveClipToNewTrack { .. }) => self.handle_move(m),
            m @ (M::SetTrackHeight { .. } | M::ToggleLoop | M::Rename(..)) => self.handle_track(m),
            m @ (M::RenameFocus { .. } | M::BeginRename(_)) => self.handle_track(m),
            m @ (M::CommitTrackGain { .. } | M::Property(_)) => self.handle_track(m),
            m @ M::AddTrack(_) => self.handle_track(m),
            m @ (M::Undo | M::Redo | M::SetTimelineTool(_)) => self.handle_timeline(&m),
            m @ (M::TimelineZoomIn | M::TimelineZoomOut) => self.handle_timeline(&m),
            m @ (M::TimelineFit | M::TimelineWheel { .. }) => self.handle_timeline(&m),
            m @ (M::TimelineBounds { .. } | M::TimelineMediaReady) => self.handle_timeline(&m),
            m @ (M::SetTheme(_) | M::SystemFontsScan | M::SystemFontsLoaded) => self.handle_env(m),
            m @ (M::TogglePanel(_) | M::SplitterCommitted(..)) => self.handle_layout(&m),
            m @ (M::SetLeftTab(_) | M::SetInspectorTab(_)) => self.handle_layout(&m),
            m @ (M::PanelMenu(..) | M::TopMenu(_) | M::TopMenuHover(_)) => self.handle_layout(&m),
            m @ (M::TopMenuCursor(_) | M::SubmenuGraceElapsed { .. }) => self.handle_layout(&m),
            m @ (M::CloseTopMenu | M::OpenRecentMenu | M::ResetLayout) => self.handle_layout(&m),
            m @ (M::ToggleSnap | M::ToggleLink | M::ToggleSafe) => self.handle_view(&m),
            m @ (M::ToggleZoom | M::SplitSelected | M::SetSafeZoneMode(_)) => self.handle_view(&m),
            m @ (M::ToggleBypassAllFx | M::SetClipFit(_)) => self.handle_view(&m),
            m @ (M::DismissToast(_) | M::ToastHover(..)) => self.handle_toast(m),
            m @ (M::ToastAction(_) | M::SummaryCopied | M::Revealed(_)) => self.handle_toast(m),
            m @ M::DismissActionError => self.handle_toast(m),
            m @ (M::NewProject | M::OpenProject | M::OpenRecent(_)) => self.handle_project(m),
            m @ (M::RequestSave | M::RequestSaveAs | M::OpenLogs) => self.handle_project(m),
            m @ (M::ExportDiagnostics | M::DiagnosticsFinished(_)) => self.handle_project(m),
            m @ (M::OpenProjectSettings | M::ProjectSettingsInput(..)) => self.handle_project(m),
            m @ (M::Fps(_) | M::DismissWelcome) => self.handle_project(m),
            m @ (M::ProjectSettingsAspect(_) | M::ApplyProjectSettings) => self.handle_project(m),
            m @ M::CancelProjectSettings => self.handle_project(m),
            m @ (M::UnsavedDecision(_) | M::RecoveryFound { .. }) => self.handle_recovery(m),
            m @ (M::RecoveryLoaded { .. } | M::RecoveryDiscarded { .. }) => self.handle_recovery(m),
            m @ (M::RecoveryRecover(_) | M::RecoveryDiscard(_)) => self.handle_recovery(m),
            m @ (M::RecoveryDiscardAll | M::AutosaveEvent(_)) => self.handle_recovery(m),
            m @ M::SavePickFinished { .. } => self.handle_recovery(m),
            m @ (M::OpenPickFinished { .. } | M::SaveFinished { .. }) => self.handle_recovery(m),
            m @ (M::OpenFinished { .. } | M::CloseRequested) => self.handle_recovery(m),
            m @ (M::FileDropped(_) | M::ImportCompleted { .. }) => self.handle_browser(m),
            m @ (M::MatchFirstClip | M::DismissMatchBanner) => self.handle_browser(m),
            m @ (M::SetMatchFirstClipPolicy(_) | M::CreateBin) => self.handle_browser(m),
            m @ (M::CreateChildBin(_) | M::BeginRenameBin(_)) => self.handle_browser(m),
            m @ (M::BinRenameInput(_) | M::CommitBinRename) => self.handle_browser(m),
            m @ (M::CancelBinRename | M::RemoveBin(_)) => self.handle_browser(m),
            m @ (M::MoveAssetToBin(..) | M::SelectAsset(_)) => self.handle_browser(m),
            m @ (M::OpenAssetSource(_) | M::SelectBin(_)) => self.handle_browser(m),
            m @ M::MediaMenu(..) => self.handle_browser(m),
            #[cfg(test)]
            m @ M::ImportFinished { .. } => self.handle_browser(m),
            m @ (M::RelinkMissingMedia | M::RelinkPickFinished { .. }) => self.handle_media(m),
            m @ (M::RelinkPicked(_) | M::RelinkFinished { .. }) => self.handle_media(m),
            m @ M::StillPickFinished { .. } => self.handle_media(m),
            m @ M::StillExportFinished { .. } => self.handle_media(m),
            m @ (M::InspectorCommit { .. } | M::InspectorBeginText(_)) => self.handle_inspector(m),
            m @ (M::InspectorText { .. } | M::InspectorSubmitText(_)) => self.handle_inspector(m),
            m @ M::InspectorCancelText(_) => self.handle_inspector(m),
            m @ M::InspectorCommand { .. } => self.handle_inspector(m),
            m @ M::InspectorAddColorGrade(_) => self.handle_inspector(m),
            m @ M::InspectorColorReset { .. } => self.handle_inspector(m),
            m @ M::InspectorAddEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorReorderEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorResetEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorRemoveEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorAddAudioEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorRemoveAudioEffect { .. } => self.handle_inspector(m),
            m @ M::InspectorDucking { .. } => self.handle_inspector(m),
            m @ M::InspectorTruePeakEnabled(_) => self.handle_inspector(m),
            m @ M::InspectorFreezeFrame(_) => self.handle_inspector(m),
            m @ M::InspectorTimeRemapReverse(_) => self.handle_inspector(m),
            m @ M::InspectorToggleSection(_) => self.handle_inspector(m),
            m @ M::InspectorHexInput { .. } => self.handle_inspector(m),
            m @ M::InspectorHexSubmit(_) => self.handle_inspector(m),
            m @ M::InspectorTextContentInput { .. } => self.handle_inspector(m),
            m @ M::InspectorTextContentSubmit(_) => self.handle_inspector(m),
            m @ (M::InspectorReveal(_) | M::ColorPicker(_)) => self.handle_inspector(m),
        }
    }

    fn handle_inspector(&mut self, message: M) -> Task<Message> {
        crate::panes::inspector::handle_inspector_message(self, message)
    }
}
