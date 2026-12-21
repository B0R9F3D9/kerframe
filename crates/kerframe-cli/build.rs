include!("../../scripts/ffmpeg8_rpath.rs");

fn main() {
    println!("cargo:rerun-if-env-changed=KERFRAME_GIT_COMMIT");
    if let Some(repo_root) = repository_root() {
        for relative in [".git/HEAD", ".git/refs", ".git/packed-refs"] {
            let path = repo_root.join(relative);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }

    let commit = std::env::var("KERFRAME_GIT_COMMIT")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=KERFRAME_GIT_COMMIT={commit}");
    emit_ffmpeg_rpath(true);
}

fn repository_root() -> Option<std::path::PathBuf> {
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    Some(manifest_dir.join("../.."))
}

#[expect(
    clippy::disallowed_methods,
    reason = "build script reads the repository commit for release diagnostics"
)]
fn git_commit() -> Option<String> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(std::path::Path::new(&manifest_dir))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let commit = String::from_utf8(output.stdout).ok()?;
    let commit = commit.trim();
    (!commit.is_empty()).then(|| commit.to_owned())
}
