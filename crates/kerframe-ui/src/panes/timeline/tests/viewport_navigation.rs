use super::*;

#[test]
fn trackpad_uses_only_the_dominant_axis_per_event() {
    use iced::mouse::ScrollDelta::{Lines, Pixels};
    let pixels = |x, y| wheel_parameters(Pixels { x, y });
    for sign in [-1.0, 1.0] {
        let delta = 80.0 * sign;
        assert_eq!(pixels(delta, -3.0), (delta, 1.0));
        let vertical = pixels(0.0, delta);
        assert_ne!(vertical.1, 1.0);
        assert_eq!(pixels(3.0, delta), vertical);
        assert_eq!(pixels(-delta, delta), vertical);
        assert_eq!(pixels(delta, f32::NAN), (delta, 1.0));
        assert_eq!(pixels(f32::INFINITY, delta), vertical);
    }
    assert_eq!(pixels(0.0, 0.0), (0.0, 1.0));
    let (dx, zoom) = wheel_parameters(Lines { x: 1.0, y: 1.0 });
    assert_ne!(dx, 0.0);
    assert!(zoom > 1.0);
}

#[test]
fn short_clip_labels_fit_a_single_line() {
    assert_eq!(timeline_label("B1_split_5005000", 5.0, 1.0), None);
    assert_eq!(
        timeline_label("B1_split_5005000", 58.0, 2.0).as_deref(),
        Some("B1…")
    );
    assert_eq!(timeline_label("Track", 90.0, 1.0).as_deref(), Some("Track"));
    assert_eq!(
        timeline_label("abc\ndef", 90.0, 1.0).as_deref(),
        Some("ab…")
    );
}

#[test]
fn ruler_labels_keep_spacing_across_resize_zoom_and_ui_scale() -> Result<(), TimelineError> {
    for (span, width, scale, step) in [
        (10_000_000, 320.0, 1.0, 5_000_000),
        (10_000_000, 478.0, 1.0, 2_500_000),
        (10_000_000, 800.0, 1.0, 2_000_000),
        (10_000_000, 1000.0, 1.0, 1_000_000),
        (10_000_000, 1000.0, 2.0, 2_000_000),
        (100_000, 1000.0, 1.0, 10_000),
        (3_600_000_000, 800.0, 1.0, 600_000_000),
    ] {
        let viewport = TimelineViewport::new(125_000, 125_000 + span, width)?;
        assert_eq!(ruler_step_us(&viewport, scale), step);
        assert!(viewport.time_to_x(125_000 + step) >= 96.0 * scale);
    }
    Ok(())
}

#[test]
fn visible_clips_uses_partition_point_and_returns_only_intersections() {
    let track = track_with_clips(1_000);
    let visible = visible_clips(&track, 100_250_000, 101_500_000);
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0].id, ClipId::from("clip-100"));
    assert_eq!(visible[1].id, ClipId::from("clip-101"));
    assert!(visible_clips(&track, 10_000, 10_000).is_empty());
    assert!(visible_clips(&track, 1_000_000_000, 1_000_100_000).is_empty());
}

#[test]
fn viewport_clamps_extreme_navigation_and_keeps_long_project_anchor() -> Result<(), TimelineError> {
    let edge = TimelineViewport::new(TimeUs::MAX - 10_000_000, TimeUs::MAX, 478.0)?;
    assert_eq!(edge.pan(1), edge);
    assert_eq!(edge.pan(TimeUs::MIN).start_us, 0);
    assert_eq!(edge.zoom_at(239.0, 0.5).end_us, TimeUs::MAX);
    assert_eq!(edge.zoom_at(0.0, 1e-310).span_us(), TimeUs::MAX);
    assert_eq!(edge.x_to_time(500.0), TimeUs::MAX);
    let long = TimelineViewport::new(0, 360_000_000_000, 1198.0)?;
    let zoomed = long.zoom_at(940.25, 4.0);
    assert!(long.x_to_time(940.25).abs_diff(zoomed.x_to_time(940.25)) <= 1);
    Ok(())
}

#[test]
fn viewport_zoom_and_pan_preserve_anchor_and_clamp_zero() -> Result<(), Box<dyn std::error::Error>>
{
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    assert_eq!(viewport.time_to_x(5_000_000), 500.0);
    assert_eq!(viewport.x_to_time(500.0), 5_000_000);
    let zoomed = viewport.zoom_at(250.0, 2.0);
    assert_eq!(zoomed.span_us(), 5_000_000);
    assert_eq!(zoomed.x_to_time(250.0), viewport.x_to_time(250.0));
    assert_eq!(zoomed.pan(-9_000_000).start_us, 0);
    assert_eq!(zoomed.pan(1_000_000).start_us, zoomed.start_us + 1_000_000);
    assert!(TimelineViewport::new(10, 10, 100.0).is_err());
    Ok(())
}

#[test]
fn viewport_and_snap_keep_precision_on_long_timelines_and_ntsc()
-> Result<(), Box<dyn std::error::Error>> {
    let viewport = TimelineViewport::new(10_000_000_000, 10_010_000_000, 1_000.0)?;
    let time = 10_005_000_123;
    assert!((viewport.x_to_time(viewport.time_to_x(time)) - time).abs() <= 5);
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30_000, 1_001),
        ..CanvasSettings::default()
    });
    project.timeline.tracks.push(Arc::new(track_with_clips(1)));
    let boundary = project.canvas.fps.frame_to_us_round(30_000);
    assert_eq!(snap_time_us(&project, &[], boundary + 800, 2_000), boundary);
    Ok(())
}

#[test]
fn snapping_and_timecode_and_program_cache_clear() -> Result<(), Box<dyn std::error::Error>> {
    let track = track_with_clips(2);
    let mut project = Project::new(CanvasSettings::default());
    project.timeline.tracks.push(Arc::new(track));
    let markers = vec![Marker::new(MarkerId::from("m1"), 250_000, "marker")];
    assert_eq!(snap_time_us(&project, &markers, 505_000, 10_000), 500_000);
    assert_eq!(snap_time_us(&project, &markers, 245_000, 10_000), 250_000);
    project.timeline.markers = markers;
    assert_eq!(format_timecode_us(3_723_004_000), "01:02:03.004");
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve(
        kerframe_design::theme::DEFAULT_THEME_ID,
        &ThemeOverrides::default(),
    )?;
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let cache = canvas::Cache::new();
    let mut program = TimelineProgram::new(
        Arc::new(ProjectSnapshot::new(1, project)),
        tokens.clone(),
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    program.set_selection(Some(ClipId::from("clip-0")));
    program.update_view(
        Arc::new(ProjectSnapshot::new(
            1,
            Project::new(CanvasSettings::default()),
        )),
        tokens,
        &viewport,
    );
    program.invalidate_cache();
    Ok(())
}
#[test]
fn timeline_end_uses_latest_clip_end_and_scrub_maps_clamped_x()
-> Result<(), Box<dyn std::error::Error>> {
    let track = track_with_clips(3);
    let mut project = Project::new(CanvasSettings::default());
    project.timeline.tracks.push(Arc::new(track));
    assert_eq!(timeline_end_us(&project), 2_500_000);
    assert_eq!(timeline_end_us(&Project::new(CanvasSettings::default())), 0);
    let viewport = TimelineViewport::new(1_000_000, 3_000_000, 1_000.0)?;
    assert_eq!(scrub_time_us(&viewport, 1_000.0, 500.0), 2_000_000);
    assert_eq!(scrub_time_us(&viewport, 1_000.0, -50.0), 1_000_000);
    assert_eq!(scrub_time_us(&viewport, 1_000.0, 5_000.0), 3_000_000);
    Ok(())
}

#[test]
fn paused_timecode_does_not_schedule_self_sustaining_redraws()
-> Result<(), Box<dyn std::error::Error>> {
    let tokens = tokens_for_timeline()?;
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 240.0,
    };
    let timecode = TimecodeProgram::new(tokens, Arc::new(|| 500_000), Arc::new(|| false));
    let mut timecode_state = Default::default();
    let redraw = redraw_now_event();
    assert!(
        <TimecodeProgram as canvas::Program<TestAction>>::update(
            &timecode,
            &mut timecode_state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none(),
        "paused timecode must not schedule self-sustaining redraws"
    );
    assert!(
        <TimecodeProgram as canvas::Program<TestAction>>::update(
            &timecode,
            &mut timecode_state,
            &redraw,
            bounds,
            iced::mouse::Cursor::Unavailable,
        )
        .is_none()
    );
    Ok(())
}

#[test]
fn timeline_view_normalizes_bounds_and_zooms_around_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let bound = 10_000_000;
    let fitted = TimelineView::fit(bound);
    assert_eq!(
        fitted,
        TimelineView {
            start_us: 0,
            span_us: bound
        }
    );
    assert_eq!(
        TimelineView {
            start_us: -500_000,
            span_us: 1_000_000
        }
        .normalize(bound),
        TimelineView {
            start_us: 0,
            span_us: 1_000_000
        }
    );
    assert_eq!(
        TimelineView {
            start_us: 9_750_000,
            span_us: 1_000_000
        }
        .normalize(bound),
        TimelineView {
            start_us: 9_000_000,
            span_us: 1_000_000
        }
    );
    assert_eq!(
        TimelineView {
            start_us: 0,
            span_us: 1
        }
        .normalize(bound)
        .span_us,
        MIN_VIEW_SPAN_US
    );
    assert_eq!(
        TimelineView {
            start_us: 0,
            span_us: bound * 2
        }
        .normalize(bound),
        fitted
    );

    let zoomed = fitted.zoom_at_ratio(0.25, 2.0, bound);
    assert_eq!(
        zoomed,
        TimelineView {
            start_us: 1_250_000,
            span_us: 5_000_000
        }
    );
    let anchor_before = fitted.viewport(1_000.0).x_to_time(250.0);
    let anchor_after = zoomed.viewport(1_000.0).x_to_time(250.0);
    assert!((anchor_before - anchor_after).abs() <= 1);

    let center = fitted.zoom_center(2.0, bound);
    assert_eq!(
        center,
        TimelineView {
            start_us: 2_500_000,
            span_us: 5_000_000
        }
    );
    let minimum = fitted.zoom_center(1_000.0, bound);
    assert_eq!(minimum.span_us, MIN_VIEW_SPAN_US);
    assert!(minimum.start_us >= 0 && minimum.end_us() <= bound);
    assert_eq!(zoomed.zoom_center(0.5, bound), fitted);
    assert_eq!(fitted.zoom_center(0.5, bound), fitted);
    Ok(())
}

#[test]
fn timeline_view_scrolls_wheels_and_clamps_bounded_views() -> Result<(), Box<dyn std::error::Error>>
{
    let bound = 10_000_000;
    let fitted = TimelineView::fit(bound);
    let mid = TimelineView {
        start_us: 2_000_000,
        span_us: 5_000_000,
    };
    assert_eq!(fitted.scroll_pixels(100.0, 1_000.0, bound), fitted);
    assert_eq!(mid.scroll_pixels(100.0, 1_000.0, bound).start_us, 1_500_000);
    assert_eq!(
        mid.scroll_pixels(-100.0, 1_000.0, bound).start_us,
        2_500_000
    );
    assert_eq!(mid.scroll_pixels(1_000_000.0, 1_000.0, bound).start_us, 0);
    assert_eq!(
        mid.scroll_pixels(-1_000_000.0, 1_000.0, bound).start_us,
        5_000_000
    );

    let wheel_anchor = mid.viewport(1_000.0).x_to_time(250.0);
    let wheeled = mid.wheel(0.0, 2.0, 250.0, 1_000.0, bound);
    assert_eq!(wheeled.span_us, 2_500_000);
    assert!((wheeled.viewport(1_000.0).x_to_time(250.0) - wheel_anchor).abs() <= 1);
    let combined = mid.wheel(-100.0, 2.0, 250.0, 1_000.0, bound);
    assert_eq!(combined.start_us, wheeled.start_us + 250_000);
    assert!(combined.end_us() <= bound);

    let viewport = TimelineViewport::new(9_000_000, 11_000_000, 1_000.0)?.normalized(bound);
    assert_eq!(
        (viewport.start_us, viewport.end_us),
        (8_000_000, 10_000_000)
    );
    assert_eq!(viewport.track_height, DEFAULT_TRACK_HEIGHT);
    let bounded_zoom = mid.viewport(1_000.0).zoom_at_bounded(250.0, 2.0, bound);
    assert!((bounded_zoom.x_to_time(250.0) - wheel_anchor).abs() <= 1);
    let bounded_pan = mid.viewport(1_000.0).pan_bounded(1_000_000, bound);
    assert_eq!(bounded_pan.start_us, 3_000_000);
    assert_eq!(
        viewport.track_height,
        TimelineGeometry::new(&viewport, 1.0).track_height
    );

    assert_eq!(fitted.zoom_at_ratio(0.5, f64::NAN, bound), fitted);
    assert_eq!(fitted.zoom_at_ratio(0.5, 0.0, bound), fitted);
    assert_eq!(fitted.scroll_pixels(f32::NAN, 1_000.0, bound), fitted);
    assert_eq!(fitted.scroll_pixels(10.0, 0.0, bound), fitted);
    assert_eq!(
        TimelineView {
            start_us: i64::MAX,
            span_us: i64::MAX
        }
        .normalize(bound),
        fitted
    );
    Ok(())
}

#[test]
fn nearest_frame_boundary_uses_ntsc_grid_and_absolute_time() {
    let ntsc = Rational::new(30_000, 1_001);
    assert_eq!(ntsc.frame_to_us_round(30), 1_001_000);
    assert_eq!(ntsc.frame_to_us_round(31), 1_034_367);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_001_000), 1_001_000);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_020_000), 1_034_367);
    assert_eq!(nearest_frame_boundary_us(ntsc, 1_017_000), 1_001_000);
    assert_eq!(nearest_frame_boundary_us(Rational::new(30, 1), 16_666), 0);
    assert_eq!(
        nearest_frame_boundary_us(Rational::new(30, 1), 16_667),
        33_333
    );
    assert_eq!(
        nearest_frame_boundary_us(Rational::new(30, 1), 100_001),
        100_000
    );
    assert_eq!(nearest_frame_boundary_us(ntsc, -100), 0);
}

#[test]
fn hit_testing_handles_origin_scale_ruler_gaps_clips_and_locks()
-> Result<(), Box<dyn std::error::Error>> {
    let project = hit_project(Rational::new(30_000, 1_001));
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let locked = BTreeSet::new();
    let hit = |x: f32, y: f32, scale: f32| {
        hit_test_timeline(&project, &viewport, scale, x, y, 300.0, &locked)
    };
    assert_eq!(
        hit(50.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("a"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(
        hit(200.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_000_000,
        }
    );
    assert_eq!(
        hit(450.0, 50.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("d"))
                .ok_or("missing test clip")?
                .2,
            time_us: 4_500_000,
        }
    );
    assert_eq!(hit(100.0, 50.0, 1.0), TimelineHit::Empty, "seam");
    assert_eq!(hit(350.0, 50.0, 1.0), TimelineHit::Empty, "gap");
    assert_eq!(hit(50.0, 10.0, 1.0), TimelineHit::Ruler);
    assert_eq!(hit(50.0, 22.0, 1.0), TimelineHit::Empty, "track top");
    assert_eq!(hit(50.0, 26.0, 1.0), TimelineHit::Empty, "clip top edge");
    assert_eq!(hit(50.0, 74.0, 1.0), TimelineHit::Empty, "clip bottom edge");
    assert_eq!(hit(50.0, 75.0, 1.0), TimelineHit::Empty, "clip gap");
    assert_eq!(
        hit(50.0, 128.0, 1.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(hit(-1.0, 50.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(1_000.0, 50.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(50.0, 300.0, 1.0), TimelineHit::Outside);
    assert_eq!(hit(50.0, 150.0, 1.0), TimelineHit::Empty, "no third track");
    assert_eq!(timeline_bound_us(&project), DEFAULT_TIMELINE_SPAN_US);
    Ok(())
}

#[test]
fn hit_testing_scales_with_ui_and_pan_offsets() -> Result<(), Box<dyn std::error::Error>> {
    let project = hit_project(Rational::new(30_000, 1_001));
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let locked = BTreeSet::new();
    let hit = |x: f32, y: f32, scale: f32| {
        hit_test_timeline(&project, &viewport, scale, x, y, 300.0, &locked)
    };
    let scaled = TimelineGeometry::new(&viewport, 2.0);
    assert_eq!(scaled.ruler_height, 44.0);
    assert_eq!(scaled.track_height, 112.0);
    assert_eq!(scaled.clip_vertical_range(0), (52.0, 148.0));
    assert_eq!(hit(50.0, 43.0, 2.0), TimelineHit::Ruler);
    assert_eq!(hit(50.0, 44.0, 2.0), TimelineHit::Empty);
    assert_eq!(hit(50.0, 45.0, 2.0), TimelineHit::Empty);
    assert_eq!(hit(50.0, 51.0, 2.0), TimelineHit::Empty);
    assert_eq!(
        hit(50.0, 60.0, 2.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("a"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    assert_eq!(hit(50.0, 148.0, 2.0), TimelineHit::Empty);
    assert_eq!(
        hit(50.0, 200.0, 2.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );

    let panned = TimelineViewport::new(2_000_000, 6_000_000, 400.0)?;
    let panned_hit = |x: f32| hit_test_timeline(&project, &panned, 1.0, x, 50.0, 300.0, &locked);
    assert_eq!(
        panned_hit(0.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_000_000,
        }
    );
    assert_eq!(
        panned_hit(50.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("b"))
                .ok_or("missing test clip")?
                .2,
            time_us: 2_500_000,
        }
    );
    assert_eq!(panned_hit(200.0), TimelineHit::Empty, "visible clip edge");
    assert_eq!(
        panned_hit(250.0),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("d"))
                .ok_or("missing test clip")?
                .2,
            time_us: 4_500_000,
        }
    );
    Ok(())
}

#[test]
fn hit_testing_respects_locked_tracks() -> Result<(), Box<dyn std::error::Error>> {
    let project = hit_project(Rational::new(30_000, 1_001));
    let viewport = TimelineViewport::new(0, 10_000_000, 1_000.0)?;
    let mut locked_tracks = BTreeSet::new();
    locked_tracks.insert(TrackId::from("t1"));
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 50.0, 300.0, &locked_tracks),
        TimelineHit::LockedTrack {
            track_id: &TrackId::from("t1")
        }
    );
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 10.0, 300.0, &locked_tracks),
        TimelineHit::Ruler
    );
    assert_eq!(
        hit_test_timeline(&project, &viewport, 1.0, 50.0, 128.0, 300.0, &locked_tracks),
        TimelineHit::Clip {
            clip: project
                .find_clip(&ClipId::from("second"))
                .ok_or("missing test clip")?
                .2,
            time_us: 500_000,
        }
    );
    Ok(())
}
