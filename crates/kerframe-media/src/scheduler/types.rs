//! Public request, priority, configuration and diagnostics types for [`super::MediaScheduler`].

use std::path::PathBuf;

use kerframe_core::settings::HardwareSettings;
use kerframe_core::{Asset, AssetId, TimeUs, TrackId};

use crate::contract::{FrameOffsets, FrameRequest};
use crate::packet_ring::PacketRingStats;
use crate::video::FrameCacheConfig;

/// Latest-wins scrub decodes earlier by this horizon than a cut (seconds).
pub const CUT_LOOKAHEAD_HORIZON_US: TimeUs = 1_500_000;
/// Cut Lookahead holds 4–8 frames of the upcoming session.
pub const CUT_LOOKAHEAD_FRAMES: usize = 6;
/// Minimum look-ahead frames retained by the scheduler.
pub const CUT_LOOKAHEAD_MIN_FRAMES: usize = 4;
/// Maximum look-ahead frames retained by the scheduler.
pub const CUT_LOOKAHEAD_MAX_FRAMES: usize = 8;

/// Unified decode priority ladder (higher ordinal = higher priority).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum MediaPriority {
    IdleRenderCache = 0,
    BackgroundProxyAndPeaks = 1,
    FilmstripThumbnails = 2,
    PlaybackPrefetch = 3,
    PlaybackCurrent = 4,
    ScrubCurrent = 5,
}

impl MediaPriority {
    #[must_use]
    pub const fn rank(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_rank(rank: u8) -> Self {
        match rank {
            0 => Self::IdleRenderCache,
            1 => Self::BackgroundProxyAndPeaks,
            2 => Self::FilmstripThumbnails,
            3 => Self::PlaybackPrefetch,
            4 => Self::PlaybackCurrent,
            _ => Self::ScrubCurrent,
        }
    }

    #[must_use]
    pub const fn all() -> [Self; 6] {
        [
            Self::ScrubCurrent,
            Self::PlaybackCurrent,
            Self::PlaybackPrefetch,
            Self::FilmstripThumbnails,
            Self::BackgroundProxyAndPeaks,
            Self::IdleRenderCache,
        ]
    }
}

/// Decode intent for one scheduled frame request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MediaDecodeMode {
    /// Exact frame at/before the target timestamp with full reference-frame DPB state.
    #[default]
    Exact,
    /// Latest-wins scrub: nearest indexed keyframe, one keyframe packet, `AVDISCARD_NONKEY`.
    ScrubKeyframe,
}

impl MediaDecodeMode {
    /// Compatibility alias for latest-wins keyframe scrubbing.
    #[expect(
        non_upper_case_globals,
        reason = "compatibility alias mirrors the documented Scrub mode spelling"
    )]
    pub const Scrub: Self = Self::ScrubKeyframe;
}

/// Identity of one decoder worker/stream cursor.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MediaStreamKey {
    pub asset_id: AssetId,
    pub stream_index: Option<u32>,
    pub virtual_track_lane: Option<TrackId>,
    pub lane_slot: u8,
}

/// One asynchronous decode request addressed by the documented request tuple.
#[derive(Clone, Debug)]
pub struct MediaRequest {
    pub asset: Asset,
    pub target_pts_us: TimeUs,
    pub offsets: FrameOffsets,
    pub stream_index: Option<u32>,
    pub virtual_track_lane: Option<TrackId>,
    pub lane_slot: u8,
    pub priority: MediaPriority,
    pub mode: MediaDecodeMode,
    /// Cancel older lower/equal-priority queued requests for the same stream key.
    pub latest_wins: bool,
}

impl MediaRequest {
    /// Exact current-frame request at playback prefetch priority.
    #[must_use]
    pub fn new(asset: Asset, target_pts_us: TimeUs) -> Self {
        Self {
            asset,
            target_pts_us: target_pts_us.max(0),
            offsets: FrameOffsets::current(),
            stream_index: None,
            virtual_track_lane: None,
            lane_slot: 0,
            priority: MediaPriority::PlaybackPrefetch,
            mode: MediaDecodeMode::Exact,
            latest_wins: false,
        }
    }

    /// Latest-wins scrub request (`ScrubCurrent`, keyframe-only one-packet decode).
    #[must_use]
    pub fn scrub(asset: Asset, target_pts_us: TimeUs) -> Self {
        Self {
            priority: MediaPriority::ScrubCurrent,
            mode: MediaDecodeMode::ScrubKeyframe,
            latest_wins: true,
            ..Self::new(asset, target_pts_us)
        }
    }

    /// Builds a request from the renderer's borrow-based [`FrameRequest`].
    #[must_use]
    pub fn from_frame_request(
        request: &FrameRequest<'_>,
        priority: MediaPriority,
        mode: MediaDecodeMode,
    ) -> Self {
        Self {
            asset: request.asset.clone(),
            target_pts_us: request.target_pts_us.max(0),
            offsets: request.offsets,
            stream_index: request.stream_index,
            virtual_track_lane: request.virtual_lane.cloned(),
            lane_slot: request.virtual_lane_slot,
            priority,
            mode,
            latest_wins: priority == MediaPriority::ScrubCurrent
                || mode == MediaDecodeMode::ScrubKeyframe,
        }
    }

    #[must_use]
    pub fn with_priority(mut self, priority: MediaPriority) -> Self {
        self.priority = priority;
        self
    }

    #[must_use]
    pub fn with_mode(mut self, mode: MediaDecodeMode) -> Self {
        self.mode = mode;
        self
    }

    #[must_use]
    pub fn with_offset(mut self, offset_idx: i32) -> Self {
        if let Ok(offsets) = FrameOffsets::try_new(&[offset_idx]) {
            self.offsets = offsets;
        }
        self
    }

    #[must_use]
    pub fn with_offsets(mut self, offsets: FrameOffsets) -> Self {
        self.offsets = offsets;
        self
    }

    #[must_use]
    pub fn with_stream(mut self, stream_index: Option<u32>) -> Self {
        self.stream_index = stream_index;
        self
    }

    #[must_use]
    pub fn with_lane(mut self, lane: Option<TrackId>, lane_slot: u8) -> Self {
        self.virtual_track_lane = lane;
        self.lane_slot = lane_slot;
        self
    }

    #[must_use]
    pub fn with_latest_wins(mut self, latest_wins: bool) -> Self {
        self.latest_wins = latest_wins;
        self
    }

    #[must_use]
    pub fn exact(asset: Asset, target_pts_us: TimeUs) -> Self {
        Self::new(asset, target_pts_us).with_mode(MediaDecodeMode::Exact)
    }

    #[must_use]
    pub fn prefetch(asset: Asset, target_pts_us: TimeUs, priority: MediaPriority) -> Self {
        Self::new(asset, target_pts_us).with_priority(priority)
    }

    #[must_use]
    pub fn stream_key(&self) -> MediaStreamKey {
        MediaStreamKey {
            asset_id: self.asset.id.clone(),
            stream_index: self.stream_index,
            virtual_track_lane: self.virtual_track_lane.clone(),
            lane_slot: self.lane_slot,
        }
    }
}

/// Configuration for [`crate::MediaScheduler`].
#[derive(Clone, Debug)]
pub struct MediaSchedulerConfig {
    pub hardware: HardwareSettings,
    /// Zero bytes selects the available L2 budget. A positive value imposes a tighter cap.
    pub frame_cache: FrameCacheConfig,
    pub project_dir: Option<PathBuf>,
    pub pts_cache_dir: Option<PathBuf>,
    /// Allows tests/CLI to force CPU decode on top of `hardware.hw_decode`.
    pub hardware_decode_enabled: bool,
    pub max_workers: usize,
    pub shared_packet_rings: bool,
}

impl Default for MediaSchedulerConfig {
    fn default() -> Self {
        Self {
            hardware: HardwareSettings::default(),
            frame_cache: FrameCacheConfig {
                max_bytes: 0,
                ..FrameCacheConfig::default()
            },
            project_dir: None,
            pts_cache_dir: None,
            hardware_decode_enabled: true,
            max_workers: crate::video::parallelism::MAX_WORKERS,
            shared_packet_rings: true,
        }
    }
}

/// Aggregated scheduler diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaSchedulerStats {
    pub submitted: u64,
    pub cache: crate::contract::CacheStats,
    pub coalesced: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub superseded: u64,
    pub scrub_requests: u64,
    pub exact_requests: u64,
    pub prefetch_requests: u64,
    pub workers_spawned: u64,
    pub active_workers: usize,
    pub cut_lookahead_scheduled: u64,
    pub priority_counts: [u64; 6],
    pub decode_seeks: u64,
    pub frames_decoded: u64,
    pub frames_skipped: u64,
    pub packet_rings: PacketRingStats,
    pub reader_count: usize,
}
