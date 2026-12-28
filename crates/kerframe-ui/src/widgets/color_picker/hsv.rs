//! Pure HSVA conversion and hex parsing for the GPU color picker.

use kerframe_core::Rgba;

/// Hue is stored in degrees `[0, 360]`, saturation/value/alpha in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsva {
    pub h: f32,
    pub s: f32,
    pub v: f32,
    pub a: f32,
}

impl Hsva {
    #[must_use]
    pub(crate) fn from_rgba(rgba: Rgba) -> Self {
        let (h, s, v) = srgb_to_hsv([rgba.r, rgba.g, rgba.b]);
        Self {
            h,
            s,
            v,
            a: clamp_unit(rgba.a),
        }
    }

    /// Rebuilds HSVA from an RGB edit without losing the hue when the new color is achromatic.
    #[must_use]
    pub(crate) fn from_rgba_preserving_hue(rgba: Rgba, previous_hue: Option<f32>) -> Self {
        let mut hsva = Self::from_rgba(rgba);
        if (hsva.s < 1e-4 || hsva.v < 1e-4)
            && let Some(hue) = previous_hue
        {
            hsva.h = hue.rem_euclid(360.0);
        }
        hsva
    }

    #[must_use]
    pub(crate) fn to_rgba(self) -> Rgba {
        let [r, g, b] = hsv_to_rgb(self.h, self.s, self.v);
        Rgba::new(r, g, b, clamp_unit(self.a))
    }

    #[must_use]
    pub(crate) fn with_alpha(self, alpha: f32) -> Self {
        Self {
            a: clamp_unit(alpha),
            ..self
        }
    }
}

#[must_use]
pub(crate) fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Converts straight sRGB channels in `[0, 1]` to `(hue_deg, saturation, value)`.
#[must_use]
pub(crate) fn srgb_to_hsv(rgb: [f32; 3]) -> (f32, f32, f32) {
    let r = clamp_unit(rgb[0]);
    let g = clamp_unit(rgb[1]);
    let b = clamp_unit(rgb[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let v = max;
    let s = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    if delta <= 1e-7 {
        return (0.0, s, v);
    }
    let mut hue = if (max - r).abs() <= f32::EPSILON {
        (g - b) / delta
    } else if (max - g).abs() <= f32::EPSILON {
        2.0 + (b - r) / delta
    } else {
        4.0 + (r - g) / delta
    };
    hue *= 60.0;
    if hue < 0.0 {
        hue += 360.0;
    }
    (hue.rem_euclid(360.0), s, v)
}

/// Converts `(hue_deg, saturation, value)` to straight sRGB channels in `[0, 1]`.
#[must_use]
pub(crate) fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let h = if hue.is_finite() {
        hue.rem_euclid(360.0)
    } else {
        0.0
    };
    let s = clamp_unit(saturation);
    let v = clamp_unit(value);
    let chroma = v * s;
    let hp = h / 60.0;
    let secondary = chroma * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r, g, b) = match hp {
        x if x < 1.0 => (chroma, secondary, 0.0),
        x if x < 2.0 => (secondary, chroma, 0.0),
        x if x < 3.0 => (0.0, chroma, secondary),
        x if x < 4.0 => (0.0, secondary, chroma),
        x if x < 5.0 => (secondary, 0.0, chroma),
        _ => (chroma, 0.0, secondary),
    };
    let m = v - chroma;
    [
        (r + m).clamp(0.0, 1.0),
        (g + m).clamp(0.0, 1.0),
        (b + m).clamp(0.0, 1.0),
    ]
}

/// Parses `#RGB`, `#RGBA`, `#RRGGBB` and `#RRGGBBAA` with or without `#`.
#[must_use]
pub(crate) fn parse_hex_rgba(text: &str) -> Option<Rgba> {
    let trimmed = text.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let nibble = |index: usize| -> Option<f32> {
        hex.as_bytes()
            .get(index)
            .and_then(|byte| char::from(*byte).to_digit(16))
            .map(|value| (value * 17) as f32 / 255.0)
    };
    let pair = |index: usize| -> Option<f32> {
        let digits = hex.get(index..index + 2)?;
        u8::from_str_radix(digits, 16)
            .ok()
            .map(|value| f32::from(value) / 255.0)
    };
    match hex.len() {
        3 => Some(Rgba::new(nibble(0)?, nibble(1)?, nibble(2)?, 1.0)),
        4 => Some(Rgba::new(nibble(0)?, nibble(1)?, nibble(2)?, nibble(3)?)),
        6 => Some(Rgba::new(pair(0)?, pair(2)?, pair(4)?, 1.0)),
        8 => Some(Rgba::new(pair(0)?, pair(2)?, pair(4)?, pair(6)?)),
        _ => None,
    }
}

/// Formats an RGBA color as `#RRGGBB` or `#RRGGBBAA`.
#[must_use]
pub(crate) fn format_hex(color: Rgba, include_alpha: bool) -> String {
    let channel = |value: f32| {
        if value.is_finite() {
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    if include_alpha {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            channel(color.r),
            channel(color.g),
            channel(color.b),
            channel(color.a)
        )
    } else {
        format!(
            "#{:02x}{:02x}{:02x}",
            channel(color.r),
            channel(color.g),
            channel(color.b)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_rgb(actual: [f32; 3], expected: [f32; 3]) {
        for (a, e) in actual.into_iter().zip(expected) {
            assert!((a - e).abs() < 1e-4, "{actual:?} != {expected:?}");
        }
    }

    #[test]
    fn hsv_round_trip_covers_primaries_and_achromatic_colors() {
        let cases = [
            ("red", [1.0, 0.0, 0.0], Some(0.0)),
            ("green", [0.0, 1.0, 0.0], Some(120.0)),
            ("blue", [0.0, 0.0, 1.0], Some(240.0)),
            ("yellow", [1.0, 1.0, 0.0], Some(60.0)),
            ("cyan", [0.0, 1.0, 1.0], Some(180.0)),
            ("magenta", [1.0, 0.0, 1.0], Some(300.0)),
            ("white", [1.0, 1.0, 1.0], None),
            ("black", [0.0, 0.0, 0.0], None),
            ("gray", [0.5, 0.5, 0.5], None),
        ];
        for (name, rgb, hue) in cases {
            let rgba = Rgba::new(rgb[0], rgb[1], rgb[2], 1.0);
            let hsva = Hsva::from_rgba(rgba);
            if let Some(hue) = hue {
                assert!((hsva.h - hue).abs() < 1e-3, "{name}: {} != {hue}", hsva.h);
            }
            assert_rgb(hsv_to_rgb(hsva.h, hsva.s, hsva.v), rgb);
            let back = hsva.to_rgba();
            assert_rgb([back.r, back.g, back.b], rgb);
            assert!((back.a - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn preserving_hue_keeps_slider_position_for_black_white_and_gray() {
        for (name, rgb) in [
            ("black", [0.0, 0.0, 0.0]),
            ("white", [1.0, 1.0, 1.0]),
            ("gray", [0.4, 0.4, 0.4]),
        ] {
            let rgba = Rgba::new(rgb[0], rgb[1], rgb[2], 0.5);
            let hsva = Hsva::from_rgba_preserving_hue(rgba, Some(217.0));
            assert!((hsva.h - 217.0).abs() < 1e-3, "{name}: {}", hsva.h);
            assert!((hsva.a - 0.5).abs() < 1e-6);
        }
        let chromatic = Hsva::from_rgba_preserving_hue(Rgba::new(1.0, 0.0, 0.0, 1.0), Some(217.0));
        assert!(chromatic.h.abs() < 1e-3);
    }

    #[test]
    fn hex_parses_three_four_six_and_eight_digit_forms() {
        let rgb = parse_hex_rgba("#abc").unwrap_or(Rgba::TRANSPARENT);
        assert!((rgb.r - 170.0 / 255.0).abs() < 1e-5);
        assert!((rgb.a - 1.0).abs() < 1e-6);
        let rgba = parse_hex_rgba("1234").unwrap_or(Rgba::TRANSPARENT);
        assert!((rgba.r - 17.0 / 255.0).abs() < 1e-5);
        assert!((rgba.a - 68.0 / 255.0).abs() < 1e-5);
        let six = parse_hex_rgba("  #FF8000 ").unwrap_or(Rgba::TRANSPARENT);
        assert!((six.r - 1.0).abs() < 1e-6);
        assert!((six.g - 128.0 / 255.0).abs() < 1e-5);
        assert!(six.b.abs() < 1e-6);
        let eight = parse_hex_rgba("#01020380").unwrap_or(Rgba::TRANSPARENT);
        assert!((eight.a - 128.0 / 255.0).abs() < 1e-5);
        for invalid in ["", "#", "#12", "#12345", "#ggg", "zzzzzz", "#+1+2+3", "😀"] {
            assert!(parse_hex_rgba(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn hex_formats_rgb_and_rgba_with_clamped_channels() {
        let color = Rgba::new(1.0, 128.0 / 255.0, 0.0, 128.0 / 255.0);
        assert_eq!(format_hex(color, true), "#ff800080");
        assert_eq!(format_hex(color, false), "#ff8000");
        assert_eq!(
            format_hex(Rgba::new(f32::NAN, 2.0, -1.0, 0.5), true),
            "#00ff0080"
        );
    }
}
