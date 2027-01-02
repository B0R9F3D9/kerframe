//! Scheduler queue ordering, prefetch filtering and frame-rounded lookahead tests.

use super::Counters;
use super::FrameCacheConfig;
use super::FrameSet;
use super::MediaError;
use super::SharedPacketRingCache;
use super::StreamWorker;
use super::complete_matching;
use crate::paths::fingerprint_file;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crossbeam_channel::bounded;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, ClipId, Project, Rational,
    TimeUs, Track, TrackId, TrackKind, online_asset,
};

use super::{
    CUT_LOOKAHEAD_FRAMES, MediaPriority, MediaRequest, MediaScheduler, MediaSchedulerConfig,
    QueuedRequest, evict_pending_index, select_pending_index,
};

fn asset(id: &str, kind: AssetKind, online: bool) -> Asset {
    let asset = Asset::new(
        AssetId::from(id),
        kind,
        format!("{id}.mp4"),
        "",
        AssetMetadata::default(),
    );
    if online { online_asset(asset) } else { asset }
}

fn queued(id: u64, priority: MediaPriority, target_us: TimeUs) -> QueuedRequest {
    let (reply, _rx) = bounded(1);
    QueuedRequest {
        id,
        cancel: Arc::new(AtomicBool::new(false)),
        request: MediaRequest::new(asset("clip", AssetKind::Video, true), target_us)
            .with_priority(priority),
        reply,
    }
}

#[test]
fn equal_priority_requests_are_selected_fifo_and_higher_priority_preempts() {
    let mut pending = VecDeque::from([
        queued(2, MediaPriority::PlaybackPrefetch, 0),
        queued(3, MediaPriority::PlaybackPrefetch, 1),
        queued(4, MediaPriority::ScrubCurrent, 2),
        queued(1, MediaPriority::BackgroundProxyAndPeaks, 3),
    ]);
    let first = select_pending_index(&pending).expect("selection");
    assert_eq!(pending.remove(first).map(|request| request.id), Some(4));
    let second = select_pending_index(&pending).expect("selection");
    assert_eq!(pending.remove(second).map(|request| request.id), Some(2));
    let third = select_pending_index(&pending).expect("selection");
    assert_eq!(pending.remove(third).map(|request| request.id), Some(3));
    let last = select_pending_index(&pending).expect("selection");
    assert_eq!(pending.remove(last).map(|request| request.id), Some(1));
    assert!(pending.is_empty());
}

#[test]
fn bounded_queue_evicts_lowest_priority_and_oldest_within_equal_priority() {
    let mut pending = VecDeque::new();
    pending.push_back(queued(7, MediaPriority::PlaybackPrefetch, 0));
    pending.push_back(queued(5, MediaPriority::PlaybackPrefetch, 1));
    pending.push_back(queued(9, MediaPriority::IdleRenderCache, 2));
    pending.push_back(queued(3, MediaPriority::IdleRenderCache, 3));
    pending.push_back(queued(8, MediaPriority::ScrubCurrent, 4));
    assert_eq!(evict_pending_index(&pending), Some(3));
    // Lowest priority first regardless of id; then oldest id among that priority.
    pending.remove(2);
    assert_eq!(evict_pending_index(&pending), Some(2));
}

fn project_with_track(track: Track, fps: Rational) -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps,
        ..CanvasSettings::default()
    });
    project.insert_asset(asset("clip", AssetKind::Video, true));
    project.insert_asset(asset("clip-b", AssetKind::Video, true));
    project.insert_asset(asset("offline", AssetKind::Video, false));
    project.insert_asset(asset("still", AssetKind::Image, true));
    project.push_track(track);
    project
}

fn track_with_clip(id: &str, asset_id: &str, start: TimeUs, duration: TimeUs) -> Track {
    let mut track = Track::new(TrackId::from(id), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("clip-1"),
        AssetId::from(asset_id),
        start,
        0,
        duration,
    ));
    track
}

fn new_scheduler() -> MediaScheduler {
    MediaScheduler::with_config(MediaSchedulerConfig {
        hardware_decode_enabled: false,
        ..MediaSchedulerConfig::default()
    })
}

#[test]
fn prefetch_filters_hidden_audio_image_offline_and_disabled_clips() {
    let fps = Rational::new(30, 1);
    let cases = [
        {
            let mut track = track_with_clip("hidden", "clip", 0, 1_000_000);
            track.hidden = true;
            project_with_track(track, fps)
        },
        {
            let mut track = track_with_clip("audio", "clip", 0, 1_000_000);
            track.kind = TrackKind::Audio;
            project_with_track(track, fps)
        },
        project_with_track(track_with_clip("still", "still", 0, 1_000_000), fps),
        project_with_track(track_with_clip("offline", "offline", 0, 1_000_000), fps),
        {
            let mut track = track_with_clip("disabled", "clip", 0, 1_000_000);
            if let Some(clip) = track.clips.first_mut() {
                let mut updated = (**clip).clone();
                updated.enabled = false;
                *clip = Arc::new(updated);
            }
            project_with_track(track, fps)
        },
    ];
    for project in cases {
        let scheduler = new_scheduler();
        assert_eq!(scheduler.prefetch_project(&project, 100_000, 6), 0);
    }
}

#[test]
fn prefetch_gap_cut_lookahead_and_cut_only_behavior() {
    let fps = Rational::new(30, 1);
    let gap_project = project_with_track(track_with_clip("v1", "clip", 1_000_000, 1_000_000), fps);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.prefetch_project(&gap_project, 0, 6), 6);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.schedule_cut_lookahead(&gap_project, 0), 6);
    assert_eq!(
        scheduler.stats().cut_lookahead_scheduled,
        u64::try_from(CUT_LOOKAHEAD_FRAMES).expect("count")
    );

    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("active"),
        AssetId::from("clip"),
        0,
        0,
        900_000,
    ));
    track.push_clip(Clip::new_media(
        ClipId::from("next"),
        AssetId::from("clip-b"),
        1_000_000,
        0,
        1_000_000,
    ));
    let cut_project = project_with_track(track, fps);
    let scheduler = new_scheduler();
    assert_eq!(
        scheduler.prefetch_project(&cut_project, 300_000, 6),
        12,
        "six active frames plus six Cut Lookahead frames"
    );
    let scheduler = new_scheduler();
    assert_eq!(scheduler.schedule_cut_lookahead(&cut_project, 300_000), 6);

    let far_project = project_with_track(track_with_clip("v1", "clip", 5_000_000, 1_000_000), fps);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.schedule_cut_lookahead(&far_project, 0), 0);
}

#[test]
fn prefetch_offsets_use_rounded_frame_boundaries_not_multiplied_period() {
    let fps = Rational::new(30_000, 1_001);
    let offsets: Vec<TimeUs> = (0..CUT_LOOKAHEAD_FRAMES)
        .map(|step| MediaScheduler::frame_offset_us(fps, step))
        .collect();
    for (step, offset) in offsets.iter().enumerate() {
        assert_eq!(*offset, fps.frame_to_us_round(step as i64));
    }
    let period = fps.frame_to_us_round(1);
    assert_ne!(offsets[5], period.saturating_mul(5));
}

#[test]
fn prefetch_skips_same_asset_jump_cut_but_allows_direct_source_continuation() {
    let fps = Rational::new(30, 1);
    let mut jump = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps,
        ..CanvasSettings::default()
    });
    jump.insert_asset(asset("clip", AssetKind::Video, true));
    let mut jump_track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    jump_track.push_clip(Clip::new_media(
        ClipId::from("first"),
        AssetId::from("clip"),
        0,
        0,
        1_000_000,
    ));
    jump_track.push_clip(Clip::new_media(
        ClipId::from("jump"),
        AssetId::from("clip"),
        1_000_000,
        5_000_000,
        1_000_000,
    ));
    jump.push_track(jump_track);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.prefetch_project(&jump, 300_000, 6), 6);
    assert_eq!(scheduler.stats().cut_lookahead_scheduled, 0);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.schedule_cut_lookahead(&jump, 300_000), 0);

    let mut direct = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps,
        ..CanvasSettings::default()
    });
    direct.insert_asset(asset("clip", AssetKind::Video, true));
    let mut direct_track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    direct_track.push_clip(Clip::new_media(
        ClipId::from("first"),
        AssetId::from("clip"),
        0,
        0,
        1_000_000,
    ));
    direct_track.push_clip(Clip::new_media(
        ClipId::from("next"),
        AssetId::from("clip"),
        1_000_000,
        1_000_000,
        1_000_000,
    ));
    direct.push_track(direct_track);
    let scheduler = new_scheduler();
    assert_eq!(scheduler.schedule_cut_lookahead(&direct, 300_000), 6);
}

#[test]
fn completing_prefetch_serves_only_matching_live_playback_waiters() {
    let current = queued(1, MediaPriority::PlaybackPrefetch, 500);
    let mut same = queued(2, MediaPriority::PlaybackCurrent, 500);
    let (tx, rx) = bounded(1);
    same.reply = tx;
    let cancelled = queued(3, MediaPriority::PlaybackCurrent, 500);
    cancelled
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    let other = queued(4, MediaPriority::PlaybackCurrent, 600);
    let mut pending = VecDeque::from([same, cancelled, other]);
    let frames = FrameSet { frames: Vec::new() };
    complete_matching(
        &mut pending,
        &current.request,
        &frames,
        &Counters::default(),
    );
    assert_eq!(rx.try_recv().expect("ready").expect("frame"), frames);
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, 3);
    assert_eq!(pending[1].id, 4);
}

#[test]
fn scheduler_sizes_frame_cache_from_l2_and_explicit_caps() {
    use kerframe_core::settings::{HardwareSettings, MemoryLimit};
    const MIB: usize = 1024 * 1024;
    let hardware = |size| HardwareSettings {
        l2_ram_limit: MemoryLimit::MiB(size),
        ..HardwareSettings::default()
    };
    let bytes = |s: &MediaScheduler| s.inner.cache.lock().expect("cache").config().max_bytes;
    let small = MediaScheduler::with_config_and_shared_rings(
        MediaSchedulerConfig {
            hardware: hardware(64),
            ..MediaSchedulerConfig::default()
        },
        Arc::new(SharedPacketRingCache::new()),
    );
    assert_eq!(bytes(&small), 48 * MIB);
    let rings = Arc::clone(small.shared_packet_rings());
    let large = small.with_hardware_settings(hardware(2048));
    assert!(Arc::ptr_eq(&rings, large.shared_packet_rings()));
    assert_eq!(bytes(&large), 1920 * MIB);
    let capped = large.with_frame_cache_config(FrameCacheConfig::new(4, 32 * MIB));
    assert_eq!(bytes(&capped), 32 * MIB);
    let direct = MediaScheduler::with_config(MediaSchedulerConfig {
        hardware: hardware(64),
        shared_packet_rings: false,
        ..MediaSchedulerConfig::default()
    });
    assert_eq!(bytes(&direct), 64 * MIB);
    for shared in [false, true] {
        let zero = MediaScheduler::with_config(MediaSchedulerConfig {
            hardware: hardware(0),
            shared_packet_rings: shared,
            ..MediaSchedulerConfig::default()
        });
        assert_eq!(bytes(&zero), 1, "shared={shared} must not disable byte cap");
    }
}

#[test]
fn scheduler_keeps_configured_live_worker_pool() {
    use crate::video::parallelism::MAX_WORKERS;
    assert_eq!(MediaScheduler::new().config().max_workers, MAX_WORKERS);
    let explicit = MediaScheduler::with_config(MediaSchedulerConfig {
        max_workers: 3,
        ..MediaSchedulerConfig::default()
    });
    assert_eq!(explicit.config().max_workers, 3);
}

#[test]
fn cached_seek_cancels_active_scrub_and_pending_prefetch_without_spawning()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{Plane, VideoFrame};
    use std::sync::{Condvar, Mutex, atomic::Ordering};
    let scheduler = new_scheduler();
    let mut clip = asset("clip", AssetKind::Image, true);
    let path = std::env::current_exe()?;
    clip.relative_path = path.to_string_lossy().into_owned();
    let source = fingerprint_file(&path).ok_or("fingerprint")?;
    let request = MediaRequest::exact(clip.clone(), 42)
        .with_priority(MediaPriority::ScrubCurrent)
        .with_latest_wins(true);
    let frame = VideoFrame::new(
        1,
        1,
        kerframe_core::PixelFormat::Gray,
        vec![Plane::new(vec![5], 1)],
        kerframe_core::ColorMetadata::default(),
        0,
    );
    scheduler
        .inner
        .cache
        .lock()
        .expect("cache")
        .insert_file(&(clip.id, 0), frame, &source, None);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut pending = queued(2, MediaPriority::PlaybackPrefetch, 5);
    let (tx, rx) = bounded(1);
    pending.reply = tx;
    let worker = Arc::new(StreamWorker {
        queue: Mutex::new(super::WorkerQueue {
            current: Some(super::ActiveRequest {
                id: 1,
                priority: MediaPriority::ScrubCurrent,
                cancel_on_preempt: true,
                cancel: Arc::clone(&cancel),
            }),
            pending: VecDeque::from([pending, queued(4, MediaPriority::PlaybackPrefetch, 10)]),
            closed: false,
            last_used: 2,
            last_foreground_pts_us: None,
        }),
        ready: Condvar::new(),
        handle: Mutex::new(None),
    });
    scheduler
        .inner
        .workers
        .lock()
        .expect("workers")
        .insert(request.stream_key(), Arc::clone(&worker));
    scheduler.inner.next_request_id.store(3, Ordering::Relaxed);
    let target = request.target_pts_us;
    scheduler
        .submit(request)
        .try_recv()
        .ok_or("expected immediate hit")??;
    assert!(cancel.load(Ordering::Acquire));
    assert!(matches!(rx.try_recv()?, Err(MediaError::Cancelled(_))));
    let queue = worker.queue.lock().expect("queue");
    assert_eq!(queue.pending.len(), 1);
    assert_eq!(queue.last_foreground_pts_us, Some(target));
    assert_eq!(scheduler.stats().workers_spawned, 0);
    Ok(())
}
