//! Tests for the parent module.

use super::*;
use crate::app::browser::Event::*;
use crate::app::browser::directory::list;
use crate::app::tests::test_app_with_project;
use kerframe_core::AssetMetadata;

#[test]
#[ignore = "local filesystem layout benchmark"]
fn explorer_large_directory() -> Result<(), Box<dyn std::error::Error>> {
    use crate::app::tests::{ensure_test_fonts, test_renderer};
    use iced::advanced::Shell;
    use iced::advanced::layout::{Layout, Limits};
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let mut renderer = test_renderer()?;
    let temp = tempfile::tempdir()?;
    for i in 0..5000 {
        std::fs::write(temp.path().join(format!("OBS Recording {i}.mkv")), [])?;
    }
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let start = Instant::now();
    let snapshot = list(temp.path(), &app.browser.generation, 0)?;
    app.browser
        .apply_snapshot(temp.path().to_path_buf(), snapshot, false);
    let listing = start.elapsed();
    assert_eq!(app.browser.indices.len(), 5000);
    for row in 0..24usize {
        let index = app.browser.indices[row] as usize;
        app.browser.cards.seed_test_cover(&CardRef::File {
            path: app.browser.dir_snapshot.path(index),
            visual: true,
        });
    }
    let mut element = app.explorer();
    let mut tree = Tree::new(&element);
    let limits = Limits::new(iced::Size::ZERO, iced::Size::new(320., 720.));
    let start = Instant::now();
    let node = element
        .as_widget_mut()
        .layout(&mut tree, &renderer, &limits);
    let layout_time = start.elapsed();
    let bounds = node.bounds();
    let style = iced::advanced::renderer::Style::default();
    let mut clipboard = iced::advanced::clipboard::Null;
    let cursor = iced::mouse::Cursor::Available(iced::Point::new(20.0, 140.0));
    let mut times = Vec::new();
    for row in 0..101 {
        let start = Instant::now();
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                delta: iced::mouse::ScrollDelta::Lines {
                    x: 0.0,
                    y: if row % 2 == 0 { -1.0 } else { 1.0 },
                },
            }),
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &style,
            Layout::new(&node),
            cursor,
            &bounds,
        );
        assert!(messages.is_empty());
        times.push(start.elapsed());
    }
    times.sort();
    // Settle the visible-card debounce, then measure static 360 Hz playback frames.
    let mut messages = Vec::new();
    for _ in 0..2 {
        messages.clear();
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(
            Instant::now() + Duration::from_secs(1),
        ));
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
    }
    let mut static_times = Vec::new();
    for _ in 0..360 {
        let start = Instant::now();
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &redraw,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut clipboard,
            &mut shell,
            &bounds,
        );
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &style,
            Layout::new(&node),
            cursor,
            &bounds,
        );
        assert!(messages.is_empty());
        static_times.push(start.elapsed());
    }
    static_times.sort();
    eprintln!(
        "5000 entries {listing:?}, layout {layout_time:?}, scroll+redraw+draw median {:?}, p95 {:?}; static redraw+draw median {:?}, p95 {:?}",
        times[50], times[95], static_times[180], static_times[342]
    );
    Ok(())
}

#[test]
fn listing_is_deferred_cancellable_and_naturally_sorted() -> Result<(), Box<dyn std::error::Error>>
{
    let temp = tempfile::tempdir()?;
    let mut b = Browser::default();
    let _task = b.load(temp.path().to_owned());
    assert!(b.dir_snapshot.len() == 0);
    for name in ["clip10.MP4", "clip2.mp4", "f001.png", "f002.png"] {
        std::fs::write(temp.path().join(name), [])?;
    }
    let files = list(temp.path(), &b.generation, b.listing)?;
    assert_eq!(files.name(0), "clip2.mp4");
    assert_eq!(files.kind(1), EntryKind::Video);
    assert_eq!(files.frames(2), 2);
    b.apply_snapshot(temp.path().to_path_buf(), files, false);
    assert_eq!(b.indices.len(), 3);
    b.query = "CLIP".into();
    let revision = b.filter_revision;
    b.filter_entries();
    assert_ne!(revision, b.filter_revision);
    assert_eq!(b.indices.len(), 2);
    assert!(list(temp.path(), &b.generation, b.listing + 1).is_err());
    Ok(())
}

#[test]
fn grid_hit_testing_and_thumbnails_follow_column_count() -> Result<(), Box<dyn std::error::Error>> {
    use super::list::CardListModel;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let temp = tempfile::tempdir()?;
    for i in 0..7 {
        std::fs::write(temp.path().join(format!("v{i}.mp4")), [])?;
    }
    let mut b = Browser::default();
    let files = list(temp.path(), &b.generation, b.listing)?;
    b.apply_snapshot(temp.path().into(), files, false);
    for columns in 2..=5 {
        let model = ExplorerListModel {
            cards: Arc::clone(&b.cards),
            snapshot: Arc::clone(&b.dir_snapshot),
            indices: Arc::clone(&b.indices),
            selected_index: None,
            expanded: false,
            epoch: 1,
            content_revision: 1,
            tokens: &app.tokens,
            view: ViewMode::Grid,
            columns,
            row_height: 100.,
        };
        assert_eq!(model.row_count(), 7_usize.div_ceil(columns));
        for width in [230., 480.] {
            let (col, _) = model
                .cell_at(0, width - 1., width)
                .ok_or("missing last cell")?;
            assert_eq!(col, columns - 1);
            let rect = model.thumb_rect(0, col, width).ok_or("missing thumbnail")?;
            assert!((rect.width * 9. - rect.height * 16.).abs() < 0.001);
            assert!(rect.x + rect.width <= width);
        }
    }
    Ok(())
}
#[test]
fn table_shows_direction_only_for_active_column() {
    let mut browser = Browser::default();
    assert_eq!(browser.sort_label(0, "Name"), "Name ▲");
    assert_eq!(browser.sort_label(1, "Size"), "Size");
    browser.reverse = true;
    assert_eq!(browser.sort_label(0, "Name"), "Name ▼");
}
#[test]
fn folders_first_in_both_directions() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    std::fs::create_dir(temp.path().join("z"))?;
    std::fs::write(temp.path().join("a"), [])?;
    let mut b = Browser::default();
    let files = list(temp.path(), &b.generation, b.listing)?;
    b.apply_snapshot(temp.path().into(), files, false);
    for sort in 0..4 {
        for reverse in [true, false] {
            b.sort = sort;
            b.reverse = reverse;
            b.filter_entries();
            assert!(b.dir_snapshot.is_folder(b.indices[0] as usize));
        }
    }
    Ok(())
}
#[test]
fn hidden_entries_and_size_sort_use_snapshot_stats() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    for (name, size) in [(".hidden", 2), ("large", 8), ("small", 1)] {
        std::fs::write(temp.path().join(name), vec![0; size])?;
    }
    let mut b = Browser::default();
    let files = list(temp.path(), &b.generation, b.listing)?;
    b.apply_snapshot(temp.path().into(), files, false);
    assert_eq!(b.indices.len(), 2);
    b.dir_snapshot = Arc::new(b.dir_snapshot.with_stats());
    b.sort = 1;
    b.hidden = true;
    b.filter_entries();
    assert_eq!(
        b.indices
            .iter()
            .map(|&i| b.dir_snapshot.stats(i as usize).0)
            .collect::<Vec<_>>(),
        [1, 2, 8]
    );
    Ok(())
}
#[test]
fn select_asset_does_not_steal_program_monitor() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let asset_id = AssetId::from("a");
    let _ = app.update(Message::SelectAsset(asset_id.clone()));
    assert_eq!(app.asset_selection.as_ref(), Some(&asset_id));
    assert!(!app.browser.active);
    assert!(app.browser.source.is_none());
    Ok(())
}

#[test]
fn square_source_uses_its_own_canvas_for_preview() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings {
        width: 1280,
        height: 720,
        ..Default::default()
    }))?;
    app.preview_controller.set_viewport_size(1280, 720);
    for kind in [AssetKind::Video, AssetKind::Image] {
        app.open_source(Asset::new(
            "square".into(),
            kind,
            "square.png",
            "/tmp/square.png",
            AssetMetadata {
                width: 540,
                height: 540,
                duration_us: 2_000_000,
                ..Default::default()
            },
        ));
        let req = app.preview_controller.current_request();
        assert_eq!((req.viewport_width, req.viewport_height), (720, 720));
        app.restore_program_monitor();
        let req = app.preview_controller.current_request();
        assert_eq!((req.viewport_width, req.viewport_height), (1280, 720));
    }
    Ok(())
}
#[test]
fn source_image_insert_stays_static_and_video_audio_is_linked()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let image = Asset::new(
        "img".into(),
        AssetKind::Image,
        "still.png",
        "/tmp/still.png",
        AssetMetadata {
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    app.open_source(image);
    let _ = app.update(Message::TogglePlayback);
    let _ = app.update(Message::StepFrame(1));
    assert!(!app.transport.is_playing());
    assert_eq!(app.transport.playhead_us(), 0);
    let _ = app.browser_event(Seek(1_000_000));
    let _ = app.update(Message::Action(Action::In));
    let _ = app.browser_event(Seek(3_000_000));
    let _ = app.update(Message::Action(Action::Out));
    let _ = app.browser_event(Place(true));
    assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
    let clip = &app.snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.source_in, 0);
    assert_eq!(clip.duration, 2_000_000);

    let mut second = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let video = Asset::new(
        "video".into(),
        AssetKind::Video,
        "clip.mp4",
        "/tmp/clip.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![kerframe_core::AudioStreamInfo {
                stream_index: 1,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..Default::default()
        },
    );
    second.open_source(video);
    let _ = second.browser_event(Seek(1_000_000));
    let _ = second.update(Message::Action(Action::Out));
    let _ = second.browser_event(Place(true));
    assert_eq!(second.snapshot.revision(), 1, "{:?}", second.action_error);
    let tracks = &second.snapshot.project().timeline.tracks;
    let video_clip = tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .next()
        .ok_or("missing video clip")?;
    let audio_clip = tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .flat_map(|track| &track.clips)
        .next()
        .ok_or("missing linked audio clip")?;
    assert!(video_clip.asset_id().is_some());
    assert_eq!(video_clip.asset_id(), audio_clip.asset_id());
    assert_eq!(audio_clip.audio.stream_index, 1);
    assert!(video_clip.link_group.is_some());
    assert_eq!(video_clip.link_group, audio_clip.link_group);
    Ok(())
}

#[test]
fn space_toggles_playback_and_enter_opens_explorer_selection() {
    use iced::keyboard::key::{Code, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    let event = |code: Code| {
        iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(match code {
                Code::Space => iced::keyboard::key::Named::Space,
                _ => iced::keyboard::key::Named::Enter,
            }),
            modified_key: Key::Named(iced::keyboard::key::Named::Enter),
            physical_key: Physical::Code(code),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            text: None,
            repeat: false,
        })
    };
    assert_eq!(
        runtime::update::shortcut(event(Code::Space)),
        Some(Message::TogglePlayback)
    );
    assert!(matches!(
        runtime::update::shortcut(event(Code::Enter)),
        Some(Message::Browser(OpenSelection))
    ));
}

#[test]
fn source_video_with_audio_adds_playable_audio_track_and_updates_transport_end()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let video = Asset::new(
        "video".into(),
        AssetKind::Video,
        "clip.mp4",
        "/tmp/clip.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![kerframe_core::AudioStreamInfo {
                stream_index: 1,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..Default::default()
        },
    );
    app.open_source(video);
    let source = app.browser.source.as_ref().ok_or("missing source")?;
    let tracks = &source.snapshot.project().timeline.tracks;
    assert_eq!(tracks.len(), 2);
    assert!(
        tracks
            .iter()
            .any(|track| track.kind == TrackKind::Video && track.clips.len() == 1)
    );
    let audio = tracks
        .iter()
        .find(|track| track.kind == TrackKind::Audio)
        .ok_or("missing source audio track")?;
    assert_eq!(audio.clips.len(), 1);
    assert_eq!(audio.clips[0].audio.stream_index, 1);
    assert_eq!(app.transport.end_us(), 2_000_000);
    app.browser.source.as_mut().ok_or("source")?.pos = 14_212_000;
    app.enter_source_monitor();
    assert_eq!(app.transport.playhead_us(), 1_999_999);
    let _ = app.browser_event(Program(false));
    assert_eq!(
        app.transport.end_us(),
        transport_end_us(app.snapshot.project())
    );
    Ok(())
}

#[test]
fn source_place_video_audio_for_all_ripple_scopes() -> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{EditSource, Track, TrackKind, Transaction};
    for (scope_name, scope_clicks) in [("track", 0usize), ("linked", 1usize), ("all", 2usize)] {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let old_asset = Asset::new(
            "old".into(),
            AssetKind::Video,
            "old.mp4",
            "/tmp/old.mp4",
            AssetMetadata {
                duration_us: 4_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 1,
                    codec: "aac".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..Default::default()
            },
        );
        let mut old_v =
            Clip::new_media(ClipId::from("old_v"), AssetId::from("old"), 0, 0, 1_000_000);
        old_v.link_group = Some(LinkGroupId::from("g"));
        let mut old_a =
            Clip::new_media(ClipId::from("old_a"), AssetId::from("old"), 0, 0, 1_000_000);
        old_a.audio.stream_index = 1;
        old_a.link_group = Some(LinkGroupId::from("g"));
        app.apply_transaction(Transaction::new(
            "Setup",
            EditSource::Human,
            vec![
                EditCommand::AddAsset { asset: old_asset },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("v1"),
                    clip: Box::new(old_v),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("a1"),
                    clip: Box::new(old_a),
                },
            ],
        ))?;
        let video = Asset::new(
            "video".into(),
            AssetKind::Video,
            "clip.mp4",
            "/tmp/clip.mp4",
            AssetMetadata {
                duration_us: 2_000_000,
                width: 640,
                height: 360,
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 1,
                    codec: "aac".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..Default::default()
            },
        );
        app.transport.seek(750_000);
        app.open_source(video);
        let _ = app.browser_event(Seek(500_000));
        let _ = app.update(Message::Action(Action::Out));
        for _ in 0..scope_clicks {
            let _ = app.browser_event(Scope);
        }
        let _ = app.browser_event(Place(true));
        assert!(
            app.action_error.is_none(),
            "{scope_name}: {:?}",
            app.action_error
        );
        let tracks = &app.snapshot.project().timeline.tracks;
        let v1 = tracks
            .iter()
            .find(|track| track.id.as_str() == "v1")
            .ok_or("missing v1")?;
        let a1 = tracks
            .iter()
            .find(|track| track.id.as_str() == "a1")
            .ok_or("missing a1")?;
        assert_eq!(v1.clips.len(), 3, "{scope_name} v1 clips");
        assert_eq!(a1.clips.len(), 3, "{scope_name} a1 clips");
        let old_right_v = v1
            .clips
            .iter()
            .find(|clip| clip.id.as_str() != "old_v" && !clip.id.as_str().starts_with("source"))
            .ok_or("missing old right v")?;
        let old_right_a = a1
            .clips
            .iter()
            .find(|clip| clip.id.as_str() != "old_a" && !clip.id.as_str().starts_with("source"))
            .ok_or("missing old right a")?;
        assert_eq!(
            old_right_v.timeline_start, 1_250_000,
            "{scope_name} video right half shifted twice"
        );
        assert_eq!(
            old_right_a.timeline_start, 1_250_000,
            "{scope_name} audio right half shifted twice"
        );
        let new_v = v1
            .clips
            .iter()
            .find(|clip| clip.id.as_str().starts_with("source"))
            .ok_or("missing new v")?;
        let new_a = a1
            .clips
            .iter()
            .find(|clip| clip.id.as_str().starts_with("source"))
            .ok_or("missing new a")?;
        assert_eq!(new_v.timeline_start, 750_000);
        assert_eq!(new_a.timeline_start, 750_000);
        assert!(new_v.link_group.is_some(), "{scope_name} new group");
        assert_eq!(new_v.link_group, new_a.link_group, "{scope_name}");
        assert_ne!(new_v.link_group, old_right_v.link_group, "{scope_name}");
        assert_ne!(
            new_v.link_group.as_ref().map(LinkGroupId::as_str),
            Some("g"),
            "{scope_name}"
        );
        assert_eq!(
            old_right_v.link_group, old_right_a.link_group,
            "{scope_name}"
        );
        if matches!(scope_clicks, 1 | 2) {
            assert!(old_right_v.link_group.is_some(), "{scope_name} right group");
            assert_ne!(
                old_right_v.link_group.as_ref().map(LinkGroupId::as_str),
                Some("g")
            );
        }
    }
    Ok(())
}

#[test]
fn source_and_program_switch_at_same_playhead_keeps_snapshot_identity()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let asset = Asset::new(
        "source".into(),
        AssetKind::Video,
        "a.mp4",
        "/tmp/a.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    app.transport.seek(0);
    app.open_source(asset);
    assert!(app.browser.active);
    let source_identity = app
        .browser
        .source
        .as_ref()
        .ok_or("missing source")?
        .snapshot
        .identity();
    let request = app.preview_controller.current_request();
    assert_eq!(request.snapshot.identity(), source_identity);
    assert_eq!(request.playhead_us, 0);
    let _ = app.browser_event(Program(false));
    assert!(!app.browser.active);
    let request = app.preview_controller.current_request();
    assert_eq!(request.snapshot.identity(), app.snapshot.identity());
    assert_eq!(request.playhead_us, 0);
    let _ = app.browser_event(Program(true));
    assert!(app.browser.active);
    let request = app.preview_controller.current_request();
    assert_eq!(request.snapshot.identity(), source_identity);
    assert_eq!(request.playhead_us, 0);
    Ok(())
}

#[test]
fn cached_browse_revalidates_in_background_without_clearing_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    std::fs::write(first.join("a.mkv"), [])?;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let snapshot = list(&first, &app.browser.generation, 0)?;
    app.browser.apply_snapshot(first.clone(), snapshot, true);
    app.browser.dir = second;
    let listing_before = app.browser.listing;
    let _ = app.browser_event(Browse(first.clone()));
    assert_eq!(app.browser.dir, first);
    assert_eq!(app.browser.indices.len(), 1);
    assert!(
        app.browser.listing > listing_before,
        "cached browse must schedule a background revalidation"
    );
    Ok(())
}

#[test]
fn explorer_search_is_unicode_case_insensitive() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    std::fs::write(temp.path().join("Запись OBS.mkv"), [])?;
    std::fs::write(temp.path().join("clip.mp4"), [])?;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let snapshot = list(temp.path(), &app.browser.generation, 0)?;
    app.browser
        .apply_snapshot(temp.path().to_path_buf(), snapshot, false);
    app.browser.query = "запись".into();
    app.browser.filter_entries();
    assert_eq!(app.browser.indices.len(), 1);
    assert_eq!(
        app.browser
            .dir_snapshot
            .name(app.browser.indices[0] as usize),
        "Запись OBS.mkv"
    );
    Ok(())
}

#[test]
fn source_marks_insert_overwrite_and_history_are_atomic() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: None,
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    let asset = Asset::new(
        "source".into(),
        AssetKind::Video,
        "a.mp4",
        "/tmp/a.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    app.open_source(asset);
    let _ = app.browser_event(Seek(200_000));
    let _ = app.update(Message::Action(Action::In));
    let _ = app.browser_event(Seek(900_000));
    let _ = app.update(Message::Action(Action::Out));
    assert_eq!(app.snapshot.revision(), 0);
    assert!(app.snapshot.project().assets.is_empty());
    let _ = app.browser_event(Place(true));
    assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
    let clip = &app.snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(
        (clip.timeline_start, clip.source_in, clip.duration),
        (0, 200_000, 700_000)
    );
    let _ = app.browser_event(Program(true));
    let _ = app.browser_event(Seek(600_000));
    let _ = app.update(Message::Action(Action::Out));
    let _ = app.browser_event(Place(false));
    assert_eq!(app.snapshot.revision(), 2, "{:?}", app.action_error);
    let clips = &app.snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert!(
        clips
            .iter()
            .any(|clip| clip.timeline_start == 0 && clip.duration == 400_000),
        "overwrite must land on the saved program playhead"
    );
    for (index, count) in [(0, 1), (1, 2)] {
        let rev = app.snapshot.revision();
        let _ = app.browser_event(Jump(index));
        assert_eq!(app.snapshot.revision(), rev + 1);
        assert_eq!(app.snapshot.project().timeline.tracks[0].clips.len(), count);
    }
    let _ = app.browser_event(Jump(99));
    assert_eq!(app.snapshot.revision(), 4);
    assert!(app.action_error.is_some());
    app.undo()?;
    app.undo()?;
    assert!(app.snapshot.project().assets.is_empty());
    Ok(())
}

#[test]
fn source_place_across_transition_runs_repair_cascade_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        AssetId, ClipId, Transition, TransitionAlignment, TransitionId, TransitionKind,
        TransitionParams,
    };

    let transition = |id: &str, left: &str, right: &str| Transition {
        id: TransitionId::from(id),
        left_clip_id: ClipId::from(left),
        right_clip_id: ClipId::from(right),
        kind: TransitionKind::CrossDissolve,
        duration_us: 200_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    };
    let project = || {
        let mut project = Project::new(CanvasSettings::default());
        project.insert_asset(Asset::new(
            "v1".into(),
            AssetKind::Video,
            "v1.mp4",
            "/tmp/v1.mp4",
            AssetMetadata {
                duration_us: 5_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        ));
        let mut main = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
        main.push_clip(Clip::new_media(
            ClipId::from("a"),
            AssetId::from("v1"),
            0,
            0,
            1_000_000,
        ));
        main.push_clip(Clip::new_media(
            ClipId::from("b"),
            AssetId::from("v1"),
            1_000_000,
            1_000_000,
            1_000_000,
        ));
        main.transitions.push(transition("ab", "a", "b"));
        project.push_track(main);
        let mut other = Track::new(TrackId::from("v2"), TrackKind::Video, "V2");
        other.push_clip(Clip::new_media(
            ClipId::from("c"),
            AssetId::from("v1"),
            0,
            0,
            1_000_000,
        ));
        other.push_clip(Clip::new_media(
            ClipId::from("d"),
            AssetId::from("v1"),
            1_000_000,
            1_000_000,
            1_000_000,
        ));
        other.transitions.push(transition("cd", "c", "d"));
        project.push_track(other);
        project
    };
    let source = Asset::new(
        "source".into(),
        AssetKind::Video,
        "source.mp4",
        "/tmp/source.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    for insert in [false, true] {
        let mut app = test_app_with_project(project())?;
        app.transport.seek(500_000);
        app.open_source(source.clone());
        let _ = app.browser_event(Seek(700_000));
        let _ = app.update(Message::Action(Action::Out));
        let _ = app.browser_event(Place(insert));
        assert_eq!(app.snapshot.revision(), 1, "{:?}", app.action_error);
        assert!(app.action_error.is_none(), "{:?}", app.action_error);
        let project = app.snapshot.project();
        project.validate()?;
        let main = project
            .find_track(&TrackId::from("v1"))
            .ok_or("missing main track")?
            .1;
        assert!(
            main.transitions.is_empty(),
            "transition touching the placed interval must be removed by the cascade"
        );
        let placed = main
            .clips
            .iter()
            .find(|clip| clip.asset_id() == Some(&AssetId::from("source")))
            .ok_or("missing placed source clip")?;
        assert_eq!((placed.timeline_start, placed.duration), (500_000, 700_000));
        for pair in main.clips.windows(2) {
            assert!(
                pair[0].timeline_end() <= pair[1].timeline_start,
                "clips overlap after source placement"
            );
        }
        let other = project
            .find_track(&TrackId::from("v2"))
            .ok_or("missing other track")?
            .1;
        assert_eq!(other.transitions.len(), 1);
        assert_eq!(other.transitions[0].id, TransitionId::from("cd"));

        app.undo()?;
        assert_eq!(app.snapshot.revision(), 2);
        let project = app.snapshot.project();
        let main = project
            .find_track(&TrackId::from("v1"))
            .ok_or("missing main track after undo")?
            .1;
        assert_eq!(main.transitions.len(), 1);
        assert_eq!(main.transitions[0].id, TransitionId::from("ab"));
        assert_eq!(main.clips.len(), 2);
    }
    Ok(())
}

#[test]
fn source_seek_release_resumes_playback_only_when_it_was_playing()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let asset = Asset::new(
        "source".into(),
        AssetKind::Video,
        "clip.mp4",
        "/tmp/clip-source-resume.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    app.open_source(asset);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport.is_playing());
    let _ = app.browser_event(Seek(500_000));
    assert!(!app.transport.is_playing(), "press pauses during scrub");
    assert!(app.browser.resume_after_scrub);
    let _ = app.browser_event(Seek(900_000));
    let _ = app.browser_event(SeekRelease);
    assert!(app.transport.is_playing(), "release resumes playback");
    assert!(!app.browser.resume_after_scrub);

    let _ = app.update(Message::TogglePlayback);
    assert!(!app.transport.is_playing());
    let _ = app.browser_event(Seek(300_000));
    assert!(!app.browser.resume_after_scrub);
    assert!(!app.transport.is_playing());
    let _ = app.browser_event(SeekRelease);
    assert!(!app.transport.is_playing(), "paused source stays paused");
    assert!(!app.browser.resume_after_scrub);
    Ok(())
}

#[test]
fn cancel_scrub_clears_source_scrubbing_without_resuming_playback()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let asset = Asset::new(
        "source".into(),
        AssetKind::Video,
        "clip.mp4",
        "/tmp/clip-source-cancel.mp4",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    );
    app.open_source(asset);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport.is_playing());
    let _ = app.browser_event(Seek(400_000));
    assert!(app.browser.source_scrubbing.load(Ordering::Acquire));
    assert!(app.browser.resume_after_scrub);
    let _ = app.browser_event(CancelScrub);
    assert!(!app.browser.source_scrubbing.load(Ordering::Acquire));
    assert!(!app.browser.resume_after_scrub);
    assert!(!app.transport.is_playing());
    Ok(())
}

#[test]
fn columns_keep_options_open_while_menus_and_modal_close_them()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.browser.options = true;
    let _ = app.browser_event(Columns(4));
    assert!(app.browser.options);
    assert_eq!(app.layout.grid_columns, 4);

    app.browser.options = true;
    let _ = app.update(Message::TopMenu(TopMenu::File));
    assert!(!app.browser.options, "opening File closes the options menu");

    app.browser.options = true;
    let _ = app.update(Message::Menu(iced::Point::ORIGIN, None, None, 0));
    assert!(!app.browser.options, "context menu closes the options menu");

    app.browser.options = true;
    let _ = app.update(Message::MediaMenu(
        iced::Point::ORIGIN,
        MediaMenuTarget::Empty,
    ));
    assert!(!app.browser.options, "media menu closes the options menu");

    app.browser.options = true;
    let _ = app.update(Message::OpenProjectSettings);
    assert!(!app.browser.options, "modal closes the options menu");

    app.browser.options = true;
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.browser.options, "Escape closes the options menu");
    Ok(())
}

#[test]
fn folders_never_open_explorer_tooltip_in_any_view_mode() -> Result<(), Box<dyn std::error::Error>>
{
    use super::list::CardListModel;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let temp = tempfile::tempdir()?;
    std::fs::create_dir(temp.path().join("folder"))?;
    std::fs::write(temp.path().join("clip.mp4"), [])?;
    let mut browser = Browser::default();
    let snapshot = list(temp.path(), &browser.generation, 0)?;
    browser.apply_snapshot(temp.path().into(), snapshot, false);
    let folder_position = browser
        .indices
        .iter()
        .position(|&index| browser.dir_snapshot.is_folder(index as usize))
        .ok_or("missing folder")?;
    let file_position = browser
        .indices
        .iter()
        .position(|&index| !browser.dir_snapshot.is_folder(index as usize))
        .ok_or("missing file")?;
    for view in [ViewMode::List, ViewMode::Grid, ViewMode::Table] {
        let columns = if view == ViewMode::Grid { 2 } else { 1 };
        let model = ExplorerListModel {
            cards: Arc::clone(&browser.cards),
            snapshot: Arc::clone(&browser.dir_snapshot),
            indices: Arc::clone(&browser.indices),
            selected_index: None,
            expanded: false,
            epoch: 1,
            content_revision: 1,
            tokens: &app.tokens,
            view,
            columns,
            row_height: 30.,
        };
        assert!(
            !model.cell_inspectable(folder_position / columns, folder_position % columns),
            "{view:?}"
        );
        assert!(model.cell_inspectable(file_position / columns, file_position % columns));
    }
    Ok(())
}
