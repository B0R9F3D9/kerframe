//! Canvas drawing helpers shared by browser list, media pool and source monitor.

use kerframe_design::icons::Icon;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use iced::advanced::Renderer as _;
use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::widget::canvas;
use iced::{Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;
use kerframe_core::{Asset, AssetKind};

use super::cards;
use super::directory::EntryKind;
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::protocol::Message;
use kerframe_design::fonts;
use kerframe_design::theme::ThemeTokens;
use kerframe_design::widgets::elided::elide_text;

/// Small helper used by list models to paint one text line clipped to `max_width`.
pub(crate) fn draw_text_line(
    frame: &mut canvas::Frame,
    text: &str,
    position: Point,
    max_width: f32,
    size: f32,
    font: iced::Font,
    color: iced::Color,
) {
    if max_width <= 4.0 || text.is_empty() {
        return;
    }
    let content = elide_text(text, size, font, max_width);
    let mut label = canvas::Text::from(content);
    label.position = position;
    label.size = size.into();
    label.font = font;
    label.color = color;
    frame.fill_text(label);
}

pub(crate) struct InspectionInfo {
    kind: EntryKind,
    lines: [String; 2],
}

impl InspectionInfo {
    pub(crate) fn new(kind: EntryKind, lines: [String; 2]) -> Self {
        Self { kind, lines }
    }

    pub(crate) fn kind(&self) -> EntryKind {
        self.kind
    }

    pub(crate) fn lines(&self) -> &[String; 2] {
        &self.lines
    }
}

pub(crate) fn file_size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if n < 1000. || unit == "TB" {
            return format!("{n:.1} {unit}");
        }
        n /= 1000.;
    }
    String::new()
}
pub(crate) fn date(seconds: i64) -> String {
    if seconds == 0 {
        return "—".into();
    }
    time::OffsetDateTime::from_unix_timestamp(seconds)
        .map_or_else(|_| "—".into(), |t| t.date().to_string())
}
pub(crate) fn icon(f: &mut canvas::Frame, kind: EntryKind, origin: Point, s: f32, t: &ThemeTokens) {
    let icon = match kind {
        EntryKind::Folder => Icon::Folder,
        EntryKind::Audio => Icon::Music,
        EntryKind::Luts => Icon::SlidersVertical,
        EntryKind::Video => Icon::SquarePlay,
        EntryKind::Images => Icon::Image,
        EntryKind::Subtitles => Icon::Subtitles,
        _ => Icon::File,
    };
    icon.draw(f, origin, 16. * s, t.ui.text_secondary.to_iced());
}

pub(crate) fn asset_icon(
    f: &mut canvas::Frame,
    kind: AssetKind,
    origin: Point,
    scale: f32,
    t: &ThemeTokens,
) {
    let kind = match kind {
        AssetKind::Video => EntryKind::Video,
        AssetKind::Audio => EntryKind::Audio,
        AssetKind::Image | AssetKind::ImageSequence => EntryKind::Images,
        AssetKind::Lut => EntryKind::Luts,
    };
    icon(f, kind, origin, scale, t);
}

pub(crate) fn asset_path(a: &Asset, dir: Option<&Path>) -> PathBuf {
    if !a.relative_path.is_empty()
        && let Some(dir) = dir
    {
        return dir.join(&a.relative_path);
    }
    if a.fallback_absolute_path.is_empty() {
        a.relative_path.clone().into()
    } else {
        a.fallback_absolute_path.clone().into()
    }
}
pub(crate) fn grid_border(frame: &mut canvas::Frame, rect: Rectangle, t: &ThemeTokens) {
    let inset = t.metrics.border_width;
    let path = canvas::Path::rounded_rectangle(
        Point::new(rect.x + inset, rect.y + inset),
        Size::new(
            (rect.width - 2. * inset).max(0.),
            (rect.height - 2. * inset).max(0.),
        ),
        t.metrics.radius_sm.into(),
    );
    frame.stroke(
        &path,
        canvas::Stroke::default()
            .with_width(inset)
            .with_color(t.ui.border_strong.to_iced()),
    );
}
pub(crate) fn thumbnail_box(frame: &mut canvas::Frame, rect: Rectangle, top: f32, t: &ThemeTokens) {
    let path = canvas::Path::rounded_rectangle(
        Point::new(rect.x, top + rect.y),
        rect.size(),
        t.metrics.radius_sm.into(),
    );
    frame.fill(&path, t.viewport_background(true).to_iced());
    frame.stroke(
        &path,
        canvas::Stroke::default()
            .with_width(t.metrics.border_width)
            .with_color(t.ui.border_subtle.to_iced()),
    );
}
pub(crate) fn clock(us: i64) -> String {
    let sec = us.max(0) / 1_000_000;
    format!("{:02}:{:02}", sec / 60, sec % 60)
}
pub(crate) fn inspect_lines(
    path: &Path,
    meta: Option<&kerframe_core::AssetMetadata>,
    stats: Option<(u64, i64)>,
    usage: Option<u32>,
) -> [String; 2] {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut parts = Vec::new();
    if let Some(m) = meta {
        if m.width > 0 {
            parts.push(format!("{}×{}", m.width, m.height));
            if let Some(fps) = m.fps
                && m.duration_us > 0
            {
                parts.push(format!("{:.2} fps", fps.as_f64()));
            }
        } else if let Some(a) = m.audio_streams.first() {
            parts.push(format!(
                "{} kHz | {} ch",
                a.sample_rate as f32 / 1000.,
                a.channels
            ));
        }
        let codecs = m
            .video_codec
            .iter()
            .map(String::as_str)
            .chain(m.audio_streams.first().map(|a| a.codec.as_str()))
            .collect::<Vec<_>>()
            .join("/");
        if !codecs.is_empty() {
            parts.push(codecs.to_uppercase());
        }
        if m.duration_us > 0 {
            parts.push(clock(m.duration_us));
        }
    }
    if let Some((bytes, _)) = stats {
        parts.push(file_size(bytes));
    }
    if let Some(n) = usage {
        parts.push(format!("Used ×{n}"));
    }
    [name, parts.join(" | ")]
}
pub(crate) struct Inspection<'a> {
    tokens: &'a ThemeTokens,
    primitive: BrowserFilmstripPrimitive,
    picture: Option<cards::Picture>,
    zone: u8,
    anchor: Point,
    info: Arc<InspectionInfo>,
}
impl<'a> Inspection<'a> {
    pub(crate) fn new(
        tokens: &'a ThemeTokens,
        info: Arc<InspectionInfo>,
        zone: u8,
        primitive: BrowserFilmstripPrimitive,
        picture: Option<cards::Picture>,
        anchor: Point,
    ) -> Self {
        Self {
            tokens,
            primitive,
            picture,
            zone,
            anchor,
            info,
        }
    }

    fn kind(&self) -> EntryKind {
        self.info.kind()
    }
    fn compact(&self) -> bool {
        matches!(
            self.kind(),
            EntryKind::Other | EntryKind::Luts | EntryKind::Subtitles | EntryKind::Folder
        )
    }
}
impl iced::advanced::Overlay<Message, Theme, iced::Renderer> for Inspection<'_> {
    fn layout(&mut self, _: &iced::Renderer, b: Size) -> layout::Node {
        let s = self.tokens.ui_scale;
        let (w, h) = if self.compact() {
            ((300. * s).min(b.width), (52. * s).min(b.height))
        } else {
            let w = (364. * s)
                .min(b.width)
                .min(((b.height - 64. * s).max(0.) * 16. / 9.) + 20. * s);
            (
                w,
                ((w - 20. * s).max(0.) * 9. / 16. + 64. * s).min(b.height),
            )
        };
        layout::Node::new(Size::new(w, h)).move_to(Point::new(
            self.anchor.x.clamp(0., b.width - w),
            (self.anchor.y - h * 0.4).clamp(0., b.height - h),
        ))
    }
    fn draw(
        &self,
        r: &mut iced::Renderer,
        _: &Theme,
        _: &iced::advanced::renderer::Style,
        l: Layout<'_>,
        _: iced::mouse::Cursor,
    ) {
        let b = l.bounds();
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let mut f = canvas::Frame::new(r, b.size());
        let panel = canvas::Path::rounded_rectangle(
            Point::ORIGIN,
            b.size(),
            self.tokens.metrics.radius_md.into(),
        );
        f.fill(&panel, ui.context_menu_bg.to_iced());
        f.stroke(
            &panel,
            canvas::Stroke::default()
                .with_width(self.tokens.metrics.border_width)
                .with_color(ui.border_strong.to_iced()),
        );
        let w = (b.width - 20. * s).max(0.);
        let area = Rectangle {
            x: 10. * s,
            y: 10. * s,
            width: w,
            height: w * 9. / 16.,
        };
        let compact = self.compact();
        if compact {
            icon(
                &mut f,
                self.kind(),
                Point::new(10. * s, 18. * s),
                s,
                self.tokens,
            );
        } else {
            f.fill_rectangle(
                area.position(),
                area.size(),
                self.tokens.viewport_background(true).to_iced(),
            );
            if self.picture.is_none() && !self.primitive.has_tiles() {
                icon(
                    &mut f,
                    self.kind(),
                    Point::new(b.width / 2. - 16. * s, area.center_y() - 16. * s),
                    2. * s,
                    self.tokens,
                );
            }
            if self.zone > 0 && self.kind() == EntryKind::Video {
                f.fill_rectangle(
                    Point::new(area.x, area.y + area.height),
                    Size::new(area.width * (self.zone - 1) as f32 / 31., 2. * s),
                    ui.accent.to_iced(),
                );
            }
        }
        for (i, line) in self.info.lines().iter().enumerate() {
            draw_text_line(
                &mut f,
                line,
                if compact {
                    Point::new(34. * s, (9. + 16. * i as f32) * s)
                } else {
                    Point::new(10. * s, area.height + (20. + 16. * i as f32) * s)
                },
                if compact { w - 24. * s } else { w },
                11. * s,
                fonts::GEIST_MONO,
                if i == 0 {
                    ui.text_primary
                } else {
                    ui.text_secondary
                }
                .to_iced(),
            );
        }
        r.with_layer(b, |r| {
            draw_frame_at(r, b, f);
            if !compact {
                let area = area + Vector::new(b.x, b.y);
                if let Some(picture) = &self.picture {
                    picture.draw(r, area, 1.0);
                } else if self.primitive.has_tiles() {
                    PrimitiveRenderer::draw_primitive(r, area, self.primitive.clone());
                }
            }
        });
    }
}

pub(super) fn draw_frame_at(
    renderer: &mut iced::Renderer,
    bounds: Rectangle,
    frame: canvas::Frame,
) {
    renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
        GeometryRenderer::draw_geometry(renderer, frame.into_geometry())
    });
}
