//! `rsmpeg` audio decoding into planar `f32` PCM (`AudioChunk`) for `kerframe-audio`,
//! `.peaks` generation and tests.
//!
//! Streams are selected by their real `ffprobe` `stream_index` (`AudioParams.stream_index`).
//! Decoded frames are converted to planar `f32` at the source sample rate and channel count
//! through a cached `libswresample` context (`SwrContext` keyed by input sample format, sample
//! rate and channel layout). All streams of a container are normalized against one shared
//! container time base (see the internal `timeline` module). A mid-stream sample-rate/channel-layout change
//! returns a typed [`MediaError::Decode`] instead of silently appending mismatched samples.
//! Requested chunks are aligned to `start_us` (leading gaps from coarse seeks are filled with
//! silence, and decoding restarts from the beginning if a seek jumped past the requested start).
//! Error paths log and return [`MediaError`]; nothing in this module panics on corrupt media.
//!
//! ```no_run
//! use std::path::Path;
//! use kerframe_media::{asset_from_probe, decode_audio_chunk, probe_file};
//! use kerframe_core::AssetId;
//!
//! let source = Path::new("music.wav");
//! let asset = asset_from_probe(
//!     AssetId::from("a1"),
//!     source,
//!     Path::new("."),
//!     &probe_file(source)?,
//! );
//! let chunk = decode_audio_chunk(&asset, 0, 0, 500_000)?;
//! assert!(chunk.channels > 0);
//! # Ok::<(), kerframe_media::MediaError>(())
//! ```
#![expect(
    unsafe_code,
    reason = "audio packet/frame decoding and swresample FFI are isolated in kerframe-media"
)]

use std::num::NonZeroUsize;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use kerframe_core::{Asset, TimeUs, round_i128, us_to_sample};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters};
use rsmpeg::avutil::{AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swresample::SwrContext;

use crate::contract::MediaError;
use crate::paths::{ensure_online, open_media_input, resolve_asset_file_in};
use crate::timeline::{
    DecodeStats, base_stream_ts, container_base_us, seek_target_ts, stream_start_us,
};

/// Decoded planar `f32` PCM block of one audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    /// Contiguous channel planes; the total length is `channels * channel_stride`.
    pub samples: Arc<[f32]>,
    /// Number of frames per channel.
    pub channel_stride: usize,
    /// Requested chunk start timestamp in microseconds (normalized to the container timeline,
    /// clamped to `>= 0`). Returned samples are aligned to this timestamp.
    pub start_us: TimeUs,
}

impl AudioChunk {
    /// Returns the samples of one zero-based channel, or `None` if it is out of range.
    #[must_use]
    pub fn channel(&self, index: usize) -> Option<&[f32]> {
        if index >= usize::from(self.channels) {
            return None;
        }
        let start = index.checked_mul(self.channel_stride)?;
        self.samples
            .get(start..start.checked_add(self.channel_stride)?)
    }
}

/// One converted audio frame emitted by [`decode_audio_frames`].
pub(crate) struct PcmFrame {
    samples: Vec<f32>,
    channel_stride: NonZeroUsize,
    frame_count: usize,
    pub sample_rate: u32,
    pub channels: u16,
    /// Start position of the frame in samples at `sample_rate`, relative to normalized time 0.
    pub start_sample: i64,
}

impl PcmFrame {
    pub(crate) fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// FFmpeg may write fewer samples than the reserved stride; expose only valid samples.
    pub(crate) fn planes(&self) -> impl ExactSizeIterator<Item = &[f32]> {
        self.samples
            .chunks_exact(self.channel_stride.get())
            .map(|plane| &plane[..self.frame_count])
    }
}

/// Source format parameters of the selected audio stream.
pub(crate) struct AudioStreamParams {
    pub sample_rate: u32,
    pub channels: u32,
}

/// Decodes planar `f32` PCM at the source sample rate and channel count.
/// The half-open interval starts at `max(start_us, 0)`; its end is that start plus
/// `duration_us`. Both bounds are rounded to absolute samples.
///
/// Returns [`MediaError::AudioStreamNotFound`] if the real stream index is not an audio stream.
/// If the interval extends past end-of-stream, only the available samples are returned.
/// An interval containing no samples returns an empty chunk with the stream format and
/// the clamped start timestamp.
pub fn decode_audio_chunk(
    asset: &Asset,
    stream_index: u32,
    start_us: TimeUs,
    duration_us: TimeUs,
) -> Result<AudioChunk, MediaError> {
    decode_audio_chunk_in(asset, None, stream_index, start_us, duration_us)
}

/// Project-dir-aware variant of [`decode_audio_chunk`].
pub fn decode_audio_chunk_in(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    start_us: TimeUs,
    duration_us: TimeUs,
) -> Result<AudioChunk, MediaError> {
    let mut stats = DecodeStats::default();
    decode_audio_chunk_in_with_stats(
        asset,
        project_dir,
        stream_index,
        start_us,
        duration_us,
        &mut stats,
    )
}

/// Internal engine entry point that accumulates decode statistics.
pub(crate) fn decode_audio_chunk_in_with_stats(
    asset: &Asset,
    project_dir: Option<&Path>,
    stream_index: u32,
    start_us: TimeUs,
    duration_us: TimeUs,
    stats: &mut DecodeStats,
) -> Result<AudioChunk, MediaError> {
    ensure_online(asset)?;
    let path = resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))?;
    let requested_start = start_us.max(0);
    let requested_end = requested_start.saturating_add(duration_us.max(0));
    let is_empty = |rate| known_empty_sample_range(requested_start, requested_end, rate);
    let may_be_empty = asset
        .metadata
        .audio_streams
        .iter()
        .find(|stream| stream.stream_index == stream_index)
        .is_some_and(|stream| is_empty(stream.sample_rate));
    if duration_us <= 0 || may_be_empty {
        // Probe metadata is only a hint. The decoder's actual rate can differ with
        // implicit AAC SBR; check the decoded format before skipping the seek.
        let (params, _) = decode_audio_frames_attempt(&path, stream_index, 0, false, None, stats)?;
        if duration_us <= 0 || is_empty(params.sample_rate) {
            return Ok(AudioChunk {
                sample_rate: params.sample_rate,
                channels: u16::try_from(params.channels).unwrap_or(0),
                samples: Arc::from([]),
                channel_stride: 0,
                start_us: requested_start,
            });
        }
    }
    let mut sample_rate = 0;
    let mut channels = 0;
    let mut planes: Vec<Vec<f32>> = Vec::new();
    let mut target_start = 0i64;
    let mut target_end = 0i64;
    let mut covered_until = 0i64;
    let params = decode_audio_frames_with_stats(
        &path,
        stream_index,
        requested_start,
        &mut |frame| {
            if frame.channels == 0 || frame.sample_rate == 0 {
                return Ok(true);
            }
            if channels == 0 {
                sample_rate = frame.sample_rate;
                channels = frame.channels;
                planes.resize_with(usize::from(channels), Vec::new);
                target_start = us_to_sample(requested_start, sample_rate);
                target_end = us_to_sample(requested_end, sample_rate);
                covered_until = target_start;
            } else if frame.channels != channels || frame.sample_rate != sample_rate {
                return Err(audio_format_changed_error(
                    sample_rate,
                    channels,
                    frame.sample_rate,
                    frame.channels,
                ));
            }
            let frame_start = i128::from(frame.start_sample);
            let frame_end = frame_start + frame.frame_count() as i128;

            // Fill any leading gap (coarse seek or delayed stream start) with silence so the
            // returned chunk remains aligned to the requested start timestamp.
            if frame_start > i128::from(covered_until) {
                let gap_end = frame_start.min(i128::from(target_end));
                if gap_end > i128::from(covered_until) {
                    let gap_frames = sample_count(gap_end - i128::from(covered_until))?;
                    for plane in &mut planes {
                        plane.try_reserve(gap_frames).map_err(|err| {
                            MediaError::Decode(format!("cannot buffer audio silence: {err}"))
                        })?;
                        plane.resize(plane.len() + gap_frames, 0.0);
                    }
                    covered_until = i64::try_from(gap_end).unwrap_or(target_end);
                }
            }
            if covered_until >= target_end {
                return Ok(false);
            }
            let overlap_start = frame_start
                .max(i128::from(covered_until))
                .max(i128::from(target_start));
            let overlap_end = frame_end.min(i128::from(target_end));
            if overlap_end > overlap_start {
                let offset_frames = sample_count(overlap_start - frame_start)?;
                let overlap_frames = sample_count(overlap_end - overlap_start)?;
                let slice_end = offset_frames
                    .checked_add(overlap_frames)
                    .ok_or_else(|| MediaError::Decode("audio slice overflow".to_owned()))?;
                let frame_planes = frame.planes();
                if frame_planes.len() != planes.len() {
                    return Err(MediaError::Decode(
                        "decoded audio plane count mismatch".to_owned(),
                    ));
                }
                for (plane, incoming) in planes.iter_mut().zip(frame_planes) {
                    let slice = incoming.get(offset_frames..slice_end).ok_or_else(|| {
                        MediaError::Decode(
                            "decoded audio plane has inconsistent sample count".to_owned(),
                        )
                    })?;
                    plane.try_reserve(slice.len()).map_err(|err| {
                        MediaError::Decode(format!("cannot buffer decoded audio: {err}"))
                    })?;
                    plane.extend_from_slice(slice);
                }
                covered_until = i64::try_from(overlap_end).unwrap_or(target_end);
            }
            Ok(covered_until < target_end)
        },
        stats,
    )?;
    if channels == 0 {
        sample_rate = params.sample_rate;
        channels = u16::try_from(params.channels).unwrap_or(0);
    }
    let (samples, channel_stride) = pack_audio_planes(planes)?;
    Ok(AudioChunk {
        sample_rate,
        channels,
        samples,
        channel_stride,
        start_us: requested_start,
    })
}

fn known_empty_sample_range(start_us: TimeUs, end_us: TimeUs, rate: u32) -> bool {
    rate > 0 && us_to_sample(start_us, rate) == us_to_sample(end_us, rate)
}

fn sample_count(value: i128) -> Result<usize, MediaError> {
    usize::try_from(value)
        .map_err(|_| MediaError::Decode("audio sample count does not fit in memory".to_owned()))
}

fn pack_audio_planes(mut planes: Vec<Vec<f32>>) -> Result<(Arc<[f32]>, usize), MediaError> {
    let stride = planes.first().map_or(0, Vec::len);
    if planes.iter().any(|plane| plane.len() != stride) {
        return Err(MediaError::Decode(
            "decoded audio plane lengths differ".to_owned(),
        ));
    }
    if planes.len() <= 1 {
        return Ok((planes.pop().unwrap_or_default().into(), stride));
    }
    let sample_count = stride
        .checked_mul(planes.len())
        .ok_or_else(|| MediaError::Decode("audio buffer size overflow".to_owned()))?;
    let mut packed = Vec::new();
    packed
        .try_reserve_exact(sample_count)
        .map_err(|err| MediaError::Decode(format!("cannot pack decoded audio: {err}")))?;
    for plane in planes {
        packed.extend_from_slice(&plane);
    }
    Ok((packed.into(), stride))
}

fn audio_format_changed_error(
    expected_rate: u32,
    expected_channels: u16,
    actual_rate: u32,
    actual_channels: u16,
) -> MediaError {
    MediaError::Decode(format!(
        "audio stream format changed mid-stream: expected {expected_rate} Hz/{expected_channels} channels, got {actual_rate} Hz/{actual_channels} channels"
    ))
}

fn check_stream_format(
    expected: &mut Option<(u32, u16)>,
    sample_rate: u32,
    channels: u16,
) -> Result<(), MediaError> {
    match *expected {
        None => {
            *expected = Some((sample_rate, channels));
            Ok(())
        }
        Some((rate, channel_count)) if rate == sample_rate && channel_count == channels => Ok(()),
        Some((rate, channel_count)) => Err(audio_format_changed_error(
            rate,
            channel_count,
            sample_rate,
            channels,
        )),
    }
}

type AudioFrameVisitor<'a> = dyn FnMut(PcmFrame) -> Result<bool, MediaError> + 'a;

/// Streams all decoded audio frames of `stream_index` (optionally seeking to `start_us`) through
/// `visit`. The callback returns `Ok(false)` to stop decoding early.
pub(crate) fn decode_audio_frames(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    visit: &mut AudioFrameVisitor<'_>,
) -> Result<AudioStreamParams, MediaError> {
    let mut stats = DecodeStats::default();
    decode_audio_frames_with_stats(path, stream_index, start_us, visit, &mut stats)
}

pub(crate) fn decode_audio_frames_with_stats(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    visit: &mut AudioFrameVisitor<'_>,
    stats: &mut DecodeStats,
) -> Result<AudioStreamParams, MediaError> {
    let start_us = start_us.max(0);
    if start_us > 0 {
        let (params, outcome) =
            decode_audio_frames_attempt(path, stream_index, start_us, true, Some(visit), stats)?;
        if outcome == AttemptOutcome::Overshot {
            tracing::debug!(
                path = %path.display(),
                start_us,
                "coarse audio seek landed after requested start; restarting from stream start"
            );
            let (params, _) = decode_audio_frames_attempt(
                path,
                stream_index,
                start_us,
                false,
                Some(visit),
                stats,
            )?;
            return Ok(params);
        }
        return Ok(params);
    }
    decode_audio_frames_attempt(path, stream_index, 0, false, Some(visit), stats)
        .map(|(params, _)| params)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttemptOutcome {
    Done,
    Overshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResamplerKey {
    format: i32,
    sample_rate: i32,
    layout: String,
    channels: i32,
}

#[derive(Default)]
struct ResamplerCache {
    key: Option<ResamplerKey>,
    context: Option<SwrContext>,
}

impl ResamplerCache {
    fn context_for(
        &mut self,
        key: ResamplerKey,
        output_layout: &ffi::AVChannelLayout,
        input_layout: &ffi::AVChannelLayout,
        sample_rate: i32,
        input_format: ffi::AVSampleFormat,
    ) -> Result<&mut SwrContext, MediaError> {
        if self.key.as_ref() != Some(&key) {
            let mut context = SwrContext::new(
                output_layout,
                ffi::AV_SAMPLE_FMT_FLTP,
                sample_rate,
                input_layout,
                input_format,
                sample_rate,
            )
            .map_err(|err| {
                MediaError::Decode(format!("failed to create swresample context: {err}"))
            })?;
            context.init().map_err(|err| {
                MediaError::Decode(format!("failed to init swresample context: {err}"))
            })?;
            self.context = Some(context);
            self.key = Some(key);
        }
        self.context
            .as_mut()
            .ok_or_else(|| MediaError::Decode("swresample context is unavailable".to_owned()))
    }
}

struct AudioSampleCursor {
    next_sample: i64,
    base_stream_ts: i64,
    started: bool,
}

impl AudioSampleCursor {
    fn place(&mut self, pts: i64, time_base: AVRational, sample_rate: u32, count: i32) -> i64 {
        let start = if pts == ffi::AV_NOPTS_VALUE {
            self.next_sample
        } else {
            pts_to_samples(
                pts.saturating_sub(self.base_stream_ts),
                time_base,
                sample_rate,
                self.started.then_some(self.next_sample),
            )
        };
        self.started = true;
        self.next_sample = start.saturating_add(i64::from(count));
        start
    }
}

struct DrainState {
    clock: AudioSampleCursor,
    resampler: ResamplerCache,
    expected_format: Option<(u32, u16)>,
    probed_format: Option<AudioStreamParams>,
    seek_used: bool,
    requested_start_us: TimeUs,
    overshot: bool,
}

fn decode_audio_frames_attempt(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    use_seek: bool,
    mut visit: Option<&mut AudioFrameVisitor<'_>>,
    stats: &mut DecodeStats,
) -> Result<(AudioStreamParams, AttemptOutcome), MediaError> {
    let mut format = open_media_input(path)?;
    let requested_index = i32::try_from(stream_index).unwrap_or(-1);
    let format_start_time = format.start_time;
    let (stream_idx, time_base, codec_id, codecpar, base_us, base_ts, seek_start_ts) = {
        let streams = format.streams();
        let Some(stream) = streams.iter().find(|stream| {
            stream.index == requested_index
                && stream.codecpar().codec_type == ffi::AVMEDIA_TYPE_AUDIO
        }) else {
            return Err(MediaError::AudioStreamNotFound(stream_index));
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
        let codecpar: AVCodecParameters = (*stream.codecpar()).clone();
        (
            stream.index,
            time_base,
            codecpar.codec_id,
            codecpar,
            base_us,
            base_ts,
            base_ts.min(stream_start_ts),
        )
    };
    let codec = AVCodec::find_decoder(codec_id).ok_or_else(|| {
        MediaError::Unsupported(format!(
            "no FFmpeg audio decoder for codec id {codec_id} in {}",
            path.display()
        ))
    })?;
    let mut decoder = AVCodecContext::new(&codec);
    decoder.apply_codecpar(&codecpar).map_err(|err| {
        MediaError::Decode(format!("failed to apply audio codec parameters: {err}"))
    })?;
    decoder.set_pkt_timebase(time_base);
    decoder
        .open(None)
        .map_err(|err| MediaError::Decode(format!("failed to open audio decoder: {err}")))?;
    let sample_rate = u32::try_from(codecpar.sample_rate)
        .ok()
        .filter(|rate| *rate > 0)
        .or_else(|| u32::try_from(decoder.sample_rate).ok().filter(|r| *r > 0))
        .unwrap_or(0);
    let channels = u32::try_from(codecpar.ch_layout.nb_channels)
        .ok()
        .filter(|channels| *channels > 0)
        .unwrap_or(0);
    let mut seek_used = false;
    let mut seek_ts = base_ts;
    if use_seek && start_us > 0 {
        let seek_us = start_us.saturating_sub(100_000).max(0);
        seek_ts = seek_target_ts(base_us, time_base, seek_us);
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        stats.seeks = stats.seeks.saturating_add(1);
        if let Err(err) = format.seek(stream_idx, seek_ts, flags) {
            tracing::debug!(
                path = %path.display(),
                error = %err,
                "audio seek failed; rewinding to stream start"
            );
            seek_ts = seek_start_ts;
            stats.seeks = stats.seeks.saturating_add(1);
            let _ = format.seek(stream_idx, seek_ts, flags);
        } else {
            seek_used = true;
        }
    }
    decoder.flush_buffers();
    let normalized_seek_ts = if seek_used {
        seek_ts.saturating_sub(base_ts)
    } else {
        0
    };
    let mut state = DrainState {
        clock: AudioSampleCursor {
            next_sample: if seek_used {
                pts_to_samples(normalized_seek_ts, time_base, sample_rate, None)
            } else {
                0
            },
            base_stream_ts: base_ts,
            started: false,
        },
        resampler: ResamplerCache::default(),
        expected_format: None,
        probed_format: None,
        seek_used,
        requested_start_us: start_us,
        overshot: false,
    };
    let mut stopped = false;
    while !stopped {
        let packet = match format.read_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(error = %err, "failed to read audio packet; treating as end of stream");
                break;
            }
        };
        if packet.stream_index != stream_idx {
            continue;
        }
        if let Err(err) = decoder.send_packet(Some(&packet)) {
            tracing::warn!(error = %err, "corrupt audio packet skipped");
            continue;
        }
        stopped = drain_audio_frames(&mut decoder, time_base, &mut state, &mut visit)?;
        if state.overshot {
            break;
        }
    }
    if !stopped && !state.overshot && decoder.send_packet(None).is_ok() {
        let _ = drain_audio_frames(&mut decoder, time_base, &mut state, &mut visit)?;
    }
    let outcome = if state.overshot {
        AttemptOutcome::Overshot
    } else {
        AttemptOutcome::Done
    };
    Ok((
        state.probed_format.unwrap_or(AudioStreamParams {
            sample_rate,
            channels,
        }),
        outcome,
    ))
}

fn drain_audio_frames(
    decoder: &mut AVCodecContext,
    time_base: AVRational,
    state: &mut DrainState,
    visit: &mut Option<&mut AudioFrameVisitor<'_>>,
) -> Result<bool, MediaError> {
    loop {
        match decoder.receive_frame() {
            Ok(frame) => {
                let Some(visit) = visit.as_mut() else {
                    if frame.nb_samples <= 0 {
                        continue;
                    }
                    let (sample_rate, channels) = decoded_audio_format(&frame)?;
                    state.probed_format = Some(AudioStreamParams {
                        sample_rate,
                        channels: u32::from(channels),
                    });
                    return Ok(true);
                };
                let first_frame = !state.clock.started;
                if let Some(pcm) =
                    convert_audio_frame(&frame, time_base, &mut state.clock, &mut state.resampler)?
                {
                    check_stream_format(&mut state.expected_format, pcm.sample_rate, pcm.channels)?;
                    if first_frame
                        && state.seek_used
                        && pcm.start_sample
                            > us_to_sample(state.requested_start_us, pcm.sample_rate)
                    {
                        state.overshot = true;
                        return Ok(true);
                    }
                    if !visit(pcm)? {
                        return Ok(true);
                    }
                }
            }
            Err(RsmpegError::DecoderDrainError) => return Ok(false),
            Err(RsmpegError::DecoderFlushedError) => return Ok(true),
            Err(err) => {
                tracing::warn!(error = %err, "error while receiving decoded audio frame");
                return Ok(false);
            }
        }
    }
}

fn validate_audio_planes(
    frame: &AVFrame,
    nb_samples: i32,
    channels: i32,
) -> Result<(), MediaError> {
    let bytes_per_sample = rsmpeg::avutil::get_bytes_per_sample(frame.format)
        .ok_or_else(|| MediaError::Decode("audio frame has an invalid sample format".to_owned()))?;
    let planar = rsmpeg::avutil::sample_fmt_is_planar(frame.format);
    let extended = frame.extended_data;
    if extended.is_null() {
        return Err(MediaError::Decode(
            "audio frame has a null extended_data plane array".to_owned(),
        ));
    }
    let samples_usize = usize::try_from(nb_samples)
        .map_err(|_| MediaError::Decode("audio frame has invalid sample count".to_owned()))?;
    let plane_required = samples_usize
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| MediaError::Decode("audio plane size overflow".to_owned()))?;
    let linesize = frame.linesize.first().copied().unwrap_or(0);
    let plane_size = usize::try_from(linesize)
        .map_err(|_| MediaError::Decode("audio frame has invalid plane size".to_owned()))?;
    if planar {
        if plane_size < plane_required {
            return Err(MediaError::Decode(format!(
                "audio frame plane size {plane_size} is smaller than required {plane_required}"
            )));
        }
        let channel_count = usize::try_from(channels)
            .map_err(|_| MediaError::Decode("audio frame has invalid channel count".to_owned()))?;
        for channel in 0..channel_count {
            // SAFETY: `extended` is FFmpeg's valid extended_data pointer array for an audio
            // frame with `channels` channels, and `channel < channels`.
            let plane = unsafe { *extended.add(channel) };
            if plane.is_null() {
                return Err(MediaError::Decode(format!(
                    "audio frame plane {channel} pointer is null"
                )));
            }
        }
    } else {
        let total_required = plane_required
            .checked_mul(usize::try_from(channels).unwrap_or(usize::MAX))
            .ok_or_else(|| MediaError::Decode("audio packed plane size overflow".to_owned()))?;
        if plane_size < total_required {
            return Err(MediaError::Decode(format!(
                "packed audio frame size {plane_size} is smaller than required {total_required}"
            )));
        }
        // SAFETY: `extended` is non-null and points to the first (and for packed formats only)
        // plane pointer.
        let plane = unsafe { *extended };
        if plane.is_null() {
            return Err(MediaError::Decode(
                "packed audio frame plane pointer is null".to_owned(),
            ));
        }
    }
    Ok(())
}

fn decoded_audio_format(frame: &AVFrame) -> Result<(u32, u16), MediaError> {
    let sample_rate = u32::try_from(frame.sample_rate)
        .ok()
        .filter(|rate| *rate > 0)
        .ok_or_else(|| MediaError::Decode("audio frame has invalid sample rate".to_owned()))?;
    let channels = u16::try_from(frame.ch_layout().nb_channels)
        .ok()
        .filter(|channels| *channels > 0)
        .ok_or_else(|| MediaError::Decode("audio frame has invalid channel count".to_owned()))?;
    Ok((sample_rate, channels))
}

fn convert_audio_frame(
    frame: &AVFrame,
    time_base: AVRational,
    clock: &mut AudioSampleCursor,
    resampler_cache: &mut ResamplerCache,
) -> Result<Option<PcmFrame>, MediaError> {
    let nb_samples = frame.nb_samples;
    if nb_samples <= 0 {
        return Ok(None);
    }
    let (sample_rate, channels) = decoded_audio_format(frame)?;
    let input_layout_ref = frame.ch_layout();
    let channels_i32 = input_layout_ref.nb_channels;
    validate_audio_planes(frame, nb_samples, channels_i32)?;
    let output_layout = (*input_layout_ref).clone();
    let input_layout: &ffi::AVChannelLayout = &input_layout_ref;
    let output_layout: &ffi::AVChannelLayout = &output_layout;
    let layout_key = input_layout_ref
        .describe()
        .map_err(|err| MediaError::Decode(format!("invalid audio channel layout: {err}")))?
        .to_string_lossy()
        .into_owned();
    let key = ResamplerKey {
        format: frame.format,
        sample_rate: frame.sample_rate,
        layout: layout_key,
        channels: channels_i32,
    };
    let resampler = resampler_cache.context_for(
        key,
        output_layout,
        input_layout,
        frame.sample_rate,
        frame.format,
    )?;
    let capacity = resampler
        .get_out_samples(nb_samples)
        .max(nb_samples)
        .saturating_add(64);
    let stride = usize::try_from(capacity)
        .ok()
        .and_then(NonZeroUsize::new)
        .ok_or_else(|| MediaError::Decode("invalid resample capacity".to_owned()))?;
    let channel_count = usize::from(channels);
    let sample_count = stride
        .get()
        .checked_mul(channel_count)
        .ok_or_else(|| MediaError::Decode("audio buffer size overflow".to_owned()))?;
    let mut converted = Vec::new();
    converted.try_reserve_exact(sample_count).map_err(|err| {
        MediaError::Decode(format!("cannot allocate audio conversion buffer: {err}"))
    })?;
    converted.resize(sample_count, 0.0f32);

    let mut inline = [ptr::null_mut(); 8];
    let mut extended = Vec::new();
    let out_pointers = if let Some(inline) = inline.get_mut(..channel_count) {
        inline
    } else {
        extended.try_reserve_exact(channel_count).map_err(|err| {
            MediaError::Decode(format!("cannot allocate audio plane pointers: {err}"))
        })?;
        extended.resize(channel_count, ptr::null_mut());
        &mut extended
    };
    for (out, plane) in out_pointers
        .iter_mut()
        .zip(converted.chunks_exact_mut(stride.get()))
    {
        *out = plane.as_mut_ptr().cast::<u8>();
    }
    let input_pointers = frame.extended_data as *const *const u8;
    // SAFETY: `validate_audio_planes` checked input pointers and lengths. With FLTP output
    // `out_pointers` has one writable, disjoint plane of `capacity` f32 samples per channel.
    let written = unsafe {
        resampler.convert(
            out_pointers.as_mut_ptr(),
            capacity,
            input_pointers,
            nb_samples,
        )
    }
    .map_err(|err| MediaError::Decode(format!("swresample conversion failed: {err}")))?;
    if written <= 0 {
        return Ok(None);
    }
    let frame_count = usize::try_from(written)
        .ok()
        .filter(|&count| count <= stride.get())
        .ok_or_else(|| MediaError::Decode("invalid resample output length".to_owned()))?;
    let raw_pts = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    let start_sample = clock.place(raw_pts, time_base, sample_rate, written);
    Ok(Some(PcmFrame {
        samples: converted,
        channel_stride: stride,
        frame_count,
        sample_rate,
        channels,
        start_sample,
    }))
}

fn pts_to_samples(pts: i64, time_base: AVRational, sample_rate: u32, expected: Option<i64>) -> i64 {
    if time_base.num <= 0 || time_base.den <= 0 {
        return 0;
    }
    let tick = i128::from(time_base.num) * i128::from(sample_rate);
    let numerator = i128::from(pts) * tick;
    let denominator = i128::from(time_base.den);
    // When a container tick spans multiple samples, adjacent packets can be quantized in
    // opposite directions. Under one tick of disagreement is compatible with continuity.
    // Never hide a one-sample gap when the time base can resolve individual samples.
    if let Some(expected) = expected
        && tick > denominator
        && (numerator - i128::from(expected) * denominator).abs() < tick
    {
        return expected;
    }
    let samples = round_i128(numerator, denominator);
    samples.clamp(i128::from(i64::MIN / 2), i128::from(i64::MAX / 2)) as i64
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

#[cfg(test)]
mod tests {
    use super::{
        ResamplerKey, check_stream_format, known_empty_sample_range, pack_audio_planes,
        pts_to_samples, sample_count,
    };
    use crate::MediaError;
    use rsmpeg::avutil::AVRational;

    #[test]
    fn converts_audio_pts_to_samples() {
        let tb = AVRational {
            num: 1,
            den: 48_000,
        };
        assert_eq!(pts_to_samples(48_000, tb, 48_000, None), 48_000);
        assert_eq!(pts_to_samples(0, tb, 48_000, None), 0);
        assert_eq!(pts_to_samples(-1024, tb, 48_000, None), -1024);
    }

    #[test]
    fn rounds_container_pts_to_the_nearest_even_sample() {
        let ts = AVRational {
            num: 1,
            den: 90_000,
        };
        assert_eq!(pts_to_samples(6_269, ts, 44_100, None), 3_072);
        assert_eq!(pts_to_samples(-6_269, ts, 44_100, None), -3_072);
        let mkv = AVRational { num: 1, den: 1_000 };
        assert_eq!(pts_to_samples(25, mkv, 44_100, None), 1_102);
        assert_eq!(pts_to_samples(75, mkv, 44_100, None), 3_308);
    }

    #[test]
    fn reuses_an_expected_sample_only_within_one_coarse_tick() {
        let coarse = AVRational { num: 1, den: 1_000 };
        assert_eq!(pts_to_samples(23, coarse, 44_100, Some(1_024)), 1_024);
        assert_eq!(pts_to_samples(70, coarse, 44_100, Some(3_072)), 3_072);
        assert_eq!(pts_to_samples(72, coarse, 44_100, Some(3_072)), 3_175);
        let exact = AVRational {
            num: 1,
            den: 44_100,
        };
        assert_eq!(pts_to_samples(1_025, exact, 44_100, Some(1_024)), 1_025);
    }

    #[test]
    fn unknown_sample_rate_cannot_confirm_an_empty_sample_range() {
        assert!(!known_empty_sample_range(150_000, 150_001, 0));
        assert!(known_empty_sample_range(150_000, 150_001, 44_100));
        assert!(!known_empty_sample_range(150_000, 150_025, 44_100));
    }

    #[test]
    fn rejects_unrepresentable_sample_counts_and_mismatched_planes() {
        assert!(matches!(sample_count(-1), Err(MediaError::Decode(_))));
        assert!(matches!(
            sample_count(i128::MAX),
            Err(MediaError::Decode(_))
        ));
        assert!(matches!(
            pack_audio_planes(vec![vec![1.0], vec![2.0, 3.0]]),
            Err(MediaError::Decode(_))
        ));
    }

    #[test]
    fn detects_mid_stream_audio_format_changes() {
        let mut expected = None;
        assert!(check_stream_format(&mut expected, 48_000, 2).is_ok());
        assert!(check_stream_format(&mut expected, 48_000, 2).is_ok());
        let error = check_stream_format(&mut expected, 44_100, 2);
        assert!(matches!(
            error,
            Err(MediaError::Decode(message)) if message.contains("format changed")
        ));
        let error = check_stream_format(&mut expected, 48_000, 1);
        assert!(matches!(
            error,
            Err(MediaError::Decode(message)) if message.contains("format changed")
        ));
    }

    #[test]
    fn resampler_keys_compare_format_rate_and_layout() {
        let left = ResamplerKey {
            format: 1,
            sample_rate: 48_000,
            layout: "stereo".to_owned(),
            channels: 2,
        };
        assert_eq!(left, left.clone());
        let right = ResamplerKey {
            sample_rate: 44_100,
            ..left.clone()
        };
        assert_ne!(left, right);
    }
}
