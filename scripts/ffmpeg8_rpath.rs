fn emit_ffmpeg_rpath(has_bin_targets: bool) {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../scripts/ffmpeg8_rpath.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    println!("cargo:rerun-if-env-changed=KERFRAME_RELEASE_BUILD");
    println!("cargo:rerun-if-env-changed=FFMPEG8_PREFIX");
    println!("cargo:rerun-if-env-changed=HOME");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-changed=../../scripts/pkg-config-ffmpeg8.sh");

    let libdir = ffmpeg_libdir();
    if let Some(libdir) = libdir.as_deref() {
        // Other pkg-config build scripts (alsa-sys, wayland-sys) add
        // `-L /usr/lib` first on Arch; put the FFmpeg 8 libdir ahead of it so
        // the linker does not pick the system FFmpeg 9 soname. Emit for every
        // crate so test/example harnesses inherit the search path too, and
        // before the release-packaging branch that only changes the rpath.
        println!("cargo:rustc-link-search=native={libdir}");
    }
    if has_bin_targets && release_packaging() {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,$ORIGIN/lib");
        return;
    }
    // `rustc-link-arg-tests` only reaches integration tests; lib/bin unit-test
    // harnesses need `rustc-link-arg` to resolve FFmpeg 8 under bare `cargo test`.
    // Old-style DT_RPATH (not DT_RUNPATH) is required so transitive FFmpeg
    // dependencies such as libswresample resolve from the same libdir.
    if let Some(libdir) = libdir.as_deref() {
        println!("cargo:rustc-link-arg=-Wl,--disable-new-dtags,-rpath,{libdir}");
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "build script queries FFmpeg 8 pkg-config libdir during compilation"
)]
fn ffmpeg_libdir() -> Option<String> {
    let output = std::process::Command::new("../../scripts/pkg-config-ffmpeg8.sh")
        .args(["--variable=libdir", "libavcodec"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let libdir = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if libdir.is_empty()
        || libdir == "/usr/lib"
        || libdir == "/usr/lib64"
        || libdir == "/usr/local/lib"
        || !std::path::Path::new(&libdir).is_dir()
    {
        return None;
    }
    Some(libdir)
}

fn release_packaging() -> bool {
    std::env::var("KERFRAME_RELEASE_BUILD").is_ok_and(|value| {
        let value = value.trim();
        !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
    })
}
