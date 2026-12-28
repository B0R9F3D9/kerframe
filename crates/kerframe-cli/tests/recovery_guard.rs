use std::process::Command;

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "integration test spawns the built kerframe binary to verify the internal-mode guard"
)]
fn internal_probe_never_creates_recovery_artifacts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("data");
    let output = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .env("KERFRAME_DIAGNOSTICS_DIR", &base)
        .args([
            "--internal-probe-encoders",
            "--candidate",
            "not_a_real_encoder",
        ])
        .output()
        .expect("run internal probe");
    assert!(
        output.status.success(),
        "internal probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !base.join("recovery").exists(),
        "recovery directory created"
    );
    assert!(
        !base.join("autosaves").exists(),
        "autosaves directory created"
    );
    assert!(!base.join("logs").exists(), "internal worker created logs");
}
