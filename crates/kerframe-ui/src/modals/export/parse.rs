//! Export modal parsing helpers.

use kerframe_core::export::ExportContainer;
use kerframe_core::{Project, Rational, TimeUs, TrackKind};
use std::path::Path;

pub(crate) fn timeline_duration_us(project: &Project) -> TimeUs {
    project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .map(|clip| clip.timeline_end())
        .max()
        .unwrap_or(0)
        .max(0)
}

pub(crate) fn project_has_audio(project: &Project) -> bool {
    project
        .timeline
        .tracks
        .iter()
        .any(|track| track.kind == TrackKind::Audio && !track.clips.is_empty())
}

pub(crate) fn default_output_path(directory: Option<&Path>, container: ExportContainer) -> String {
    let file = format!("export.{}", container.extension());
    directory
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or(file.clone(), |dir| {
            dir.join(file).to_string_lossy().into_owned()
        })
}

pub(crate) fn format_fps(fps: Rational) -> String {
    if fps.den == 1 {
        fps.num.to_string()
    } else {
        format!("{}/{}", fps.num, fps.den)
    }
}

pub(crate) fn parse_fps(text: &str) -> Result<Rational, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("FPS is required".to_owned());
    }
    if let Some((num, den)) = trimmed.split_once('/') {
        let num = num
            .trim()
            .parse::<i64>()
            .map_err(|_| "FPS numerator must be an integer".to_owned())?;
        let den = den
            .trim()
            .parse::<i64>()
            .map_err(|_| "FPS denominator must be an integer".to_owned())?;
        let rate = Rational::new(num, den);
        if !rate.is_valid() {
            return Err("FPS must be a positive rational".to_owned());
        }
        return Ok(rate);
    }
    let value = trimmed
        .parse::<f64>()
        .map_err(|_| "FPS must be a number or num/den".to_owned())?;
    if !value.is_finite() || value <= 0.0 {
        return Err("FPS must be positive".to_owned());
    }
    if (value - value.round()).abs() < 1e-6 {
        return Ok(Rational::new(value.round() as i64, 1));
    }
    let scaled = (value * 1000.0).round() as i64;
    let rate = Rational::new(scaled, 1000);
    if !rate.is_valid() {
        return Err("FPS must be a positive rational".to_owned());
    }
    Ok(rate)
}

pub(crate) fn parse_positive_u32(text: &str, label: &str) -> Result<u32, String> {
    let value = text
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("{label} must be a non-negative integer"))?;
    if value == 0 {
        return Err(format!("{label} must be positive"));
    }
    Ok(value)
}

pub(crate) fn parse_optional_u32(text: &str, label: &str) -> Result<Option<u32>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    parse_positive_u32(text, label).map(Some)
}

pub(crate) fn parse_f32(text: &str, label: &str) -> Result<f32, String> {
    let value = text
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("{label} must be a number"))?;
    if !value.is_finite() {
        return Err(format!("{label} must be finite"));
    }
    Ok(value)
}

pub(crate) fn parse_optional_u8(text: &str, label: &str) -> Result<Option<u8>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<u8>()
        .map(Some)
        .map_err(|_| format!("{label} must be within 0..=255"))
}

pub(crate) fn parse_optional_u16(text: &str, label: &str) -> Result<Option<u16>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<u16>()
        .map(Some)
        .map_err(|_| format!("{label} must be within 0..=65535"))
}

pub(crate) fn codec_canonical(codec: &str) -> &str {
    match codec.trim().to_ascii_lowercase().as_str() {
        "h264" | "avc" | "h.264" => "h264",
        "hevc" | "h265" | "h.265" => "hevc",
        "av1" => "av1",
        "prores" => "prores",
        "dnxhr" => "dnxhr",
        "vp9" => "vp9",
        _ => "",
    }
}

pub(crate) fn profile_visible(
    profile: &str,
    encoder_id: &str,
    codec: &str,
    ten_bit: bool,
    export_alpha: bool,
) -> bool {
    let lower = profile.trim().to_ascii_lowercase();
    if encoder_id.eq_ignore_ascii_case("prores_ks") && export_alpha && lower != "4444" {
        return false;
    }
    match codec {
        "hevc" => {
            if ten_bit {
                !matches!(lower.as_str(), "main" | "mainstillpicture")
            } else {
                lower != "main10"
            }
        }
        "h264" => {
            if ten_bit {
                !matches!(
                    lower.as_str(),
                    "baseline" | "constrained_baseline" | "main" | "high"
                )
            } else {
                lower != "high10"
            }
        }
        "vp9" => {
            if ten_bit {
                lower == "2"
            } else {
                lower == "0"
            }
        }
        _ => true,
    }
}
