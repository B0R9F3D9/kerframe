//! Color picker widget, preview, commit and popover integration tests.

use super::*;
use crate::widgets::color_picker::channel::ChannelField;
use crate::widgets::color_picker::primitive::PickerTheme;
use crate::widgets::color_picker::program::{AreaProgram, SwatchProgram};
use crate::widgets::color_picker::{
    ChannelId, ChannelMode, ColorPickerEvent, ColorPickerTarget, DragArea, Hsva,
};
use iced::Length;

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
        original,
        current,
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

#[test]
fn color_picker_sv_drag_previews_commits_and_escape_cancels()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id.clone());
    set_border_hex(&mut app, &target, "#ff0000");
    assert_eq!(app.engine.undo_depth(), 1);
    open_picker(&mut app, target.clone());
    let start = picker_hsva(&app).ok_or("open picker")?;
    assert!(start.h.abs() < 1e-3 && start.s > 0.99 && start.v > 0.99);

    let size = Size::new(200.0, 132.0);
    let mut widget = area_widget(&app, DragArea::Sv, start, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let press = Point::new(bounds.x + bounds.width * 0.5, bounds.y + 1.0);
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
        bounds,
    );
    assert!(captured && messages.is_empty());
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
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
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(crate::preview_control::InteractiveEditKind::InspectorDrag)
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
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(
        captured && messages.is_empty(),
        "CursorMoved must stay local to the widget"
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(matches!(
        messages.as_slice(),
        [Message::ColorPicker(ColorPickerEvent::AreaPreview {
            area: DragArea::Sv,
            ..
        })]
    ));
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(
        picker_hsva(&app)
            .is_some_and(|hsva| (hsva.s - 0.2).abs() < 0.02 && (hsva.v - 0.2).abs() < 0.03)
    );

    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorLeft),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(
        messages.is_empty(),
        "leaving the window must not cancel drag"
    );
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
        bounds,
    );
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
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert_eq!(app.engine.revision(), 2);
    assert_eq!(
        app.engine.undo_depth(),
        2,
        "release commits one transaction"
    );
    assert!(app.active_interactive_edit().is_none());
    assert!(app.color_picker.is_open());
    let committed = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color)
        .ok_or("committed clip")?;
    let expected = committed_hsva.to_rgba();
    assert!((committed.r - expected.r).abs() < 1e-4);
    assert!((committed.g - expected.g).abs() < 1e-4);

    let base_hsva = picker_hsva(&app).ok_or("open picker after commit")?;
    let size = Size::new(200.0, 12.0);
    let mut widget = area_widget(&app, DragArea::Hue, base_hsva, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let press = Point::new(bounds.x + 40.0, bounds.y + bounds.height * 0.5);
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
        bounds,
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(app.active_interactive_edit().is_some());
    assert_eq!(app.engine.revision(), 2);
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &key_event(Key::Named(Named::Escape), Modifiers::NONE),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::AreaCancel)]
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), 2, "escape must not commit");
    assert_eq!(app.engine.undo_depth(), 2);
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
    assert_eq!(app.engine.revision(), 2);
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.color_picker.is_open());
    Ok(())
}

#[test]
fn color_picker_hue_and_alpha_wheels_capture_and_coalesce() -> Result<(), Box<dyn std::error::Error>>
{
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let target = ColorPickerTarget::Border(ClipId::from("clip"));
    set_border_hex(&mut app, &target, "#ff000080");
    assert_eq!(app.engine.undo_depth(), 1);
    open_picker(&mut app, target.clone());
    let base = picker_hsva(&app).ok_or("open picker")?;
    let size = Size::new(200.0, 12.0);
    let mut widget = area_widget(&app, DragArea::Hue, base, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let cursor = Point::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    );
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &wheel,
        mouse::Cursor::Available(cursor),
        bounds,
    );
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
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let after_one = picker_hsva(&app).ok_or("after first wheel")?;
    assert!((after_one.h - base.h - 5.0).abs() < 1e-3);
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &wheel,
        mouse::Cursor::Available(cursor),
        bounds,
    );
    assert!(captured && messages.len() == 1);
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let after_two = picker_hsva(&app).ok_or("after second wheel")?;
    assert!((after_two.h - base.h - 10.0).abs() < 1e-3);
    assert_eq!(
        app.engine.undo_depth(),
        2,
        "wheel series must coalesce into one Undo step"
    );

    let alpha_base = Hsva {
        a: 0.5,
        ..after_two
    };
    let mut alpha_widget = area_widget(&app, DragArea::Alpha, alpha_base, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut alpha_widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let _ = send_event_in(
        &mut alpha_widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Keyboard(Keyboard::ModifiersChanged(Modifiers::SHIFT)),
        mouse::Cursor::Unavailable,
        bounds,
    );
    let (messages, captured) = send_event_in(
        &mut alpha_widget,
        &mut tree,
        &node,
        &renderer,
        &wheel,
        mouse::Cursor::Available(Point::new(
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        )),
        bounds,
    );
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::AreaWheel {
            area: DragArea::Alpha,
            forward: false,
            shift: true,
        })]
    );
    let alpha_before = after_two.a;
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let alpha_after = picker_hsva(&app).ok_or("after alpha wheel")?.a;
    assert!((alpha_after - alpha_before - 0.01).abs() < 1e-3);
    Ok(())
}

#[test]
fn color_picker_split_swatch_reverts_and_key_color_ignores_alpha()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id.clone());
    set_border_hex(&mut app, &target, "#ff0000");
    open_picker(&mut app, target.clone());
    let original = Rgba::new(1.0, 0.0, 0.0, 1.0);
    let current = Rgba::new(0.0, 0.0, 1.0, 1.0);
    let size = Size::new(40.0, 22.0);
    let mut widget = split_widget(&app, original, current, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let left = Point::new(bounds.x + 5.0, bounds.y + bounds.height * 0.5);
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(left),
        bounds,
    );
    assert!(captured);
    assert_eq!(
        messages,
        vec![Message::ColorPicker(ColorPickerEvent::RevertOriginal)]
    );
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::PickPreset(
        Rgba::new(0.0, 0.0, 1.0, 1.0),
    )));
    assert_eq!(app.engine.undo_depth(), 2);
    let border = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color)
        .ok_or("border clip")?;
    assert!(border.b > 0.99 && border.r < 0.01);
    let _ = app.update(Message::ColorPicker(ColorPickerEvent::RevertOriginal));
    let border = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color)
        .ok_or("reverted clip")?;
    assert!(border.r > 0.99 && border.b < 0.01);
    assert_eq!(app.engine.undo_depth(), 3);
    let right = Point::new(
        bounds.x + bounds.width - 5.0,
        bounds.y + bounds.height * 0.5,
    );
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(right),
        bounds,
    );
    assert!(captured && messages.is_empty());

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
        Rgba::new(0.2, 0.4, 0.6, 0.5),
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
    let _ = app.update(Message::Palette(crate::app::command_palette::Event::Toggle));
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
    let mut state = <AreaProgram<Message> as ShaderProgram<Message>>::State::default();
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
fn color_picker_returning_drag_to_start_releases_preview() -> Result<(), Box<dyn std::error::Error>>
{
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let target = ColorPickerTarget::Border(clip_id);
    set_border_hex(&mut app, &target, "#804020");
    let revision = app.engine.revision();
    let undo_depth = app.engine.undo_depth();
    open_picker(&mut app, target);
    let start = picker_hsva(&app).ok_or("picker start")?;

    let size = Size::new(200.0, 132.0);
    let mut widget = area_widget(&app, DragArea::Sv, start, size.width, size.height);
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, size);
    let bounds = Layout::new(&node).bounds();
    let press = Point::new(
        bounds.x + start.s * bounds.width,
        bounds.y + (1.0 - start.v) * bounds.height,
    );
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
        bounds,
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let moved = Point::new(bounds.x + 30.0, bounds.y + 100.0);
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Unavailable,
        bounds,
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_some());
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: press }),
        mouse::Cursor::Unavailable,
        bounds,
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(
        matches!(
            messages.as_slice(),
            [Message::ColorPicker(ColorPickerEvent::AreaCommit { .. })]
        ),
        "releasing after returning to start must emit a commit"
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(!app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);

    let channel_size = Size::new(120.0, 24.0);
    let channel = ChannelId::R;
    let mode = ChannelMode::Rgb;
    let input: Element<'static, Message> = iced::widget::space().into();
    let mut widget: Element<'static, Message> = Element::new(ChannelField {
        tokens: app.tokens.clone(),
        channel,
        mode,
        hsva: start,
        value: channel.display_value(start, mode),
        editing: false,
        input,
        on_event: Arc::new(Message::ColorPicker),
    });
    let mut tree = Tree::empty();
    let node = mount_in(&mut widget, &mut tree, &renderer, channel_size);
    let bounds = Layout::new(&node).bounds();
    let press = Point::new(bounds.x + 90.0, bounds.y + 12.0);
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
        bounds,
    );
    let moved = Point::new(bounds.x + 40.0, bounds.y + 12.0);
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Unavailable,
        bounds,
    );
    let (messages, captured) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    assert!(!captured, "ChannelField redraw must not be captured");
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_some());
    let _ = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: press }),
        mouse::Cursor::Unavailable,
        bounds,
    );
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &redraw(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for message in &messages {
        let _ = app.update(message.clone());
    }
    let (messages, _) = send_event_in(
        &mut widget,
        &mut tree,
        &node,
        &renderer,
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
        bounds,
    );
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
    for message in &messages {
        let _ = app.update(message.clone());
    }
    assert!(!app.color_picker.is_dragging());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.engine.revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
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
