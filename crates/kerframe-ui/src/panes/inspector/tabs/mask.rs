use iced::Element;
use kerframe_core::{Animated, ClipId, EffectId, Mask, MaskKind, PropertyChange, Vec2};

use super::{InspectorHost, scrub_row, segmented_row, selector_row};
use crate::protocol::Message;
use crate::protocol::inspector::{InspectorField, MaskField, MaskParam};

pub(super) fn mask_rows<'a>(
    host: &'a impl InspectorHost,
    id: &ClipId,
    effect: Option<&EffectId>,
    mask: Option<&Mask>,
    source_space: bool,
) -> Vec<Element<'a, Message>> {
    let set = |value| {
        Message::Property(Box::new(PropertyChange::Mask {
            clip_id: id.clone(),
            effect_id: effect.cloned(),
            value,
        }))
    };
    let shape = |kind| {
        let mut next = mask.cloned().unwrap_or_else(|| Mask {
            center: Animated::Static(if source_space {
                Vec2::new(0.5, 0.5)
            } else {
                Vec2::ZERO
            }),
            size: Animated::Static(Vec2::new(0.5, 0.5)),
            ..Default::default()
        });
        next.kind = kind;
        set(Some(next))
    };
    let current = mask.map(|m| m.kind);
    let mut rows = vec![selector_row(
        host,
        "Mask",
        segmented_row(
            host,
            vec![
                host.insp_segment_button("Off", mask.is_none(), set(None)),
                host.insp_segment_button(
                    "Rect",
                    current == Some(MaskKind::Rect),
                    shape(MaskKind::Rect),
                ),
                host.insp_segment_button(
                    "Ellipse",
                    current == Some(MaskKind::Ellipse),
                    shape(MaskKind::Ellipse),
                ),
            ],
        ),
    )];
    let Some(mask) = mask else { return rows };

    for (label, param) in [
        ("Center X", MaskParam::CenterX),
        ("Center Y", MaskParam::CenterY),
        ("Width", MaskParam::Width),
        ("Height", MaskParam::Height),
        ("Angle", MaskParam::Angle),
        ("Feather", MaskParam::Feather),
    ] {
        let field = MaskField {
            source_space,
            clip_id: id.clone(),
            effect_id: effect.cloned(),
            param,
        };
        let step = field.step();
        rows.push(scrub_row(host, label, InspectorField::Mask(field), step));
    }
    let inverted = Mask {
        invert: !mask.invert,
        ..mask.clone()
    };
    rows.push(selector_row(
        host,
        "Invert",
        host.insp_segment_button(
            if mask.invert { "On" } else { "Off" },
            mask.invert,
            set(Some(inverted)),
        ),
    ));
    rows
}
