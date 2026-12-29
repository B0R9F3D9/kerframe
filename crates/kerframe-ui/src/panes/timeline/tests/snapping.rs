use super::*;

#[test]
fn move_snap_keeps_zero_with_playhead_and_end_marker_nearby()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    let program = move_program(
        Arc::new(ProjectSnapshot::new(1, move_project())),
        &tokens,
        &TimelineViewport::new(0, 10_000_000, bounds.width)?,
        &cache,
        &BTreeSet::new(),
        vec![Marker::new(MarkerId::from("end"), 2_040_000, "end")],
        50_000,
    );
    for x in [1.0, 80.0, 81.0] {
        let mut state = TimelineState::default();
        move_press(&program, &mut state, bounds, point_at(bounds, 180.0, 50.0)).ok_or("press")?;
        let at = point_at(bounds, x, 50.0);
        move_move(&program, &mut state, bounds, at).ok_or("drag")?;
        let (message, _) = move_release(&program, &mut state, bounds, at).ok_or("release")?;
        assert!(
            matches!(
                message,
                Some(TestAction::Move {
                    timeline_start: 0,
                    ..
                })
            ),
            "{message:?} at {x}"
        );
    }
    Ok(())
}

#[test]
fn move_snap_prefers_free_side_of_neighbor_for_short_clips()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let cache = canvas::Cache::new();
    let bounds = move_bounds();
    for cross_track in [false, true] {
        let mut project = Project::new(CanvasSettings::default());
        let mut source = vec![("a", 1_000_000, 40_000)];
        let neighbor = ("b", 2_000_000, 1_000_000);
        if !cross_track {
            source.push(neighbor);
        }
        project.push_track(text_track("t1", &source));
        if cross_track {
            project.push_track(text_track("t2", &[neighbor]));
        }
        let program = move_program(
            Arc::new(ProjectSnapshot::new(1, project)),
            &tokens,
            &TimelineViewport::new(0, 10_000_000, bounds.width)?,
            &cache,
            &BTreeSet::new(),
            vec![],
            0,
        );
        for (x, expected) in [
            (200.0, 1_960_000),
            (202.0, 1_960_000),
            (298.0, 3_000_000),
            (300.0, 3_000_000),
        ] {
            let mut state = TimelineState::default();
            move_press(&program, &mut state, bounds, point_at(bounds, 102.0, 50.0))
                .ok_or("press")?;
            let at = point_at(bounds, x, if cross_track { 106.0 } else { 50.0 });
            move_move(&program, &mut state, bounds, at).ok_or("drag")?;
            let (message, _) = move_release(&program, &mut state, bounds, at).ok_or("release")?;
            assert!(
                matches!(message, Some(TestAction::Move { timeline_start, .. }) if timeline_start == expected),
                "{message:?} at {x}"
            );
        }
    }
    Ok(())
}

#[test]
fn clip_move_snaps_edges_playhead_markers_and_pixel_radius()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let project = snap_project();
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project,
                markers: &[Marker],
                playhead: TimeUs,
                proposed: TimeUs,
                duration: TimeUs| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            markers,
            playhead,
            &id,
            i128::from(proposed),
            duration,
            threshold_radius,
            &viewport,
            1.0,
        )
    };

    let (start, snap_info) = snap(&project, &[], 0, 3_940_000, 500_000);
    assert_eq!(start, 4_000_000);
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

    let (start, snap_info) = snap(&project, &[], 0, 3_550_000, 500_000);
    assert_eq!(start, 3_500_000, "end edge snaps to the other clip start");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(4_000_000));

    let (start, snap_info) = snap(&project, &[], 0, 3_900_000, 500_000);
    assert_eq!(start, 3_900_000, "outside pixel radius keeps raw position");
    assert!(snap_info.is_none());

    let (start, snap_info) = snap(&project, &[], 1_000_000, 1_060_000, 200_000);
    assert_eq!(start, 1_000_000, "start edge snaps to playhead");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(1_000_000));

    let markers = vec![Marker::new(MarkerId::from("m1"), 2_500_000, "marker")];
    let (start, snap_info) = snap(&project, &markers, 0, 2_460_000, 100_000);
    assert_eq!(start, 2_500_000, "marker is a snap target");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(2_500_000));
    Ok(())
}

#[test]
fn clip_move_snaps_other_keyframes_and_ignores_own_keyframe_and_end()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project, proposed: TimeUs, duration: TimeUs| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            &[],
            0,
            &id,
            i128::from(proposed),
            duration,
            threshold_radius,
            &viewport,
            1.0,
        )
    };
    let keyed = keyed_project()?;
    let (start, snap_info) = snap(&keyed, 6_460_000, 100_000);
    assert_eq!(start, 6_500_000, "other clip keyframe is a snap target");
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(6_500_000));

    let mut bare = Project::new(CanvasSettings::default());
    let mut own_clip = Clip::new_text(
        ClipId::from("drag"),
        TextClipData::plain("drag"),
        0,
        2_000_000,
    );
    own_clip.transform.position = Animated::Keyframed(vec![Keyframe::new(
        1_500_000,
        Vec2::new(0.0, 0.0),
        Interpolation::Linear,
    )]);
    let mut own_track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "t1");
    own_track.clips.push(Arc::new(own_clip));
    bare.push_track(own_track);
    let (start, snap_info) = snap(&bare, 1_980_000, 100_000);
    assert_eq!(
        start, 1_980_000,
        "dragged clip must not self-snap to its old end"
    );
    assert!(snap_info.is_none());
    let (start, snap_info) = snap(&bare, 1_470_000, 100_000);
    assert_eq!(
        start, 1_470_000,
        "dragged clip must not self-snap to its own keyframe"
    );
    assert!(snap_info.is_none());
    Ok(())
}

#[test]
fn clip_move_clamps_timeline_extremes_and_scales_pixel_radius()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let project = snap_project();
    let id = ClipId::from("drag");
    let threshold_radius = move_drag::SNAP_RADIUS_PX;
    let target = text_track("empty", &[]);
    let snap = |project: &Project,
                playhead: TimeUs,
                proposed: TimeUs,
                duration: TimeUs,
                radius: f32,
                scale: f32| {
        move_drag::snap_clip_move_start(
            project,
            &target,
            &[],
            playhead,
            &id,
            i128::from(proposed),
            duration,
            radius,
            &viewport,
            scale,
        )
    };
    let bare = Project::new(CanvasSettings::default());
    let (start, snap_info) = snap(&bare, 8_000_000, -500_000, 500_000, threshold_radius, 1.0);
    assert_eq!(start, 0, "negative proposed start clamps to zero");
    assert!(snap_info.is_none());
    let max_start = TimeUs::MAX - 1_000_000;
    let (start, snap_info) = snap(
        &bare,
        8_000_000,
        TimeUs::MAX,
        1_000_000,
        threshold_radius,
        1.0,
    );
    assert_eq!(
        start, max_start,
        "overflow start clamps below TimeUs::MAX - duration"
    );
    assert!(snap_info.is_none());
    assert_eq!(start.checked_add(1_000_000), Some(TimeUs::MAX));
    let (start, snap_info) = snap(
        &bare,
        TimeUs::MAX,
        max_start - 50_000,
        1_000_000,
        threshold_radius,
        1.0,
    );
    assert_eq!(
        start, max_start,
        "end snap to playhead near TimeUs::MAX stays valid"
    );
    assert_eq!(snap_info.map(|snap| snap.time_us), Some(TimeUs::MAX));

    let (_, scaled_small) = snap(&project, 0, 3_900_000, 500_000, threshold_radius, 0.5);
    assert!(
        scaled_small.is_none(),
        "half ui_scale halves the pixel radius"
    );
    let (start, scaled_large) = snap(&project, 0, 3_900_000, 500_000, threshold_radius, 2.0);
    assert_eq!(start, 4_000_000, "double ui_scale doubles the pixel radius");
    assert!(scaled_large.is_some());
    Ok(())
}

#[test]
fn move_tool_snaps_to_marker_shows_candidate_and_clears_on_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let snapshot = Arc::new(ProjectSnapshot::new(1, move_project()));
    let viewport = TimelineViewport::new(0, 10_000_000, 1000.0)?;
    let cache = canvas::Cache::new();
    let locked = BTreeSet::new();
    let program = move_program(
        Arc::clone(&snapshot),
        &tokens,
        &viewport,
        &cache,
        &locked,
        vec![Marker::new(MarkerId::from("m1"), 2_000_000, "marker")],
        0,
    );
    let bounds = move_bounds();
    let mut state = TimelineState::default();
    let _ = move_press(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("marker press")?;
    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 212.0, 50.0))
        .ok_or("marker move")?;
    assert_eq!(message, None);
    assert_move_preview(
        &program,
        &PreviewOverride {
            video_fade: None,
            group: Vec::new(),
            trim: None,
            clip_id: ClipId::from("a"),
            source_start: 1_000_000,
            target_track_id: TrackId::from("t1"),
            timeline_start: 2_000_000,
            position: None,
            scale: None,
            rotation: None,
            crop: None,
            fit: None,
        },
    );
    let drag = state.clip_drag.as_ref().ok_or("marker drag")?;
    let candidate = drag.candidate.as_ref().ok_or("marker candidate")?;
    assert_eq!(candidate.timeline_start, 2_000_000);
    assert_eq!(candidate.snap.map(|snap| snap.time_us), Some(2_000_000));

    let (message, _) = move_move(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
        .ok_or("return to original move")?;
    assert_eq!(message, None);
    assert_no_move_preview(&program);
    let (message, status) =
        move_release(&program, &mut state, bounds, point_at(bounds, 120.0, 50.0))
            .ok_or("noop release")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_no_move_preview(&program);
    assert!(state.clip_drag.is_none());
    Ok(())
}
