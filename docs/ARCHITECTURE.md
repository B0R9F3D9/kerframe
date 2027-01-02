# Kerframe — Architecture and Technical Contracts

System boundaries, flows, ownership, coordinates, color, and licensing. Model details are in [`CORE_SCHEMA.md`](CORE_SCHEMA.md), media and rendering in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), UI in [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), MCP in [`MCP_SPEC.md`](MCP_SPEC.md).

## 1. Product and Boundaries

**Kerframe** is a cross-platform desktop NLE in Rust for everyday editing (web video, gameplay, short clips), designed for a human (GUI) and an AI agent (MCP) on a single timeline.

### Principles

1. **One space for human + agent:** all edits from the UI and MCP go through `ProjectEngine::apply(Transaction)` with a shared `Undo/Redo` history.
2. **One process = one project:** multiple projects are opened by independent `kerframe` instances.
3. **Single render pipeline:** preview, export, and MCP rendering (`render_frame`/`render_frames_batch`/`render_contact_sheet`) use one GPU compositor and shared shaders.
4. **Transparency:** the user sees the GPU backend, decoder, encoder, VRAM cache, stage timings, and ETA.
5. **Native Rust UI and engine:** `iced` + `wgpu` + `rsmpeg` + `cpal`.
6. **Themes and keyboard:** JSON themes (built-in, including `Shadcn Zinc`, and custom), Command Palette (`DESIGN_SYSTEM.md` 2.1), and hotkeys.

### Non-Goals

- Screen, webcam, or system audio capture.
- Built-in OCR/TTS. See `ROADMAP.md` for speech tools.
- Built-in 3D engine: 3D renders are imported as video with alpha or PNG sequences.
- Multiple projects in one window.

## 2. Platforms and Hardware

- **Target:** consumer PCs and laptops on `x86_64` and `arm64` with a hardware GPU (discrete or integrated/UMA) on Windows, macOS, and Linux. Graphics API selection is described in ["Editor GPU Backends"](#editor-gpu-backends).
- **Fallback:** `wgpu` software adapters (`WARP` on Windows, `llvmpipe` on Linux) and the software encoders in §5.2 for compatibility and CI.
- **Target formats:** 8/10-bit H.264, HEVC, AV1, ProRes/DNxHR; multitrack recordings and VFR clips.

## 3. Technology Stack

| Layer | Technologies | Responsibility |
| :--- | :--- | :--- |
| Language | Rust (Edition 2024, stable) | Entire codebase |
| GUI | `iced` 0.14+ (local patch `vendor/iced_wgpu`), two-layer `Canvas` | Interface, timeline, player `shader::Primitive` with `wgpu::TextureView` without copies, GPU waveform/filmstrip primitives |
| GPU | `wgpu` 27 + WGSL (`crates/kerframe-{render,design,ui}/shaders/*.wgsl`, `include_str!`) | Compositing, color conversion, effects, text, preview, and export |
| Media | `rsmpeg` (FFmpeg 8.x C API) | Decode, probe, HW decode, audio → `f32` PCM, `.peaks`, encoder/muxer, proxies, remux; all FFI/`unsafe` in `kerframe-media` |
| Audio | `rubato`, `signalsmith-stretch`/WSOLA, `cpal`, `rtrb` | `f32` DSP mixer, resampling/varispeed, pitch-preserved stretch, live LUFS meter and 2-pass normalization, ducking, lock-free output |
| Text | `cosmic-text` + `tiny-skia` | Rasterization of subtitles/overlays into `wgpu::Texture` |
| Data | `serde`, `serde_json` | `.kerframe.json`, commands, themes, settings |
| File dialogs | `rfd` (async API) | Native `Open`/`Save As`/`Relink Missing Media`/`l3_cache_dir`/`Export Still Frame`/export path dialogs; do not block the UI thread |
| MCP | `rmcp` | Local server and async trait `McpHost` |
| Async | `tokio`, `rayon`, OS threads | Background tasks, IPC/MCP, decode, DSP, export |
| Diagnostics | `tracing`, `tracing-appender`, `directories` | Per-session log rotation, startup banner, `kerframe doctor`, crash recovery |
| Allocator | `mimalloc` (in `kerframe-cli`) | Reduced fragmentation and page faults on 4K streams |

### Editor GPU Backends

For the window and preview, the editor creates `wgpu::Instance` with a single backend by default: Vulkan on Linux works without EGL initialization; DX12 on Windows works without loading Vulkan layers.

| Platform | Primary backend | On initialization failure |
| :--- | :--- | :--- |
| macOS | Metal | The editor reports the error without retrying. |
| Windows | DX12 | The editor creates a separate `wgpu::Instance` with Vulkan and selects a window-compatible adapter again. |
| Linux (Wayland and X11) | Vulkan | The editor writes diagnostics to the log. For manual testing, OpenGL ES is available via `WGPU_BACKEND=gl make editor`. On NVIDIA under Wayland, releasing EGL on exit can cause SIGSEGV. |

The `WGPU_BACKEND` variable sets the backend list instead of platform settings and disables automatic retry. If a software adapter is selected (`wgpu::DeviceType::Cpu`), the editor logs a `WARN` message with the adapter name and backend.

## 4. Workspace DAG and Crate Wiring

The crate graph is acyclic; dependency violations are forbidden.

### 4.1 Structure

```text
kerframe/
├── AGENTS.md
├── Cargo.toml
├── LICENSE                  # GPL-3.0-or-later
├── README.md
├── assets/
│   ├── fonts/               # Built-in fonts (DESIGN_SYSTEM.md §1)
│   └── themes/              # Built-in JSON themes
├── scripts/
│   ├── check-ui.awk             # kerframe-ui module boundaries
│   ├── ffmpeg8_rpath.rs         # shared build.rs link-search/rpath helper for the Linux target
│   ├── pkg-config-ffmpeg8.sh    # route pkg-config to local FFmpeg 8.x (Linux/macOS)
│   ├── setup-ffmpeg-linux.sh    # pinned GPL shared FFmpeg 8.x for Linux x64
│   └── setup-ffmpeg-win.ps1     # pinned GPL shared FFmpeg 8.x for Windows x64
├── vendor/
│   ├── iced_graphics/           # local patch of the cosmic_text font database
│   ├── iced_wgpu/               # local patch of DeviceFactory and adapter selection
│   └── bindgen/                 # bindgen 0.73.2 shim for rusty_ffmpeg 0.16.7 (0.71.x slot)
├── docs/
└── crates/
    ├── kerframe-core/       # Project, timeline, Transaction, Undo/Redo, pure JSON, runtime DTOs
    ├── kerframe-media/      # rsmpeg: decode/probe/encoder/muxer, HW, cache, .peaks, proxies
    ├── kerframe-render/     # wgpu compositor, shaders, text, GPU primitive outputs
    ├── kerframe-audio/      # f32 DSP mixer, rubato, cpal playback, offline mix
    ├── kerframe-session/    # persistence/recovery, autosave, import, preview, still-frame, export, control channels
    ├── kerframe-design/     # themes, styles, fonts, shared widgets and their WGSL
    ├── kerframe-ui/         # Iced GUI, panes, dialogs, App, player and timeline WGSL
    ├── kerframe-mcp/        # rmcp server + async trait McpHost
    └── kerframe-cli/        # kerframe binary, editor launch, CLI and McpHost implementation
```

### 4.2 Dependency Matrix

An arrow denotes a direct dependency within the workspace. `make check-dag` verifies the workspace membership and checks the normal dependency tree with `--all-features`.

- `kerframe-core` → no internal dependencies (0 GPU / FFmpeg / Iced / MCP); model, transactions, JSON serialization, and serializable DTOs without file I/O.
- `kerframe-media` → `kerframe-core`.
- `kerframe-audio` → `kerframe-core`.
- `kerframe-render` → `kerframe-core` (no `kerframe-media`/FFmpeg).
- `kerframe-mcp` → `kerframe-core` only (+ `rmcp`/`tokio`/`serde`; no GPU, FFmpeg, Iced, audio, UI).
- `kerframe-session` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`.
- `kerframe-design` → no internal dependencies.
- `kerframe-ui` → `kerframe-core`, `kerframe-render`, `kerframe-session`, `kerframe-design` (direct `kerframe-media`/`kerframe-audio` dependencies are forbidden).
- `kerframe-cli` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`, `kerframe-session`, `kerframe-ui`, `kerframe-mcp`.

### 4.3 Boundary Rules

- `kerframe-core` — pure data, validation, transactions, serializable DTOs, and the FFI-independent frame contract (`FrameMeta`/`VideoFrame`/`FramePayload`/`FrameProvider` with `FrameError`); file I/O, persistence, and recovery live in `kerframe-session`. `ProjectEngine::apply` performs no I/O.
- All FFI for `rsmpeg`/FFmpeg and `MediaError` are isolated in `kerframe-media`. `kerframe-render` receives `VideoFrame`/`FramePayload` from `kerframe-core`; `kerframe-audio` receives ready `f32` PCM blocks.
- `kerframe-render` and `kerframe-audio` do not depend on each other: in preview they are connected by `ProjectSnapshot` and `playhead_us`, in export by the `AudioSampleSource` adapter.
- `kerframe-session` provides services without a GUI. The dependency tree forbids `iced*`, `kerframe-design`, `kerframe-ui`, `kerframe-mcp`, `rmcp`, `rfd`, `clap`, and `anyhow`.
- `kerframe-design` supplies shared widgets, styles, and themes without dependencies on `kerframe-*`. The CLI receives the design system through the UI.
- `kerframe-ui` does not depend on `kerframe-cli`, `kerframe-mcp`, or `rmcp`. Internal layers and import rules are described in [AGENTS.md](../AGENTS.md).
- The only binary is `kerframe` in `kerframe-cli`; library crates contain no `main`.

### 4.4 `McpHost` and Export Orchestration

- **Shared DTOs (`kerframe-core`):** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `ExportValidationOutcome`, `ExportLoudnessReport` (module `export`), `AudioPeaks`, and the frame contract (`FrameMeta`/`VideoFrame`/`FramePayload`/`FrameProvider`/`FrameError`, module `frames`), `AppSettings`/`HardwareSettings`, `ResourceBrokerConfig` (module `settings`), `TelemetryStore`/`TelemetrySnapshot`/`TransferRange`/`VramBudgetTelemetry` (module `telemetry`). Fields are in [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7–3.8.
- **MCP:** in editor mode, `kerframe-cli` starts `kerframe_mcp::start_server` in a Tokio background task. `GuiMcpHost` implements `McpHost` and routes requests through `kerframe_session::control::Bridge` to the UI control loop. It owns `ProjectEngine` and applies transactions with `EditSource::Agent`. The headless mode and channel contract is described in [MCP_SPEC.md](MCP_SPEC.md) §1.
- **Export:** `kerframe-session::export` defines `AudioSampleSource` (`f32` PCM blocks at the project sample rate/channel count) and owns the decoupled 3-stage loop `Decode → GPU Composite → Encode + Mux` (`kerframe_session::export::native`), which calls `MediaEncoder` from `kerframe-media` and `Compositor` from `kerframe-render`, then muxes video/PCM into the container. `kerframe_session::ExportService` creates an adapter over the `kerframe-audio` offline mixer, assembles dependencies, starts/cancels the task, and propagates `ExportStatus` to the UI and MCP.
- **GUI export:** `kerframe-cli` creates `ExportService` and passes `kerframe_session::ExportBridge` to the editor. The UI publishes `ExportProjectSnapshot`, sends `ExportCommand` over an `mpsc` channel, and receives `ExportStatus` events.

## 5. Technical Contracts

### 5.1 `wgpu`, `iced_wgpu`, and the GPU Render Context

- **Version and GPU context:** the `wgpu` version from `[workspace.dependencies]` matches `iced_wgpu`. In the GUI, the local patch `vendor/iced_wgpu` (`iced_wgpu 0.14`, pinned to `wgpu 27`), after window creation, selects a surface-compatible `Adapter` using `settings.json.hardware.gpu_adapter` (`DESIGN_SYSTEM.md` 3) and invokes the `DeviceFactory` from `kerframe-render`, which creates unified `wgpu::Device`/`Queue`. The local patch `vendor/iced_graphics` keeps the `cosmic_text` font database without scanning system fonts at startup (loading in a background thread). The UI, `Compositor`, `PreviewRenderer`, and MCP rendering run on one device and queue; the preview frame is passed to `PlayerPrimitive` as a `wgpu::TextureView` without copies. A separate isolated `GpuContext` is created for the duration of background export; headless CLI/MCP and golden-frame tests use a single context. Adapter selection policy, limits, and HAL contracts are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Preview:** the `PreviewRenderer` worker owns the `Compositor`, caches, and a 4-slot GPU ring; during playback it renders to `next_vsync_us`, `Primitive::prepare()` takes the ready frame and issues a latest-wins `PreviewRequest` while paused/scrubbing; `BackgroundPacer` throttles background GPU tasks. Details are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1.
- **Export and `render_*`:** background export runs on an isolated `GpuContext` created for the duration of the task. `render_frame`/`render_frames_batch`/`render_contact_sheet` run on the UI context (in headless, on the single context) with `quality_tier = HighQuality`, coordinate with export via `ResourceBroker`, and are serviced with a per-frame yield; each background render (`render_*`, `export_still_frame`) uses a separate `Compositor` with its own `work_texture` and staging pool. Constraints on `max_width`/`tile_width` and `times_us` limits are in [`MCP_SPEC.md`](MCP_SPEC.md) 2.
- **GPU resources and zero-copy:** `FramePayload::Gpu(ExternalSurface)` in `kerframe-core` carries an FFI-free descriptor `{ format, width, height, handle_id: u64 }`; the native resource (`OwnedAvFrame`, fence/semaphore/shared event) is retained in `kerframe-media`/`kerframe-render` until `PollType::WaitForSubmissionIndex`/`on_submitted_work_done`. For UI preview, the decode fence is awaited in the decoder's background thread before publishing `ExternalSurface`; on the isolated export context, a GPU-side wait is allowed. Platform paths, HAL requirements, and VideoToolbox HW session recreation are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3.
- **Pipeline and resources:** `Compositor` builds a `RenderDag` (`SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment`) into `Composite(BaseVideoStack, OverlayStack)`, resolves `FramePtsIndex` before the decoder, performs occlusion culling, and compiles `Vec<RenderPassOp>` with a `Transient Texture Pool`; a simple opaque frame can take the 1-layer `YUV → YUV` fast path. `kerframe-session` owns the runtime `ResourceBroker` and pure `VramBudget` admission planner. Session supplies time and adapter readings as values and holds RAII leases around media and render work until completion. Neither lower crate imports session. Only serializable broker configuration and telemetry DTOs belong in `kerframe-core` (see `CORE_SCHEMA.md` 3.7). L1/L2/L3 budgets, the UMA pool, and cache formats are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 5.
- **Worker ownership:** the session process supervisor contains self-spawn probes and isolated workers in a Windows Job Object with `KILL_ON_JOB_CLOSE` or a Unix process group watched by an independent guardian. Establish containment before work begins; on cancellation or parent death terminate descendants too. Bound teardown off the UI and audio threads and retain reservations until cleanup is confirmed (`MEDIA_AND_RENDER.md` 2.3).
- **Unified rendering and errors:** preview, export, and MCP rendering use the shared `Compositor` and shaders and match within golden-frame tolerances. On Windows, export runs only through `wgpu DX12`: native `AV_PIX_FMT_D3D12` or a single Shared NT Handle on the final `NV12`/`P010` ring sized per [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3 (intermediate `Rgba16Float` stay in DX12 with DCC), otherwise pinned staging; macOS/Linux — Tier 1/2. On `DeviceLost` in the UI context, the GPU callback saves the event and wakes subscribers; a one-shot handler writes a recovery dump and triggers a controlled window restart without a restart loop; loss of the export `GpuContext` affects only the current task. Details are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1.

### 5.2 `rsmpeg`, FFmpeg, and Licensing

- Timing tests decode pre-encoded H.264 and HEVC samples from `crates/kerframe-media/tests/fixtures/`. The offline generator `scripts/generate-timing-fixtures.sh [destination]` creates B-frame streams with edit lists, signed composition offsets and a 30 → 15 fps transition. Keep fixture generation out of test runs.
- `kerframe_session::export::PreviewEncoding` orders preview candidates by compatible hardware, `libx264`, then All-Intra OpenH264. With no suitable candidate, playback uses original media. See `MEDIA_AND_RENDER.md` 1.4.

- **Media backend:** `rsmpeg 0.18` / FFmpeg 8.x (`rusty_ffmpeg 0.16.7+ffmpeg.8`, FFmpeg 9.x is not linked). Probe, encoder autodetection, decode, encoder/muxer, proxies, and Fast Lossless remux are performed through the FFmpeg API; the `ffmpeg`/`ffprobe` CLIs are not release dependencies.
- **Bindings:** `rusty_ffmpeg 0.16.7+ffmpeg.8` requires `bindgen ^0.71`, but `bindgen 0.71` with `libclang 23` generates opaque FFmpeg structures (`AVFormatContext`, `AVBitStreamFilter`); `[patch.crates-io]` includes `vendor/bindgen` (version `0.71.1`, re-exporting `bindgen 0.73.2`), so bindings are generated from the headers of the installed FFmpeg on each OS. Requires `libclang`/`clang` for bindgen and FFmpeg 8.x headers/libraries.
- **Linking:** dynamic against local FFmpeg 8.x via `pkg-config` on Linux/macOS; `.cargo/config.toml` routes `pkg-config` through `scripts/pkg-config-ffmpeg8.sh` and Make uses the same lookup order: `FFMPEG8_PREFIX`, an isolated `PKG_CONFIG_PATH` resolving libavcodec 62.x, `~/.local/share/kerframe/ffmpeg8`, `~/ffmpeg8-gpl`, `~/ffmpeg8`, `/opt/ffmpeg8`, Homebrew `ffmpeg@8`, then the system default. `scripts/setup-ffmpeg-linux.sh` installs pinned GPL shared FFmpeg 8.x into `~/.local/share/kerframe/ffmpeg8`, verifies SHA-256/artifacts, and rewrites `prefix=` in `.pc`; `scripts/setup-ffmpeg-win.ps1` does the same for Windows x64 and configures `FFMPEG_LIBS_DIR`, `FFMPEG_INCLUDE_DIR`, `FFMPEG_LINK_MODE=dynamic`. The `Makefile` exports `PKG_CONFIG_PATH`/`PATH` and, on Linux, `LD_LIBRARY_PATH`. On Linux, the build scripts of `kerframe-media`, `kerframe-session`, `kerframe-ui`, and `kerframe-cli` include `scripts/ffmpeg8_rpath.rs` and add `rustc-link-search=native=<libdir>` and dev `rpath` to the FFmpeg 8 `libdir` (with `KERFRAME_RELEASE_BUILD=1` — `$ORIGIN/lib`), so `-L /usr/lib` from other pkg-config dependencies does not select system FFmpeg 9. Requires `pkg-config` and FFmpeg 8.x headers/libraries.
- **Encoder options:** the CLI accepts pairs `--ffmpeg-arg -name --ffmpeg-arg value` and `--encoder-option name=value`. When keys collide after stripping the leading hyphen and the `:v` suffix, `--encoder-option` takes precedence. Additional parameters are passed via `ExportConfig.encoder_options: BTreeMap<String, String>` into `AVDictionary` (`av_opt_set` when opening the codec/container). Remaining unrecognized keys after `avcodec_open2`/`avformat_write_header` are logged as `WARN`, and for internal `MediaEncoder` options are rejected by a test.
- **License.** Kerframe code, documentation and release bundles use `GPL-3.0-or-later`. Keep `LICENSE`, `NOTICE-MIT` and upstream component notices. Only dependencies compatible with GPLv3 may be combined. Rust dependency policy lives in `deny.toml` and `about.toml`.
- **FFmpeg builds.** Linux and Windows use SHA-256-pinned GPL shared archives. On macOS, `scripts/ci/macos-ffmpeg.sh` builds the shared libraries with VideoToolbox from pinned sources. Require `--enable-gpl --enable-version3 --enable-shared`, `libx264`, `libx265`, `libsvtav1`, `libvidstab` and `librubberband`. Reject `--enable-nonfree` and `--enable-libfdk-aac`. Run `make check-ffmpeg` on Unix or the Windows setup script to validate the configuration.
- **Distribution.** Ship `THIRD_PARTY_LICENSES`, `FFMPEG-LICENSE.txt` and `FFMPEG-CONFIG.txt`. Publish the matching source archive and SHA-256 checksums alongside binaries. It contains the project tree, vendored Rust crates, media sources from `scripts/ci/media-sources.tsv`, and build recipes and patches. For additional FFmpeg-Builds dependencies, the included `scripts.d` recipes identify the source revisions. Verify availability and license compatibility of every bundled component before publishing.
- **FFI safety:** frame dimensions are bounded (`max_pixels = 16384 * 16384`), `linesize`/pointers are validated, and a corrupted frame (`AV_FRAME_FLAG_CORRUPT`) is logged; `AV_EF_EXPLODE` is not used in production decoders, a single `AVCodecContext` is not shared between threads; risky HW codec/encoder probes and import of corrupted files are performed in a self-spawned `kerframe --internal-*` process (details in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.2 and 4).

### 5.3 Coordinate System and Scaling

- **Base:** normalized coordinates relative to the canvas center: `(0, 0)` is the center, `(-1, -1)` is the top-left corner of the visible canvas, `(+1, +1)` is the bottom-right, `+x` points right, `+y` down. `position` is unbounded and may extend beyond `[-1; 1]`.
- **Anchor (`anchor`):** fractions `[0.0; 1.0]` of the layer's local bounds; default `(0.5, 0.5)`.
- **Crop (`crop`):** fractions `[0.0; 1.0]` for the sides of the untransformed logical layer; the sum of opposite sides `< 1.0`.
- **Scale and fit:** `scale = 1.0` is 100%; `fit: Contain` (default, fit without distortion with letterboxing) or `Cover` (fill the canvas without distortion while cropping edges). The logical size of a layer is determined by the source and canvas geometry and does not depend on the proxy/preview resolution.
- The renderer converts normalized values to the pixels of a specific framebuffer; changing preview, proxy, or canvas (`16:9 → 9:16`) does not rewrite coordinates, crops, or keyframes.

### 5.4 Color and Alpha

- **Compositor working space:** `Rgba16Float`, linear light, premultiplied alpha. The 1-layer YUV→YUV fast path ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2) bypasses `work_texture`/`Rgba16Float` for a simple opaque frame and yields an equivalent result in golden-frame tests. Linear value clamping and `Inf`/`NaN` replacement are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Grade and `.cube` LUT:** `Exposure` and `White Balance` (`temperature`/`tint`) are computed in linear light. `Contrast`, `Saturation`, `Lift`/`Gamma`/`Gain`, and 3D LUT are display-referred operations: `linear → working-gamma (sRGB/BT.709 or PQ/HLG) → apply → linear`; the order is `Exposure → White Balance → Contrast → LGG → Saturation → LUT`, contrast around pivot `0.5`, LGG `pow(max(in * gain + lift, 0), 1 / gamma)`. `.cube` is applied in its own domain, `DOMAIN_MIN`/`DOMAIN_MAX` are clamped; a missing LUT yields identity. A semi-transparent layer goes through `unpremultiply → chain → re-premultiply`; `ChromaKey` converts the unpremultiplied color through the sRGB OETF into BT.709 `Y'CbCr`. Details are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Input and output:** matrix from metadata (`BT.709` HD, `BT.601` SD, `BT.2020 NCL`, `Display P3` → `BT.709`), `Limited`/`Full` range, transfer (sRGB EOTF, PQ EOTF, BT.2100 HLG inverse OETF + OOTF); `P010` — `sample << 6` without CPU normalization; chroma with `AVFrame.chroma_location` offset; `logical_dims`/`crop_origin`/`uv_clamp_min`/`uv_clamp_max` are passed explicitly. Output — display-referred sRGB OETF, BT.709 `Y'CbCr`, Limited range, and NCLC tags to match tone with the macOS system player (`sRGB 1-13-1`, variant `1-1-1` only with gamma shift compensation). Format details, Tier 1/2/3, and IGN dithering are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1–2.2.
- **HDR working space.** Reject unsupported BT.2020 CL explicitly. Preserve linear `Rgba16Float` through grading, effects and composition. Tone-map at `output_pass`. Verify all WGSL routes against one CPU reference (`MEDIA_AND_RENDER.md` 2.2, 2.4).
- **Alpha and macOS Display P3:** YUV compositing resolves into an opaque frame, `RGBA8` export returns straight alpha with threshold `a > 1/512`; the preview slot `Rgba8UnormSrgb` stores sRGB-encoded linear premultiplied RGB. On macOS, displays run in P3; the preview window's `CAMetalLayer` explicitly uses `sRGB`, otherwise colors look oversaturated relative to export. The setting is applied by the `surface_ready` hook in `iced_wgpu` before the first frame and repeated via `iced::window::run`.

### 5.5 Threads, Ownership, and A/V Sync

- **State owner:** `ProjectEngine` lives in the single control loop (`kerframe-ui` or headless `kerframe-cli`) and exclusively owns `Project`, `Undo/Redo`, and `revision`. After `apply`, an `Arc<ProjectSnapshot>` and `ProjectEvent` are published; subscribers work only with snapshots. `Project` and `Undo/Redo` use structural sharing (`Arc<Track>`/`Arc<Asset>`/`Arc<Clip>`), history limit 200 steps. Contract — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 4.2–4.3.
- **Decode and export:** `VideoFrame { meta, payload }` contains `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; preview video layers are decoded by `MediaScheduler`, audio/thumbnails/proxies have separate queues, limits are coordinated by `ResourceBroker` (§5.1). Export runs on an isolated `GpuContext` with the 3-stage pipeline `Decode → GPU Composite → Encode + Mux`; stage details, LUFS Pass 1/2, and readback are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1 and 2.1.
- **Audio and master clock:** `kerframe-audio` fills lock-free `rtrb`; the `cpal` callback only reads samples and publishes an inline `Seqlock<ClockState>` (`Copy` struct in static memory, with no `Arc`/allocations/mutexes/syscalls/logging). Publication is arbitrated by a CAS-acquired write guard; the position is interpolated between callbacks using monotonic clocks minus output latency. `ClockState` fields, the `playhead_us` formula, `DevicePlayback`, `ReconfigureAudio`, and reconnect are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 3.
- **Channels:** `crossbeam-channel`/`flume` for media workers, `rtrb` for the audio callback, `tokio::sync::mpsc` for IPC/MCP and control.
- **Time and PTS:** container streams are normalized to a common base, PTS are converted to microseconds; frame selection for CFR/VFR is in [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 2.1–2.2. `FramePtsIndex` is built from the MP4/MOV `moov` atom or lazily from packet headers with a `.ptsidx` cache (details in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1).

### 5.6 `.kerframe.json` Versioning and Assets

- `"schema_version": 1` is required for projects and themes. Adding optional fields within `schema_version: 1` is allowed; breaking changes bump the version. Unknown optional fields are ignored.
- Asset paths: `relative_path` relative to the `.kerframe.json` directory + `fallback_absolute_path`. A missing file yields runtime status `MissingMedia` (not serialized), a deterministic placeholder is rendered, and the `RelinkAsset` command is available.
- Invalid JSON/version yields an explicit load error without losing existing state. Details are in [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

### 5.7 Errors, Diagnostics, Lints, and Tests

- **Errors:** `thiserror` in all library crates, including `kerframe-session` and `kerframe-design`, `anyhow` only in `kerframe-cli`. Panics and `unwrap()`/`expect()` are forbidden in parsing, the decoder, media paths, and user JSON/themes; errors are returned as typed values.
- **State invariants:** UI session state, temporary preview overrides, and derived caches are not part of `Project`, `Undo/Redo`, or `revision`.
- **Logs and resilience:** session configuration, diagnostics, and recovery are described in [MEDIA_AND_RENDER.md, §4](MEDIA_AND_RENDER.md).
- **Lints and gates:** `clippy::all` as errors; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Tests:** test matrix by subsystem — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 6, [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4, [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2; cross-platform validation of `kerframe-render` (Tier 1 `texture_storage_2d`, Tier 2 GPU planar copy, Tier 3 `array<u32>` readback) runs in CI on DX12 (`WARP`), Vulkan (`llvmpipe`), and Metal; golden-frame tests are in `MEDIA_AND_RENDER.md` 2.4.

### 5.8 Performance and Benchmarks

- **`kerframe bench` command:** a synthetic run `--synthetic` (1080p/4K by stage `decode`, `composite`, `output`, `encode` with p50/p95/p99 and a note that stages are measured sequentially) and a real run `--input <file.mp4> --encoder <id> --pipelined` (wall-clock FPS, seeks, PCIe copies, `finalize`). On a debug build, `WARNING: debug build` is printed; encoder autodetection runs once per launch. Details are in [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4.
- **Optimization criteria:** before optimizing on target hardware, p50/p95/p99 for all stages are recorded for 1080p and 4K. If `decode` or `encode` dominate, `composite` optimization (tile-fused, L3 Render Cache, parallel export) is not introduced. Any optimization is confirmed with before/after numbers.
- **Interactive UI:** the window uses `PresentMode::Fifo`; when idle without input, `request_redraw()` is not called (0 FPS). `CursorMoved` is handled locally and coalesced into one recomputation per `RedrawRequested`; text status bar counters update 2–4 times per second. The frame budget for the HUD and `Telemetry Drawer` is computed as `1_000_000 / refresh_hz`. Playhead, timecode, and VU meters update via `RedrawRequested` without `Tick`/`Message`; `App::view()` is not rebuilt on every display frame. Details are in [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2 and 4.
- **Timeline and GPU primitives:** a two-layer `Canvas` with `partition_point` over the visible range; waveforms and filmstrip are drawn with GPU `iced_wgpu::shader::Primitive` on the UI device. `ThumbnailAtlas` 2048×2048 with 160×90 tiles and `.peaks` buffers require no CPU rasterization. Backend metrics, zero-copy/fallback path, PCIe copy count, cache hit rate, `VramBudget`/HW-session occupancy, and stage timings are available in the HUD and diagnostics.

## 6. Related Documents

- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
