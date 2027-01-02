# Vendored patches

The [workspace manifest](../Cargo.toml) selects the Rust crates through `[patch.crates-io]`.

## iced_wgpu 0.14.0

- [hooks.rs](iced_wgpu/src/hooks.rs) and [window/compositor.rs](iced_wgpu/src/window/compositor.rs) let the host select a surface-compatible adapter, create the shared UI and preview device through `DeviceFactory`, and report initialization failures. Each editor run owns a hook generation so an old window cannot clear a newer run's callbacks. Window hooks expose the native window and let macOS configure the surface before the first frame.
- The [manifest](iced_wgpu/Cargo.toml) leaves backend features to the workspace and enables `wgpu/parking_lot` by default. The compositor tries the host's fallback backend in a separate instance so loading the primary backend does not initialize unrelated drivers.
- `CompositorHooks::dx12_flags` supplies the [same flags used by export](../crates/kerframe-render/src/device/init.rs) whenever the window instance includes DX12. The host strips `VALIDATION` and `GPU_BASED_VALIDATION` after environment overrides. Enabling the D3D12 debug layer after device creation can reset live devices in the process ([#42](https://github.com/B0R9F3D9/kerframe/issues/42)).
- `device_loss_hook()` exposes the host's `is_device_lost` callback. The compositor skips surface configuration and acquisition after reported loss. It checks again after submission, before notifying the window or presenting. In wgpu 27, both presenting and dropping an acquired frame can panic on a lost device. The compositor retains that final frame until process exit so the editor can save recovery data. The check cannot detect a loss that the device callback has yet to report.
- Window presentation and [offscreen submission](iced_wgpu/src/lib.rs) notify the host so preview slots can be released after GPU completion. A skipped presentation sends no completion notification.
- [text.rs](iced_wgpu/src/text.rs) invalidates shaped text buffers when the font database version changes so newly available fallback glyphs appear in cached text.

See [Media and render §2.1](../docs/MEDIA_AND_RENDER.md#21-pipeline-and-export-pipeline) for device ownership and preview scheduling.

## iced_graphics 0.14.0

- [text.rs](iced_graphics/src/text.rs) builds the initial font database from bundled fonts and uses `sys-locale` for locale selection. The host can load system faces in the background to keep font discovery off the startup path. [Paragraphs](iced_graphics/src/text/paragraph.rs) track the database version so layout refreshes after discovery.
- The [manifest](iced_graphics/Cargo.toml) maps the optional `kamadak-exif` feature to the `exif` crate name used by image orientation code.

## bindgen

The [manifest](bindgen/Cargo.toml) and [re-export](bindgen/src/lib.rs) provide the version slot required by `rusty_ffmpeg` while using a generator that exposes FFmpeg structure fields with libclang 23. See [Architecture §5.2](../docs/ARCHITECTURE.md#52-rsmpeg-ffmpeg-and-licensing) for the version constraints.

## SVT-AV1 4.0.1 on macOS

The [macOS FFmpeg build](../scripts/ci/macos-ffmpeg.sh) applies the [reference buffer patch](svt-av1/macos-reference-semaphore.patch) before compiling the static encoder. The macOS FFmpeg cache key includes the patch.

SVT can finish with reference slots still reserved. During encoder teardown, libdispatch raises `SIGTRAP` if a semaphore's count is below its creation value. The patch creates `ref_buffer_available_semaphore` at zero and posts one permit per slot before workers start. This preserves the full reference pool during encoding and allows disposal with outstanding reservations once workers have stopped.

The [native export test](../crates/kerframe-session/tests/native_export.rs) exercises short vertical AV1 exports across rate controls and bit depths. The macOS build also checks that FFmpeg can close and decode short CBR and CRF outputs.
