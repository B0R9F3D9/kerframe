//! Native FFmpeg video/audio codec and mux ownership for export.
//! No process, shell, or CLI is used. All raw frame and packet handling lives here.

#![expect(
    unsafe_code,
    reason = "FFmpeg native encoder frame setup/copies are isolated in kerframe-media"
)]

use std::collections::BTreeMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};

use kerframe_core::{AudioCodec, ExportPixelFormat, Rational};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVPacket};
use rsmpeg::avformat::AVFormatContextOutput;
use rsmpeg::avutil::{
    AVChannelLayout, AVDictionary, AVFrame, AVHWDeviceContext, AVHWFramesContext, AVRational,
};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;

use crate::MediaError;
use crate::frame_limits::within_frame_budget;
use crate::packet_spool::{DEFAULT_PACKET_MEMORY, PacketReader, PacketSpool};
use crate::paths::media_file_url;

#[derive(Debug, Clone)]
pub struct VideoEncodeSpec {
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub pixel_format: ExportPixelFormat,
    pub expected_frames: u64,
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
pub struct AudioEncodeSpec {
    pub codec: AudioCodec,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub expected_frames: u64,
}

/// Owns the muxer, both codecs, and the reusable host frame pool. Writes to a
/// sibling temporary file and publishes the requested path only after trailer and close.
///
/// Field order is load-bearing: `mux` must drop before `temporary` so the
/// FFmpeg file handle closes before `TempPath` removes the file on Windows.
pub struct MediaEncoder {
    mux: AVFormatContextOutput,
    temporary: tempfile::TempPath,
    destination: PathBuf,
    video: NativeVideo,
    audio: Option<NativeAudio>,
    write_spool: Option<PacketSpool>,
    read_spool: Option<PacketReader>,
}

/// A uniquely owned writable frame slot carried between GPU readback and encode.
pub struct EncodeInputFrame {
    frame: AVFrame,
    plane_dims: Vec<(usize, usize)>,
}

// SAFETY: this wrapper owns the AVFrame descriptor exclusively and exposes no
// raw pointers or shared mutation. avcodec_send_frame retains references to
// AVBufferRef data, not to the borrowed descriptor. Those buffer references
// use atomic refcounts; av_frame_make_writable detaches before the next fill.
unsafe impl Send for EncodeInputFrame {}

impl EncodeInputFrame {
    pub fn new(video: &VideoEncodeSpec) -> Result<Self, MediaError> {
        let (width, height) = checked_video_dimensions(video)?;
        let mut frame = AVFrame::new();
        frame.set_format(pixel_format(video.pixel_format));
        frame.set_width(width);
        frame.set_height(height);
        // SAFETY: the freshly allocated descriptor is uniquely owned.
        unsafe {
            let raw = &mut *frame.as_mut_ptr();
            raw.color_range = ffi::AVCOL_RANGE_MPEG;
            raw.colorspace = ffi::AVCOL_SPC_BT709;
            raw.color_primaries = ffi::AVCOL_PRI_BT709;
            raw.color_trc = ffi::AVCOL_TRC_BT709;
            raw.chroma_location = ffi::AVCHROMA_LOC_LEFT;
        }
        frame
            .alloc_buffer()
            .map_err(|error| encoding_error("allocate video input slot", error))?;
        Ok(Self {
            frame,
            plane_dims: video_planes(video.pixel_format, width as usize, height as usize),
        })
    }

    /// Copies mapped bytes into this slot with its actual FFmpeg plane strides.
    pub fn copy_from(&mut self, packed: &[u8]) -> Result<(), MediaError> {
        self.frame
            .make_writable()
            .map_err(|error| encoding_error("get writable video frame", error))?;
        copy_video_rows(&mut self.frame, packed, &self.plane_dims)
    }
}

struct NativeVideo {
    context: AVCodecContext,
    hardware: Option<AVHWFramesContext>,
    software_format: ffi::AVPixelFormat,
    next_pts: i64,
    stream: StreamRef,
}

struct NativeAudio {
    context: AVCodecContext,
    slot: AVFrame,
    channels: usize,
    max_frames: usize,
    expected_frames: u64,
    short_tail_written: bool,
    next_pts: i64,
    stream: StreamRef,
}

#[derive(Clone, Copy)]
struct StreamRef {
    slot: usize,
    encode_time_base: AVRational,
    mux_time_base: AVRational,
}

impl MediaEncoder {
    pub fn create(
        path: &Path,
        video: &VideoEncodeSpec,
        audio: Option<AudioEncodeSpec>,
    ) -> Result<Self, MediaError> {
        let destination = std::path::absolute(path)?;
        let parent = destination
            .parent()
            .ok_or_else(|| MediaError::InvalidData("output has no directory".to_owned()))?;
        let extension = destination
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or_else(|| {
                MediaError::InvalidData(
                    "output must name a supported container extension".to_owned(),
                )
            })?;
        let temporary = tempfile::Builder::new()
            .prefix(".kerframe-export-")
            .suffix(&format!(".{extension}"))
            .tempfile_in(parent)?
            .into_temp_path();
        let url = media_file_url(&temporary)?;
        let mut io_options = Some(AVDictionary::new(c"protocol_whitelist", c"file", 0));
        let mut mux = AVFormatContextOutput::builder()
            .filename(&url)
            .options(&mut io_options)
            .build()
            .map_err(|error| encoding_error("open output", error))?;
        let requires_headers =
            (i64::from(mux.oformat().flags) & i64::from(ffi::AVFMT_GLOBALHEADER)) != 0;
        let mut video_context = NativeVideo::open(video, requires_headers)?;
        let mut audio_context = audio
            .map(|spec| NativeAudio::open(spec, requires_headers))
            .transpose()?;
        video_context.stream = add_stream(
            &mut mux,
            &video_context.context,
            Some(video_context.context.framerate),
        )?;
        if let Some(track) = &mut audio_context {
            track.stream = add_stream(&mut mux, &track.context, None)?;
        }
        let mut mux_options = if ["mp4", "mov", "m4v"]
            .iter()
            .any(|name| extension.eq_ignore_ascii_case(name))
        {
            let video_reserve = video.expected_frames.saturating_mul(64);
            let audio_reserve = audio_context.as_ref().map_or(0, |track| {
                track
                    .expected_frames
                    .div_ceil(u64::try_from(track.max_frames).unwrap_or(u64::MAX))
                    .saturating_mul(32)
            });
            let size = 65_536u64
                .saturating_add(video_reserve)
                .saturating_add(audio_reserve);
            let mut options = AVDictionary::new(c"movflags", c"+faststart", 0);
            if size <= 100_000_000 {
                options = options.set(
                    c"moov_size",
                    &checked_string(size.to_string(), "moov size")?,
                    0,
                );
            }
            Some(options)
        } else {
            None
        };
        mux.write_header(&mut mux_options)
            .map_err(|error| encoding_error("write container header", error))?;
        video_context.stream.mux_time_base = mux.streams()[video_context.stream.slot].time_base;
        if let Some(track) = &mut audio_context {
            track.stream.mux_time_base = mux.streams()[track.stream.slot].time_base;
        }
        Ok(Self {
            mux,
            temporary,
            destination,
            video: video_context,
            audio: audio_context,
            write_spool: None,
            read_spool: None,
        })
    }

    /// Starts bounded compressed packet deferral before audio Pass 1 completes.
    pub fn defer_video_packets(&mut self) {
        if self.write_spool.is_none() && self.read_spool.is_none() {
            let spool_dir = self
                .destination
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
            self.write_spool = Some(PacketSpool::new(DEFAULT_PACKET_MEMORY, spool_dir));
        }
    }

    /// The caller can now provide audio. Deferred video will be consumed in
    /// timestamp order alongside audio, with no second video encode.
    pub fn begin_muxing_audio(&mut self) -> Result<(), MediaError> {
        if let Some(spool) = self.write_spool.take() {
            self.read_spool = Some(spool.into_reader()?);
        }
        Ok(())
    }

    /// After catching up audio to the video production position, permits the
    /// small remaining reorder tail to continue through the muxer normally.
    pub fn finish_deferred_video(&mut self) -> Result<(), MediaError> {
        self.mux_spooled_video(i64::MAX)
    }

    fn mux_spooled_video(&mut self, time_us: i64) -> Result<(), MediaError> {
        if let Some(spool) = &mut self.read_spool {
            let mux = &mut self.mux;
            if spool.drain_to(time_us, self.video.stream.mux_time_base, |packet| {
                write_packet(mux, packet)
            })? {
                self.read_spool = None;
            }
        }
        Ok(())
    }

    /// Maximum number of PCM frames per audio submission. The last call may be shorter.
    #[must_use]
    pub fn audio_block_frames(&self) -> Option<usize> {
        self.audio.as_ref().map(|track| track.max_frames)
    }

    /// Encodes a pooled frame prepared by the readback stage without another CPU copy.
    pub fn write_prepared_video(&mut self, input: &mut EncodeInputFrame) -> Result<(), MediaError> {
        if self.read_spool.is_some() {
            return Err(MediaError::InvalidData(
                "cannot write video packets while deferred packets are pending".to_owned(),
            ));
        }
        let NativeVideo {
            context,
            hardware,
            software_format,
            next_pts,
            stream,
        } = &mut self.video;
        let slot = &mut input.frame;
        if slot.width != context.width
            || slot.height != context.height
            || slot.format != *software_format
        {
            return Err(MediaError::InvalidData(
                "readback frame geometry does not match the video encoder".to_owned(),
            ));
        }
        slot.set_pts(*next_pts);
        if let Some(frames) = hardware {
            let mut surface = AVFrame::new();
            frames
                .get_buffer(&mut surface)
                .map_err(|error| encoding_error("allocate hardware encode frame", error))?;
            // SAFETY: both frames are live; copy the limited Bt.709 properties
            // prepared by EncodeInputFrame onto the hardware surface.
            unsafe {
                let source = slot.as_ptr();
                let target = surface.as_mut_ptr();
                (*target).color_range = (*source).color_range;
                (*target).colorspace = (*source).colorspace;
                (*target).color_primaries = (*source).color_primaries;
                (*target).color_trc = (*source).color_trc;
                (*target).chroma_location = (*source).chroma_location;
            }
            surface
                .hwframe_transfer_data(slot)
                .map_err(|error| encoding_error("upload hardware encode frame", error))?;
            surface.set_pts(*next_pts);
            context.send_frame(Some(&surface))
        } else {
            context.send_frame(Some(slot))
        }
        .map_err(|error| encoding_error("send video frame", error))?;
        *next_pts = next_pts
            .checked_add(1)
            .ok_or_else(|| MediaError::InvalidData("video timestamp overflow".to_owned()))?;
        drain(context, *stream, true, |packet| {
            if let Some(spool) = &mut self.write_spool {
                spool.push(packet)
            } else if self.read_spool.is_some() {
                Err(MediaError::InvalidData(
                    "cannot write video packets while deferred packets are pending".to_owned(),
                ))
            } else {
                write_packet(&mut self.mux, packet)
            }
        })
    }

    /// Sends one chronological, mono/stereo interleaved PCM block.
    pub fn write_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        let track = self
            .audio
            .as_mut()
            .ok_or_else(|| MediaError::InvalidData("output has no audio stream".to_owned()))?;
        if samples.is_empty() || !samples.len().is_multiple_of(track.channels) {
            return Err(MediaError::InvalidData(
                "invalid interleaved audio plane length".to_owned(),
            ));
        }
        let frames = samples.len() / track.channels;
        if frames > track.max_frames {
            return Err(MediaError::InvalidData(
                "audio block exceeds codec frame size".to_owned(),
            ));
        }
        if track.short_tail_written {
            return Err(MediaError::InvalidData(
                "audio data received after a short final block".to_owned(),
            ));
        }
        if frames < track.max_frames {
            track.short_tail_written = true;
        }
        track.slot.set_nb_samples(track.max_frames as i32);
        track
            .slot
            .make_writable()
            .map_err(|error| encoding_error("get writable audio frame", error))?;
        track.slot.set_nb_samples(frames as i32);
        copy_audio(&mut track.slot, samples, track.channels, frames)?;
        track.slot.set_pts(track.next_pts);
        track
            .context
            .send_frame(Some(&track.slot))
            .map_err(|error| encoding_error("send audio frame", error))?;
        track.next_pts = track
            .next_pts
            .checked_add(frames as i64)
            .ok_or_else(|| MediaError::InvalidData("audio timestamp overflow".to_owned()))?;
        let audio_cutoff = kerframe_core::round_i128(
            i128::from(track.next_pts) * 1_000_000,
            i128::from(track.context.sample_rate),
        )
        .clamp(0, i128::from(i64::MAX)) as i64;
        drain(&mut track.context, track.stream, false, |packet| {
            write_packet(&mut self.mux, packet)
        })?;
        self.mux_spooled_video(audio_cutoff)
    }

    /// Flushes delayed packets, writes the trailer and atomically publishes the file.
    pub fn finish(mut self) -> Result<(), MediaError> {
        self.begin_muxing_audio()?;
        self.finish_deferred_video()?;
        let Self {
            mux,
            temporary,
            destination,
            video,
            audio,
            ..
        } = self;
        // Taking ownership inside this helper guarantees the muxer closes before
        // `temporary` drops on every early `?` path (Windows sharing contract).
        flush_codecs_and_trailer(mux, video, audio)?;
        let file = std::fs::OpenOptions::new().write(true).open(&temporary)?;
        file.sync_all()?;
        drop(file);
        temporary
            .persist(&destination)
            .map_err(|error| MediaError::Io(error.error))?;
        #[cfg(unix)]
        if let Some(parent) = destination.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

fn flush_codecs_and_trailer(
    mut mux: AVFormatContextOutput,
    mut video: NativeVideo,
    mut audio: Option<NativeAudio>,
) -> Result<(), MediaError> {
    video
        .context
        .send_frame(None)
        .map_err(|error| encoding_error("flush video codec", error))?;
    drain(&mut video.context, video.stream, true, |packet| {
        write_packet(&mut mux, packet)
    })?;
    if let Some(track) = &mut audio {
        track
            .context
            .send_frame(None)
            .map_err(|error| encoding_error("flush audio codec", error))?;
        drain(&mut track.context, track.stream, false, |packet| {
            write_packet(&mut mux, packet)
        })?;
    }
    mux.write_trailer()
        .map_err(|error| encoding_error("write container trailer", error))
}

impl NativeVideo {
    fn open(spec: &VideoEncodeSpec, requires_headers: bool) -> Result<Self, MediaError> {
        let (width, height) = checked_video_dimensions(spec)?;
        let name = checked_string(&spec.encoder, "video encoder")?;
        let codec = AVCodec::find_encoder_by_name(&name).ok_or_else(|| {
            MediaError::Unsupported(format!("video encoder {} is not linked", spec.encoder))
        })?;
        let software = pixel_format(spec.pixel_format);
        let fps = AVRational {
            num: i32::try_from(spec.fps.num).map_err(|_| {
                MediaError::InvalidData("frame rate numerator is outside FFmpeg range".to_owned())
            })?,
            den: i32::try_from(spec.fps.den).map_err(|_| {
                MediaError::InvalidData("frame rate denominator is outside FFmpeg range".to_owned())
            })?,
        };
        let time_base = AVRational {
            num: fps.den,
            den: fps.num,
        };
        let make_context = || -> Result<AVCodecContext, MediaError> {
            let mut context = AVCodecContext::new(&codec);
            context.set_width(width);
            context.set_height(height);
            context.set_time_base(time_base);
            context.set_framerate(fps);
            context.set_pix_fmt(software);
            context.set_sample_aspect_ratio(AVRational { num: 1, den: 1 });
            if requires_headers {
                context.set_flags(context.flags | (ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32));
            }
            // SAFETY: context is exclusive and unopened. These standard fields
            // mirror the limited Bt.709 output pass, not untrusted input metadata.
            unsafe {
                let raw = &mut *context.as_mut_ptr();
                raw.color_range = ffi::AVCOL_RANGE_MPEG;
                raw.colorspace = ffi::AVCOL_SPC_BT709;
                raw.color_primaries = ffi::AVCOL_PRI_BT709;
                raw.color_trc = ffi::AVCOL_TRC_BT709;
                raw.chroma_sample_location = ffi::AVCHROMA_LOC_LEFT;
            }
            Ok(context)
        };
        let target = hardware_target(&spec.encoder);
        let pool_size = target.map_or(0, |target| hardware_pool_size(target, spec));
        let (context, hardware) = match target {
            None => {
                let mut context = make_context()?;
                open_video_codec(&mut context, spec)?;
                (context, None)
            }
            Some(HardwareTarget::Vaapi) => {
                let nodes = crate::native_codec::vaapi_nodes();
                if nodes.is_empty() {
                    return Err(MediaError::Unsupported(
                        "no VAAPI render device is available".to_owned(),
                    ));
                }
                let mut last_error = None;
                let mut opened = None;
                for node in nodes {
                    let mut context = make_context()?;
                    let device = checked_string(node.to_string_lossy(), "VAAPI device")?;
                    match attach_hardware(
                        &mut context,
                        HardwareTarget::Vaapi,
                        Some(device.as_c_str()),
                        software,
                        width,
                        height,
                        pool_size,
                    ) {
                        Ok(pool) => match open_video_codec(&mut context, spec) {
                            Ok(()) => {
                                opened = Some((context, Some(pool)));
                                break;
                            }
                            Err(error) => last_error = Some(error),
                        },
                        Err(error) => last_error = Some(error),
                    }
                }
                opened.ok_or_else(|| {
                    last_error.unwrap_or_else(|| {
                        MediaError::Unsupported("no usable VAAPI render device".to_owned())
                    })
                })?
            }
            Some(target) => {
                let mut context = make_context()?;
                let pool = attach_hardware(
                    &mut context,
                    target,
                    None,
                    software,
                    width,
                    height,
                    pool_size,
                )?;
                open_video_codec(&mut context, spec)?;
                (context, Some(pool))
            }
        };

        Ok(Self {
            context,
            hardware,
            software_format: software,
            next_pts: 0,
            stream: placeholder_time_base(time_base),
        })
    }
}

#[derive(Clone, Copy)]
enum HardwareTarget {
    Vaapi,
    Qsv,
    Vulkan,
}

fn hardware_target(id: &str) -> Option<HardwareTarget> {
    if id.ends_with("_vaapi") {
        Some(HardwareTarget::Vaapi)
    } else if id.ends_with("_qsv") {
        Some(HardwareTarget::Qsv)
    } else if id.ends_with("_vulkan") {
        Some(HardwareTarget::Vulkan)
    } else {
        None
    }
}

fn hardware_pool_size(target: HardwareTarget, spec: &VideoEncodeSpec) -> i32 {
    match target {
        HardwareTarget::Vulkan => 0,
        HardwareTarget::Vaapi | HardwareTarget::Qsv => {
            let value = |key: &str| {
                spec.options
                    .get(key)
                    .and_then(|raw| raw.trim().parse::<u32>().ok())
                    .unwrap_or(0)
            };
            let needed = value("rc-lookahead")
                .saturating_add(value("bf"))
                .saturating_add(16)
                .max(32);
            i32::try_from(needed).unwrap_or(i32::MAX)
        }
    }
}

fn open_video_codec(
    context: &mut AVCodecContext,
    spec: &VideoEncodeSpec,
) -> Result<(), MediaError> {
    let mut dictionary = None;
    for (key, value) in &spec.options {
        let key = checked_string(key, "encoder option name")?;
        let value = checked_string(value, "encoder option value")?;
        dictionary = Some(match dictionary {
            Some(dict) => AVDictionary::set(dict, &key, &value, 0),
            None => AVDictionary::new(&key, &value, 0),
        });
    }
    let remaining = context
        .open(dictionary)
        .map_err(|error| encoding_error("open video codec", error))?;
    if let Some(unknown) = remaining {
        let names: Vec<_> = unknown
            .iter()
            .map(|entry| entry.key().to_string_lossy().into_owned())
            .collect();
        if !names.is_empty() {
            return Err(MediaError::InvalidData(format!(
                "unrecognized video encoder options: {}",
                names.join(", ")
            )));
        }
    }
    Ok(())
}

fn attach_hardware(
    context: &mut AVCodecContext,
    target: HardwareTarget,
    name: Option<&std::ffi::CStr>,
    sw_format: ffi::AVPixelFormat,
    width: i32,
    height: i32,
    pool_size: i32,
) -> Result<AVHWFramesContext, MediaError> {
    let (device_kind, hardware_format) = match target {
        HardwareTarget::Vaapi => (ffi::AV_HWDEVICE_TYPE_VAAPI, ffi::AV_PIX_FMT_VAAPI),
        HardwareTarget::Qsv => (ffi::AV_HWDEVICE_TYPE_QSV, ffi::AV_PIX_FMT_QSV),
        HardwareTarget::Vulkan => (ffi::AV_HWDEVICE_TYPE_VULKAN, ffi::AV_PIX_FMT_VULKAN),
    };
    let device = AVHWDeviceContext::create(device_kind, name, None, 0)
        .map_err(|error| encoding_error("create hardware encoder device", error))?;
    let mut pool = device.hwframe_ctx_alloc();
    {
        let raw = pool.data();
        raw.format = hardware_format;
        raw.sw_format = sw_format;
        raw.width = width;
        raw.height = height;
        raw.initial_pool_size = pool_size;
    }
    pool.init()
        .map_err(|error| encoding_error("initialize hardware frame pool", error))?;
    context.set_pix_fmt(hardware_format);
    context.set_hw_device_ctx(device);
    context.set_hw_frames_ctx(pool.clone());
    Ok(pool)
}

fn checked_video_dimensions(spec: &VideoEncodeSpec) -> Result<(i32, i32), MediaError> {
    if !within_frame_budget(i64::from(spec.width), i64::from(spec.height))
        || !spec.width.is_multiple_of(2)
        || !spec.height.is_multiple_of(2)
        || !spec.fps.is_valid()
    {
        return Err(MediaError::InvalidData(
            "video output requires supported even dimensions and frame rate".to_owned(),
        ));
    }
    Ok((spec.width as i32, spec.height as i32))
}

impl NativeAudio {
    fn open(spec: AudioEncodeSpec, requires_headers: bool) -> Result<Self, MediaError> {
        if !(1..=2).contains(&spec.channels)
            || !(8_000..=192_000).contains(&spec.sample_rate)
            || spec.bitrate_kbps == 0
        {
            return Err(MediaError::InvalidData(
                "native audio requires a supported mono/stereo rate and a positive bitrate"
                    .to_owned(),
            ));
        }
        let (codec_name, format) = match spec.codec {
            AudioCodec::Aac => (c"aac", ffi::AV_SAMPLE_FMT_FLTP),
            AudioCodec::Opus => (c"libopus", ffi::AV_SAMPLE_FMT_FLT),
        };
        let codec = AVCodec::find_encoder_by_name(codec_name).ok_or_else(|| {
            MediaError::Unsupported(format!(
                "audio encoder {} is not linked",
                codec_name.to_string_lossy()
            ))
        })?;
        let mut context = AVCodecContext::new(&codec);
        let rate = spec.sample_rate as i32;
        let channels = i32::from(spec.channels);
        let time_base = AVRational { num: 1, den: rate };
        context.set_sample_rate(rate);
        context.set_time_base(time_base);
        context.set_sample_fmt(format);
        context.set_ch_layout(AVChannelLayout::from_nb_channels(channels).into_inner());
        context.set_bit_rate(i64::from(spec.bitrate_kbps) * 1000);
        if requires_headers {
            context.set_flags(context.flags | (ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32));
        }
        context
            .open(None)
            .map_err(|error| encoding_error("open audio codec", error))?;
        let frames = context.frame_size;
        if frames <= 0 || frames > 16_384 {
            return Err(MediaError::Unsupported(
                "audio codec has an unsupported frame size".to_owned(),
            ));
        }
        let mut slot = AVFrame::new();
        slot.set_ch_layout(AVChannelLayout::from_nb_channels(channels).into_inner());
        slot.set_format(format);
        slot.set_sample_rate(rate);
        slot.set_nb_samples(frames);
        slot.alloc_buffer()
            .map_err(|error| encoding_error("allocate audio frame", error))?;
        Ok(Self {
            context,
            slot,
            channels: channels as usize,
            max_frames: frames as usize,
            expected_frames: spec.expected_frames,
            short_tail_written: false,
            next_pts: 0,
            stream: placeholder_time_base(time_base),
        })
    }
}

fn add_stream(
    mux: &mut AVFormatContextOutput,
    context: &AVCodecContext,
    fps: Option<AVRational>,
) -> Result<StreamRef, MediaError> {
    let slot = mux.nb_streams as usize;
    let mut stream = mux.new_stream();
    stream.set_time_base(context.time_base);
    if let Some(fps) = fps {
        stream.set_avg_frame_rate(fps);
    }
    stream.codecpar_mut().from_context(context);
    if usize::try_from(stream.index).ok() != Some(slot) {
        return Err(MediaError::InvalidData(
            "muxer stream index is inconsistent".to_owned(),
        ));
    }
    Ok(StreamRef {
        slot,
        encode_time_base: context.time_base,
        mux_time_base: context.time_base,
    })
}

fn placeholder_time_base(base: AVRational) -> StreamRef {
    StreamRef {
        slot: 0,
        encode_time_base: base,
        mux_time_base: base,
    }
}

fn drain(
    codec: &mut AVCodecContext,
    stream: StreamRef,
    video: bool,
    mut emit: impl FnMut(AVPacket) -> Result<(), MediaError>,
) -> Result<(), MediaError> {
    loop {
        match codec.receive_packet() {
            Ok(mut packet) => {
                prepare_packet(&mut packet, stream, video);
                emit(packet)?;
            }
            Err(RsmpegError::EncoderDrainError | RsmpegError::EncoderFlushedError) => return Ok(()),
            Err(error) => return Err(encoding_error("read codec output packet", error)),
        }
    }
}

fn write_packet(mux: &mut AVFormatContextOutput, mut packet: AVPacket) -> Result<(), MediaError> {
    mux.interleaved_write_frame(&mut packet)
        .map_err(|error| encoding_error("mux encoded packet", error))
}

fn prepare_packet(packet: &mut AVPacket, stream: StreamRef, video: bool) {
    if video && packet.duration <= 0 {
        packet.set_duration(1);
    }
    packet.set_stream_index(stream.slot as i32);
    packet.rescale_ts(stream.encode_time_base, stream.mux_time_base);
}

fn pixel_format(format: ExportPixelFormat) -> ffi::AVPixelFormat {
    match format {
        ExportPixelFormat::Nv12 => ffi::AV_PIX_FMT_NV12,
        ExportPixelFormat::P010le => ffi::AV_PIX_FMT_P010LE,
        ExportPixelFormat::Yuv420p => ffi::AV_PIX_FMT_YUV420P,
        ExportPixelFormat::Yuv420p10le => ffi::AV_PIX_FMT_YUV420P10LE,
    }
}

fn video_planes(format: ExportPixelFormat, width: usize, height: usize) -> Vec<(usize, usize)> {
    match format {
        ExportPixelFormat::Nv12 => vec![(width, height), (width, height / 2)],
        ExportPixelFormat::P010le => vec![(2 * width, height), (2 * width, height / 2)],
        ExportPixelFormat::Yuv420p => vec![
            (width, height),
            (width / 2, height / 2),
            (width / 2, height / 2),
        ],
        ExportPixelFormat::Yuv420p10le => vec![
            (2 * width, height),
            (width, height / 2),
            (width, height / 2),
        ],
    }
}

fn copy_video_rows(
    frame: &mut AVFrame,
    mut bytes: &[u8],
    planes: &[(usize, usize)],
) -> Result<(), MediaError> {
    let size = planes
        .iter()
        .map(|&(width, height)| width * height)
        .sum::<usize>();
    if bytes.len() != size {
        return Err(MediaError::InvalidData(format!(
            "native video frame expected {size} bytes, got {}",
            bytes.len()
        )));
    }
    for (plane, &(row_bytes, rows)) in planes.iter().enumerate() {
        let stride = usize::try_from(frame.linesize[plane]).unwrap_or(0);
        let base = frame.data[plane];
        if base.is_null() || stride < row_bytes {
            return Err(MediaError::InvalidData(
                "video encoder frame plane has invalid data or row stride".to_owned(),
            ));
        }
        let (input, rest) = bytes.split_at(row_bytes * rows);
        for (row, source) in input.chunks(row_bytes).enumerate() {
            // SAFETY: frame's make_writable used AVFrame-owned buffers of these
            // dimensions and format. The checked row length is no larger than
            // the stride; source is a distinct mapped GPU staging allocation.
            unsafe {
                std::ptr::copy_nonoverlapping(source.as_ptr(), base.add(row * stride), row_bytes);
            }
        }
        bytes = rest;
    }
    Ok(())
}

fn copy_audio(
    frame: &mut AVFrame,
    data: &[f32],
    channels: usize,
    frames: usize,
) -> Result<(), MediaError> {
    let planar = frame.format == ffi::AV_SAMPLE_FMT_FLTP;
    let planes = if planar { channels } else { 1 };
    let stride = usize::try_from(frame.linesize[0]).unwrap_or(0);
    let extent = if planar { frames } else { data.len() };
    if stride < extent * size_of::<f32>() {
        return Err(MediaError::InvalidData(
            "audio encoder frame has a short buffer".to_owned(),
        ));
    }
    for plane in 0..planes {
        let base = frame.data[plane].cast::<f32>();
        if base.is_null() || !base.is_aligned() {
            return Err(MediaError::InvalidData(
                "audio encoder frame has an invalid plane".to_owned(),
            ));
        }
        // SAFETY: FFmpeg allocated this plane for the validated layout and
        // sample count. We hold unique writable access and copy at most extent samples.
        let out = unsafe { std::slice::from_raw_parts_mut(base, extent) };
        let read = |sample: f32| {
            if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        if planar {
            for (dst, src) in out.iter_mut().zip(data[plane..].iter().step_by(channels)) {
                *dst = read(*src);
            }
        } else {
            for (dst, src) in out.iter_mut().zip(data) {
                *dst = read(*src);
            }
        }
    }
    Ok(())
}

fn checked_string(value: impl AsRef<str>, description: &str) -> Result<CString, MediaError> {
    CString::new(value.as_ref())
        .map_err(|_| MediaError::InvalidData(format!("{description} contains NUL")))
}

fn encoding_error(stage: &str, error: impl std::fmt::Display) -> MediaError {
    MediaError::Ffmpeg(format!("{stage}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kerframe_core::{AudioCodec, EncoderKind, ExportPixelFormat, Rational};
    use rsmpeg::avcodec::AVCodec;

    use super::{AudioEncodeSpec, EncodeInputFrame, MediaEncoder, VideoEncodeSpec};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        dir.join(format!("{}-{seq}-{name}", std::process::id()))
    }

    fn software_h264() -> Option<String> {
        let detected = crate::encoders::detect_software_encoders();
        for preferred in ["libx264", "libopenh264"] {
            if detected
                .iter()
                .any(|info| info.available && info.id == preferred)
            {
                return Some(preferred.to_owned());
            }
        }
        detected
            .into_iter()
            .find(|info| {
                info.available && info.codec == "h264" && info.kind == EncoderKind::Software
            })
            .map(|info| info.id)
    }

    fn video_spec(
        encoder: &str,
        pixel_format: ExportPixelFormat,
        width: u32,
        height: u32,
    ) -> VideoEncodeSpec {
        VideoEncodeSpec {
            encoder: encoder.to_owned(),
            width,
            height,
            fps: Rational::new(30, 1),
            pixel_format,
            expected_frames: 2,
            options: BTreeMap::new(),
        }
    }

    fn video_bytes(format: ExportPixelFormat, width: u32, height: u32) -> usize {
        let pixels = width as usize * height as usize;
        match format {
            ExportPixelFormat::Nv12 | ExportPixelFormat::Yuv420p => pixels * 3 / 2,
            ExportPixelFormat::P010le | ExportPixelFormat::Yuv420p10le => pixels * 3,
        }
    }

    fn encode_two_frames(
        path: &std::path::Path,
        spec: &VideoEncodeSpec,
    ) -> Result<(), crate::MediaError> {
        let mut encoder = MediaEncoder::create(path, spec, None)?;
        let mut input = EncodeInputFrame::new(spec)?;
        let zeros = vec![0_u8; video_bytes(spec.pixel_format, spec.width, spec.height)];
        for _ in 0..2 {
            input.copy_from(&zeros)?;
            encoder.write_prepared_video(&mut input)?;
        }
        encoder.finish()
    }

    #[test]
    fn encodes_all_native_pixel_formats() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        for format in [
            ExportPixelFormat::Yuv420p,
            ExportPixelFormat::Nv12,
            ExportPixelFormat::Yuv420p10le,
            ExportPixelFormat::P010le,
        ] {
            let spec = video_spec("rawvideo", format, 64, 64);
            let path = unique_path(dir.path(), &format!("{format:?}.nut"));
            encode_two_frames(&path, &spec)
                .map_err(|error| std::io::Error::other(format!("rawvideo/{format:?}: {error}")))?;
            assert!(path.exists());
            assert!(std::fs::metadata(&path)?.len() > 0);
        }
        Ok(())
    }

    #[test]
    fn libsvtav1_encodes_10bit_frames() -> Result<(), Box<dyn std::error::Error>> {
        let available = crate::encoders::detect_software_encoders()
            .into_iter()
            .any(|info| info.available && info.id == "libsvtav1");
        if !available {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let mut spec = video_spec("libsvtav1", ExportPixelFormat::Yuv420p10le, 64, 64);
        spec.options.insert("preset".to_owned(), "8".to_owned());
        let path = unique_path(dir.path(), "svtav1-10bit.mp4");
        encode_two_frames(&path, &spec).map_err(std::io::Error::other)?;
        assert!(path.exists());
        assert!(std::fs::metadata(&path)?.len() > 0);
        Ok(())
    }

    #[test]
    fn short_final_audio_block_works_for_aac_and_opus() -> Result<(), Box<dyn std::error::Error>> {
        let Some(encoder_id) = software_h264() else {
            return Ok(());
        };
        let dir = tempfile::tempdir()?;
        for (codec, extension, codec_name) in [
            (AudioCodec::Aac, "mp4", c"aac"),
            (AudioCodec::Opus, "mkv", c"libopus"),
        ] {
            if AVCodec::find_encoder_by_name(codec_name).is_none() {
                continue;
            }
            let spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
            let audio = AudioEncodeSpec {
                codec,
                bitrate_kbps: 96,
                sample_rate: 48_000,
                channels: 2,
                expected_frames: 2_000,
            };
            let path = unique_path(dir.path(), &format!("short-{extension}.{extension}"));
            let mut encoder = MediaEncoder::create(&path, &spec, Some(audio))?;
            let mut input = EncodeInputFrame::new(&spec)?;
            let zeros = vec![0_u8; video_bytes(spec.pixel_format, 64, 64)];
            input.copy_from(&zeros)?;
            encoder.write_prepared_video(&mut input)?;
            let block = encoder.audio_block_frames().ok_or("missing audio block")?;
            encoder.write_audio(&vec![0.0; block * 2])?;
            encoder.write_audio(&vec![0.0; 123 * 2])?;
            assert!(encoder.write_audio(&vec![0.0; block * 2]).is_err());
            input.copy_from(&zeros)?;
            encoder.write_prepared_video(&mut input)?;
            encoder.finish()?;
            assert!(path.exists());
            assert!(std::fs::metadata(&path)?.len() > 0);
        }
        Ok(())
    }

    #[test]
    fn unknown_option_and_drop_cleanup_are_safe() -> Result<(), Box<dyn std::error::Error>> {
        let Some(encoder_id) = software_h264() else {
            return Ok(());
        };
        let dir = tempfile::tempdir()?;
        let mut spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
        spec.options
            .insert("definitely_not_an_option".to_owned(), "1".to_owned());
        let path = dir.path().join("unknown.mp4");
        let error = MediaEncoder::create(&path, &spec, None)
            .err()
            .ok_or("unknown encoder option must fail")?;
        assert!(
            error
                .to_string()
                .contains("unrecognized video encoder options")
        );
        assert!(!path.exists());

        let path = dir.path().join("drop.mp4");
        std::fs::write(&path, b"existing")?;
        let drop_spec = video_spec(&encoder_id, ExportPixelFormat::Yuv420p, 64, 64);
        let encoder = MediaEncoder::create(&path, &drop_spec, None)?;
        drop(encoder);
        assert_eq!(std::fs::read(&path)?, b"existing");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                name.to_str()
                    .is_some_and(|name| name.starts_with(".kerframe-export-"))
                    .then(|| entry.path())
            })
            .collect();
        assert!(leftovers.is_empty(), "leftover temp paths: {leftovers:?}");
        Ok(())
    }

    #[test]
    fn write_prepared_video_rejects_pending_deferred_packets()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let spec = video_spec("rawvideo", ExportPixelFormat::Yuv420p, 64, 64);
        let path = unique_path(dir.path(), "deferred.nut");
        let mut encoder = MediaEncoder::create(&path, &spec, None)?;
        encoder.defer_video_packets();
        let mut input = EncodeInputFrame::new(&spec)?;
        let zeros = vec![0_u8; video_bytes(spec.pixel_format, 64, 64)];
        input.copy_from(&zeros)?;
        encoder.write_prepared_video(&mut input)?;
        encoder.begin_muxing_audio()?;
        let error = encoder
            .write_prepared_video(&mut input)
            .expect_err("pending deferred packets must block new video");
        assert!(
            error.to_string().contains("deferred packets are pending"),
            "{error}"
        );
        encoder.finish_deferred_video()?;
        encoder.finish()?;
        Ok(())
    }
}
