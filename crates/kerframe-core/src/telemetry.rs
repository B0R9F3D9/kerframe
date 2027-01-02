use crate::settings::ZeroCopyPolicy;
use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{
        AtomicU8, AtomicU16, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
        fence,
    },
};

#[derive(Default, Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameTimingSample {
    pub decode_us: f32,
    pub upload_us: f32,
    pub composite_us: f32,
    pub output_us: f32,
    pub ui_us: f32,
}

impl FrameTimingSample {
    pub fn stages(self) -> [f32; 5] {
        [
            self.decode_us,
            self.upload_us,
            self.composite_us,
            self.output_us,
            self.ui_us,
        ]
    }

    pub fn total(self) -> f32 {
        self.stages().iter().sum()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameRing {
    #[serde(with = "samples")]
    pub samples: [FrameTimingSample; 120],
    pub head: u8,
    pub len: u8,
}

impl FrameRing {
    #[must_use]
    pub fn latest_sample(&self) -> FrameTimingSample {
        let size = self.samples.len();
        self.samples[(usize::from(self.head) + size - 1) % size]
    }
}

const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<FrameRing>();
    assert_copy::<FrameTimingSample>();
};
mod samples {
    use super::{Deserialize, FrameTimingSample, Serialize};
    pub(super) fn serialize<S: serde::Serializer>(
        a: &[FrameTimingSample; 120],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        a.as_slice().serialize(s)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<[FrameTimingSample; 120], D::Error> {
        Vec::<FrameTimingSample>::deserialize(d)?
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 120 timings"))
    }
}

// Atomic payload keeps rejected reads race-free. The fences pair across any
// slot observed from a later write, forcing the final sequence check to fail.
struct FrameRingSeqlock {
    seq: AtomicU64,
    head: AtomicU8,
    len: AtomicU8,
    data: [[AtomicU32; 5]; 120],
}

impl Default for FrameRingSeqlock {
    fn default() -> Self {
        Self {
            seq: 0.into(),
            head: 0.into(),
            len: 0.into(),
            data: [const { [const { AtomicU32::new(0) }; 5] }; 120],
        }
    }
}

impl FrameRingSeqlock {
    // A project reset can overlap the last frame of the outgoing preview worker.
    fn begin_write(&self) -> u64 {
        loop {
            let n = self.seq.load(Acquire);

            if n.is_multiple_of(2)
                && self
                    .seq
                    .compare_exchange(
                        n,
                        n.wrapping_add(1),
                        std::sync::atomic::Ordering::AcqRel,
                        Relaxed,
                    )
                    .is_ok()
            {
                return n;
            }
            std::hint::spin_loop()
        }
    }

    fn push(&self, s: FrameTimingSample) {
        let h = self.head.load(Relaxed);

        for (dst, v) in self.data[h as usize].iter().zip(s.stages()) {
            dst.store(v.to_bits(), Relaxed)
        }
        self.head.store((h + 1) % 120, Relaxed);
        self.len
            .store((self.len.load(Relaxed) + 1).min(120), Relaxed);
    }

    fn clear(&self) {
        self.head.store(0, Relaxed);
        self.len.store(0, Relaxed);

        for v in self.data.iter().flatten() {
            v.store(0, Relaxed)
        }
    }

    fn write(&self, s: Option<FrameTimingSample>) {
        let seq = self.begin_write();
        fence(Release);

        match s {
            Some(sample) => self.push(sample),
            None => self.clear(),
        }

        self.seq.store(seq.wrapping_add(2), Release)
    }

    fn sample(&self, i: usize) -> FrameTimingSample {
        let [decode_us, upload_us, composite_us, output_us, ui_us] = self.data[i]
            .each_ref()
            .map(|x| f32::from_bits(x.load(Relaxed)));

        FrameTimingSample {
            decode_us,
            upload_us,
            composite_us,
            output_us,
            ui_us,
        }
    }

    fn read(&self) -> FrameRing {
        loop {
            let seq = self.seq.load(Acquire);

            if seq & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }

            let ring = FrameRing {
                head: self.head.load(Relaxed),
                len: self.len.load(Relaxed),
                samples: std::array::from_fn(|i| self.sample(i)),
            };
            fence(Acquire);

            if self.seq.load(Relaxed) == seq {
                return ring;
            }
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ActiveRenderPath {
    #[default]
    None,
    OneLayerFastPath,
    Raster,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ZeroCopyPath {
    #[default]
    RamStaging,
    Unknown,
    ZeroCopy,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct TelemetryMeta {
    pub adapter_name: Arc<str>,
    pub backend: Arc<str>,
    pub device_name: Arc<str>,
    pub host: Arc<str>,
    pub fallback_reason: Option<Arc<str>>,
    pub zero_copy_policy: ZeroCopyPolicy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub gpu: GpuTelemetry,
    pub frame: FrameTelemetry,
    pub broker: BrokerTelemetry,
    pub audio: AudioTelemetry,
    pub caches: CacheTelemetry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub adapter_name: String,
    pub backend: String,
    pub zero_copy_path: ZeroCopyPath,
    pub active_output_tier: Option<u8>,
    pub fallback_reason: Option<String>,
    pub zero_copy_policy: ZeroCopyPolicy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameTelemetry {
    #[serde(flatten)]
    pub ring: FrameRing,
    pub dropped_frames: u64,
    pub budget_us: Option<f32>,
    pub active_render_path: ActiveRenderPath,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioTelemetry {
    pub rtrb_fill_permille: u16,
    pub underruns: u64,
    pub output_latency_ms: f32,
    pub device_rate_hz: u32,
    pub device_name: String,
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheTelemetry {
    pub l1: CacheUsage,
    pub l2: CacheUsage,
    pub l3: DiskUsage,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskUsage {
    #[serde(flatten)]
    pub usage: CacheUsage,
    pub categories: DiskCategories,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskCategories {
    pub audio_conform: CategoryUsage,
    pub proxies: CategoryUsage,
    pub thumbnails: CategoryUsage,
    pub render_cache: CategoryUsage,
}

macro_rules! counters {
    ($name:ident, $snapshot:ident, $($field:ident: $atomic:ty => $ty:ty),*) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        pub struct $snapshot { $(pub $field: $ty),* }

        #[derive(Default)]
        struct $name { $($field: $atomic),* }
        impl $name {
            fn snapshot(&self) -> $snapshot {
                $snapshot { $($field: self.$field.load(Relaxed)),* }
            }

            fn publish(&self, value: $snapshot) {
                $(self.$field.store(value.$field, Relaxed);)*
            }
        }
    }
}
counters!(
    CacheCounters,
    CacheUsage,
    used_bytes: AtomicU64 => u64,
    limit_bytes: AtomicU64 => u64,
    hits: AtomicU64 => u64,
    misses: AtomicU64 => u64
);
counters!(
    CategoryCounters,
    CategoryUsage,
    used_bytes: AtomicU64 => u64,
    quota_bytes: AtomicU64 => u64,
    hits: AtomicU64 => u64,
    misses: AtomicU64 => u64
);
counters!(
    BrokerCounters,
    BrokerTelemetry,
    hw_decode_active: AtomicU32 => u32,
    hw_decode_limit: AtomicU32 => u32,
    hw_encode_active: AtomicU32 => u32,
    hw_encode_limit: AtomicU32 => u32,
    io_budget_used_permille: AtomicU16 => u16,
    vram_used_bytes: AtomicU64 => u64,
    vram_limit_bytes: AtomicU64 => u64
);

#[derive(Default)]
pub struct TelemetryStore {
    ring: FrameRingSeqlock,
    meta: ArcSwap<TelemetryMeta>,
    generation: AtomicU64,
    active_render_path: AtomicU8,
    zero_copy_path: AtomicU8,
    active_output_tier: AtomicU8,
    budget_us: AtomicU32,
    ui_us: AtomicU32,
    dropped_frames: AtomicU64,
    broker: BrokerCounters,
    rtrb_fill_permille: AtomicU16,
    underruns: AtomicU64,
    callback_us: AtomicU64,
    output_latency_ms: AtomicU32,
    device_rate_hz: AtomicU32,
    l1: CacheCounters,
    l2: CacheCounters,
    l3: CacheCounters,
    categories: [CategoryCounters; 4],
}

impl TelemetryStore {
    fn changed(&self) {
        self.generation.fetch_add(1, Release);
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Acquire)
    }

    pub fn frame_ring(&self) -> FrameRing {
        self.ring.read()
    }

    pub fn record_frame(&self, s: FrameTimingSample) {
        self.ring.write(Some(s));

        self.changed()
    }

    pub fn record_preview(&self, mut s: FrameTimingSample) {
        s.ui_us = f32::from_bits(self.ui_us.load(Relaxed));
        self.active_render_path
            .store(ActiveRenderPath::Raster as u8, Relaxed);
        self.record_frame(s)
    }

    pub fn record_ui(&self, us: f32) {
        self.ui_us.store(us.to_bits(), Relaxed)
    }

    pub fn set_budget(&self, us: f32) {
        if self.budget_us.swap(us.to_bits(), Relaxed) != us.to_bits() {
            self.changed()
        }
    }

    pub fn dropped(&self) {
        self.dropped_frames.fetch_add(1, Relaxed);

        self.changed()
    }

    pub fn report_output(&self, us: u64, fill: Option<u16>) {
        self.callback_us.store(us, Relaxed);

        if let Some(fill) = fill {
            self.rtrb_fill_permille.store(fill.min(1000), Relaxed);

            self.changed()
        }
    }

    pub fn underrun(&self) {
        self.underruns.fetch_add(1, Relaxed);

        self.changed()
    }

    pub fn audio_device(&self, rate: u32, latency: f32) {
        self.callback_us.store(0, Relaxed);
        self.device_rate_hz.store(rate, Relaxed);
        self.output_latency_ms.store(latency.to_bits(), Relaxed);

        self.changed()
    }

    pub fn publish_l2(&self, usage: CacheUsage) {
        self.l2.publish(usage);

        self.changed()
    }

    pub fn publish_broker(&self, b: BrokerTelemetry) {
        self.broker.publish(b);

        self.changed()
    }

    pub fn publish_storage(&self, l1_limit: u64, l3: DiskUsage) {
        self.l1.limit_bytes.store(l1_limit, Relaxed);
        self.l3.publish(l3.usage);
        let c = l3.categories;

        for (dst, v) in
            self.categories
                .iter()
                .zip([c.audio_conform, c.proxies, c.thumbnails, c.render_cache])
        {
            dst.publish(v)
        }

        self.changed()
    }

    pub fn update_meta(&self, f: impl Fn(&mut TelemetryMeta)) {
        loop {
            let prev = self.meta.load_full();

            let mut next = (*prev).clone();
            f(&mut next);

            if next == *prev {
                return;
            }

            if Arc::ptr_eq(&prev, &self.meta.compare_and_swap(&prev, Arc::new(next))) {
                self.changed();
                return;
            }
        }
    }

    pub fn reset_counters_for_project(&self) {
        self.ring.write(None);
        self.dropped_frames.store(0, Relaxed);
        self.underruns.store(0, Relaxed);
        self.active_render_path.store(0, Relaxed);

        self.changed()
    }

    fn gpu_snapshot(&self, m: &TelemetryMeta) -> GpuTelemetry {
        GpuTelemetry {
            adapter_name: m.adapter_name.to_string(),
            backend: m.backend.to_string(),
            zero_copy_path: match self.zero_copy_path.load(Relaxed) {
                1 => ZeroCopyPath::Unknown,
                2 => ZeroCopyPath::ZeroCopy,
                _ => ZeroCopyPath::RamStaging,
            },
            active_output_tier: Some(self.active_output_tier.load(Relaxed))
                .filter(|n| (1..=3).contains(n)),
            fallback_reason: m.fallback_reason.as_deref().map(String::from),
            zero_copy_policy: m.zero_copy_policy,
        }
    }

    fn frame_snapshot(&self) -> FrameTelemetry {
        let budget = f32::from_bits(self.budget_us.load(Relaxed));

        FrameTelemetry {
            ring: self.frame_ring(),
            dropped_frames: self.dropped_frames.load(Relaxed),
            budget_us: (budget.is_finite() && budget > 0.).then_some(budget),
            active_render_path: match self.active_render_path.load(Relaxed) {
                1 => ActiveRenderPath::OneLayerFastPath,
                2 => ActiveRenderPath::Raster,
                _ => ActiveRenderPath::None,
            },
        }
    }

    fn audio_snapshot(&self, m: &TelemetryMeta) -> AudioTelemetry {
        AudioTelemetry {
            device_name: m.device_name.to_string(),
            host: m.host.to_string(),
            device_rate_hz: self.device_rate_hz.load(Relaxed),
            output_latency_ms: match self.callback_us.load(Relaxed) {
                0 => f32::from_bits(self.output_latency_ms.load(Relaxed)),
                us => us as f32 / 1000.,
            },
            rtrb_fill_permille: self.rtrb_fill_permille.load(Relaxed),
            underruns: self.underruns.load(Relaxed),
        }
    }

    fn caches_snapshot(&self) -> CacheTelemetry {
        let [audio_conform, proxies, thumbnails, render_cache] =
            self.categories.each_ref().map(CategoryCounters::snapshot);

        CacheTelemetry {
            l1: self.l1.snapshot(),
            l2: self.l2.snapshot(),
            l3: DiskUsage {
                usage: self.l3.snapshot(),
                categories: DiskCategories {
                    audio_conform,
                    proxies,
                    thumbnails,
                    render_cache,
                },
            },
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let m = self.meta.load();

        TelemetrySnapshot {
            gpu: self.gpu_snapshot(&m),
            frame: self.frame_snapshot(),
            broker: self.broker.snapshot(),
            audio: self.audio_snapshot(&m),
            caches: self.caches_snapshot(),
        }
    }
}

impl std::fmt::Debug for TelemetryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryStore")
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn timing(n: u32) -> FrameTimingSample {
        let v = n as f32;

        FrameTimingSample {
            decode_us: v,
            upload_us: v,
            composite_us: v,
            output_us: v,
            ui_us: v,
        }
    }

    #[test]
    fn inline_ring_wraps_without_heap_storage() {
        let t = TelemetryStore::default();

        for i in 1..=241 {
            t.record_frame(timing(i))
        }
        let r = t.frame_ring();

        assert_eq!((r.head, r.len), (1, 120));
        assert_eq!(r.samples[0], timing(241));
        assert_eq!(r.samples[1], timing(122));
        assert!(!std::mem::needs_drop::<FrameRingSeqlock>());
    }

    #[test]
    fn readers_observe_contiguous_frames() {
        let t = TelemetryStore::default();

        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    barrier.wait();

                    for _ in 0..300 {
                        let r = t.snapshot().frame.ring;
                        let last = r.samples[(r.head as usize + 119) % 120].decode_us as u32;

                        assert_eq!(r.head as u32, last % 120);
                        assert_eq!(r.len as u32, last.min(120));

                        for d in 0..r.len as usize {
                            assert_eq!(
                                r.samples[(r.head as usize + 119 - d) % 120],
                                timing(last - d as u32)
                            )
                        }
                    }
                });
            }
            barrier.wait();

            for i in 1..=12000 {
                t.record_frame(timing(i))
            }
        })
    }

    #[test]
    fn project_reset_preserves_devices_and_schema() -> Result<(), serde_json::Error> {
        let t = TelemetryStore::default();

        for i in 1..=4 {
            t.underrun();
            t.dropped();

            assert_eq!(
                (
                    t.snapshot().audio.underruns,
                    t.snapshot().frame.dropped_frames
                ),
                (i, i)
            )
        }
        t.record_frame(timing(1));
        let set = |m: &mut TelemetryMeta| {
            m.adapter_name = "GPU".into();
            m.device_name = "DAC".into();
            m.fallback_reason = Some("staging".into())
        };
        t.update_meta(set);
        let g = t.generation();
        t.update_meta(set);

        assert_eq!(t.generation(), g);
        t.set_budget(f32::NAN);

        let snapshot = t.snapshot();
        let v = serde_json::to_value(&snapshot)?;

        assert_eq!(v["frame"]["samples"].as_array().map(Vec::len), Some(120));
        assert_eq!(v["gpu"]["fallback_reason"], "staging");
        assert_eq!(
            v["caches"]["l3"]["categories"]["audio_conform"]["quota_bytes"],
            0
        );

        assert_eq!(v["broker"]["io_budget_used_permille"], 0);
        assert_eq!(v["audio"]["rtrb_fill_permille"], 0);
        assert_eq!(serde_json::from_value::<TelemetrySnapshot>(v)?, snapshot);
        t.reset_counters_for_project();
        let new = t.snapshot();

        assert_eq!(new.gpu, snapshot.gpu);
        assert_eq!(new.audio.device_name, "DAC");
        assert_eq!(
            (
                new.frame.ring.len,
                new.frame.dropped_frames,
                new.audio.underruns
            ),
            (0, 0, 0)
        );

        Ok(())
    }
}
