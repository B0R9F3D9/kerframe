//! Per-stream video decoder session state, seek/decode loop and hardware fallback.

/// Forward sequential decode window before falling back to a keyframe seek.
const FORWARD_DECODE_WINDOW_US: TimeUs = 2_000_000;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kerframe_core::{AssetMetadata, ColorMetadata, Rational, TimeUs};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::contract::{ByteBufferPool, DecodeStats, MediaError, VideoFrame};
use crate::index::{FramePtsIndex, select_video_stream};
use crate::paths::{SourceFingerprint, open_media_input};
use crate::util::{
    base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
    stream_ts_to_us,
};
use crate::video::frame_convert::video_frame_from_av_frame;
use crate::video::hwaccel::{HwDeviceCache, open_video_decoder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainOutcome {
    NeedInput,
    Stopped,
    Flushed,
}

pub(super) struct VideoSession {
    pub(super) path: PathBuf,
    pub(super) fingerprint: SourceFingerprint,
    pub(super) format: AVFormatContextInput,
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
    pub(super) lookahead: Option<(AVFrame, TimeUs)>,
    pub(super) last_frame: Option<(AVFrame, TimeUs)>,
    pub(super) cursor_pts_us: Option<TimeUs>,
    pub(super) next_fallback_pts_us: i64,
    pub(super) held_first_pts: Option<TimeUs>,
    pub(super) flush_sent: bool,
    pub(super) eof: bool,
    warned_corrupt_packet: bool,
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
        path: &Path,
        fingerprint: SourceFingerprint,
        requested_stream: Option<u32>,
        allow_hw: bool,
        has_alpha: bool,
        hw_devices: &mut HwDeviceCache,
        excluded_hw: &[&'static str],
    ) -> Result<Self, MediaError> {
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
        let effective_hw = allow_hw && !has_alpha;
        let opened = open_video_decoder(
            &codec,
            &codecpar,
            time_base,
            effective_hw,
            hw_devices,
            excluded_hw,
        )?;
        Ok(Self {
            path: path.to_path_buf(),
            fingerprint,
            format,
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
            fallback_reason: opened.fallback_reason,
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

    fn clear_cursor(&mut self) {
        self.lookahead = None;
        self.last_frame = None;
        self.cursor_pts_us = None;
        self.next_fallback_pts_us = 0;
        self.held_first_pts = None;
        self.flush_sent = false;
        self.eof = false;
    }

    pub(super) fn decode_at(
        &mut self,
        target_us: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
    ) -> Result<VideoFrame, MediaError> {
        let target = target_us.max(0);
        if let Some(first_pts) = self.held_first_pts
            && target < first_pts
            && let Some((last_frame, last_pts)) = self.last_frame.as_ref()
            && *last_pts == first_pts
        {
            return video_frame_from_av_frame(last_frame, metadata.color, *last_pts, pool);
        }
        let can_continue = self.cursor_pts_us.is_some_and(|cursor| {
            self.pts_index.as_ref().map_or_else(
                || target >= cursor && target.saturating_sub(cursor) <= FORWARD_DECODE_WINDOW_US,
                |index| index.should_continue(cursor, target),
            )
        });
        let frame = if !can_continue {
            self.seek_and_decode(target, metadata, fps_fallback_us, pool, stats)?
        } else {
            self.decode_forward(target, metadata, fps_fallback_us, pool, stats)?
        };
        if frame.meta.pts_us > target {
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

    fn seek_and_decode(
        &mut self,
        target: TimeUs,
        metadata: &AssetMetadata,
        fps_fallback_us: i64,
        pool: &ByteBufferPool,
        stats: &mut DecodeStats,
    ) -> Result<VideoFrame, MediaError> {
        let mut from_start = false;
        loop {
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
                        self.seek_to_timestamp(keyframe_us, stats)
                    }
                    Some(_) => {
                        // No displayed sync sample before the target (for example an elst cut
                        // before the first indexed I-frame): let AVSEEK_FLAG_BACKWARD find the
                        // preceding container keyframe at the exact request timestamp.
                        self.seek_to_timestamp(target, stats)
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
                    let packet = match self.format.read_packet() {
                        Ok(Some(packet)) => packet,
                        Ok(None) => break,
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to read video packet");
                            stream_error = Some(MediaError::Decode(format!(
                                "failed to read video packet: {err}"
                            )));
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
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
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
                    match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                        Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                        Ok(DrainOutcome::Flushed) => self.eof = true,
                        Err(err) => stream_error = Some(err),
                    }
                }
            }
            let seek_missed_target = !from_start
                && !sought_start
                && stream_error.is_none()
                && candidate
                    .as_ref()
                    .is_none_or(|(_, pts_us)| *pts_us > target);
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
    ) -> Result<VideoFrame, MediaError> {
        let mut candidate: Option<(AVFrame, TimeUs)> = None;
        if let Some((frame, pts)) = self.lookahead.take() {
            if pts <= target {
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
                let packet = match self.format.read_packet() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to read video packet");
                        stream_error = Some(MediaError::Decode(format!(
                            "failed to read video packet: {err}"
                        )));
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
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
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
                match self.drain_frames(target, fps_fallback_us, &mut candidate, stats) {
                    Ok(DrainOutcome::Stopped) | Ok(DrainOutcome::NeedInput) => {}
                    Ok(DrainOutcome::Flushed) => self.eof = true,
                    Err(err) => stream_error = Some(err),
                }
            }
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
            if last_pts <= target {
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
        if let Err(err) = self.format.seek(self.stream_index, seek_ts, flags) {
            tracing::debug!(
                error = %err,
                "seek to keyframe failed; rewinding to stream start"
            );
            self.seek_to_start(stats);
            return true;
        }
        false
    }

    fn seek_to_timestamp(&mut self, target_us: TimeUs, stats: &mut DecodeStats) -> bool {
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        // Microsecond timestamps are rounded from stream ticks; +1 us avoids landing one tick
        // before the intended keyframe when AVSEEK_FLAG_BACKWARD snaps to the previous GOP.
        let seek_ts = seek_target_ts(
            self.base_us,
            self.time_base,
            target_us.max(0).saturating_add(1),
        );
        stats.seeks = stats.seeks.saturating_add(1);
        if let Err(err) = self.format.seek(self.stream_index, seek_ts, flags) {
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
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        stats.seeks = stats.seeks.saturating_add(1);
        if self
            .format
            .seek(self.stream_index, self.seek_start_ts, flags)
            .is_err()
        {
            let fallback = if self.seek_start_ts != self.base_stream_ts {
                self.base_stream_ts
            } else {
                0
            };
            stats.seeks = stats.seeks.saturating_add(1);
            let _ = self.format.seek(self.stream_index, fallback, flags);
        }
    }

    /// Drains decoded frames from the decoder. Returns `true` once the frame after the target
    /// timestamp has been seen (stored as lookahead) or the decoder is flushed.
    fn drain_frames(
        &mut self,
        target_us: TimeUs,
        fps_fallback_us: i64,
        candidate: &mut Option<(AVFrame, TimeUs)>,
        stats: &mut DecodeStats,
    ) -> Result<DrainOutcome, MediaError> {
        let mut consecutive_errors = 0u8;
        loop {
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

                    if pts_us > target_us {
                        if candidate.is_none() {
                            let has_previous = self
                                .last_frame
                                .as_ref()
                                .is_some_and(|(_, last_pts)| *last_pts <= target_us);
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
    let mut decoder =
        open_video_decoder(&codec, &codecpar, time_base, false, &mut hw_devices, &[])?.context;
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
