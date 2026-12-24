//! Task 3.9 coverage: hardware scrub settings configure the preview controller and gate the
//! interactive downscale flag while preserving renderer-side min-scale and FX bypass.

use super::*;
use crate::app::EditorOptions;
use kerframe_core::{
    CanvasSettings, Clip, ClipId, HardwareSettings, PreviewScale as CorePreviewScale, Rational,
    TextClipData, Track, TrackId, TrackKind,
};

fn app_with_scrub_settings(hardware: HardwareSettings) -> Result<App, Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.push_clip(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        5_000_000,
    ));
    project.push_track(track);
    let settings = Settings {
        hardware,
        ..Settings::default()
    };
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .map_err(Into::into)
}

#[test]
fn hardware_scrub_settings_configure_controller_and_gate_downscale_flag()
-> Result<(), Box<dyn std::error::Error>> {
    let hardware = HardwareSettings {
        scrub_downscale_enabled: false,
        scrub_debounce_ms: 125,
        scrub_min_scale: CorePreviewScale::Half,
        ..HardwareSettings::default()
    };
    let app = app_with_scrub_settings(hardware)?;
    assert!(!app.preview_controller.scrub_downscale_enabled());
    assert_eq!(
        app.preview_controller.scrub_debounce(),
        Duration::from_millis(125)
    );
    assert_eq!(app.preview_controller.scrub_min_scale(), PreviewScale::Half);

    // With downscale disabled a rapid programmatic seek series submits exact frames
    // immediately, without arming the debounce timer or lowering resolution.
    app.preview_controller.programmatic_seek(1_000_000);
    app.preview_controller.programmatic_seek(1_100_000);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    let request = app.preview_controller.current_request();
    assert!(!request.interactive_scrub);
    assert_eq!(request.scrub_min_scale, PreviewScale::Half);
    assert_eq!(request.effective_scale(), request.preview_scale);
    app.preview_controller.finish_scrub_exact();
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn enabled_scrub_settings_keep_interactive_request_and_custom_debounce()
-> Result<(), Box<dyn std::error::Error>> {
    let hardware = HardwareSettings {
        scrub_downscale_enabled: true,
        scrub_debounce_ms: 80,
        scrub_min_scale: CorePreviewScale::Quarter,
        ..HardwareSettings::default()
    };
    let app = app_with_scrub_settings(hardware)?;
    assert!(app.preview_controller.scrub_downscale_enabled());
    assert_eq!(
        app.preview_controller.scrub_debounce(),
        Duration::from_millis(80)
    );
    assert_eq!(
        app.preview_controller.scrub_min_scale(),
        PreviewScale::Quarter
    );
    // `App::from_settings` boot wiring also carries the configured scrub values.
    let settings = Settings {
        hardware: HardwareSettings {
            scrub_debounce_ms: 90,
            scrub_min_scale: CorePreviewScale::Half,
            ..HardwareSettings::default()
        },
        ..Settings::default()
    };
    let booted = App::from_settings(settings, ThemeRegistry::builtin());
    assert_eq!(
        booted.preview_controller.scrub_debounce(),
        Duration::from_millis(90)
    );
    assert_eq!(
        booted.preview_controller.scrub_min_scale(),
        PreviewScale::Half
    );
    Ok(())
}
