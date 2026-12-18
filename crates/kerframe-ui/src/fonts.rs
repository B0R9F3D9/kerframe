//! Embedded Geist / Geist Mono fonts with Inter / JetBrains Mono fallbacks.

use iced::Font;

pub const GEIST_BYTES: &[u8] = include_bytes!("../../../assets/fonts/Geist-Regular.ttf");
pub const GEIST_MONO_BYTES: &[u8] = include_bytes!("../../../assets/fonts/GeistMono-Regular.ttf");
pub const INTER_BYTES: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub const JETBRAINS_MONO_BYTES: &[u8] =
    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

pub const GEIST: Font = Font::with_name("Geist");
pub const GEIST_MONO: Font = Font::with_name("Geist Mono");
pub const FALLBACK_SANS: Font = Font::with_name("Inter");
pub const FALLBACK_MONO: Font = Font::with_name("JetBrains Mono");

/// Font bytes loaded by `iced::application(...).font(...)` at startup.
pub const EMBEDDED_FONTS: [&[u8]; 4] = [
    GEIST_BYTES,
    GEIST_MONO_BYTES,
    INTER_BYTES,
    JETBRAINS_MONO_BYTES,
];

/// Loads all embedded fonts through the Iced runtime.
pub fn load_tasks() -> Vec<iced::Task<Result<(), iced::font::Error>>> {
    EMBEDDED_FONTS.into_iter().map(iced::font::load).collect()
}

#[cfg(test)]
mod tests {
    use super::{EMBEDDED_FONTS, FALLBACK_MONO, FALLBACK_SANS, GEIST, GEIST_MONO};

    #[test]
    fn embedded_fonts_are_present_and_named() {
        for bytes in EMBEDDED_FONTS {
            assert!(bytes.len() > 1_000);
        }
        assert_ne!(GEIST, GEIST_MONO);
        assert_ne!(FALLBACK_SANS, FALLBACK_MONO);
    }
}
