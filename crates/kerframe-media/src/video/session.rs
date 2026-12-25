//! Per-stream video decoder session state, seek/decode loop and hardware fallback.

/// Forward sequential decode window before falling back to a keyframe seek.
const FORWARD_DECODE_WINDOW_US: TimeUs = 2_000_000;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kerframe_core::{
    AssetId, AssetMetadata, ColorMetadata, FRAME_PTS_TOLERANCE_US, HardwareSettings,
    HwDecodePolicy, Rational, TimeUs, frame_pts_le_target, frame_target_ceiling,
};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::contract::{ByteBufferPool, DecodeStats, MediaError, VideoFrame};
use crate::index::{FramePtsIndex, adaptive_seek_penalty_frames, select_video_stream};
use crate::packet_ring::{
    PACKET_RING_WINDOW_US, PacketRingCursor, SharedPacketRing, SharedPacketRingCache,
};
use crate::paths::{SourceFingerprint, open_media_input};
use crate::util::{
    base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
    stream_ts_to_us,
};
use crate::video::frame_convert::video_frame_from_av_frame;
use crate::video::hwaccel::{
    HwDecodeLease, HwDecodeLimiter, HwDeviceCache, open_video_decoder, resolve_hw_policy,
};
use crate::video::parallelism::cpu_decoder_threads;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainOutcome {
    NeedInput,
    Stopped,
    Flushed,
}

/// Per-engine decode policy needed while opening one session.
pub(super) struct VideoOpenConfig<'a> {
    pub(super) allow_hw: bool,
    pub(super) hardware: &'a HardwareSettings,
    pub(super) hw_limiter: Option<&'a Arc<HwDecodeLimiter>>,
    pub(super) packet_rings: Option<&'a Arc<SharedPacketRingCache>>,
}

pub(super) struct VideoSession {
    pub(super) asset_id: AssetId,
    pub(super) path: PathBuf,
    pub(super) fingerprint: SourceFingerprint,
    pub(super) format: Option<AVFormatContextInput>,
    pub(super) decoder: AVCodecContext,
    pub(super) stream_index: i32,
    pub(super) primary_stream_index: i32,
    pub(super) track_id: i32,
    pub(super) video_delay: i32,
    pub(super) pts_index: Option<Arc<FramePtsIndex>>,
    pub(super) time_base: AVRational,
    pub(super) base_us: TimeUs,
    pub(super) base_stream_ts: i64,
    pub(super) seek_start_ts: i64,
    pub(super) hw_name: Option<&'static str>,
    pub(super) fallback_reason: Option<&'static str>,
    pub(super) _hw_lease: Option<HwDecodeLease>,
    pub(super) packet_rings: Option<Arc<SharedPacketRingCache>>,
    pub(super) packet_ring: Option<Arc<SharedPacketRing>>,
    pub(super) packet_queue: VecDeque<AVPacket>,
    pub(super) packet_window_end_us: Option<TimeUs>,
    pub(super) ring_cursor: Option<PacketRingCursor>,
    pub(super) ring_fetch_target_us: TimeUs,
    pub(super) ring_eof: bool,
    pub(super) using_owned_demuxer: bool,
    pub(super) retry_shared_on_request: bool,
    pub(super) lookahead: Option<(AVFrame, TimeUs)>,
    pub(super) last_frame: Option<(AVFrame, TimeUs)>,
    pub(super) cursor_pts_us: Option<TimeUs>,
    pub(super) next_fallback_pts_us: i64,
    pub(super) held_first_pts: Option<TimeUs>,
    pub(super) flush_sent: bool,
    pub(super) eof: bool,
    warned_corrupt_packet: bool,
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), MediaError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(MediaError::Cancelled("video decode cancelled".to_owned()));
    }
    Ok(())
}

fn scrub_frame_to_video(
    frame: &AVFrame,
    metadata: &AssetMetadata,
    frames_decoded: &mut u64,
    fps_fallback_us: i64,
    time_base: AVRational,
    base_us: TimeUs,
    pool: &ByteBufferPool,
) -> Result<VideoFrame, MediaError> {
    *frames_decoded = frames_decoded.saturating_add(1);
    let corrupt_flag = i32::try_from(ffi::AV_FRAME_FLAG_CORRUPT).unwrap_or(0);
    if frame.flags & corrupt_flag != 0 || frame.decode_error_flags != 0 {
        tracing::warn!("scrub keyframe frame marked corrupt");
        return Err(MediaError::Decode(
            "scrub keyframe frame marked corrupt".to_owned(),
        ));
    }
    let mut fallback = 0;
    let pts_us = frame_pts_us(frame, time_base, base_us, &mut fallback, fps_fallback_us);
    video_frame_from_av_frame(frame, metadata.color, pts_us.max(0), pool)
}

impl VideoSession {
    pub(super) fn hw_name(&self) -> Option<&'static str> {
        self.hw_name
    }

    pub(super) fn fallback_reason(&self) -> Option<&'static str> {
        self.fallback_reason
    }

    pub(super) fn has_pts_index(&self) -> bool {
        self.pts_index.is_some()
    }

    pub(super) fn attach_pts_index(&mut self, index: Arc<FramePtsIndex>) {
        if self
            .pts_index
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &index))
        {
            return;
        }
        self.pts_index = Some(index);
        self.clear_cursor();
    }

    pub(super) fn open(
        asset_id: &AssetId,
        path: &Path,
        fingerprint: SourceFingerprint,
        requested_stream: Option<u32>,
        open_config: &VideoOpenConfig<'_>,
        has_alpha: bool,
        hw_devices: &mut HwDeviceCache,
        excluded_hw: &[&'static str],
    ) -> Result<Self, MediaError> {
        let allow_hw = open_config.allow_hw;
        let hardware = open_config.hardware;
        let hw_limiter = open_config.hw_limiter;
        let packet_rings = open_config.packet_rings;
        let format = open_media_input(path)?;
        let format_start_time = format.start_time;
        let (
            stream_index,
            primary_stream_index,
            track_id,
            video_delay,
            time_base,
            codec_id,
            codecpar,
            base_us,
            base_ts,
            seek_start_ts,
        ) = {
            let streams = format.streams();
            let primary_stream_index = select_video_stream(streams)
                .map(|stream| stream.index)
                .unwrap_or(-1);
            let picked = match requested_stream {
                Some(index) => streams.iter().find(|stream| {
                    u32::try_from(stream.index).ok() == Some(index)
                        && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
                }),
                None => select_video_stream(streams),
            };
            let Some(stream) = picked else {
                return Err(MediaError::Decode(format!(
                    "{} has no video stream",
                    path.display()
                )));
            };
            let time_base = sane_time_base(stream.time_base);
            let starts_us: Vec<Option<TimeUs>> = streams
                .iter()
                .map(|candidate| {
                    stream_start_us(candidate.start_time, sane_time_base(candidate.time_base))
                })
                .collect();
            let base_us = container_base_us(format_start_time, starts_us);
            let base_ts = base_stream_ts(base_us, time_base);
            let stream_start_ts = if stream.start_time != ffi::AV_NOPTS_VALUE {
                stream.start_time
            } else {
                base_ts
            };
            let seek_start_ts = base_ts.min(stream_start_ts).min(0);
            let codecpar: AVCodecParameters = (*stream.codecpar()).clone();
            (
                stream.index,
                primary_stream_index,
                stream.id,
                codecpar.video_delay,
                time_base,
                codecpar.codec_id,
                codecpar,
                base_us,
                base_ts,
                seek_start_ts,
            )
        };
        let codec = select_decoder(codec_id, has_alpha, path)?;
        let policy = resolve_hw_policy(hardware, codec_id, allow_hw, has_alpha);
        let (mut effective_hw, backend) = match policy {
            HwDecodePolicy::Auto => (true, None),
            HwDecodePolicy::Backend(backend) => (true, Some(backend)),
            HwDecodePolicy::CpuOnly => (false, None),
        };
        let mut session_spillover: Option<&'static str> = None;
        let mut hw_lease = None;
        if effective_hw && let Some(limiter) = hw_limiter {
            match limiter.try_acquire() {
                Some(lease) => hw_lease = Some(lease),
                None => {
                    effective_hw = false;
                    session_spillover = Some("hardware decode session limit reached");
                }
            }
        }
        let cpu_threads = cpu_decoder_threads(match hardware.cpu_decode_threads {
            kerframe_core::ThreadLimit::Manual(threads) => Some(threads),
            kerframe_core::ThreadLimit::Auto => None,
        });
        let opened = open_video_decoder(
            &codec,
            &codecpar,
            time_base,
            effective_hw,
            backend,
            cpu_threads,
            hw_devices,
            excluded_hw,
        )?;
        if opened.hw_name.is_none() || opened.hw_name.is_some_and(|_| !effective_hw) {
            hw_lease = None;
        }
        let fallback_reason = if opened.hw_name.is_some() {
            None
        } else {
            session_spillover.or(opened.fallback_reason)
        };
        let use_owned_demuxer = packet_rings.is_none();
        Ok(Self {
            asset_id: asset_id.clone(),
            path: path.to_path_buf(),
            fingerprint,
            format: if use_owned_demuxer {
                Some(format)
            } else {
                None
            },
            decoder: opened.context,
            stream_index,
            primary_stream_index,
            track_id,
            video_delay,
            pts_index: None,
            time_base,
            base_us,
            base_stream_ts: base_ts,
            seek_start_ts,
            hw_name: opened.hw_name,
            fallback_reason,
            _hw_lease: hw_lease,
            packet_rings: packet_rings.cloned(),
            packet_ring: None,
            packet_queue: VecDeque::new(),
            packet_window_end_us: None,
            ring_cursor: None,
            ring_fetch_target_us: 0,
            ring_eof: false,
            using_owned_demuxer: use_owned_demuxer,
            retry_shared_on_request: false,
            lookahead: None,
            last_frame: None,
            cursor_pts_us: None,
            next_fallback_pts_us: 0,
            held_first_pts: None,
            flush_sent: false,
            eof: false,
            warned_corrupt_packet: false,
        })
    }

    fn owned_format(&mut self) -> Result<&mut AVFormatContextInput, MediaError> {
        if self.format.is_none() {
            self.format = Some(open_media_input(&self.path)?);
        }
        self.format
            .as_mut()
            .ok_or_else(|| MediaError::Decode("owned demuxer is unavailable".to_owned()))
    }

    fn fallback_to_owned_demuxer(&mut self) {
        self.using_owned_demuxer = true;
        self.retry_shared_on_request = false;
        self.packet_ring = None;
        self.packet_queue.clear();
        self.packet_window_end_us = None;
        self.ring_cursor = None;
        self.ring_fetch_target_us = 0;
        self.ring_eof = false;
    }

    fn fallback_to_owned_demuxer_transient(&mut self) {
        self.fallback_to_owned_demuxer();
        self.retry_shared_on_request = true;
    }

    fn restore_shared_if_requested(&mut self) {
        if self.using_owned_demuxer && self.retry_shared_on_request {
            self.using_owned_demuxer = false;
            self.retry_shared_on_request = false;
        }
    }

    fn clear_cursor(&mut self) {
        self.packet_ring = None;
        self.packet_queue.clear();
        self.packet_window_end_us = None;
        self.ring_cursor = None;
        self.ring_fetch_target_us = 0;
        self.ring_eof = false;
        self.lookahead = None;
        self.last_frame = None;
        self.cursor_pts_us = None;
        self.next_fallback_pts_us = 0;
        self.held_first_pts = None;
        self.flush_sent = false;
        self.eof = false;
    }

    pub(super) fn reset_after_cancel(&mut self) {
        self.clear_cursor();
        self.decoder.flush_buffers();
    }

    pub(super) fn decode_at(
        &mut self,
        target_us: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
        cancel: Option<&AtomicBool>,
    ) -> Result<VideoFrame, MediaError> {
        check_cancel(cancel)?;
        let target = target_us.max(0);
        if let Some(first_pts) = self.held_first_pts
            && target < first_pts
            && let Some((last_frame, last_pts)) = self.last_frame.as_ref()
            && *last_pts == first_pts
        {
            return video_frame_from_av_frame(last_frame, metadata.color, *last_pts, pool);
        }
        let penalty = adaptive_seek_penalty_frames(self.hw_name.is_some());
        // A loaded shared ring can continue forward via its generation cursor even when the
        // target is past the currently fetched packet window; read_packet extends the window
        // without flushing the decoder. Only require that a ring window is actually attached.
        let ring_covers =
            self.using_owned_demuxer || self.packet_rings.is_none() || self.packet_ring.is_some();
        let can_continue = ring_covers
            && self.cursor_pts_us.is_some_and(|cursor| {
                self.pts_index.as_ref().map_or_else(
                    || {
                        target.saturating_add(FRAME_PTS_TOLERANCE_US) >= cursor
                            && target.saturating_sub(cursor) <= FORWARD_DECODE_WINDOW_US
                    },
                    |index| index.should_continue_with_penalty(cursor, target, penalty),
                )
            });
        let frame = if !can_continue {
            self.seek_and_decode(target, metadata, fps_fallback_us, pool, stats, cancel)?
        } else {
            match self.decode_forward(target, metadata, fps_fallback_us, pool, stats, cancel) {
                Ok(frame) => frame,
                Err(MediaError::PacketRingStale(_)) => {
                    self.clear_cursor();
                    self.decoder.flush_buffers();
                    self.seek_and_decode(target, metadata, fps_fallback_us, pool, stats, cancel)?
                }
                Err(error) => return Err(error),
            }
        };
        if !frame_pts_le_target(frame.meta.pts_us, target) {
            self.held_first_pts = Some(frame.meta.pts_us);
        } else {
            self.held_first_pts = None;
        }
        if self.eof && metadata.duration_us > 0 && target <= metadata.duration_us {
            let tolerance = fps_fallback_us.max(1).saturating_mul(2).max(100_000);
            if frame.meta.pts_us.saturating_add(tolerance) < target {
                return Err(MediaError::Decode(format!(
                    "video stream ended at {}us before requested target {target}us (truncated or corrupt stream)",
                    frame.meta.pts_us
                )));
            }
        }
        Ok(frame)
    }

    fn read_packet(&mut self, stats: &mut DecodeStats) -> Result<Option<AVPacket>, MediaError> {
        if self.using_owned_demuxer || self.packet_rings.is_none() {
            return self
                .owned_format()?
                .read_packet()
                .map_err(|err| MediaError::Decode(format!("failed to read video packet: {err}")));
        }
        if let Some(packet) = self.packet_queue.pop_front() {
            return Ok(Some(packet));
        }
        if self.ring_eof {
            return Ok(None);
        }
        let Some(ring) = self.packet_ring.clone() else {
            return Ok(None);
        };
        let stream_index = u32::try_from(self.stream_index)
            .map_err(|_| MediaError::Decode("video stream index is negative".to_owned()))?;
        for _ in 0..4 {
            let Some(cursor) = self.ring_cursor else {
                return Ok(None);
            };
            let fetch_target = self.ring_fetch_target_us.max(0);
            let result = ring.read_session_window(
                stream_index,
                fetch_target,
                PACKET_RING_WINDOW_US,
                false,
                Some(cursor),
                false,
            )?;
            if result.window.seeked {
                stats.seeks = stats.seeks.saturating_add(1);
            }
            self.ring_cursor = result.cursor.or(Some(cursor));
            self.ring_eof = result.eof;
            let mut end_us = self.packet_window_end_us.unwrap_or(fetch_target);
            let packet_count = result.window.packets.len();
            for packet in result.window.packets {
                let raw = if packet.pts != ffi::AV_NOPTS_VALUE {
                    packet.pts
                } else {
                    packet.dts
                };
                if raw != ffi::AV_NOPTS_VALUE {
                    let pts_us =
                        normalized_pts_us(stream_ts_to_us(raw, self.time_base), self.base_us);
                    end_us = end_us.max(pts_us);
                }
                self.packet_queue.push_back(packet);
            }
            self.packet_window_end_us = Some(end_us);
            self.ring_fetch_target_us = end_us.saturating_add(1);
            if let Some(packet) = self.packet_queue.pop_front() {
                return Ok(Some(packet));
            }
            if self.ring_eof || packet_count == 0 {
                break;
            }
        }
        Ok(None)
    }

    /// Loads the shared packet-ring window around `target_us` for this stream. Returns
    /// `Ok(None)` when no shared ring is attached (caller uses the owned demuxer), otherwise
    /// the last normalized packet timestamp queued for this stream.
    fn load_shared_window(
        &mut self,
        target_us: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
        stats: &mut DecodeStats,
    ) -> Result<Option<TimeUs>, MediaError> {
        let Some(rings) = self.packet_rings.clone() else {
            return Ok(None);
        };
        let ring = rings.ring_for(&self.asset_id, &self.path, target_us)?;
        let stream_index = u32::try_from(self.stream_index)
            .map_err(|_| MediaError::Decode("video stream index is negative".to_owned()))?;
        let result = ring.read_session_window(
            stream_index,
            target_us.max(0),
            span_us.max(1),
            keyframe_only,
            None,
            false,
        )?;
        if result.window.seeked {
            stats.seeks = stats.seeks.saturating_add(1);
        }
        self.packet_queue.clear();
        let mut end_us = target_us.max(0);
        let packet_count = result.window.packets.len();
        for packet in result.window.packets {
            let raw = if packet.pts != ffi::AV_NOPTS_VALUE {
                packet.pts
            } else {
                packet.dts
            };
            if raw != ffi::AV_NOPTS_VALUE {
                let pts_us = normalized_pts_us(stream_ts_to_us(raw, self.time_base), self.base_us);
                end_us = end_us.max(pts_us);
            }
            self.packet_queue.push_back(packet);
        }
        self.packet_ring = Some(ring);
        self.ring_cursor = result.cursor;
        self.ring_eof = result.eof;
        self.packet_window_end_us = Some(end_us);
        self.ring_fetch_target_us = end_us.saturating_add(1);
        if packet_count == 0 {
            return Err(MediaError::Decode(format!(
                "shared packet ring returned no video packets for stream {} near {target_us}us",
                self.stream_index
            )));
        }
        Ok(Some(end_us))
    }

    fn try_load_shared_window(
        &mut self,
        target_us: TimeUs,
        span_us: TimeUs,
        keyframe_only: bool,
        stats: &mut DecodeStats,
    ) -> Result<bool, MediaError> {
        if self.using_owned_demuxer || self.packet_rings.is_none() {
            return Ok(false);
        }
        match self.load_shared_window(target_us, span_us, keyframe_only, stats) {
            Ok(Some(_)) => Ok(true),
            Ok(None) => Ok(false),
            Err(err) => {
                tracing::warn!(
                    %err,
                    asset = %self.asset_id,
                    "shared packet ring unavailable; falling back to owned demuxer"
                );
                self.fallback_to_owned_demuxer();
                Ok(false)
            }
        }
    }

    fn seek_and_decode(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
        cancel: Option<&AtomicBool>,
    ) -> Result<VideoFrame, MediaError> {
        self.restore_shared_if_requested();
        let mut from_start = false;
        let mut ring_stale_retries = 0u8;
        loop {
            check_cancel(cancel)?;
            self.clear_cursor();
            let sought_start = if from_start {
                self.seek_to_start(stats);
                true
            } else {
                let keyframe = self.pts_index.as_ref().map(|index| {
                    index
                        .index_at(target)
                        .and_then(|ordinal| index.previous_keyframe(ordinal))
                        .and_then(|key| index.frame_pts(key))
                });
                match keyframe {
                    Some(Some(keyframe_us)) if keyframe_us <= target => {
                        self.seek_to_timestamp(keyframe_us, target, stats)
                    }
                    Some(_) => {
                        // No displayed sync sample before the target (for example an elst cut
                        // before the first indexed I-frame): let AVSEEK_FLAG_BACKWARD find the
                        // preceding container keyframe at the exact request timestamp.
                        self.seek_to_timestamp(target, target, stats)
                    }
                    None => self.seek_to(target, stats),
                }
            };
            self.decoder.flush_buffers();
            let mut candidate: Option<(AVFrame, TimeUs)> = None;
            let mut stopped_early = false;
            let mut stream_error: Option<MediaError> = None;
            if !self.flush_sent {
                while !stopped_early {
                    check_cancel(cancel)?;
                    let packet = match self.read_packet(stats) {
                        Ok(Some(packet)) => packet,
                        Ok(None) => break,
                        Err(err) => {
                            if !matches!(err, MediaError::PacketRingStale(_)) {
                                tracing::warn!(error = %err, "failed to read video packet");
                            }
                            stream_error = Some(err);
                            break;
                        }
                    };
                    if packet.stream_index != self.stream_index {
                        continue;
                    }
                    if let Err(err) = self.decoder.send_packet(Some(&packet)) {
                        if !self.warned_corrupt_packet {
                            self.warned_corrupt_packet = true;
                            tracing::warn!(error = %err, "corrupt video packet skipped");
                        }
                        continue;
                    }
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats, cancel)
                    {
                        Ok(DrainOutcome::Stopped) => stopped_early = true,
                        Ok(DrainOutcome::Flushed) => {
                            self.eof = true;
                            stopped_early = true;
                        }
                        Ok(DrainOutcome::NeedInput) => {}
                        Err(err) => {
                            stream_error = Some(err);
                            break;
                        }
                    }
                }
            }
            if !stopped_early && stream_error.is_none() && !self.eof {
                if !self.flush_sent {
                    match self.decoder.send_packet(None) {
                        Ok(()) => self.flush_sent = true,
                        Err(err) => {
                            stream_error = Some(MediaError::Decode(format!(
                                "failed to flush video decoder: {err}"
                            )));
                        }
                    }
                }
                if self.flush_sent && stream_error.is_none() {
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats, cancel)
                    {
                        Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                        Ok(DrainOutcome::Flushed) => self.eof = true,
                        Err(err) => stream_error = Some(err),
                    }
                }
            }
            if stream_error
                .as_ref()
                .is_some_and(|error| matches!(error, MediaError::PacketRingStale(_)))
            {
                if ring_stale_retries == 0 {
                    ring_stale_retries = 1;
                    self.clear_cursor();
                    self.decoder.flush_buffers();
                    continue;
                }
                self.fallback_to_owned_demuxer_transient();
                self.clear_cursor();
                self.decoder.flush_buffers();
                if ring_stale_retries < 2 {
                    ring_stale_retries = 2;
                    continue;
                }
            }
            let seek_missed_target = !from_start
                && !sought_start
                && stream_error.is_none()
                && candidate
                    .as_ref()
                    .is_none_or(|(_, pts_us)| *pts_us > frame_target_ceiling(target));
            if seek_missed_target {
                from_start = true;
                continue;
            }
            if let Some(err) = stream_error {
                let candidate_is_valid = candidate.as_ref().is_some_and(|(_, pts_us)| {
                    let tolerance = fps_fallback_us.max(1).saturating_add(1_000);
                    *pts_us >= target.saturating_sub(tolerance)
                });
                if !candidate_is_valid {
                    return Err(err);
                }
            }
            let Some((frame, pts_us)) = candidate else {
                return Err(MediaError::Decode(format!(
                    "no video frame decoded near {target}us"
                )));
            };
            return self.finish_candidate(frame, pts_us, metadata, pool);
        }
    }

    fn decode_forward(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
        cancel: Option<&AtomicBool>,
    ) -> Result<VideoFrame, MediaError> {
        check_cancel(cancel)?;
        let mut candidate: Option<(AVFrame, TimeUs)> = None;
        if let Some((frame, pts)) = self.lookahead.take() {
            if frame_pts_le_target(pts, target) {
                candidate = Some((frame, pts));
            } else {
                self.lookahead = Some((frame, pts));
                return self.reuse_last_frame(target, metadata, pool);
            }
        }
        if candidate.is_none() && self.eof {
            return self.reuse_last_frame(target, metadata, pool);
        }
        let mut stopped_early = false;
        let mut stream_error: Option<MediaError> = None;
        if !self.flush_sent {
            while !stopped_early {
                check_cancel(cancel)?;
                let packet = match self.read_packet(stats) {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    Err(err) => {
                        if !matches!(err, MediaError::PacketRingStale(_)) {
                            tracing::warn!(error = %err, "failed to read video packet");
                        }
                        stream_error = Some(err);
                        break;
                    }
                };
                if packet.stream_index != self.stream_index {
                    continue;
                }
                if let Err(err) = self.decoder.send_packet(Some(&packet)) {
                    if !self.warned_corrupt_packet {
                        self.warned_corrupt_packet = true;
                        tracing::warn!(error = %err, "corrupt video packet skipped");
                    }
                    continue;
                }
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats, cancel) {
                    Ok(DrainOutcome::Stopped) => stopped_early = true,
                    Ok(DrainOutcome::Flushed) => {
                        self.eof = true;
                        stopped_early = true;
                    }
                    Ok(DrainOutcome::NeedInput) => {}
                    Err(err) => {
                        stream_error = Some(err);
                        break;
                    }
                }
            }
        }
        if !stopped_early && stream_error.is_none() && !self.eof {
            if !self.flush_sent {
                match self.decoder.send_packet(None) {
                    Ok(()) => self.flush_sent = true,
                    Err(err) => {
                        stream_error = Some(MediaError::Decode(format!(
                            "failed to flush video decoder: {err}"
                        )));
                    }
                }
            }
            if self.flush_sent && stream_error.is_none() {
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats, cancel) {
                    Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                    Ok(DrainOutcome::Flushed) => self.eof = true,
                    Err(err) => stream_error = Some(err),
                }
            }
        }
        if let Some(err) = stream_error {
            if matches!(err, MediaError::PacketRingStale(_)) {
                return Err(err);
            }
            let candidate_is_valid = candidate.as_ref().is_some_and(|(_, pts_us)| {
                let tolerance = fps_fallback_us.max(1).saturating_add(1_000);
                *pts_us >= target.saturating_sub(tolerance)
            });
            if !candidate_is_valid {
                return Err(err);
            }
        }
        let Some((frame, pts_us)) = candidate else {
            return self.reuse_last_frame(target, metadata, pool);
        };
        self.finish_candidate(frame, pts_us, metadata, pool)
    }

    fn reuse_last_frame(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        pool: &ByteBufferPool,
    ) -> Result<VideoFrame, MediaError> {
        if let Some((last, last_pts)) = self.last_frame.take() {
            if frame_pts_le_target(last_pts, target) {
                let decoded = video_frame_from_av_frame(&last, metadata.color, last_pts, pool);
                self.last_frame = Some((last, last_pts));
                return decoded;
            }
            self.last_frame = Some((last, last_pts));
        }
        Err(MediaError::Decode(format!(
            "no video frame decoded near {target}us"
        )))
    }

    fn finish_candidate(
        &mut self,
        frame: AVFrame,
        pts_us: TimeUs,
        metadata: &AssetMetadata,
        pool: &ByteBufferPool,
    ) -> Result<VideoFrame, MediaError> {
        let decoded = video_frame_from_av_frame(&frame, metadata.color, pts_us, pool)?;
        self.cursor_pts_us = Some(pts_us);
        self.last_frame = Some((frame, pts_us));
        Ok(decoded)
    }

    fn seek_to(&mut self, target_us: TimeUs, stats: &mut DecodeStats) -> bool {
        const SEEK_MARGIN_US: TimeUs = 1_000_000;
        if self
            .try_load_shared_window(target_us, PACKET_RING_WINDOW_US, false, stats)
            .unwrap_or(false)
        {
            return false;
        }
        if target_us <= SEEK_MARGIN_US {
            self.seek_to_start(stats);
            return true;
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        let seek_ts = seek_target_ts(
            self.base_us,
            self.time_base,
            target_us.saturating_sub(SEEK_MARGIN_US),
        );
        stats.seeks = stats.seeks.saturating_add(1);
        let stream_index = self.stream_index;
        let seek_result = self.owned_format().and_then(|format| {
            format
                .seek(stream_index, seek_ts, flags)
                .map_err(|err| MediaError::Decode(format!("seek to keyframe failed: {err}")))
        });
        if let Err(err) = seek_result {
            tracing::debug!(
                error = %err,
                "seek to keyframe failed; rewinding to stream start"
            );
            self.seek_to_start(stats);
            return true;
        }
        false
    }

    fn seek_to_timestamp(
        &mut self,
        keyframe_us: TimeUs,
        decode_target_us: TimeUs,
        stats: &mut DecodeStats,
    ) -> bool {
        if self
            .try_load_shared_window(decode_target_us, PACKET_RING_WINDOW_US, false, stats)
            .unwrap_or(false)
        {
            return false;
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        // Microsecond timestamps are rounded from stream ticks; +1 us avoids landing one tick
        // before the intended keyframe when AVSEEK_FLAG_BACKWARD snaps to the previous GOP.
        let seek_ts = seek_target_ts(
            self.base_us,
            self.time_base,
            keyframe_us.max(0).saturating_add(1),
        );
        stats.seeks = stats.seeks.saturating_add(1);
        let stream_index = self.stream_index;
        let seek_result = self.owned_format().and_then(|format| {
            format
                .seek(stream_index, seek_ts, flags)
                .map_err(|err| MediaError::Decode(format!("seek to exact timestamp failed: {err}")))
        });
        if let Err(err) = seek_result {
            tracing::debug!(
                error = %err,
                "seek to exact timestamp failed; rewinding to stream start"
            );
            self.seek_to_start(stats);
            return true;
        }
        false
    }

    fn seek_to_start(&mut self, stats: &mut DecodeStats) {
        if self
            .try_load_shared_window(0, PACKET_RING_WINDOW_US, false, stats)
            .unwrap_or(false)
        {
            return;
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        stats.seeks = stats.seeks.saturating_add(1);
        let start_ts = self.seek_start_ts;
        let base_ts = self.base_stream_ts;
        let stream_index = self.stream_index;
        let seek_result = self.owned_format().and_then(|format| {
            format
                .seek(stream_index, start_ts, flags)
                .map_err(|err| MediaError::Decode(format!("seek to start failed: {err}")))
        });
        if seek_result.is_err() {
            let fallback = if start_ts != base_ts { base_ts } else { 0 };
            stats.seeks = stats.seeks.saturating_add(1);
            if let Ok(format) = self.owned_format() {
                let _ = format.seek(stream_index, fallback, flags);
            }
        }
    }

    /// Latest-wins scrub path: seeks to the nearest keyframe from `FramePtsIndex`, flushes the
    /// decoder, sets `AVDISCARD_NONKEY` and decodes exactly one keyframe packet. The next exact
    /// request starts from a clean cursor and decodes from the same keyframe with the full DPB.
    #[expect(
        unsafe_code,
        reason = "scrub mode toggles skip_frame on this session's exclusively owned AVCodecContext"
    )]
    pub(super) fn decode_scrub_keyframe(
        &mut self,
        target_us: TimeUs,
        metadata: &AssetMetadata,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
        cancel: Option<&AtomicBool>,
    ) -> Result<VideoFrame, MediaError> {
        check_cancel(cancel)?;
        let target = target_us.max(0);
        self.restore_shared_if_requested();
        self.clear_cursor();
        let keyframe_anchor = self
            .pts_index
            .as_ref()
            .and_then(|index| index.nearest_keyframe_pts_le(target))
            .unwrap_or(target);
        let use_ring = self.try_load_shared_window(target, PACKET_RING_WINDOW_US, true, stats)?;
        let packets = if use_ring {
            let packet = self.packet_queue.pop_front().ok_or_else(|| {
                MediaError::Decode("scrub ring returned no keyframe packet".to_owned())
            })?;
            vec![packet]
        } else {
            let keyframe_us = keyframe_anchor;
            let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
            let seek_ts =
                seek_target_ts(self.base_us, self.time_base, keyframe_us.saturating_add(1));
            stats.seeks = stats.seeks.saturating_add(1);
            let stream_index = self.stream_index;
            let seek_failed = self
                .owned_format()
                .map(|format| format.seek(stream_index, seek_ts, flags).is_err())
                .unwrap_or(true);
            if seek_failed {
                let fallback = self.seek_start_ts;
                if let Ok(format) = self.owned_format() {
                    let _ = format.seek(stream_index, fallback, flags);
                }
                stats.seeks = stats.seeks.saturating_add(1);
            }
            let mut found = None;
            for _ in 0..4096 {
                check_cancel(cancel)?;
                let Ok(Some(packet)) = self.owned_format()?.read_packet() else {
                    break;
                };
                if packet.stream_index == self.stream_index {
                    let key = i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) != 0;
                    if key {
                        found = Some(packet);
                        break;
                    }
                }
            }
            vec![found.ok_or_else(|| {
                MediaError::Decode("scrub seek found no keyframe packet".to_owned())
            })?]
        };
        self.decoder.flush_buffers();
        // SAFETY: decoder is an owned, opened AVCodecContext used only by this session thread.
        unsafe {
            (*self.decoder.as_mut_ptr()).skip_frame = ffi::AVDISCARD_NONKEY;
        }
        let fps_fallback_us = frame_period_us(metadata.fps);
        let outcome = (|| -> Result<VideoFrame, MediaError> {
            for packet in &packets {
                if let Err(err) = self.decoder.send_packet(Some(packet)) {
                    if matches!(err, RsmpegError::DecoderFullError)
                        && let Ok(frame) = self.decoder.receive_frame()
                    {
                        return scrub_frame_to_video(
                            &frame,
                            metadata,
                            &mut stats.frames_decoded,
                            fps_fallback_us,
                            self.time_base,
                            self.base_us,
                            pool,
                        );
                    }
                    tracing::warn!(%err, "scrub keyframe packet rejected");
                    return Err(MediaError::Decode(format!(
                        "scrub keyframe packet rejected: {err}"
                    )));
                }
            }
            check_cancel(cancel)?;
            match self.decoder.receive_frame() {
                Ok(frame) => scrub_frame_to_video(
                    &frame,
                    metadata,
                    &mut stats.frames_decoded,
                    fps_fallback_us,
                    self.time_base,
                    self.base_us,
                    pool,
                ),
                Err(RsmpegError::DecoderDrainError) => {
                    // Frame-threaded decoders may need a flush/drain packet for the keyframe.
                    if self.decoder.send_packet(None).is_err() {
                        Err(MediaError::Decode("scrub decoder flush failed".to_owned()))
                    } else {
                        match self.decoder.receive_frame() {
                            Ok(frame) => scrub_frame_to_video(
                                &frame,
                                metadata,
                                &mut stats.frames_decoded,
                                fps_fallback_us,
                                self.time_base,
                                self.base_us,
                                pool,
                            ),
                            Err(err) => Err(MediaError::Decode(format!(
                                "scrub keyframe produced no frame: {err}"
                            ))),
                        }
                    }
                }
                Err(RsmpegError::DecoderFlushedError) => Err(MediaError::Decode(
                    "scrub keyframe produced no frame".to_owned(),
                )),
                Err(err) => Err(MediaError::Decode(format!(
                    "scrub keyframe receive failed: {err}"
                ))),
            }
        })();
        // SAFETY: restore the default decoder mode before any exact decode uses this session.
        unsafe {
            (*self.decoder.as_mut_ptr()).skip_frame = ffi::AVDISCARD_DEFAULT;
        }
        self.clear_cursor();
        self.decoder.flush_buffers();
        outcome
    }

    /// Drains decoded frames from the decoder. Returns `true` once the frame after the target
    /// timestamp has been seen (stored as lookahead) or the decoder is flushed.
    fn drain_frames(
        &mut self,
        target_us: TimeUs,
        fps_fallback_us: i64,
        candidate: &mut Option<(AVFrame, TimeUs)>,
        stats: &mut DecodeStats,
        cancel: Option<&AtomicBool>,
    ) -> Result<DrainOutcome, MediaError> {
        let mut consecutive_errors = 0u8;
        loop {
            check_cancel(cancel)?;
            match self.decoder.receive_frame() {
                Ok(frame) => {
                    consecutive_errors = 0;
                    stats.frames_decoded = stats.frames_decoded.saturating_add(1);
                    let mut fallback = self.next_fallback_pts_us;
                    let pts_us = frame_pts_us(
                        &frame,
                        self.time_base,
                        self.base_us,
                        &mut fallback,
                        fps_fallback_us,
                    );
                    self.next_fallback_pts_us = fallback;
                    if pts_us < 0 {
                        continue;
                    }

                    let target_ceiling = frame_target_ceiling(target_us);
                    if pts_us > target_ceiling {
                        if candidate.is_none() {
                            let has_previous =
                                self.last_frame.as_ref().is_some_and(|(_, last_pts)| {
                                    frame_pts_le_target(*last_pts, target_us)
                                });
                            if has_previous {
                                self.lookahead = Some((frame, pts_us));
                            } else {
                                // Hold the first frame when the target precedes the first video
                                // PTS (for example AAC priming lead in OBS/MPEG-TS sources).
                                *candidate = Some((frame, pts_us));
                            }
                        } else {
                            self.lookahead = Some((frame, pts_us));
                        }
                        return Ok(DrainOutcome::Stopped);
                    }
                    if candidate.as_ref().is_none_or(|(_, prior)| pts_us >= *prior) {
                        if candidate.is_some() {
                            stats.frames_skipped = stats.frames_skipped.saturating_add(1);
                        }
                        *candidate = Some((frame, pts_us));
                    }
                }
                Err(RsmpegError::DecoderDrainError) => return Ok(DrainOutcome::NeedInput),
                Err(RsmpegError::DecoderFlushedError) => return Ok(DrainOutcome::Flushed),
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    if consecutive_errors == 1 {
                        tracing::warn!(error = %err, "error while receiving decoded video frame");
                    }
                    if consecutive_errors >= 16 {
                        tracing::error!(consecutive_errors,error=%err,"decode_failed");
                        return Err(MediaError::Decode(format!(
                            "error while receiving decoded video frame: {err}"
                        )));
                    }
                }
            }
        }
    }
}

fn select_decoder(
    codec_id: ffi::AVCodecID,
    has_alpha: bool,
    path: &Path,
) -> Result<rsmpeg::avcodec::AVCodecRef<'static>, MediaError> {
    if has_alpha {
        let preferred = if codec_id == ffi::AV_CODEC_ID_VP9 {
            Some(c"libvpx-vp9")
        } else if codec_id == ffi::AV_CODEC_ID_VP8 {
            Some(c"libvpx")
        } else {
            None
        };
        if let Some(codec) = preferred.and_then(AVCodec::find_decoder_by_name) {
            return Ok(codec);
        }
    }
    AVCodec::find_decoder(codec_id).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "no FFmpeg video decoder for codec id {codec_id} in {}",
            path.display()
        ))
    })
}

pub(super) fn decode_first_frame(
    path: &Path,
    fallback_color: ColorMetadata,
    pool: &ByteBufferPool,
) -> Result<VideoFrame, MediaError> {
    let mut format = open_media_input(path)?;
    let (stream_index, time_base, codec_id, codecpar) = {
        let streams = format.streams();
        let Some(stream) = select_video_stream(streams) else {
            return Err(MediaError::Decode(format!(
                "{} has no image/video stream",
                path.display()
            )));
        };
        let time_base = sane_time_base(stream.time_base);
        let codecpar: AVCodecParameters = (*stream.codecpar()).clone();
        (stream.index, time_base, codecpar.codec_id, codecpar)
    };
    let codec = AVCodec::find_decoder(codec_id).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "no FFmpeg decoder for codec id {codec_id} in {}",
            path.display()
        ))
    })?;
    let mut hw_devices = HwDeviceCache::new();
    let mut decoder = open_video_decoder(
        &codec,
        &codecpar,
        time_base,
        false,
        None,
        1,
        &mut hw_devices,
        &[],
    )?
    .context;
    loop {
        let packet = match format.read_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read image packet");
                break;
            }
        };
        if packet.stream_index != stream_index {
            continue;
        }
        if let Err(err) = decoder.send_packet(Some(&packet)) {
            tracing::warn!(path = %path.display(), error = %err, "corrupt image packet skipped");
            continue;
        }
        match decoder.receive_frame() {
            Ok(frame) => return video_frame_from_av_frame(&frame, fallback_color, 0, pool),
            Err(RsmpegError::DecoderDrainError) => continue,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to decode image frame");
                return Err(MediaError::Decode(format!(
                    "failed to decode {}: {err}",
                    path.display()
                )));
            }
        }
    }
    if decoder.send_packet(None).is_ok()
        && let Ok(frame) = decoder.receive_frame()
    {
        return video_frame_from_av_frame(&frame, fallback_color, 0, pool);
    }
    Err(MediaError::Decode(format!(
        "no decodable frame in {}",
        path.display()
    )))
}

pub(super) fn frame_period_us(fps: Option<Rational>) -> i64 {
    let Some(fps) = fps.filter(Rational::is_valid) else {
        return 33_333;
    };
    let numerator = 1_000_000i128 * i128::from(fps.den);
    let denominator = i128::from(fps.num);
    i64::try_from((numerator / denominator).max(1)).unwrap_or(33_333)
}

fn frame_pts_us(
    frame: &AVFrame,
    time_base: AVRational,
    base_us: TimeUs,
    fallback_pts_us: &mut i64,
    fps_fallback_us: i64,
) -> TimeUs {
    let raw = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    let duration_us = if frame.duration > 0 {
        stream_ts_to_us(frame.duration, time_base).max(1)
    } else {
        fps_fallback_us.max(1)
    };
    if raw != ffi::AV_NOPTS_VALUE {
        let raw_us = stream_ts_to_us(raw, time_base);
        let us = normalized_pts_us(raw_us, base_us);
        *fallback_pts_us = us.saturating_add(duration_us);
        us
    } else {
        let us = *fallback_pts_us;
        *fallback_pts_us = us.saturating_add(duration_us);
        us
    }
}

fn sane_time_base(time_base: AVRational) -> AVRational {
    if time_base.num <= 0 || time_base.den <= 0 {
        AVRational {
            num: 1,
            den: 1_000_000,
        }
    } else {
        time_base
    }
}
