//! Inspector widget, tab and live-preview tests.

mod color_picker;

use std::sync::Arc;

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::Tree;
use iced::advanced::{Shell, clipboard};
use iced::keyboard::{
    Event as Keyboard, Key, Location, Modifiers,
    key::{Code, Named, Physical},
};
use iced::widget::text_input;
use iced::{Element, Point, Rectangle, Size, mouse};
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioEffect, AudioStreamInfo,
    CanvasSettings, Clip, ClipId, ColorMatrix, ColorPrimaries, ColorRange, EffectKind, EffectParam,
    PixelFormat, Project, Rational, Rgba, TextClipData, Track, TrackId, TrackKind,
    TransferFunction,
};

use crate::app::App;
use crate::app::tests::{
    ensure_test_fonts, test_app_with_project, test_redraw_instant, test_renderer,
};
use crate::commands::Action;
use crate::panes::inspector::format_field_value;
use crate::panes::inspector::scrub::ScrubField;
use crate::panes::inspector::{
    AudioEffectKind, AudioEffectTarget, HexColorTarget, InspectorEffectKind, InspectorField,
};
use crate::protocol::Message;
use crate::protocol::ui_layout::InspectorTab;

const SIZE: Size = Size::new(180.0, 28.0);

fn media_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let video = Asset::new(
        AssetId::from("video"),
        AssetKind::Video,
        "clip.mp4",
        "/media/clip.mp4",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(30, 1)),
            has_alpha: false,
            video_codec: Some("h264".to_owned()),
            pixel_format: PixelFormat::Nv12,
            color: kerframe_core::ColorMetadata {
                chroma_location: Default::default(),
                primaries: ColorPrimaries::Bt709,
                transfer: TransferFunction::Bt709,
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Limited,
                bit_depth: 8,
            },
            is_vfr: false,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: Some("eng".to_owned()),
            }],
            rotation_deg: 0,
            sar: Rational::new(1, 1),
        },
    );
    let audio = Asset::new(
        AssetId::from("audio"),
        AssetKind::Audio,
        "sound.wav",
        "/media/sound.wav",
        AssetMetadata {
            duration_us: 10_000_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    );
    for mut asset in [video, audio] {
        asset.status = AssetStatus::Online;
        project.insert_asset(asset);
    }
    let mut v1 = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    v1.push_clip(Clip::new_media(
        ClipId::from("clip"),
        AssetId::from("video"),
        0,
        0,
        4_000_000,
    ));
    project.push_track(v1);
    let mut v2 = Track::new(TrackId::from("v2"), TrackKind::Video, "V2");
    v2.push_clip(Clip::new_media(
        ClipId::from("clip2"),
        AssetId::from("video"),
        0,
        0,
        2_000_000,
    ));
    project.push_track(v2);
    let mut a1 = Track::new(TrackId::from("a1"), TrackKind::Audio, "A1");
    a1.push_clip(Clip::new_media(
        ClipId::from("audio-clip"),
        AssetId::from("audio"),
        0,
        0,
        4_000_000,
    ));
    project.push_track(a1);
    let a2 = Track::new(TrackId::from("a2"), TrackKind::Audio, "A2");
    project.push_track(a2);
    let mut t1 = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    t1.push_clip(Clip::new_text(
        ClipId::from("text"),
        TextClipData::plain("Hello"),
        0,
        2_000_000,
    ));
    project.push_track(t1);
    project
}

fn selected_app(clip: &str) -> Result<App, Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(media_project())?;
    app.show_welcome = false;
    let id = ClipId::from(clip);
    app.selected_clips.insert(id.clone());
    app.selection_anchor = Some(id);
    Ok(app)
}

fn scrub_element(
    app: &App,
    field: &InspectorField,
    value: f32,
    editing: bool,
) -> Element<'static, Message> {
    let field = field.clone();
    let key = field.key();
    let draft = app
        .inspector
        .draft(&key)
        .map(str::to_owned)
        .unwrap_or_else(|| format_field_value(&field, value));
    let input_field = field.clone();
    let submit_field = field.clone();
    let tokens = app.tokens.clone();
    let input: Element<'static, Message> = text_input("", &draft)
        .id(crate::panes::inspector::field_input_id(&field))
        .on_input(move |text| Message::InspectorText {
            field: input_field.clone(),
            text,
        })
        .on_submit(Message::InspectorSubmitText(submit_field))
        .style(move |_, status| {
            kerframe_design::style::input_numeric(
                &tokens,
                matches!(status, text_input::Status::Focused { .. }),
            )
        })
        .into();
    Element::new(ScrubField {
        tokens: app.tokens.clone(),
        field: field.clone(),
        value,
        suffix: field.suffix(),
        step_per_pixel: field.drag_step(),
        editing,
        snapshot: Arc::clone(&app.snapshot),
        controller: Arc::clone(&app.preview_controller),
        input,
    })
}

fn mount(
    widget: &mut Element<'static, Message>,
    tree: &mut Tree,
    renderer: &iced::Renderer,
) -> layout::Node {
    tree.diff(widget.as_widget());
    widget
        .as_widget_mut()
        .layout(tree, renderer, &layout::Limits::new(Size::ZERO, SIZE))
}

fn send_event(
    widget: &mut Element<'static, Message>,
    tree: &mut Tree,
    node: &layout::Node,
    renderer: &iced::Renderer,
    event: &iced::Event,
    cursor: mouse::Cursor,
) -> (Vec<Message>, bool) {
    send_event_in(
        widget,
        tree,
        node,
        renderer,
        event,
        cursor,
        Rectangle::new(Point::ORIGIN, SIZE),
    )
}

fn mount_in<'a>(
    widget: &mut Element<'a, Message>,
    tree: &mut Tree,
    renderer: &iced::Renderer,
    size: Size,
) -> layout::Node {
    tree.diff(widget.as_widget());
    widget
        .as_widget_mut()
        .layout(tree, renderer, &layout::Limits::new(Size::ZERO, size))
}

fn send_event_in<'a>(
    widget: &mut Element<'a, Message>,
    tree: &mut Tree,
    node: &layout::Node,
    renderer: &iced::Renderer,
    event: &iced::Event,
    cursor: mouse::Cursor,
    viewport: Rectangle,
) -> (Vec<Message>, bool) {
    let mut messages = Vec::new();
    let captured = {
        let mut shell = Shell::new(&mut messages);
        widget.as_widget_mut().update(
            tree,
            event,
            Layout::new(node),
            cursor,
            renderer,
            &mut clipboard::Null,
            &mut shell,
            &viewport,
        );
        shell.is_event_captured()
    };
    (messages, captured)
}

fn key_event(key: Key, modifiers: Modifiers) -> iced::Event {
    iced::Event::Keyboard(Keyboard::KeyPressed {
        modified_key: key.clone(),
        key,
        physical_key: Physical::Code(Code::Escape),
        location: Location::Standard,
        modifiers,
        text: None,
        repeat: false,
    })
}

fn redraw() -> iced::Event {
    iced::Event::Window(iced::window::Event::RedrawRequested(test_redraw_instant()))
}

fn apply_messages(app: &mut App, messages: &[Message]) {
    for message in messages {
        let _ = app.update(message.clone());
    }
}

struct ScrubHarness {
    app: App,
    renderer: iced::Renderer,
    widget: Element<'static, Message>,
    tree: Tree,
    node: layout::Node,
}

impl ScrubHarness {
    fn new(
        app: App,
        field: &InspectorField,
        editing: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        ensure_test_fonts();
        let renderer = test_renderer()?;
        let value = field.read(app.snapshot.project()).ok_or("field value")?;
        let mut widget = scrub_element(&app, field, value, editing);
        let mut tree = Tree::new(&widget);
        let node = mount(&mut widget, &mut tree, &renderer);
        Ok(Self {
            app,
            renderer,
            widget,
            tree,
            node,
        })
    }

    fn send(&mut self, event: &iced::Event, cursor: mouse::Cursor) -> (Vec<Message>, bool) {
        send_event(
            &mut self.widget,
            &mut self.tree,
            &self.node,
            &self.renderer,
            event,
            cursor,
        )
    }

    fn redraw(&mut self) -> (Vec<Message>, bool) {
        self.send(&redraw(), mouse::Cursor::Unavailable)
    }

    fn apply(&mut self, messages: &[Message]) {
        apply_messages(&mut self.app, messages);
    }
}

#[test]
fn scrub_drag_previews_locally_and_commits_once() -> Result<(), Box<dyn std::error::Error>> {
    let app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let field = InspectorField::Scale(clip_id.clone());
    let mut harness = ScrubHarness::new(app, &field, false)?;
    let press = Point::new(30.0, 14.0);
    let (messages, captured) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
    );
    assert!(captured && messages.is_empty());

    let moved = Point::new(280.0, 14.0);
    let (messages, captured) = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Unavailable,
    );
    assert!(
        captured && messages.is_empty(),
        "MouseMove must not publish"
    );
    let (messages, _) = harness.redraw();
    assert!(messages.is_empty(), "Redraw must not publish");
    assert_eq!(
        harness.app.active_interactive_edit().map(|edit| edit.kind),
        Some(kerframe_session::playback::preview_control::InteractiveEditKind::InspectorDrag)
    );
    assert_eq!(
        harness.app.engine.revision(),
        0,
        "drag must not touch the engine"
    );
    assert_eq!(harness.app.engine.undo_depth(), 0);
    let request = harness.app.preview_controller.current_request();
    let preview_scale = request
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| match clip.transform.scale {
            Animated::Static(value) => Some(value),
            Animated::Keyframed(_) => None,
        });
    assert!(
        preview_scale.is_some_and(|value| value > 1.0),
        "preview request carries transient scale: {preview_scale:?}"
    );

    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorLeft),
        mouse::Cursor::Unavailable,
    );
    let (messages, captured) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Unavailable,
    );
    assert!(captured);
    assert_eq!(messages.len(), 1);
    assert!(matches!(
        messages[0],
        Message::InspectorCommit { gesture: true, .. }
    ));
    harness.apply(&messages);
    assert_eq!(harness.app.engine.revision(), 1);
    assert_eq!(harness.app.engine.undo_depth(), 1);
    assert!(harness.app.active_interactive_edit().is_none());
    Ok(())
}

#[test]
fn scrub_escape_cancels_drag_without_transaction() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::Scale(clip_id.clone()),
        value: 150.0,
        gesture: true,
    });
    let opacity = InspectorField::Opacity(clip_id.clone());
    let mut harness = ScrubHarness::new(app, &opacity, false)?;
    let press = Point::new(80.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
    );
    let moved = Point::new(40.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Available(moved),
    );
    let _ = harness.send(&redraw(), mouse::Cursor::Available(moved));
    assert!(harness.app.active_interactive_edit().is_some());
    let (messages, captured) = harness.send(
        &key_event(Key::Named(Named::Escape), Modifiers::NONE),
        mouse::Cursor::Unavailable,
    );
    assert!(captured && messages.is_empty());
    assert!(harness.app.active_interactive_edit().is_none());
    assert_eq!(harness.app.engine.revision(), 1, "escape must not commit");
    let opacity_value =
        harness
            .app
            .snapshot
            .project()
            .find_clip(&clip_id)
            .and_then(|(_, _, clip)| match clip.transform.opacity {
                Animated::Static(value) => Some(value),
                Animated::Keyframed(_) => None,
            });
    assert_eq!(opacity_value, Some(1.0));
    let request = harness.app.preview_controller.current_request();
    assert_eq!(request.snapshot.revision(), 1);
    Ok(())
}

#[test]
fn scrub_live_audio_clip_volume_override_clears_after_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let app = selected_app("audio-clip")?;
    let clip_id = ClipId::from("audio-clip");
    let field = InspectorField::AudioVolume(clip_id.clone());
    let mut harness = ScrubHarness::new(app, &field, false)?;
    let press = Point::new(20.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
    );
    let moved = Point::new(100.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Available(moved),
    );
    let _ = harness.send(&redraw(), mouse::Cursor::Available(moved));
    let revision = harness.app.snapshot.revision();
    assert!(
        harness
            .app
            .transport
            .live_audio_override()
            .clip_volume(&clip_id, revision)
            .is_some_and(|volume| volume > 1.0),
        "live clip volume must be published without a transaction"
    );
    assert_eq!(harness.app.engine.revision(), 0);
    let (messages, _) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(moved),
    );
    harness.apply(&messages);
    assert_eq!(harness.app.engine.revision(), 1);
    assert!(
        harness
            .app
            .transport
            .live_audio_override()
            .clip_volume(&clip_id, revision)
            .is_none(),
        "commit clears the live override"
    );
    let volume = harness
        .app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.audio.volume.sample(0));
    assert!(volume.is_some_and(|value| value > 1.0));
    Ok(())
}

#[test]
fn scrub_live_audio_track_gain_override_clears_after_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let app = selected_app("audio-clip")?;
    let track_id = TrackId::from("a1");
    let field = InspectorField::TrackGain(track_id.clone());
    let mut harness = ScrubHarness::new(app, &field, false)?;
    let press = Point::new(20.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(press),
    );
    let moved = Point::new(80.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::CursorMoved { position: moved }),
        mouse::Cursor::Available(moved),
    );
    let _ = harness.send(&redraw(), mouse::Cursor::Available(moved));
    let revision = harness.app.snapshot.revision();
    assert!(
        harness
            .app
            .transport
            .live_audio_override()
            .track_gain_db(&track_id, revision)
            .is_some_and(|gain| gain > 0.0)
    );
    let (messages, _) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(moved),
    );
    harness.apply(&messages);
    assert_eq!(harness.app.engine.revision(), 1);
    assert!(
        harness
            .app
            .transport
            .live_audio_override()
            .track_gain_db(&track_id, revision)
            .is_none()
    );
    let gain = harness
        .app
        .snapshot
        .project()
        .find_track(&track_id)
        .map(|(_, track)| track.gain_db);
    assert!(gain.is_some_and(|gain| gain > 0.0));
    Ok(())
}

#[test]
fn scrub_click_opens_text_entry_and_submits() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = media_project();
    if let Some(clip) = project.track_mut(0).and_then(|track| track.clip_mut(0)) {
        clip.transform.opacity = Animated::Static(0.8);
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    app.selected_clips.insert(ClipId::from("clip"));
    app.selection_anchor = Some(ClipId::from("clip"));
    let clip_id = ClipId::from("clip");
    let field = InspectorField::Opacity(clip_id.clone());
    let value = field.read(app.snapshot.project()).ok_or("opacity")?;
    assert!((value - 80.0).abs() < 0.01);
    let mut harness = ScrubHarness::new(app, &field, false)?;
    let click = Point::new(30.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(click),
    );
    let (messages, _) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(click),
    );
    assert!(matches!(
        messages.as_slice(),
        [Message::InspectorBeginText(InspectorField::Opacity(_))]
    ));
    harness.apply(&messages);
    let key = field.key();
    assert!(harness.app.inspector.is_editing(&key));
    let _ = harness.app.update(Message::InspectorText {
        field: field.clone(),
        text: "42.5".to_owned(),
    });
    let _ = harness.app.update(Message::InspectorSubmitText(field));
    assert!(!harness.app.inspector.is_editing(&key));
    assert_eq!(harness.app.engine.revision(), 1);
    let opacity = harness
        .app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| match clip.transform.opacity {
            Animated::Static(value) => Some(value),
            Animated::Keyframed(_) => None,
        });
    assert_eq!(opacity, Some(0.425));
    let _ = harness.app.update(Message::Undo);
    assert_eq!(
        harness
            .app
            .snapshot
            .project()
            .find_clip(&clip_id)
            .map(|(_, _, clip)| clip.transform.opacity.sample(0)),
        Some(0.8)
    );
    Ok(())
}

#[test]
fn scrub_text_entry_rejects_invalid_and_double_click_resets()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = media_project();
    if let Some(clip) = project.track_mut(0).and_then(|track| track.clip_mut(0)) {
        clip.transform.opacity = Animated::Static(0.8);
    }
    let mut app = test_app_with_project(project)?;
    app.show_welcome = false;
    app.selected_clips.insert(ClipId::from("clip"));
    app.selection_anchor = Some(ClipId::from("clip"));
    let clip_id = ClipId::from("clip");
    let field = InspectorField::Opacity(clip_id);
    let revision = app.engine.revision();
    let _ = app.update(Message::InspectorBeginText(field.clone()));
    let _ = app.update(Message::InspectorText {
        field: field.clone(),
        text: "not-a-number".to_owned(),
    });
    let _ = app.update(Message::InspectorSubmitText(field.clone()));
    assert!(app.action_error().is_some());
    assert_eq!(app.engine.revision(), revision);

    let mut harness = ScrubHarness::new(app, &field, false)?;
    let click = Point::new(30.0, 14.0);
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(click),
    );
    let _ = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        mouse::Cursor::Available(click),
    );
    let (messages, captured) = harness.send(
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse::Cursor::Available(click),
    );
    assert!(captured);
    assert!(messages.iter().any(|message| matches!(
        message,
        Message::InspectorCommit {
            value,
            gesture: false,
            ..
        } if (*value - 100.0).abs() < 0.01
    )));
    Ok(())
}

#[test]
fn inspector_color_grade_edits_coalesce_reset_and_undo() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::InspectorAddColorGrade(clip_id.clone()));
    assert!(
        app.snapshot
            .project()
            .find_clip(&clip_id)
            .is_some_and(|(_, _, clip)| clip
                .effects
                .iter()
                .any(|effect| matches!(effect.kind, EffectKind::ColorGrade { .. })))
    );
    let effect_id = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| clip.effects.first())
        .map(|effect| effect.id.clone())
        .ok_or("color grade")?;
    let exposure = InspectorField::EffectParam {
        clip_id: clip_id.clone(),
        effect_id: effect_id.clone(),
        param: EffectParam::Exposure,
    };
    for value in [1.0, 2.0] {
        let _ = app.update(Message::InspectorCommit {
            field: exposure.clone(),
            value,
            gesture: false,
        });
    }
    assert_eq!(
        app.engine.undo_depth(),
        2,
        "add + coalesced exposure series"
    );
    let _ = app.update(Message::InspectorColorReset {
        clip_id: clip_id.clone(),
        effect_id: effect_id.clone(),
    });
    let exposure_value = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| {
            clip.effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .and_then(|effect| effect.kind.param(EffectParam::Exposure).ok())
                .map(|value| value.sample(0))
        });
    assert_eq!(exposure_value, Some(0.0));
    let _ = app.update(Message::Undo);
    let _ = app.update(Message::Undo);
    let _ = app.update(Message::Undo);
    assert!(
        app.snapshot
            .project()
            .find_clip(&clip_id)
            .is_some_and(|(_, _, clip)| clip.effects.is_empty())
    );
    Ok(())
}

#[test]
fn inspector_scale_gesture_commit_undo_and_multiselect_primary()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::Scale(clip_id.clone()),
        value: 150.0,
        gesture: true,
    });
    let scale = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.transform.scale.sample(0));
    assert_eq!(scale, Some(1.5));
    let _ = app.update(Message::Undo);
    assert_eq!(
        app.snapshot
            .project()
            .find_clip(&clip_id)
            .map(|(_, _, clip)| clip.transform.scale.sample(0)),
        Some(1.0)
    );

    app.selected_clips.insert(ClipId::from("clip2"));
    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::Scale(clip_id.clone()),
        value: 200.0,
        gesture: true,
    });
    let scales = [
        app.snapshot
            .project()
            .find_clip(&clip_id)
            .map(|(_, _, clip)| clip.transform.scale.sample(0)),
        app.snapshot
            .project()
            .find_clip(&ClipId::from("clip2"))
            .map(|(_, _, clip)| clip.transform.scale.sample(0)),
    ];
    assert_eq!(scales, [Some(2.0), Some(1.0)]);
    Ok(())
}

#[test]
fn inspector_drop_shadow_reset_and_remove_effect() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    let _ = app.update(Message::InspectorAddEffect {
        clip_id: clip_id.clone(),
        kind: InspectorEffectKind::DropShadow,
    });
    let shadow_id = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| clip.effects.first())
        .map(|effect| effect.id.clone())
        .ok_or("drop shadow")?;
    let offset = InspectorField::EffectParam {
        clip_id: clip_id.clone(),
        effect_id: shadow_id.clone(),
        param: EffectParam::OffsetX,
    };
    let _ = app.update(Message::InspectorCommit {
        field: offset,
        value: 10.0,
        gesture: false,
    });
    let _ = app.update(Message::InspectorResetEffect {
        clip_id: clip_id.clone(),
        effect_id: shadow_id.clone(),
    });
    let offset = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .and_then(|(_, _, clip)| {
            clip.effects
                .iter()
                .find(|effect| effect.id == shadow_id)
                .and_then(|effect| effect.kind.param(EffectParam::OffsetX).ok())
                .map(|value| value.sample(0))
        });
    assert_eq!(offset, Some(4.0));
    let _ = app.update(Message::InspectorRemoveEffect {
        clip_id: clip_id.clone(),
        effect_id: shadow_id,
    });
    assert!(
        app.snapshot
            .project()
            .find_clip(&clip_id)
            .is_some_and(|(_, _, clip)| clip.effects.is_empty())
    );
    Ok(())
}

#[test]
fn inspector_audio_effects_ducking_and_master_bus() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("audio-clip")?;
    let a1 = TrackId::from("a1");
    let a2 = TrackId::from("a2");
    let _ = app.update(Message::InspectorAddAudioEffect {
        target: AudioEffectTarget::Track(a1.clone()),
        kind: AudioEffectKind::Compressor,
    });
    let threshold = InspectorField::AudioEffectParam {
        target: AudioEffectTarget::Track(a1.clone()),
        index: 0,
        param: 0,
    };
    let _ = app.update(Message::InspectorCommit {
        field: threshold,
        value: -30.0,
        gesture: false,
    });
    let threshold = app
        .snapshot
        .project()
        .find_track(&a1)
        .and_then(|(_, track)| match track.audio_effects.first() {
            Some(AudioEffect::Compressor { threshold_db, .. }) => Some(*threshold_db),
            _ => None,
        });
    assert_eq!(threshold, Some(-30.0));

    let _ = app.update(Message::InspectorDucking {
        track_id: a1.clone(),
        source_track_id: Some(a2.clone()),
    });
    assert!(
        app.snapshot
            .project()
            .find_track(&a1)
            .is_some_and(|(_, track)| track.ducking.is_some())
    );
    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::DuckingThreshold(a1.clone()),
        value: -30.0,
        gesture: false,
    });
    assert_eq!(
        app.snapshot
            .project()
            .find_track(&a1)
            .and_then(|(_, track)| track.ducking.as_ref().map(|ducking| ducking.threshold_db)),
        Some(-30.0)
    );
    let revision = app.engine.revision();
    let _ = app.update(Message::InspectorDucking {
        track_id: a2,
        source_track_id: Some(a1.clone()),
    });
    assert_eq!(
        app.engine.revision(),
        revision,
        "cyclic ducking is rejected"
    );
    let _ = app.update(Message::InspectorDucking {
        track_id: a1.clone(),
        source_track_id: Some(a1),
    });
    assert_eq!(app.engine.revision(), revision, "self ducking is rejected");

    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::AudioMasterGain,
        value: -3.0,
        gesture: false,
    });
    assert_eq!(app.snapshot.project().audio_master.gain_db, -3.0);
    let _ = app.update(Message::InspectorTruePeakEnabled(true));
    assert_eq!(
        app.snapshot.project().audio_master.true_peak_dbtp,
        Some(-1.0)
    );
    let _ = app.update(Message::InspectorCommit {
        field: InspectorField::AudioMasterTruePeak,
        value: -2.0,
        gesture: false,
    });
    assert_eq!(
        app.snapshot.project().audio_master.true_peak_dbtp,
        Some(-2.0)
    );
    Ok(())
}

#[test]
fn inspector_text_and_hex_border_edits() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = selected_app("clip")?;
    let clip_id = ClipId::from("clip");
    app.selected_clips = std::collections::BTreeSet::from([ClipId::from("text")]);
    app.selection_anchor = Some(ClipId::from("text"));
    let _ = app.update(Message::InspectorTextContentInput {
        clip_id: ClipId::from("text"),
        text: "Updated".to_owned(),
    });
    let _ = app.update(Message::InspectorTextContentSubmit(ClipId::from("text")));
    assert_eq!(
        app.snapshot
            .project()
            .find_clip(&ClipId::from("text"))
            .and_then(|(_, _, clip)| clip.text().map(|data| data.text.as_str())),
        Some("Updated")
    );
    let _ = app.update(Message::InspectorHexInput {
        target: HexColorTarget::Border(clip_id.clone()),
        text: "#ff000080".to_owned(),
    });
    let _ = app.update(Message::InspectorHexSubmit(HexColorTarget::Border(
        clip_id.clone(),
    )));
    let border = app
        .snapshot
        .project()
        .find_clip(&clip_id)
        .map(|(_, _, clip)| clip.layer_params.border_color);
    assert!(border.is_some_and(|color| color.r > 0.99 && color.a > 0.49 && color.a < 0.51));
    Ok(())
}

#[test]
fn inspector_tabs_render_for_selected_and_empty_selection() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = selected_app("clip")?;
    for tab in [
        InspectorTab::Video,
        InspectorTab::Color,
        InspectorTab::Audio,
        InspectorTab::Effects,
        InspectorTab::FileInfo,
    ] {
        let _ = app.update(Message::SetInspectorTab(tab));
        let _ = app.view();
    }
    app.selected_clips.clear();
    app.selection_anchor = None;
    for tab in [
        InspectorTab::Video,
        InspectorTab::Color,
        InspectorTab::Audio,
        InspectorTab::Effects,
        InspectorTab::FileInfo,
    ] {
        let _ = app.update(Message::SetInspectorTab(tab));
        let _ = app.view();
    }
    Ok(())
}

#[test]
fn inspector_reset_slot_does_not_shift_layout() -> Result<(), Box<dyn std::error::Error>> {
    struct LayoutProbe {
        target: iced::widget::Id,
        control: Option<Rectangle>,
        label: Option<Rectangle>,
    }
    impl iced::advanced::widget::Operation for LayoutProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }
        fn focusable(
            &mut self,
            id: Option<&iced::widget::Id>,
            bounds: Rectangle,
            _state: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id == Some(&self.target) {
                self.control = Some(bounds);
            }
        }
        fn text(&mut self, _id: Option<&iced::widget::Id>, bounds: Rectangle, text: &str) {
            if text == "Opacity" {
                self.label = Some(bounds);
            }
        }
    }

    ensure_test_fonts();
    let renderer = test_renderer()?;
    let measure = |opacity: f32| -> Result<(Rectangle, Rectangle), Box<dyn std::error::Error>> {
        let mut project = media_project();
        if let Some(clip) = project.track_mut(0).and_then(|track| track.clip_mut(0)) {
            clip.transform.opacity = Animated::Static(opacity);
        }
        let mut app = test_app_with_project(project)?;
        app.show_welcome = false;
        app.selected_clips.insert(ClipId::from("clip"));
        app.selection_anchor = Some(ClipId::from("clip"));
        app.viewport_size = Size::new(1100.0, 760.0);
        let _ = app.update(Message::SetInspectorTab(InspectorTab::Video));
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, Size::new(1100.0, 760.0)),
        );
        let mut probe = LayoutProbe {
            target: crate::panes::inspector::field_input_id(&InspectorField::Opacity(
                ClipId::from("clip"),
            )),
            control: None,
            label: None,
        };
        element
            .as_widget_mut()
            .operate(&mut tree, Layout::new(&node), &renderer, &mut probe);
        Ok((probe.label.ok_or("label")?, probe.control.ok_or("control")?))
    };
    let clean = measure(1.0)?;
    let modified = measure(0.8)?;
    assert_eq!(clean, modified, "reset slot must reserve fixed width");
    Ok(())
}

#[test]
fn file_info_handles_missing_media_and_themes_without_io() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = selected_app("clip")?;
    let asset_id = AssetId::from("video");
    if let Some(asset) = app.snapshot.project().find_asset(&asset_id) {
        let mut missing = asset.clone();
        missing.status = AssetStatus::MissingMedia;
        let mut project = app.snapshot.project().clone();
        project.insert_asset(missing);
        let mut lut = Asset::new(
            AssetId::from("lut"),
            AssetKind::Lut,
            "missing.cube",
            "/media/missing.cube",
            AssetMetadata::default(),
        );
        lut.status = AssetStatus::MissingMedia;
        project.insert_asset(lut);
        let clip_id = ClipId::from("clip");
        let effect_id = app.engine.fresh_effect_id("color_grade");
        if let Some(clip) = project.track_mut(0).and_then(|track| track.clip_mut(0)) {
            clip.effects.push(kerframe_core::Effect {
                id: effect_id,
                kind: EffectKind::ColorGrade {
                    exposure: Animated::Static(0.0),
                    contrast: Animated::Static(1.0),
                    saturation: Animated::Static(1.0),
                    temperature: Animated::Static(0.0),
                    tint: Animated::Static(0.0),
                    lift: Animated::Static([0.0; 3]),
                    gamma: Animated::Static([1.0; 3]),
                    gain: Animated::Static([1.0; 3]),
                    lut_asset_id: Some(AssetId::from("lut")),
                },
                enabled: true,
                mask: None,
            });
        }
        let snapshot = Arc::new(kerframe_core::ProjectSnapshot::new(
            app.snapshot.revision(),
            project,
        ));
        app.snapshot = snapshot;
        app.selected_clips.insert(clip_id);
    }
    let _ = app.update(Message::SetInspectorTab(InspectorTab::Color));
    let _ = app.view();
    let _ = app.update(Message::SetInspectorTab(InspectorTab::FileInfo));
    for theme in [
        "shadcn-zinc",
        "catppuccin-mocha",
        "tokyo-night",
        "gruvbox-dark",
    ] {
        let _ = app.update(Message::SetTheme(theme.to_owned()));
        let _ = app.view();
    }
    Ok(())
}

#[test]
fn wheel_preserves_fractional_inspector_steps() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let id = ClipId::from("clip");
    let _ = app.update(Message::InspectorAddColorGrade(id.clone()));
    let effect_id = app
        .snapshot
        .project()
        .find_clip(&id)
        .and_then(|(_, _, c)| c.effects.first())
        .ok_or("grade")?
        .id
        .clone();
    for (field, initial, expected) in [
        (
            InspectorField::EffectParam {
                clip_id: id.clone(),
                effect_id,
                param: EffectParam::Exposure,
            },
            0.,
            0.02,
        ),
        (InspectorField::TimeRemapSpeed(id.clone()), 1., 1.01),
        (InspectorField::AudioPan(id.clone()), 0., 0.005),
        (InspectorField::AudioMicroFade(id.clone()), 0., 5.),
        (InspectorField::AudioMicroFade(id), 5., 5.5),
    ] {
        let mut tree = Tree::empty();
        let mut widget = scrub_element(&app, &field, initial, false);
        let node = mount(&mut widget, &mut tree, &renderer);
        let (messages, captured) = send_event(
            &mut widget,
            &mut tree,
            &node,
            &renderer,
            &iced::Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { x: 0., y: 1. },
            }),
            mouse::Cursor::Available(Point::new(30., 14.)),
        );
        assert!(captured);
        let [Message::InspectorCommit { value, .. }] = messages.as_slice() else {
            return Err(field.key().into());
        };
        assert!((*value - expected).abs() < 1e-5, "{}", field.key());
        assert_ne!(
            format_field_value(&field, *value),
            format_field_value(&field, initial)
        );
    }
    Ok(())
}

#[test]
fn wheel_captures_pixels_and_lines_and_coalesces() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = selected_app("clip")?;
    let field = InspectorField::Scale(ClipId::from("clip"));
    let initial = field.read(app.snapshot.project()).ok_or("scale")?;
    let mut tree = Tree::empty();
    for (delta, count) in [
        (mouse::ScrollDelta::Pixels { x: 0., y: 12. }, 0),
        (mouse::ScrollDelta::Pixels { x: 0., y: 12. }, 1),
        (mouse::ScrollDelta::Lines { x: 0., y: 1. }, 1),
    ] {
        let value = field.read(app.snapshot.project()).ok_or("scale")?;
        let mut widget = scrub_element(&app, &field, value, false);
        let node = mount(&mut widget, &mut tree, &renderer);
        let (messages, captured) = send_event(
            &mut widget,
            &mut tree,
            &node,
            &renderer,
            &iced::Event::Mouse(mouse::Event::WheelScrolled { delta }),
            mouse::Cursor::Available(Point::new(30., 14.)),
        );
        assert!(captured);
        assert_eq!(messages.len(), count);
        for message in messages {
            let _ = app.update(message);
        }
    }
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(
        field
            .read(app.snapshot.project())
            .is_some_and(|v| v > initial)
    );
    Ok(())
}

#[test]
fn escape_cancels_master_input_before_dismissing_error() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(media_project())?;
    app.show_welcome = false;
    app.record_action_error("Test error".into());
    let _ = app.update(Message::InspectorBeginText(InspectorField::AudioMasterGain));
    assert!(app.edit_input_blocked());
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.inspector.text_input_active());
    assert!(app.notice.is_some());
    Ok(())
}
