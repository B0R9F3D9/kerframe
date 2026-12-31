use kerframe_core::settings::{HardwareSettings, MemoryLimit};
use kerframe_core::telemetry::{TelemetrySnapshot, TelemetryStore};
use kerframe_design::widgets::sparkline::{SparklineRing, SparklineSample, SparklineSource};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Panel {
    Drawer,
    Jobs,
}

pub(crate) struct Hud {
    pub(crate) jobs: crate::protocol::jobs::BackgroundJobsState,
    pub(crate) store: Arc<TelemetryStore>,
    pub(crate) snapshot: TelemetrySnapshot,
    pub(crate) seen: Arc<AtomicU64>,
    pub(crate) recent_drop: bool,
    pub(crate) panel: Option<Panel>,
    pub(crate) probing: bool,
    pub(crate) usage: kerframe_session::media::CacheUsageSnapshot,
}

pub(crate) struct HudSparklineSource(pub Arc<TelemetryStore>);

impl SparklineSource for HudSparklineSource {
    fn generation(&self) -> u64 {
        self.0.generation()
    }

    fn frame_ring(&self) -> SparklineRing {
        convert_ring(&self.0.frame_ring())
    }
}

pub(crate) fn convert_ring(ring: &kerframe_core::telemetry::FrameRing) -> SparklineRing {
    let mut samples = [SparklineSample::default(); 120];
    for (dst, src) in samples.iter_mut().zip(ring.samples.iter()) {
        *dst = SparklineSample {
            decode_us: src.decode_us,
            upload_us: src.upload_us,
            composite_us: src.composite_us,
            output_us: src.output_us,
            ui_us: src.ui_us,
        };
    }
    SparklineRing {
        samples,
        head: ring.head,
        len: ring.len,
    }
}

impl Hud {
    pub(crate) fn new(
        h: &HardwareSettings,
        jobs: crate::protocol::jobs::BackgroundJobsState,
    ) -> Self {
        let store = Arc::new(TelemetryStore::default());
        store.set_budget(1e6 / 60.);

        let mut hud = Self {
            jobs,
            snapshot: store.snapshot(),
            store,
            seen: Default::default(),
            recent_drop: false,
            panel: None,
            probing: false,
            usage: Default::default(),
        };
        hud.storage(h);
        hud
    }

    pub(crate) fn refresh(&mut self) {
        self.seen.store(self.store.generation(), Ordering::Release);

        let previous = self.snapshot.frame.dropped_frames;
        self.snapshot = self.store.snapshot();
        self.recent_drop = self.snapshot.frame.dropped_frames > previous;
    }

    pub(crate) fn storage(&mut self, h: &HardwareSettings) {
        self.store
            .update_meta(|m| m.zero_copy_policy = h.zero_copy_policy);
        let bytes = |x: MemoryLimit| {
            let mib = match x {
                MemoryLimit::Auto => 0,
                MemoryLimit::MiB(mib) => mib,
            };
            mib.saturating_mul(1 << 20)
        };

        let mut disk = self.store.snapshot().caches.l3;
        let q = &h.l3_quotas;
        let c = &mut disk.categories;

        for (item, used, limit) in [
            (
                &mut c.audio_conform,
                self.usage.audio_conform_bytes,
                q.audio_conform,
            ),
            (&mut c.proxies, self.usage.proxies_bytes, q.proxies),
            (&mut c.thumbnails, self.usage.thumbnails_bytes, q.thumbnails),
            (
                &mut c.render_cache,
                self.usage.render_cache_bytes,
                MemoryLimit::Auto,
            ),
        ] {
            item.used_bytes = used;
            item.quota_bytes = bytes(limit)
        }
        disk.usage.used_bytes = self.usage.total_bytes();
        disk.usage.limit_bytes = bytes(h.l3_total_limit);

        self.store.publish_storage(bytes(h.l1_vram_limit), disk);

        self.refresh()
    }
}

#[derive(Clone)]
pub(crate) struct Paused(pub(crate) Arc<TelemetryStore>, pub(crate) Arc<AtomicU64>);
impl std::hash::Hash for Paused {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        Arc::as_ptr(&self.0).hash(h);
        Arc::as_ptr(&self.1).hash(h)
    }
}

pub(crate) fn bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1}G", n as f64 / 1073741824.)
    } else if n >= 1 << 20 {
        format!("{:.1}M", n as f64 / 1048576.)
    } else if n >= 1024 {
        format!("{}K", n / 1024)
    } else {
        format!("{n}B")
    }
}
