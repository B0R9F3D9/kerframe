//! Serializable DSP controls and validation for the audio sidechain graph.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{CoreError, Project, TrackId, TrackKind};

pub const MAX_AUDIO_EFFECTS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTimeStretch {
    #[default]
    Varispeed,
    PitchPreserved,
}

impl AudioTimeStretch {
    pub(crate) fn validate_speed(self, speed: f64) -> Result<(), CoreError> {
        if self == Self::PitchPreserved && !(0.125..=8.0).contains(&speed) {
            return Err(CoreError::validation(
                "pitch-preserving speed must be from 0.125× to 8×",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioEffect {
    Eq3Band {
        low_db: f32,
        mid_db: f32,
        high_db: f32,
    },
    Compressor {
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
    },
    NoiseGate {
        threshold_db: f32,
        reduction_db: f32,
        attack_ms: f32,
        release_ms: f32,
    },
    PeakLimiter {
        ceiling_dbfs: f32,
        release_ms: f32,
        #[serde(default)]
        lookahead_ms: u16,
    },
}

impl AudioEffect {
    #[must_use]
    pub const fn lookahead_ms(self) -> u16 {
        match self {
            Self::PeakLimiter { lookahead_ms, .. } => lookahead_ms,
            _ => 0,
        }
    }

    pub fn validate(self) -> Result<(), CoreError> {
        match self {
            Self::Eq3Band {
                low_db,
                mid_db,
                high_db,
            } => {
                for v in [low_db, mid_db, high_db] {
                    check(v, -24.0, 24.0, "EQ gain")?;
                }
            }
            Self::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
            } => {
                dynamics(threshold_db, ratio, attack_ms, release_ms)?;
            }
            Self::NoiseGate {
                threshold_db,
                reduction_db,
                attack_ms,
                release_ms,
            } => {
                dynamics(threshold_db, 1.0, attack_ms, release_ms)?;
                check(reduction_db, 0.0, 100.0, "gate reduction")?;
            }
            Self::PeakLimiter {
                ceiling_dbfs,
                release_ms,
                lookahead_ms,
            } => {
                check(ceiling_dbfs, -40.0, 0.0, "limiter ceiling")?;
                check(release_ms, 0.1, 2000.0, "limiter release")?;
                if lookahead_ms > 25 {
                    return Err(CoreError::validation("lookahead exceeds 25 ms"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ducking {
    pub source_track_id: TrackId,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioMaster {
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub true_peak_dbtp: Option<f32>,
}

impl AudioMaster {
    pub fn validate(self) -> Result<(), CoreError> {
        check(self.gain_db, -96.0, 24.0, "master gain")?;
        if let Some(ceiling) = self.true_peak_dbtp {
            check(ceiling, -40.0, 0.0, "true-peak ceiling")?;
        }
        Ok(())
    }
}

/// Topological levels of audio track indices, stable in project order.
pub fn audio_dsp_levels(project: &Project) -> Result<Vec<Vec<usize>>, CoreError> {
    let tracks = &project.timeline.tracks;
    let indices: BTreeMap<_, _> = tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.kind == TrackKind::Audio)
        .map(|(index, track)| (&track.id, index))
        .collect();
    let mut degree = vec![0u8; tracks.len()];
    let mut downstream = vec![Vec::new(); tracks.len()];
    for &index in indices.values() {
        let Some(duck) = &tracks[index].ducking else {
            continue;
        };
        dynamics(
            duck.threshold_db,
            duck.ratio,
            duck.attack_ms,
            duck.release_ms,
        )?;
        let &source = indices.get(&duck.source_track_id).ok_or_else(|| {
            CoreError::validation("ducking source must be an existing audio track")
        })?;
        if source == index {
            return Err(CoreError::validation("ducking cannot target its own track"));
        }
        degree[index] = 1;
        downstream[source].push(index);
    }

    let mut current: Vec<_> = (0..tracks.len())
        .filter(|&i| tracks[i].kind == TrackKind::Audio && degree[i] == 0)
        .collect();
    let mut result = Vec::new();
    let mut emitted = 0;
    while !current.is_empty() {
        emitted += current.len();
        let mut next = Vec::new();
        for &source in &current {
            for &target in &downstream[source] {
                degree[target] -= 1;
                if degree[target] == 0 {
                    next.push(target);
                }
            }
        }
        next.sort_unstable();
        result.push(current);
        current = next;
    }
    if emitted != indices.len() {
        return Err(CoreError::validation("ducking contains a sidechain cycle"));
    }
    Ok(result)
}

fn dynamics(
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
) -> Result<(), CoreError> {
    check(threshold_db, -100.0, 0.0, "threshold")?;
    check(ratio, 1.0, 40.0, "ratio")?;
    check(attack_ms, 0.1, 2000.0, "attack")?;
    check(release_ms, 0.1, 5000.0, "release")
}

fn check(value: f32, min: f32, max: f32, label: &str) -> Result<(), CoreError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::validation(format!(
            "{label} must be finite within [{min}; {max}]"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::MAX_AUDIO_EFFECTS;
    use crate::{
        Asset, AssetId, AssetKind, AssetMetadata, AudioEffect, AudioMaster, AudioParams,
        AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId, CoreError, Ducking,
        EditCommand, EditSource, Project, ProjectEngine, ProjectEvent, PropertyChange, Track,
        TrackId, TrackKind, Transaction, online_asset,
    };

    fn duck(source: &TrackId) -> Ducking {
        Ducking {
            source_track_id: source.clone(),
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 8.0,
            release_ms: 80.0,
        }
    }

    fn audio_project(speed: f64, stretch: AudioTimeStretch) -> Project {
        let mut project = Project::new(CanvasSettings::default());
        let asset = online_asset(Asset::new(
            AssetId::from("a"),
            AssetKind::Audio,
            "a.wav",
            "/a.wav",
            AssetMetadata {
                duration_us: 1_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm_f32le".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ));
        project.insert_asset(asset);
        let mut clip = Clip::new_media(ClipId::from("c"), AssetId::from("a"), 0, 0, 10_000);
        clip.speed = speed;
        clip.audio.time_stretch = stretch;
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        track.push_clip(clip);
        project.push_track(track);
        project
    }

    #[test]
    fn rejects_sidechain_cycle_without_mutation_and_remove_cascades_through_undo()
    -> Result<(), CoreError> {
        let music = TrackId::from("music");
        let vocal = TrackId::from("vocal");
        let mut project = Project::new(CanvasSettings::default());
        let mut background = Track::new(music.clone(), TrackKind::Audio, "Music");
        background.ducking = Some(duck(&vocal));
        project.push_track(background);
        project.push_track(Track::new(vocal.clone(), TrackKind::Audio, "Vocal"));
        let mut engine = ProjectEngine::new(project.clone())?;
        let cycle = Transaction::new(
            "Cycle",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackDucking {
                    track_id: vocal.clone(),
                    value: Some(duck(&music)),
                },
            }],
        );
        assert!(engine.apply(cycle).is_err());
        assert_eq!(engine.revision(), 0);
        assert_eq!(engine.project(), &project);
        let outcome = engine.apply(Transaction::new(
            "Remove sidechain source",
            EditSource::Human,
            vec![EditCommand::RemoveTrack { track_id: vocal }],
        ))?;
        assert!(matches!(
            outcome.event,
            ProjectEvent::TransactionApplied {
                changed_entities,
                ..
            } if changed_entities.tracks.contains(&music)
        ));
        assert!(engine.project().timeline.tracks[0].ducking.is_none());
        engine.undo()?;
        assert_eq!(engine.project(), &project);
        Ok(())
    }

    #[test]
    fn dsp_defaults_are_backwards_compatible() -> Result<(), serde_json::Error> {
        let mut json = serde_json::to_value(Project::new(CanvasSettings::default()))?;
        if let Some(fields) = json.as_object_mut() {
            fields.remove("audio_master");
        }
        let decoded: Project = serde_json::from_value(json)?;
        assert_eq!(decoded.audio_master, AudioMaster::default());

        let mut json = serde_json::to_value(AudioParams::default())?;
        if let Some(fields) = json.as_object_mut() {
            fields.remove("effects");
            fields.remove("time_stretch");
        }
        let clip_audio: AudioParams = serde_json::from_value(json)?;
        assert_eq!(clip_audio.time_stretch, AudioTimeStretch::Varispeed);
        assert!(clip_audio.effects.is_empty());
        Ok(())
    }

    #[test]
    fn ducking_rejects_self_missing_non_audio_and_three_node_cycles() {
        let audio = |id: &str| Track::new(TrackId::from(id), TrackKind::Audio, id);
        let mut project = Project::new(CanvasSettings::default());
        project.push_track(audio("a"));
        project.push_track(audio("b"));
        project.push_track(audio("c"));
        project.push_track(Track::new(TrackId::from("v"), TrackKind::Video, "Video"));
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("a")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("missing")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("v")));
        assert!(project.validate().is_err());
        project.track_mut(0).unwrap().ducking = Some(duck(&TrackId::from("b")));
        project.track_mut(1).unwrap().ducking = Some(duck(&TrackId::from("c")));
        project.track_mut(2).unwrap().ducking = Some(duck(&TrackId::from("a")));
        assert!(project.validate().is_err());
    }

    #[test]
    fn effect_limits_clip_lookahead_and_pitch_speed_are_validated() {
        let invalid = [
            AudioEffect::Eq3Band {
                low_db: f32::NAN,
                mid_db: 0.0,
                high_db: 0.0,
            },
            AudioEffect::Eq3Band {
                low_db: 25.0,
                mid_db: 0.0,
                high_db: 0.0,
            },
            AudioEffect::Compressor {
                threshold_db: f32::INFINITY,
                ratio: 2.0,
                attack_ms: 10.0,
                release_ms: 50.0,
            },
            AudioEffect::Compressor {
                threshold_db: -20.0,
                ratio: 0.5,
                attack_ms: 10.0,
                release_ms: 50.0,
            },
            AudioEffect::NoiseGate {
                threshold_db: -20.0,
                reduction_db: 101.0,
                attack_ms: 1.0,
                release_ms: 20.0,
            },
            AudioEffect::PeakLimiter {
                ceiling_dbfs: 0.1,
                release_ms: 50.0,
                lookahead_ms: 0,
            },
            AudioEffect::PeakLimiter {
                ceiling_dbfs: -1.0,
                release_ms: 50.0,
                lookahead_ms: 26,
            },
        ];
        for effect in invalid {
            assert!(effect.validate().is_err(), "{effect:?}");
        }
        let mut project = audio_project(1.0, AudioTimeStretch::Varispeed);
        {
            let track = project.track_mut(0).unwrap();
            track.audio_effects = vec![
                AudioEffect::Eq3Band {
                    low_db: 0.0,
                    mid_db: 0.0,
                    high_db: 0.0,
                };
                MAX_AUDIO_EFFECTS + 1
            ];
        }
        assert!(project.validate().is_err());
        project
            .track_mut(0)
            .unwrap()
            .audio_effects
            .truncate(MAX_AUDIO_EFFECTS);
        assert!(project.validate().is_ok());

        let limiter = AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 1,
        };
        project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects = vec![limiter];
        assert!(project.validate().is_err());
        project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects = vec![AudioEffect::PeakLimiter {
            ceiling_dbfs: -1.0,
            release_ms: 50.0,
            lookahead_ms: 0,
        }];
        assert!(project.validate().is_ok());

        let clipped_effects = project
            .track_mut(0)
            .unwrap()
            .clip_mut(0)
            .unwrap()
            .audio
            .effects
            .len();
        assert_eq!(clipped_effects, 1);
        for (speed, valid) in [(0.125, true), (8.0, true), (0.124, false), (8.001, false)] {
            let mut project = audio_project(speed, AudioTimeStretch::PitchPreserved);
            project
                .track_mut(0)
                .unwrap()
                .clip_mut(0)
                .unwrap()
                .audio
                .effects
                .clear();
            assert_eq!(project.validate().is_ok(), valid, "speed {speed}");
        }
    }

    #[test]
    fn new_property_changes_round_trip_through_json() -> Result<(), serde_json::Error> {
        let changes = vec![
            PropertyChange::ClipAudioEffects {
                clip_id: ClipId::from("c"),
                value: vec![AudioEffect::Compressor {
                    threshold_db: -18.0,
                    ratio: 4.0,
                    attack_ms: 5.0,
                    release_ms: 80.0,
                }],
            },
            PropertyChange::AudioTimeStretch {
                clip_id: ClipId::from("c"),
                value: AudioTimeStretch::PitchPreserved,
            },
            PropertyChange::TrackAudioEffects {
                track_id: TrackId::from("audio"),
                value: vec![AudioEffect::Eq3Band {
                    low_db: 1.0,
                    mid_db: -1.0,
                    high_db: 2.0,
                }],
            },
            PropertyChange::TrackDucking {
                track_id: TrackId::from("audio"),
                value: Some(duck(&TrackId::from("voice"))),
            },
            PropertyChange::AudioMaster {
                value: AudioMaster {
                    gain_db: -2.0,
                    true_peak_dbtp: Some(-1.0),
                },
            },
        ];
        let json = serde_json::to_string(&changes)?;
        let decoded: Vec<PropertyChange> = serde_json::from_str(&json)?;
        assert_eq!(decoded, changes);
        Ok(())
    }
}
