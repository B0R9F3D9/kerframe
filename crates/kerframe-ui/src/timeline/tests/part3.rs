//! Test group.

use super::*;

fn fade_project(in_us: TimeUs, out_us: TimeUs) -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut track = text_track("t1", &[("clip", 1_000_000, 2_000_000)]);
    {
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.video_fade_in_us = in_us;
        clip.video_fade_out_us = out_us;
    }
    project.push_track(track);
    project
}

fn fade_bounds() -> Rectangle {
    Rectangle {
        x: 40.0,
        y: 30.0,
        width: 1_000.0,
        height: 300.0,
    }
}

#[test]
fn fade_handles_follow_envelope_ends_across_zoom_and_scroll()
-> Result<(), Box<dyn std::error::Error>> {
    let project = fade_project(500_000, 400_000);
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let snapshot = Arc::new(ProjectSnapshot::new(1, project));
    let program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let in_x = viewport.time_to_x(1_500_000);
    let out_x = viewport.time_to_x(2_600_000);
    assert!(matches!(
        program.handle_at(bounds, Point::new(in_x, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(out_x, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(viewport.time_to_x(1_000_000), 28.0)),
        Some(handles::Handle::Trim(_, kerframe_core::TrimEdge::Start))
    ));
    assert!(matches!(
        program.handle_at(bounds, Point::new(viewport.time_to_x(3_000_000), 28.0)),
        Some(handles::Handle::Trim(_, kerframe_core::TrimEdge::End))
    ));

    // Zoom and scroll shift handle x coordinates together with the envelope ends.
    let zoomed = TimelineViewport::new(1_200_000, 3_000_000, 1_000.0)?;
    let zoomed_program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens.clone(),
        &zoomed,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(matches!(
        zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(1_500_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        zoomed_program.handle_at(bounds, Point::new(zoomed.time_to_x(2_600_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));

    // A scrolled-out fade-in handle stays outside the viewport instead of snapping to x=0.
    let scrolled = TimelineViewport::new(1_600_000, 2_600_000, 1_000.0)?;
    let scrolled_program = TimelineProgram::new(
        Arc::clone(&snapshot),
        tokens,
        &scrolled,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(
        scrolled_program
            .handle_at(bounds, Point::new(0.0, 28.0))
            .is_none()
    );
    Ok(())
}

#[test]
fn coincident_fade_handles_tie_break_by_pointer_side() -> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let coincident_snapshot = Arc::new(ProjectSnapshot::new(2, fade_project(1_000_000, 1_000_000)));
    let coincident_program = TimelineProgram::new(
        coincident_snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    let middle = viewport.time_to_x(2_000_000);
    assert!(matches!(
        coincident_program.handle_at(bounds, Point::new(middle - 1.0, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoIn))
    ));
    assert!(matches!(
        coincident_program.handle_at(bounds, Point::new(middle + 1.0, 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::VideoOut))
    ));
    Ok(())
}

#[test]
fn audio_fade_handles_use_audio_params_not_video_fields() -> Result<(), Box<dyn std::error::Error>>
{
    let mut audio_project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    let mut audio_clip = Clip::new_text(
        ClipId::from("audio-clip"),
        TextClipData::plain("audio"),
        1_000_000,
        2_000_000,
    );
    audio_clip.video_fade_in_us = 100_000;
    audio_clip.video_fade_out_us = 100_000;
    audio_clip.audio.fade_in_us = 300_000;
    audio_clip.audio.fade_out_us = 250_000;
    audio_track.push_clip(audio_clip);
    audio_project.push_track(audio_track);
    let tokens = tokens_for_timeline()?;
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let bounds = fade_bounds();
    let cache = canvas::Cache::new();
    let audio_snapshot = Arc::new(ProjectSnapshot::new(3, audio_project));
    let audio_program = TimelineProgram::new(
        audio_snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(matches!(
        audio_program.handle_at(bounds, Point::new(viewport.time_to_x(1_300_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::AudioIn))
    ));
    assert!(matches!(
        audio_program.handle_at(bounds, Point::new(viewport.time_to_x(2_750_000), 28.0)),
        Some(handles::Handle::Fade(_, handles::FadeKind::AudioOut))
    ));
    Ok(())
}
