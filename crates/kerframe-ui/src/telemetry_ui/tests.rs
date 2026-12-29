use super::*;
use crate::{
    jobs::{BackgroundJobsState, JobKind},
    theme::ThemeRegistry,
};
use iced::widget::shader::Program;
use kerframe_core::AppSettings as Settings;

#[test]
fn validates_sparkline() -> Result<(), Box<dyn std::error::Error>> {
    use wgpu::naga;
    let module =
        naga::front::wgsl::parse_str(include_str!("../../../../shaders/telemetry_sparkline.wgsl"))?;
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)?;

    Ok(())
}

#[test]
fn idle_and_exclusive_panels() {
    let mut a = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    a.show_welcome = false;

    let before = (a.snapshot.revision(), a.can_undo());

    assert!(!a.hud_active());

    let _ = a.update(Message::ToggleTelemetry);

    assert_eq!(a.hud.panel, Some(Panel::Drawer));
    assert!(!a.hud_active());

    let chart = sparkline::Chart {
        store: Arc::clone(&a.hud.store),
        colors: [iced::Color::TRANSPARENT; 8],
        budget: 1.,
    };

    assert!(
        chart
            .update(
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
    let _ = a.update(Message::Action(super::super::Action::Close));

    assert!(a.hud.panel.is_none());

    let _ = a.update(Message::ToggleTelemetry);

    let _ = a.update(Message::Palette(crate::app::command_palette::Event::Toggle));

    assert!(a.hud.panel.is_none());

    let _ = a.update(Message::Palette(crate::app::command_palette::Event::Toggle));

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
    use kerframe_core::{ArcSwapOption, ExportCommand, ExportStage, ExportStatus};
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(8);
    let (_status_tx, status_rx) = tokio::sync::mpsc::unbounded_channel();
    let snapshot = Arc::new(ArcSwapOption::empty());
    let bridge = crate::export_modal::ExportBridge::new(cmd_tx, status_rx, snapshot);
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
    assert!(matches!(cmd_rx.try_recv(), Ok(ExportCommand::CancelExport)));
    let _ = app.update(Message::Action(crate::app::Action::Export));
    assert!(app.export_modal.is_some());
    Ok(())
}

#[test]
fn export_cancellation_waits_for_terminal_status() {
    use kerframe_core::{ExportCommand, ExportStage, ExportStatus};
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

struct CachedPreview(std::sync::Mutex<kerframe_media::FrameCache>);
impl kerframe_render::PreviewBackend for CachedPreview {
    fn request(&self, _: kerframe_render::PreviewRequest) {}
    fn clear(&self) {}
    fn frame_for_current(
        &self,
        _: i64,
    ) -> Option<Arc<kerframe_render::PreviewFrame<kerframe_render::GpuPreviewImage>>> {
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
    use kerframe_media::{FrameCache, FrameCacheConfig, Plane, VideoFrame};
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

#[test]
fn cold_spike_does_not_flatten_working_range() {
    let store = TelemetryStore::default();

    let budget = 1e6 / 240.;

    assert_eq!(
        sparkline::stats(&store.frame_ring(), budget).2,
        budget * 2.2
    );

    for i in 0..120 {
        store.record_frame(kerframe_core::FrameTimingSample {
            decode_us: if i == 0 { 426_100. } else { 4000. },
            ..Default::default()
        });
    }

    let (p95, peak, scale) = sparkline::stats(&store.frame_ring(), budget);

    assert_eq!(p95, 4000.);
    assert_eq!(peak, 426_100.);
    assert_eq!(scale, budget * 2.2);
    assert!(peak > scale);
}
