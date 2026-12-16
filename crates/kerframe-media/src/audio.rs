//! `rsmpeg` audio decoding into interleaved `f32` PCM (`AudioChunk`) for `kerframe-audio`,
//! `.peaks` generation and tests.
//!
//! Streams are selected by their real `ffprobe` `stream_index` (`AudioParams.stream_index`).
//! Decoded frames are converted to interleaved `f32` at the source sample rate and channel count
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

use std::path::Path;

use kerframe_core::{Asset, TimeUs};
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

/// Decoded interleaved `f32` PCM block of one audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved samples: `[frame0_ch0, frame0_ch1, ..., frame1_ch0, ...]`.
    pub samples: Vec<f32>,
    /// Requested chunk start timestamp in microseconds (normalized to the container timeline,
    /// clamped to `>= 0`). Returned samples are aligned to this timestamp.
    pub start_us: TimeUs,
}

/// One converted audio frame emitted by [`decode_audio_frames`].
pub(crate) struct PcmFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
    /// Start position of the frame in samples at `sample_rate`, relative to normalized time 0.
    pub start_sample: i64,
}

/// Source format parameters of the selected audio stream.
pub(crate) struct AudioStreamParams {
    pub sample_rate: u32,
    pub channels: u32,
}

/// Decodes the section `[start_us, start_us + duration_us)` of `stream_index` as interleaved
/// `f32` PCM at the source sample rate/channels.
///
/// Returns [`MediaError::AudioStreamNotFound`] when the file has no audio stream with the given
/// real `ffprobe` `stream_index`. If the requested range extends past end-of-stream, the
/// available samples are returned. A non-positive `duration_us` yields an empty sample buffer
/// with valid `sample_rate`/`channels`. The returned chunk is aligned to `start_us` (its
/// `start_us` field records the requested normalized start).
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
    if duration_us <= 0 {
        let params =
            decode_audio_frames_with_stats(&path, stream_index, 0, &mut |_| Ok(false), stats)?;
        return Ok(AudioChunk {
            sample_rate: params.sample_rate,
            channels: u16::try_from(params.channels).unwrap_or(0),
            samples: Vec::new(),
            start_us: requested_start,
        });
    }
    let mut output = AudioChunk {
        sample_rate: 0,
        channels: 0,
        samples: Vec::new(),
        start_us: requested_start,
    };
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
            if output.channels == 0 {
                output.sample_rate = frame.sample_rate;
                output.channels = frame.channels;
                let rate = i128::from(frame.sample_rate);
                target_start = i64::try_from(
                    (i128::from(requested_start) * rate + 500_000).div_euclid(1_000_000),
                )
                .unwrap_or(i64::MAX / 2);
                let target_len = i64::try_from(
                    (i128::from(duration_us) * rate + 500_000)
                        .div_euclid(1_000_000)
                        .max(1),
                )
                .unwrap_or(i64::MAX / 2);
                target_end = target_start.saturating_add(target_len);
                covered_until = target_start;
            } else if frame.channels != output.channels || frame.sample_rate != output.sample_rate {
                return Err(audio_format_changed_error(
                    output.sample_rate,
                    output.channels,
                    frame.sample_rate,
                    frame.channels,
                ));
            }
            let channel_count = usize::from(frame.channels);
            if channel_count == 0 {
                return Ok(true);
            }
            let frame_samples = i64::try_from(frame.samples.len() / channel_count).unwrap_or(0);
            let frame_start = i128::from(frame.start_sample);
            let frame_end = frame_start + i128::from(frame_samples);

            // Fill any leading gap (coarse seek or delayed stream start) with silence so the
            // returned chunk remains aligned to the requested start timestamp.
            if frame_start > i128::from(covered_until) {
                let gap_end = frame_start.min(i128::from(target_end));
                if gap_end > i128::from(covered_until) {
                    let gap_frames =
                        usize::try_from(gap_end - i128::from(covered_until)).unwrap_or(0);
                    let zeros = gap_frames.checked_mul(channel_count).ok_or_else(|| {
                        MediaError::Decode("audio silence buffer size overflow".to_owned())
                    })?;
                    output.samples.resize(
                        output.samples.len().checked_add(zeros).ok_or_else(|| {
                            MediaError::Decode("audio output buffer size overflow".to_owned())
                        })?,
                        0.0,
                    );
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
                let offset_frames = usize::try_from(overlap_start - frame_start).unwrap_or(0);
                let overlap_frames = usize::try_from(overlap_end - overlap_start).unwrap_or(0);
                let slice_start = offset_frames
                    .checked_mul(channel_count)
                    .ok_or_else(|| MediaError::Decode("audio slice overflow".to_owned()))?;
                let slice_len = overlap_frames
                    .checked_mul(channel_count)
                    .ok_or_else(|| MediaError::Decode("audio slice overflow".to_owned()))?;
                let slice_end = slice_start
                    .checked_add(slice_len)
                    .ok_or_else(|| MediaError::Decode("audio slice overflow".to_owned()))?;
                let slice = frame.samples.get(slice_start..slice_end).ok_or_else(|| {
                    MediaError::Decode(
                        "decoded audio frame has inconsistent sample count".to_owned(),
                    )
                })?;
                output.samples.extend_from_slice(slice);
                covered_until = i64::try_from(overlap_end).unwrap_or(target_end);
            }
            Ok(covered_until < target_end)
        },
        stats,
    )?;
    if output.channels == 0 {
        output.sample_rate = params.sample_rate;
        output.channels = u16::try_from(params.channels).unwrap_or(0);
    }
    Ok(output)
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

/// Streams all decoded audio frames of `stream_index` (optionally seeking to `start_us`) through
/// `visit`. The callback returns `Ok(false)` to stop decoding early.
pub(crate) fn decode_audio_frames(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    visit: &mut dyn FnMut(PcmFrame) -> Result<bool, MediaError>,
) -> Result<AudioStreamParams, MediaError> {
    let mut stats = DecodeStats::default();
    decode_audio_frames_with_stats(path, stream_index, start_us, visit, &mut stats)
}

pub(crate) fn decode_audio_frames_with_stats(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    visit: &mut dyn FnMut(PcmFrame) -> Result<bool, MediaError>,
    stats: &mut DecodeStats,
) -> Result<AudioStreamParams, MediaError> {
    let start_us = start_us.max(0);
    if start_us > 0 {
        let (params, outcome) =
            decode_audio_frames_attempt(path, stream_index, start_us, true, visit, stats)?;
        if outcome == AttemptOutcome::Overshot {
            tracing::debug!(
                path = %path.display(),
                start_us,
                "coarse audio seek landed after requested start; restarting from stream start"
            );
            let (params, _) =
                decode_audio_frames_attempt(path, stream_index, start_us, false, visit, stats)?;
            return Ok(params);
        }
        return Ok(params);
    }
    decode_audio_frames_attempt(path, stream_index, 0, false, visit, stats)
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
                ffi::AV_SAMPLE_FMT_FLT,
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

struct DrainState {
    next_sample: i64,
    base_stream_ts: i64,
    resampler: ResamplerCache,
    expected_format: Option<(u32, u16)>,
    first_frame_pending: bool,
    seek_used: bool,
    requested_start_us: TimeUs,
    overshot: bool,
}

fn decode_audio_frames_attempt(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    use_seek: bool,
    visit: &mut dyn FnMut(PcmFrame) -> Result<bool, MediaError>,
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
        next_sample: if seek_used {
            pts_to_samples(normalized_seek_ts, time_base, sample_rate)
        } else {
            0
        },
        base_stream_ts: base_ts,
        resampler: ResamplerCache::default(),
        expected_format: None,
        first_frame_pending: true,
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
        stopped = drain_audio_frames(&mut decoder, time_base, &mut state, visit)?;
        if state.overshot {
            break;
        }
    }
    if !stopped && !state.overshot && decoder.send_packet(None).is_ok() {
        let _ = drain_audio_frames(&mut decoder, time_base, &mut state, visit)?;
    }
    let outcome = if state.overshot {
        AttemptOutcome::Overshot
    } else {
        AttemptOutcome::Done
    };
    Ok((
        AudioStreamParams {
            sample_rate,
            channels,
        },
        outcome,
    ))
}

fn drain_audio_frames(
    decoder: &mut AVCodecContext,
    time_base: AVRational,
    state: &mut DrainState,
    visit: &mut dyn FnMut(PcmFrame) -> Result<bool, MediaError>,
) -> Result<bool, MediaError> {
    loop {
        match decoder.receive_frame() {
            Ok(frame) => {
                if let Some(pcm) = convert_audio_frame(
                    &frame,
                    time_base,
                    state.base_stream_ts,
                    &mut state.next_sample,
                    &mut state.resampler,
                )? {
                    check_stream_format(&mut state.expected_format, pcm.sample_rate, pcm.channels)?;
                    if state.first_frame_pending {
                        state.first_frame_pending = false;
                        if state.seek_used && state.requested_start_us > 0 {
                            let target_sample = i128::from(state.requested_start_us)
                                * i128::from(pcm.sample_rate)
                                + 500_000;
                            let target_sample = target_sample.div_euclid(1_000_000) as i64;
                            if pcm.start_sample > target_sample {
                                state.overshot = true;
                                return Ok(true);
                            }
                        }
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

fn convert_audio_frame(
    frame: &AVFrame,
    time_base: AVRational,
    base_stream_ts: i64,
    next_sample: &mut i64,
    resampler_cache: &mut ResamplerCache,
) -> Result<Option<PcmFrame>, MediaError> {
    let nb_samples = frame.nb_samples;
    if nb_samples <= 0 {
        return Ok(None);
    }
    let sample_rate_i32 = frame.sample_rate;
    let sample_rate = u32::try_from(sample_rate_i32)
        .ok()
        .filter(|rate| *rate > 0)
        .ok_or_else(|| MediaError::Decode("audio frame has invalid sample rate".to_owned()))?;
    let input_layout_ref = frame.ch_layout();
    let channels_i32 = input_layout_ref.nb_channels;
    let channels = u16::try_from(channels_i32)
        .ok()
        .filter(|channels| *channels > 0)
        .ok_or_else(|| MediaError::Decode("audio frame has invalid channel count".to_owned()))?;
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
        sample_rate: sample_rate_i32,
        layout: layout_key,
        channels: channels_i32,
    };
    let resampler = resampler_cache.context_for(
        key,
        output_layout,
        input_layout,
        sample_rate_i32,
        frame.format,
    )?;
    let capacity = resampler
        .get_out_samples(nb_samples)
        .max(nb_samples)
        .saturating_add(64);
    let capacity_usize = usize::try_from(capacity)
        .map_err(|_| MediaError::Decode("invalid resample capacity".to_owned()))?;
    let mut converted =
        vec![
            0f32;
            capacity_usize
                .checked_mul(usize::from(channels))
                .ok_or_else(|| MediaError::Decode("audio buffer size overflow".to_owned()))?
        ];
    let mut out_pointers: [*mut u8; 1] = [converted.as_mut_ptr().cast::<u8>()];
    let input_pointers = frame.extended_data as *const *const u8;
    // SAFETY: `validate_audio_planes` verified `extended_data` and all required plane pointers
    // are non-null and plane sizes cover `nb_samples`; `out_pointers` references a writable
    // buffer of `capacity * channels` f32 samples.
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
    let written_samples = usize::try_from(written)
        .unwrap_or(0)
        .saturating_mul(usize::from(channels));
    converted.truncate(written_samples.min(converted.len()));
    let raw_pts = if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    };
    let start_sample = if raw_pts != ffi::AV_NOPTS_VALUE {
        let normalized_ts = raw_pts.saturating_sub(base_stream_ts);
        pts_to_samples(normalized_ts, time_base, sample_rate)
    } else {
        *next_sample
    };
    *next_sample = start_sample.saturating_add(i64::from(written));
    Ok(Some(PcmFrame {
        samples: converted,
        sample_rate,
        channels,
        start_sample,
    }))
}

fn pts_to_samples(pts: i64, time_base: AVRational, sample_rate: u32) -> i64 {
    if time_base.num <= 0 || time_base.den <= 0 {
        return 0;
    }
    let numerator = i128::from(pts) * i128::from(time_base.num) * i128::from(sample_rate);
    let denominator = i128::from(time_base.den);
    let samples = numerator.div_euclid(denominator);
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
    use super::{ResamplerKey, check_stream_format, pts_to_samples};
    use rsmpeg::avutil::AVRational;

    #[test]
    fn converts_audio_pts_to_samples() {
        let tb = AVRational {
            num: 1,
            den: 48_000,
        };
        assert_eq!(pts_to_samples(48_000, tb, 48_000), 48_000);
        assert_eq!(pts_to_samples(0, tb, 48_000), 0);
        assert_eq!(pts_to_samples(-1024, tb, 48_000), -1024);
    }

    #[test]
    fn detects_mid_stream_audio_format_changes() {
        let mut expected = None;
        assert!(check_stream_format(&mut expected, 48_000, 2).is_ok());
        assert!(check_stream_format(&mut expected, 48_000, 2).is_ok());
        let error = check_stream_format(&mut expected, 44_100, 2);
        assert!(matches!(
            error,
            Err(crate::MediaError::Decode(message)) if message.contains("format changed")
        ));
        let error = check_stream_format(&mut expected, 48_000, 1);
        assert!(matches!(
            error,
            Err(crate::MediaError::Decode(message)) if message.contains("format changed")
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
