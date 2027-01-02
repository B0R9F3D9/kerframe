use crate::codec_identity;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use kerframe_core::Rational;
use kerframe_core::export::{
    EncoderInfo, EncoderSelection, EncoderSpeed, ExportConfig, ExportContainer, ExportPixelFormat,
    RateControl, RateControlKind,
};
use kerframe_media::probe_encoders_with_timeout;
use kerframe_render::BenchOutputFormat;

pub(super) fn detect_encoder_candidates(
    gpu: &kerframe_render::RenderDevice,
    id: Option<&str>,
    fresh: bool,
) -> Vec<EncoderInfo> {
    if !fresh
        && kerframe_media::preload_codec_cache(
            &codec_identity(gpu),
            &kerframe_session::diagnostics::codec_cache_path(),
        )
    {
        let cached = kerframe_media::detect_encoders();
        if id.is_some() || cached.iter().any(|info| info.available) {
            return cached;
        }
        return kerframe_media::detect_software_encoders();
    }

    let Ok(executable) = std::env::current_exe() else {
        return kerframe_media::detect_software_encoders();
    };
    if let Some(id) = id {
        return kerframe_media::probe_encoder_candidate(
            &executable,
            &id.trim().to_ascii_lowercase(),
            Duration::from_secs(5),
        )
        .into_iter()
        .collect();
    }
    if let Ok(task) = kerframe_media::spawn_codec_probe_with_refresh(
        executable.clone(),
        codec_identity(gpu),
        kerframe_session::diagnostics::codec_cache_path(),
        fresh,
    ) && let Ok(report) = task.recv()
    {
        if report.encoders.iter().any(|info| info.available) {
            return report.encoders;
        }
        return kerframe_media::detect_software_encoders();
    }
    let fresh = probe_encoders_with_timeout(&executable, Duration::from_secs(5));
    if fresh.iter().any(|info| info.available) {
        fresh
    } else {
        kerframe_media::detect_software_encoders()
    }
}

fn bench_encoder_priority() -> &'static [&'static str] {
    &[
        "h264_nvenc",
        "hevc_nvenc",
        "h264_amf",
        "hevc_amf",
        "h264_qsv",
        "hevc_qsv",
        "h264_videotoolbox",
        "hevc_videotoolbox",
        "h264_vaapi",
        "hevc_vaapi",
        "h264_vulkan",
        "hevc_vulkan",
        "av1_nvenc",
        "av1_amf",
        "av1_qsv",
        "av1_videotoolbox",
        "av1_vaapi",
        "libx264",
        "libopenh264",
        "libx265",
        "libsvtav1",
    ]
}

pub(super) fn source_pixel_candidates(format: BenchOutputFormat) -> &'static [ExportPixelFormat] {
    use ExportPixelFormat::*;
    match format {
        BenchOutputFormat::Rgba8 => &[],
        BenchOutputFormat::Nv12 => &[Nv12, Yuv420p],
        BenchOutputFormat::Yuv420p => &[Yuv420p, Nv12],
        BenchOutputFormat::P010le => &[P010le, Yuv420p10le],
        BenchOutputFormat::Yuv420p10le => &[Yuv420p10le, P010le],
        BenchOutputFormat::Yuv422p10le => &[Yuv422p10le],
    }
}

pub(super) fn bench_format(pixel: ExportPixelFormat) -> BenchOutputFormat {
    match pixel {
        ExportPixelFormat::Nv12 => BenchOutputFormat::Nv12,
        ExportPixelFormat::P010le => BenchOutputFormat::P010le,
        ExportPixelFormat::Yuv420p => BenchOutputFormat::Yuv420p,
        ExportPixelFormat::Yuv420p10le => BenchOutputFormat::Yuv420p10le,
        ExportPixelFormat::Yuv422p10le => BenchOutputFormat::Yuv422p10le,
    }
}

fn fits_encoder(info: &EncoderInfo, width: u32, height: u32) -> bool {
    info.available
        && (info.capabilities.max_width == 0 || info.capabilities.max_width >= width)
        && (info.capabilities.max_height == 0 || info.capabilities.max_height >= height)
}

pub(super) fn select_bench_encoder(
    detected: &[EncoderInfo],
    explicit: Option<&str>,
    width: u32,
    height: u32,
    format: BenchOutputFormat,
    speed: EncoderSpeed,
) -> Result<BenchEncoderSpec> {
    let candidates: Vec<&str> = match explicit {
        Some(id) => vec![id.trim()],
        None => bench_encoder_priority().to_vec(),
    };
    for id in candidates {
        if id.is_empty() {
            anyhow::bail!("encoder id must not be empty");
        }
        let Some(info) = detected
            .iter()
            .find(|info| info.id.eq_ignore_ascii_case(id))
        else {
            if explicit.is_some() {
                anyhow::bail!("unknown encoder '{id}'");
            }
            continue;
        };
        if !info.available {
            if explicit.is_some() {
                anyhow::bail!(
                    "encoder '{}' is unavailable: {}",
                    info.id,
                    info.reason.as_deref().unwrap_or("unknown reason")
                );
            }
            continue;
        }
        if !fits_encoder(info, width, height) {
            if explicit.is_some() {
                anyhow::bail!("encoder '{}' does not support {width}x{height}", info.id);
            }
            continue;
        }
        let Some(pixel_format) =
            source_pixel_candidates(format)
                .iter()
                .copied()
                .find(|candidate| {
                    info.capabilities.supported_pixel_formats.is_empty()
                        || info
                            .capabilities
                            .supported_pixel_formats
                            .contains(candidate)
                })
        else {
            if explicit.is_some() {
                anyhow::bail!(
                    "encoder '{}' does not support a pixel format for bench output {:?}",
                    info.id,
                    format
                );
            }
            continue;
        };
        return Ok(BenchEncoderSpec {
            id: info.id.clone(),
            pixel_format,
            speed,
        });
    }
    anyhow::bail!(
        "no available encoder fits {width}x{height} and bench output {format:?}; pass --encoder explicitly"
    )
}

pub(super) struct BenchEncoderSpec {
    pub(super) id: String,
    pub(super) pixel_format: ExportPixelFormat,
    pub(super) speed: EncoderSpeed,
}

pub(super) struct BenchOutputGuard(pub(super) PathBuf);

impl Drop for BenchOutputGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) fn export_pixel_format(format: BenchOutputFormat) -> Result<ExportPixelFormat> {
    match format {
        BenchOutputFormat::Nv12 => Ok(ExportPixelFormat::Nv12),
        BenchOutputFormat::P010le => Ok(ExportPixelFormat::P010le),
        BenchOutputFormat::Yuv420p => Ok(ExportPixelFormat::Yuv420p),
        BenchOutputFormat::Yuv420p10le => Ok(ExportPixelFormat::Yuv420p10le),
        BenchOutputFormat::Yuv422p10le => Ok(ExportPixelFormat::Yuv422p10le),
        BenchOutputFormat::Rgba8 => {
            anyhow::bail!(
                "--input supports only YUV bench formats (nv12, p010le, yuv420p, yuv420p10le, yuv422p10le)"
            )
        }
    }
}

pub(super) fn bench_config(
    detected: &[EncoderInfo],
    encode_choice: &BenchEncoderSpec,
    width: u32,
    height: u32,
    fps: Rational,
    output_string: String,
) -> Result<ExportConfig> {
    let rate_control = input_rate_control(detected, &encode_choice.id, width, height, fps);
    let config = ExportConfig {
        output_path: output_string,
        container: ExportContainer::Mp4,
        codec: codec_for_encoder(&encode_choice.id).to_owned(),
        encoder_id: EncoderSelection::Specific(encode_choice.id.clone()),
        rate_control,
        pixel_format: encode_choice.pixel_format,
        encoder_speed: encode_choice.speed,
        include_audio: false,
        target_lufs: None,
        smart_cut: false,
        progressive_download: false,
        ..ExportConfig::default()
    };
    config
        .validate()
        .context("invalid benchmark export config")?;

    Ok(config)
}

pub(super) fn input_rate_control(
    detected: &[EncoderInfo],
    encoder_id: &str,
    width: u32,
    height: u32,
    fps: Rational,
) -> RateControl {
    let Some(info) = detected
        .iter()
        .find(|info| info.id.eq_ignore_ascii_case(encoder_id))
    else {
        return RateControl::default();
    };
    let rates = &info.capabilities.supported_rate_controls;
    if rates.is_empty() || rates.contains(&RateControlKind::Crf) {
        return RateControl::Crf { crf: 18.0 };
    }
    let bitrate =
        (u128::from(width) * u128::from(height) * fps.num as u128 / fps.den as u128 / 12_800)
            .max(1_500);
    let bitrate_kbps = u32::try_from(bitrate).unwrap_or(u32::MAX);
    if rates.contains(&RateControlKind::Vbr) {
        RateControl::Vbr {
            target_kbps: bitrate_kbps,
            max_kbps: None,
        }
    } else if rates.contains(&RateControlKind::Cbr) {
        RateControl::Cbr { bitrate_kbps }
    } else {
        RateControl::Cqp { qp: 18 }
    }
}

fn codec_for_encoder(id: &str) -> &'static str {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("hevc") || lower.starts_with("h265") || lower == "libx265" {
        "hevc"
    } else if lower.starts_with("av1") || lower.contains("svt") {
        "av1"
    } else {
        "h264"
    }
}

pub(super) fn bench_output_path(
    prefix: &str,
    width: u32,
    height: u32,
    output_dir: Option<&Path>,
) -> PathBuf {
    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    base_dir.join(format!(
        "kerframe-bench-{prefix}-{}-{width}x{height}-{stamp}.mp4",
        std::process::id()
    ))
}

pub(super) fn synthetic_output_path(
    label: &str,
    width: u32,
    height: u32,
    output_dir: Option<&Path>,
) -> PathBuf {
    let safe_label: String = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let temp_dir = std::env::temp_dir();
    let base_dir = output_dir.unwrap_or(temp_dir.as_path());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    base_dir.join(format!(
        "kerframe-bench-{}-{safe_label}-{width}x{height}-{stamp}.mp4",
        std::process::id()
    ))
}
