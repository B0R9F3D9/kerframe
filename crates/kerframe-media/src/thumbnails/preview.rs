//! Strict I-frame keyframe decoding, tile rendering and preview frame extraction.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use kerframe_core::{ColorMetadata, TimeUs};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::contract::MediaError;
use crate::index::select_video_stream;
use crate::paths::open_media_input;
use crate::util::{
    base_stream_ts, container_base_us, normalized_pts_us, seek_target_ts, stream_start_us,
    stream_ts_to_us, tick_us,
};
use crate::video::frame_convert::RgbaScaler;
use crate::video::hwaccel::open_cpu_video_decoder_single_thread;

use super::{
    MAX_KEYFRAMES_SCAN_PER_SEEK, MAX_PACKET_SCAN_PER_KEYFRAME, THUMBNAIL_BYTES, THUMBNAIL_HEIGHT,
    THUMBNAIL_WIDTH, cancelled_error,
};

struct DecoderStreamInfo {
    index: i32,
    time_base: AVRational,
    base_us: TimeUs,
    base_stream_ts: i64,
    seek_start_ts: i64,
    video_delay: i32,
}

pub(super) struct KeyframeDecoder {
    format: AVFormatContextInput,
    decoder: AVCodecContext,
    stream: DecoderStreamInfo,
    strict_iframe: bool,
    scaler: RgbaScaler,
}

impl KeyframeDecoder {
    pub(super) fn open(
        path: &Path,
        requested_stream: Option<u32>,
        strict_iframe: bool,
    ) -> Result<Self, MediaError> {
        let format = open_media_input(path)?;
        Self::from_format(path, format, requested_stream, strict_iframe)
    }

    pub(super) fn from_format(
        path: &Path,
        mut format: AVFormatContextInput,
        requested_stream: Option<u32>,
        strict_iframe: bool,
    ) -> Result<Self, MediaError> {
        let format_start_time = format.start_time;
        let (
            index,
            time_base,
            codec_id,
            codecpar,
            base_us,
            base_stream_ts_value,
            seek_start_ts,
            video_delay,
        ) = {
            let streams = format.streams();
            let picked = match requested_stream {
                Some(wanted) => streams.iter().find(|stream| {
                    u32::try_from(stream.index).ok() == Some(wanted)
                        && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO
                }),
                None => select_video_stream(streams),
            };
            let Some(stream) = picked else {
                return Err(MediaError::Decode(format!(
                    "{} has no matching video stream",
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
            let video_delay = codecpar.video_delay;
            (
                stream.index,
                time_base,
                codecpar.codec_id,
                codecpar,
                base_us,
                base_ts,
                seek_start_ts,
                video_delay,
            )
        };
        let codec = AVCodec::find_decoder(codec_id).ok_or_else(|| {
            MediaError::Unsupported(format!(
                "no FFmpeg video decoder for codec id {codec_id} in {}",
                path.display()
            ))
        })?;
        let mut decoder = open_cpu_video_decoder_single_thread(&codec, &codecpar, time_base)
            .map_err(|error| MediaError::Decode(format!("thumbnail decoder open: {error}")))?;
        if strict_iframe {
            // SAFETY: `decoder` is an owned, opened AVCodecContext not shared across threads;
            // FFmpeg reads skip_frame when packets are submitted.
            unsafe {
                (*decoder.as_mut_ptr()).skip_frame = ffi::AVDISCARD_NONKEY;
            }
        }
        for candidate in format.streams_mut() {
            if candidate.index != index {
                candidate.set_discard(ffi::AVDISCARD_ALL);
            }
        }
        Ok(Self {
            format,
            decoder,
            stream: DecoderStreamInfo {
                index,
                time_base,
                base_us,
                base_stream_ts: base_stream_ts_value,
                seek_start_ts,
                video_delay,
            },
            strict_iframe,
            scaler: RgbaScaler::new(),
        })
    }

    fn seek_for_iframe(&mut self, expected_pts_us: TimeUs) -> Result<(), MediaError> {
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        let seek_ts = if expected_pts_us <= 0 && self.stream.seek_start_ts < 0 {
            self.stream.seek_start_ts
        } else {
            seek_target_ts(
                self.stream.base_us,
                self.stream.time_base,
                expected_pts_us.saturating_add(1),
            )
        };
        if self.format.seek(self.stream.index, seek_ts, flags).is_err() {
            let fallback = if self.stream.seek_start_ts != self.stream.base_stream_ts {
                self.stream.base_stream_ts
            } else {
                0
            };
            self.format
                .seek(self.stream.index, fallback, flags)
                .map_err(|error| {
                    MediaError::Decode(format!("thumbnail keyframe seek failed: {error}"))
                })?;
        }
        Ok(())
    }

    fn receive_iframe_frame(&mut self, cancel: &AtomicBool) -> Result<Option<AVFrame>, MediaError> {
        let Some(frame) = self.receive_frame(cancel)? else {
            let drain_sent = self.decoder.send_packet(None).is_ok();
            let drained = if drain_sent {
                self.receive_frame(cancel)?
            } else {
                None
            };
            // Never leave the decoder in EOF/drain state before scanning more packets.
            self.decoder.flush_buffers();
            return Ok(drained);
        };
        Ok(Some(frame))
    }

    pub(super) fn decode_iframe(
        &mut self,
        expected_pts_us: TimeUs,
        color: ColorMetadata,
        rotation_deg: i32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, MediaError> {
        if !self.strict_iframe {
            return Err(MediaError::Decode(
                "thumbnail decoder is not configured for I-frame decoding".to_owned(),
            ));
        }
        self.seek_for_iframe(expected_pts_us)?;
        self.decoder.flush_buffers();
        let tick = tick_us(
            i64::from(self.stream.time_base.num),
            i64::from(self.stream.time_base.den),
        );
        let tolerance = tick.saturating_mul(2).saturating_add(2);
        let mut packets_scanned = 0usize;
        let mut prior_keyframes = 0usize;
        'packets: loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            let packet = match self.format.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "thumbnail packet read failed");
                    return Err(MediaError::Decode(format!(
                        "thumbnail packet read failed: {error}"
                    )));
                }
            };
            if packet.stream_index != self.stream.index {
                continue;
            }
            packets_scanned = packets_scanned.saturating_add(1);
            if packets_scanned > MAX_PACKET_SCAN_PER_KEYFRAME {
                return Err(MediaError::Decode(
                    "thumbnail keyframe scan exceeded packet budget".to_owned(),
                ));
            }
            if i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) == 0 {
                continue;
            }
            let packet_pts = packet_timestamp_us(&packet, &self.stream);
            if let Some(pts) = packet_pts
                && pts.saturating_add(tolerance) < expected_pts_us
            {
                prior_keyframes = prior_keyframes.saturating_add(1);
                if prior_keyframes > MAX_KEYFRAMES_SCAN_PER_SEEK {
                    return Err(MediaError::Decode(format!(
                        "could not seek near keyframe {expected_pts_us}us"
                    )));
                }
                continue;
            }
            let mut frame_retries = 0u8;
            let sent = loop {
                match self.decoder.send_packet(Some(&packet)) {
                    Ok(()) => break true,
                    Err(RsmpegError::DecoderFullError) => {
                        frame_retries = frame_retries.saturating_add(1);
                        if frame_retries > 16 {
                            return Err(MediaError::Decode(
                                "thumbnail decoder did not accept keyframe packet".to_owned(),
                            ));
                        }
                        match self.receive_frame(cancel)? {
                            Some(frame) => {
                                if let Some(tile) = self.frame_candidate(
                                    &frame,
                                    expected_pts_us,
                                    tolerance,
                                    color,
                                    rotation_deg,
                                )? {
                                    return Ok(tile);
                                }
                            }
                            None => self.decoder.flush_buffers(),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "thumbnail keyframe packet rejected");
                        break false;
                    }
                }
            };
            if !sent {
                continue 'packets;
            }
            let Some(frame) = self.receive_iframe_frame(cancel)? else {
                continue 'packets;
            };
            if let Some(tile) =
                self.frame_candidate(&frame, expected_pts_us, tolerance, color, rotation_deg)?
            {
                return Ok(tile);
            }
        }
        Err(MediaError::Decode(format!(
            "no I-frame decoded near {expected_pts_us}us"
        )))
    }

    fn frame_candidate(
        &mut self,
        frame: &AVFrame,
        expected_pts_us: TimeUs,
        tolerance: TimeUs,
        color: ColorMetadata,
        rotation_deg: i32,
    ) -> Result<Option<Vec<u8>>, MediaError> {
        if frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0 {
            tracing::warn!(
                pts_us = expected_pts_us,
                "thumbnail frame reported corrupt flags; skipping"
            );
            return Err(MediaError::Decode(
                "thumbnail keyframe marked corrupt".to_owned(),
            ));
        }
        let frame_pts = frame_timestamp_us(frame, &self.stream, expected_pts_us);
        if self.strict_iframe && frame_pts.saturating_add(tolerance) < expected_pts_us {
            return Ok(None);
        }
        if self.strict_iframe && frame_pts > expected_pts_us.saturating_add(tolerance) {
            return Err(MediaError::Decode(format!(
                "thumbnail seek landed on later keyframe at {frame_pts}us instead of {expected_pts_us}us"
            )));
        }
        render_tile_from_av_frame(&mut self.scaler, frame, color, rotation_deg).map(Some)
    }

    pub(super) fn decode_still(
        &mut self,
        color: ColorMetadata,
        rotation_deg: i32,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, MediaError> {
        let mut packets = 0usize;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            let packet = match self.format.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    return Err(MediaError::Decode(format!(
                        "thumbnail image packet read failed: {error}"
                    )));
                }
            };
            if packet.stream_index != self.stream.index {
                continue;
            }
            packets = packets.saturating_add(1);
            if packets > 64 {
                break;
            }
            if self.decoder.send_packet(Some(&packet)).is_err() {
                continue;
            }
            if let Some(frame) = self.receive_frame(cancel)? {
                return self.render_still_frame(&frame, color, rotation_deg);
            }
        }
        let _ = self.decoder.send_packet(None);
        if let Some(frame) = self.receive_frame(cancel)? {
            return self.render_still_frame(&frame, color, rotation_deg);
        }
        Err(MediaError::Decode(
            "no thumbnail image frame decoded".to_owned(),
        ))
    }

    fn render_still_frame(
        &mut self,
        frame: &AVFrame,
        color: ColorMetadata,
        rotation_deg: i32,
    ) -> Result<Vec<u8>, MediaError> {
        if frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0 {
            tracing::warn!("thumbnail image frame reported corrupt flags; skipping");
            return Err(MediaError::Decode(
                "thumbnail image frame marked corrupt".to_owned(),
            ));
        }
        render_tile_from_av_frame(&mut self.scaler, frame, color, rotation_deg)
    }

    fn receive_frame(&mut self, cancel: &AtomicBool) -> Result<Option<AVFrame>, MediaError> {
        let mut errors = 0u8;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_error());
            }
            match self.decoder.receive_frame() {
                Ok(frame) => return Ok(Some(frame)),
                Err(RsmpegError::DecoderDrainError) | Err(RsmpegError::DecoderFlushedError) => {
                    return Ok(None);
                }
                Err(error) => {
                    errors = errors.saturating_add(1);
                    if errors >= 16 {
                        return Err(MediaError::Decode(format!(
                            "thumbnail receive_frame failed: {error}"
                        )));
                    }
                }
            }
        }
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

fn packet_timestamp_us(packet: &AVPacket, stream: &DecoderStreamInfo) -> Option<TimeUs> {
    let timestamp = if packet.pts != ffi::AV_NOPTS_VALUE {
        packet.pts
    } else if packet.dts != ffi::AV_NOPTS_VALUE && stream.video_delay == 0 {
        packet.dts
    } else {
        return None;
    };
    let raw = stream_ts_to_us(timestamp, stream.time_base);
    Some(normalized_pts_us(raw, stream.base_us))
}

fn frame_timestamp_us(frame: &AVFrame, stream: &DecoderStreamInfo, fallback: TimeUs) -> TimeUs {
    let raw = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    if raw == ffi::AV_NOPTS_VALUE {
        fallback
    } else {
        normalized_pts_us(stream_ts_to_us(raw, stream.time_base), stream.base_us)
    }
}

fn rotation_quarters(rotation_deg: i32) -> u32 {
    let degrees = rotation_deg.rem_euclid(360);
    match degrees {
        45..=134 => 1,
        135..=224 => 2,
        225..=315 => 3,
        _ => 0,
    }
}

fn composite_rgba_over_black(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if pixel[3] == 255 {
            continue;
        }
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
        pixel[3] = 255;
    }
}

fn rotate_rgba_quarter_turns(
    src: Vec<u8>,
    width: u32,
    height: u32,
    quarters: u32,
) -> Result<Vec<u8>, MediaError> {
    let quarters = quarters & 3;
    let width_usize = usize::try_from(width)
        .map_err(|_| MediaError::Decode("thumbnail width overflow".to_owned()))?;
    let height_usize = usize::try_from(height)
        .map_err(|_| MediaError::Decode("thumbnail height overflow".to_owned()))?;
    let expected = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| MediaError::Decode("thumbnail dimensions overflow".to_owned()))?;
    if src.len() != expected {
        return Err(MediaError::Decode(format!(
            "thumbnail buffer has {} bytes, expected {expected}",
            src.len()
        )));
    }
    if quarters == 0 {
        return Ok(src);
    }
    let (dst_w, dst_h) = if quarters % 2 == 1 {
        (height_usize, width_usize)
    } else {
        (width_usize, height_usize)
    };
    let mut dst = vec![0u8; expected];
    for y in 0..height_usize {
        for x in 0..width_usize {
            let (dx, dy) = match quarters {
                1 => (y, width_usize - 1 - x),
                2 => (width_usize - 1 - x, height_usize - 1 - y),
                3 => (height_usize - 1 - y, x),
                _ => (x, y),
            };
            let src_offset = (y * width_usize + x) * 4;
            let dst_offset = (dy * dst_w + dx) * 4;
            dst[dst_offset..dst_offset + 4].copy_from_slice(&src[src_offset..src_offset + 4]);
        }
    }
    debug_assert_eq!(dst.len(), dst_w.saturating_mul(dst_h).saturating_mul(4));
    Ok(dst)
}

fn render_tile_from_av_frame(
    scaler: &mut RgbaScaler,
    frame: &AVFrame,
    color: ColorMetadata,
    rotation_deg: i32,
) -> Result<Vec<u8>, MediaError> {
    let width = u32::try_from(frame.width)
        .ok()
        .filter(|width| *width > 0)
        .ok_or_else(|| MediaError::Decode("thumbnail frame has invalid width".to_owned()))?;
    let height = u32::try_from(frame.height)
        .ok()
        .filter(|height| *height > 0)
        .ok_or_else(|| MediaError::Decode("thumbnail frame has invalid height".to_owned()))?;
    let quarters = rotation_quarters(rotation_deg);
    let aspect = if quarters % 2 == 1 {
        f64::from(height) / f64::from(width)
    } else {
        f64::from(width) / f64::from(height)
    };
    let tile_aspect = f64::from(THUMBNAIL_WIDTH) / f64::from(THUMBNAIL_HEIGHT);
    let (fit_w, fit_h) = if aspect >= tile_aspect {
        (
            THUMBNAIL_WIDTH,
            ((f64::from(THUMBNAIL_WIDTH) / aspect).round() as u32).clamp(1, THUMBNAIL_HEIGHT),
        )
    } else {
        (
            ((f64::from(THUMBNAIL_HEIGHT) * aspect).round() as u32).clamp(1, THUMBNAIL_WIDTH),
            THUMBNAIL_HEIGHT,
        )
    };
    let (scale_w, scale_h) = if quarters % 2 == 1 {
        (fit_h, fit_w)
    } else {
        (fit_w, fit_h)
    };
    let mut scaled = scaler.scale(frame, scale_w, scale_h, color)?;
    composite_rgba_over_black(&mut scaled);
    let upright = rotate_rgba_quarter_turns(scaled, scale_w, scale_h, quarters)?;
    if fit_w == THUMBNAIL_WIDTH && fit_h == THUMBNAIL_HEIGHT {
        return Ok(upright);
    }
    let mut tile = vec![0u8; THUMBNAIL_BYTES];
    for pixel in tile.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[0, 0, 0, 255]);
    }
    let offset_x = (THUMBNAIL_WIDTH - fit_w) / 2;
    let offset_y = (THUMBNAIL_HEIGHT - fit_h) / 2;
    let row_len = fit_w as usize * 4;
    let tile_stride = THUMBNAIL_WIDTH as usize * 4;
    for (row_index, row) in upright.chunks_exact(row_len).enumerate() {
        let dst_start = (offset_y as usize + row_index) * tile_stride + offset_x as usize * 4;
        let dst_end = dst_start + row_len;
        let Some(dst) = tile.get_mut(dst_start..dst_end) else {
            return Err(MediaError::Decode(
                "thumbnail letterbox bounds overflow".to_owned(),
            ));
        };
        dst.copy_from_slice(row);
    }
    Ok(tile)
}

/// Decodes a dedicated preview frame as upright RGBA.
///
/// `fast` selects the first decodable I-frame near `target`. Otherwise the exact frame covering
/// `target` is decoded. Output is capped to `max_width x max_height` without upscaling and never
/// comes from the filmstrip atlas.
pub fn preview_rgba(
    path: &Path,
    metadata: &kerframe_core::AssetMetadata,
    target: TimeUs,
    fast: bool,
    max_width: u32,
    max_height: u32,
    cancel: &AtomicBool,
) -> Result<(u32, u32, Vec<u8>), MediaError> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_error());
    }
    let mut decoder = KeyframeDecoder::open(path, None, fast)?;
    decoder.preview_rgba(metadata, target, fast, max_width, max_height, cancel)
}

impl KeyframeDecoder {
    fn seek_preview(&mut self, target: TimeUs) -> Result<(), MediaError> {
        if target <= 0 {
            return Ok(());
        }
        let seek_ts = seek_target_ts(self.stream.base_us, self.stream.time_base, target);
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        self.format
            .seek(self.stream.index, seek_ts, flags)
            .map_err(|error| MediaError::Decode(format!("preview seek failed: {error}")))?;
        self.decoder.flush_buffers();
        Ok(())
    }

    fn finish_preview_frame(
        &mut self,
        frame: &AVFrame,
        metadata: &kerframe_core::AssetMetadata,
        max_width: u32,
        max_height: u32,
    ) -> Result<(u32, u32, Vec<u8>), MediaError> {
        let quarters = rotation_quarters(metadata.rotation_deg);
        let (mut width, mut height) = (frame.width as u32, frame.height as u32);
        if quarters % 2 == 1 {
            std::mem::swap(&mut width, &mut height);
        }
        let max_width = f64::from(max_width.max(1));
        let max_height = f64::from(max_height.max(1));
        let scale = (max_width / f64::from(width))
            .min(max_height / f64::from(height))
            .min(1.0);
        let (width, height) = (
            ((f64::from(width) * scale).round() as u32).max(1),
            ((f64::from(height) * scale).round() as u32).max(1),
        );
        let (scaled_width, scaled_height) = if quarters % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        };
        let mut bytes = self
            .scaler
            .scale(frame, scaled_width, scaled_height, metadata.color)?;
        composite_rgba_over_black(&mut bytes);
        let rotated = rotate_rgba_quarter_turns(bytes, scaled_width, scaled_height, quarters)?;
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| MediaError::Decode("preview dimensions overflow".to_owned()))?;
        if width == 0 || height == 0 || rotated.len() != expected {
            return Err(MediaError::Decode(format!(
                "preview frame buffer has {} bytes, expected {expected}",
                rotated.len()
            )));
        }
        Ok((width, height, rotated))
    }

    fn preview_rgba(
        &mut self,
        metadata: &kerframe_core::AssetMetadata,
        target: TimeUs,
        fast: bool,
        max_width: u32,
        max_height: u32,
        cancel: &AtomicBool,
    ) -> Result<(u32, u32, Vec<u8>), MediaError> {
        self.scaler.set_fast_filter();
        self.seek_preview(target)?;
        let mut best: Option<AVFrame> = None;
        let mut consecutive_packet_errors = 0u8;
        'decode: loop {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
            let packet = match self.format.read_packet() {
                Ok(Some(packet)) => Some(packet),
                Ok(None) => None,
                Err(error) => {
                    return Err(MediaError::Decode(format!(
                        "preview packet read failed: {error}"
                    )));
                }
            };
            let Some(packet) = packet else {
                let _ = self.decoder.send_packet(None);
                let (_, done) = self.drain_preview_frames(target, fast, cancel, &mut best)?;
                if done {
                    break 'decode;
                }
                break;
            };
            if packet.stream_index != self.stream.index {
                continue;
            }
            if fast && i64::from(packet.flags) & i64::from(ffi::AV_PKT_FLAG_KEY) == 0 {
                continue;
            }
            let mut retries = 0u8;
            loop {
                match self.decoder.send_packet(Some(&packet)) {
                    Ok(()) => {
                        consecutive_packet_errors = 0;
                        break;
                    }
                    Err(RsmpegError::DecoderFullError) => {
                        let (_, done) =
                            self.drain_preview_frames(target, fast, cancel, &mut best)?;
                        if done {
                            break 'decode;
                        }
                        retries = retries.saturating_add(1);
                        if retries > 64 {
                            return Err(MediaError::Decode(
                                "preview decoder stayed full while resending packet".to_owned(),
                            ));
                        }
                    }
                    Err(error) => {
                        consecutive_packet_errors = consecutive_packet_errors.saturating_add(1);
                        if consecutive_packet_errors >= 16 {
                            return Err(MediaError::Decode(format!(
                                "preview packet rejected 16 times in a row: {error}"
                            )));
                        }
                        continue 'decode;
                    }
                }
            }
            let (valid, done) = self.drain_preview_frames(target, fast, cancel, &mut best)?;
            if done {
                break 'decode;
            }
            if fast && !valid {
                let _ = self.decoder.send_packet(None);
                let (valid_after_drain, done) =
                    self.drain_preview_frames(target, fast, cancel, &mut best)?;
                if done {
                    break 'decode;
                }
                if !valid_after_drain {
                    // Corrupt or empty keyframe: reset decoder state and continue scanning for the
                    // next keyframe packet without walking through the rest of this GOP.
                    self.decoder.flush_buffers();
                }
            }
        }
        let frame =
            best.ok_or_else(|| MediaError::Decode("no preview frame decoded".to_owned()))?;
        if frame.width <= 0 || frame.height <= 0 || cancel.load(Ordering::Acquire) {
            return if cancel.load(Ordering::Acquire) {
                Err(cancelled_error())
            } else {
                Err(MediaError::Decode(
                    "preview frame has invalid dimensions".to_owned(),
                ))
            };
        }
        self.finish_preview_frame(&frame, metadata, max_width, max_height)
    }

    fn drain_preview_frames(
        &mut self,
        target: TimeUs,
        fast: bool,
        cancel: &AtomicBool,
        best: &mut Option<AVFrame>,
    ) -> Result<(bool, bool), MediaError> {
        let mut valid = false;
        while let Some(frame) = self.receive_frame(cancel)? {
            if corrupt_frame(&frame) {
                continue;
            }
            valid = true;
            let pts = frame_timestamp_us(&frame, &self.stream, target);
            if pts > target && best.is_some() {
                return Ok((valid, true));
            }
            *best = Some(frame);
            if fast || pts >= target {
                return Ok((valid, true));
            }
        }
        Ok((valid, false))
    }
}

fn corrupt_frame(frame: &AVFrame) -> bool {
    frame.flags & (ffi::AV_FRAME_FLAG_CORRUPT as i32) != 0 || frame.decode_error_flags != 0
}

#[cfg(test)]
mod tests {
    use super::{composite_rgba_over_black, rotate_rgba_quarter_turns, rotation_quarters};

    #[test]
    fn thumbnail_rotation_quarters_and_composite_over_black() {
        assert_eq!(rotation_quarters(0), 0);
        assert_eq!(rotation_quarters(90), 1);
        assert_eq!(rotation_quarters(180), 2);
        assert_eq!(rotation_quarters(270), 3);
        assert_eq!(rotation_quarters(-90), 3);
        let src = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // [red, green] 2×1
        ];
        let rotated = rotate_rgba_quarter_turns(src, 2, 1, 1).expect("rotate");
        assert_eq!(rotated, vec![0, 255, 0, 255, 255, 0, 0, 255]);
        let mut pixel = vec![100, 200, 50, 128];
        composite_rgba_over_black(&mut pixel);
        assert_eq!(pixel, vec![50, 100, 25, 255]);
    }
}
