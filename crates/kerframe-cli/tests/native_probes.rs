//! End-to-end native self-spawn through the actual Kerframe binary.

#![expect(
    clippy::disallowed_methods,
    reason = "native probe tests self-spawn the built kerframe binary"
)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use kerframe_core::AssetKind;
use kerframe_core::export::EncoderInfo;
use kerframe_media::{
    DecoderProbeInfo, INTERNAL_WORKER_JSON_PREFIX, ProbeResult, probe_file_isolated,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parse_worker_json<T: serde::de::DeserializeOwned>(stdout: &[u8]) -> Result<T, TestError> {
    let text = std::str::from_utf8(stdout)?;
    for line in text.lines().rev() {
        if let Some(payload) = line.trim().strip_prefix(INTERNAL_WORKER_JSON_PREFIX) {
            return Ok(serde_json::from_str(payload)?);
        }
    }
    Ok(serde_json::from_slice(stdout)?)
}

type TestError = Box<dyn std::error::Error>;

#[cfg(not(windows))]
fn isolated_path(dir: &Path) -> std::ffi::OsString {
    dir.join("no-external-tools").into_os_string()
}

#[cfg(windows)]
fn isolated_path(_dir: &Path) -> std::ffi::OsString {
    let mut directories = Vec::new();
    if let Some(prefix) = std::env::var_os("FFMPEG8_PREFIX") {
        let bin = Path::new(&prefix).join("bin");
        let dll_dir = Path::new(&prefix)
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("kerframe-ffmpeg-dlls");
        if std::fs::create_dir_all(&dll_dir).is_ok()
            && let Ok(entries) = std::fs::read_dir(&bin)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dll = path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
                if !is_dll {
                    continue;
                }
                let dest = dll_dir.join(entry.file_name());
                if dest.exists() {
                    continue;
                }
                if std::fs::hard_link(&path, &dest).is_err() && !dest.exists() {
                    let _ = std::fs::copy(&path, &dest);
                }
            }
            directories.push(dll_dir);
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        let root = std::path::PathBuf::from(root);
        directories.push(root.join("System32"));
        directories.push(root);
    }
    std::env::join_paths(directories).unwrap_or_default()
}

fn worker(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kerframe"));
    command.env("PATH", isolated_path(dir));
    command.env("KERFRAME_DIAGNOSTICS_DIR", dir.join("no-diagnostics"));
    command
}

fn assert_clean(output: &Output, dir: &Path) {
    assert!(
        output.status.success(),
        "worker stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!dir.join("no-diagnostics").exists());
}

#[test]
fn import_uses_linked_libraries_without_cli_on_path() -> TestResult {
    let root = tempfile::tempdir()?;
    let wav = root.path().join("probe sample.wav");
    let mut file = std::fs::File::create(&wav)?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&68u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8_000u32.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&32u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 32]);
    file.write_all(&bytes)?;
    drop(file);
    let output = worker(root.path())
        .arg("--internal-probe-asset")
        .arg(&wav)
        .output()?;
    assert_clean(&output, root.path());
    let probe: ProbeResult = parse_worker_json(&output.stdout)?;
    assert_eq!(probe.kind, AssetKind::Audio);
    assert_eq!(probe.metadata.duration_us, 2_000);
    assert_eq!(probe.metadata.audio_streams[0].sample_rate, 8_000);
    assert_eq!(probe.metadata.audio_streams[0].channels, 1);
    let isolated = probe_file_isolated(
        Path::new(env!("CARGO_BIN_EXE_kerframe")),
        &wav,
        Duration::from_secs(5),
    )?;
    assert_eq!(isolated, probe);
    Ok(())
}

#[test]
fn codec_workers_have_typed_results_without_diagnostics_or_external_executables() -> TestResult {
    let root = tempfile::tempdir()?;
    let output = worker(root.path())
        .args(["--internal-probe-encoders", "--candidate", "libx264"])
        .output()?;
    assert_clean(&output, root.path());
    let encoders: Vec<EncoderInfo> = parse_worker_json(&output.stdout)?;
    assert_eq!(encoders.len(), 1);
    assert_eq!(encoders[0].id, "libx264");
    assert_eq!(encoders[0].available, encoders[0].reason.is_none());

    // A non-host candidate still returns typed, explicit unavailability.
    let other = if cfg!(target_os = "macos") {
        "d3d11va"
    } else {
        "videotoolbox"
    };
    let output = worker(root.path())
        .args(["--internal-probe-decoders", "--candidate", other])
        .output()?;
    assert_clean(&output, root.path());
    let decoders: Vec<DecoderProbeInfo> = parse_worker_json(&output.stdout)?;
    assert_eq!(decoders.len(), 1);
    assert_eq!(decoders[0].id, other);
    assert!(!decoders[0].available);
    assert!(
        decoders[0]
            .reason
            .as_deref()
            .is_some_and(|why| why.contains("not available"))
    );
    Ok(())
}

#[test]
fn gpl_software_candidates_encode_and_report_profiles() -> TestResult {
    let root = tempfile::tempdir()?;
    for candidate in ["libx264", "libx265", "libsvtav1"] {
        let output = worker(root.path())
            .args(["--internal-probe-encoders", "--candidate", candidate])
            .output()?;
        assert_clean(&output, root.path());
        let encoders: Vec<EncoderInfo> = parse_worker_json(&output.stdout)?;
        assert_eq!(encoders.len(), 1);
        assert_eq!(encoders[0].id, candidate);
        let info = &encoders[0];
        assert!(info.available, "{candidate}: {:?}", info.reason);
        assert!(info.reason.is_none());
        let caps = &info.capabilities;
        assert!(
            caps.supported_pixel_formats
                .iter()
                .any(|f| f.as_str() == "yuv420p10le")
        );
        if candidate != "libsvtav1" {
            assert!(caps.supports_b_frames && caps.supports_aq && caps.supports_lookahead);
            assert!(
                caps.supported_pixel_formats
                    .iter()
                    .any(|f| f.as_str() == "yuv422p10le")
            );
            assert!(caps.supported_levels.iter().any(|level| level == "4.1"));
        }
    }
    Ok(())
}

#[test]
fn internal_worker_failures_never_create_diagnostics_or_recovery() -> TestResult {
    let root = tempfile::tempdir()?;
    let output = worker(root.path())
        .args(["--internal-probe-asset"])
        .arg(root.path().join("missing.mp4"))
        .output()?;
    assert!(!output.status.success());
    assert!(!root.path().join("no-diagnostics").exists());
    assert!(!root.path().join("no-diagnostics").join("crash").exists());
    Ok(())
}

#[test]
fn release_cli_paths_do_not_require_external_ffmpeg_tools() -> TestResult {
    let root = tempfile::tempdir()?;
    let wav = root.path().join("cli probe.wav");
    let mut file = std::fs::File::create(&wav)?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&68u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8_000u32.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&32u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 32]);
    file.write_all(&bytes)?;
    drop(file);

    let diagnostics = root.path().join("diag");
    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .env("PATH", isolated_path(root.path()))
        .env("KERFRAME_DIAGNOSTICS_DIR", &diagnostics)
        .arg("probe")
        .arg(&wav)
        .output()?;
    assert!(
        output.status.success(),
        "probe stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let probe: ProbeResult = serde_json::from_slice(&output.stdout)?;
    assert_eq!(probe.kind, AssetKind::Audio);

    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .env("PATH", isolated_path(root.path()))
        .env("KERFRAME_DIAGNOSTICS_DIR", &diagnostics)
        .args(["encoders", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "encoders stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let encoders: Vec<EncoderInfo> = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        encoders.len(),
        kerframe_media::encoder_candidate_ids().count()
    );
    Ok(())
}

fn make_tone_project(dir: &Path) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use kerframe_core::{
        AssetId, CanvasSettings, Clip, ClipId, Project, Track, TrackId, TrackKind,
    };
    let size = 48_000u32 * 2;
    let wav = dir.join("sine.wav");
    let mut file = std::fs::File::create(&wav)?;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&48_000u32.to_le_bytes())?;
    file.write_all(&96_000u32.to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&size.to_le_bytes())?;
    for frame in 0..48_000 {
        let sample = (std::f32::consts::TAU * 440.0 * frame as f32 / 48_000.0).sin();
        file.write_all(&((sample * 900.0).round() as i16).to_le_bytes())?;
    }
    drop(file);
    let probe = kerframe_media::probe_file(&wav)?;
    let id = AssetId::from("tone");
    let asset = kerframe_media::asset_from_probe(id.clone(), &wav, dir, &probe);
    let mut project = Project::new(CanvasSettings {
        width: 80,
        height: 64,
        sample_rate: 44_100,
        ..CanvasSettings::default()
    });
    project.insert_asset(asset);
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Tone");
    track.push_clip(Clip::new_media(ClipId::from("clip"), id, 0, 0, 1_000_000));
    project.push_track(track);
    let path = dir.join("tone.kerframe.json");
    kerframe_session::save_project_atomic(&project, &path)?;
    Ok(path)
}

#[test]
fn export_muxes_aac_and_opus_without_an_external_ffmpeg_and_normalizes_range() -> TestResult {
    let dir = tempfile::tempdir()?;
    let project = make_tone_project(dir.path())?;
    let found = kerframe_media::detect_software_encoders()
        .into_iter()
        .find(|candidate| candidate.available && candidate.codec == "h264")
        .ok_or("no linked CPU H.264 encoder")?;
    for (name, codec) in [("selected.mp4", "aac"), ("selected.mkv", "opus")] {
        let out = dir.path().join(name);
        let mut command = worker(dir.path());
        command.arg("render").arg(&project).arg(&out).args([
            "--encoder",
            &found.id,
            "--bitrate",
            "1200",
            "--preset",
            "ultrafast",
            "--include-audio",
            "--audio-codec",
            codec,
            "--in-us",
            "50000",
            "--out-us",
            "790000",
        ]);
        if codec == "opus" {
            command.arg("--no-normalization");
        }
        let status = command.output()?;
        assert!(
            status.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let probe = kerframe_media::probe_file(&out)?;
        let track = probe
            .metadata
            .audio_streams
            .first()
            .ok_or("missing muxed audio")?;
        assert_eq!(track.codec, codec);
        assert_eq!(track.channels, 2);
        assert_eq!(
            track.sample_rate,
            if codec == "opus" { 48_000 } else { 44_100 }
        );
        assert!((720_000..820_000).contains(&probe.metadata.duration_us));
        let asset = kerframe_media::asset_from_probe(
            kerframe_core::AssetId::from("muxed"),
            &out,
            dir.path(),
            &probe,
        );
        let pcm = kerframe_media::decode_audio_chunk(&asset, track.stream_index, 0, 730_000)?;
        let mut meter = kerframe_audio::LoudnessMeter::new(track.sample_rate)?;
        meter.push(
            pcm.channel(0).ok_or("left")?,
            pcm.channel(1).ok_or("right")?,
        )?;
        let lufs = meter
            .reading()?
            .integrated_lufs
            .ok_or("no output loudness")?;
        if codec == "aac" {
            assert!(
                (lufs + 14.0).abs() < 1.0,
                "normalized AAC output was {lufs} LUFS"
            );
            let bytes = std::fs::read(&out)?;
            let moov = bytes
                .windows(4)
                .position(|w| w == b"moov")
                .ok_or("missing moov")?;
            let mdat = bytes
                .windows(4)
                .position(|w| w == b"mdat")
                .ok_or("missing mdat")?;
            assert!(moov < mdat, "MP4 is not faststart");
        } else {
            assert!(
                lufs < -26.0,
                "Opus was unexpectedly normalized: {lufs} LUFS"
            );
        }
    }
    Ok(())
}

fn make_empty_project(dir: &Path) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use kerframe_core::{CanvasSettings, Project};
    let project = Project::new(CanvasSettings {
        width: 64,
        height: 64,
        sample_rate: 48_000,
        ..CanvasSettings::default()
    });
    let path = dir.join("empty.kerframe.json");
    kerframe_session::save_project_atomic(&project, &path)?;
    Ok(path)
}

#[test]
fn render_cli_validates_audio_options_before_starting_and_handles_empty_project() -> TestResult {
    let root = tempfile::tempdir()?;
    let tone = make_tone_project(root.path())?;
    let found = kerframe_media::detect_software_encoders()
        .into_iter()
        .find(|candidate| candidate.available && candidate.codec == "h264")
        .ok_or("no linked CPU H.264 encoder")?;
    for (flag, value) in [("--crf", "NaN"), ("--bitrate", "0")] {
        let out = root.path().join(format!("invalid-{flag}.mp4"));
        let output = worker(root.path())
            .arg("render")
            .arg(&tone)
            .arg(&out)
            .args(["--encoder", &found.id, "--include-audio", flag, value])
            .output()?;
        assert!(!output.status.success(), "{flag} {value} must fail");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("invalid export options"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!out.exists());
    }

    let out = root.path().join("override.mp4");
    let output = worker(root.path())
        .arg("render")
        .arg(&tone)
        .arg(&out)
        .args([
            "--encoder",
            &found.id,
            "--bitrate",
            "1200",
            "--encoder-option",
            "g=30",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "encoder option override failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out.exists());

    let empty = make_empty_project(root.path())?;
    let out = root.path().join("empty.mp4");
    let output = worker(root.path())
        .arg("render")
        .arg(&empty)
        .arg(&out)
        .args([
            "--encoder",
            &found.id,
            "--bitrate",
            "1200",
            "--preset",
            "ultrafast",
            "--include-audio",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "empty project with audio failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out.exists());
    Ok(())
}
