//! Canvas drawing helpers shared by browser list, media pool and source monitor.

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
pub(crate) enum ViewIcon {
    Table,
    List,
    Grid,
    Options,
}
pub(crate) struct ViewGlyph<'a>(pub &'a ThemeTokens, pub ViewIcon);
impl canvas::Program<Message> for ViewGlyph<'_> {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        b: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut f = canvas::Frame::new(renderer, b.size());
        let s = self.0.ui_scale;
        let color = self.0.ui.text_secondary.to_iced();
        match self.1 {
            ViewIcon::Table => {
                let stroke = canvas::Stroke::default().with_width(s).with_color(color);
                f.stroke_rectangle(
                    Point::new(4.5 * s, 5.5 * s),
                    Size::new(13. * s, 11. * s),
                    stroke,
                );
                for y in [9., 12.5] {
                    f.fill_rectangle(Point::new(5. * s, y * s), Size::new(12. * s, s), color);
                }
                f.fill_rectangle(Point::new(10. * s, 6. * s), Size::new(s, 10. * s), color);
            }
            ViewIcon::Grid => {
                for x in [5., 12.] {
                    for y in [5., 12.] {
                        f.stroke_rectangle(
                            Point::new(x * s, y * s),
                            Size::new(5. * s, 5. * s),
                            canvas::Stroke::default().with_width(s).with_color(color),
                        );
                    }
                }
            }
            ViewIcon::List => {
                for y in [6., 10., 14.] {
                    f.fill_rectangle(
                        Point::new(5. * s, y * s),
                        Size::new(12. * s, 1.5 * s),
                        color,
                    );
                }
            }
            ViewIcon::Options => {
                for x in [6., 11., 16.] {
                    f.fill(
                        &canvas::Path::circle(Point::new(x * s, 11. * s), 1.25 * s),
                        color,
                    );
                }
            }
        }
        vec![f.into_geometry()]
    }
}
pub(crate) struct EmptyIcon<'a>(pub &'a ThemeTokens, pub bool);
impl canvas::Program<Message> for EmptyIcon<'_> {
    type State = ();
    fn draw(
        &self,
        _: &(),
        r: &iced::Renderer,
        _: &Theme,
        b: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut f = canvas::Frame::new(r, b.size());
        let s = self.0.ui_scale;
        if self.1 {
            let p = canvas::Path::new(|p| {
                p.rectangle(Point::new(6. * s, 15. * s), Size::new(24. * s, 17. * s));
                p.move_to(Point::new(11. * s, 15. * s));
                p.bezier_curve_to(
                    Point::new(11. * s, 0.),
                    Point::new(25. * s, 0.),
                    Point::new(25. * s, 15. * s),
                );
            });
            f.stroke(
                &p,
                canvas::Stroke::default()
                    .with_color(self.0.ui.text_secondary.to_iced())
                    .with_width(2. * s),
            );
        } else {
            icon(
                &mut f,
                EntryKind::Folder,
                Point::new(2. * s, 2. * s),
                2. * s,
                self.0,
            );
        }
        vec![f.into_geometry()]
    }
}
pub(crate) fn icon(f: &mut canvas::Frame, kind: EntryKind, origin: Point, s: f32, t: &ThemeTokens) {
    let point = |x: f32, y: f32| Point::new(origin.x + x * s, origin.y + y * s);
    let p = canvas::Path::new(|p| {
        let line = |p: &mut canvas::path::Builder, coords: &[(f32, f32)]| {
            p.move_to(point(coords[0].0, coords[0].1));
            for &(x, y) in &coords[1..] {
                p.line_to(point(x, y));
            }
        };
        match kind {
            EntryKind::Folder => line(
                p,
                &[
                    (1., 14.),
                    (1., 3.),
                    (6., 3.),
                    (8., 5.),
                    (15., 5.),
                    (15., 14.),
                    (1., 14.),
                ],
            ),
            EntryKind::Audio => {
                line(p, &[(5., 12.), (5., 4.), (14., 2.), (14., 10.)]);
                p.circle(point(3., 12.), 2. * s);
                p.circle(point(12., 10.), 2. * s);
            }
            EntryKind::Luts => {
                for x in [4., 8., 12.] {
                    line(p, &[(x, 2.), (x, 14.)]);
                    p.circle(point(x, 16. - x), 1.5 * s);
                }
            }
            _ => {
                p.rectangle(point(1., 2.), Size::new(14. * s, 12. * s));
                match kind {
                    EntryKind::Video => line(p, &[(6., 5.), (11., 8.), (6., 11.), (6., 5.)]),
                    EntryKind::Images => {
                        line(p, &[(1., 12.), (6., 7.), (9., 10.), (12., 7.), (15., 10.)])
                    }
                    EntryKind::Subtitles => {
                        line(p, &[(3., 9.), (13., 9.)]);
                        line(p, &[(4., 11.), (12., 11.)]);
                    }
                    _ => line(p, &[(4., 6.), (11., 6.)]),
                }
            }
        }
    });
    f.stroke(
        &p,
        canvas::Stroke::default()
            .with_width(1.3 * s)
            .with_color(t.ui.text_secondary.to_iced()),
    );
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
                "{} kHz · {} ch",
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
    [name, parts.join(" · ")]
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
            r.with_translation(Vector::new(b.x, b.y), |r| {
                GeometryRenderer::draw_geometry(r, f.into_geometry())
            });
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
