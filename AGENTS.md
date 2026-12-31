# AGENTS.md — Kerframe

Kerframe is a native cross-platform NLE in Rust (`iced` + `wgpu` + `rsmpeg` + `rmcp`) for editing by humans (GUI) and AI agents (MCP) on a single timeline.

## Documentation Map (Read Before Coding)

- `docs/ARCHITECTURE.md` — system boundaries, crate DAG, streams, ownership, coordinates, color, license
- `docs/CORE_SCHEMA.md` — data model, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo`
- `docs/MEDIA_AND_RENDER.md` — decoder, shaders, export, audio, diagnostics and FFI resilience
- `docs/DESIGN_SYSTEM.md` — `Shadcn Zinc`, `ThemeTokens`, UI layout, themes, HUD and export window
- `docs/MCP_SPEC.md` — MCP transport, `McpHost` and tools
- `docs/ROADMAP.md` — phases, checklists and Definition of Done

## Workspace DAG (Strict Dependency Rules)

- `kerframe-core` → no internal dependencies (0 GPU / FFmpeg / Iced / MCP), domain model, pure JSON serialization and serializable DTOs without `std::fs` (file I/O for settings and recovery — in `kerframe-session`).
- `kerframe-media` → `kerframe-core`.
- `kerframe-audio` → `kerframe-core`.
- `kerframe-render` → `kerframe-core` (no `kerframe-media`/FFmpeg, only compositor, shaders and GPU primitives).
- `kerframe-mcp` → `kerframe-core` (`rmcp` + async trait `McpHost`).
- `kerframe-session` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`. Excludes `iced*`, `kerframe-design`, `kerframe-ui`, `kerframe-mcp`, `rmcp`, `rfd`, `clap`, `anyhow`.
- `kerframe-design` → no dependencies on `kerframe-*`.
- `kerframe-ui` → `kerframe-core`, `kerframe-render`, `kerframe-session`, `kerframe-design`. Direct dependencies on `kerframe-media` and `kerframe-audio` are forbidden; excludes `kerframe-cli`, `kerframe-mcp`, `rmcp`.
- `kerframe-cli` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`, `kerframe-session`, `kerframe-ui`, `kerframe-mcp`.

Detailed boundaries and service wiring — [ARCHITECTURE.md](docs/ARCHITECTURE.md) §4.2–4.4.

- **FFI:** all `rsmpeg`/FFmpeg FFI — only in `kerframe-media` (`kerframe-render` does not depend on FFmpeg; `kerframe-audio`/`kerframe-session`/`kerframe-cli` use safe APIs `FramePayload`, `MediaEncoder`, PCM blocks); platform `unsafe` outside `kerframe-media` is allowed only pointwise for `wgpu::hal`, DXGI/D3D12 interop of Windows export (`kerframe-render`) and OS/Win32 telemetry (under `#[expect(unsafe_code)]`). The full export cycle belongs to `kerframe-session::export`; `kerframe_session::ExportService` assembles dependencies and propagates status. On Windows, export always renders through `wgpu DX12`: native `AV_PIX_FMT_D3D12` with direct encoder support, or a single Shared NT Handle only on the final `NV12`/`P010` ring sized per `MEDIA_AND_RENDER.md` 2.3 (intermediate `Rgba16Float` stay in DX12 with DCC), otherwise pinned staging.
- **Shared DTOs:** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `AudioPeaks`, `TelemetrySnapshot`, `AppSettings`/`HardwareSettings` and the FFI-independent frame contract are defined once in `kerframe-core`; file I/O for settings and recovery lives in `kerframe-session`.
- **Broker ownership:** the runtime `ResourceBroker` and pure `VramBudget` admission planner live in `kerframe-session`. `kerframe-core` holds only serializable broker configuration and telemetry DTOs; `make check-dag` and code review reject moving admission or GPU-lease logic into `kerframe-core`.

### `kerframe-ui/src/` Layers

| Level | Modules                                                    | Responsibility                                                                 |
| ----- | ---------------------------------------------------------- | ------------------------------------------------------------------------------ |
| 0     | `format`, `boot`, `commands`, `protocol`, `gpu_primitives` | Formatting, platform and GPU bootstrapping, commands, messages, primitives     |
| 1     | `panes/`, `modals/`                                        | Panels and dialogs based on level 0 and `kerframe-design` widgets              |
| 2     | `app/`                                                     | Editor state, subscriptions, event handling and view assembly                  |

Dependencies point from upper levels to lower ones. `make check-dag` forbids `#[path]` attributes anywhere in `src/`, `crate::app` references and `impl App` implementations outside `app/`, and `Element<…>` types in `app/update/`. Widget construction belongs to `app/view/`.

### Where to Add Functionality

- Effects, masks and subtitles model, validation and project commands — `kerframe-core`.
- Decoding and codecs — `kerframe-media`, DSP — `kerframe-audio`, compositing — `kerframe-render`. WGSL is stored in `crates/kerframe-{render,design,ui}/shaders/` at the pipeline owner.
- GUI-less orchestration, session caches, import, playback and export — `kerframe-session`. MCP channels live in `control`, preview control — in `playback::preview_control`, export — in `export`.
- Shared widgets and themes — `kerframe-design`. Panels, modal windows and their integration — `crates/kerframe-ui/src/{panes,modals,app}/`.
- MCP protocol and tools — `kerframe-mcp`. `McpHost` implementation, CLI commands and application assembly — `kerframe-cli`.

## Non-Goals (Never Implement)

- Screen, webcam or system audio capture.
- Built-in ML/ASR/OCR/TTS — only import of `.srt`/`.ass`/JSON.
- Built-in 3D engine — renders from Blender are imported as video with alpha or PNG sequences.
- Multi-project in one window: 1 process = 1 project.

## Core Engineering Invariants

1. **Single mutation bus:** `Project` changes only through `ProjectEngine::apply(Transaction)`; UI and MCP do not mutate the model directly. UI session state and transient preview during drag are not part of `Project` or `Undo/Redo`.
2. **100% WYSIWYG:** preview, export and MCP `render_frame`/`render_frames_batch`/`render_contact_sheet` use the single `kerframe-render::Compositor` code (separate instances with their own `work_texture` and staging pool on the UI device, `MEDIA_AND_RENDER.md` 2.1), shared shaders and color pipeline; on Windows, export goes through `wgpu DX12` with native `AV_PIX_FMT_D3D12`, or a single Shared NT Handle only on the final `NV12`/`P010` ring sized per `MEDIA_AND_RENDER.md` 2.3 (intermediate `Rgba16Float` in DX12 with DCC), or pinned staging, with golden-frame equivalence.
3. **Render and UI GPU context:** the `wgpu` version is strictly the same as `iced_wgpu`'s (`wgpu 27`). In the GUI, the local patch `vendor/iced_wgpu` (connected via `[patch.crates-io]`, `iced_wgpu 0.14` pinned to `wgpu 27`), after selecting an `Adapter` with `compatible_surface: Some(&surface)`, invokes the callback factory `DeviceFactory(instance, adapter, ui_features, ui_limits) -> Result<(wgpu::Device, wgpu::Queue), ...>`; a closure from `kerframe-ui` creates the device in `kerframe-render` via `wgpu::hal` with external memory/video decode/`TEXTURE_FORMAT_16BIT_NORM` flags, stores `Arc<GpuContext>` in a `OnceLock`/channel and hands only `(device, queue)` to `vendor/iced_wgpu` (`iced_wgpu` does not depend on `kerframe-render`); `GpuContext` must not be created before selecting a surface-compatible adapter. UI, `Compositor`, `PreviewRenderer` and MCP rendering run on the same `wgpu::Device`/`Queue`, and the preview frame is passed to `PlayerPrimitive` as a regular `wgpu::TextureView` — without copies, shared handles or cross-device fences. A separate isolated `GpuContext` is created only for background export (isolating the queue and `DeviceLost` from the UI); headless CLI/MCP use one `GpuContext`. Background GPU tasks on the UI context are paced so they do not flood the foreground queue; `DeviceLost` of the UI context writes a recovery dump and performs a controlled restart/window recreation, while loss of the export context terminates only the export.
4. **No blocking of the UI and audio thread:** decoding, probe, proxies, I/O and export run in background threads/tasks; export is a decoupled pipeline `Decode → GPU Composite → Encode + Mux`. In the `cpal` callback, allocations, mutexes, syscalls and logging are forbidden — only lock-free `rtrb`.
5. **Media and FFI safety:** no `unwrap()`/`expect()` in parsing, the decoder, user JSON and themes; errors are typed, a corrupted frame → placeholder. Dangerous HW/codec probes are isolated by a self-spawn worker. After `avcodec_open2` and `avformat_write_header`, the remaining `AVDictionary` is checked: unrecognized names are logged as `WARN`, and for internal `MediaEncoder` options they cause an error in tests.
6. **Zero Hardcoded UI Styles:** colors, radii and borders only from `ThemeTokens`; on theme change, the `Canvas` cache is cleared; `lock_viewport_neutral` preserves the player's neutral backing.
7. **Even output dimensions:** frame width and height before the YUV420 encoder are always aligned to multiples of 2.
8. **Errors, logs and tests:** `thiserror` in libraries, `anyhow` only in `kerframe-cli`; crashes and device loss are logged and do not lose the project; changes are accompanied by tests (transactions/Undo for core, golden-frame for render, VFR/PTS for media, offline PCM/DSP for audio).
9. **Resource ownership:** `ResourceBroker` and the pure `VramBudget` admission planner live in `kerframe-session`; session holds RAII leases around media/render work, and neither lower crate depends on session. Only serializable broker configuration and telemetry DTOs live in `kerframe-core`. Follow `ARCHITECTURE.md` 5.1 and `MEDIA_AND_RENDER.md` 2.3 for admission, export priority and worker cleanup.
10. **Smart Cut (target contract v1.1; v1.0 supports All-Intra proxies, Fast Lossless and regular GPU encoding):** when `ExportConfig.smart_cut = true`, unchanged closed GOPs are copied byte-for-byte, while boundary/dirty (Open-GOP) GOPs and segments with effects are re-encoded. In MP4, Smart Cut uses in-band parameter sets (`avc3`/`hev1`) and checks compatibility by `(codec_id, width, height, pixel_format, SAR, color_primaries, color_trc, color_space, color_range)` and profile/level; on `rotation_deg != 0`, VFR/FPS mismatch, scaling, active fades, exceeding target size/bitrate, parameter incompatibility, `hev1` incompatibility with QuickTime/Finder, a change of `max_num_reorder_frames`/`pic_order_cnt_type` at a GOP boundary, intra-refresh without/with few IDRs, or container refusal, the segment falls back to full GPU encoding with `fallback_reason`. A test is required that decodes the result with `AV_EF_EXPLODE`, strict DTS monotonicity, zero `AV_FRAME_FLAG_CORRUPT` and matching boundary frames (exact frame count — for CFR with `metadata.fps == ExportConfig.output_fps.unwrap_or(canvas.fps)`) (`MEDIA_AND_RENDER.md` 1.4).

## Hygiene (Docs & Code)

- Direct `naga` dependencies in `kerframe-render` are test-only (`dev-dependencies`). Match the major.minor of Naga resolved by `wgpu` and keep exactly one Naga version in `Cargo.lock`; `deny.toml` and workspace checks keep the graph unified.
- Use pre-encoded H.264/HEVC B-frame, VFR and edit-list fixtures from `crates/kerframe-media/tests/fixtures/` (`ARCHITECTURE.md` 5.2). Tests decode them with LGPL FFmpeg and never generate fixtures at runtime or require `libx264`/`libx265`.
- Track cache recency in memory and leave file `mtime` unchanged; mutating cache timestamps for LRU is forbidden.

- Specs and code comments record only the current target contract; conversation history ("moved from Phase X", "instead of the old Y", "previously it was Z", "to avoid writing it twice", "equivalent to X") is forbidden.
- AI templates and defensive caveats are forbidden ("this is X, not Y", "no Electron/web wrappers", "not blindly", "5 systems, 1 program", advertising epithets, introductory fluff); state directly what the system does.
- Strict SSOT: a fact, structure or field list is described in exactly one dedicated document, with only a reference in others. Phase and task numbers live only in `docs/ROADMAP.md`.
- Code comments explain only _why_ (invariants, unsafe/FFI contracts, non-obvious GPU math/layout); restating the code and changelog notes are forbidden.
- After documentation edits, re-check section references and the currency of type/struct names in all files.

## Agent Code Hygiene

- Separate validation, preparation, action and result return, methods and Arrange / Act / Assert phases in tests with a blank line. Do not add comment headers to separate steps. Place `use` imports at module level.
- Keep readable symmetric `match` expressions. For early exit, use `let ... else` or `?`. Do not split a cohesive function into one-off helpers with five or more parameters just to meet a line limit.
- For `kerframe-ui` production files, the guideline is 300–900 lines, hard ceiling 1200. For other crates, the guideline is up to 1000 lines per file. Functions up to 100 lines and directories up to 12 entries are soft budgets. Split along domain boundaries. Do not grow already overflowing directories (`kerframe-core/src`, `kerframe-audio/src`, `kerframe-cli/src/bench/`) without extracting a new module.
- A module directory is laid out as `foo/mod.rs` with domain-specific child files; do not mix `foo.rs` and `foo/` for the same module.
- Do not add trivial getters/setters and do not expose private fields to bypass a lint or "reduce coupling"; fix ownership and API or record a narrow exception with a reason.
- In tests, do not wait on real timers (`sleep`/wall-clock); use controlled clocks, manual events and deterministic deadlines.
- Name modules and tests by domain. `partN.rs`, `part_*.rs`, `tests_3xx.rs`, `taskN.rs` and numeric suffixes by task number are forbidden.
- Do not create `support/`, `utils/`, `helpers/`, `misc/` directories or `*_support.rs` files. Exceptions are `test_support.rs` under `#[cfg(test)]` and `bench_support.rs` for benchmarks.
- `.githooks/pre-commit` runs the fast contour (`fmt-check`, `check-dag`, `deslop`); `.githooks/pre-push` and the agent's mandatory final step is full `make gate` with all failures fixed.

## Workflow

1. Identify the task in `docs/ROADMAP.md` and read the dedicated documents per the map.
2. Follow the DAG, Non-Goals, invariants and document SSOT; bypassing `ProjectEngine::apply` is forbidden.
3. Mark an item `[x]` only after passing the DoD and all gates.

## Verification Gates

The canonical full gate:

```bash
make gate
```

It covers `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `make check-dag` for the workspace and UI modules, `deslop-please`, `cargo deny check` and `cargo machete`.

**License:** the project and documentation are MIT (`LICENSE`). Official releases use an LGPL build of FFmpeg (shared libs, without `libx264`/`libx265`); a GPLv3 build of FFmpeg is allowed only locally.
