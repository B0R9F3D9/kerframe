mod path;
use crate::app::App;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}
#[derive(PartialEq, Eq)]
pub(in crate::app) enum ToastAction {
    Reveal(PathBuf),
    RelinkMedia,
    CopyError,
    Undo { revision: u64 },
}
impl ToastAction {
    pub(in crate::app) fn label(&self) -> &'static str {
        match self {
            Self::Reveal(_) => "Reveal",
            Self::RelinkMedia => "Relink",
            Self::CopyError => "Copy",
            Self::Undo { .. } => "Undo",
        }
    }
}
#[derive(Clone, Copy)]
pub(in crate::app) enum ToastLifetime {
    Timed {
        duration: Duration,
        elapsed: Duration,
        resumed_at: Option<Instant>,
    },
    Persistent,
}
impl ToastLifetime {
    pub(in crate::app) fn timed(now: Instant, duration: Duration) -> Self {
        Self::Timed {
            duration,
            elapsed: Duration::ZERO,
            resumed_at: Some(now),
        }
    }
    pub(in crate::app) fn hover(&mut self, inside: bool, now: Instant) {
        if let Self::Timed {
            elapsed,
            resumed_at,
            ..
        } = self
        {
            if inside {
                if let Some(start) = resumed_at.take() {
                    *elapsed += now.saturating_duration_since(start);
                }
            } else {
                resumed_at.get_or_insert(now);
            }
        }
    }
    pub(in crate::app) fn remaining(self, now: Instant) -> Option<Duration> {
        let Self::Timed {
            duration,
            elapsed,
            resumed_at,
        } = self
        else {
            return None;
        };
        let running =
            resumed_at.map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        Some(duration.saturating_sub(elapsed.saturating_add(running)))
    }
    pub(in crate::app) fn progress(self, now: Instant) -> Option<f32> {
        let Self::Timed { duration, .. } = self else {
            return None;
        };
        if duration.is_zero() {
            return Some(0.);
        }
        Some((self.remaining(now)?.as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.))
    }
}
pub(in crate::app) struct Toast {
    pub(in crate::app) id: u64,
    pub(in crate::app) message: String,
    pub(in crate::app) kind: ToastKind,
    pub(in crate::app) lifetime: ToastLifetime,
    pub(in crate::app) action: Option<ToastAction>,
    pub(in crate::app) detail: Option<String>,
    pub(in crate::app) repeats: Option<String>,
    pub(in crate::app) copied: bool,
    count: u32,
}
impl Toast {
    #[cfg(test)]
    pub(in crate::app) fn path(&self) -> Option<&Path> {
        if let Some(ToastAction::Reveal(path)) = &self.action {
            Some(path)
        } else {
            None
        }
    }
}
impl App {
    fn show_notice(
        &mut self,
        message: String,
        kind: ToastKind,
        action: Option<ToastAction>,
        duration: Option<Duration>,
    ) {
        if let Some(current) = &self.notice
            && matches!(current.lifetime, ToastLifetime::Persistent)
            && !matches!(kind, ToastKind::Error)
            && (duration.is_some() || matches!(current.kind, ToastKind::Error))
        {
            return;
        }
        let count = self
            .notice
            .as_ref()
            .filter(|t| t.message == message && t.kind == kind && t.action == action)
            .map_or(1, |t| t.count.saturating_add(1));
        self.action_error = matches!(action, Some(ToastAction::CopyError)).then(|| message.clone());
        self.notice_id = self.notice_id.wrapping_add(1);
        let now = Instant::now();
        let mut lifetime =
            duration.map_or(ToastLifetime::Persistent, |d| ToastLifetime::timed(now, d));
        lifetime.hover(self.toast_hover_owner.is_some(), now);
        let detail = match &action {
            Some(ToastAction::Reveal(p)) => Some(path::detail(p)),
            _ => None,
        };
        self.notice = Some(Toast {
            id: self.notice_id,
            message,
            kind,
            lifetime,
            action,
            detail,
            count,
            copied: false,
            repeats: (count > 1).then(|| format!("×{count}")),
        });
    }
    pub(in crate::app) fn notify_for(&mut self, message: String, duration: Duration) {
        self.show_notice(message, ToastKind::Info, None, Some(duration));
    }

    pub(in crate::app) fn notify(&mut self, message: String, path: Option<PathBuf>) {
        match path {
            Some(path) => self.show_notice(
                message,
                ToastKind::Success,
                Some(ToastAction::Reveal(path)),
                Some(Duration::from_secs(5)),
            ),
            None => self.show_notice(message, ToastKind::Info, None, Some(Duration::from_secs(4))),
        }
    }
    pub(in crate::app) fn project_saved(&mut self, path: &Path, save_as: bool) {
        self.show_notice(
            "Project saved".into(),
            ToastKind::Success,
            save_as.then(|| ToastAction::Reveal(path.to_owned())),
            Some(Duration::from_millis(3500)),
        );
    }
    pub(in crate::app) fn notify_copied(&mut self) {
        self.show_notice(
            "Copied".into(),
            ToastKind::Info,
            None,
            Some(Duration::from_secs(3)),
        );
    }
    pub(in crate::app) fn notify_bulk_delete(&mut self, count: usize) {
        self.show_notice(
            format!("Deleted {count} clips"),
            ToastKind::Info,
            Some(ToastAction::Undo {
                revision: self.snapshot.revision(),
            }),
            Some(Duration::from_secs(6)),
        );
    }
    pub(in crate::app) fn notify_missing_media(&mut self, relinked: Option<usize>) {
        let count = self
            .snapshot
            .project()
            .assets
            .values()
            .filter(|a| a.status == kerframe_core::AssetStatus::MissingMedia)
            .count();
        if count > 0 {
            self.show_notice(
                format!("Offline media · {count}"),
                ToastKind::Warning,
                Some(ToastAction::RelinkMedia),
                None,
            );
            if let Some(n) = relinked
                && let Some(t) = self
                    .notice
                    .as_mut()
                    .filter(|t| matches!(t.action, Some(ToastAction::RelinkMedia)))
            {
                t.detail = Some(format!("Relinked {n} asset(s)"));
            }
        } else if let Some(n) = relinked {
            self.notify(format!("Relinked {n} asset(s)"), None);
        }
    }
    pub(in crate::app) fn record_action_error(&mut self, message: String) {
        tracing::warn!(%message,"editor action rejected");
        self.show_notice(
            message,
            ToastKind::Error,
            Some(ToastAction::CopyError),
            None,
        );
    }
    pub(in crate::app) fn record_action_warning(&mut self, message: String) {
        tracing::warn!(%message, "editor action warning");
        self.show_notice(
            message,
            ToastKind::Warning,
            Some(ToastAction::CopyError),
            Some(Duration::from_secs(7)),
        );
    }
    pub(in crate::app) fn dismiss_toast(&mut self, id: u64) {
        if self.notice.take_if(|t| t.id == id).is_some() {
            self.toast_hover_owner = None;
            self.action_error = None;
        }
    }
    pub(in crate::app) fn update_toast_hover(&mut self, id: u64, hover: bool) {
        let Some(t) = self.notice.as_mut() else {
            return;
        };
        // A replacement inherits the mouse area, including an exit already queued by its predecessor.
        if t.id == id || (!hover && self.toast_hover_owner == Some(id)) {
            self.toast_hover_owner = hover.then_some(id);
            t.lifetime.hover(hover, Instant::now());
        }
    }
    pub(in crate::app) fn handle_toast_visibility(&mut self, was_hidden: bool) {
        self.toast_hover_owner = None;
        if let Some(t) = &self.notice
            && matches!(t.lifetime, ToastLifetime::Timed { .. })
            && (!was_hidden || t.lifetime.remaining(Instant::now()) == Some(Duration::ZERO))
        {
            self.dismiss_toast(t.id);
        }
    }
}
