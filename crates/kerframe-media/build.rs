include!("../../scripts/ffmpeg8_rpath.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/log_callback.c");
    cc::Build::new()
        .file("src/log_callback.c")
        .compile("kerframe_log");
    emit_ffmpeg_rpath(false);
}
