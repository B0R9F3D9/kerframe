use crate::app::App;
use crate::app::view::telemetry as drawer;
use crate::commands::Action;
use crate::modals::export::ExportBridge;
use crate::panes::telemetry::*;
use crate::protocol::Message;
use crate::protocol::jobs::{BackgroundJobsState, JobKind, JobStatus};
use iced::widget::shader::Program;
use kerframe_core::settings::AppSettings as Settings;
use kerframe_design::theme::ThemeRegistry;
use std::sync::{Arc, atomic::Ordering};

#[test]
fn idle_and_exclusive_panels() {
    let mut a = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    a.show_welcome = false;

    let before = (a.snapshot.revision(), a.can_undo());

    assert!(!a.hud_active());

    let _ = a.update(Message::ToggleTelemetry);

    assert_eq!(a.hud.panel, Some(Panel::Drawer));
    assert!(!a.hud_active());

    let chart = kerframe_design::widgets::sparkline::Chart {
        source: Arc::new(HudSparklineSource(Arc::clone(&a.hud.store))),
        colors: [iced::Color::TRANSPARENT; 8],
        budget: 1.,
    };

    assert!(
        <kerframe_design::widgets::sparkline::Chart as Program<Message>>::update(
            &chart,
            &mut (),
            &iced::Event::Window(iced::window::Event::RedrawRequested(
                iced::time::Instant::now()
            )),
            iced::Rectangle::default(),
            iced::mouse::Cursor::Unavailable
        )
        .is_none()
    );
    a.hud.store.record_frame(Default::default());

    assert!(a.hud_active());
    let _ = a.update(Message::TelemetryTick);

    assert!(!a.hud_active());
    let _ = a.update(Message::PurgeMemory);

    assert_eq!((a.snapshot.revision(), a.can_undo()), before);

    let _ = a.update(Message::ToggleJobs);

    assert_eq!(a.hud.panel, Some(Panel::Jobs));
    let _ = a.update(Message::Action(Action::Close));

    assert!(a.hud.panel.is_none());

    let _ = a.update(Message::ToggleTelemetry);

    let _ = a.update(Message::Palette(
        crate::modals::command_palette::Event::Toggle,
    ));

    assert!(a.hud.panel.is_none());

    let _ = a.update(Message::Palette(
        crate::modals::command_palette::Event::Toggle,
    ));

    let _ = a.update(Message::ToggleJobs);
    let _ = a.open_settings();

    assert!(a.hud.panel.is_none())
}

#[test]
fn independent_jobs_and_bounded_history() {
    let jobs = BackgroundJobsState::default();
    let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let id = jobs.start(JobKind::Peaks, "A".into(), Some(Arc::clone(&token)));
    let other = jobs.start(JobKind::Thumbnails, "B".into(), None);
    jobs.cancel(id);

    assert!(token.load(Ordering::Acquire));
    jobs.finish(id, None);

    assert_eq!(jobs.rows()[0].status, JobStatus::Cancelled);

    for i in 0..14 {
        let n = jobs.start(JobKind::CacheScan, i.to_string(), None);
        jobs.finish(n, Some("failure".into()))
    }

    assert_eq!(jobs.rows().len(), 13);
    assert!(matches!(jobs.rows()[0].status, JobStatus::Failed(_)));
    jobs.clear_finished();

    assert_eq!(jobs.active_count(), 1);
    assert_eq!(jobs.rows()[0].id, other);
    jobs.finish(other, None);

    assert_eq!(jobs.rows()[0].status, JobStatus::Completed);
}

#[test]
fn export_status_syncs_job_cancel_uses_bridge_and_action_opens_modal()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::ArcSwapOption;
    use kerframe_core::export::{ExportCommand, ExportStage, ExportStatus};
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
    let (_status_tx, status_rx) = tokio::sync::mpsc::unbounded_channel();
    let snapshot = Arc::new(ArcSwapOption::empty());
    let bridge = ExportBridge::new(cmd_tx, status_rx, snapshot);
    let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    app.attach_export_bridge_for_test(bridge);
    let status = ExportStatus {
        job_id: "job-1".into(),
        stage: ExportStage::Rendering,
        progress: 0.5,
        output_path: Some("/tmp/out.mp4".into()),
        ..Default::default()
    };
    let _ = app.update(Message::ExportStatus(status));
    let rows = app.hud.jobs.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, JobKind::Export);
    assert_eq!(rows[0].progress, Some(0.5));
    assert!(rows[0].cancellable);
    app.hud.jobs.cancel(rows[0].id);
    assert!(
        matches!(cmd_rx.try_recv(), Ok(kerframe_session::export::ExportRequest::Command { command, .. }) if matches!(*command, ExportCommand::CancelExport))
    );
    let _ = app.update(Message::Action(Action::Export));
    assert!(app.export_modal.is_some());
    Ok(())
}

#[test]
fn export_cancellation_waits_for_terminal_status() {
    use kerframe_core::export::{ExportCommand, ExportStage, ExportStatus};
    let jobs = BackgroundJobsState::default();

    let mut s = ExportStatus {
        job_id: "id".into(),
        stage: ExportStage::Rendering,
        progress: 0.25,
        ..Default::default()
    };
    jobs.sync_export_status(&s);
    let (tx, rx) = std::sync::mpsc::channel();
    jobs.on_cancel_export(move |c| {
        let _ = tx.send(c);
    });
    let j = &jobs.rows()[0];

    assert_eq!(j.progress, Some(0.25));
    jobs.cancel(j.id);

    assert!(matches!(rx.try_recv(), Ok(ExportCommand::CancelExport)));
    assert_eq!(jobs.active_count(), 1);
    s.stage = ExportStage::Cancelled;
    jobs.sync_export_status(&s);

    assert_eq!(jobs.active_count(), 0);
}

struct CachedPreview(std::sync::Mutex<kerframe_session::media::FrameCache>);
impl kerframe_session::PreviewBackend for CachedPreview {
    fn request(&self, _: kerframe_session::PreviewRequest) {}
    fn clear(&self) {}
    fn frame_for_current(
        &self,
        _: i64,
    ) -> Option<Arc<kerframe_session::PreviewFrame<kerframe_session::GpuPreviewImage>>> {
        None
    }

    fn current_view_key(&self) -> Option<[u8; 32]> {
        None
    }

    fn is_current_complete(&self) -> bool {
        true
    }

    fn current_error(&self) -> Option<String> {
        None
    }

    fn purge_l2(&self) -> u64 {
        let mut cache = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let freed = cache.bytes();
        cache.clear();
        freed as u64
    }
}

#[tokio::test]
async fn purge_task_reclaims_frame_payload_and_preserves_history()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    use kerframe_session::media::{FrameCache, FrameCacheConfig, Plane, VideoFrame};
    let mut a = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    a.show_welcome = false;

    let mut cache = FrameCache::new(FrameCacheConfig::new(1, 16));
    cache.attach_telemetry(Arc::clone(&a.hud.store));
    cache.insert(
        ("a".into(), 0),
        VideoFrame::new(
            2,
            2,
            kerframe_core::PixelFormat::Gray,
            vec![Plane::new(vec![0; 4], 2)],
            Default::default(),
            0,
        ),
    );
    a.preview = Some(Arc::new(CachedPreview(std::sync::Mutex::new(cache))));

    let _ = a.update(Message::ToggleTelemetry);

    let before = (a.snapshot.revision(), a.can_undo());

    assert_eq!(a.hud.snapshot.caches.l2.used_bytes, 4);

    let mut actions =
        iced_runtime::task::into_stream(a.update(Message::PurgeMemory)).ok_or("missing purge")?;
    while let Some(action) = actions.next().await {
        if let iced_runtime::Action::Output(m) = action {
            assert_eq!(m, Message::MemoryPurged(4));
            let _ = a.update(m);
        }
    }

    assert_eq!(a.hud.snapshot.caches.l2.used_bytes, 0);
    assert_eq!((a.snapshot.revision(), a.can_undo()), before);

    Ok(())
}

#[test]
fn unknown_limits_and_absent_accesses_have_distinct_labels() {
    assert_eq!(drawer::limit(0), "Auto");
    assert_eq!(drawer::hit(0, 0), "—");
    assert_eq!(drawer::hit(0, 1), "0%");
    assert_eq!(drawer::hit(3, 1), "75%");
}
