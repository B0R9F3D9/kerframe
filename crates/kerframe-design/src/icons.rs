//! Lucide icons for Iced controls and canvas layers.

use iced::widget::{Text, canvas, pick_list, text};
use iced::{Color, Font, Pixels, Point};

use crate::fonts::LUCIDE;

macro_rules! icons {
    ($($name:ident => $glyph:literal,)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($name,)+ }

        impl Icon {
            pub const ALL: &'static [Self] = &[$(Self::$name,)+];

            const fn code_point(self) -> char {
                match self { $(Self::$name => $glyph,)+ }
            }

            pub const fn glyph(self) -> &'static str {
                match self { $(Self::$name => concat!($glyph),)+ }
            }
        }
    };
}

icons! {
    ArrowDown => '\u{e042}',
    ArrowUp => '\u{e04a}',
    Check => '\u{e06c}',
    ChevronDown => '\u{e06d}',
    ChevronLeft => '\u{e06e}',
    ChevronRight => '\u{e06f}',
    ChevronUp => '\u{e070}',
    CircleCheck => '\u{e226}',
    CircleX => '\u{e084}',
    Clock12 => '\u{e24e}',
    Clock3 => '\u{e250}',
    Clock6 => '\u{e253}',
    Clock9 => '\u{e256}',
    Ellipsis => '\u{e0b6}',
    Eye => '\u{e0ba}',
    EyeOff => '\u{e0bb}',
    File => '\u{e0c0}',
    Folder => '\u{e0d7}',
    Image => '\u{e0f6}',
    Keyboard => '\u{e284}',
    LayoutGrid => '\u{e0ff}',
    List => '\u{e106}',
    Lock => '\u{e10b}',
    LockOpen => '\u{e10c}',
    Minus => '\u{e11c}',
    MonitorOff => '\u{e1dc}',
    Music => '\u{e122}',
    PanelBottom => '\u{e42c}',
    PanelLeft => '\u{e12a}',
    PanelRight => '\u{e431}',
    Pause => '\u{e12e}',
    Play => '\u{e13c}',
    Plus => '\u{e13d}',
    Redo2 => '\u{e2a0}',
    Repeat => '\u{e146}',
    RotateCcw => '\u{e148}',
    Search => '\u{e151}',
    SkipBack => '\u{e15f}',
    SlidersVertical => '\u{e162}',
    SquarePlay => '\u{e481}',
    Star => '\u{e176}',
    StepBack => '\u{e3e9}',
    StepForward => '\u{e3ea}',
    Subtitles => '\u{e3a4}',
    Table2 => '\u{e2f9}',
    Terminal => '\u{e181}',
    Undo2 => '\u{e2a1}',
    Volume2 => '\u{e1ab}',
    X => '\u{e1b2}',
}

impl Icon {
    pub fn pick_handle(size: f32) -> pick_list::Handle<Font> {
        let handle = |icon: Self| pick_list::Icon {
            font: LUCIDE,
            code_point: icon.code_point(),
            size: Some(size.into()),
            line_height: text::LineHeight::Relative(1.),
            shaping: text::Shaping::Basic,
        };

        pick_list::Handle::Dynamic {
            closed: handle(Self::ChevronDown),
            open: handle(Self::ChevronUp),
        }
    }

    pub fn view<'a>(self, size: f32) -> Text<'a> {
        let size = size.round().max(2.);
        // Cosmic Text truncates the Y origin and rounds the baseline separately.
        // A half-pixel inset rounds the centered origin to the nearest pixel.
        let line_height = text::LineHeight::Absolute(Pixels(size - 1.));

        text(self.glyph())
            .font(LUCIDE)
            .size(size)
            .line_height(line_height)
            .width(size)
            .height(size)
            .center()
            .wrapping(text::Wrapping::None)
            .shaping(text::Shaping::Basic)
    }

    pub fn draw(self, frame: &mut canvas::Frame, origin: Point, size: f32, color: Color) {
        frame.fill_text(canvas::Text {
            content: self.glyph().into(),
            position: origin,
            font: LUCIDE,
            size: size.into(),
            line_height: text::LineHeight::Relative(1.),
            shaping: text::Shaping::Basic,
            color,
            ..Default::default()
        });
    }

    pub const fn disclosure(collapsed: bool) -> Self {
        if collapsed {
            Self::ChevronRight
        } else {
            Self::ChevronDown
        }
    }

    pub const fn sort(descending: bool) -> Self {
        if descending {
            Self::ChevronDown
        } else {
            Self::ChevronUp
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Icon, LUCIDE};
    use crate::fonts::EMBEDDED_FONTS;
    use iced_wgpu::graphics::text::cosmic_text::{
        Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, fontdb,
    };
    use std::collections::BTreeSet;

    #[test]
    fn icons_have_distinct_glyphs_without_system_fonts() {
        let mut db = fontdb::Database::new();
        for bytes in EMBEDDED_FONTS {
            db.load_font_data(bytes.to_vec());
        }
        let iced::font::Family::Name(name) = LUCIDE.family else {
            panic!("expected named icon font")
        };
        let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
        let mut buffer = Buffer::new(&mut fonts, Metrics::new(14., 14.));
        let mut ids = BTreeSet::new();
        let mut cache = SwashCache::new();

        for icon in Icon::ALL {
            buffer.set_text(
                &mut fonts,
                icon.glyph(),
                &Attrs::new().family(Family::Name(name)),
                Shaping::Basic,
                None,
            );
            let run = buffer.layout_runs().next().expect("icon layout");
            let [glyph] = run.glyphs else {
                panic!("expected a single glyph for {icon:?}");
            };

            for scale in [1., 1.25, 1.5, 2.] {
                let physical = glyph.physical((0., 0.), scale);
                let image = cache
                    .get_image_uncached(&mut fonts, physical.cache_key)
                    .expect("rasterized icon");
                let bounds = image.placement;
                let x = bounds.left as f32 + bounds.width as f32 / 2.;
                let y = bounds.top as f32 - bounds.height as f32 / 2.;
                let center = glyph.w * scale / 2.;

                assert!(
                    (x - center).abs() <= 0.5,
                    "{icon:?} at {scale}: x={x}, expected {center}"
                );
                assert!(
                    (y - center).abs() <= 0.5,
                    "{icon:?} at {scale}: y={y}, expected {center}"
                );
            }

            assert_ne!(glyph.glyph_id, 0, "{icon:?}");
            assert!(ids.insert(glyph.glyph_id), "{icon:?}");
            assert!((glyph.w - 14.).abs() < 0.1, "{icon:?} {}", glyph.w);
        }
    }
}
