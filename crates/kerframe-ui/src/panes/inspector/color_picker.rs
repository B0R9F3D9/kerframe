//! Inspector-side color picker integration: previews, commits, targeted edits and overlays.

use std::sync::Arc;

use iced::{Element, Fill, Task};
use kerframe_core::{
    ClipContent, EditCommand, EditSource, EffectKind, Project, PropertyChange, Rgba, Transaction,
};

use super::{InspectorHost, handle_inspector_command, hex_color_for, update_clip};
use crate::commands::Action;
pub(crate) use crate::protocol::inspector::{ColorPickerEvent, ColorPickerTarget};
use crate::protocol::{HexColorTarget, Message, PanelKind, SettingsMessage};
use kerframe_design::widgets::color_picker::{
    ChannelId, ColorPickerState as DesignColorPickerState, DragArea, Hsva, PickerTarget,
    Rgba as DesignRgba, channel_input_id, color_picker_card, format_hex, parse_hex_rgba,
    popover_geometry,
};
use kerframe_session::playback::preview_control::{ActiveInteractiveEdit, InteractiveEditKind};

impl ColorPickerTarget {
    #[must_use]
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Border(id) => format!("border-color:{id}"),
            Self::Text(id) => format!("text-color:{id}"),
            Self::EffectKey { clip_id, effect_id } => {
                format!("effect-key-color:{clip_id}:{effect_id}")
            }
        }
    }

    #[must_use]
    pub(crate) fn show_alpha(&self) -> bool {
        !matches!(self, Self::EffectKey { .. })
    }

    #[must_use]
    pub(crate) fn default_color(&self) -> Rgba {
        match self {
            Self::EffectKey { .. } => Rgba::new(0.0, 1.0, 0.0, 1.0),
            Self::Border(_) | Self::Text(_) => Rgba::WHITE,
        }
    }
}

impl PickerTarget for ColorPickerTarget {
    fn key(&self) -> String {
        match self {
            Self::Border(id) => format!("border-color:{id}"),
            Self::Text(id) => format!("text-color:{id}"),
            Self::EffectKey { clip_id, effect_id } => {
                format!("effect-key-color:{clip_id}:{effect_id}")
            }
        }
    }

    fn show_alpha(&self) -> bool {
        !matches!(self, Self::EffectKey { .. })
    }

    fn default_color(&self) -> DesignRgba {
        match self {
            Self::EffectKey { .. } => DesignRgba::new(0.0, 1.0, 0.0, 1.0),
            Self::Border(_) | Self::Text(_) => DesignRgba::WHITE,
        }
    }
}

pub(crate) type ColorPickerState = DesignColorPickerState<ColorPickerTarget, ActiveInteractiveEdit>;

pub(crate) fn to_design_rgba(color: Rgba) -> DesignRgba {
    DesignRgba::new(color.r, color.g, color.b, color.a)
}

pub(crate) fn to_core_rgba(color: DesignRgba) -> Rgba {
    Rgba::new(color.r, color.g, color.b, color.a)
}

fn same_rgba(left: Rgba, right: Rgba) -> bool {
    (left.r - right.r).abs() <= 1e-4
        && (left.g - right.g).abs() <= 1e-4
        && (left.b - right.b).abs() <= 1e-4
        && (left.a - right.a).abs() <= 1e-4
}

fn same_hsva(left: Hsva, right: Hsva) -> bool {
    (left.h - right.h).abs() <= 1e-4
        && (left.s - right.s).abs() <= 1e-4
        && (left.v - right.v).abs() <= 1e-4
        && (left.a - right.a).abs() <= 1e-4
}

fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn sanitize_hsva(hsva: Hsva, show_alpha: bool) -> Hsva {
    Hsva {
        h: if hsva.h.is_finite() {
            hsva.h.clamp(0.0, 360.0)
        } else {
            0.0
        },
        s: clamp_unit(hsva.s),
        v: clamp_unit(hsva.v),
        a: if show_alpha { clamp_unit(hsva.a) } else { 1.0 },
    }
}

pub(crate) fn normalize_target_color(target: &ColorPickerTarget, color: Rgba) -> Rgba {
    if target.show_alpha() {
        color
    } else {
        Rgba::new(color.r, color.g, color.b, 1.0)
    }
}

pub(crate) fn color_command(
    project: &Project,
    target: &ColorPickerTarget,
    color: Rgba,
) -> Option<EditCommand> {
    match target {
        ColorPickerTarget::Border(clip_id) => Some(EditCommand::SetProperty {
            change: PropertyChange::LayerBorderColor {
                clip_id: clip_id.clone(),
                value: color,
            },
        }),
        ColorPickerTarget::Text(clip_id) => {
            let mut data = project.find_clip(clip_id)?.2.text()?.clone();
            data.style.color = color;
            Some(EditCommand::SetProperty {
                change: PropertyChange::TextClip {
                    clip_id: clip_id.clone(),
                    value: data,
                },
            })
        }
        ColorPickerTarget::EffectKey { clip_id, effect_id } => Some(EditCommand::SetProperty {
            change: PropertyChange::EffectKeyColor {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
                value: color,
            },
        }),
    }
}

fn apply_color_preview(project: &mut Project, target: &ColorPickerTarget, color: Rgba) -> bool {
    match target {
        ColorPickerTarget::Border(clip_id) => update_clip(project, clip_id, |clip| {
            clip.layer_params.border_color = color;
        }),
        ColorPickerTarget::Text(clip_id) => update_clip(project, clip_id, |clip| {
            if let ClipContent::Text(data) = &mut clip.content {
                data.style.color = color;
            }
        }),
        ColorPickerTarget::EffectKey { clip_id, effect_id } => {
            update_clip(project, clip_id, |clip| {
                if let Some(effect) = clip
                    .effects
                    .iter_mut()
                    .find(|effect| &effect.id == effect_id)
                    && let EffectKind::ChromaKey { key_color, .. } = &mut effect.kind
                {
                    *key_color = color;
                }
            })
        }
    }
}

fn cancel_color_picker_drag(host: &mut impl InspectorHost) {
    let token = {
        let Some(open) = host.insp_color_picker_mut().open_mut() else {
            return;
        };
        let token = open.preview_token.take();
        if let Some(start) = open.drag_start_hsva.take() {
            open.hsva = start;
        }
        open.hex_draft = None;
        open.editing_channel = None;
        open.channel_draft = None;
        token
    };
    if let Some(token) = token {
        host.insp_preview_controller()
            .finish_inspector_edit(token, true);
    }
}

pub(crate) fn close_color_picker(host: &mut impl InspectorHost) {
    cancel_color_picker_drag(host);
    host.insp_color_picker_mut().close();
}

pub(crate) fn handle_color_picker_escape(host: &mut impl InspectorHost) -> bool {
    let Some(open) = host.insp_color_picker_mut().open_mut() else {
        return false;
    };
    if open.editing_channel.is_some() {
        open.editing_channel = None;
        open.channel_draft = None;
        return true;
    }
    if host.insp_color_picker().is_dragging() {
        cancel_color_picker_drag(host);
    } else {
        close_color_picker(host);
    }
    true
}

fn preview_picker_color(host: &mut impl InspectorHost, hsva: Hsva) {
    let (target, show_alpha, old_hsva, existing_token, drag_start) = {
        let Some(open) = host.insp_color_picker_mut().open_mut() else {
            return;
        };
        let target = open.target.clone();
        let show_alpha = target.show_alpha();
        (
            target,
            show_alpha,
            open.hsva,
            open.preview_token,
            open.drag_start_hsva,
        )
    };
    let hsva = sanitize_hsva(hsva, show_alpha);
    if same_hsva(hsva, old_hsva) {
        return;
    }
    let controller = Arc::clone(host.insp_preview_controller());
    let snapshot = Arc::clone(host.insp_snapshot());
    let (token, start) = if let Some(token) = existing_token {
        (Some(token), drag_start.unwrap_or(old_hsva))
    } else {
        let token = controller.begin_interactive_edit(
            InteractiveEditKind::InspectorDrag,
            snapshot.identity(),
            snapshot.revision(),
        );
        let token = controller.is_edit_active(token).then_some(token);
        (token, drag_start.unwrap_or(old_hsva))
    };
    {
        let Some(open) = host.insp_color_picker_mut().open_mut() else {
            return;
        };
        open.hsva = hsva;
        open.drag_start_hsva = Some(start);
        open.preview_token = token;
        open.hex_draft = None;
        open.editing_channel = None;
        open.channel_draft = None;
    }
    let Some(token) = token else {
        return;
    };
    let color = to_core_rgba(if show_alpha {
        hsva.to_rgba()
    } else {
        hsva.with_alpha(1.0).to_rgba()
    });
    let mut project = snapshot.project().clone();
    if apply_color_preview(&mut project, &target, color) {
        controller.preview_inspector_project(token, project);
    }
}

fn apply_picker_color(host: &mut impl InspectorHost, hsva: Hsva, gesture: bool) -> bool {
    let (target, color) = {
        let Some(open) = host.insp_color_picker_mut().open_mut() else {
            return false;
        };
        let show_alpha = open.target.show_alpha();
        let hsva = sanitize_hsva(hsva, show_alpha);
        open.hsva = hsva;
        open.drag_start_hsva = None;
        open.preview_token = None;
        open.hex_draft = None;
        open.editing_channel = None;
        open.channel_draft = None;
        let target = open.target.clone();
        let color = to_core_rgba(if show_alpha {
            hsva.to_rgba()
        } else {
            hsva.with_alpha(1.0).to_rgba()
        });
        (target, color)
    };
    let current = hex_color_for(host.insp_snapshot().project(), &target)
        .map(|value| normalize_target_color(&target, value));
    if current.is_some_and(|existing| same_rgba(existing, color)) {
        return false;
    }
    let Some(command) = color_command(host.insp_snapshot().project(), &target, color) else {
        return false;
    };
    let transaction = Transaction::new("Color", EditSource::Human, vec![command]);
    let result = if gesture {
        host.insp_apply_gesture_transaction(transaction)
    } else {
        host.insp_apply_transaction(transaction)
    };
    result.is_ok()
}

fn finish_picker_drag(host: &mut impl InspectorHost, hsva: Hsva) {
    let (target, show_alpha, token, final_hsva) = {
        let Some(open) = host.insp_color_picker_mut().open_mut() else {
            return;
        };
        let show_alpha = open.target.show_alpha();
        let final_hsva = sanitize_hsva(hsva, show_alpha);
        let target = open.target.clone();
        let token = open.preview_token.take();
        open.drag_start_hsva = None;
        open.hex_draft = None;
        open.editing_channel = None;
        open.channel_draft = None;
        (target, show_alpha, token, final_hsva)
    };
    let final_color = to_core_rgba(if show_alpha {
        final_hsva.to_rgba()
    } else {
        final_hsva.with_alpha(1.0).to_rgba()
    });
    let current = hex_color_for(host.insp_snapshot().project(), &target)
        .map(|value| normalize_target_color(&target, value));
    let changed = current.is_none_or(|existing| !same_rgba(existing, final_color));
    if let Some(token) = token {
        host.insp_preview_controller()
            .finish_inspector_edit(token, !changed);
    }
    if let Some(open) = host.insp_color_picker_mut().open_mut() {
        open.hsva = final_hsva;
    }
    if changed {
        let _ = apply_picker_color(host, final_hsva, true);
    }
}

fn update_picker_from_project(host: &mut impl InspectorHost) {
    let Some((target, current_hue)) = host
        .insp_color_picker()
        .open()
        .map(|open| (open.target.clone(), open.hsva.h))
    else {
        return;
    };
    let Some(color) = hex_color_for(host.insp_snapshot().project(), &target) else {
        return;
    };
    let color = normalize_target_color(&target, color);
    let hsva = Hsva::from_rgba_preserving_hue(to_design_rgba(color), Some(current_hue));
    if let Some(open) = host.insp_color_picker_mut().open_mut() {
        open.hsva = hsva;
        open.drag_start_hsva = None;
        open.preview_token = None;
        open.hex_draft = None;
        open.editing_channel = None;
        open.channel_draft = None;
    }
}

fn commit_channel_text(host: &mut impl InspectorHost, channel: ChannelId) -> Task<Message> {
    let Some((mode, base_hsva, draft)) = host.insp_color_picker().open().and_then(|open| {
        (open.editing_channel == Some(channel))
            .then(|| (open.channel_mode, open.hsva, open.channel_draft.clone()))
    }) else {
        return Task::none();
    };
    let draft = draft.unwrap_or_default();
    let Ok(value) = draft.trim().parse::<f32>() else {
        host.insp_record_action_error(format!("Invalid color value: {draft}"));
        return Task::none();
    };
    let hsva = channel.apply_display_value(base_hsva, mode, value);
    if let Some(open) = host.insp_color_picker_mut().open_mut() {
        open.editing_channel = None;
        open.channel_draft = None;
    }
    let _ = apply_picker_color(host, hsva, false);
    Task::none()
}

fn submit_picker_hex(host: &mut impl InspectorHost) {
    let Some((show_alpha, previous_hue, draft)) = host.insp_color_picker().open().map(|open| {
        let show_alpha = open.target.show_alpha();
        (
            show_alpha,
            open.hsva.h,
            open.hex_draft
                .clone()
                .unwrap_or_else(|| format_hex(open.hsva.to_rgba(), show_alpha)),
        )
    }) else {
        return;
    };
    let Some(color) = parse_hex_rgba(&draft) else {
        host.insp_record_action_error(format!("Invalid hex color: {draft}"));
        return;
    };
    let color = if show_alpha {
        color
    } else {
        DesignRgba::new(color.r, color.g, color.b, 1.0)
    };
    let hsva = Hsva::from_rgba_preserving_hue(color, Some(previous_hue));
    let _ = apply_picker_color(host, hsva, false);
}

pub(crate) fn pre_update(host: &mut impl InspectorHost, message: &Message) -> bool {
    if matches!(message, Message::Action(Action::Close)) && handle_color_picker_escape(host) {
        return true;
    }
    if matches!(
        message,
        Message::Settings(SettingsMessage::Open)
            | Message::OpenProjectSettings
            | Message::CloseRequested
            | Message::Palette(_)
            | Message::Select(_)
            | Message::SelectToggle(_)
            | Message::SelectRange(_)
            | Message::SelectMany(..)
            | Message::SetInspectorTab(_)
            | Message::SelectAsset(_)
            | Message::TogglePanel(PanelKind::Inspector)
            | Message::Undo
            | Message::Redo
    ) {
        if matches!(
            message,
            Message::Settings(SettingsMessage::Open)
                | Message::OpenProjectSettings
                | Message::CloseRequested
        ) {
            host.insp_close_palette();
        }
        close_color_picker(host);
    }
    if matches!(message, Message::ColorPicker(ColorPickerEvent::Open { .. })) {
        host.insp_prepare_color_picker_open();
    }
    false
}

pub(crate) fn handle_color_picker_message(
    host: &mut impl InspectorHost,
    event: ColorPickerEvent,
) -> Task<Message> {
    match event {
        ColorPickerEvent::Open { target, anchor } => picker_open(host, target, anchor),
        ColorPickerEvent::Close => {
            close_color_picker(host);
            Task::none()
        }
        ColorPickerEvent::Reset { target } => picker_reset(host, &target),
        ColorPickerEvent::AreaPreview { area: _, hsva } => {
            preview_picker_color(host, hsva);
            Task::none()
        }
        ColorPickerEvent::AreaCommit { hsva } => {
            finish_picker_drag(host, hsva);
            Task::none()
        }
        ColorPickerEvent::AreaCancel => {
            cancel_color_picker_drag(host);
            Task::none()
        }
        ColorPickerEvent::AreaWheel {
            area,
            forward,
            shift,
        } => picker_wheel(host, area, forward, shift),
        ColorPickerEvent::ChannelPreview { channel: _, hsva } => {
            preview_picker_color(host, hsva);
            Task::none()
        }
        ColorPickerEvent::ChannelCommit {
            channel: _,
            hsva,
            gesture,
        } => {
            if gesture {
                finish_picker_drag(host, hsva);
            } else {
                if host.insp_color_picker().is_dragging() {
                    return Task::none();
                }
                let _ = apply_picker_color(host, hsva, false);
            }
            Task::none()
        }
        ColorPickerEvent::ChannelCancel => {
            cancel_color_picker_drag(host);
            Task::none()
        }
        ColorPickerEvent::ChannelBeginText { channel } => {
            let Some(open) = host.insp_color_picker_mut().open_mut() else {
                return Task::none();
            };
            open.editing_channel = Some(channel);
            open.channel_draft = Some(channel.format_value(open.hsva, open.channel_mode));
            open.hex_draft = None;
            iced::widget::operation::focus(channel_input_id(channel))
        }
        ColorPickerEvent::ChannelTextInput { channel, text } => {
            if let Some(open) = host.insp_color_picker_mut().open_mut()
                && open.editing_channel == Some(channel)
            {
                open.channel_draft = Some(text);
            }
            Task::none()
        }
        ColorPickerEvent::ChannelTextSubmit { channel } => commit_channel_text(host, channel),
        ColorPickerEvent::ChannelTextCancel => {
            if let Some(open) = host.insp_color_picker_mut().open_mut() {
                open.editing_channel = None;
                open.channel_draft = None;
            }
            Task::none()
        }
        ColorPickerEvent::ToggleChannelMode => {
            if let Some(open) = host.insp_color_picker_mut().open_mut() {
                open.channel_mode = open.channel_mode.toggle();
                open.editing_channel = None;
                open.channel_draft = None;
            }
            Task::none()
        }
        ColorPickerEvent::HexInput(text) => {
            if let Some(open) = host.insp_color_picker_mut().open_mut() {
                open.hex_draft = Some(text);
            }
            Task::none()
        }
        ColorPickerEvent::HexSubmit => {
            submit_picker_hex(host);
            Task::none()
        }
        ColorPickerEvent::HexFieldInput { target, text } => {
            host.insp_inspector_mut().set_draft(target.key(), text);
            Task::none()
        }
        ColorPickerEvent::HexFieldSubmit { target } => handle_inspector_hex_submit(host, &target),
        ColorPickerEvent::PickPreset(color) => picker_pick_preset(host, color),
        ColorPickerEvent::RevertOriginal => picker_revert(host),
    }
}

fn picker_open(
    host: &mut impl InspectorHost,
    target: ColorPickerTarget,
    anchor: iced::Rectangle,
) -> Task<Message> {
    let Some(color) = hex_color_for(host.insp_snapshot().project(), &target) else {
        return Task::none();
    };
    let anchor = host.insp_pointer_position().map_or(anchor, |position| {
        iced::Rectangle::new(position, iced::Size::ZERO)
    });
    cancel_color_picker_drag(host);
    let color = normalize_target_color(&target, color);
    host.insp_inspector_mut().clear_editing();
    host.insp_end_undo_coalescing_series();
    host.insp_color_picker_mut()
        .open_at(target, anchor, to_design_rgba(color));
    Task::none()
}

fn picker_reset(host: &mut impl InspectorHost, target: &ColorPickerTarget) -> Task<Message> {
    let color = normalize_target_color(target, target.default_color());
    let current = hex_color_for(host.insp_snapshot().project(), target)
        .map(|value| normalize_target_color(target, value));
    if !current.is_some_and(|existing| same_rgba(existing, color))
        && let Some(command) = color_command(host.insp_snapshot().project(), target, color)
    {
        let _ = host.insp_apply_gesture_transaction(Transaction::new(
            "Reset color",
            EditSource::Human,
            vec![command],
        ));
    }
    if host.insp_color_picker().is_open_for(target) {
        update_picker_from_project(host);
    }
    Task::none()
}

fn picker_wheel(
    host: &mut impl InspectorHost,
    area: DragArea,
    forward: bool,
    shift: bool,
) -> Task<Message> {
    if host.insp_color_picker().is_dragging() {
        return Task::none();
    }
    let Some((base, show_alpha)) = host
        .insp_color_picker()
        .open()
        .map(|open| (open.hsva, open.target.show_alpha()))
    else {
        return Task::none();
    };
    let sign = if forward { -1.0 } else { 1.0 };
    let next = match area {
        DragArea::Hue => {
            let step = if shift { 1.0 } else { 5.0 } * sign;
            Hsva {
                h: (base.h + step).rem_euclid(360.0),
                ..base
            }
        }
        DragArea::Alpha => {
            let step = if shift { 0.01 } else { 0.05 } * sign;
            Hsva {
                a: (base.a + step).clamp(0.0, 1.0),
                ..base
            }
        }
        DragArea::Sv => base,
    };
    let next = sanitize_hsva(next, show_alpha);
    if !same_hsva(next, base) {
        let _ = apply_picker_color(host, next, false);
    }
    Task::none()
}

fn picker_pick_preset(host: &mut impl InspectorHost, color: DesignRgba) -> Task<Message> {
    let Some((show_alpha, hue)) = host
        .insp_color_picker()
        .open()
        .map(|open| (open.target.show_alpha(), open.hsva.h))
    else {
        return Task::none();
    };
    let color = if show_alpha {
        color
    } else {
        DesignRgba::new(color.r, color.g, color.b, 1.0)
    };
    let hsva = Hsva::from_rgba_preserving_hue(color, Some(hue));
    let _ = apply_picker_color(host, hsva, true);
    Task::none()
}

fn picker_revert(host: &mut impl InspectorHost) -> Task<Message> {
    let Some((show_alpha, initial)) = host
        .insp_color_picker()
        .open()
        .map(|open| (open.target.show_alpha(), open.initial_hsva))
    else {
        return Task::none();
    };
    let initial = sanitize_hsva(initial, show_alpha);
    let _ = apply_picker_color(host, initial, true);
    Task::none()
}

pub(crate) fn color_picker_overlay<'a>(
    host: &'a impl InspectorHost,
    base: Element<'a, Message>,
) -> Element<'a, Message> {
    if !host.insp_color_picker().is_open() {
        return base;
    }
    let backdrop: Element<'a, Message> = iced::widget::opaque(
        iced::widget::mouse_area(iced::widget::space().width(Fill).height(Fill))
            .on_press(Message::ColorPicker(ColorPickerEvent::Close))
            .on_right_press(Message::ColorPicker(ColorPickerEvent::Close)),
    );
    let on_event: Arc<dyn Fn(ColorPickerEvent) -> Message + Send + Sync> =
        Arc::new(Message::ColorPicker);
    let layer = iced::widget::responsive(move |size| {
        let Some(picker) = host.insp_color_picker().open() else {
            return iced::widget::space().into();
        };
        let tokens = host.insp_tokens();
        let layout = host.insp_effective_layout(size);
        let inspector_left = if layout.inspector_collapsed {
            size.width
        } else {
            size.width - layout.inspector_width_px * tokens.ui_scale
        };
        let top_inset = (crate::protocol::ui_layout::TOP_MENU_BAR_HEIGHT + 6.0) * tokens.ui_scale;
        let bottom_inset = (22.0 + 6.0) * tokens.ui_scale;
        let (origin, card_size) = popover_geometry(
            size,
            picker.anchor,
            picker.target.show_alpha(),
            tokens.ui_scale,
            inspector_left,
            top_inset,
            bottom_inset,
        );
        let card = color_picker_card(tokens, picker, card_size, &on_event);
        iced::widget::pin(iced::widget::opaque(card))
            .x(origin.x)
            .y(origin.y)
            .into()
    });
    iced::widget::stack![base, backdrop, layer]
        .width(Fill)
        .height(Fill)
        .into()
}

pub(crate) fn handle_inspector_hex_submit(
    host: &mut impl InspectorHost,
    target: &HexColorTarget,
) -> Task<Message> {
    let key = target.key();
    let draft = host
        .insp_inspector_mut()
        .draft(&key)
        .unwrap_or_default()
        .to_owned();
    let current = hex_color_for(host.insp_snapshot().project(), target);
    let parsed = parse_hex_rgba(&draft).map(to_core_rgba).or(current);
    let Some(color) = parsed.map(|color| normalize_target_color(target, color)) else {
        host.insp_record_action_error("Invalid hex color".to_owned());
        return Task::none();
    };
    let command = color_command(host.insp_snapshot().project(), target, color);
    host.insp_inspector_mut().clear_draft(&key);
    match command {
        Some(command) => handle_inspector_command(host, "Color", vec![command]),
        None => Task::none(),
    }
}
