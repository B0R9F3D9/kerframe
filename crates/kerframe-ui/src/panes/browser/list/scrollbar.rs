use iced::Rectangle;
use iced::advanced::{Renderer as _, renderer::Quad};

use super::CardListModel;

// Keeping the gutter stable prevents thumbnail height from changing when the list
// crosses the scroll threshold. Table headers use the same inset as their rows.
pub(crate) const GUTTER_WIDTH: f32 = 12.0;

pub(crate) struct ListLayout {
    pub content: Rectangle,
    pub(crate) gutter: Rectangle,
    pub max_scroll: f32,
    pub(crate) thumb_height: f32,
}

impl ListLayout {
    pub(crate) fn new(bounds: Rectangle, model: &impl CardListModel) -> Self {
        let width = GUTTER_WIDTH.min(bounds.width);
        let content = Rectangle {
            width: bounds.width - width,
            ..bounds
        };
        let gutter = Rectangle {
            x: content.x + content.width,
            width,
            ..bounds
        };
        let total = model.total_height(content.width);
        Self {
            content,
            gutter,
            max_scroll: (total - bounds.height).max(0.0),
            thumb_height: (bounds.height * bounds.height / total.max(1.0))
                .max(18.0)
                .min(bounds.height),
        }
    }

    pub(crate) fn travel(&self) -> f32 {
        self.gutter.height - self.thumb_height
    }

    pub(crate) fn grab_offset(&self, point: iced::Point, scroll: f32) -> Option<f32> {
        if !self.gutter.contains(point) || self.travel() <= 0. {
            return None;
        }
        let thumb = self.thumb(scroll)?;
        let offset = point.y - thumb.y;
        Some(if (0. ..=thumb.height).contains(&offset) {
            offset
        } else {
            thumb.height / 2.
        })
    }

    fn thumb(&self, scroll: f32) -> Option<Rectangle> {
        (self.max_scroll > 0.0).then(|| Rectangle {
            x: self.gutter.x + self.gutter.width - 7.0,
            y: self.gutter.y + scroll / self.max_scroll * self.travel(),
            width: 5.0,
            height: self.thumb_height,
        })
    }

    pub(crate) fn draw_scrollbar(
        &self,
        renderer: &mut iced::Renderer,
        viewport: &Rectangle,
        model: &impl CardListModel,
        scroll: f32,
    ) {
        if let Some(clip) = self.gutter.intersection(viewport) {
            renderer.with_layer(clip, |renderer| {
                renderer.fill_quad(
                    Quad {
                        bounds: self.gutter,
                        ..Default::default()
                    },
                    model.scroll_background(),
                );
                if let Some(thumb) = self.thumb(scroll) {
                    renderer.fill_quad(
                        Quad {
                            bounds: thumb,
                            ..Default::default()
                        },
                        model.scroll_bar_color(),
                    );
                }
            });
        }
    }
}
