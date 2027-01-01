//! Coalescing coverage for inspector-editable audio master, effects and ducking fields.

use std::time::Duration;

use kerframe_core::{
    AudioEffect, AudioMaster, CanvasSettings, Ducking, EditCommand, EditSource, Project,
    ProjectEngine, PropertyChange, Track, TrackId, TrackKind, Transaction,
    UNDO_COALESCE_IDLE_WINDOW,
};

fn project() -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.push_track(Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"));
    project.push_track(Track::new(TrackId::from("a2"), TrackKind::Audio, "A2"));
    project
}

fn apply(
    engine: &mut ProjectEngine,
    elapsed: Duration,
    change: PropertyChange,
) -> Result<(), kerframe_core::CoreError> {
    engine
        .apply_at_elapsed(
            Transaction::new(
                "edit",
                EditSource::Human,
                vec![EditCommand::SetProperty { change }],
            ),
            elapsed,
        )
        .map(|_| ())
}

#[test]
fn coalescing_covers_audio_master_and_track_gain() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(project())?;
    let t0 = Duration::ZERO;
    let step = Duration::from_millis(10);
    assert!(step < UNDO_COALESCE_IDLE_WINDOW);
    let master = |gain_db| PropertyChange::AudioMaster {
        value: AudioMaster {
            gain_db,
            true_peak_dbtp: None,
        },
    };
    apply(&mut engine, t0, master(-3.0))?;
    apply(&mut engine, t0 + step, master(-6.0))?;
    assert_eq!(engine.undo_depth(), 1, "master gain series is one Undo");

    apply(
        &mut engine,
        t0 + step * 2,
        PropertyChange::AudioMaster {
            value: AudioMaster {
                gain_db: -6.0,
                true_peak_dbtp: Some(-1.0),
            },
        },
    )?;
    assert_eq!(engine.undo_depth(), 2, "enabling the limiter is a new step");
    apply(
        &mut engine,
        t0 + step * 3,
        PropertyChange::AudioMaster {
            value: AudioMaster {
                gain_db: -6.0,
                true_peak_dbtp: Some(-2.0),
            },
        },
    )?;
    apply(
        &mut engine,
        t0 + step * 4,
        PropertyChange::AudioMaster {
            value: AudioMaster {
                gain_db: -6.0,
                true_peak_dbtp: Some(-3.0),
            },
        },
    )?;
    assert_eq!(engine.undo_depth(), 3, "true-peak ceiling series coalesces");

    apply(
        &mut engine,
        t0 + step * 5,
        PropertyChange::TrackGain {
            track_id: TrackId::from("a1"),
            gain_db: -2.0,
        },
    )?;
    apply(
        &mut engine,
        t0 + step * 6,
        PropertyChange::TrackGain {
            track_id: TrackId::from("a1"),
            gain_db: -4.0,
        },
    )?;
    assert_eq!(engine.undo_depth(), 4, "track gain series coalesces");
    Ok(())
}

#[test]
fn coalescing_covers_audio_effects() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(project())?;
    let t0 = Duration::ZERO;
    let step = Duration::from_millis(10);
    let effects = |low_db| PropertyChange::TrackAudioEffects {
        track_id: TrackId::from("a1"),
        value: vec![AudioEffect::Eq3Band {
            low_db,
            mid_db: 0.0,
            high_db: 0.0,
        }],
    };
    apply(&mut engine, t0, effects(1.0))?;
    assert_eq!(
        engine.undo_depth(),
        1,
        "adding an audio effect is its own step"
    );
    apply(&mut engine, t0 + step, effects(2.0))?;
    apply(&mut engine, t0 + step * 2, effects(3.0))?;
    assert_eq!(
        engine.undo_depth(),
        2,
        "audio effect parameter series coalesces"
    );
    Ok(())
}

#[test]
fn coalescing_covers_ducking() -> Result<(), Box<dyn std::error::Error>> {
    let mut engine = ProjectEngine::new(project())?;
    let t0 = Duration::ZERO;
    let step = Duration::from_millis(10);
    apply(
        &mut engine,
        t0,
        PropertyChange::TrackDucking {
            track_id: TrackId::from("a1"),
            value: Some(Ducking {
                source_track_id: TrackId::from("a2"),
                threshold_db: -20.0,
                ratio: 4.0,
                attack_ms: 10.0,
                release_ms: 200.0,
            }),
        },
    )?;
    assert_eq!(engine.undo_depth(), 1, "enabling ducking starts a new step");
    for threshold in [-25.0, -30.0] {
        apply(
            &mut engine,
            t0 + step,
            PropertyChange::TrackDucking {
                track_id: TrackId::from("a1"),
                value: Some(Ducking {
                    source_track_id: TrackId::from("a2"),
                    threshold_db: threshold,
                    ratio: 4.0,
                    attack_ms: 10.0,
                    release_ms: 200.0,
                }),
            },
        )?;
    }
    assert_eq!(engine.undo_depth(), 2, "ducking threshold series coalesces");
    apply(
        &mut engine,
        t0 + step * 2,
        PropertyChange::TrackDucking {
            track_id: TrackId::from("a1"),
            value: Some(Ducking {
                source_track_id: TrackId::from("a2"),
                threshold_db: -30.0,
                ratio: 8.0,
                attack_ms: 10.0,
                release_ms: 200.0,
            }),
        },
    )?;
    assert_eq!(
        engine.undo_depth(),
        3,
        "changing ducking field starts a new step"
    );
    Ok(())
}
