# Kerframe

Kerframe is a native video editor (NLE) written in Rust: editing, audio, and GPU export. It works both as a desktop application and as an MCP server for an AI agent operating on the same project.

<p align="center">
  <a href="https://github.com/B0R9F3D9/kerframe/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/B0R9F3D9/kerframe/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-1.100.1-CE422B?style=flat-square&logo=rust&logoColor=white" alt="Rust 1.100.1"></a>
  <a href="https://wgpu.rs"><img src="https://img.shields.io/badge/wgpu-27.0.1-4862A3?style=flat-square" alt="wgpu 27.0.1"></a>
  <a href="https://iced.rs"><img src="https://img.shields.io/badge/iced-0.14.0-3676AB?style=flat-square" alt="iced 0.14.0"></a>
  <a href="https://ffmpeg.org"><img src="https://img.shields.io/badge/FFmpeg-8.0.1-007808?style=flat-square&logo=ffmpeg&logoColor=white" alt="FFmpeg 8.0.1"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0--or--later-green?style=flat-square" alt="License"></a>
</p>

![Kerframe Editor](docs/screenshots/hero.webp)

## Key Features

- **Editing:** multi-track timeline, ripple/linked/J-L-cut editing, multi-selection, Copy/Paste Attributes, fades, Track Lock/Hide, markers, gap removal, and J/K/L shuttle.
- **Color and compositing:** layers with transform, crop, and alpha blending; color conversion driven by stream metadata.
- **Audio:** mixer, EQ, compressor, gate, limiter, ducking, live LUFS meter, and 2-pass normalization.
- **Export:** H.264/HEVC/AV1/ProRes/DNxHR, 8/10-bit output, built-in presets, In/Out range, and chapters.
- **MCP:** the agent can inspect the project, import and edit clips, render frames and contact sheets, and start exports. Use `Ctrl+Z` to undo an agent edit.
- **Interface:** timeline with GPU waveforms and thumbnails, inspector, HUD, built-in themes, and user JSON themes.
- **Performance & diagnostics:** GPU compositing, Audio Conform cache, preview/proxy/`.peaks` caches, HUD telemetry, logs, `kerframe doctor`, and a diagnostic bundle.

## Highlights

![Kerframe Features Overview](docs/screenshots/features.webp)

### Built-in & Custom Themes

![Kerframe Themes](docs/screenshots/themes.webp)

## Planned

Additional effects and color grading, masks, transitions, compositing layers, a keyframe editor, speed control, and zero-copy paths. See the [roadmap](docs/ROADMAP.md) for details.

## How It Works

- The workspace has nine crates with an acyclic dependency graph enforced by `make check-dag`; `kerframe-core` owns the project model, typed commands, and `Undo/Redo`, and all edits go through `ProjectEngine::apply`.
- `kerframe_render::Compositor` renders frames on `wgpu`; preview, export, and MCP frame rendering share the same shaders and color pipeline. `kerframe-media` wraps FFmpeg through `rsmpeg`, `kerframe-audio` handles PCM/DSP and `cpal`, and `kerframe-session` orchestrates loading, playback, and export.
- Export runs as `Decode → GPU Composite → Encode + Mux` on an isolated GPU context. Cross-platform CI validates rendering on `WARP` (DX12), `llvmpipe` (Vulkan), and Metal.

## Platforms

Release bundles are built for Windows `x86_64`, Linux `x86_64`, and macOS `arm64`; other targets can be built from source (the Linux FFmpeg setup script installs an `x86_64` prebuilt). Requires a hardware GPU (discrete or integrated/UMA); software fallbacks `WARP`/`llvmpipe` are available for compatibility and CI.

The macOS release archive is ad-hoc signed. If macOS blocks the unpacked binary, clear the quarantine flag with `xattr -dr com.apple.quarantine kerframe` before launching it.

## Quick Start

Requirements: Rust (Edition 2024, see [rust-toolchain.toml](rust-toolchain.toml)), GPL FFmpeg 8.x shared libraries and development headers (see [build requirements](docs/ARCHITECTURE.md#52-rsmpeg-ffmpeg-and-licensing)). FFmpeg 9.x is not supported.

- Linux x86_64 — run `./scripts/setup-ffmpeg-linux.sh` and `make check-ffmpeg`.
- Windows x64 — run `.\scripts\setup-ffmpeg-win.ps1` in PowerShell. Use `-Force` to replace an existing installation. Restart the terminal.
- macOS arm64 — run `bash scripts/ci/macos-ffmpeg.sh`, `export FFMPEG8_PREFIX="$HOME/ffmpeg8-gpl"` and `make check-ffmpeg`.

```bash
# Launch the GUI editor (or use: make editor-release)
cargo run --release -p kerframe-cli -- editor

# CLI tools
cargo run -p kerframe-cli -- encoders
cargo run -p kerframe-cli -- probe clip.mp4
cargo run --release -p kerframe-cli -- render project.kerframe.json out.mp4 --encoder libx264 --crf 18
cargo run --release -p kerframe-cli -- render project.kerframe.json master.mp4 --encoder libx265 --pixel-format yuv420p10le --encoder-speed quality
```

## Documentation

| Document                                               | Contents                                                             |
| :----------------------------------------------------- | :------------------------------------------------------------------- |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)         | System boundaries, data flow, ownership, coordinates, color, license |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md)           | Data model, `.kerframe.json`, commands, transactions                 |
| [`docs/MEDIA_AND_RENDER.md`](docs/MEDIA_AND_RENDER.md) | Decoder, shaders, export, audio, diagnostics                         |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md)       | Themes, UI layout, HUD, and export window                            |
| [`docs/MCP_SPEC.md`](docs/MCP_SPEC.md)                 | MCP transport, `McpHost`, and tools                                  |
| [`docs/ROADMAP.md`](docs/ROADMAP.md)                   | Phases, checklists, and Definition of Done                           |
| [`CHANGELOG.md`](CHANGELOG.md)                         | Notable changes and release history                                  |

## License

Copyright © 2026 Kerframe contributors. You may redistribute and modify Kerframe code and documentation under the [GNU General Public License](LICENSE), version 3 or any later version (`GPL-3.0-or-later`). Kerframe comes without warranty. [NOTICE-MIT](NOTICE-MIT) preserves the notice for contributions received under MIT. Third-party components retain their own licenses.

Each [release](https://github.com/B0R9F3D9/kerframe/releases) includes `kerframe-<tag>-sources.tar.gz` alongside the binaries. See `THIRD_PARTY_LICENSES` and `FFMPEG-CONFIG.txt` in the bundle for component revisions, sources and configuration.

Screenshots include cropped and composited frames from [Sintel](https://durian.blender.org/about/), © 2010 Blender Foundation, licensed under [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).

`jpeg-encoder` notice (IJG)

> This software is based in part on the work of the Independent JPEG Group.
