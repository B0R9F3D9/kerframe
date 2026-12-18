//! End-to-end native self-spawn through the actual Kerframe binary.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use kerframe_core::{AssetKind, EncoderInfo};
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

fn worker(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kerframe"));
    command.env("PATH", dir.join("no-external-tools"));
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
fn lgpl_software_candidates_return_typed_results() -> TestResult {
    let root = tempfile::tempdir()?;
    for candidate in ["libopenh264", "libsvtav1"] {
        let output = worker(root.path())
            .args(["--internal-probe-encoders", "--candidate", candidate])
            .output()?;
        assert_clean(&output, root.path());
        let encoders: Vec<EncoderInfo> = parse_worker_json(&output.stdout)?;
        assert_eq!(encoders.len(), 1);
        assert_eq!(encoders[0].id, candidate);
        assert_eq!(encoders[0].available, encoders[0].reason.is_none());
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
        .env("PATH", root.path().join("no-external-tools"))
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
        .env("PATH", root.path().join("no-external-tools"))
        .env("KERFRAME_DIAGNOSTICS_DIR", &diagnostics)
        .args(["encoders", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "encoders stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let encoders: Vec<EncoderInfo> = serde_json::from_slice(&output.stdout)?;
    assert_eq!(encoders.len(), 21);
    Ok(())
}
