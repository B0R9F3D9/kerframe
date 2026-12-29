//! `cpal` output configuration, device enumeration and stream reopening.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use kerframe_core::TimeUs;
use kerframe_core::settings::HardwareSettings;

use super::{
    AudioDeviceReader, CLOCK, DeviceInfo, DeviceTiming, MAX_RING_FRAMES, Outlet, PlaybackError,
    RING_FRAMES, ShuttleRate, device_audio_ring, monotonic_ns,
};

/// Output device configuration applied through [`super::PlaybackCommand::ReconfigureAudio`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOutputConfig {
    /// Host name (`WASAPI`, `CoreAudio`, `ALSA`, `PipeWire`, ...); `None` uses the default host.
    pub host: Option<String>,
    /// Output device name; `None` uses the host default device.
    pub device: Option<String>,
    /// Target stream sample rate; `None` uses the device default.
    pub sample_rate: Option<u32>,
    /// Fixed output buffer size in frames; `None` uses the device default.
    pub buffer_frames: Option<u32>,
    /// Whether a disconnected or failed device reopens automatically with backoff.
    pub reconnect: bool,
}

impl Default for AudioOutputConfig {
    fn default() -> Self {
        Self {
            host: None,
            device: None,
            sample_rate: None,
            buffer_frames: None,
            reconnect: true,
        }
    }
}

impl AudioOutputConfig {
    /// Builds the audio configuration from persisted `settings.json.hardware`.
    #[must_use]
    pub fn from_hardware(settings: &HardwareSettings) -> Self {
        Self {
            host: settings.audio_host.clone(),
            device: settings.audio_device.clone(),
            sample_rate: settings.audio_sample_rate,
            buffer_frames: settings.audio_buffer_frames,
            reconnect: settings.audio_reconnect,
        }
    }

    /// Whether a lost/failed output device reopens automatically with backoff or waits for a
    /// manual [`super::PlaybackCommand::ReconfigureAudio`].
    #[must_use]
    pub(super) const fn reconnects(&self) -> bool {
        self.reconnect
    }
}

/// One available `cpal` host and its output devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioHostInfo {
    pub name: String,
    pub is_default: bool,
    pub devices: Vec<AudioDeviceInfo>,
}

/// One available output device on a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub host: String,
    pub name: String,
    pub is_default: bool,
}

/// Enumerates available `cpal` hosts and output devices. Call from a background thread.
#[must_use]
pub fn enumerate_audio_outputs() -> Vec<AudioHostInfo> {
    let default_id = cpal::default_host().id();
    let mut hosts = Vec::new();
    for host_id in cpal::available_hosts() {
        let Ok(host) = cpal::host_from_id(host_id) else {
            continue;
        };
        let host_name = host_id.name().to_owned();
        let default_device = host
            .default_output_device()
            .and_then(|device| device.description().ok())
            .map(|description| description.name().to_owned());
        let mut devices = Vec::new();
        if let Ok(iter) = host.output_devices() {
            for device in iter {
                let name = device.description().map_or_else(
                    |_| "Unknown output".to_owned(),
                    |description| description.name().to_owned(),
                );
                let is_default = default_device.as_deref() == Some(name.as_str());
                devices.push(AudioDeviceInfo {
                    host: host_name.clone(),
                    name,
                    is_default,
                });
            }
        }
        hosts.push(AudioHostInfo {
            name: host_name,
            is_default: host_id == default_id,
            devices,
        });
    }
    hosts
}

pub(super) fn resolve_host(config_host: &Option<String>) -> cpal::Host {
    let default = cpal::default_host();
    let Some(name) = config_host
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return default;
    };
    match cpal::HostId::from_str(name) {
        Ok(id) => match cpal::host_from_id(id) {
            Ok(host) => host,
            Err(error) => {
                tracing::warn!(host = name, %error, "audio host unavailable; using default host");
                default
            }
        },
        Err(error) => {
            tracing::warn!(host = name, %error, "unknown audio host; using default host");
            default
        }
    }
}

fn choose_output_device(
    host: &cpal::Host,
    config_device: &Option<String>,
) -> Result<cpal::Device, PlaybackError> {
    if let Some(name) = config_device
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                let device_name = device
                    .description()
                    .map(|description| description.name().to_owned())
                    .unwrap_or_default();
                if device_name.eq_ignore_ascii_case(name) {
                    return Ok(device);
                }
            }
        }
        tracing::warn!(
            device = name,
            "configured audio output device unavailable; using default device"
        );
    }
    host.default_output_device()
        .ok_or(PlaybackError::MissingOutput)
}

/// Whether the configured output device in `config` is still the device opened in `old`.
pub(super) fn same_output_device(
    host: &cpal::Host,
    config: &AudioOutputConfig,
    old: &Outlet,
) -> bool {
    if !config.reconnect {
        return true;
    }
    let current = if let Some(name) = config
        .device
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        host.output_devices().ok().and_then(|mut devices| {
            devices.find(|device| {
                device
                    .description()
                    .map(|description| description.name().eq_ignore_ascii_case(name))
                    .unwrap_or(false)
            })
        })
    } else {
        host.default_output_device()
    };
    current.and_then(|device| device.id().ok()) == old.id
}

fn resolve_sample_format(
    device: &cpal::Device,
    config: &AudioOutputConfig,
    preferred: &cpal::SupportedStreamConfig,
) -> Option<(SampleFormat, u16, u32)> {
    let requested_rate = config.sample_rate?;
    let sample_format = preferred.sample_format();
    let channels = preferred.channels();
    let device_rate = preferred.sample_rate();
    if !(8_000..=192_000).contains(&requested_rate) {
        tracing::warn!(
            requested_rate,
            "audio sample rate out of range; using device default"
        );
        return None;
    }
    if requested_rate == device_rate {
        return Some((sample_format, channels, requested_rate));
    }

    let mut selected = None;
    if let Ok(ranges) = device.supported_output_configs() {
        for range in ranges {
            if range.min_sample_rate() <= requested_rate
                && requested_rate <= range.max_sample_rate()
            {
                let score = u8::from(range.channels() == channels) * 2
                    + u8::from(range.sample_format() == sample_format);
                if selected.is_none_or(|(best, _, _)| score > best) {
                    selected = Some((score, range.sample_format(), range.channels()));
                }
            }
        }
    }
    if let Some((_, format, selected_channels)) = selected {
        Some((format, selected_channels, requested_rate))
    } else {
        tracing::warn!(
            requested_rate,
            device_rate,
            "audio sample rate unsupported; using device default"
        );
        None
    }
}

fn resolve_buffer_size(
    configured: Option<u32>,
    device_default: cpal::BufferSize,
) -> cpal::BufferSize {
    let Some(frames) = configured else {
        return device_default;
    };
    if (32..=8192).contains(&frames) {
        return cpal::BufferSize::Fixed(frames);
    }
    tracing::warn!(
        frames,
        "audio buffer size out of range; using device default"
    );
    device_default
}

fn resolve_stream_config(
    device: &cpal::Device,
    config: &AudioOutputConfig,
) -> Result<(SampleFormat, cpal::StreamConfig), PlaybackError> {
    let preferred = device.default_output_config()?;
    let mut sample_format = preferred.sample_format();
    let mut channels = preferred.channels();
    let mut sample_rate = preferred.sample_rate();

    if let Some((format, selected_channels, rate)) =
        resolve_sample_format(device, config, &preferred)
    {
        sample_format = format;
        channels = selected_channels;
        sample_rate = rate;
    }

    let buffer_size = resolve_buffer_size(config.buffer_frames, preferred.config().buffer_size);
    if channels == 0 {
        return Err(PlaybackError::Config("output has no channels"));
    }
    let stream_config = cpal::StreamConfig {
        channels,
        sample_rate,
        buffer_size,
    };
    Ok((sample_format, stream_config))
}

pub(super) fn open_output(
    telemetry: Option<Arc<kerframe_core::telemetry::TelemetryStore>>,
    host: &cpal::Host,
    config: &AudioOutputConfig,
    position: TimeUs,
    session_id: u64,
    command_id: u64,
) -> Result<(Outlet, DeviceInfo), PlaybackError> {
    let device = choose_output_device(host, &config.device)?;
    let id = device.id().ok();
    let (sample_format, stream_config) = resolve_stream_config(&device, config)?;
    let channels = stream_config.channels;
    let sample_rate = stream_config.sample_rate;
    let ring_frames = ((sample_rate as usize / 10)
        .max(config.buffer_frames.unwrap_or(0) as usize * 4))
    .clamp(RING_FRAMES, MAX_RING_FRAMES);
    let (mut writer, mut reader) = device_audio_ring(ring_frames)?;
    reader.telemetry = telemetry.clone();
    if !writer.try_set_anchor_tagged(position, ShuttleRate::PAUSED, session_id, command_id) {
        return Err(PlaybackError::Config(
            "cannot seed the initial output anchor",
        ));
    }
    let failed = Arc::new(AtomicBool::new(false));
    let stream = match sample_format {
        SampleFormat::I8 => build::<i8>(&device, stream_config, reader, &failed),
        SampleFormat::I16 => build::<i16>(&device, stream_config, reader, &failed),
        SampleFormat::I24 => build::<cpal::I24>(&device, stream_config, reader, &failed),
        SampleFormat::I32 => build::<i32>(&device, stream_config, reader, &failed),
        SampleFormat::I64 => build::<i64>(&device, stream_config, reader, &failed),
        SampleFormat::U8 => build::<u8>(&device, stream_config, reader, &failed),
        SampleFormat::U16 => build::<u16>(&device, stream_config, reader, &failed),
        SampleFormat::U24 => build::<cpal::U24>(&device, stream_config, reader, &failed),
        SampleFormat::U32 => build::<u32>(&device, stream_config, reader, &failed),
        SampleFormat::U64 => build::<u64>(&device, stream_config, reader, &failed),
        SampleFormat::F32 => build::<f32>(&device, stream_config, reader, &failed),
        SampleFormat::F64 => build::<f64>(&device, stream_config, reader, &failed),
        _ => return Err(PlaybackError::SampleFormat(sample_format)),
    }?;
    stream.play()?;
    let name = device.description().map_or_else(
        |_| "Default output".to_owned(),
        |description| description.name().to_owned(),
    );
    Ok((
        Outlet {
            telemetry,
            stream,
            writer,
            failed,
            id,
            rate: sample_rate,
        },
        DeviceInfo {
            host: host.id(),
            buffer: stream_config.buffer_size,
            ring_frames,
            name,
            sample_rate,
            channels,
        },
    ))
}

fn build<T: SizedSample + FromSample<f32> + Copy>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut reader: AudioDeviceReader,
    failed: &Arc<AtomicBool>,
) -> Result<cpal::Stream, PlaybackError> {
    let rate = config.sample_rate;
    let channels = usize::from(config.channels);
    let flag = Arc::clone(failed);
    Ok(device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            let timestamp = info.timestamp();
            let elapsed = timestamp
                .playback
                .saturating_duration_since(timestamp.callback);
            let latency_frames = elapsed.as_nanos() * u128::from(rate) / 1_000_000_000;
            reader.render(
                output,
                channels,
                DeviceTiming {
                    device_rate: rate,
                    callback_monotonic_ns: monotonic_ns(),
                    output_latency_samples: u64::try_from(latency_frames).unwrap_or(u64::MAX),
                },
                &CLOCK,
                T::from_sample,
            );
            reader.report_fill(elapsed.as_micros() as u64);
        },
        move |_| flag.store(true, Ordering::Release),
        Some(Duration::from_secs(2)),
    )?)
}
