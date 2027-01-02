//! Native GPU color picker: canonical HSVA state, hex math, shader primitives and controls.

pub mod channel;
mod hsv;
pub mod primitive;
pub mod program;
mod view;

pub use channel::{ChannelField, channel_input_id};
pub use hsv::{Hsva, clamp_unit, format_hex, parse_hex_rgba};
pub use view::{color_field_row, color_picker_card, color_swatch_trigger, popover_geometry};

use iced::Rectangle;

/// Straight-sRGB color in `[0, 1]` channels used by the standalone color picker.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }
}

/// Domain target contract consumed by the generic picker views.
pub trait PickerTarget: Clone + PartialEq + 'static {
    fn key(&self) -> String;
    fn show_alpha(&self) -> bool;
    fn default_color(&self) -> Rgba;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragArea {
    Sv,
    Hue,
    Alpha,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelMode {
    #[default]
    Rgb,
    Hsv,
}

impl ChannelMode {
    #[must_use]
    pub fn toggle(self) -> Self {
        match self {
            Self::Rgb => Self::Hsv,
            Self::Hsv => Self::Rgb,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Hsv => "HSV",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelId {
    R,
    G,
    B,
    A,
    H,
    S,
    V,
}

impl ChannelId {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::R => "R",
            Self::G => "G",
            Self::B => "B",
            Self::A => "A",
            Self::H => "H",
            Self::S => "S",
            Self::V => "V",
        }
    }

    #[must_use]
    pub fn channels(mode: ChannelMode, show_alpha: bool) -> Vec<Self> {
        let mut channels = match mode {
            ChannelMode::Rgb => vec![Self::R, Self::G, Self::B],
            ChannelMode::Hsv => vec![Self::H, Self::S, Self::V],
        };
        if show_alpha {
            channels.push(Self::A);
        }
        channels
    }

    #[must_use]
    pub fn display_value(self, hsva: Hsva, mode: ChannelMode) -> f32 {
        let rgba = hsva.to_rgba();
        match (mode, self) {
            (ChannelMode::Rgb, Self::R) => (rgba.r * 255.0).round(),
            (ChannelMode::Rgb, Self::G) => (rgba.g * 255.0).round(),
            (ChannelMode::Rgb, Self::B) => (rgba.b * 255.0).round(),
            (_, Self::A) => (hsva.a * 100.0).round(),
            (ChannelMode::Hsv, Self::H) => hsva.h.round().clamp(0.0, 360.0),
            (ChannelMode::Hsv, Self::S) => (hsva.s * 100.0).round(),
            (ChannelMode::Hsv, Self::V) => (hsva.v * 100.0).round(),
            _ => 0.0,
        }
    }

    #[must_use]
    pub fn format_value(self, hsva: Hsva, mode: ChannelMode) -> String {
        format!("{:.0}", self.display_value(hsva, mode))
    }

    #[must_use]
    pub fn step_per_pixel(self, mode: ChannelMode) -> f32 {
        match (mode, self) {
            (ChannelMode::Rgb, Self::R | Self::G | Self::B) => 1.2,
            (ChannelMode::Hsv, Self::H) => 1.6,
            _ => 0.45,
        }
    }

    #[must_use]
    pub fn apply_display_value(self, base: Hsva, mode: ChannelMode, value: f32) -> Hsva {
        let value = if value.is_finite() { value } else { 0.0 };
        match (mode, self) {
            (ChannelMode::Hsv, Self::H) => Hsva {
                h: value.clamp(0.0, 360.0),
                ..base
            },
            (ChannelMode::Hsv, Self::S) => Hsva {
                s: (value / 100.0).clamp(0.0, 1.0),
                ..base
            },
            (ChannelMode::Hsv, Self::V) => Hsva {
                v: (value / 100.0).clamp(0.0, 1.0),
                ..base
            },
            (_, Self::A) => Hsva {
                a: (value / 100.0).clamp(0.0, 1.0),
                ..base
            },
            (ChannelMode::Rgb, Self::R | Self::G | Self::B) => {
                let mut rgba = base.to_rgba();
                let channel = (value.clamp(0.0, 255.0) / 255.0).clamp(0.0, 1.0);
                match self {
                    Self::R => rgba.r = channel,
                    Self::G => rgba.g = channel,
                    Self::B => rgba.b = channel,
                    _ => {}
                }
                Hsva::from_rgba_preserving_hue(rgba, Some(base.h))
            }
            _ => base,
        }
    }
}

/// Events emitted by color picker controls and mapped to app messages by the caller.
#[derive(Clone, Debug, PartialEq)]
pub enum ColorPickerEvent<Target> {
    Open {
        target: Target,
        anchor: Rectangle,
    },
    Close,
    Reset {
        target: Target,
    },
    AreaPreview {
        area: DragArea,
        hsva: Hsva,
    },
    AreaCommit {
        hsva: Hsva,
    },
    AreaCancel,
    AreaWheel {
        area: DragArea,
        forward: bool,
        shift: bool,
    },
    ChannelPreview {
        channel: ChannelId,
        hsva: Hsva,
    },
    ChannelCommit {
        channel: ChannelId,
        hsva: Hsva,
        gesture: bool,
    },
    ChannelCancel,
    ChannelBeginText {
        channel: ChannelId,
    },
    ChannelTextInput {
        channel: ChannelId,
        text: String,
    },
    ChannelTextSubmit {
        channel: ChannelId,
    },
    ChannelTextCancel,
    ToggleChannelMode,
    HexInput(String),
    HexSubmit,
    HexFieldInput {
        target: Target,
        text: String,
    },
    HexFieldSubmit {
        target: Target,
    },
    PickPreset(Rgba),
    RevertOriginal,
}

#[derive(Clone, Debug)]
pub struct OpenPicker<Target, Token> {
    pub target: Target,
    pub anchor: Rectangle,
    pub hsva: Hsva,
    pub initial_hsva: Hsva,
    pub drag_start_hsva: Option<Hsva>,
    pub preview_token: Option<Token>,
    pub channel_mode: ChannelMode,
    pub hex_draft: Option<String>,
    pub editing_channel: Option<ChannelId>,
    pub channel_draft: Option<String>,
}

/// Session-only state of the single floating color picker.
pub struct ColorPickerState<Target, Token> {
    open: Option<OpenPicker<Target, Token>>,
}

impl<Target, Token> Default for ColorPickerState<Target, Token> {
    fn default() -> Self {
        Self { open: None }
    }
}

impl<Target, Token> ColorPickerState<Target, Token> {
    #[must_use]
    pub fn open(&self) -> Option<&OpenPicker<Target, Token>> {
        self.open.as_ref()
    }

    #[must_use]
    pub fn open_mut(&mut self) -> Option<&mut OpenPicker<Target, Token>> {
        self.open.as_mut()
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    #[must_use]
    pub fn open_target(&self) -> Option<&Target> {
        self.open.as_ref().map(|picker| &picker.target)
    }

    #[must_use]
    pub fn is_open_for(&self, target: &Target) -> bool
    where
        Target: PartialEq,
    {
        self.open_target() == Some(target)
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.open.as_ref().is_some_and(|picker| {
            picker.preview_token.is_some() || picker.drag_start_hsva.is_some()
        })
    }

    pub fn open_at(&mut self, target: Target, anchor: Rectangle, rgba: Rgba) {
        let hsva = Hsva::from_rgba(rgba);
        self.open = Some(OpenPicker {
            target,
            anchor,
            hsva,
            initial_hsva: hsva,
            drag_start_hsva: None,
            preview_token: None,
            channel_mode: ChannelMode::Rgb,
            hex_draft: None,
            editing_channel: None,
            channel_draft: None,
        });
    }

    pub fn close(&mut self) -> Option<OpenPicker<Target, Token>> {
        self.open.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_values_round_trip_rgb_and_hsv_modes() {
        let base = Hsva::from_rgba(Rgba::new(0.25, 0.5, 0.75, 0.4));
        let r = ChannelId::R.display_value(base, ChannelMode::Rgb);
        let changed = ChannelId::R.apply_display_value(base, ChannelMode::Rgb, 200.0);
        assert!((ChannelId::R.display_value(changed, ChannelMode::Rgb) - 200.0).abs() < 1.0);
        let restored = ChannelId::R.apply_display_value(changed, ChannelMode::Rgb, r);
        assert!((restored.to_rgba().r - 0.25).abs() < 1.0 / 255.0);
        assert!((ChannelId::A.display_value(base, ChannelMode::Rgb) - 40.0).abs() < 1.0);
        let alpha = ChannelId::A.apply_display_value(base, ChannelMode::Hsv, 80.0);
        assert!((alpha.a - 0.8).abs() < 1e-5);
        let hue = ChannelId::H.apply_display_value(base, ChannelMode::Hsv, 300.0);
        assert!((hue.h - 300.0).abs() < 1e-5);
        assert!((hue.s - base.s).abs() < 1e-5 && (hue.v - base.v).abs() < 1e-5);
    }

    #[test]
    fn achromatic_channel_edit_preserves_hue() {
        let gray = Hsva {
            h: 210.0,
            s: 0.0,
            v: 0.5,
            a: 1.0,
        };
        let next = ChannelId::R.apply_display_value(gray, ChannelMode::Rgb, 127.5);
        assert!((next.h - 210.0).abs() < 1e-3);
        let black = ChannelId::V.apply_display_value(gray, ChannelMode::Hsv, 0.0);
        assert!((black.h - 210.0).abs() < 1e-5);
    }

    #[derive(Clone, PartialEq)]
    struct TestTarget(&'static str);

    impl PickerTarget for TestTarget {
        fn key(&self) -> String {
            self.0.to_owned()
        }

        fn show_alpha(&self) -> bool {
            true
        }

        fn default_color(&self) -> Rgba {
            Rgba::WHITE
        }
    }

    #[test]
    fn state_tracks_target_and_drag_flag() {
        let mut state: ColorPickerState<TestTarget, ()> = ColorPickerState::default();
        let target = TestTarget("t");
        let anchor = Rectangle::new(iced::Point::new(10.0, 20.0), iced::Size::new(18.0, 18.0));
        state.open_at(target.clone(), anchor, Rgba::WHITE);
        if let Some(picker) = state.open_mut() {
            picker.drag_start_hsva = Some(picker.hsva);
        }
        assert!(state.is_open_for(&target));
        assert!(state.is_dragging());
        assert!(state.close().is_some());
        assert!(!state.is_open());
    }

    #[test]
    fn popover_clamps_to_viewport_at_all_scales_and_edges() {
        use view::popover_geometry;
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let viewport = iced::Size::new(1280.0, 800.0);
            let anchor = Rectangle::new(
                iced::Point::new(viewport.width - 30.0, viewport.height - 40.0),
                iced::Size::new(18.0 * scale, 18.0 * scale),
            );
            let inspector_left = viewport.width - 360.0 * scale;
            let top = 42.0 * scale;
            let bottom = 28.0 * scale;
            for show_alpha in [false, true] {
                let (origin, size) = popover_geometry(
                    viewport,
                    anchor,
                    show_alpha,
                    scale,
                    inspector_left,
                    top,
                    bottom,
                );
                assert!(origin.x >= 8.0 * scale - 0.01);
                assert!(origin.y >= top - 0.01);
                assert!(origin.x + size.width <= inspector_left, "scale {scale}");
                assert!(origin.y + size.height <= viewport.height - bottom + 0.01);
                assert!(origin.x + size.width <= viewport.width);
                assert!(origin.y + size.height <= viewport.height);
            }
        }
    }

    #[test]
    fn popover_fits_tiny_viewport_and_reports_alpha_height() {
        use view::popover_geometry;
        let viewport = iced::Size::new(400.0, 300.0);
        let anchor = Rectangle::new(iced::Point::new(390.0, 290.0), iced::Size::new(27.0, 27.0));
        for show_alpha in [false, true] {
            let (origin, size) =
                popover_geometry(viewport, anchor, show_alpha, 1.5, 400.0 - 360.0, 63.0, 42.0);
            assert!(origin.x >= 12.0 - 0.01);
            assert!(origin.y >= 63.0 - 0.01);
            assert!(origin.x + size.width <= viewport.width - 12.0 + 0.01);
            assert!(origin.y + size.height <= viewport.height - 42.0 + 0.01);
            assert!(size.width <= 360.0 + 0.01);
        }
        let normal = iced::Size::new(1100.0, 760.0);
        let (_, without) = popover_geometry(normal, anchor, false, 1.0, 760.0, 40.0, 28.0);
        let (_, with) = popover_geometry(normal, anchor, true, 1.0, 760.0, 40.0, 28.0);
        assert!(with.height > without.height);
    }
}
