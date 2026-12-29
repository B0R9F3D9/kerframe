use super::move_drag::clip_compatible_with_track;
use super::*;
use crate::panes::timeline::move_drag::ClipMoveCandidate;

#[test]
fn move_tool_rejects_locked_tracks_without_emitting_move() -> Result<(), Box<dyn std::error::Error>>
{
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    let mut state = TimelineState::default();

    let mut locked = BTreeSet::new();
    locked.insert(TrackId::from("t1"));
    let locked_source = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        0,
    );
    let clip_point = point_at(bounds, 120.0, 50.0);
    assert_eq!(
        <TimelineProgram<'_> as canvas::Program<TestAction>>::mouse_interaction(
            &locked_source,
            &state,
            bounds,
            iced::mouse::Cursor::Available(clip_point),
        ),
        iced::mouse::Interaction::NotAllowed
    );
    let (message, status) =
        move_press(&locked_source, &mut state, bounds, clip_point).ok_or("locked source press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert!(state.clip_drag.is_none());

    locked.clear();
    locked.insert(TrackId::from("t2"));
    let locked_target = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        Vec::new(),
        2_930_000,
    );
    let _ = move_press(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 120.0, 50.0),
    )
    .ok_or("target press")?;
    let (message, status) = move_move(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 310.0, 106.0),
    )
    .ok_or("locked target move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.snap, None);
    assert_eq!(candidate.timeline_start, 2_900_000);
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Ignored);
    assert_no_move_preview(&locked_target);
    let drag = state.clip_drag.as_ref().ok_or("locked target drag")?;
    assert_eq!(
        drag.candidate.as_ref().map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Locked)
    );
    let (message, _) = move_release(
        &locked_target,
        &mut state,
        bounds,
        point_at(bounds, 310.0, 106.0),
    )
    .ok_or("locked target release")?;
    assert_eq!(message, None);
    assert!(!matches!(message, Some(TestAction::Move { .. })));
    Ok(())
}

struct MoveRejectFixture {
    tokens: ThemeTokens,
    snapshot: Arc<ProjectSnapshot>,
    viewport: TimelineViewport,
    cache: canvas::Cache,
}

impl MoveRejectFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let tokens = tokens_for_timeline()?;
        let mut project = Project::new(CanvasSettings {
            fps: Rational::new(30, 1),
            ..CanvasSettings::default()
        });
        project.push_track(text_track(
            "t1",
            &[("a", 1_000_000, 2_000_000), ("b", 5_000_000, 1_000_000)],
        ));
        project.push_track(text_track("t2", &[("c", 4_000_000, 1_000_000)]));
        project.push_track(Track::new(TrackId::from("t3"), TrackKind::Video, "Video"));
        let snapshot = Arc::new(ProjectSnapshot::new(1, project));
        let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
        let cache = canvas::Cache::new();
        Ok(Self {
            tokens,
            snapshot,
            viewport,
            cache,
        })
    }

    fn program(&self) -> TimelineProgram<'_> {
        move_program(
            Arc::clone(&self.snapshot),
            &self.tokens,
            &self.viewport,
            &self.cache,
            &BTreeSet::new(),
            Vec::new(),
            2_930_000,
        )
    }
}

fn preview_override(target_track_id: TrackId, timeline_start: TimeUs) -> PreviewOverride {
    PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id,
        timeline_start,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    }
}

fn compatibility_project() -> Project {
    let video_meta = AssetMetadata {
        duration_us: 10_000_000,
        width: 320,
        height: 180,
        audio_streams: vec![kerframe_core::AudioStreamInfo {
            stream_index: 0,
            codec: "aac".to_owned(),
            sample_rate: 48_000,
            channels: 2,
            language: None,
        }],
        ..AssetMetadata::default()
    };
    let mut project = Project::new(CanvasSettings::default());
    project.assets.insert(
        AssetId::from("video"),
        Arc::new(Asset::new(
            AssetId::from("video"),
            AssetKind::Video,
            "v.mp4",
            "",
            video_meta.clone(),
        )),
    );
    project.assets.insert(
        AssetId::from("audio"),
        Arc::new(Asset::new(
            AssetId::from("audio"),
            AssetKind::Audio,
            "a.wav",
            "",
            video_meta,
        )),
    );
    project.assets.insert(
        AssetId::from("image"),
        Arc::new(Asset::new(
            AssetId::from("image"),
            AssetKind::Image,
            "i.png",
            "",
            AssetMetadata {
                width: 320,
                height: 180,
                ..AssetMetadata::default()
            },
        )),
    );
    project
}

#[test]
fn move_tool_rejects_incompatible_track_target() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("incompatible press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
        .ok_or("incompatible move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.snap, None);
    assert_eq!(candidate.timeline_start, 2_900_000);
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Incompatible)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 160.0))
        .ok_or("incompatible release")?;
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    assert!(!matches!(message, Some(TestAction::Move { .. })));
    Ok(())
}

#[test]
fn move_tool_overwrites_cross_track_target_clip() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("overlap press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
        .ok_or("overlap move")?;
    assert_eq!(message, None);
    assert_move_preview(&program, &preview_override(TrackId::from("t2"), 2_900_000));
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Overwrite)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 310.0, 106.0))
        .ok_or("overlap release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveClips(commands))
            if matches!(commands.as_slice(), [
                kerframe_core::EditCommand::RemoveClip { .. },
                kerframe_core::EditCommand::OverwriteClip { .. }
            ])
    ));
    assert_no_move_preview(&program);
    Ok(())
}

#[test]
fn move_tool_overwrites_same_track_overlap() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = MoveRejectFixture::new()?;
    let program = fixture.program();
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("same-track overlap press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
        .ok_or("same-track overlap move")?;
    assert_eq!(message, None);
    assert_move_preview(&program, &preview_override(TrackId::from("t1"), 4_500_000));
    assert_eq!(
        state
            .clip_drag
            .as_ref()
            .and_then(|drag| drag.candidate.as_ref())
            .map(|candidate| candidate.validity),
        Some(move_drag::ClipMoveValidity::Overwrite)
    );
    let (message, _) = move_release(&program, &mut state, bounds, point_at(bounds, 470.0, 50.0))
        .ok_or("same-track overlap release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveClips(commands))
            if matches!(commands.as_slice(), [
                kerframe_core::EditCommand::RemoveClip { .. },
                kerframe_core::EditCommand::OverwriteClip { .. }
            ])
    ));
    Ok(())
}

#[test]
fn clip_compatibility_checks_media_kinds_and_text() -> Result<(), Box<dyn std::error::Error>> {
    let compat_project = compatibility_project();
    let video_clip = Clip::new_media(
        ClipId::from("video-clip"),
        AssetId::from("video"),
        0,
        0,
        1_000_000,
    );
    let audio_clip = Clip::new_media(
        ClipId::from("audio-clip"),
        AssetId::from("audio"),
        0,
        0,
        1_000_000,
    );
    let image_clip = Clip::new_media(
        ClipId::from("image-clip"),
        AssetId::from("image"),
        0,
        0,
        1_000_000,
    );
    let text_clip = Clip::new_text(
        ClipId::from("text-clip"),
        TextClipData::plain("text"),
        0,
        1_000_000,
    );
    assert!(clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::OverlayText
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::OverlayText
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &video_clip,
        TrackKind::Audio
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &audio_clip,
        TrackKind::Audio
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &audio_clip,
        TrackKind::Video
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &image_clip,
        TrackKind::Audio
    ));
    assert!(clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::OverlayText
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::Video
    ));
    assert!(!clip_compatible_with_track(
        &compat_project,
        &text_clip,
        TrackKind::Audio
    ));
    Ok(())
}

#[test]
fn link_badge_requires_at_least_two_group_members() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut single = text_clip("single", 0, 1_000_000);
    Arc::make_mut(&mut single).link_group = Some("orphan".into());
    project.push_track(Track {
        clips: vec![Arc::clone(&single)],
        ..Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1")
    });
    assert!(!clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
    let mut paired = (*single).clone();
    paired.id = ClipId::from("pair");
    let mut second = Track::new(TrackId::from("t2"), TrackKind::OverlayText, "t2");
    second.push_clip(paired);
    project.push_track(second);
    assert!(clip_badge_text(&project, &single, &BTreeSet::new()).contains("link"));
    Ok(())
}

#[test]
fn move_to_new_track_requires_dragging_beyond_top_or_bottom_edge()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let program = move_program(
        snapshot,
        &tokens,
        &viewport,
        &cache,
        &BTreeSet::new(),
        Vec::new(),
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let press = point_at(bounds, 120.0, 50.0);
    move_press(&program, &mut state, bounds, press).ok_or("press")?;
    let above = point_at(bounds, 130.0, 5.0);
    move_move(&program, &mut state, bounds, above).ok_or("top move")?;
    let candidate = state
        .clip_drag
        .as_ref()
        .and_then(|drag| drag.candidate.as_ref())
        .ok_or("candidate")?;
    assert_eq!(candidate.validity, move_drag::ClipMoveValidity::NewTrack);
    assert_eq!(candidate.new_track_kind, Some(TrackKind::OverlayText));
    let (message, _) = move_release(&program, &mut state, bounds, above).ok_or("release")?;
    assert!(matches!(
        message,
        Some(TestAction::MoveToNewTrack {
            kind: TrackKind::OverlayText,
            ..
        })
    ));
    Ok(())
}

#[test]
fn move_overlay_draws_overwrite_hatch_and_new_track_ghost() -> Result<(), Box<dyn std::error::Error>>
{
    use iced::advanced::renderer::Headless;
    let tokens = tokens_for_timeline()?;
    let mut project = move_project();
    Arc::make_mut(&mut project.timeline.tracks[0])
        .clips
        .push(text_clip("b", 7_000_000, 1_000_000));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let size = Size::new(1000.0, 300.0);
    let renderer = pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(14.0),
        Some("tiny-skia"),
    ))
    .ok_or("renderer")?;
    let clip = &project.timeline.tracks[0].clips[0];
    let drag = ClipDrag {
        base_revision: 1,
        base_identity: 1,
        edit: None,
        duplicate: false,
        independent: false,
        group_ids: BTreeSet::new(),
        clip_id: clip.id.clone(),
        source_track_id: TrackId::from("t1"),
        source_track_index: 0,
        source_track_kind: TrackKind::OverlayText,
        source_start: clip.timeline_start,
        duration: clip.duration,
        grab_offset_us: 0,
        press_x: 0.0,
        press_y: 0.0,
        clip_is_text: true,
        last_position: Point::ORIGIN,
        candidate: None,
    };
    let overwrite = ClipMoveCandidate {
        target_track_index: Some(0),
        target_track_id: Some(TrackId::from("t1")),
        new_track_kind: None,
        timeline_start: 7_000_000,
        snap: None,
        validity: move_drag::ClipMoveValidity::Overwrite,
    };
    let mut frame = canvas::Frame::new(&renderer, size);
    draw_move_overlay(
        &mut frame,
        size,
        &viewport,
        &tokens,
        &project,
        &drag,
        &overwrite,
        &BTreeSet::new(),
    );
    let _ = frame.into_geometry();

    let new_track = ClipMoveCandidate {
        target_track_index: None,
        target_track_id: None,
        new_track_kind: Some(TrackKind::OverlayText),
        timeline_start: 1_000_000,
        snap: None,
        validity: move_drag::ClipMoveValidity::NewTrack,
    };
    let mut frame = canvas::Frame::new(&renderer, size);
    draw_move_overlay(
        &mut frame,
        size,
        &viewport,
        &tokens,
        &project,
        &drag,
        &new_track,
        &BTreeSet::new(),
    );
    let _ = frame.into_geometry();
    Ok(())
}

#[test]
fn ghost_colors_and_snap_guide_use_theme_tokens() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let (fill, border) = move_drag::ghost_colors(&tokens, true, TrackKind::OverlayText, true);
    assert_eq!(border, tokens.nle.selection_ring.to_iced());
    assert_eq!(fill, tokens.nle.clip_text_bg.to_iced().scale_alpha(0.55));
    let (fill, border) = move_drag::ghost_colors(&tokens, false, TrackKind::Audio, false);
    assert_eq!(border, tokens.ui.danger.to_iced());
    assert_eq!(fill, tokens.ui.danger.to_iced().scale_alpha(0.18));
    let (fill, border) = move_drag::ghost_colors(&tokens, false, TrackKind::Video, true);
    assert_eq!(border, tokens.nle.selection_ring.to_iced());
    assert_eq!(fill, tokens.nle.clip_video_bg.to_iced().scale_alpha(0.55));
    assert_ne!(tokens.nle.snap_guide, tokens.nle.playhead);
    Ok(())
}
