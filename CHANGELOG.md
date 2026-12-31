# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Initial development](https://github.com/B0R9F3D9/kerframe/commits/949c5c0429304bdc7c09a1f856f6b99520e47d70)

### Added

- Core project model, `.kerframe.json` schema v1, typed `EditCommand`/`PropertyChange`/`AnimatedProperty`, transactions, structurally shared `Undo/Redo`, coalescing, and history API.
- Nine-crate Rust workspace with an enforced acyclic dependency graph (`make check-dag`), FFmpeg 8 bindings/build setup, and cross-platform CI on software GPU adapters (`WARP`, `llvmpipe`, Metal).
- Media pipeline: probe, VFR/PTS index, hardware and CPU decoding, frame cache, decode scheduler, Audio Conform cache, `.peaks`, preview/filmstrip thumbnails (`.tpack`), proxy generation, and Fast Lossless remux.
- GPU compositor on `wgpu`: linear `Rgba16Float` pipeline, color conversion and LUT support, WGSL shaders, output tiers (Tier 1/2/3), native `MediaEncoder` export/muxing on an isolated `GpuContext`, progress/cancellation, and export presets.
- Audio engine: planar `f32` mixer, `rubato`/varispeed resampling, `cpal` playback with lock-free `rtrb`, master clock, DSP chain (EQ, compressor, gate, limiter, ducking), micro-fades/crossfades, LUFS meter, and 2-pass loudness normalization.
- Desktop editor (`iced`): multi-track timeline with GPU waveforms and filmstrip, player/preview, on-canvas gizmos, inspector, media pool/explorer, settings, command palette, themes, HUD/telemetry drawer, background jobs, export window, and crash recovery.
- Live MCP server: local IPC and authenticated loopback transport, `McpHost`, project state and editing tools, asset/subtitle import, audio analysis, frame/contact-sheet rendering, export controls, and agent edit highlighting.
- CLI commands: `editor`, `render`, `probe`, `encoders`, `doctor`, and `bench`.
- Embedded Geist fonts, Lucide icon font, built-in themes, and user theme/preset persistence.
- Architecture, schema, media/render, design-system, MCP, and roadmap documentation, plus this changelog.

### Changed

- Refactored crates into domain modules: session services, standalone design kit, UI topology, and shader co-location.
- Unified preview/export GPU contracts, validation locking, native probe/export paths, encoder capability probing, and codec option validation.
- Improved timeline ergonomics, live audio gain overrides, undo coalescing, 5-tab inspector, export modal progressive disclosure, and settings UI.
- Simplified and deduplicated documentation, translated it to English, and synced contracts with implementation.

### Fixed

- Audio clock publication, journal replay, autosave ordering, and recovery across GPU restarts.
- Preview synchronization/lookahead, HUD frame-budget pacing, macOS sRGB Metal layer, cursor/design regressions, and command palette review findings.
- FFmpeg option validation, `moov` reserve and `faststart` fallback, codec probe races, and export cancellation/finalization edge cases.
- CI/UTF-8 checks, Windows MSVC and Linux VAAPI/OpenH264 build issues, and macOS quit/termination handling.
- Documentation contract mismatches and broken cross-references.

### Removed

- Legacy `ffmpeg` CLI dependency from runtime, probe, and export paths.
- Stray root output file and unused vendored dependencies.
- Duplicated documentation blocks, hardware-specific hardcoding, and outdated status notes.
