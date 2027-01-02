//! Prepared PCM windows for playback. File and codec work is confined to the
//! media worker; the transport exchanges requests and results through SPSC queues.

use crate::util::panic_message;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kerframe_core::frames::AudioChunk;
use kerframe_core::{Asset, AssetId, TimeUs, TrackId, us_to_sample};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio::MixerAudioDecoder;
use crate::audio::conform::{AudioConformCache, ConformedAudio};
use crate::audio::peaks::submit_audio_job;
use crate::contract::MediaError;
use crate::packet_ring::SharedPacketRingCache;
use crate::paths::{SourceFingerprint, fingerprint_file, resolve_asset_file_in};

const WINDOW_BEFORE_US: TimeUs = 1_000_000;
const WINDOW_AFTER_US: TimeUs = 3_000_000;
const MAX_LRU: usize = 16;
const MAX_WINDOW_CACHE_BYTES: usize = 128 * 1024 * 1024;
const IDLE_PARK: Duration = Duration::from_millis(100);

/// Shared asynchronous media-worker endpoint for one project.
pub struct AudioStreamHub {
    registrations: SyncSender<Slot>,
    stopped: Arc<AtomicBool>,
    tick: Arc<AtomicU64>,
    shared_packet_rings: Arc<SharedPacketRingCache>,
    worker_thread: thread::Thread,
    worker: Option<JoinHandle<()>>,
}

/// Producer/read endpoints for one asset/stream/lane. Request and result queues
/// never block the caller. A session can be evicted if all 16 slots are active.
pub struct AudioStreamSession {
    requests: Producer<WindowRequest>,
    ready: Consumer<ReadyAudioWindow>,
    active: Arc<AtomicBool>,
    serial: u64,
    signal: Arc<SessionSignal>,
    worker_thread: thread::Thread,
    tick: Arc<AtomicU64>,
    last_touch: Arc<AtomicU64>,
}

struct SessionSignal {
    version: Mutex<u64>,
    changed: Condvar,
}

impl SessionSignal {
    fn new() -> Self {
        Self {
            version: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut version = self
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *version = version.wrapping_add(1);
        self.changed.notify_all();
    }

    fn version(&self) -> u64 {
        *self
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait_since(&self, seen: u64, timeout: Duration) -> u64 {
        let mut version = self
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *version == seen {
            let (guard, _) = self
                .changed
                .wait_timeout(version, timeout)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            version = guard;
        }
        *version
    }
}

struct Slot {
    asset: Arc<Asset>,
    lane: TrackId,
    stream: u32,
    rx: Consumer<WindowRequest>,
    tx: Producer<ReadyAudioWindow>,
    active: Arc<AtomicBool>,
    signal: Arc<SessionSignal>,
    last_touch: Arc<AtomicU64>,
    pending: Option<ReadyAudioWindow>,
}

#[derive(Clone, Copy)]
struct WindowRequest {
    serial: u64,
    playhead_us: TimeUs,
}

pub struct ReadyAudioWindow {
    pub serial: u64,
    pub window: Result<PreparedAudioWindow, MediaError>,
}

/// The declared range may extend past the source's final sample; that tail
/// remains an empty suffix when sliced by a consumer.
#[derive(Clone)]
pub struct PreparedAudioWindow {
    pub start_us: TimeUs,
    pub end_us: TimeUs,
    pub pcm: AudioChunk,
    pub conformed: bool,
}

impl PreparedAudioWindow {
    /// Copies a bounded planar range, preserving the original epoch.
    pub fn slice(&self, start_us: TimeUs, duration_us: TimeUs) -> Option<AudioChunk> {
        let end_us = start_us.checked_add(duration_us)?;
        if start_us < self.start_us || end_us > self.end_us || duration_us < 0 {
            return None;
        }
        let rate = self.pcm.sample_rate;
        let origin = us_to_sample(self.pcm.start_us, rate);
        let sample = |at| {
            usize::try_from(us_to_sample(at, rate).checked_sub(origin)?)
                .ok()
                .map(|frame| frame.min(self.pcm.channel_stride))
        };
        let start = sample(start_us)?;
        let end = sample(end_us)?;
        let stride = end.checked_sub(start)?;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(stride.checked_mul(usize::from(self.pcm.channels))?)
            .ok()?;
        for channel in 0..usize::from(self.pcm.channels) {
            samples.extend_from_slice(self.pcm.channel(channel)?.get(start..end)?);
        }
        Some(AudioChunk {
            sample_rate: rate,
            channels: self.pcm.channels,
            start_us,
            channel_stride: stride,
            samples: samples.into(),
        })
    }

    fn bytes(&self) -> usize {
        self.pcm.samples.len().saturating_mul(size_of::<f32>())
    }
}

impl AudioStreamHub {
    pub fn new(
        cache: Option<AudioConformCache>,
        project_dir: Option<PathBuf>,
    ) -> Result<Self, MediaError> {
        Self::new_with_shared_packet_rings(
            cache,
            project_dir,
            Arc::new(SharedPacketRingCache::new()),
        )
    }

    /// Creates an audio hub sharing `(AssetId, time_cluster)` packet rings with a
    /// `MediaScheduler` or sibling media workers.
    pub fn new_with_shared_packet_rings(
        cache: Option<AudioConformCache>,
        project_dir: Option<PathBuf>,
        shared_packet_rings: Arc<SharedPacketRingCache>,
    ) -> Result<Self, MediaError> {
        let (registrations, sessions) = mpsc::sync_channel(MAX_LRU);
        let stopped = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::clone(&stopped);
        let rings = Arc::clone(&shared_packet_rings);
        let handle = thread::Builder::new()
            .name("kerframe-audio-io".to_owned())
            .spawn(move || {
                run(&sessions, cache, project_dir, rings, &shutdown);
            })?;
        let worker_thread = handle.thread().clone();
        Ok(Self {
            registrations,
            stopped,
            tick: Arc::new(AtomicU64::new(0)),
            shared_packet_rings,
            worker_thread,
            worker: Some(handle),
        })
    }

    #[must_use]
    pub fn shared_packet_rings(&self) -> &Arc<SharedPacketRingCache> {
        &self.shared_packet_rings
    }

    pub fn session(
        &self,
        asset: Arc<Asset>,
        lane: TrackId,
        stream: u32,
    ) -> Result<AudioStreamSession, MediaError> {
        let (requests, rx) = RingBuffer::new(4);
        let (tx, ready) = RingBuffer::new(2);
        let active = Arc::new(AtomicBool::new(true));
        let signal = Arc::new(SessionSignal::new());
        let last_touch = Arc::new(AtomicU64::new(0));
        let stamp = self.tick.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        last_touch.store(stamp, Ordering::Relaxed);
        self.registrations
            .send(Slot {
                asset,
                lane,
                stream,
                rx,
                tx,
                pending: None,
                active: Arc::clone(&active),
                signal: Arc::clone(&signal),
                last_touch: Arc::clone(&last_touch),
            })
            .map_err(|error| MediaError::Other(format!("audio sessions unavailable: {error}")))?;
        self.worker_thread.unpark();
        Ok(AudioStreamSession {
            requests,
            ready,
            active,
            serial: 0,
            signal,
            worker_thread: self.worker_thread.clone(),
            tick: Arc::clone(&self.tick),
            last_touch,
        })
    }
}

impl Drop for AudioStreamHub {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.worker_thread.unpark();
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }
}

impl AudioStreamSession {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Marks this session as recently used for LRU eviction.
    pub fn touch(&self) {
        let stamp = self.tick.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.last_touch.store(stamp, Ordering::Release);
    }

    #[must_use]
    pub fn ready_version(&self) -> u64 {
        self.signal.version()
    }

    /// Waits for the media worker to publish a result or evict this session.
    pub fn wait_ready(&self, seen: u64, timeout: Duration) -> u64 {
        self.signal.wait_since(seen, timeout)
    }

    /// Requests `[playhead - 1 s, playhead + 3 s)`. Multiple outstanding
    /// requests can coalesce; use the serial to discard an obsolete result.
    pub fn try_request(&mut self, playhead_us: TimeUs) -> Option<u64> {
        if !self.is_active() {
            return None;
        }
        let serial = self.serial.wrapping_add(1);
        self.requests
            .push(WindowRequest {
                serial,
                playhead_us: playhead_us.max(0),
            })
            .ok()?;
        self.serial = serial;
        self.touch();
        self.worker_thread.unpark();
        Some(serial)
    }

    pub fn try_ready(&mut self) -> Option<ReadyAudioWindow> {
        let ready = self.ready.pop().ok();
        if ready.is_some() {
            self.worker_thread.unpark();
        }
        ready
    }
}

impl Drop for AudioStreamSession {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.signal.notify();
        self.worker_thread.unpark();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SourceKey {
    asset: AssetId,
    path: Option<PathBuf>,
    fingerprint: Option<SourceFingerprint>,
    stream: u32,
}

fn source_key(asset: &Asset, project_dir: Option<&Path>, stream: u32) -> SourceKey {
    let path = resolve_asset_file_in(asset, project_dir);
    let fingerprint = path.as_deref().and_then(fingerprint_file);
    SourceKey {
        asset: asset.id.clone(),
        path,
        fingerprint,
        stream,
    }
}

struct CachedWindow {
    source: SourceKey,
    window: PreparedAudioWindow,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PrepareKey {
    source: SourceKey,
    first_chunk: TimeUs,
    last_chunk: TimeUs,
}

struct WindowReader {
    decoder: MixerAudioDecoder,
    cache: Option<AudioConformCache>,
    project_dir: Option<PathBuf>,
    windows: VecDeque<CachedWindow>,
    conform_files: VecDeque<(SourceKey, ConformedAudio)>,
    preparing: VecDeque<(PrepareKey, Arc<AtomicBool>)>,
}

fn run(
    registrations: &Receiver<Slot>,
    cache: Option<AudioConformCache>,
    project_dir: Option<PathBuf>,
    shared_rings: Arc<SharedPacketRingCache>,
    shutdown: &AtomicBool,
) {
    let mut reader = WindowReader {
        cache,
        project_dir,
        decoder: MixerAudioDecoder::for_prefetch_with_shared_packet_rings(shared_rings),
        windows: VecDeque::new(),
        conform_files: VecDeque::new(),
        preparing: VecDeque::new(),
    };
    let mut slots: Vec<Slot> = Vec::new();
    while !shutdown.load(Ordering::Acquire) {
        let mut progressed = false;
        loop {
            match registrations.try_recv() {
                Ok(slot) => {
                    slots.retain(|old| old.active.load(Ordering::Acquire));
                    if slots.len() >= MAX_LRU
                        && let Some(index) = slots
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, old)| old.last_touch.load(Ordering::Relaxed))
                            .map(|(index, _)| index)
                    {
                        let evicted = slots.swap_remove(index);
                        evicted.active.store(false, Ordering::Release);
                        evicted.signal.notify();
                    }
                    slots.push(slot);
                    progressed = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    shutdown.store(true, Ordering::Release);
                    break;
                }
            }
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        slots.retain(|slot| {
            let active = slot.active.load(Ordering::Acquire);
            if !active {
                slot.signal.notify();
            }
            active
        });
        for slot in &mut slots {
            let mut latest = None;
            while let Ok(request) = slot.rx.pop() {
                latest = Some(request);
            }
            if let Some(request) = latest {
                progressed = true;
                let window = reader.window(slot, request.playhead_us);
                slot.pending = Some(ReadyAudioWindow {
                    serial: request.serial,
                    window,
                });
            }
            if let Some(ready) = slot.pending.take() {
                match slot.tx.push(ready) {
                    Ok(()) => {
                        slot.signal.notify();
                        progressed = true;
                    }
                    Err(rtrb::PushError::Full(ready)) => {
                        slot.pending = Some(ready);
                    }
                }
            }
        }
        if !progressed {
            thread::park_timeout(IDLE_PARK);
        }
    }
    for slot in slots {
        slot.active.store(false, Ordering::Release);
        slot.signal.notify();
    }
}

impl WindowReader {
    fn conform_file_index(
        &mut self,
        source: &SourceKey,
        asset: &Asset,
        dir: Option<&Path>,
        stream: u32,
    ) -> Option<usize> {
        if let Some(index) = self.conform_files.iter().position(|(key, _)| key == source) {
            let entry = self.conform_files.remove(index)?;
            self.conform_files.push_back(entry);
            return Some(self.conform_files.len() - 1);
        }
        self.conform_files
            .retain(|(key, _)| key.path != source.path || key.stream != source.stream);
        let file = self
            .cache
            .as_ref()?
            .open(asset, dir, stream)
            .ok()
            .flatten()?;
        if file.channels() > 2 {
            return None;
        }
        if self.conform_files.len() >= MAX_LRU {
            self.conform_files.pop_front();
        }
        self.conform_files.push_back((source.clone(), file));
        Some(self.conform_files.len() - 1)
    }

    fn read_conform(
        &mut self,
        source: &SourceKey,
        asset: &Asset,
        dir: Option<&Path>,
        stream: u32,
        start: TimeUs,
        duration: TimeUs,
    ) -> Option<AudioChunk> {
        let index = self.conform_file_index(source, asset, dir, stream)?;
        match self.conform_files[index].1.read_range(start, duration) {
            Ok(Some(chunk)) => Some(chunk),
            Ok(None) | Err(_) => {
                self.conform_files.remove(index);
                None
            }
        }
    }

    fn window(
        &mut self,
        slot: &mut Slot,
        playhead: TimeUs,
    ) -> Result<PreparedAudioWindow, MediaError> {
        let start = playhead.saturating_sub(WINDOW_BEFORE_US).max(0);
        let end = playhead.saturating_add(WINDOW_AFTER_US);
        let duration = end - start;
        let dir = self.project_dir.clone();
        let dir = dir.as_deref();
        let source = source_key(&slot.asset, dir, slot.stream);
        if let Some(position) = self.windows.iter().position(|cached| {
            cached.source == source
                && cached.window.start_us <= start
                && cached.window.end_us >= end
        }) && let Some(entry) = self.windows.remove(position)
        {
            let conformed = entry.window.conformed;
            let sliced = entry.window.slice(start, duration);
            self.windows.push_back(entry);
            if let Some(pcm) = sliced {
                return Ok(PreparedAudioWindow {
                    start_us: start,
                    end_us: end,
                    pcm,
                    conformed,
                });
            }
        }

        let conformed = self.read_conform(&source, &slot.asset, dir, slot.stream, start, duration);
        let (pcm, conformed) = if let Some(pcm) = conformed {
            (pcm, true)
        } else {
            let pcm = self.decoder.decode_for_lane(
                &slot.lane,
                &slot.asset,
                dir,
                slot.stream,
                start,
                duration,
            )?;
            let source_channels = slot
                .asset
                .metadata
                .audio_streams
                .iter()
                .find(|stream| stream.stream_index == slot.stream)
                .map_or(0, |stream| stream.channels);
            if (1..=2).contains(&source_channels) {
                self.schedule_conform(slot, source.clone(), start, duration);
            }
            (pcm, false)
        };
        let window = PreparedAudioWindow {
            start_us: start,
            end_us: end,
            pcm,
            conformed,
        };
        self.windows.push_back(CachedWindow {
            source,
            window: window.clone(),
        });
        while self.windows.len() > MAX_LRU
            || self.windows.iter().map(|w| w.window.bytes()).sum::<usize>() > MAX_WINDOW_CACHE_BYTES
        {
            self.windows.pop_front();
        }
        Ok(window)
    }

    fn schedule_conform(
        &mut self,
        slot: &Slot,
        source: SourceKey,
        start: TimeUs,
        duration: TimeUs,
    ) {
        let Some(cache) = self.cache.clone() else {
            return;
        };
        self.preparing
            .retain(|(_, done)| !done.load(Ordering::Acquire));
        let start = start.max(0);
        let end = start.saturating_add(duration.max(0));
        let first_chunk = start / 10_000_000;
        let last_chunk = end.saturating_sub(1).max(start) / 10_000_000;
        let key = PrepareKey {
            source,
            first_chunk,
            last_chunk,
        };
        if self.preparing.iter().any(|(queued, _)| {
            queued.source == key.source
                && queued.first_chunk <= first_chunk
                && queued.last_chunk >= last_chunk
        }) {
            return;
        }
        let asset = Arc::clone(&slot.asset);
        let dir = self.project_dir.clone();
        let stream = slot.stream;
        let done = Arc::new(AtomicBool::new(false));
        let marker = Arc::clone(&done);
        let result = submit_audio_job(Box::new(move || {
            struct Done(Arc<AtomicBool>);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _done = Done(marker);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cache.ensure_range(&asset, dir.as_deref(), stream, start, duration)
            }));
            match outcome {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::debug!(%error, "background Conform read remained unavailable");
                }
                Err(payload) => {
                    tracing::warn!(
                        "background Conform worker panicked: {}",
                        panic_message(payload.as_ref())
                    );
                }
            }
        }));
        if result.is_ok() {
            if self.preparing.len() >= MAX_LRU {
                self.preparing.pop_front();
            }
            self.preparing.push_back((key, done));
        }
    }
}
