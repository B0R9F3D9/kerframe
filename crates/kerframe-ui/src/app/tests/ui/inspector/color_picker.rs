//! Color picker widget, preview, commit and popover integration tests.

use super::*;

use crate::app::App;
use crate::commands::Action;
use crate::panes::inspector::*;
use crate::protocol::ColorPickerEvent;
use crate::protocol::Message;
use crate::protocol::inspector::ColorPickerTarget;

use iced::Length;
use kerframe_design::widgets::color_picker::channel::ChannelField;
use kerframe_design::widgets::color_picker::primitive::PickerTheme;
use kerframe_design::widgets::color_picker::program::{AreaProgram, SwatchProgram};
use kerframe_design::widgets::color_picker::{
    ChannelId, ChannelMode, DragArea, Hsva, Rgba as DesignRgba,
};

fn area_widget(
    app: &App,
    area: DragArea,
    hsva: Hsva,
    width: f32,
    height: f32,
) -> Element<'static, Message> {
    let theme = PickerTheme::from_tokens(&app.tokens);
    iced::widget::shader(AreaProgram::new(
        area,
        hsva,
        theme,
        Arc::new(Message::ColorPicker),
    ))
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .into()
}

fn split_widget(
    app: &App,
    original: Rgba,
    current: Rgba,
    width: f32,
    height: f32,
) -> Element<'static, Message> {
    let theme = PickerTheme::from_tokens(&app.tokens);
    iced::widget::shader(SwatchProgram::split(
        DesignRgba::new(original.r, original.g, original.b, original.a),
        DesignRgba::new(current.r, current.g, current.b, current.a),
        theme,
        Arc::new(Message::ColorPicker),
    ))
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .into()
}

fn open_picker(app: &mut App, target: ColorPickerTarget) {
    let anchor = Rectangle::new(Point::new(900.0, 240.0), Size::new(18.0, 18.0));
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::Open {
        target,
        anchor,
    }));
}

fn picker_hsva(app: &App) -> Option<Hsva> {
    app.color_picker.open().map(|picker| picker.hsva)
}

fn set_border_hex(app: &mut App, target: &HexColorTarget, hex: &str) {
    let _ = app.update(Message::InspectorHexInput {
        target: target.clone(),
        text: hex.to_owned(),
    });
    let _ = app.update(Message::InspectorHexSubmit(target.clone()));
}

fn border_color(app: &App, clip_id: &ClipId) -> Option<Rgba> {
    app.snapshot
        .project()
        .find_clip(clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color)
}

struct PickerHarness {
    widget: Element<'static, Message>,
    tree: Tree,
    node: layout::Node,
    bounds: Rectangle,
    renderer: iced::Renderer,
}

impl PickerHarness {
    fn new(
        widget: Element<'static, Message>,
        size: Size,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let mut widget = widget;
        let mut tree = Tree::empty();
        let node = mount_in(&mut widget, &mut tree, &renderer, size);
        let bounds = Layout::new(&node).bounds();
        Ok(Self {
            widget,
            tree,
            node,
            bounds,
            renderer,
        })
    }

    fn send(&mut self, event: &iced::Event, cursor: mouse::Cursor) -> (Vec<Message>, bool) {
        send_event_in(
            &mut self.widget,
            &mut self.tree,
            &self.node,
            &self.renderer,
            event,
            cursor,
            self.bounds,
        )
    }

    fn press(&mut self, cursor: mouse::Cursor) -> (Vec<Message>, bool) {
        self.send(
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            cursor,
        )
    }

    fn release(&mut self, cursor: mouse::Cursor) -> (Vec<Message>, bool) {
        self.send(
            &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            cursor,
        )
    }

    fn move_to(&mut self, position: Point) -> (Vec<Message>, bool) {
        self.send(
            &iced::Event::Mouse(mouse::Event::CursorMoved { position }),
            mouse::Cursor::Unavailable,
        )
    }

    fn redraw(&mut self) -> (Vec<Message>, bool) {
        self.send(&redraw(), mouse::Cursor::Unavailable)
    }
}

#[test]
fn target_alpha_and_defaults_follow_color_fields() {
    use kerframe_core::{EffectId, Rgba};
    let border = ColorPickerTarget::Border(ClipId::from("c"));
    assert!(border.show_alpha());
    let key = ColorPickerTarget::EffectKey {
        clip_id: ClipId::from("c"),
        effect_id: EffectId::from("fx"),
    };
    assert!(!key.show_alpha());
    assert_eq!(key.default_color(), Rgba::new(0.0, 1.0, 0.0, 1.0));
}

#[test]
fn color_picker_sv_drag_previews_without_touching_engine() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id.clone());
    set_border_hex(&mut app, &target, "#ff0000");
    assert_eq!(app.engine.undo_depth(), 1);
    open_picker(&mut app, target.clone());
    let start = picker_hsva(&app).ok_or("open picker")?;
    assert!(start.h.abs() < 1e-3 && start.s > 0.99 && start.v > 0.99);

    let size = Size::new(200.0, 132.0);
    let widget = area_widget(&app, DragArea::Sv, start, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let press = Point::new(bounds.x + bounds.width * 0.5, bounds.y + 1.0);
    let (messages, captured) = harness.press(mouse::Cursor::Available(press));
    assert!(captured && messages.is_empty());
    let (messages, captured) = harness.redraw();
    assert!(!captured, "RedrawRequested must not be captured");
    let [
        Message::ColorPicker(ColorPickerEvent::AreaPreview {
            area: DragArea::Sv,
            hsva,
        }),
    ] = messages.as_slice()
    else {
        return Err("expected SV preview".into());
    };
    assert!((hsva.s - 0.5).abs() < 0.02);
    apply_messages(&mut app, &messages);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(kerframe_session::playback::preview_control::InteractiveEditKind::InspectorDrag)
    );
    assert_eq!(
        app.engine.revision(),
        1,
        "drag preview must not touch engine"
    );
    assert_eq!(app.engine.undo_depth(), 1);
    let preview_color = app
        .preview_controller
        .current_request()
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color)
        .ok_or("preview clip")?;
    assert!(preview_color.r > 0.95);
    assert!((preview_color.g - 0.5).abs() < 0.03);

    let moved = Point::new(
        bounds.x + bounds.width * 0.2,
        bounds.y + bounds.height * 0.8,
    );
    let (messages, captured) = harness.move_to(moved);
    assert!(
        captured && messages.is_empty(),
        "CursorMoved must stay local to the widget"
    );
    let (messages, _) = harness.redraw();
    assert!(matches!(
        messages.as_slice(),
        [Message::ColorPicker(ColorPickerEvent::AreaPreview {
            area: DragArea::Sv,
            ..
        })]
    ));
    apply_messages(&mut app, &messages);
    assert!(
        picker_hsva(&app)
            .is_some_and(|hsva| (hsva.s - 0.2).abs() < 0.02 && (hsva.v - 0.2).abs() < 0.03)
    );
    let (messages, _) = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorLeft),
        mouse::Cursor::Unavailable,
    );
    assert!(
        messages.is_empty(),
        "leaving the window must not cancel drag"
    );
    Ok(())
}

#[test]
fn color_picker_sv_drag_release_commits_once_after_cursor_leaves()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id.clone());
    set_border_hex(&mut app, &target, "#ff0000");
    open_picker(&mut app, target);
    let start = picker_hsva(&app).ok_or("open picker")?;
    let size = Size::new(200.0, 132.0);
    let widget = area_widget(&app, DragArea::Sv, start, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let press = Point::new(bounds.x + bounds.width * 0.5, bounds.y + 1.0);
    let _ = harness.press(mouse::Cursor::Available(press));
    let moved = Point::new(
        bounds.x + bounds.width * 0.2,
        bounds.y + bounds.height * 0.8,
    );
    let _ = harness.move_to(moved);
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    let (messages, captured) = harness.release(mouse::Cursor::Unavailable);
    assert!(captured);
    let [
        Message::ColorPicker(ColorPickerEvent::AreaCommit {
            hsva: committed_hsva,
        }),
    ] = messages.as_slice()
    else {
        return Err("expected single commit outside window".into());
    };
    let committed_hsva = *committed_hsva;
    apply_messages(&mut app, &messages);
    assert_eq!(app.engine.revision(), 2);
    assert_eq!(
        app.engine.undo_depth(),
        2,
        "release commits one transaction"
    );
    assert!(app.active_interactive_edit().is_none());
    assert!(app.color_picker.is_open());
    let committed = border_color(&app, &clip_id).ok_or("committed clip")?;
    let expected = committed_hsva.to_rgba();
    assert!((committed.r - expected.r).abs() < 1e-4);
    assert!((committed.g - expected.g).abs() < 1e-4);
    Ok(())
}

#[test]
fn color_picker_hue_drag_escape_cancels_and_close_dismisses()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#ff0000");
    open_picker(&mut app, target);
    let base_hsva = picker_hsva(&app).ok_or("open picker")?;
    let revision = app.engine.revision();
    let undo_depth = app.engine.undo_depth();
    let size = Size::new(200.0, 12.0);
    let widget = area_widget(&app, DragArea::Hue, base_hsva, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let press = Point::new(bounds.x + 40.0, bounds.y + bounds.height * 0.5);
    let _ = harness.press(mouse::Cursor::Available(press));
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    assert!(app.active_interactive_edit().is_some());
    assert_eq!(app.engine.revision(), revision);
    let (messages, captured) = harness.send(
        &key_event(Key::Named(Named::Escape), Modifiers::NONE),
        mouse::Cursor::Unavailable,
    );
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::AreaCancel)]
    );
    apply_messages(&mut app, &messages);
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision, "escape must not commit");
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert!(app.color_picker.is_open());
    let after_cancel = picker_hsva(&app).ok_or("picker after cancel")?;
    assert!((after_cancel.h - base_hsva.h).abs() < 1e-3);

    let preview = Hsva {
        h: (base_hsva.h + 40.0).rem_euclid(360.0),
        ..base_hsva
    };
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::AreaPreview {
        area: DragArea::Hue,
        hsva: preview,
    }));
    assert!(app.active_interactive_edit().is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(
        app.color_picker.is_open(),
        "first escape cancels the active drag"
    );
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision);
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.color_picker.is_open());
    Ok(())
}

#[test]
fn hue_wheel_captures_and_coalesces_undo() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#ff000080");
    assert_eq!(app.engine.undo_depth(), 1);
    open_picker(&mut app, target);
    let base = picker_hsva(&app).ok_or("open picker")?;
    let size = Size::new(200.0, 12.0);
    let widget = area_widget(&app, DragArea::Hue, base, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let cursor = Point::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    );
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let (messages, captured) = harness.send(&wheel, mouse::Cursor::Available(cursor));
    assert!(
        captured,
        "hue wheel must capture scroll instead of scrolling inspector"
    );
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::AreaWheel {
            area: DragArea::Hue,
            forward: false,
            shift: false,
        })]
    );
    apply_messages(&mut app, &messages);
    let after_one = picker_hsva(&app).ok_or("after first wheel")?;
    assert!((after_one.h - base.h - 5.0).abs() < 1e-3);
    let (messages, captured) = harness.send(&wheel, mouse::Cursor::Available(cursor));
    assert!(captured && messages.len() == 1);
    apply_messages(&mut app, &messages);
    let after_two = picker_hsva(&app).ok_or("after second wheel")?;
    assert!((after_two.h - base.h - 10.0).abs() < 1e-3);
    assert_eq!(
        app.engine.undo_depth(),
        2,
        "wheel series must coalesce into one Undo step"
    );
    Ok(())
}

#[test]
fn alpha_wheel_with_shift_adjusts_alpha() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#ff000080");
    open_picker(&mut app, target);
    let base = picker_hsva(&app).ok_or("open picker")?;
    let alpha_base = Hsva { a: 0.5, ..base };
    let size = Size::new(200.0, 12.0);
    let widget = area_widget(&app, DragArea::Alpha, alpha_base, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let _ = harness.send(
        &iced::Event::Keyboard(Keyboard::ModifiersChanged(Modifiers::SHIFT)),
        mouse::Cursor::Unavailable,
    );
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let cursor = Point::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    );
    let (messages, captured) = harness.send(&wheel, mouse::Cursor::Available(cursor));
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::AreaWheel {
            area: DragArea::Alpha,
            forward: false,
            shift: true,
        })]
    );
    let alpha_before = base.a;
    apply_messages(&mut app, &messages);
    let alpha_after = picker_hsva(&app).ok_or("after alpha wheel")?.a;
    assert!((alpha_after - alpha_before - 0.01).abs() < 1e-3);
    Ok(())
}

#[test]
fn split_swatch_reverts_original_and_right_click_is_ignored()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id.clone());
    set_border_hex(&mut app, &target, "#ff0000");
    open_picker(&mut app, target);
    let original = Rgba::new(1.0, 0.0, 0.0, 1.0);
    let current = Rgba::new(0.0, 0.0, 1.0, 1.0);
    let size = Size::new(40.0, 22.0);
    let widget = split_widget(&app, original, current, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let left = Point::new(bounds.x + 5.0, bounds.y + bounds.height * 0.5);
    let (messages, captured) = harness.press(mouse::Cursor::Available(left));
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::RevertOriginal)]
    );
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::PickPreset(
        DesignRgba::new(0.0, 0.0, 1.0, 1.0),
    )));
    assert_eq!(app.engine.undo_depth(), 2);
    let border = border_color(&app, &clip_id).ok_or("border clip")?;
    assert!(border.b > 0.99 && border.r < 0.01);
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::RevertOriginal));
    let border = border_color(&app, &clip_id).ok_or("reverted clip")?;
    assert!(border.r > 0.99 && border.b < 0.01);
    assert_eq!(app.engine.undo_depth(), 3);
    let right = Point::new(
        bounds.x + bounds.width - 5.0,
        bounds.y + bounds.height * 0.5,
    );
    let (messages, captured) = harness.press(mouse::Cursor::Available(right));
    assert!(captured && messages.is_empty());
    Ok(())
}

#[test]
fn chroma_key_color_ignores_alpha_and_channel_mode_toggles()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::InspectorAddEffect {
        clip_id: clip_id.clone(),
        kind: InspectorEffectKind::ChromaKey,
    });
    let effect_id = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| {
            clip.effects
                .iter()
                .find(|effect| matches!(effect.kind, EffectKind::ChromaKey { .. }))
        })
        .map(|effect| effect.id.clone())
        .ok_or("chroma key effect")?;
    let key_target = ColorPickerTarget::EffectKey {
        clip_id: clip_id.clone(),
        effect_id: effect_id.clone(),
    };
    open_picker(&mut app, key_target.clone());
    assert!(!key_target.show_alpha());
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::PickPreset(
        DesignRgba::new(0.2, 0.4, 0.6, 0.5),
    )));
    let key_color = |app: &App| -> Option<Rgba> {
        let clip = app.snapshot.project().find_clip(&clip_id)?.2;
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id)?;
        match effect.kind {
            EffectKind::ChromaKey { key_color, .. } => Some(key_color),
            _ => None,
        }
    };
    let color = key_color(&app).ok_or("key color")?;
    assert!((color.a - 1.0).abs() < 1e-5);
    assert!((color.r - 0.2).abs() < 1e-3 && (color.b - 0.6).abs() < 1e-3);
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::HexInput(
        "#123456".into(),
    )));
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::HexSubmit));
    let color = key_color(&app).ok_or("hex key color")?;
    assert!((color.r - 0x12 as f32 / 255.0).abs() < 1e-3);
    assert!((color.g - 0x34 as f32 / 255.0).abs() < 1e-3);
    assert!((color.b - 0x56 as f32 / 255.0).abs() < 1e-3);
    assert!((color.a - 1.0).abs() < 1e-5);
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::ToggleChannelMode));
    assert!(matches!(
        app.color_picker.open().map(|picker| picker.channel_mode),
        Some(ChannelMode::Hsv)
    ));
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::Close));
    assert!(!app.color_picker.is_open());
    Ok(())
}

#[test]
fn sv_returning_drag_to_start_commits_without_history() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#804020");
    let revision = app.engine.revision();
    let undo_depth = app.engine.undo_depth();
    open_picker(&mut app, target);
    let start = picker_hsva(&app).ok_or("picker start")?;
    let size = Size::new(200.0, 132.0);
    let widget = area_widget(&app, DragArea::Sv, start, size.width, size.height);
    let mut harness = PickerHarness::new(widget, size)?;
    let bounds = harness.bounds;
    let press = Point::new(
        bounds.x + start.s * bounds.width,
        bounds.y + (1.0 - start.v) * bounds.height,
    );
    let _ = harness.press(mouse::Cursor::Available(press));
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    let moved = Point::new(bounds.x + 30.0, bounds.y + 100.0);
    let _ = harness.move_to(moved);
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    assert!(app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_some());
    let _ = harness.move_to(press);
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    let (messages, _) = harness.release(mouse::Cursor::Unavailable);
    assert!(
        matches!(
            messages.as_slice(),
            [Message::ColorPicker(ColorPickerEvent::AreaCommit { .. })]
        ),
        "releasing after returning to start must emit a commit"
    );
    apply_messages(&mut app, &messages);
    assert!(!app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    Ok(())
}

#[test]
fn channel_returning_drag_to_start_still_commits() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#804020");
    let revision = app.engine.revision();
    let undo_depth = app.engine.undo_depth();
    open_picker(&mut app, target);
    let start = picker_hsva(&app).ok_or("picker start")?;
    let channel_size = Size::new(120.0, 24.0);
    let channel = ChannelId::R;
    let mode = ChannelMode::Rgb;
    let input: Element<'static, Message> = iced::widget::space().into();
    let widget: Element<'static, Message> = Element::new(ChannelField {
        tokens: app.tokens.clone(),
        channel,
        mode,
        hsva: start,
        value: channel.display_value(start, mode),
        editing: false,
        input,
        on_event: Arc::new(Message::ColorPicker),
    });
    let mut harness = PickerHarness::new(widget, channel_size)?;
    let bounds = harness.bounds;
    let press = Point::new(bounds.x + 90.0, bounds.y + 12.0);
    let _ = harness.press(mouse::Cursor::Available(press));
    let moved = Point::new(bounds.x + 40.0, bounds.y + 12.0);
    let _ = harness.move_to(moved);
    let (messages, captured) = harness.redraw();
    assert!(!captured, "ChannelField redraw must not be captured");
    apply_messages(&mut app, &messages);
    assert!(app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_some());
    let _ = harness.move_to(press);
    let (messages, _) = harness.redraw();
    apply_messages(&mut app, &messages);
    let (messages, _) = harness.release(mouse::Cursor::Unavailable);
    assert!(
        matches!(
            messages.as_slice(),
            [Message::ColorPicker(ColorPickerEvent::ChannelCommit {
                gesture: true,
                ..
            })]
        ),
        "releasing a channel drag at its start values must still commit"
    );
    apply_messages(&mut app, &messages);
    assert!(!app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    Ok(())
}

#[test]
fn color_picker_renders_in_builtin_themes_and_closes_on_mutual_exclusion()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    app.viewport_size = Size::new(1100.0, 760.0);
    let clip_id = ClipId::from("clip");
    let text_id = ClipId::from("text");
    let _ = app.update(Message::InspectorAddEffect {
        clip_id: clip_id.clone(),
        kind: InspectorEffectKind::ChromaKey,
    });
    let effect_id = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| {
            clip.effects
                .iter()
                .find(|effect| matches!(effect.kind, EffectKind::ChromaKey { .. }))
        })
        .map(|effect| effect.id.clone())
        .ok_or("chroma key effect")?;
    for theme in [
        "shadcn-zinc",
        "catppuccin-mocha",
        "tokyo-night",
        "gruvbox-dark",
    ] {
        let _ = app.update(Message::SetTheme(theme.to_owned()));
        for target in [
            ColorPickerTarget::Border(clip_id.clone()),
            ColorPickerTarget::Text(text_id.clone()),
            ColorPickerTarget::EffectKey {
                clip_id: clip_id.clone(),
                effect_id: effect_id.clone(),
            },
        ] {
            open_picker(&mut app, target);
            let mut element = app.view();
            let mut tree = Tree::new(&element);
            let _ = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, app.viewport_size),
            );
            assert!(app.color_picker.is_open());
        }
    }
    let _ = app.update(Message::SetInspectorTab(InspectorTab::Color));
    assert!(!app.color_picker.is_open());
    open_picker(&mut app, ColorPickerTarget::Border(clip_id.clone()));
    let _ = app.update(Message::Select(Some(ClipId::from("clip2"))));
    assert!(!app.color_picker.is_open());
    open_picker(&mut app, ColorPickerTarget::Border(clip_id));
    let _ = app.update(Message::Palette(
        crate::modals::command_palette::Event::Toggle,
    ));
    assert!(!app.color_picker.is_open());
    Ok(())
}

#[test]
fn color_picker_idle_redraw_requests_nothing() -> Result<(), Box<dyn std::error::Error>> {
    use iced::widget::shader::Program as ShaderProgram;
    let app = selected_app("clip")?;
    let theme = PickerTheme::from_tokens(&app.tokens);
    let program = AreaProgram::new(
        DragArea::Sv,
        Hsva {
            h: 0.0,
            s: 1.0,
            v: 1.0,
            a: 1.0,
        },
        theme,
        Arc::new(Message::ColorPicker),
    );
    let mut state =
        <AreaProgram<Message, ColorPickerTarget> as ShaderProgram<Message>>::State::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(200.0, 132.0));
    let cursor = mouse::Cursor::Available(Point::new(100.0, 60.0));
    assert!(
        ShaderProgram::update(&program, &mut state, &redraw(), bounds, cursor).is_none(),
        "idle redraw must not schedule frames"
    );
    let _ = ShaderProgram::update(
        &program,
        &mut state,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        cursor,
    );
    let _ = ShaderProgram::update(
        &program,
        &mut state,
        &iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(120.0, 70.0),
        }),
        bounds,
        mouse::Cursor::Unavailable,
    );
    let _ = ShaderProgram::update(&program, &mut state, &redraw(), bounds, cursor);
    let _ = ShaderProgram::update(
        &program,
        &mut state,
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Unavailable,
    );
    assert!(
        ShaderProgram::update(&program, &mut state, &redraw(), bounds, cursor).is_none(),
        "after commit redraw must return to 0 FPS"
    );
    Ok(())
}

#[test]
fn color_picker_blocks_shortcuts_and_escape_cancels_channel_edit()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    open_picker(&mut app, ColorPickerTarget::Border(clip_id.clone()));
    let revision = app.engine.revision();
    let undo_depth = app.engine.undo_depth();
    let _ = app.update(Message::Action(Action::Delete));
    assert!(app.snapshot.project().find_clip(&clip_id).is_some());
    assert!(app.color_picker.is_open());
    assert_eq!(app.engine.revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::ChannelBeginText {
        channel: ChannelId::R,
    }));
    assert_eq!(
        app.color_picker
            .open()
            .and_then(|picker| picker.editing_channel),
        Some(ChannelId::R)
    );
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.color_picker.is_open());
    assert!(
        app.color_picker
            .open()
            .is_some_and(|picker| picker.editing_channel.is_none())
    );
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.color_picker.is_open());
    Ok(())
}
