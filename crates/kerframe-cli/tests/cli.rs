//! End-to-end CLI tests: `probe` JSON output, `encoders` diagnostics, isolated probes,
//! `doctor` Diagnostic Bundle generation and `render` (a `.kerframe.json` with two video tracks,
//! alpha, crop and transform through the GPU compositor into a valid H.264 MP4 with stage timings
//! in the diagnostic log).

#![expect(
    clippy::disallowed_methods,
    reason = "CLI integration tests invoke the built kerframe binary"
)]

use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::{
    Animated, AssetId, CanvasSettings, Clip, ClipId, ColorSpace, Crop, Project, Rational, Track,
    TrackId, TrackKind, Vec2,
};
use kerframe_media::{INTERNAL_WORKER_JSON_PREFIX, asset_from_probe, probe_file};
use kerframe_session::save_project_atomic;

type TestResult = Result<(), Box<dyn Error>>;

fn parse_worker_json(stdout: &str) -> Result<serde_json::Value, Box<dyn Error>> {
    for line in stdout.lines().rev() {
        if let Some(payload) = line.trim().strip_prefix(INTERNAL_WORKER_JSON_PREFIX) {
            return Ok(serde_json::from_str(payload)?);
        }
    }
    Ok(serde_json::from_str(stdout)?)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kerframe-cli-{name}-{}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn configured_tool(env_var: &str) -> Option<PathBuf> {
    let configured = std::env::var_os(env_var)?;
    let path = PathBuf::from(configured);
    path.is_file().then_some(path)
}

fn resolve_tool(tool: &str) -> PathBuf {
    let name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    let mut prefixes = Vec::new();
    if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX")
        && !prefix.is_empty()
    {
        prefixes.push(PathBuf::from(prefix));
    }
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        prefixes.push(
            PathBuf::from(local_app_data)
                .join("kerframe")
                .join("ffmpeg8"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        prefixes.push(home.join(".local/share/kerframe/ffmpeg8"));
        prefixes.push(home.join("ffmpeg8"));
    }
    prefixes.push(PathBuf::from("/opt/ffmpeg8"));
    prefixes.push(PathBuf::from("/opt/homebrew/opt/ffmpeg@8"));
    prefixes.push(PathBuf::from("/usr/local/opt/ffmpeg@8"));
    for prefix in prefixes {
        let candidate = prefix.join("bin").join(&name);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path_var) {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

fn ffmpeg_bin() -> PathBuf {
    configured_tool("KERFRAME_FFMPEG").unwrap_or_else(|| resolve_tool("ffmpeg"))
}

fn ffprobe_bin() -> PathBuf {
    if let Some(path) = configured_tool("KERFRAME_FFPROBE") {
        return path;
    }
    let ffmpeg = ffmpeg_bin();
    if let Some(parent) = ffmpeg.parent() {
        let sibling = parent.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling;
        }
    }
    resolve_tool("ffprobe")
}

#[cfg(target_os = "linux")]
fn apply_linux_library_path(command: &mut Command, program: &Path) {
    let Some(bin_dir) = program.parent() else {
        return;
    };
    if bin_dir.file_name() != Some(std::ffi::OsStr::new("bin")) {
        return;
    }
    let Some(prefix) = bin_dir.parent() else {
        return;
    };
    if prefix.as_os_str().is_empty() {
        return;
    }
    let lib_dir = prefix.join("lib");
    if !lib_dir.is_dir()
        || lib_dir.as_path() == Path::new("/usr/lib")
        || lib_dir.as_path() == Path::new("/usr/lib64")
        || lib_dir.as_path() == Path::new("/usr/local/lib")
    {
        return;
    }
    let mut entries = vec![lib_dir];
    if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH")
        && !existing.is_empty()
    {
        entries.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(entries) {
        command.env("LD_LIBRARY_PATH", joined);
    }
}

fn tool_command(program: &Path) -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new(program);
        apply_linux_library_path(&mut command, program);
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new(program)
    }
}

fn ffmpeg_command() -> Command {
    tool_command(&ffmpeg_bin())
}

fn ffprobe_command() -> Command {
    tool_command(&ffprobe_bin())
}

fn require_tool(tool: &str) -> TestResult {
    let program = match tool {
        "ffmpeg" => ffmpeg_bin(),
        "ffprobe" => ffprobe_bin(),
        other => PathBuf::from(other),
    };
    let status = tool_command(&program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{} -version exited with {status}", program.display()).into()),
        Err(error) => Err(format!("{tool} is required for CLI tests: {error}").into()),
    }
}

fn run_checked(command: &mut Command, label: &str) -> Result<String, Box<dyn Error>> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) -> TestResult {
    let pixel_count = usize::try_from(width * height)?;
    let mut raw = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        raw.extend_from_slice(&rgba);
    }
    let size = format!("{width}x{height}");
    let path_string = path.to_string_lossy().into_owned();
    let mut child = ffmpeg_command()
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &size,
            "-r",
            "30",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            &path_string,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err("ffmpeg PNG fixture has no stdin".into());
    };
    stdin.write_all(&raw)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg PNG fixture failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

#[test]
fn encoders_json_reports_real_probe_results() -> TestResult {
    require_tool("ffmpeg")?;
    let stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe")).args(["encoders", "--json"]),
        "kerframe encoders --json",
    )?;
    let parsed: serde_json::Value = serde_json::from_str(&stdout)?;
    let list = parsed
        .as_array()
        .ok_or("encoders --json must print a JSON array")?;
    if list.is_empty() {
        return Err("encoders --json returned an empty list".into());
    }
    let mut saw_h264 = false;
    for entry in list {
        if entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .is_none()
        {
            return Err("encoder entry is missing string field `id`".into());
        }
        if entry
            .get("available")
            .and_then(serde_json::Value::as_bool)
            .is_none()
        {
            return Err("encoder entry is missing bool field `available`".into());
        }
        if entry.get("codec").and_then(serde_json::Value::as_str) == Some("h264") {
            saw_h264 = true;
        }
    }
    if !saw_h264 {
        return Err("encoder list does not include H.264 candidates".into());
    }
    Ok(())
}

#[test]
fn encoders_table_lists_candidates_without_json() -> TestResult {
    require_tool("ffmpeg")?;
    let stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe")).arg("encoders"),
        "kerframe encoders",
    )?;
    if !stdout.lines().any(|line| line.contains("h264_nvenc")) {
        return Err(format!("encoder table is missing h264_nvenc:\n{stdout}").into());
    }
    if !stdout.lines().any(|line| line.contains("libsvtav1")) {
        return Err(format!("encoder table is missing libsvtav1:\n{stdout}").into());
    }
    if stdout.trim_start().starts_with('[') {
        return Err("table output unexpectedly looks like JSON".into());
    }
    Ok(())
}

#[test]
fn probe_missing_file_exits_nonzero_with_context() -> TestResult {
    let dir = TempDir::new("missing_probe")?;
    let missing = dir.path().join("does_not_exist.mkv");
    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .arg("probe")
        .arg(&missing)
        .output()?;
    if output.status.success() {
        return Err("probe on a missing file must fail".into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("failed to probe") || !stderr.contains("does_not_exist.mkv") {
        return Err(format!("probe error is missing path context:\n{stderr}").into());
    }
    Ok(())
}

#[test]
fn editor_missing_project_exits_nonzero_with_context() -> TestResult {
    let dir = TempDir::new("missing_editor_project")?;
    let missing = dir.path().join("absent.kerframe.json");
    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .arg("editor")
        .arg(&missing)
        .output()?;
    if output.status.success() {
        return Err("editor on a missing project must fail".into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("failed to load project") || !stderr.contains("absent.kerframe.json") {
        return Err(format!("editor error is missing path context:\n{stderr}").into());
    }
    Ok(())
}

#[test]
fn render_missing_project_exits_nonzero_with_context() -> TestResult {
    let dir = TempDir::new("missing_project")?;
    let missing = dir.path().join("absent.kerframe.json");
    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .arg("render")
        .arg(&missing)
        .arg(dir.path().join("out.mp4"))
        .output()?;
    if output.status.success() {
        return Err("render on a missing project must fail".into());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("failed to load project") || !stderr.contains("absent.kerframe.json") {
        return Err(format!("render error is missing project context:\n{stderr}").into());
    }
    Ok(())
}

fn alpha_crop_project(dir: &TempDir, width: u32, height: u32) -> Result<Project, Box<dyn Error>> {
    let bg_path = dir.path().join("bg.mkv");
    let bg_path_string = bg_path.to_string_lossy().into_owned();
    run_checked(
        ffmpeg_command().args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0000FF:s=160x90:r=30:d=0.5",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-pix_fmt",
            "yuvj420p",
            &bg_path_string,
        ]),
        "ffmpeg background fixture",
    )?;

    let alpha_path = dir.path().join("alpha.png");
    write_solid_png(&alpha_path, width, height, [255, 0, 0, 128])?;

    let probe_stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args(["probe", bg_path.to_string_lossy().as_ref()]),
        "kerframe probe",
    )?;
    let probe_json: serde_json::Value = serde_json::from_str(&probe_stdout)?;
    if probe_json["metadata"]["width"].as_u64() != Some(160)
        || probe_json["metadata"]["height"].as_u64() != Some(90)
        || probe_json["kind"].as_str() != Some("video")
    {
        return Err(format!("unexpected probe output: {probe_stdout}").into());
    }

    let bg_probe = probe_file(&bg_path)?;
    let bg_asset = asset_from_probe(AssetId::from("bg"), &bg_path, dir.path(), &bg_probe);
    let alpha_probe = probe_file(&alpha_path)?;
    let fg_asset = asset_from_probe(AssetId::from("fg"), &alpha_path, dir.path(), &alpha_probe);

    let canvas = CanvasSettings {
        width,
        height,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    };
    let mut project = Project::new(canvas);
    project
        .assets
        .insert(bg_asset.id.clone(), Arc::new(bg_asset));
    project
        .assets
        .insert(fg_asset.id.clone(), Arc::new(fg_asset));

    let mut bg_track = Track::new(TrackId::from("bg"), TrackKind::Video, "Background");
    bg_track.clips.push(Arc::new(Clip::new_media(
        ClipId::from("bg-clip"),
        AssetId::from("bg"),
        0,
        0,
        500_000,
    )));
    let mut fg_track = Track::new(TrackId::from("fg"), TrackKind::Video, "Overlay");
    let mut fg_clip = Clip::new_media(ClipId::from("fg-clip"), AssetId::from("fg"), 0, 0, 500_000);
    fg_clip.transform.position = Animated::Static(Vec2::new(0.5, 0.0));
    fg_clip.transform.scale = Animated::Static(0.5);
    fg_clip.crop = Crop {
        left: 0.1,
        right: 0.1,
        top: 0.05,
        bottom: 0.05,
    };
    fg_track.clips.push(Arc::new(fg_clip));
    project.timeline.tracks = vec![Arc::new(bg_track), Arc::new(fg_track)];

    Ok(project)
}

fn check_render_metadata(output_path: &Path, width: u32, height: u32) -> TestResult {
    let exported = probe_file(output_path)?;
    if exported.metadata.width != width
        || exported.metadata.height != height
        || exported.metadata.video_codec.as_deref() != Some("h264")
    {
        return Err(format!("unexpected exported metadata: {:?}", exported.metadata).into());
    }
    if !exported.metadata.audio_streams.is_empty() {
        return Err(format!(
            "video-only export must have no audio streams, found: {:?}",
            exported.metadata.audio_streams
        )
        .into());
    }
    if !(400_000..=600_000).contains(&exported.metadata.duration_us) {
        return Err(format!(
            "expected ~0.5 s export, got {} us",
            exported.metadata.duration_us
        )
        .into());
    }
    if exported.metadata.fps != Some(Rational::new(30, 1)) {
        return Err(format!("expected 30 fps export, got {:?}", exported.metadata.fps).into());
    }

    let count_stdout = run_checked(
        ffprobe_command().args([
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_read_frames",
            "-of",
            "json",
            output_path.to_string_lossy().as_ref(),
        ]),
        "ffprobe frame count",
    )?;
    let count_json: serde_json::Value = serde_json::from_str(&count_stdout)?;
    let frames = count_json["streams"][0]["nb_read_frames"]
        .as_str()
        .and_then(|value| value.parse::<u32>().ok());
    if frames != Some(15) {
        return Err(format!("expected 15 frames, ffprobe reported {frames:?}").into());
    }

    Ok(())
}

fn check_cropped_overlay(output_path: &Path, width: u32, height: u32) -> TestResult {
    let frame = ffmpeg_command()
        .args([
            "-v",
            "error",
            "-i",
            output_path.to_string_lossy().as_ref(),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()?;

    if !frame.status.success() {
        return Err(format!(
            "failed to decode exported frame: {}",
            String::from_utf8_lossy(&frame.stderr)
        )
        .into());
    }
    let rgb = frame.stdout;
    let expected_len = usize::try_from(width * height * 3)?;
    if rgb.len() != expected_len {
        return Err(format!(
            "decoded frame has {} bytes, expected {expected_len}",
            rgb.len()
        )
        .into());
    }

    let pixel = |x: usize, y: usize| -> [u8; 3] {
        let offset = (y * width as usize + x) * 3;
        [rgb[offset], rgb[offset + 1], rgb[offset + 2]]
    };
    let is_background = |sample: [u8; 3]| sample[2] >= 150 && sample[0] <= 110;
    let background = pixel(20, 45);
    if !is_background(background) {
        return Err(format!("background region is not blue: {background:?}").into());
    }
    let overlay = pixel(120, 45);
    if overlay[0] < 110 || overlay[2] < 110 || overlay[1] > 100 {
        return Err(format!(
            "alpha overlay must blend semi-transparent red over blue, got {overlay:?}"
        )
        .into());
    }
    // Crop trims 10% from each horizontal side: an uncropped 80x45 overlay would cover
    // x in [80, 160], while the cropped overlay spans x in [88, 152] (center 120).
    for x in [83_usize, 156] {
        let cropped_out = pixel(x, 45);
        if !is_background(cropped_out) {
            return Err(format!(
                "pixel ({x},45) lies in the cropped-out side band and must stay blue, got {cropped_out:?}"
            )
            .into());
        }
    }

    Ok(())
}

fn check_render_bundle(dir: &TempDir, project_path: &Path, diag_dir: &Path) -> TestResult {
    // `kerframe doctor`: writes sanitized bundle zip and creates session logs in diag_dir.
    let bundle_path = dir.path().join("bundle.zip");
    let doctor_json = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args(["doctor", "--project"])
            .arg(project_path)
            .args(["--output"])
            .arg(&bundle_path)
            .args(["--skip-encoder-probe", "--json"])
            .env("KERFRAME_DIAGNOSTICS_DIR", diag_dir),
        "kerframe doctor",
    )?;

    let doctor_val: serde_json::Value = serde_json::from_str(&doctor_json)?;
    if !bundle_path.exists() {
        return Err("doctor bundle zip was not created".into());
    }
    if doctor_val["included_project"] != serde_json::Value::Bool(true) {
        return Err(format!("expected sanitized project in doctor report: {doctor_val}").into());
    }

    let bundle_reader = fs::File::open(&bundle_path)?;
    let mut archive = zip::ZipArchive::new(bundle_reader)?;
    for required_entry in [
        "banner.json",
        "doctor_summary.txt",
        "project.sanitized.kerframe.json",
    ] {
        let mut content = String::new();
        archive
            .by_name(required_entry)?
            .read_to_string(&mut content)?;
        if content.trim().is_empty() {
            return Err(format!("empty doctor zip entry: {required_entry}").into());
        }
    }
    let logs = doctor_val["logs_included"]
        .as_array()
        .ok_or("doctor report logs_included must be an array")?;
    if logs.is_empty() {
        return Err("doctor zip must include at least one session log".into());
    }
    for log_entry in logs {
        let name = log_entry.as_str().ok_or("log filename must be a string")?;
        let mut log_body = String::new();
        archive
            .by_name(&format!("logs/{name}"))?
            .read_to_string(&mut log_body)?;
        if !log_body.contains("kerframe") {
            return Err(format!("unexpected empty/invalid log logs/{name}").into());
        }
    }
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx)?;
        let name = entry.name()?;
        if name.ends_with(".mp4") || name.ends_with(".png") {
            return Err(format!("diagnostic zip must omit media files, found {name}").into());
        }
    }

    Ok(())
}

#[test]
fn render_two_video_tracks_with_alpha_crop_transform_and_stage_timings() -> TestResult {
    require_tool("ffmpeg")?;
    require_tool("ffprobe")?;
    let dir = TempDir::new("render")?;
    let width = 160_u32;
    let height = 90_u32;

    let project = alpha_crop_project(&dir, width, height)?;
    let project_path = dir.path().join("project.kerframe.json");
    save_project_atomic(&project, &project_path)?;
    let output_path = dir.path().join("out.mp4");
    let diag_dir = dir.path().join("diag");

    // No --encoder: exercises auto-selection with VBR (compatible with GPL and LGPL/HW encoders).
    let render_output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .args(["render"])
        .arg(&project_path)
        .arg(&output_path)
        .args(["--bitrate", "4000"])
        .env("RUST_LOG", "info")
        .env("KERFRAME_DIAGNOSTICS_DIR", &diag_dir)
        .output()?;

    if !render_output.status.success() {
        return Err(format!(
            "kerframe render failed with {}: {}",
            render_output.status,
            String::from_utf8_lossy(&render_output.stderr)
        )
        .into());
    }

    let diagnostics = String::from_utf8_lossy(&render_output.stderr);
    for field in [
        "kerframe startup banner",
        "export_completed",
        "decode_total_ms",
        "composite_total_ms",
        "encode_total_ms",
        "bottleneck",
    ] {
        if !diagnostics.contains(field) {
            return Err(format!("diagnostic log is missing `{field}`:\n{diagnostics}").into());
        }
    }

    check_render_metadata(&output_path, width, height)?;
    check_cropped_overlay(&output_path, width, height)?;
    check_render_bundle(&dir, &project_path, &diag_dir)
}

#[test]
fn internal_probe_workers_isolate_candidates_without_diagnostics() -> TestResult {
    let dir = TempDir::new("probe-workers")?;
    let internal_diag = dir.path().join("internal_diag");
    let single_candidate_stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args(["--internal-probe-encoders", "--candidate", "h264_amf"])
            .env("KERFRAME_DIAGNOSTICS_DIR", &internal_diag),
        "kerframe --internal-probe-encoders --candidate h264_amf",
    )?;
    let single_candidate: serde_json::Value = parse_worker_json(&single_candidate_stdout)?;
    let arr = single_candidate
        .as_array()
        .ok_or("--internal-probe-encoders must print a JSON array")?;
    if arr.len() != 1 || arr[0]["id"].as_str() != Some("h264_amf") {
        return Err(format!("--candidate must isolate strictly one encoder, got: {arr:?}").into());
    }
    let _ = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args(["--internal-probe-decoders"])
            .env("KERFRAME_DIAGNOSTICS_DIR", &internal_diag),
        "kerframe --internal-probe-decoders",
    )?;
    if internal_diag.exists() {
        return Err("--internal-probe-* must not create diagnostics directories".into());
    }

    Ok(())
}

#[test]
fn bench_command_outputs_valid_json_percentiles() -> TestResult {
    let dir = TempDir::new("bench-cli")?;
    let diag_dir = dir.path().join("diag");
    let stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args([
                "bench",
                "--resolution",
                "1080p",
                "--frames",
                "2",
                "--warmup",
                "1",
                "--format",
                "nv12",
                "--json",
            ])
            .env("KERFRAME_DIAGNOSTICS_DIR", &diag_dir),
        "kerframe bench",
    )?;
    let parsed: serde_json::Value = serde_json::from_str(&stdout)?;
    let results = parsed["results"]
        .as_array()
        .ok_or("bench results must be a JSON array")?;
    if results.len() != 1 || results[0]["width"] != 1920 || results[0]["height"] != 1080 {
        return Err(format!("unexpected bench payload: {parsed}").into());
    }
    if results[0]["fps"].as_f64().unwrap_or(0.0) <= 0.0 {
        return Err(format!("expected positive bench FPS: {parsed}").into());
    }
    Ok(())
}

#[test]
fn bench_command_pipelined_input_reports_pipeline_metrics() -> TestResult {
    require_tool("ffmpeg")?;
    let dir = TempDir::new("bench-input")?;
    let diag_dir = dir.path().join("diag");
    let input_path = dir.path().join("input.mkv");
    let input_string = input_path.to_string_lossy().into_owned();
    run_checked(
        ffmpeg_command().args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30:duration=0.5",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-pix_fmt",
            "yuvj420p",
            &input_string,
        ]),
        "ffmpeg bench input fixture",
    )?;
    let Some(encoder) = kerframe_media::detect_software_encoders()
        .into_iter()
        .find(|e| e.available && matches!(e.id.as_str(), "libopenh264" | "libx264"))
        .map(|e| e.id)
    else {
        return Ok(());
    };
    let stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args([
                "bench",
                "--input",
                &input_string,
                "--encoder",
                &encoder,
                "--pipelined",
                "--frames",
                "5",
                "--warmup",
                "0",
                "--format",
                "yuv420p",
                "--json",
            ])
            .env("KERFRAME_DIAGNOSTICS_DIR", &diag_dir),
        "kerframe bench --input",
    )?;
    let parsed: serde_json::Value = serde_json::from_str(&stdout)?;
    if parsed["mode"].as_str() != Some("input-pipelined") {
        return Err(format!("unexpected bench input mode: {parsed}").into());
    }
    let pipelined = &parsed["pipelined"];
    if parsed["format"] != pipelined["pixel_format"]
        || pipelined["frames"].as_u64() != Some(5)
        || pipelined["requested_frames"].as_u64() != Some(5)
        || pipelined["warmup_frames"].as_u64() != Some(0)
        || pipelined["fps"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["encoder"].as_str() != Some(encoder.as_str())
        || pipelined["pcie_copies_per_frame"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["pcie_bytes_per_frame"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["decoder"].as_str().unwrap_or("").is_empty()
        || pipelined["decode"]["p50_ms"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["composite"]["p50_ms"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["encode"]["p50_ms"].as_f64().unwrap_or(0.0) <= 0.0
        || pipelined["frame_interval"]["p50_ms"]
            .as_f64()
            .unwrap_or(0.0)
            <= 0.0
    {
        return Err(format!("unexpected bench input payload: {parsed}").into());
    }
    Ok(())
}

#[test]
fn bench_command_project_mode_honors_range_and_warmup() -> TestResult {
    require_tool("ffmpeg")?;
    let dir = TempDir::new("bench-project")?;
    let diag_dir = dir.path().join("diag");
    let input_path = dir.path().join("input.mkv");
    let input_string = input_path.to_string_lossy().into_owned();
    run_checked(
        ffmpeg_command().args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=30:duration=0.5",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-pix_fmt",
            "yuvj420p",
            &input_string,
        ]),
        "ffmpeg bench project fixture",
    )?;
    let probe = probe_file(&input_path)?;
    let asset = asset_from_probe(
        AssetId::from("bench-asset"),
        &input_path,
        dir.path(),
        &probe,
    );
    let mut project = Project::new(CanvasSettings {
        width: 160,
        height: 90,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    });
    project.assets.insert(asset.id.clone(), Arc::new(asset));
    let mut track = Track::new(TrackId::from("bench-track"), TrackKind::Video, "Video");
    track.clips.push(Arc::new(Clip::new_media(
        ClipId::from("bench-clip"),
        AssetId::from("bench-asset"),
        0,
        0,
        500_000,
    )));
    project.timeline.tracks = vec![Arc::new(track)];
    let project_path = dir.path().join("bench.kerframe.json");
    save_project_atomic(&project, &project_path)?;
    let Some(encoder) = kerframe_media::detect_software_encoders()
        .into_iter()
        .find(|e| e.available && matches!(e.id.as_str(), "libopenh264" | "libx264"))
        .map(|e| e.id)
    else {
        return Ok(());
    };
    let stdout = run_checked(
        Command::new(env!("CARGO_BIN_EXE_kerframe"))
            .args([
                "bench",
                "--project",
                project_path.to_string_lossy().as_ref(),
                "--encoder",
                &encoder,
                "--pipelined",
                "--range",
                "0:500000",
                "--warmup",
                "2",
                "--format",
                "yuv420p",
                "--json",
            ])
            .env("KERFRAME_DIAGNOSTICS_DIR", &diag_dir),
        "kerframe bench --project",
    )?;
    let parsed: serde_json::Value = serde_json::from_str(&stdout)?;
    if parsed["mode"].as_str() != Some("project-pipelined") {
        return Err(format!("unexpected bench project mode: {parsed}").into());
    }
    let pipelined = &parsed["pipelined"];
    if pipelined["source_kind"].as_str() != Some("project")
        || pipelined["warmup_frames"].as_u64() != Some(2)
        || pipelined["frames"].as_u64() != Some(13)
        || pipelined["requested_frames"].as_u64() != Some(13)
        || pipelined["range_us"][0].as_i64() != Some(0)
        || pipelined["range_us"][1].as_i64() != Some(500_000)
        || pipelined["pcie_bytes_per_frame"].as_f64().unwrap_or(0.0) <= 0.0
    {
        return Err(format!("unexpected bench project payload: {parsed}").into());
    }
    Ok(())
}
