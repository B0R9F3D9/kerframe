use super::*;
use kerframe_core::{
    Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioEffect,
    AudioStreamInfo, Effect, EffectId, EffectKind, Keyframe, Vec2,
};

fn paste_mixed_project() -> Project {
    let asset_id = AssetId::from("av");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Video,
        "av.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut source_track = Track::new(TrackId::from("tv1"), TrackKind::Video, "V1");
    let mut source = Clip::new_media(ClipId::from("src"), asset_id.clone(), 0, 0, 2_000_000);
    source.transform.opacity = Animated::Static(0.4);
    source.transform.scale = Animated::Static(1.5);
    source.video_fade_in_us = 100_000;
    source.effects.push(Effect::new(
        EffectId::from("grade"),
        EffectKind::color_grade(),
    ));
    source.audio.volume = Animated::Static(0.5);
    source.audio.pan = 0.2;
    source.audio.fade_in_us = 100_000;
    source.audio.fade_out_us = 200_000;
    source.audio.channel_mode = AudioChannelMode::MonoMix;
    source.audio.effects.push(AudioEffect::Eq3Band {
        low_db: 1.0,
        mid_db: 2.0,
        high_db: 3.0,
    });
    source_track.push_clip(source);
    project.push_track(source_track);
    let mut visual_track = Track::new(TrackId::from("tv2"), TrackKind::Video, "V2");
    visual_track.push_clip(Clip::new_media(
        ClipId::from("vtarget"),
        asset_id.clone(),
        0,
        0,
        2_000_000,
    ));
    project.push_track(visual_track);
    let mut audio_track = Track::new(TrackId::from("ta1"), TrackKind::Audio, "A1");
    let mut atarget = Clip::new_media(ClipId::from("atarget"), asset_id, 0, 0, 2_000_000);
    atarget.audio.volume = Animated::Static(0.8);
    atarget.audio.pan = -0.35;
    atarget.audio.fade_in_us = 50_000;
    atarget.audio.fade_out_us = 75_000;
    atarget.audio.channel_mode = AudioChannelMode::RightOnly;
    atarget.audio.effects.push(AudioEffect::Eq3Band {
        low_db: -4.0,
        mid_db: -1.0,
        high_db: 2.0,
    });
    audio_track.push_clip(atarget);
    project.push_track(audio_track);
    project
}

fn video_animation_asset() -> Asset {
    Asset::new(
        AssetId::from("video"),
        AssetKind::Video,
        "video.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    )
}

fn audio_animation_asset() -> Asset {
    Asset::new(
        AssetId::from("audio"),
        AssetKind::Audio,
        "audio.wav",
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
    )
}

fn animation_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(video_animation_asset());
    project.insert_asset(audio_animation_asset());
    let source_effect = Effect::new(
        EffectId::from("blur"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Keyframed(vec![
                Keyframe::new(0, 10.0, Default::default()),
                Keyframe::new(2_000_000, 50.0, Default::default()),
            ]),
        },
    );
    let mut video_track = Track::new(TrackId::from("tv"), TrackKind::Video, "V1");
    let mut vsource = Clip::new_media(
        ClipId::from("vsource"),
        AssetId::from("video"),
        0,
        0,
        4_000_000,
    );
    vsource.transform.opacity = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 1.0, Default::default()),
    ]);
    vsource.transform.position = Animated::Keyframed(vec![
        Keyframe::new(0, Vec2::ZERO, Default::default()),
        Keyframe::new(2_000_000, Vec2::new(2.0, -2.0), Default::default()),
    ]);
    vsource.layer_params.corner_radius = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 0.5, Default::default()),
    ]);
    vsource.layer_params.border_width = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 0.4, Default::default()),
    ]);
    vsource.effects.push(source_effect);
    video_track.push_clip(vsource);
    video_track.push_clip(Clip::new_media(
        ClipId::from("vshort"),
        AssetId::from("video"),
        5_000_000,
        0,
        1_000_000,
    ));
    project.push_track(video_track);
    let mut audio_track = Track::new(TrackId::from("ta"), TrackKind::Audio, "A1");
    let mut asource = Clip::new_media(
        ClipId::from("asource"),
        AssetId::from("audio"),
        0,
        0,
        4_000_000,
    );
    asource.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 1.0, Default::default()),
    ]);
    asource.audio.effects.push(AudioEffect::Eq3Band {
        low_db: 1.0,
        mid_db: 2.0,
        high_db: 3.0,
    });
    audio_track.push_clip(asource);
    audio_track.push_clip(Clip::new_media(
        ClipId::from("ashort"),
        AssetId::from("audio"),
        5_000_000,
        0,
        1_000_000,
    ));
    project.push_track(audio_track);
    project
}

fn copy_paste_attributes(app: &mut App, source: &str, target: &str) -> bool {
    app.selected_clips = BTreeSet::from([ClipId::from(source)]);
    app.selection_anchor = Some(ClipId::from(source));
    if !app.copy_clip_attributes() {
        return false;
    }
    app.selected_clips = BTreeSet::from([ClipId::from(target)]);
    app.selection_anchor = Some(ClipId::from(target));
    app.paste_clip_attributes()
}

#[test]
fn single_command_paste_attributes_breaks_series_on_both_sides()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, PropertyChange};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 2_000_000), ("b", 3_000_000, 2_000_000)],
    );
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        Arc::make_mut(&mut track.clips[0]).transform.opacity = Animated::Static(0.4);
        Arc::make_mut(&mut track.clips[1]).transform.opacity = Animated::Static(0.8);
    }
    let mut app = test_app_with_project(project)?;
    let opacity = |app: &App, id: &str| {
        app.snapshot()
            .project()
            .find_clip(&ClipId::from(id))
            .map(|(_, _, clip)| clip.transform.opacity.clone())
    };
    // Start a keyboard/inspector series on the paste target.
    let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
        clip_id: ClipId::from("b"),
        value: 0.6,
    })));
    assert_eq!(app.engine.undo_depth(), 1);
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.selection_anchor = Some(ClipId::from("a"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("b")]);
    app.selection_anchor = Some(ClipId::from("b"));
    // Only opacity differs between a and b, so Paste Attributes is a single SetProperty.
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
    // A following property edit must not merge into the paste gesture either.
    let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
        clip_id: ClipId::from("b"),
        value: 0.2,
    })));
    assert_eq!(app.engine.undo_depth(), 3);
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.6)));
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.8)));
    Ok(())
}

#[test]
fn paste_attributes_adapts_animated_effects_and_masks_to_short_target()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, Effect, EffectId, EffectKind, Keyframe, Mask, MaskKind, Vec2};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("source", 0, 4_000_000), ("short", 5_000_000, 1_000_000)],
    );
    let source_effect = {
        let mut effect = Effect::new(
            EffectId::from("blur"),
            EffectKind::DualKawaseBlur {
                radius: Animated::Keyframed(vec![
                    Keyframe::new(0, 10.0, Default::default()),
                    Keyframe::new(2_000_000, 100.0, Default::default()),
                    Keyframe::new(4_000_000, 200.0, Default::default()),
                ]),
            },
        );
        effect.mask = Some(Mask {
            kind: MaskKind::Ellipse,
            center: Animated::Keyframed(vec![
                Keyframe::new(0, Vec2::new(0.0, 0.0), Default::default()),
                Keyframe::new(2_000_000, Vec2::new(0.5, -0.5), Default::default()),
                Keyframe::new(4_000_000, Vec2::new(-0.5, 0.5), Default::default()),
            ]),
            size: Animated::Keyframed(vec![
                Keyframe::new(0, Vec2::new(0.5, 0.5), Default::default()),
                Keyframe::new(2_000_000, Vec2::new(1.0, 1.0), Default::default()),
            ]),
            rotation_deg: Animated::Keyframed(vec![
                Keyframe::new(0, 0.0, Default::default()),
                Keyframe::new(2_000_000, 90.0, Default::default()),
            ]),
            feather: Animated::Keyframed(vec![
                Keyframe::new(0, 0.0, Default::default()),
                Keyframe::new(2_000_000, 1.0, Default::default()),
            ]),
            invert: true,
        });
        effect
    };
    Arc::make_mut(&mut project.timeline.tracks[0]).clips[0] = Arc::new(Clip {
        effects: vec![source_effect.clone()],
        ..(*Arc::make_mut(&mut project.timeline.tracks[0]).clips[0]).clone()
    });
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("source")]);
    app.selection_anchor = Some(ClipId::from("source"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("short")]);
    app.selection_anchor = Some(ClipId::from("short"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    let snapshot = app.snapshot();
    let short = snapshot
        .project()
        .find_clip(&ClipId::from("short"))
        .ok_or("short target")?
        .2;
    assert_eq!(short.effects.len(), 1);
    let expected = source_effect.trimmed_to_duration(1_000_000);
    assert_eq!(short.effects[0].kind, expected.kind);
    assert_eq!(short.effects[0].mask, expected.mask);
    assert_ne!(short.effects[0].id, source_effect.id);
    let radius = match &short.effects[0].kind {
        EffectKind::DualKawaseBlur { radius } => radius.clone(),
        other => panic!("unexpected effect {other:?}"),
    };
    let Animated::Keyframed(keys) = radius else {
        panic!("expected trimmed keyframes");
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].time_us, 0);
    assert_eq!(keys[1].time_us, 1_000_000);
    assert!((keys[1].value - 55.0).abs() < 1e-4);
    let mask = short.effects[0].mask.as_ref().ok_or("trimmed mask")?;
    let Animated::Keyframed(rotation) = &mask.rotation_deg else {
        panic!("expected mask rotation keys");
    };
    assert_eq!(rotation.last().map(|key| key.time_us), Some(1_000_000));
    assert!((rotation[1].value - 45.0).abs() < 1e-4);
    app.undo()?;
    let snapshot = app.snapshot();
    let short = snapshot
        .project()
        .find_clip(&ClipId::from("short"))
        .ok_or("short after undo")?
        .2;
    assert!(short.effects.is_empty());
    Ok(())
}

#[test]
fn paste_attributes_mixed_selection_applies_visual_to_visual_and_audio_to_audio_only()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(paste_mixed_project())?;
    app.selected_clips = BTreeSet::from([ClipId::from("src")]);
    app.selection_anchor = Some(ClipId::from("src"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("vtarget"), ClipId::from("atarget")]);
    app.selection_anchor = Some(ClipId::from("vtarget"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let vtarget = snapshot
        .project()
        .find_clip(&ClipId::from("vtarget"))
        .ok_or("vtarget")?
        .2;
    assert_eq!(vtarget.transform.opacity, Animated::Static(0.4));
    assert_eq!(vtarget.transform.scale, Animated::Static(1.5));
    assert_eq!(vtarget.video_fade_in_us, 100_000);
    assert_eq!(vtarget.effects.len(), 1);
    assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
    assert_eq!(vtarget.audio.pan, 0.0);
    assert_eq!(vtarget.audio.channel_mode, AudioChannelMode::Stereo);
    assert!(vtarget.audio.effects.is_empty());
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget")?
        .2;
    assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
    assert_eq!(atarget.transform.scale, Animated::Static(1.0));
    assert_eq!(atarget.video_fade_in_us, 0);
    assert!(atarget.effects.is_empty());
    assert_eq!(atarget.audio.volume, Animated::Static(0.8));
    assert_eq!(atarget.audio.pan, -0.35);
    assert_eq!(
        (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
        (50_000, 75_000)
    );
    assert_eq!(atarget.audio.channel_mode, AudioChannelMode::RightOnly);
    assert_eq!(
        atarget.audio.effects,
        vec![AudioEffect::Eq3Band {
            low_db: -4.0,
            mid_db: -1.0,
            high_db: 2.0,
        }]
    );
    app.undo()?;
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("vtarget"))
            .ok_or("vtarget undo")?
            .2
            .transform
            .opacity,
        Animated::Static(1.0)
    );
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("atarget"))
            .ok_or("atarget undo")?
            .2
            .audio
            .volume,
        Animated::Static(0.8)
    );
    Ok(())
}

#[test]
fn paste_attributes_skips_incompatible_pitch_preserved_for_reverse_freeze_and_speed()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, AudioTimeStretch,
        TimeRemap,
    };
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
    let mut source = Clip::new_media(ClipId::from("pitch"), asset_id.clone(), 0, 0, 2_000_000);
    source.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    source.source_in = 0;
    source.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    source.audio.volume = Animated::Static(0.7);
    track.push_clip(source);
    for (id, start, time_remap) in [
        (
            "reverse",
            3_000_000,
            TimeRemap::Constant {
                speed: 2.0,
                reverse: true,
            },
        ),
        (
            "freeze",
            6_000_000,
            TimeRemap::FreezeFrame {
                source_time_us: 1_000_000,
            },
        ),
        (
            "fast",
            9_000_000,
            TimeRemap::Constant {
                speed: 10.0,
                reverse: false,
            },
        ),
    ] {
        let mut target = Clip::new_media(ClipId::from(id), asset_id.clone(), start, 0, 1_000_000);
        target.time_remap = time_remap;
        assert_eq!(target.audio.time_stretch, AudioTimeStretch::Varispeed);
        track.push_clip(target);
    }
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("pitch")]);
    app.selection_anchor = Some(ClipId::from("pitch"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([
        ClipId::from("reverse"),
        ClipId::from("freeze"),
        ClipId::from("fast"),
    ]);
    app.selection_anchor = Some(ClipId::from("reverse"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    for id in ["reverse", "freeze", "fast"] {
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from(id))
            .ok_or("target clip")?
            .2;
        assert_eq!(clip.audio.volume, Animated::Static(0.7));
        assert_eq!(clip.audio.time_stretch, AudioTimeStretch::Varispeed);
    }
    app.undo()?;
    let snapshot = app.snapshot();
    for id in ["reverse", "freeze", "fast"] {
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from(id))
            .ok_or("target undo clip")?
            .2;
        assert_eq!(clip.audio.volume, Animated::Static(1.0));
    }
    Ok(())
}

#[test]
fn paste_attributes_audio_source_to_audio_target_copies_audio_only()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioEffect,
        AudioStreamInfo,
    };
    let asset_id = AssetId::from("av");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Video,
        "av.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "A1");
    let mut source = Clip::new_media(ClipId::from("asrc"), asset_id.clone(), 0, 0, 2_000_000);
    source.audio.volume = Animated::Static(0.6);
    source.audio.pan = -0.3;
    source.audio.fade_in_us = 120_000;
    source.audio.fade_out_us = 180_000;
    source.audio.channel_mode = AudioChannelMode::LeftOnly;
    source.audio.effects.push(AudioEffect::Eq3Band {
        low_db: -2.0,
        mid_db: 1.5,
        high_db: 4.0,
    });
    audio_track.push_clip(source);
    audio_track.push_clip(Clip::new_media(
        ClipId::from("atarget"),
        asset_id.clone(),
        3_000_000,
        0,
        2_000_000,
    ));
    project.push_track(audio_track);
    let mut video_track = Track::new(TrackId::from("video"), TrackKind::Video, "V1");
    let mut vtarget = Clip::new_media(ClipId::from("vtarget"), asset_id, 0, 0, 2_000_000);
    vtarget.transform.opacity = Animated::Static(1.0);
    video_track.push_clip(vtarget);
    project.push_track(video_track);

    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("asrc")]);
    app.selection_anchor = Some(ClipId::from("asrc"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("atarget"), ClipId::from("vtarget")]);
    app.selection_anchor = Some(ClipId::from("atarget"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget")?
        .2;
    assert_eq!(atarget.audio.volume, Animated::Static(0.6));
    assert_eq!(atarget.audio.pan, -0.3);
    assert_eq!(
        (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
        (120_000, 180_000)
    );
    assert_eq!(atarget.audio.channel_mode, AudioChannelMode::LeftOnly);
    assert_eq!(atarget.audio.effects.len(), 1);
    assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
    assert!(atarget.effects.is_empty());
    let vtarget = snapshot
        .project()
        .find_clip(&ClipId::from("vtarget"))
        .ok_or("vtarget")?
        .2;
    assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
    assert_eq!(vtarget.audio.pan, 0.0);
    assert!(vtarget.audio.effects.is_empty());
    app.undo()?;
    let snapshot = app.snapshot();
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget undo")?
        .2;
    assert_eq!(atarget.audio.volume, Animated::Static(1.0));
    Ok(())
}

#[test]
fn paste_attributes_trims_video_animation_keyframes() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(animation_project())?;
    assert!(copy_paste_attributes(&mut app, "vsource", "vshort"));
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    let expected_effect = Effect::new(
        EffectId::from("blur"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Keyframed(vec![
                Keyframe::new(0, 10.0, Default::default()),
                Keyframe::new(2_000_000, 50.0, Default::default()),
            ]),
        },
    )
    .trimmed_to_duration(1_000_000);
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("vshort"))
        .ok_or("vshort")?
        .2;
    let Animated::Keyframed(opacity) = &clip.transform.opacity else {
        panic!("expected trimmed opacity keyframes");
    };
    assert_eq!(opacity.len(), 2);
    assert_eq!(opacity[0].time_us, 0);
    assert_eq!(opacity[1].time_us, 1_000_000);
    assert!((opacity[0].value - 0.0).abs() < 1e-6);
    assert!((opacity[1].value - 0.5).abs() < 1e-6);
    let Animated::Keyframed(position) = &clip.transform.position else {
        panic!("expected trimmed position keyframes");
    };
    assert_eq!(position.len(), 2);
    assert_eq!(position[1].time_us, 1_000_000);
    assert!((position[1].value.x - 1.0).abs() < 1e-6);
    assert!((position[1].value.y + 1.0).abs() < 1e-6);
    let Animated::Keyframed(corner) = &clip.layer_params.corner_radius else {
        panic!("expected trimmed corner radius keyframes");
    };
    assert_eq!(corner.len(), 2);
    assert_eq!(corner[1].time_us, 1_000_000);
    assert!((corner[1].value - 0.25).abs() < 1e-6);
    let Animated::Keyframed(border) = &clip.layer_params.border_width else {
        panic!("expected trimmed border width keyframes");
    };
    assert_eq!(border.len(), 2);
    assert_eq!(border[1].time_us, 1_000_000);
    assert!((border[1].value - 0.2).abs() < 1e-6);
    assert_eq!(clip.effects.len(), 1);
    assert_eq!(clip.effects[0].kind, expected_effect.kind);
    assert_ne!(clip.effects[0].id, EffectId::from("blur"));
    Ok(())
}

#[test]
fn paste_attributes_repeated_video_paste_is_noop_and_undo_restores()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(animation_project())?;
    assert!(copy_paste_attributes(&mut app, "vsource", "vshort"));
    let pasted_effect_id = {
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("vshort"))
            .ok_or("vshort")?
            .2;
        clip.effects[0].id.clone()
    };
    let revision = app.snapshot().revision();
    let before = app.snapshot().project().clone();
    assert!(
        !app.paste_clip_attributes(),
        "repeated paste of adapted attributes must be a no-op"
    );
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().project(), &before);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("vshort"))
            .ok_or("vshort after repeat")?
            .2
            .effects[0]
            .id,
        pasted_effect_id
    );
    app.undo()?;
    assert_eq!(app.engine.undo_depth(), 0);
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("vshort"))
        .ok_or("vshort after undo")?
        .2;
    assert_eq!(clip.transform.opacity, Animated::Static(1.0));
    assert_eq!(clip.transform.position, Animated::Static(Vec2::ZERO));
    assert_eq!(clip.layer_params.corner_radius, Animated::Static(0.0));
    assert_eq!(clip.layer_params.border_width, Animated::Static(0.0));
    assert!(clip.effects.is_empty());
    Ok(())
}

#[test]
fn paste_attributes_trims_audio_animation_and_repeated_paste_is_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(animation_project())?;
    assert!(copy_paste_attributes(&mut app, "asource", "ashort"));
    assert_eq!(app.engine.undo_depth(), 1);
    {
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("ashort"))
            .ok_or("ashort")?
            .2;
        let Animated::Keyframed(volume) = &clip.audio.volume else {
            panic!("expected trimmed volume keyframes");
        };
        assert_eq!(volume.len(), 2);
        assert_eq!(volume[0].time_us, 0);
        assert_eq!(volume[1].time_us, 1_000_000);
        assert!((volume[0].value - 0.0).abs() < 1e-6);
        assert!((volume[1].value - 0.5).abs() < 1e-6);
        assert_eq!(clip.audio.effects.len(), 1);
    }
    let revision = app.snapshot().revision();
    let before = app.snapshot().project().clone();
    assert!(!app.paste_clip_attributes());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().project(), &before);
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("ashort"))
        .ok_or("ashort after undo")?
        .2;
    assert_eq!(clip.audio.volume, Animated::Static(1.0));
    assert!(clip.audio.effects.is_empty());
    Ok(())
}
