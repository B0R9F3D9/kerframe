use super::*;
use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, online_asset};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use zip::ZipArchive;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kerframe_cli_{prefix}_{}_{id}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rotate_logs_retains_most_recent_files() {
    let dir = TempDir::new("rotate");
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    for index in 0..14_u32 {
        fs::write(logs.join(format!("kerframe-{index:04}-1.log")), "entry").unwrap();
    }
    fs::write(logs.join("unrelated.txt"), "keep").unwrap();

    let removed = rotate_logs(&logs, MAX_RETAINED_LOGS).unwrap();
    assert_eq!(removed, 4);
    let remaining = list_matching_files(&logs, "kerframe-", ".log").unwrap();
    assert_eq!(remaining.len(), 10);
    assert!(remaining[0].ends_with("kerframe-0004-1.log"));
    assert!(logs.join("unrelated.txt").exists());
}

#[test]
fn crash_report_writes_lock_free_recovery_snapshot_and_trace() {
    let dir = TempDir::new("crash");
    let paths = DiagnosticPaths::from_base_dir(dir.path());
    let project = Project::new(CanvasSettings::default());
    let snapshot = Arc::new(ArcSwapOption::from(Some(Arc::new(ProjectSnapshot::new(
        7, project,
    )))));

    let (crash_path, recovery_path) = write_crash_report(
        &paths,
        &snapshot,
        "simulated panic",
        Some("src/main.rs:10:5"),
        "frame 0: test_fn",
    )
    .unwrap();
    assert!(crash_path.exists());
    let crash_text = fs::read_to_string(&crash_path).unwrap();
    assert!(crash_text.contains("simulated panic"));
    assert!(crash_text.contains("frame 0: test_fn"));

    let recovery_path = recovery_path.expect("recovery snapshot must be written");
    let loaded = kerframe_core::load_project_file(&recovery_path).unwrap();
    assert_eq!(loaded.canvas, CanvasSettings::default());
}

#[test]
fn diagnostic_bundle_sanitizes_user_paths_and_omits_media() {
    let dir = TempDir::new("bundle");
    let mut paths = DiagnosticPaths::from_base_dir(dir.path());
    let layout_path = dir.path().join("layout.json");
    let mut layout = kerframe_ui::UiLayout::default();
    layout
        .explorer_favorites
        .push(PathBuf::from("/mnt/SecretClient"));
    layout.save_to(&layout_path).unwrap();
    paths.layout = Some(layout_path);
    fs::create_dir_all(&paths.logs_dir).unwrap();
    fs::create_dir_all(&paths.crash_dir).unwrap();
    for i in 0..3_u32 {
        fs::write(
            paths.logs_dir.join(format!("kerframe-{i:04}-1.log")),
            format!("log {i} from /Users/alice_secret/Movies/clip.mp4"),
        )
        .unwrap();
    }
    fs::write(
        paths.crash_dir.join("crash-0001-1.txt"),
        "panic at /Users/alice_secret/Desktop/file\n at /rustc/abc/panicking.rs:218",
    )
    .unwrap();

    let mut project = Project::new(CanvasSettings::default());
    project.metadata.name = "Secret Client Shoot".to_owned();
    project.metadata.author = Some("alice_secret".to_owned());
    let mut asset = online_asset(Asset::new(
        AssetId::from("v1"),
        AssetKind::Video,
        "footage/alice_secret_raw.mp4",
        "/Users/alice_secret/Movies/alice_secret_raw.mp4",
        AssetMetadata {
            width: 1920,
            height: 1080,
            duration_us: 1_000_000,
            ..AssetMetadata::default()
        },
    ));
    asset.relative_path = "/Users/alice_secret/Movies/alice_secret_raw.mp4".to_owned();
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    assert!(project.validate().is_ok());

    let sanitized = sanitize_project_for_bundle(&project);
    assert!(sanitized.validate().is_ok());
    assert_eq!(sanitized.metadata.name, "<redacted>");
    assert_eq!(sanitized.metadata.author, None);
    let safe_asset = sanitized.assets.get(&AssetId::from("v1")).unwrap();
    assert_eq!(safe_asset.relative_path, "redacted://v1.mp4");
    assert!(safe_asset.fallback_absolute_path.is_empty());

    let export_config = ExportConfig {
        output_path: "/Users/alice_secret/Desktop/final_export.mp4".to_owned(),
        ..ExportConfig::default()
    };
    let bundle_zip = dir.path().join("doctor-bundle.zip");
    let report = build_diagnostic_bundle_with_env(
        &bundle_zip,
        &paths,
        &DoctorBundleOptions {
            current_log: None,
            source: BundleSource::Editor(None),
            project: Some(&project),
            export_config: Some(&export_config),
        },
        Some(Path::new("/Users/alice_secret")),
        Some("alice_secret"),
    )
    .unwrap();

    assert!(bundle_zip.exists());
    assert!(matches!(
        report.banner.gpu,
        GpuDiagnosticStatus::Unavailable { .. }
    ));
    assert_eq!(report.logs_included.len(), 2);
    assert_eq!(
        report.logs_included,
        vec!["kerframe-0001-1.log", "kerframe-0002-1.log"]
    );
    assert_eq!(
        report.crash_dump_included.as_deref(),
        Some("crash-0001-1.txt")
    );

    let reader = File::open(&bundle_zip).unwrap();
    let mut archive = ZipArchive::new(reader).unwrap();

    let mut banner_json = String::new();
    archive
        .by_name("banner.json")
        .unwrap()
        .read_to_string(&mut banner_json)
        .unwrap();
    let banner_val: serde_json::Value = serde_json::from_str(&banner_json).unwrap();
    assert_eq!(
        banner_val["kerframe_version"].as_str(),
        Some(env!("CARGO_PKG_VERSION"))
    );

    let mut summary_txt = String::new();
    archive
        .by_name("doctor_summary.txt")
        .unwrap()
        .read_to_string(&mut summary_txt)
        .unwrap();
    assert!(summary_txt.contains("Kerframe "));
    assert!(summary_txt.contains("FFmpeg ("));

    for log_name in &report.logs_included {
        let mut log_content = String::new();
        archive
            .by_name(&format!("logs/{log_name}"))
            .unwrap()
            .read_to_string(&mut log_content)
            .unwrap();
        assert!(
            !log_content.to_ascii_lowercase().contains("alice_secret"),
            "username leaked in logs/{log_name}: {log_content}"
        );
        assert!(log_content.contains("<PATH>"));
        assert!(!log_content.contains("clip.mp4"));
    }

    let mut crash_content = String::new();
    archive
        .by_name("crash/crash-0001-1.txt")
        .unwrap()
        .read_to_string(&mut crash_content)
        .unwrap();
    assert!(!crash_content.to_ascii_lowercase().contains("alice_secret"));
    assert!(crash_content.contains("<HOME>/Desktop/file"));
    assert!(crash_content.contains("/rustc/abc/panicking.rs:218"));
    let mut layout = String::new();
    archive
        .by_name("ui_layout.json")
        .unwrap()
        .read_to_string(&mut layout)
        .unwrap();
    assert!(!layout.contains("SecretClient"));
    assert!(archive.by_name("settings.sanitized.json").is_err());
    assert!(archive.by_name("encoder_cache.json").is_err());

    let mut proj_json = String::new();
    archive
        .by_name("project.sanitized.kerframe.json")
        .unwrap()
        .read_to_string(&mut proj_json)
        .unwrap();
    assert!(!proj_json.contains("alice_secret"));
    assert!(proj_json.contains("redacted://v1.mp4"));
    assert!(!proj_json.contains(".mp4\"") || proj_json.contains("redacted://v1.mp4"));

    let mut cfg_json = String::new();
    archive
        .by_name("export_config.json")
        .unwrap()
        .read_to_string(&mut cfg_json)
        .unwrap();
    assert!(!cfg_json.contains("alice_secret"));
    assert!(cfg_json.contains("redacted://export.mp4"));

    assert_eq!(
        sanitize_text(
            "err in /HOME/DevUser/proj",
            Some(Path::new("/home/devuser")),
            Some("devuser")
        ),
        "err in <HOME>/proj"
    );
}

#[test]
fn sanitize_text_preserves_json_keys_with_short_usernames_and_redacts_paths_case_insensitively() {
    let input = r#"{"id": "v1", "dev": "/dev/dri/renderD128", "path": "C:\\Users\\Id\\Desktop\\clip.mp4", "alt": "/Volumes/alice_work/clip.mp4", "other": "/Users/ALICE/Movies"}"#;
    let out_short = sanitize_text(input, Some(Path::new(r"C:\users\id")), Some("id"));
    let parsed: serde_json::Value = serde_json::from_str(&out_short).expect("valid JSON");
    assert_eq!(parsed["id"], "v1");
    assert_eq!(parsed["dev"], "/dev/dri/renderD128");
    assert_eq!(parsed["path"], r"<HOME>\Desktop\clip.mp4");

    let plain_win = sanitize_text(
        r"panic in C:\Users\Id\AppData",
        Some(Path::new(r"C:\users\id")),
        Some("id"),
    );
    assert_eq!(plain_win, r"panic in <HOME>\AppData");

    let out_alice = sanitize_text(input, Some(Path::new("/Users/alice")), Some("alice"));
    assert!(out_alice.contains("<HOME>/Movies"));
    let out_alice_root = sanitize_text(
        r#"{"id": "v1", "path": "/Volumes/Alice/file.mov"}"#,
        Some(Path::new("/Users/alice")),
        Some("alice"),
    );
    let parsed_alice: serde_json::Value = serde_json::from_str(&out_alice_root).unwrap();
    assert_eq!(parsed_alice["id"], "v1");
    assert_eq!(parsed_alice["path"], "/Volumes/<USER>/file.mov");
}
#[test]
fn rotation_caps_total_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    File::create(dir.path().join("kerframe-1.log"))?.set_len(100 * 1024 * 1024)?;
    fs::write(dir.path().join("kerframe-2.log"), "new")?;
    assert_eq!(rotate_logs(dir.path(), 10)?, 1);
    assert!(dir.path().join("kerframe-2.log").exists());
    Ok(())
}

#[test]
fn bundle_scrubs_native_paths_and_authentication_lines() {
    let log = scrub_log(concat!(
        "ffmpeg: Opening 'file:/mnt/client/private clip.mov'\n",
        "error path=D:\\client\\private clip.mov\n",
        "Authorization: BeArEr private-token\n",
        "gpu_ready driver=123\n",
    ));
    assert!(!log.contains("private"));
    assert!(!log.contains("client"));
    assert!(log.contains("gpu_ready driver=123"));
}

#[test]
fn log_paths_preserve_fields_quotes_and_slashes() {
    for (input, expected) in [
        (
            r#"error="cannot open <HOME>/clip.mp4: permission denied" width=7"#,
            r#"error="cannot open <PATH>: permission denied" width=7"#,
        ),
        (
            r#"error="cannot open /mnt/client clip.mp4" retry=true"#,
            r#"error="cannot open <PATH>" retry=true"#,
        ),
        (
            r#"path=\"client clip.mov\" elapsed_ms=2"#,
            r#"path=\"<PATH>\" elapsed_ms=2"#,
        ),
        (
            r#"path="/mnt/foo\"bar.mov" width=7"#,
            r#"path="<PATH>" width=7"#,
        ),
        ("path=/mnt/O'Connor (1).mov fps=25", "path=<PATH> fps=25"),
        (
            "Decode / Composite pass 1 / 2",
            "Decode / Composite pass 1 / 2",
        ),
        (
            "path=/mnt/work/a b.mov width=99 elapsed_ms=12",
            "path=<PATH> width=99 elapsed_ms=12",
        ),
        (
            r#"path="C:\Users\Name\a b.mov" error=bad"#,
            r#"path="<PATH>" error=bad"#,
        ),
        (
            "Opening 'file:/mnt/client/a b.mp4' for reading",
            "Opening '<PATH>' for reading",
        ),
        (
            r#"error=\"bad packet\" path=clip.mov key=3"#,
            r#"error=\"bad packet\" path=<PATH> key=3"#,
        ),
        (
            "source=<HOME>/Movies/nda.mov ok=true",
            "source=<PATH> ok=true",
        ),
        (r#"dir C:\foo\\" next=1"#, r#"dir <PATH>" next=1"#),
    ] {
        assert_eq!(scrub_log(input).trim_end(), expected);
    }
}
