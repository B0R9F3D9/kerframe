use crate::app::App;
use crate::app::tests::test_app_with_project;
use crate::browser_types::ViewMode;
use crate::panes::browser::list::CardListModel;
use crate::panes::browser::list::CardListWidget;
use crate::panes::browser::media_panel::*;
use crate::protocol::Message;
use iced::Element;
use kerframe_core::{
    Asset, AssetKind, AssetMetadata, EditCommand, EditSource, MediaBinId, Project, Transaction,
};
use std::path::Path;

fn add_asset(
    app: &mut App,
    id: &str,
    kind: AssetKind,
    path: &Path,
    metadata: AssetMetadata,
) -> Result<(), Box<dyn std::error::Error>> {
    let seeded_metadata = metadata.clone();
    let mut asset = Asset::new(
        id.into(),
        kind,
        "",
        path.to_string_lossy().into_owned(),
        metadata,
    );
    asset.status = kerframe_core::AssetStatus::Online;
    app.apply_transaction(Transaction::new(
        "Add asset",
        EditSource::Human,
        vec![EditCommand::AddAsset { asset }],
    ))?;
    let stats = std::fs::metadata(path).map(|m| (m.len(), 1)).ok();
    app.browser
        .cards
        .seed_test_details(path, seeded_metadata, stats);
    Ok(())
}

fn seed_table_assets(app: &mut App, temp: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let small = temp.join("small.mp4");
    let medium = temp.join("medium.wav");
    let large = temp.join("large.mp4");
    std::fs::write(&small, vec![0u8; 10])?;
    std::fs::write(&medium, vec![0u8; 20])?;
    std::fs::write(&large, vec![0u8; 30])?;
    add_asset(
        app,
        "small",
        AssetKind::Video,
        &small,
        AssetMetadata {
            duration_us: 1_000_000,
            width: 640,
            height: 360,
            ..Default::default()
        },
    )?;
    add_asset(
        app,
        "medium",
        AssetKind::Audio,
        &medium,
        AssetMetadata {
            duration_us: 3_000_000,
            audio_streams: vec![kerframe_core::AudioStreamInfo {
                stream_index: 0,
                codec: "pcm".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..Default::default()
        },
    )?;
    add_asset(
        app,
        "large",
        AssetKind::Video,
        &large,
        AssetMetadata {
            duration_us: 2_000_000,
            width: 1280,
            height: 720,
            ..Default::default()
        },
    )?;
    Ok(())
}

#[test]
fn table_mode_sorts_assets_by_size_and_keeps_columns_hit_testable()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    let temp = tempfile::tempdir()?;
    let mut app = test_app_with_project(Project::new(kerframe_core::CanvasSettings::default()))?;
    seed_table_assets(&mut app, temp.path())?;
    let _ = app
        .browser
        .handle_event(crate::panes::browser::Event::MediaView(ViewMode::Table));
    let _ = app
        .browser
        .handle_event(crate::panes::browser::Event::MediaSort(1));
    let rows = app
        .browser
        .build_media_rows(&app.snapshot, Some(temp.path()), 2);
    let order: Vec<String> = rows
        .rows
        .iter()
        .filter_map(|row| row.cells.first())
        .filter_map(|cell| match cell {
            MediaCell::Asset(id) => Some(id.as_str().to_owned()),
            MediaCell::Bin(_) => None,
        })
        .collect();
    assert_eq!(order, ["small", "medium", "large"]);
    assert_eq!(rows.rows[0].height_logical, 24.0);
    let model = MediaListModel {
        cards: std::sync::Arc::clone(&app.browser.cards),
        dir: Some(temp.path()),
        rows: std::sync::Arc::clone(&rows),
        project: std::sync::Arc::clone(&app.snapshot),
        tokens: &app.tokens,
        selected_asset: None,
        proxy_assets: &app.proxy_assets,
        selected_bin: None,
        renaming_bin: None,
    };
    for (row, asset_id) in ["small", "medium", "large"].iter().enumerate() {
        assert!(model.cell_inspectable(row, 0));
        let (col, rect) = model.cell_at(row, 200.0, 320.0).ok_or("table hit")?;
        assert_eq!(col, 0);
        assert_eq!(rect.width, 320.0);
        let (_, top) = (0, model.row_top(row, 320.0));
        let next = model.row_top(row + 1, 320.0);
        assert!((next - top - 24.0 * app.tokens.ui_scale).abs() < 0.01);
        if *asset_id != "medium" {
            let thumb = model.thumb_rect(row, 0, 320.0).ok_or("thumb")?;
            assert!((thumb.width * 9.0 / 16.0 - thumb.height).abs() < 0.01);
        } else {
            assert!(model.thumb_rect(row, 0, 320.0).is_none());
        }
    }
    let mut renderer = crate::app::tests::test_renderer()?;
    let widget = CardListWidget::new(
        model,
        std::sync::Arc::clone(&app.browser.cards),
        std::sync::Arc::clone(&app.snapshot),
        Some(temp.path().to_path_buf()),
        std::sync::Arc::clone(&app.browser.drag),
    );
    let mut element: Element<'_, Message> = widget.into();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, iced::Size::new(320.0, 240.0)),
    );
    let theme = kerframe_design::theme::iced_theme(&app.tokens);
    let style = iced::advanced::renderer::Style::default();
    element.as_widget().draw(
        &tree,
        &mut renderer,
        &theme,
        &style,
        layout::Layout::new(&node),
        iced::mouse::Cursor::Unavailable,
        &node.bounds(),
    );
    Ok(())
}

#[test]
fn media_bins_are_not_inspectable() -> Result<(), Box<dyn std::error::Error>> {
    use crate::panes::browser::list::CardListModel;
    let mut app = test_app_with_project(Project::new(kerframe_core::CanvasSettings::default()))?;
    let _ = app.apply_transaction(Transaction::new(
        "Create bin",
        EditSource::Human,
        vec![EditCommand::CreateBin {
            bin_id: MediaBinId::from("bin"),
            name: "Bin".to_owned(),
            parent_id: None,
        }],
    ));
    let rows = app.browser.build_media_rows(&app.snapshot, None, 2);
    let model = MediaListModel {
        cards: std::sync::Arc::clone(&app.browser.cards),
        dir: None,
        rows,
        project: std::sync::Arc::clone(&app.snapshot),
        tokens: &app.tokens,
        selected_asset: None,
        proxy_assets: &app.proxy_assets,
        selected_bin: None,
        renaming_bin: None,
    };
    let bin = (0..model.row_count())
        .find(|&row| matches!(model.rows.rows[row].kind, MediaRowKind::Bin { .. }))
        .ok_or("missing bin")?;
    assert!(!model.cell_inspectable(bin, 0));
    Ok(())
}

#[test]
fn grid_bin_rows_accept_clicks_across_full_width() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(kerframe_core::CanvasSettings::default()))?;
    let _ = app.apply_transaction(Transaction::new(
        "Create bin",
        EditSource::Human,
        vec![EditCommand::CreateBin {
            bin_id: MediaBinId::from("bin"),
            name: "Bin".to_owned(),
            parent_id: None,
        }],
    ));
    let rows = app.browser.build_media_rows(&app.snapshot, None, 2);
    let model = MediaListModel {
        cards: std::sync::Arc::clone(&app.browser.cards),
        dir: None,
        rows: std::sync::Arc::clone(&rows),
        project: std::sync::Arc::clone(&app.snapshot),
        tokens: &app.tokens,
        selected_asset: None,
        proxy_assets: &app.proxy_assets,
        selected_bin: None,
        renaming_bin: None,
    };
    let row = rows
        .rows
        .iter()
        .position(|row| matches!(row.kind, MediaRowKind::Bin { .. }))
        .ok_or("missing bin row")?;
    let (col, rect) = model
        .cell_at(row, 180.0, 240.0)
        .ok_or("right half of bin row must be clickable")?;
    assert_eq!(col, 0);
    assert_eq!(rect.width, 240.0);
    Ok(())
}
