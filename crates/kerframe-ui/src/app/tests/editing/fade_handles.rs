use super::*;
use kerframe_core::PropertyChange;
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, Keyframe,
};

#[test]
fn fade_handles_edit_video_fades_without_touching_opacity_keyframes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.transform.opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Default::default()),
            Keyframe::new(1_000_000, 0.5, Default::default()),
        ]);
    }
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let end = Point::new(
        bounds.x + viewport.time_to_x(1_500_000) + 0.0,
        bounds.y + 28.0,
    );
    let (message, _) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("fade move")?;
    assert_eq!(message, None);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let preview = app
        .preview_override()
        .ok_or("video fade preview override")?;
    assert_eq!(
        preview.video_fade,
        Some((kerframe_core::TrimEdge::Start, 500_000))
    );
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        0,
        "live preview must not mutate the project"
    );
    let (message, _) = timeline_release(&program, &mut state, bounds, end).ok_or("fade release")?;
    assert!(
        app.preview_override().is_none(),
        "MouseUp clears live preview"
    );
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade edit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                duration_us: 500_000,
                ..
            }
        }
    ));
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(
        clip.transform.opacity,
        Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Default::default()),
            Keyframe::new(1_000_000, 0.5, Default::default()),
        ])
    );
    Ok(())
}

#[test]
fn fade_handles_edit_audio_fades_on_audio_track() -> Result<(), Box<dyn std::error::Error>> {
    let asset_id = AssetId::from("sound");
    let mut audio_project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    audio_project.assets.insert(
        asset_id.clone(),
        Arc::new(Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "sound.wav",
            "",
            AssetMetadata {
                duration_us: 4_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        )),
    );
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    audio_track.push_clip(Clip::new_media(
        ClipId::from("sound-clip"),
        asset_id,
        1_000_000,
        0,
        2_000_000,
    ));
    audio_project.push_track(audio_track);
    let mut audio_app = test_app_with_project(audio_project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = audio_app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&audio_app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("audio fade press")?;
    assert_eq!(
        audio_app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let end = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
        .ok_or("audio fade move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let (message, _) =
        timeline_release(&program, &mut state, bounds, end).ok_or("audio fade release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected audio fade edit, got {message:?}");
    };
    let _ = audio_app.update(Message::Edit(
        audio_app.snapshot().identity(),
        audio_app.snapshot().revision(),
        command,
    ));
    assert_eq!(audio_app.engine.undo_depth(), 1);
    let snapshot = audio_app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.audio.fade_in_us, 500_000);
    assert_eq!(clip.audio.fade_out_us, 0);
    Ok(())
}

#[test]
fn live_audio_preview_drag_writes_override_without_history_or_project_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(audio_move_project())?;
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    let history_len = app.engine.history_entries().len();
    let track = TrackId::from("audio");
    let clip = ClipId::from("sound-clip");

    app.transport.preview_track_gain(&track, -6.0);
    app.transport.preview_clip_volume(&clip, 0.5);
    let live = app.transport.live_audio_override();
    assert_eq!(live.track_gain_db(&track, revision), Some(-6.0));
    assert_eq!(live.clip_volume(&clip, revision), Some(0.5));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert_eq!(app.engine.history_entries().len(), history_len);

    app.transport.clear_track_gain_preview();
    app.transport.clear_clip_volume_preview(&clip);
    let live = app.transport.live_audio_override();
    assert_eq!(live.track_gain_db(&track, revision), None);
    assert_eq!(live.clip_volume(&clip, revision), None);

    // MouseUp commits exactly one transaction / one history step.
    let _ = app.update(Message::CommitTrackGain {
        track_id: track,
        gain_db: -6.0,
    });
    assert_eq!(app.snapshot().revision(), revision + 1);
    assert_eq!(app.engine.undo_depth(), undo_depth + 1);
    assert_eq!(app.engine.history_entries().len(), history_len + 1);
    Ok(())
}

fn fade_boundary_fixture()
-> Result<(App, canvas::Cache, Rectangle, TimelineViewport), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.video_fade_in_us = 500_000;
        clip.video_fade_out_us = 400_000;
    }
    let app = test_app_with_project(project)?;
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    Ok((app, canvas::Cache::new(), bounds, viewport))
}

fn fade_regrab_app()
-> Result<(App, canvas::Cache, Rectangle, TimelineViewport), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        Arc::make_mut(&mut track.clips[0]).video_fade_in_us = 500_000;
    }
    let app = test_app_with_project(project)?;
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    Ok((app, canvas::Cache::new(), bounds, viewport))
}

#[test]
fn fade_handle_regrab_uses_delta_and_return_to_origin_does_not_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let (app, cache, bounds, viewport) = fade_regrab_app()?;
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let moved = Point::new(bounds.x + viewport.time_to_x(1_700_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("fade move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 700_000)),
        "re-grab must add drag delta to the existing fade"
    );
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(start), bounds, start)
        .ok_or("fade return move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, start);
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        500_000
    );
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 500_000))
    );
    let (message, _) =
        timeline_release(&program, &mut state, bounds, start).ok_or("fade return release")?;
    assert!(message.is_none(), "returning to original must not commit");
    assert!(app.preview_override().is_none());
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn fade_fresh_gesture_commits_undoes_and_escape_cancels() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, cache, bounds, viewport) = fade_regrab_app()?;
    let start = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("second press")?;
    let moved = Point::new(bounds.x + viewport.time_to_x(1_800_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("second move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    let (message, _) =
        timeline_release(&program, &mut state, bounds, moved).ok_or("second release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected second fade commit, got {message:?}");
    };
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        800_000
    );
    app.undo()?;
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        500_000
    );
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("escape press")?;
    let moved = Point::new(bounds.x + viewport.time_to_x(1_900_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("escape move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    assert!(app.preview_override().is_some());
    let (message, _) =
        timeline_mouse_update(&program, &mut state, &canvas_escape_event(), bounds, moved)
            .ok_or("escape cancel")?;
    assert!(message.is_none());
    assert!(app.preview_override().is_none());
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn fade_handles_drag_to_zero_at_in_boundary_and_undo() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, cache, bounds, viewport) = fade_boundary_fixture()?;
    let in_handle = Point::new(
        bounds.x + viewport.time_to_x(1_500_000) - 3.0,
        bounds.y + 28.0,
    );
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, in_handle);
    let _ = timeline_press(&program, &mut state, bounds, in_handle).ok_or("in press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let clip_start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(clip_start),
        bounds,
        clip_start,
    )
    .ok_or("in move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, clip_start);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 0))
    );
    let (message, _) =
        timeline_release(&program, &mut state, bounds, clip_start).ok_or("in release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade-in commit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                edge: kerframe_core::TrimEdge::Start,
                duration_us: 0,
                ..
            }
        }
    ));
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 0);
    assert_eq!(clip.video_fade_out_us, 400_000);
    app.undo()?;
    assert_eq!(app.engine.undo_depth(), 0);
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(clip.video_fade_out_us, 400_000);
    Ok(())
}

#[test]
fn fade_handles_drag_to_zero_at_out_boundary_and_undo() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, cache, bounds, viewport) = fade_boundary_fixture()?;
    let out_handle = Point::new(
        bounds.x + viewport.time_to_x(2_600_000) + 3.0,
        bounds.y + 28.0,
    );
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, out_handle);
    let _ = timeline_press(&program, &mut state, bounds, out_handle).ok_or("out press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let clip_end = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(clip_end),
        bounds,
        clip_end,
    )
    .ok_or("out move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, clip_end);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::End, 0))
    );
    let (message, _) =
        timeline_release(&program, &mut state, bounds, clip_end).ok_or("out release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade-out commit, got {message:?}");
    };
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(clip.video_fade_out_us, 0);
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(clip.video_fade_out_us, 400_000);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn audio_fade_handle_uses_audio_envelope_and_fallback_values()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
    let asset_id = AssetId::from("sound");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Audio,
        "sound.wav",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    let mut clip = Clip::new_media(
        ClipId::from("sound-clip"),
        asset_id,
        1_000_000,
        0,
        2_000_000,
    );
    clip.video_fade_in_us = 700_000;
    clip.video_fade_out_us = 100_000;
    clip.audio.fade_in_us = 300_000;
    clip.audio.fade_out_us = 250_000;
    track.push_clip(clip);
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let handle = Point::new(bounds.x + viewport.time_to_x(1_300_000), bounds.y + 28.0);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, handle);
    let _ = timeline_press(&program, &mut state, bounds, handle).ok_or("audio press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let moved = Point::new(bounds.x + viewport.time_to_x(1_600_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("audio move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        moved,
    )
    .ok_or("audio release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected audio fade commit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::AudioFade {
                fade_in_us: 600_000,
                fade_out_us: 250_000,
                ..
            }
        }
    ));
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    {
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.audio.fade_in_us, 600_000);
        assert_eq!(clip.audio.fade_out_us, 250_000);
        assert_eq!(clip.video_fade_in_us, 700_000);
        assert_eq!(clip.video_fade_out_us, 100_000);
    }
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.audio.fade_in_us, 300_000);
    assert_eq!(clip.audio.fade_out_us, 250_000);
    Ok(())
}
