#![expect(clippy::unwrap_used, reason = "test fixtures and assertions")]
use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, CoreError, EditCommand, EditSource,
    MediaBinId, Project, ProjectEngine, Transaction,
};

fn asset(id: &str) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Image,
        format!("{id}.png"),
        format!("/tmp/{id}.png"),
        AssetMetadata {
            width: 16,
            height: 16,
            ..AssetMetadata::default()
        },
    )
}

fn project_with_assets() -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(asset("a"));
    project.insert_asset(asset("b"));
    project.bins.push(kerframe_core::MediaBin {
        id: MediaBinId::from("existing"),
        name: "Existing".to_owned(),
        parent_id: None,
        asset_ids: vec![AssetId::from("a")],
    });
    project
}

fn engine() -> ProjectEngine {
    ProjectEngine::new(project_with_assets()).unwrap()
}

fn hierarchy_engine() -> ProjectEngine {
    let mut engine = engine();
    engine
        .apply(Transaction::new(
            "create bins",
            EditSource::Human,
            vec![
                EditCommand::CreateBin {
                    bin_id: MediaBinId::from("root"),
                    name: "  Shots  ".to_owned(),
                    parent_id: None,
                },
                EditCommand::CreateBin {
                    bin_id: MediaBinId::from("child"),
                    name: "Child".to_owned(),
                    parent_id: Some(MediaBinId::from("root")),
                },
            ],
        ))
        .unwrap();
    engine
}

#[test]
fn create_bins_trims_names_and_reports_changed_entities() {
    let mut engine = engine();
    let root = EditCommand::CreateBin {
        bin_id: MediaBinId::from("root"),
        name: "  Shots  ".to_owned(),
        parent_id: None,
    };
    let child = EditCommand::CreateBin {
        bin_id: MediaBinId::from("child"),
        name: "Child".to_owned(),
        parent_id: Some(MediaBinId::from("root")),
    };
    let outcome = engine
        .apply(Transaction::new(
            "create bins",
            EditSource::Human,
            vec![root, child],
        ))
        .unwrap();
    assert_eq!(engine.project().bins.len(), 3);
    assert_eq!(engine.project().bins[1].name, "Shots");
    assert_eq!(outcome.event.revision(), 1);
    let changed = match &outcome.event {
        kerframe_core::ProjectEvent::TransactionApplied {
            changed_entities, ..
        } => changed_entities,
        other => panic!("unexpected event {other:?}"),
    };
    assert!(changed.bins.contains(&MediaBinId::from("root")));
    assert!(changed.bins.contains(&MediaBinId::from("child")));
}

#[test]
fn move_rename_and_remove_bin_reparent_assets() {
    let mut engine = hierarchy_engine();
    engine
        .apply(Transaction::new(
            "move asset",
            EditSource::Human,
            vec![EditCommand::MoveAssetToBin {
                asset_id: AssetId::from("b"),
                bin_id: Some(MediaBinId::from("child")),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().bins[2].asset_ids, vec![AssetId::from("b")]);
    assert!(
        !engine.project().bins[0]
            .asset_ids
            .contains(&AssetId::from("b"))
    );

    engine
        .apply(Transaction::new(
            "move existing",
            EditSource::Human,
            vec![EditCommand::MoveAssetToBin {
                asset_id: AssetId::from("a"),
                bin_id: Some(MediaBinId::from("root")),
            }],
        ))
        .unwrap();
    assert!(engine.project().bins[0].asset_ids.is_empty());
    assert_eq!(engine.project().bins[1].asset_ids, vec![AssetId::from("a")]);

    engine
        .apply(Transaction::new(
            "rename bin",
            EditSource::Human,
            vec![EditCommand::RenameBin {
                bin_id: MediaBinId::from("root"),
                name: "Renamed".to_owned(),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().bins[1].name, "Renamed");

    // Removing the root re-parents its child to the root level and moves assets to parent/root.
    engine
        .apply(Transaction::new(
            "remove bin",
            EditSource::Human,
            vec![EditCommand::RemoveBin {
                bin_id: MediaBinId::from("root"),
            }],
        ))
        .unwrap();
    assert!(
        engine
            .project()
            .bins
            .iter()
            .all(|bin| bin.id != MediaBinId::from("root"))
    );
    assert_eq!(engine.project().bins[1].parent_id, None);
    // Asset "a" was in root, so removing root releases it to project root (no bin).
    assert!(
        engine
            .project()
            .bins
            .iter()
            .all(|bin| !bin.asset_ids.contains(&AssetId::from("a")))
    );
    assert_eq!(engine.project().bins[1].asset_ids, vec![AssetId::from("b")]);
}

#[test]
fn removed_bin_undo_redo_restores_and_retires_id() {
    let mut engine = hierarchy_engine();
    for (label, command) in [
        (
            "move asset",
            EditCommand::MoveAssetToBin {
                asset_id: AssetId::from("b"),
                bin_id: Some(MediaBinId::from("child")),
            },
        ),
        (
            "move existing",
            EditCommand::MoveAssetToBin {
                asset_id: AssetId::from("a"),
                bin_id: Some(MediaBinId::from("root")),
            },
        ),
        (
            "rename bin",
            EditCommand::RenameBin {
                bin_id: MediaBinId::from("root"),
                name: "Renamed".to_owned(),
            },
        ),
        (
            "remove bin",
            EditCommand::RemoveBin {
                bin_id: MediaBinId::from("root"),
            },
        ),
    ] {
        engine
            .apply(Transaction::new(label, EditSource::Human, vec![command]))
            .unwrap();
    }

    // Undo restores the removed bin and membership.
    engine.undo().unwrap();
    assert!(
        engine
            .project()
            .bins
            .iter()
            .any(|bin| bin.id == MediaBinId::from("root"))
    );
    assert_eq!(engine.project().bins[1].asset_ids, vec![AssetId::from("a")]);
    // Redo removes it again.
    engine.redo().unwrap();
    assert!(
        engine
            .project()
            .bins
            .iter()
            .all(|bin| bin.id != MediaBinId::from("root"))
    );

    // Removed bin id is retired and cannot be reused.
    let result = engine.apply(Transaction::new(
        "reuse bin",
        EditSource::Human,
        vec![EditCommand::CreateBin {
            bin_id: MediaBinId::from("root"),
            name: "Bad".to_owned(),
            parent_id: None,
        }],
    ));
    assert!(matches!(
        result,
        Err(CoreError::DuplicateId {
            kind: "media_bin",
            ..
        })
    ));
}

#[test]
fn remove_bin_moves_assets_to_parent_and_remove_asset_cleans_bins() {
    let mut project = project_with_assets();
    project.bins.push(kerframe_core::MediaBin {
        id: MediaBinId::from("child"),
        name: "Child".to_owned(),
        parent_id: Some(MediaBinId::from("existing")),
        asset_ids: vec![AssetId::from("b")],
    });
    project.validate().unwrap();
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "remove child",
            EditSource::Human,
            vec![EditCommand::RemoveBin {
                bin_id: MediaBinId::from("child"),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().bins.len(), 1);
    let parent = &engine.project().bins[0];
    assert!(parent.asset_ids.contains(&AssetId::from("a")));
    assert!(parent.asset_ids.contains(&AssetId::from("b")));

    engine
        .apply(Transaction::new(
            "remove asset",
            EditSource::Human,
            vec![EditCommand::RemoveAsset {
                asset_id: AssetId::from("b"),
            }],
        ))
        .unwrap();
    assert_eq!(engine.project().bins[0].asset_ids, vec![AssetId::from("a")]);

    // Removing asset with no clips also leaves no duplicate bins.
    project = engine.project().clone();
    project.validate().unwrap();
}

#[test]
fn bin_validation_rejects_cycles_duplicates_and_duplicate_membership() {
    let mut project = project_with_assets();
    project.bins.push(kerframe_core::MediaBin {
        id: MediaBinId::from("child"),
        name: "Child".to_owned(),
        parent_id: Some(MediaBinId::from("existing")),
        asset_ids: vec![AssetId::from("a")],
    });
    assert!(project.validate().is_err(), "asset in two bins");
    project.bins[1].asset_ids.clear();
    project.validate().unwrap();

    let mut cycle = project.clone();
    cycle.bins[0].parent_id = Some(MediaBinId::from("child"));
    assert!(cycle.validate().is_err());

    let mut self_parent = project.clone();
    self_parent.bins[0].parent_id = Some(MediaBinId::from("existing"));
    assert!(self_parent.validate().is_err());

    let mut unknown_parent = project.clone();
    unknown_parent.bins[0].parent_id = Some(MediaBinId::from("missing"));
    assert!(unknown_parent.validate().is_err());

    let mut empty_name = project.clone();
    empty_name.bins[0].name = "   ".to_owned();
    assert!(empty_name.validate().is_err());

    let mut duplicate_id = project.clone();
    duplicate_id.bins.push(kerframe_core::MediaBin {
        id: MediaBinId::from("existing"),
        name: "Dup".to_owned(),
        parent_id: None,
        asset_ids: Vec::new(),
    });
    assert!(duplicate_id.validate().is_err());

    let mut unknown_asset = project.clone();
    unknown_asset.bins[0]
        .asset_ids
        .push(AssetId::from("missing"));
    assert!(unknown_asset.validate().is_err());

    let mut engine = ProjectEngine::new(project).unwrap();
    for cmd in [
        EditCommand::CreateBin {
            bin_id: MediaBinId::from("existing"),
            name: "Dup".to_owned(),
            parent_id: None,
        },
        EditCommand::CreateBin {
            bin_id: MediaBinId::from("new"),
            name: "   ".to_owned(),
            parent_id: None,
        },
        EditCommand::CreateBin {
            bin_id: MediaBinId::from("new"),
            name: "New".to_owned(),
            parent_id: Some(MediaBinId::from("missing")),
        },
        EditCommand::RenameBin {
            bin_id: MediaBinId::from("missing"),
            name: "X".to_owned(),
        },
        EditCommand::RenameBin {
            bin_id: MediaBinId::from("existing"),
            name: " ".to_owned(),
        },
        EditCommand::RemoveBin {
            bin_id: MediaBinId::from("missing"),
        },
        EditCommand::MoveAssetToBin {
            asset_id: AssetId::from("missing"),
            bin_id: None,
        },
        EditCommand::MoveAssetToBin {
            asset_id: AssetId::from("a"),
            bin_id: Some(MediaBinId::from("missing")),
        },
    ] {
        let before = engine.project().clone();
        assert!(
            engine
                .apply(Transaction::new("bad", EditSource::Human, vec![cmd]))
                .is_err()
        );
        assert_eq!(engine.project(), &before);
    }
    assert!(engine.fresh_media_bin_id("existing").as_str() != "existing");
}

#[test]
fn bin_commands_serde_and_legacy_project_without_bins() {
    let json = r#"{
        "schema_version": 1,
        "canvas": {"width": 640, "height": 360, "fps": {"num": 30, "den": 1}, "sample_rate": 48000, "color_space": "bt709"},
        "timeline": {"tracks": []}
    }"#;
    let project: Project = serde_json::from_str(json).unwrap();
    assert!(project.bins.is_empty());
    project.validate().unwrap();

    let tx = Transaction::new(
        "tx",
        EditSource::Agent,
        vec![
            EditCommand::CreateBin {
                bin_id: MediaBinId::from("b"),
                name: "Bin".to_owned(),
                parent_id: None,
            },
            EditCommand::RenameBin {
                bin_id: MediaBinId::from("b"),
                name: "Renamed".to_owned(),
            },
            EditCommand::RemoveBin {
                bin_id: MediaBinId::from("b"),
            },
            EditCommand::MoveAssetToBin {
                asset_id: AssetId::from("a"),
                bin_id: None,
            },
        ],
    );
    let encoded = serde_json::to_string(&tx).unwrap();
    let decoded: Transaction = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, tx);
    let _ = Arc::new(Project::new(CanvasSettings::default()));
}
