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

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use kerframe_core::{Asset, TimeUs, TrackId, round_i128, us_to_sample};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextInput;
use rsmpeg::avutil::{AVChannelLayout, AVFrame, AVRational};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swresample::SwrContext;

use crate::contract::{DecodeStats, MediaError};
use crate::packet_ring::{
    PACKET_RING_WINDOW_US, PacketRingCursor, SharedPacketRing, SharedPacketRingCache,
};
use crate::paths::{ensure_online, open_media_input, resolve_asset_file_in};
use crate::util::{base_stream_ts, container_base_us, seek_target_ts, stream_start_us};

pub use kerframe_core::frames::AudioChunk;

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

    fn drop_leading(&mut self, skip: usize) -> bool {
        if skip >= self.frame_count {
            return false;
        }
        if skip == 0 {
            return true;
        }
        let valid = self.frame_count;
        for plane in self.samples.chunks_exact_mut(self.channel_stride.get()) {
            plane.copy_within(skip..valid, 0);
        }
        self.frame_count -= skip;
        self.start_sample = self
            .start_sample
            .saturating_add(i64::try_from(skip).unwrap_or(i64::MAX));
        true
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
    let path = audio_source_path(asset, project_dir)?;
    let mut input = AudioFile::new(path, stream_index, AudioOutput::Native);
    decode_audio_chunk_with_input(asset, &mut input, start_us, duration_us, stats)
}

const MAX_MIXER_DECODERS: usize = 16;

/// Bounded cache of audio readers for offline PCM windows. Consecutive reads
/// retain decoder, priming and sample-clock state; discontinuities still seek.
#[derive(Default)]
pub struct MixerAudioDecoder {
    inputs: VecDeque<MixerReader>,
    stats: DecodeStats,
    buffer_packets: bool,
    shared_packet_rings: Option<Arc<SharedPacketRingCache>>,
}

impl std::fmt::Debug for MixerAudioDecoder {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("MixerAudioDecoder")
            .field("open_streams", &self.inputs.len())
            .finish()
    }
}

impl MixerAudioDecoder {
    /// Prefetch decoder that reads compressed packets from shared `(AssetId, time_cluster)`
    /// readers instead of opening a private per-reader packet ring.
    pub(crate) fn for_prefetch_with_shared_packet_rings(rings: Arc<SharedPacketRingCache>) -> Self {
        Self {
            buffer_packets: true,
            shared_packet_rings: Some(rings),
            ..Self::default()
        }
    }

    /// Uses shared `(AssetId, time_cluster)` packet rings for subsequent mixer reads.
    pub fn with_shared_packet_rings(mut self, rings: Arc<SharedPacketRingCache>) -> Self {
        self.shared_packet_rings = Some(rings);
        self.inputs.clear();
        self
    }

    /// Snapshot of seeks performed by these offline PCM readers.
    #[must_use]
    pub fn decode_stats(&self) -> DecodeStats {
        self.stats
    }

    /// Decodes source-rate mono/stereo. FFmpeg's stereo matrix folds named
    /// surround layouts down (centre/surrounds, but not LFE). Unordered
    /// multichannel audio is explicitly rejected.
    pub fn decode(
        &mut self,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, MediaError> {
        self.decode_window(
            None,
            asset,
            project_dir,
            stream_index,
            start_us,
            duration_us,
        )
    }

    /// Retains independent codec history for simultaneous reads of the same stream
    /// on different timeline lanes, including staggered reads at adjacent offsets.
    pub fn decode_for_lane(
        &mut self,
        lane: &TrackId,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, MediaError> {
        self.decode_window(
            Some(lane),
            asset,
            project_dir,
            stream_index,
            start_us,
            duration_us,
        )
    }

    fn decode_window(
        &mut self,
        lane: Option<&TrackId>,
        asset: &Asset,
        project_dir: Option<&Path>,
        stream_index: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, MediaError> {
        let path = audio_source_path(asset, project_dir)?;
        let same_source = |reader: &MixerReader| {
            reader.lane.as_ref() == lane
                && reader.input.path == path
                && reader.input.stream_index == stream_index
        };
        let matching = if lane.is_some() {
            self.inputs.iter().position(same_source)
        } else {
            // Callers without lane identity can still retain concurrent readers.
            // Prefer a reader at the requested position over one with a gap.
            self.inputs
                .iter()
                .enumerate()
                .filter(|(_, reader)| same_source(reader))
                .filter_map(|(index, reader)| {
                    reader
                        .input
                        .resume_position(start_us)
                        .map(|resume| (index, resume))
                })
                .max_by_key(|(_, resume)| *resume)
                .map(|(index, _)| index)
        };
        let mut reader = if let Some(reader) = matching.and_then(|index| self.inputs.remove(index))
        {
            reader
        } else {
            if self.inputs.len() == MAX_MIXER_DECODERS {
                self.inputs.pop_front();
            }
            MixerReader {
                lane: lane.cloned(),
                input: AudioFile::new(path, stream_index, AudioOutput::Mixer)
                    .buffer_packets(self.buffer_packets)
                    .with_shared_packet_rings(asset.id.clone(), self.shared_packet_rings.clone()),
            }
        };
        let chunk = decode_audio_chunk_with_input(
            asset,
            &mut reader.input,
            start_us,
            duration_us,
            &mut self.stats,
        )?;
        self.inputs.push_back(reader);
        Ok(chunk)
    }
}

struct MixerReader {
    lane: Option<TrackId>,
    input: AudioFile,
}

fn audio_source_path(asset: &Asset, project_dir: Option<&Path>) -> Result<PathBuf, MediaError> {
    ensure_online(asset)?;
    resolve_asset_file_in(asset, project_dir)
        .ok_or_else(|| MediaError::AssetOffline(asset.id.clone()))
}

#[derive(Clone, Copy)]
enum AudioOutput {
    Native,
    Mixer,
}

impl AudioOutput {
    fn channel_count(self, source: u32, named: bool) -> Result<u32, MediaError> {
        if !matches!(self, Self::Mixer) || source <= 2 {
            return Ok(source);
        }
        if !named {
            return Err(MediaError::Unsupported(format!(
                "cannot downmix {source} channels without a known native speaker layout"
            )));
        }
        Ok(2)
    }
}

struct AudioChunkAccumulator {
    requested_start: TimeUs,
    requested_end: TimeUs,
    sample_rate: u32,
    channels: u16,
    planes: Vec<Vec<f32>>,
    target_start: i64,
    target_end: i64,
    covered_until: i64,
}

impl AudioChunkAccumulator {
    fn new(requested_start: TimeUs, requested_end: TimeUs) -> Self {
        Self {
            requested_start,
            requested_end,
            sample_rate: 0,
            channels: 0,
            planes: Vec::new(),
            target_start: 0,
            target_end: 0,
            covered_until: 0,
        }
    }

    fn push(&mut self, frame: &PcmFrame) -> Result<bool, MediaError> {
        if frame.channels == 0 || frame.sample_rate == 0 {
            return Ok(true);
        }
        if self.channels == 0 {
            self.sample_rate = frame.sample_rate;
            self.channels = frame.channels;
            self.planes
                .resize_with(usize::from(self.channels), Vec::new);
            self.target_start = us_to_sample(self.requested_start, self.sample_rate);
            self.target_end = us_to_sample(self.requested_end, self.sample_rate);
            self.covered_until = self.target_start;
        } else if frame.channels != self.channels || frame.sample_rate != self.sample_rate {
            return Err(audio_format_changed_error(
                self.sample_rate,
                self.channels,
                frame.sample_rate,
                frame.channels,
            ));
        }
        let frame_start = i128::from(frame.start_sample);
        let frame_end = frame_start + frame.frame_count() as i128;

        self.fill_gap(frame_start)?;
        if self.covered_until >= self.target_end {
            return Ok(false);
        }
        self.append_overlap(frame, frame_start, frame_end)?;
        Ok(self.covered_until < self.target_end)
    }

    // Fill any leading gap (coarse seek or delayed stream start) with silence so the
    // returned chunk remains aligned to the requested start timestamp.
    fn fill_gap(&mut self, frame_start: i128) -> Result<(), MediaError> {
        if frame_start <= i128::from(self.covered_until) {
            return Ok(());
        }
        let gap_end = frame_start.min(i128::from(self.target_end));
        if gap_end <= i128::from(self.covered_until) {
            return Ok(());
        }
        let gap_frames = sample_count(gap_end - i128::from(self.covered_until))?;
        for plane in &mut self.planes {
            plane
                .try_reserve(gap_frames)
                .map_err(|err| MediaError::Decode(format!("cannot buffer audio silence: {err}")))?;
            plane.resize(plane.len() + gap_frames, 0.0);
        }
        self.covered_until = i64::try_from(gap_end).unwrap_or(self.target_end);
        Ok(())
    }

    fn append_overlap(
        &mut self,
        frame: &PcmFrame,
        frame_start: i128,
        frame_end: i128,
    ) -> Result<(), MediaError> {
        let overlap_start = frame_start
            .max(i128::from(self.covered_until))
            .max(i128::from(self.target_start));
        let overlap_end = frame_end.min(i128::from(self.target_end));
        if overlap_end <= overlap_start {
            return Ok(());
        }
        let offset_frames = sample_count(overlap_start - frame_start)?;
        let overlap_frames = sample_count(overlap_end - overlap_start)?;
        let slice_end = offset_frames
            .checked_add(overlap_frames)
            .ok_or_else(|| MediaError::Decode("audio slice overflow".to_owned()))?;
        let frame_planes = frame.planes();
        if frame_planes.len() != self.planes.len() {
            return Err(MediaError::Decode(
                "decoded audio plane count mismatch".to_owned(),
            ));
        }
        for (plane, incoming) in self.planes.iter_mut().zip(frame_planes) {
            let slice = incoming.get(offset_frames..slice_end).ok_or_else(|| {
                MediaError::Decode("decoded audio plane has inconsistent sample count".to_owned())
            })?;
            plane
                .try_reserve(slice.len())
                .map_err(|err| MediaError::Decode(format!("cannot buffer decoded audio: {err}")))?;
            plane.extend_from_slice(slice);
        }
        self.covered_until = i64::try_from(overlap_end).unwrap_or(self.target_end);
        Ok(())
    }

    fn finish(self, params: &AudioStreamParams) -> Result<AudioChunk, MediaError> {
        let (sample_rate, channels) = if self.channels == 0 {
            (
                params.sample_rate,
                u16::try_from(params.channels).unwrap_or(0),
            )
        } else {
            (self.sample_rate, self.channels)
        };
        let (samples, channel_stride) = pack_audio_planes(self.planes)?;
        Ok(AudioChunk {
            sample_rate,
            channels,
            samples,
            channel_stride,
            start_us: self.requested_start,
        })
    }
}

fn decode_audio_chunk_with_input(
    asset: &Asset,
    input: &mut AudioFile,
    start_us: TimeUs,
    duration_us: TimeUs,
    stats: &mut DecodeStats,
) -> Result<AudioChunk, MediaError> {
    let requested_start = start_us.max(0);
    let requested_end = requested_start.saturating_add(duration_us.max(0));
    let is_empty = |rate| known_empty_sample_range(requested_start, requested_end, rate);
    let may_be_empty = asset
        .metadata
        .audio_streams
        .iter()
        .find(|stream| stream.stream_index == input.stream_index)
        .is_some_and(|stream| is_empty(stream.sample_rate));
    if duration_us <= 0 || may_be_empty {
        // Probe metadata is only a hint. The decoder's actual rate can differ with
        // implicit AAC SBR; check the decoded format before skipping the seek.
        let (params, _) = input.attempt(0, false, None, stats)?;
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
    let mut accumulator = AudioChunkAccumulator::new(requested_start, requested_end);
    let params = input.visit(
        requested_start,
        Some(requested_end),
        &mut |frame| accumulator.push(frame),
        stats,
    )?;
    accumulator.finish(&params)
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

type AudioFrameVisitor<'a> = dyn FnMut(&PcmFrame) -> Result<bool, MediaError> + 'a;

/// Streams all decoded audio frames of `stream_index` (optionally seeking to `start_us`) through
/// `visit`. The callback returns `Ok(false)` to stop decoding early.
pub(crate) fn decode_audio_frames(
    path: &Path,
    stream_index: u32,
    start_us: TimeUs,
    visit: &mut AudioFrameVisitor<'_>,
) -> Result<AudioStreamParams, MediaError> {
    AudioFile::new(path.to_path_buf(), stream_index, AudioOutput::Native).visit(
        start_us,
        None,
        visit,
        &mut DecodeStats::default(),
    )
}

struct AudioFile {
    path: PathBuf,
    stream_index: u32,
    output: AudioOutput,
    reader: Option<OpenedAudio>,
    resume_at: Option<TimeUs>,
    buffer_packets: bool,
    shared_ring: Option<(kerframe_core::AssetId, Arc<SharedPacketRingCache>)>,
}

enum SharedWindowOutcome {
    Packet(AVPacket),
    Eof,
    NoProgress,
    Progress,
    Fallback(TimeUs),
}

impl SharedWindowOutcome {
    fn from_count(count: usize, eof: bool) -> Self {
        if eof {
            return Self::Eof;
        }
        if count == 0 {
            Self::NoProgress
        } else {
            Self::Progress
        }
    }
}

impl AudioFile {
    fn new(path: PathBuf, stream_index: u32, output: AudioOutput) -> Self {
        Self {
            path,
            stream_index,
            output,
            reader: None,
            resume_at: None,
            buffer_packets: false,
            shared_ring: None,
        }
    }

    fn buffer_packets(mut self, enabled: bool) -> Self {
        self.buffer_packets = enabled;
        self
    }

    fn with_shared_packet_rings(
        mut self,
        asset_id: kerframe_core::AssetId,
        rings: Option<Arc<SharedPacketRingCache>>,
    ) -> Self {
        self.shared_ring = rings.map(|rings| (asset_id, rings));
        self
    }

    fn resume_position(&self, start_us: TimeUs) -> Option<TimeUs> {
        // Decode through a small gap when the caller already has an intervening
        // PCM window cached instead of restarting decoder history with a seek.
        self.resume_at
            .filter(|&last| (last..=last.saturating_add(1_000_000)).contains(&start_us))
    }

    fn visit(
        &mut self,
        start_us: TimeUs,
        end_us: Option<TimeUs>,
        visit: &mut AudioFrameVisitor<'_>,
        stats: &mut DecodeStats,
    ) -> Result<AudioStreamParams, MediaError> {
        let start_us = start_us.max(0);
        let next = if matches!(self.output, AudioOutput::Mixer) {
            end_us
        } else {
            None
        };
        let can_resume = self.resume_position(start_us).is_some();
        self.resume_at = None;
        if can_resume && let Some(reader) = &mut self.reader {
            let (params, _) = reader.run(Some(visit), stats)?;
            self.resume_at = next;
            return Ok(params);
        }
        if start_us > 0 {
            let (params, outcome) = self.attempt(start_us, true, Some(visit), stats)?;
            if outcome == AttemptOutcome::Done {
                self.resume_at = next;
                return Ok(params);
            }
            tracing::debug!(path = %self.path.display(), start_us,
                "coarse audio seek landed after requested start; restarting from stream start");
        }
        let (params, _) = self.attempt(start_us, false, Some(visit), stats)?;
        self.resume_at = next;
        Ok(params)
    }

    fn attempt(
        &mut self,
        start_us: TimeUs,
        seek: bool,
        visit: Option<&mut AudioFrameVisitor<'_>>,
        stats: &mut DecodeStats,
    ) -> Result<(AudioStreamParams, AttemptOutcome), MediaError> {
        self.resume_at = None;
        // Preserve the exact rewind/priming behavior after a coarse seek.
        if self.reader.is_none() || !seek {
            let mut reader = OpenedAudio::open_with_shared(
                &self.path,
                self.stream_index,
                self.shared_ring.clone(),
            )?;
            if self.buffer_packets && self.shared_ring.is_none() {
                reader.enable_packet_buffer();
            }
            self.reader = Some(reader);
        }
        self.reader
            .as_mut()
            .ok_or_else(|| MediaError::Decode("audio reader is unavailable".to_owned()))?
            .attempt(start_us, seek, visit, self.output, stats)
    }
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
    output: AudioOutput,
    probed_format: Option<AudioStreamParams>,
    seek_used: bool,
    requested_start_us: TimeUs,
    min_emit_sample: Option<i64>,
    overshot: bool,
    pending: Option<PcmFrame>,
    flushing: bool,
    eof: bool,
}

struct OpenedAudio {
    path: PathBuf,
    format: Option<AVFormatContextInput>,
    decoder: AVCodecContext,
    stream_idx: i32,
    time_base: AVRational,
    base_us: TimeUs,
    base_ts: i64,
    seek_start_ts: i64,
    sample_rate: u32,
    channels: u32,
    named_layout: bool,
    state: Option<DrainState>,
    packets: Option<PacketRing>,
    shared_ring: Option<(kerframe_core::AssetId, Arc<SharedPacketRingCache>)>,
    shared_ring_handle: Option<Arc<SharedPacketRing>>,
    shared_cursor: Option<PacketRingCursor>,
    shared_fetch_target_us: TimeUs,
    shared_eof: bool,
    shared_queue: VecDeque<AVPacket>,
    using_owned_demuxer: bool,
    retry_shared_on_seek: bool,
}

impl OpenedAudio {
    fn open_with_shared(
        path: &Path,
        stream_index: u32,
        shared_ring: Option<(kerframe_core::AssetId, Arc<SharedPacketRingCache>)>,
    ) -> Result<Self, MediaError> {
        let format = open_media_input(path)?;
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
        let use_owned_demuxer = shared_ring.is_none();
        Ok(Self {
            path: path.to_path_buf(),
            format: if use_owned_demuxer {
                Some(format)
            } else {
                None
            },
            decoder,
            stream_idx,
            time_base,
            base_us,
            base_ts,
            seek_start_ts,
            sample_rate,
            channels,
            named_layout: native_speaker_layout(&codecpar.ch_layout()),
            state: None,
            packets: None,
            shared_ring,
            shared_ring_handle: None,
            shared_cursor: None,
            shared_fetch_target_us: 0,
            shared_eof: false,
            shared_queue: VecDeque::new(),
            using_owned_demuxer: use_owned_demuxer,
            retry_shared_on_seek: false,
        })
    }

    fn enable_packet_buffer(&mut self) {
        self.packets = Some(PacketRing::default());
    }

    fn ensure_owned_format(&mut self) -> Result<(), MediaError> {
        if self.format.is_none() {
            self.format = Some(open_media_input(&self.path)?);
        }
        Ok(())
    }

    fn owned_format(&mut self) -> Result<&mut AVFormatContextInput, MediaError> {
        self.ensure_owned_format()?;
        self.format
            .as_mut()
            .ok_or_else(|| MediaError::Decode("owned audio demuxer unavailable".to_owned()))
    }

    fn fallback_to_owned_demuxer(&mut self) {
        self.using_owned_demuxer = true;
        self.retry_shared_on_seek = false;
        self.shared_ring_handle = None;
        self.shared_cursor = None;
        self.shared_fetch_target_us = 0;
        self.shared_eof = false;
        self.shared_queue.clear();
    }

    fn begin_audio_discontinuity(&mut self, fallback_pts_us: TimeUs) {
        let fallback_sample = us_to_sample(fallback_pts_us.max(0), self.sample_rate.max(1));
        self.decoder.flush_buffers();
        if let Some(state) = &mut self.state {
            let min_emit_sample = if state.clock.started {
                state.clock.next_sample
            } else {
                fallback_sample
            };
            state.min_emit_sample = Some(
                state
                    .min_emit_sample
                    .map_or(min_emit_sample, |old| old.max(min_emit_sample)),
            );
        }
    }

    fn fallback_to_owned_demuxer_at(
        &mut self,
        target_us: TimeUs,
        stats: &mut DecodeStats,
    ) -> Result<(), MediaError> {
        let target = target_us.max(0);
        self.begin_audio_discontinuity(target);
        self.fallback_to_owned_demuxer();
        self.retry_shared_on_seek = true;
        if let Some(packets) = &mut self.packets {
            *packets = PacketRing::default();
        }
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        let seek_us = target.saturating_sub(AUDIO_PRIMING_US).max(0);
        let seek_ts = seek_target_ts(self.base_us, self.time_base, seek_us);
        stats.seeks = stats.seeks.saturating_add(1);
        self.ensure_owned_format()?;
        if self
            .format
            .as_mut()
            .ok_or_else(|| MediaError::Decode("owned audio demuxer unavailable".to_owned()))?
            .seek(self.stream_idx, seek_ts, flags)
            .is_err()
        {
            stats.seeks = stats.seeks.saturating_add(1);
            let fallback_ts = self.seek_start_ts;
            self.ensure_owned_format()?;
            if self
                .format
                .as_mut()
                .ok_or_else(|| MediaError::Decode("owned audio demuxer unavailable".to_owned()))?
                .seek(self.stream_idx, fallback_ts, flags)
                .is_err()
            {
                return Err(MediaError::Decode(
                    "fallback audio owned demuxer seek failed".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn fetch_shared_window(
        &mut self,
        ring_target_us: TimeUs,
        after: Option<PacketRingCursor>,
        stats: &mut DecodeStats,
    ) -> Result<usize, MediaError> {
        let Some((asset_id, rings)) = self.shared_ring.clone() else {
            return Ok(0);
        };
        let target = ring_target_us.max(0);
        let ring = match after {
            Some(_) => self
                .shared_ring_handle
                .clone()
                .ok_or_else(|| MediaError::Decode("shared audio ring is unavailable".to_owned()))?,
            None => rings.ring_for(&asset_id, &self.path, target)?,
        };
        let span = PACKET_RING_WINDOW_US.saturating_add(200_000);
        let result = ring.read_session_window(
            u32::try_from(self.stream_idx)
                .map_err(|_| MediaError::Decode("audio stream index is negative".to_owned()))?,
            target,
            span,
            false,
            after,
            true,
        )?;
        if result.window.seeked {
            stats.seeks = stats.seeks.saturating_add(1);
        }
        let packet_count = result.window.packets.len();
        let mut end_us = target;
        for packet in result.window.packets {
            let raw = if packet.pts != ffi::AV_NOPTS_VALUE {
                packet.pts
            } else {
                packet.dts
            };
            if raw != ffi::AV_NOPTS_VALUE {
                let pts_us = crate::util::normalized_pts_us(
                    crate::util::stream_ts_to_us(raw, self.time_base),
                    self.base_us,
                )
                .saturating_add(crate::util::stream_ts_to_us(
                    packet.duration.max(0),
                    self.time_base,
                ));
                end_us = end_us.max(pts_us);
            }
            self.shared_queue.push_back(packet);
        }
        self.shared_ring_handle = Some(ring);
        self.shared_cursor = result.cursor;
        self.shared_eof = result.eof;
        self.shared_fetch_target_us = end_us.max(target).saturating_add(1);
        Ok(packet_count)
    }

    fn try_shared_attempt(
        &mut self,
        start_us: TimeUs,
        use_seek: bool,
        stats: &mut DecodeStats,
        seek_ts: &mut i64,
        seek_used: &mut bool,
    ) -> bool {
        if self.using_owned_demuxer || self.shared_ring.is_none() {
            return false;
        }
        let ring_target = if use_seek && start_us > 0 {
            start_us.saturating_sub(100_000).max(0)
        } else {
            0
        };
        self.shared_queue.clear();
        self.shared_cursor = None;
        self.shared_eof = false;
        match self.fetch_shared_window(ring_target, None, stats) {
            Ok(_) => {
                *seek_ts = seek_target_ts(self.base_us, self.time_base, ring_target);
                *seek_used = use_seek && start_us > 0;
                true
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    stream_idx = self.stream_idx,
                    "shared audio packet ring unavailable; falling back to owned demuxer"
                );
                self.fallback_to_owned_demuxer();
                false
            }
        }
    }

    fn seek_owned_attempt(
        &mut self,
        start_us: TimeUs,
        stats: &mut DecodeStats,
        seek_ts: &mut i64,
        seek_used: &mut bool,
    ) -> bool {
        let stream_idx = self.stream_idx;
        let seek_us = start_us.saturating_sub(100_000).max(0);
        *seek_ts = seek_target_ts(self.base_us, self.time_base, seek_us);
        let flags = i32::try_from(ffi::AVSEEK_FLAG_BACKWARD).unwrap_or(1);
        stats.seeks = stats.seeks.saturating_add(1);
        let first_seek = self.owned_format().and_then(|format| {
            format
                .seek(stream_idx, *seek_ts, flags)
                .map_err(|error| MediaError::Decode(error.to_string()))
        });
        if let Err(err) = first_seek {
            tracing::debug!(
                stream_idx,
                error = %err,
                "audio seek failed; rewinding to stream start"
            );
            *seek_ts = self.seek_start_ts;
            stats.seeks = stats.seeks.saturating_add(1);
            let fallback_seek = self.owned_format().and_then(|format| {
                format
                    .seek(stream_idx, *seek_ts, flags)
                    .map_err(|error| MediaError::Decode(error.to_string()))
            });
            return fallback_seek.is_ok();
        }
        *seek_used = true;
        true
    }

    fn attempt(
        &mut self,
        start_us: TimeUs,
        use_seek: bool,
        visit: Option<&mut AudioFrameVisitor<'_>>,
        output: AudioOutput,
        stats: &mut DecodeStats,
    ) -> Result<(AudioStreamParams, AttemptOutcome), MediaError> {
        let sample_rate = self.sample_rate;
        let channels = self.channels;
        let base_ts = self.base_ts;
        let mut seek_used = false;
        let mut seek_ts = base_ts;
        if self.using_owned_demuxer && self.retry_shared_on_seek && self.shared_ring.is_some() {
            self.using_owned_demuxer = false;
            self.retry_shared_on_seek = false;
        }
        let loaded_shared =
            self.try_shared_attempt(start_us, use_seek, stats, &mut seek_ts, &mut seek_used);
        if !loaded_shared
            && use_seek
            && start_us > 0
            && !self.seek_owned_attempt(start_us, stats, &mut seek_ts, &mut seek_used)
        {
            return Ok((
                AudioStreamParams {
                    sample_rate,
                    channels,
                },
                AttemptOutcome::Overshot,
            ));
        }
        self.decoder.flush_buffers();
        if let Some(packets) = &mut self.packets {
            *packets = PacketRing::default();
        }
        let normalized_seek_ts = if seek_used {
            seek_ts.saturating_sub(base_ts)
        } else {
            0
        };
        let resampler = self
            .state
            .take()
            .map_or_else(ResamplerCache::default, |state| state.resampler);
        self.state = Some(DrainState {
            clock: AudioSampleCursor {
                next_sample: if seek_used {
                    pts_to_samples(normalized_seek_ts, self.time_base, sample_rate, None)
                } else {
                    0
                },
                base_stream_ts: base_ts,
                started: false,
            },
            resampler,
            expected_format: None,
            output,
            probed_format: None,
            seek_used,
            requested_start_us: start_us,
            min_emit_sample: None,
            overshot: false,
            pending: None,
            flushing: false,
            eof: false,
        });
        self.run(visit, stats)
    }

    fn next_owned_audio_packet(&mut self) -> Result<Option<AVPacket>, MediaError> {
        self.ensure_owned_format()?;
        if let Some(queue) = &mut self.packets {
            let format = self
                .format
                .as_mut()
                .ok_or_else(|| MediaError::Decode("owned audio demuxer unavailable".to_owned()))?;
            queue
                .next(format, self.stream_idx, self.time_base)
                .map_err(|error| MediaError::Ffmpeg(error.to_string()))
        } else {
            self.format
                .as_mut()
                .ok_or_else(|| MediaError::Decode("owned audio demuxer unavailable".to_owned()))?
                .read_packet()
                .map_err(|error| MediaError::Ffmpeg(error.to_string()))
        }
    }

    fn next_audio_packet(
        &mut self,
        stats: &mut DecodeStats,
    ) -> Result<Option<AVPacket>, MediaError> {
        if !self.using_owned_demuxer && self.shared_ring.is_some() {
            return self.next_shared_audio_packet(stats);
        }
        self.next_owned_audio_packet()
    }

    fn next_shared_audio_packet(
        &mut self,
        stats: &mut DecodeStats,
    ) -> Result<Option<AVPacket>, MediaError> {
        if let Some(packet) = self.shared_queue.pop_front() {
            return Ok(Some(packet));
        }
        if self.shared_eof {
            return Ok(None);
        }
        let mut fallback_target = self.shared_fetch_target_us.max(0);
        for _ in 0..4 {
            let Some(cursor) = self.shared_cursor else {
                return Ok(None);
            };
            let target = self.shared_fetch_target_us.max(0);
            fallback_target = target;
            match self.fetch_shared_audio_window(target, cursor, stats) {
                SharedWindowOutcome::Packet(packet) => return Ok(Some(packet)),
                SharedWindowOutcome::Eof => return Ok(None),
                SharedWindowOutcome::NoProgress => break,
                SharedWindowOutcome::Progress => {}
                SharedWindowOutcome::Fallback(target) => {
                    return self.fallback_and_read_owned_audio(target, stats);
                }
            }
        }
        if self.shared_eof {
            return Ok(None);
        }
        tracing::warn!("shared audio packet ring made no progress; falling back to owned demuxer");
        self.fallback_and_read_owned_audio(fallback_target, stats)
    }

    fn fetch_shared_audio_window(
        &mut self,
        target: TimeUs,
        cursor: PacketRingCursor,
        stats: &mut DecodeStats,
    ) -> SharedWindowOutcome {
        match self.fetch_shared_window(target, Some(cursor), stats) {
            Ok(count) => self.shared_window_outcome(count),
            Err(MediaError::PacketRingStale(reason)) => {
                tracing::debug!(
                    %reason,
                    "shared audio packet ring cursor stale; rebinding window"
                );
                self.shared_queue.clear();
                self.shared_cursor = None;
                self.shared_eof = false;
                let rebind_target = target.saturating_sub(AUDIO_PRIMING_US);
                match self.fetch_shared_window(rebind_target, None, stats) {
                    Ok(count) => {
                        if let Some(packet) = self.shared_queue.pop_front() {
                            self.begin_audio_discontinuity(target);
                            return SharedWindowOutcome::Packet(packet);
                        }
                        SharedWindowOutcome::from_count(count, self.shared_eof)
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "shared audio packet ring rebind failed; falling back to owned demuxer"
                        );
                        SharedWindowOutcome::Fallback(target)
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "shared audio packet ring continuation failed; falling back to owned demuxer"
                );
                SharedWindowOutcome::Fallback(target)
            }
        }
    }

    fn shared_window_outcome(&mut self, count: usize) -> SharedWindowOutcome {
        if let Some(packet) = self.shared_queue.pop_front() {
            return SharedWindowOutcome::Packet(packet);
        }
        SharedWindowOutcome::from_count(count, self.shared_eof)
    }

    fn fallback_and_read_owned_audio(
        &mut self,
        target: TimeUs,
        stats: &mut DecodeStats,
    ) -> Result<Option<AVPacket>, MediaError> {
        self.fallback_to_owned_demuxer_at(target, stats)?;
        self.next_owned_audio_packet()
    }

    fn run(
        &mut self,
        mut visit: Option<&mut AudioFrameVisitor<'_>>,
        stats: &mut DecodeStats,
    ) -> Result<(AudioStreamParams, AttemptOutcome), MediaError> {
        loop {
            {
                let state = self
                    .state
                    .as_mut()
                    .ok_or_else(|| MediaError::Decode("audio reader not initialized".to_owned()))?;
                if state.eof {
                    break;
                }
                // Retain and drain queued frames before reading another packet,
                // including the tail already handed to the previous PCM window.
                if drain_audio_frames(&mut self.decoder, self.time_base, state, &mut visit)? {
                    break;
                }
                if state.flushing {
                    state.eof = true;
                    break;
                }
            }
            let packet = self.next_audio_packet(stats);
            match packet {
                Ok(Some(packet)) => {
                    if packet.stream_index == self.stream_idx
                        && let Err(error) = self.decoder.send_packet(Some(&packet))
                    {
                        tracing::warn!(%error, "corrupt audio packet skipped");
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "failed to read audio packet; treating as end of stream")
                }
            }
            let state = self
                .state
                .as_mut()
                .ok_or_else(|| MediaError::Decode("audio reader not initialized".to_owned()))?;
            state.flushing = true;
            if self.decoder.send_packet(None).is_err() {
                state.eof = true;
            }
        }
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| MediaError::Decode("audio reader not initialized".to_owned()))?;
        let outcome = if state.overshot {
            AttemptOutcome::Overshot
        } else {
            AttemptOutcome::Done
        };
        let params = if let Some(params) = &state.probed_format {
            AudioStreamParams {
                sample_rate: params.sample_rate,
                channels: params.channels,
            }
        } else {
            AudioStreamParams {
                sample_rate: self.sample_rate,
                channels: state
                    .output
                    .channel_count(self.channels, self.named_layout)?,
            }
        };
        Ok((params, outcome))
    }
}

const PACKET_HORIZON_US: TimeUs = 3_000_000;
/// Pre-roll fetched before a discontinuity so MDCT/priming codecs settle before emitting.
const AUDIO_PRIMING_US: TimeUs = 200_000;
const PACKET_BYTE_LIMIT: usize = 8 * 1024 * 1024;
const PACKET_SLOT_LIMIT: usize = 8192;

/// Bounded compressed audio lookahead owned by the shared I/O worker's reader.
/// It is reset on seeks; while the cursor advances the codec sees original order.
#[derive(Default)]
struct PacketRing {
    pending: VecDeque<AVPacket>,
    pending_error: Option<RsmpegError>,
    done: bool,
}

impl PacketRing {
    fn next(
        &mut self,
        input: &mut AVFormatContextInput,
        stream: i32,
        time_base: AVRational,
    ) -> Result<Option<AVPacket>, RsmpegError> {
        if let Some(packet) = self.pending.pop_front() {
            return Ok(Some(packet));
        }
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        let mut duration = 0i64;
        let mut bytes = 0usize;
        while !self.done
            && duration < PACKET_HORIZON_US
            && bytes < PACKET_BYTE_LIMIT
            && self.pending.len() < PACKET_SLOT_LIMIT
        {
            match input.read_packet() {
                Ok(Some(packet)) if packet.stream_index == stream => {
                    let packet_us = crate::util::stream_ts_to_us(packet.duration, time_base);
                    duration =
                        duration.saturating_add(if packet_us > 0 { packet_us } else { 10_000 });
                    bytes = bytes.saturating_add(usize::try_from(packet.size).unwrap_or(0));
                    self.pending.push_back(packet);
                }
                Ok(Some(_)) => {}
                Ok(None) => self.done = true,
                Err(error) if self.pending.is_empty() => return Err(error),
                Err(error) => {
                    tracing::warn!(%error, "audio packet lookahead stopped after a read error");
                    self.pending_error = Some(error);
                    self.done = true;
                }
            }
        }
        Ok(self.pending.pop_front())
    }
}

fn drain_audio_frames(
    decoder: &mut AVCodecContext,
    time_base: AVRational,
    state: &mut DrainState,
    visit: &mut Option<&mut AudioFrameVisitor<'_>>,
) -> Result<bool, MediaError> {
    if let Some(pcm) = state.pending.take()
        && let Some(visitor) = visit.as_mut()
        && !visitor(&pcm)?
    {
        state.pending = Some(pcm);
        return Ok(true);
    }
    loop {
        match decoder.receive_frame() {
            Ok(frame) => {
                if frame.nb_samples <= 0 {
                    continue;
                }
                let (sample_rate, channels) = decoded_audio_format(&frame)?;
                if matches!(state.output, AudioOutput::Mixer) && sample_rate > 384_000 {
                    return Err(MediaError::Unsupported(format!(
                        "mixer PCM sample rate {sample_rate} Hz is out of range"
                    )));
                }
                let channels_out = state.output.channel_count(
                    u32::from(channels),
                    native_speaker_layout(&frame.ch_layout()),
                )?;
                state.probed_format = Some(AudioStreamParams {
                    sample_rate,
                    channels: channels_out,
                });
                let Some(visit) = visit.as_mut() else {
                    return Ok(true);
                };
                check_stream_format(&mut state.expected_format, sample_rate, channels)?;
                let first_frame = !state.clock.started;
                if let Some(mut pcm) = convert_audio_frame(
                    &frame,
                    time_base,
                    &mut state.clock,
                    &mut state.resampler,
                    state.output,
                )? {
                    if let Some(min_emit_sample) = state.min_emit_sample {
                        if pcm.start_sample < min_emit_sample {
                            let Ok(skip) = usize::try_from(min_emit_sample - pcm.start_sample)
                            else {
                                continue;
                            };
                            if !pcm.drop_leading(skip) {
                                continue;
                            }
                        }
                        state.min_emit_sample = None;
                    }
                    if first_frame
                        && state.seek_used
                        && pcm.start_sample
                            > us_to_sample(state.requested_start_us, pcm.sample_rate)
                    {
                        state.overshot = true;
                        return Ok(true);
                    }
                    if !visit(&pcm)? {
                        state.pending = Some(pcm);
                        return Ok(true);
                    }
                }
            }
            Err(RsmpegError::DecoderDrainError) => return Ok(false),
            Err(RsmpegError::DecoderFlushedError) => {
                state.eof = true;
                return Ok(true);
            }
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
            let plane_ptr = unsafe { extended.add(channel) };
            // SAFETY: `extended` is FFmpeg's valid channel pointer array and `channel < channels`.
            let plane = unsafe { *plane_ptr };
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

fn native_speaker_layout(layout: &AVChannelLayout) -> bool {
    layout.order == ffi::AV_CHANNEL_ORDER_NATIVE && layout.check()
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
    output: AudioOutput,
) -> Result<Option<PcmFrame>, MediaError> {
    let nb_samples = frame.nb_samples;
    if nb_samples <= 0 {
        return Ok(None);
    }
    let (sample_rate, channels) = decoded_audio_format(frame)?;
    let input_layout_ref = frame.ch_layout();
    let channels_i32 = input_layout_ref.nb_channels;
    validate_audio_planes(frame, nb_samples, channels_i32)?;
    let channels_out = output.channel_count(
        u32::from(channels),
        native_speaker_layout(&input_layout_ref),
    )?;
    // swr_alloc_set_opts2 copies both layouts. Borrow the frame's initialized layout
    // because av_channel_layout_copy uninitializes its destination before copying.
    let stereo =
        (channels_out != u32::from(channels)).then(|| AVChannelLayout::from_nb_channels(2));
    let output_layout = stereo.as_ref().unwrap_or(&input_layout_ref);
    let channels = u16::try_from(channels_out)
        .map_err(|_| MediaError::Decode("invalid PCM output channel count".to_owned()))?;
    let input_layout: &ffi::AVChannelLayout = &input_layout_ref;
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
    let mut converted = allocate_audio_buffer(sample_count)?;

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
    let raw_pts = frame_raw_pts(frame);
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

fn allocate_audio_buffer(sample_count: usize) -> Result<Vec<f32>, MediaError> {
    let mut converted = Vec::new();
    converted.try_reserve_exact(sample_count).map_err(|err| {
        MediaError::Decode(format!("cannot allocate audio conversion buffer: {err}"))
    })?;
    converted.resize(sample_count, 0.0f32);
    Ok(converted)
}

fn frame_raw_pts(frame: &AVFrame) -> i64 {
    if frame.best_effort_timestamp != ffi::AV_NOPTS_VALUE {
        frame.best_effort_timestamp
    } else {
        frame.pts
    }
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
    #[test]
    fn mixer_layout_policy_preserves_native_and_rejects_unspecified_surround()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{AVChannelLayout, AudioOutput, MediaError, native_speaker_layout};

        let ordered = AVChannelLayout::from_string(c"5.1").ok_or("missing canonical layout")?;
        let unordered = AVChannelLayout::from_string(c"6C").ok_or("missing unspecified layout")?;
        assert_eq!(
            AudioOutput::Mixer.channel_count(6, native_speaker_layout(&ordered))?,
            2
        );
        assert!(matches!(
            AudioOutput::Mixer.channel_count(6, native_speaker_layout(&unordered)),
            Err(MediaError::Unsupported(_))
        ));
        assert_eq!(
            AudioOutput::Native.channel_count(6, native_speaker_layout(&unordered))?,
            6
        );
        Ok(())
    }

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
