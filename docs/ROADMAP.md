# Kerframe — Roadmap

Living checklist: a task is marked `[x]` after verification and passing DoD; a phase closes when all its tasks and DoD are checked off. Detailed contracts live in [`ARCHITECTURE.md`](ARCHITECTURE.md), [`CORE_SCHEMA.md`](CORE_SCHEMA.md), [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), [`MCP_SPEC.md`](MCP_SPEC.md).

**Current status:** Phases 1 and 2, mini-step 1.5 and tasks `3.1`–`3.12`, `5.1`–`5.3` are complete. The Phase 3 frame budget check and Mini-step 3.5 remain open before Phase 4. Extended MCP (5.4–5.5) and Phase 6 follow.

## Rules and gates

- Order: 1 → 1.5 → 2 → 3 → Live MCP 5.1–5.3 → Mini-step 3.5 → 4 → 5 (5.4–5.5) → 6 → v1.1.
- Gates after each task:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- Test matrix by subsystem — in [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 6, [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4 and [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2.

## Phase 1: Foundation and headless rendering (completed)

- [x] **1.1.** Cargo Workspace, building `rsmpeg` (FFmpeg 8.x, dynamic linking) on Windows/Linux/macOS, `scripts/setup-ffmpeg-*` scripts — `ARCHITECTURE.md` 5.2.
- [x] **1.2.** `kerframe-core`: model, `Transaction`, `Undo/Redo`, `.kerframe.json`, unit tests — `CORE_SCHEMA.md` 1–6.
- [x] **1.3.** `kerframe-media`: probe, CPU+HW decoder, audio to `f32` PCM, LRU cache, `.peaks`.
- [x] **1.4.** `kerframe-render`: headless `wgpu` compositor, WGSL conversion, Layer Uber-Shader, shared DTOs.
- [x] **1.5.** Video export via pipe to `ffmpeg` CLI and encoder autodetection.

### DoD

- [x] `render`/`probe`/`encoders` CLI renders valid MP4 with two tracks, alpha, crop and transform; stage timings are logged.
- [x] `render_frame(project, time_us)` is deterministic; golden-frame and core tests are green; single `wgpu` version, color/alpha pipeline, even output dimensions.

## Mini-step 1.5: Preparation for Phase 2 (completed)

- [x] **1.5.1.** `VideoFrame`/`FramePayload`/`FrameRequest`/`FrameSet`/`FrameProvider` contract, zero-copy `OwnedAvFrame` and `ByteBufferPool` for repacking — `MEDIA_AND_RENDER.md` 1.1.
- [x] **1.5.2.** CI on DX12/Vulkan and Metal software adapters: Tier 1 `texture_storage_2d`, Tier 3 `array<u32>` readback, atomic fallback — `MEDIA_AND_RENDER.md` 2.4.
- [x] **1.5.3.** Extended `ExportConfig`: `range`, audio codec/bitrate, LUFS, `encoder_options`, `use_render_cache`, presets, `EncoderInfo.capabilities` validation — `CORE_SCHEMA.md` 3.7.
- [x] **1.5.4.** Diagnostics: log rotation, startup banner, panic hook and recovery dump, `kerframe doctor`, Diagnostic Bundle, `--internal-*` mode.
- [x] **1.5.5.** `kerframe bench`: synthetic 1080p/4K per-stage run, p50/p95/p99 and FPS — `MEDIA_AND_RENDER.md` 2.4.
- [x] **1.5.6.** Output pipeline: Tier 1 and Tier 3, atomic fallback, `PendingReadback::finish_with`, staging ring `K = 3` — `MEDIA_AND_RENDER.md` 2.1–2.2.
- [x] **1.5.7.** `kerframe-core` sync with contracts: absolute time boundaries, snapshot Undo with 200-step limit, clip CoW, `AssetKind::Lut`, `ColorGrade` — `CORE_SCHEMA.md` 2–4.
- [x] **1.5.8.** Binary `.peaks` v1 with 72-byte header, mipmap pyramid and atomic write — `MEDIA_AND_RENDER.md` 1.3.

### DoD

- [x] `VideoFrame` contract without nested `Arc`; `OwnedAvFrame` without copying planes; `ByteBufferPool` with no allocations on repack/fallback.
- [x] CI on software adapters is green; Tier 1, Tier 3 and atomic fallback confirmed on three backends.
- [x] `ExportConfig` contains `range`, audio, LUFS, `encoder_options`, `use_render_cache`, presets; capabilities validation and unit tests pass.
- [x] Logs, banner, `kerframe doctor`, crash recovery and `kerframe bench` with p50/p95/p99 work.
- [x] Output formats, both branches, `cs_yuv420p` and `PendingReadback::finish_with` are confirmed by tests.
- [x] Core uses absolute boundaries without accumulation, snapshot Undo (200 steps), clip CoW, `AssetKind::Lut`; `.peaks` reads and writes atomically.

## Phase 2: Audio engine, `rsmpeg` export and VFR (completed)

- [x] **2.1.** `kerframe-audio`: planar `f32` PCM, `rubato`/varispeed, mixer, `cpal` + `rtrb`, inline `Seqlock<ClockState>`, J/K/L shuttle/reverse, reconnect with backoff; L3 Audio Conform Cache (`i16`/`f32`, 10 s chunks, bitmap, lazy generation), `AudioParams.channel_mode` — `MEDIA_AND_RENDER.md` 3, 5.4.
- [x] **2.2.** Micro-fades 5–20 ms and `Audio Crossfade` — `MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.5.
- [x] **2.3.** DSP chain: EQ, compressor, gate, limiter, volume envelopes, ducking DAG, PDC and pre-roll, LUFS meter, 2-pass normalization — `MEDIA_AND_RENDER.md` 3.
- [x] **2.4.** `rsmpeg`-only media layer: probe without CLI, self-spawn encoder/decoder autodetection, `encoder_cache.json`, `EncoderInfo.capabilities`, FFI validation — `MEDIA_AND_RENDER.md` 1.2.
- [x] **2.5.** `MediaEncoder` and 3-stage export `Decode → GPU Composite → Encode + Mux`, `AudioSampleSource`, Pass 1 in parallel with video, readback into an `AVFrame` pool, staging ring, encoder presets — `MEDIA_AND_RENDER.md` 2.1.
- [x] **2.6.** VFR/PTS mapping and `FramePtsIndex`: `moov` parsing for MP4/MOV, lazy index for fragmented/MKV/TS, `.ptsidx`, last-frame rule with `FRAME_PTS_TOLERANCE_US` — `MEDIA_AND_RENDER.md` 1.1, `CORE_SCHEMA.md` 2.1–2.2.
- [x] **2.7.** FFmpeg option hotfix and `faststart`: `moov_size`, `movflags=+faststart` as fallback, `AVDictionary` leftover validation — `MEDIA_AND_RENDER.md` 1.2, 2.1.
- [x] **2.8.** `kerframe-core` sync with `ClipContent`, `TimeRemap`, `Project.compounds`, `Track.transitions`, `Mask`, per-channel `ColorGrade`, `ExportConfig.smart_cut`, `ExportStatus.smart_cut` — `CORE_SCHEMA.md` 3.1–3.5.
- [x] **2.9.** Extended `ExportConfig` (container, geometry/FPS, `encoder_id`, `rate_control`, advanced fields), `EncoderInfo.capabilities`, presets and `settings.json.hardware` — `CORE_SCHEMA.md` 3.7.1–3.7.2.

### DoD

- [x] Audio accepts planar `f32` PCM without FFI, supports resampling/varispeed, channels, `cpal`/`rtrb`, `ClockSeqlock`, reconnect; `AudioStreamSession` reads Audio Conform via `pread`, falls back via a limited decoder, window `[playhead - 1 s, playhead + 3 s)`, LRU ≤ 16.
- [x] DSP chain and ducking DAG are deterministic, PDC/pre-roll/warm-up compensate for latency, LUFS meter and 2-pass normalization work; Pass 1 parallelizes across ducking DAG levels and does not stall the GPU.
- [x] Probe, autodetection and export work without `ffmpeg`/`ffprobe` CLI; probes are async and cached, a driver crash returns the reason; `kerframe-session::export` is tested without `kerframe-cli`.
- [x] Video and audio are muxed into a container via `MediaEncoder`; formats, `faststart`, capabilities, `range`, readback without an intermediate `Vec<u8>` and `WaitForSubmissionIndex` work; forward coalescing and `FramePtsIndex` are covered by VFR tests.

## Phase 3: GUI editor (`iced`)

- [x] **3.1.** `kerframe-ui/src/theme/` (`ThemeTokens`, built-in themes, `iced_adapter`), `style/`, `Geist`/`Geist Mono` fonts, `settings.json`, `lock_viewport_neutral`, `CAMetalLayer.colorspace = sRGB` on macOS — `DESIGN_SYSTEM.md` 1, 3, `ARCHITECTURE.md` 5.4.
- [x] **3.2.** Player on `iced_wgpu`/`DeviceFactory`: single UI+preview device, `PreviewRenderer` with 4-slot GPU ring, lease/completion contract, `BackgroundPacer`, Dynamic Scrub Downscale, `DeviceLost` with recovery and window restart — `MEDIA_AND_RENDER.md` 2.1, `ARCHITECTURE.md` 5.1.
- [x] **3.3.** Two-layer timeline `Canvas`, GPU `PeaksPrimitive`/`FilmstripPrimitive`, `ThumbnailAtlas` 2048×2048 with 160×90 tiles, `.tpack`, zero-message `RedrawRequested`, local `CursorMoved` handling until `RedrawRequested`, zoom, scrubbing, snapping, Razor/Split, themes — `DESIGN_SYSTEM.md` 2.2, `MEDIA_AND_RENDER.md` 5.5.
- [x] **3.3b.** Timeline ergonomics: Track Headers, Track Lock/Hide, Edge Trim, Work Area In/Out and Loop, Copy/Paste/Cut, `Alt+Drag`/`DuplicateClips`, `D`/`A`, volume line, badges, vertical stereo meter — `CORE_SCHEMA.md` 3.4–3.5, `DESIGN_SYSTEM.md` 2.1.
- [x] **3.4.** Multi-selection, Copy/Paste Attributes, corner fade handles, Ripple Delete Gap, transient preview and Undo coalescing — `DESIGN_SYSTEM.md` 2.1, `CORE_SCHEMA.md` 4.1–4.3.
- [x] **3.4b.** Project shell: Top Menu/Project Bar, Welcome, `Unsaved` guard, `rfd`, OS drag-and-drop, `Match First Clip`, splitters and `ui_layout.json`, Bins, `Relink Missing Media`, `Export Still Frame` — `DESIGN_SYSTEM.md` 2.1.
- [x] **3.4c.** Left panel `Explorer | Media | History`, Source Preview and `Source | Program`, `InsertClip`/`OverwriteClip`, Hover-Scrubbing — `DESIGN_SYSTEM.md` 2.1.
- [x] **3.5.** Ripple Edit/Delete, Linked A/V, J/L-cut; commands in the model — `CORE_SCHEMA.md` 3.5, 4.1.
- [x] **3.6.** Timeline markers and J/K/L shuttle `2×/4×/8×` — `CORE_SCHEMA.md` 3.4, `MEDIA_AND_RENDER.md` 3.
- [x] **3.7.** On-canvas gizmos, `Contain | Cover`, `Safe Zones`, `Bypass All FX` — `DESIGN_SYSTEM.md` 2.1, `ARCHITECTURE.md` 5.3.
- [x] **3.8.** Auto-layout of multi-track recordings onto linked audio tracks via `AudioParams.stream_index`.
- [x] **3.9.** Async decode of preview layers via `MediaScheduler`, `FrameCache`, Cut Lookahead, latest-wins, adaptive seek, `PacketRing`, HW limits and CPU spillover — `MEDIA_AND_RENDER.md` 1.1, 2.1.
- [x] **3.10.** Inspector, `Settings` window, HUD, telemetry, Command Palette, `PremiereResolve`/`Vegas` layouts, export panel — `DESIGN_SYSTEM.md` 2.1, 4, `CORE_SCHEMA.md` 3.7.2, `MEDIA_AND_RENDER.md` 4.
- [x] **3.10a–d.** `Settings` modal (11 tabs), Command Palette, inspector with drag-to-scrub, `TelemetryStore`/`TelemetrySnapshot`, `Telemetry Drawer` and `Background Jobs Popover`.
- [x] **3.11.** GUI integration with `ExportService`: `StartExport`/`CancelExport`, `ExportStatus` channel, extended `ExportConfig`, capabilities validation, presets.
- [x] **3.12.** Auto-save and crash recovery: atomic dump, transaction log, `Recover`/`Discard` — `CORE_SCHEMA.md` 5, `DESIGN_SYSTEM.md` 4.

### Live MCP (5.1–5.3)

- [x] **5.1.** `rmcp` bridge in the background of the GUI process: `McpHost`, control-plane channels, Unix Socket/Named Pipe or loopback TCP with per-session Bearer token and `Origin`/`Host` validation, status in HUD — `MCP_SPEC.md` 1.
- [x] **5.2.** Basic Live MCP tools: state, edits, import, audio, export, frame and contact-sheet rendering — `MCP_SPEC.md` 2.
- [x] **5.3.** Visual indication of agent edits: `agent_highlight`, `[UI]`/`[MCP]` tags, MCP status in HUD — `DESIGN_SYSTEM.md` 1.

#### DoD Live MCP

- [x] An external MCP client controls the open editor without UI desync; transport uses Unix Socket/Named Pipe or loopback TCP only with a per-session Bearer token and `Origin`/`Host` validation.
- [x] Any agent action is undone with a single `Ctrl+Z` or `undo`; an invalid transaction does not change the project; `BusyInteractiveEdit` protects an active drag; `cancel_export`/`undo` return structured errors for an unknown `job_id`/empty `Undo`.
- [x] `render_frame`/`render_frames_batch`/`render_contact_sheet` match preview/export; `render_*` limits are enforced and covered by tests; `kerframe-mcp` depends only on `kerframe-core` (+ `McpHost`).

### DoD

- [x] Full GUI scenario: import, multi-selection, Copy/Paste Attributes, fades, Track Lock/Hide, Ripple Delete Gap, ripple/linked/J-L-cut, gizmos, Fill/Cover, markers, J/K/L, LUFS meter, export via `ExportService` with extended `ExportConfig`, `hardware` in `settings.json`.
- [x] v1.0 shell and panels: Project Bar, Welcome, `Unsaved` guard, `rfd`, drag-and-drop, `Match First Clip`, splitters and `ui_layout.json`, `Explorer | Media | History` tabs, `Source | Program`, Track Headers, Edge Trim, Work Area/Loop, clipboard and `OverwriteClip`, `Alt+Drag`, `D`, `A`, volume line, badges, stereo meter, context menus, `Export Still Frame`, Safe Zones, `Bypass All FX`, `Relink Missing Media`, `Settings` (11 tabs), `Telemetry Drawer`/`Background Jobs Popover`.
- [x] Scrubbing and cuts of 4K H.265/AV1 complete without decode errors; `App::update` receives no `Tick`; clips are culled with `partition_point`; `.peaks` waveforms and `ThumbnailAtlas` are drawn with GPU primitives; single UI+preview device via `DeviceFactory`; GPU ring slots are returned through the completion hook; `DeviceLost` restarts the window with a recovery dump; sRGB `CAMetalLayer` on macOS; `PresentMode::Fifo` and 0 FPS when idle; `CursorMoved` coalesces until `RedrawRequested` with one transaction committed on `MouseUp`; HUD text counters update 2–4 times per second.
- [ ] The `Preview + UI` frame budget is checked against `refresh_hz` (`1_000_000 / refresh_hz`, `Preview 1/2` + Dynamic Scrub Downscale) via `kerframe bench`.
- [x] `lock_viewport_neutral` is honored, theme change resets the `Canvas` cache, track height does not enter `Undo/Redo`, auto-save restores the project.
- [x] Key layouts (`PremiereResolve`/`Vegas` + `keymap_overrides`) switch; there are no visual hardcodes outside `ThemeTokens`.

## Mini-step 3.5: Pre-Phase 4 Diagnostics & Regression Hardening

Record the current transfer costs first. Establish color and frame selection references before changing the render graph so each optimization can be compared with the same inputs and expected frames.

- [ ] **3.13a.** Extend `kerframe bench` and export reports with structured transfer accounting per `CORE_SCHEMA.md` 3.7 and `MEDIA_AND_RENDER.md` 2.4/4: per-range backend/input_route/output_route/fallback, transfer byte counters, separate slot-wait/map/encode timings, unknown versus measured zero, and logical versus physical traffic.
- [x] **3.13b.** Distinguish BT.2020 NCL and CL at probe and frame conversion, including legacy metadata, implement NCL coefficients and explicit unsupported CL, and add Naga reflection ABI checks per `CORE_SCHEMA.md` 2.4, `MEDIA_AND_RENDER.md` 2.2/2.4 and `AGENTS.md`. Cover saturated full/limited-range P010 inputs against the independent CPU reference and failing same-size `f32`/`u32` and missing-binding fixtures.
- [ ] **3.13c.** Prepare samples offline with `scripts/generate-timing-fixtures.sh` and share pre-encoded decoder-only timing fixtures between `kerframe-media` and `kerframe-session` tests per `ARCHITECTURE.md` 5.2 and `MEDIA_AND_RENDER.md` 2.4. Cover H.264/HEVC B-frames with `elst` pre-roll, `negative_cts_offsets`, 30 → 15 fps VFR, audio tail past video, flash/click pairs, mirrored zero-rotation input and equivalent subpixel crops.

### DoD

- [ ] Save comparable 1080p and 4K baselines for software and available hardware routes, including forced staging and per-stage p50/p95/p99. Reconcile per-frame bytes with totals and flag unavailable measurements.
- [ ] The color tests detect BT.709 coefficients on BT.2020 NCL input and prevent CL from silently taking the NCL path. ABI checks reject both invalid fixtures and accept production shaders.
- [ ] At 24000/1001, 30000/1001 and 60000/1001, each output slot belongs to exactly one side of a cut between adjacent clips. Check every frame within ±2 slots of every cut individually across index lookup, seek, preview, MCP and decoded export. Use the shared PTS tolerance, verify flash/click alignment within one output period and distinguish an intentional audio tail from truncated video.

## Phase 4: Effects, color and render optimization

- [ ] **4.0.** Minimal `RenderDag` and `Transient Texture Pool`: `SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment` in `Composite(BaseVideoStack, OverlayStack)`, `FramePtsIndex` before the decoder, occlusion culling, `Vec<RenderPassOp>`, 64/128 px buckets, `logical_dims`/`active_extent`/`scissor_rect`/`uv_clamp_min`/`uv_clamp_max`, `crop_origin`, `AVCHROMA_LOC`; golden-frame equivalence of the raster/fast path and the fractional FPS rule — `MEDIA_AND_RENDER.md` 2.2, `CORE_SCHEMA.md` 2.2.
  - [x] Apply strict occlusion culling before `FrameProvider::frames_batch` per `MEDIA_AND_RENDER.md` 2.2: cull only proven opaque coverage and retain uncertain dependencies.
  - [ ] Implement speculative warm-up separately in `kerframe-session` per `MEDIA_AND_RENDER.md` 2.1: exact event search in `[t, t + 1 s]`, conservative interpolated crossings, stale-generation discard and complete-scene hold on a miss while audio advances.
- [ ] **4.1.** Vertical zero-copy slice on macOS and GPU infrastructure: `VideoToolbox → IOSurface → Metal`, `CVMetalTextureCacheFlush`, Tier 1/2 on an isolated `GpuContext`, minimal RAII releases of HW sessions, direct YUV sampling, `StagingUploadPool`, `kerframe bench` (`--synthetic`/`--input --pipelined`), `ExternalSurface` and HAL interop — `MEDIA_AND_RENDER.md` 1.1, 2.1–2.4, `ARCHITECTURE.md` 5.1/5.8.
  - [ ] Size the zero-copy output surface ring dynamically for `b_frames + lookahead_frames + pipeline_depth` within `VramBudget` (`MEDIA_AND_RENDER.md` 2.3), track slot generation, GPU completion and encoder release independently, trace direct input, direct output and forced fallback with the 3.13a counters and keep the same `Compositor` across transports.
- [ ] **4.2.** 1-layer YUV→YUV fast path: passthrough GPU copy and `Color Grade/LUT` branch in WGSL, automatic applicability, fallback to the raster pipeline, golden-frame and bench — `MEDIA_AND_RENDER.md` 2.1–2.2.
- [ ] **4.3.** Keyframe editor (easing curves) for transforms, volume and effects/audio, local drag without `Message` per mouse movement, SDF AA — `CORE_SCHEMA.md` 3.6, `DESIGN_SYSTEM.md` 2.2.
- [ ] **4.4.** Post-FX and shared WGSL modules: `.cube` LUT, Pre-Transform FX (`ChromaKey`, `ColorGrade`), Post-Transform Spatial FX (`DualKawaseBlur`, `DropShadow`), layer/effect masks, rounded corners/borders — `MEDIA_AND_RENDER.md` 2.2, `CORE_SCHEMA.md` 3.5.
- [ ] **4.4b.** Effects & Generators Browser, 3-way Color Wheels, base effects and audio v1.0: `Effects` tab, effect stack, `Lift/Gamma/Gain`, `Transform.flip_x/flip_y`, `ClipContent::Generator`, spatial FX `Sharpen`/`Vignette`/`Mosaic`, `AudioEffect::Eq`, `DetachAudio`, `Normalize Clip Peak`, `AudioParams.enabled`, `EffectPreset` — `DESIGN_SYSTEM.md` 2.1, `CORE_SCHEMA.md` 3.5/3.7.3/3.8, `MEDIA_AND_RENDER.md` 2.2/3.
- [ ] **4.5.** HDR→SDR tone mapping (Reinhard/BT.2390/ACES), `BT.2020`/`Display P3` → `BT.709`, NCLC tag policy, safe sRGB OETF, golden-frame tests for PQ/HLG — `MEDIA_AND_RENDER.md` 2.2, `ARCHITECTURE.md` 5.4.
  - [ ] Follow the HDR reference in `MEDIA_AND_RENDER.md` 2.2/2.4: linear working space through effects, output-pass tone mapping, PQ peak selection, shared CPU reference and color-versioned cache/proxy keys.
- [ ] **4.6.** GPU scopes `RGB Histogram`/`Waveform` (compute over `work_texture`) — `MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.1.
- [x] **4.7.** `Rect`/`Ellipse` masks with `Feather`/`Invert`, combination with effects, player overlay — `CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.8.** Transitions `Cross-dissolve`/`Dip to Black`/`Slide/Wipe`, handle validation, `overlap_before_start + overlap_after_end <= clip.duration`, `ProjectEngine` cascade, audio crossfade — `CORE_SCHEMA.md` 3.4.
- [ ] **4.9.** Adjustment Layers: `ClipContent::Adjustment` applies effects/color grading to underlying tracks, commands and Undo; compound clip rendering — v1.1.
- [ ] **4.10.** `TimeRemap` limited to `Constant { speed, reverse } | FreezeFrame { source_time_us }` and pitch-preserved stretch (`Constant` 0.125–8× without reverse) — `MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.5.
  - [ ] Add Rubber Band R3 in `kerframe-audio` for high-quality pitch-preserving stretch. Compare music and speech offline, test latency compensation and keep processing outside the audio callback.
  - [ ] Bypass tempo/stretch at forward 1× and implement the pre-FX retime preview cache per `MEDIA_AND_RENDER.md` 1.4 and `ARCHITECTURE.md` 5.2, including 1.5×/2× 4K benchmarks, `PreviewEncoding::Retime` fallback, alpha bypass, composite key and originals for exact stills/MCP/export.
- [ ] **4.11.** `.srt`/`.ass`/JSON import and subtitle/text rendering: `cosmic-text` + `tiny-skia` into a bounded GPU glyph/word atlas with `raster_scale` bucketing, WGSL-driven `active_word`/color/transform animation without per-frame CPU uploads, tight-bbox fallback for complex ASS cues, title fonts — `CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.12.** Background All-Intra proxies per `auto_proxy_policy` and Fast Lossless remux via `rsmpeg` with progress/cancel, bound to `AssetId`/fingerprint — `MEDIA_AND_RENDER.md` 1.4.
  - [ ] Follow proxy acceptance and per-volume disk reservation rules in `MEDIA_AND_RENDER.md` 1.4/5.3, including stale-result rejection, feasibility before eviction and in-memory LRU without `mtime` changes. Keep the accelerated playback cache in 4.10 separate from All-Intra editing proxies.
- [ ] **4.12b.** Run bounded pre-publication validation and read-only audio measurement in `kerframe-session`/`kerframe-media` per `CORE_SCHEMA.md` 3.7 and `MEDIA_AND_RENDER.md` 2.1/4. Structural evidence is separate from decoded AAC/Opus loudness; publish `Verified` or warning-bearing `Unverified`, block `Invalid` preserving the existing destination, keep cancellation separate, and reserve `ExportDiagnostics` capacity for required events.
- [x] **4.12c.** Compute the analytical RMS sidecar in the single peaks/conform decode per `MEDIA_AND_RENDER.md` 1.3, and use it for cut-edge warnings and opt-in `"rms"` `detect_silences` per `MCP_SPEC.md` 2 and `DESIGN_SYSTEM.md` 2.1.
- [x] **4.13.** Built-in and user JSON themes, switching without restart, `lock_viewport_neutral` — `DESIGN_SYSTEM.md` 3.
- [ ] **4.14.** Transform Motion Blur: `shutter_angle_deg`, subframes `clamp(ceil(shutter_angle_deg / 22.5), 2, 16)`, `Rgba16Float` accumulation, single source decode — `CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.15.** Scale filtering by `quality_tier`, `scale_ratio` and `resample_quality`: Lanczos3 at `scale_ratio <= 2.5`, mip chain above the threshold, Catmull-Rom upscale, golden-frame tests — `MEDIA_AND_RENDER.md` 2.2.

### DoD

- [ ] **Render graph.** `RenderDag` resolves `FramePtsIndex` before decode and emits `RenderPassOp` lifetimes. Pool reuse respects animated bounds, logical dimensions, UV clamps and chroma location. Adjacent covers and subpixel seams match the reference with culling disabled pixel for pixel. Fully covered layers issue zero current-frame decode requests. `PipelineCache` reduces cold start after restart.
- [ ] **Playback.** Warm a 300 ms reveal entirely inside the lookahead window. In scrub A → seek B → late A → play B → cut C, reject stale results and hold the complete scene, including overlays and gizmos, during a miss while audio advances. Pass the cut and VFR tests from 3.13c.
- [ ] **GPU transfer.** The macOS HAL route measures zero full-frame host transfers at both boundaries. Delayed encoder release across ring wrap-around never overwrites a live slot. Forced fallback records its reason. Direct YUV sampling and the single-layer fast path match the raster reference and reduce VRAM traffic in `kerframe bench` with p50/p95/p99 recorded.
- [ ] **Color.** Compare 16 BT.2020 patches for PQ and HLG through the highlight knee against the CPU reference. Verify Display P3 conversion, NCLC tags, preview tone, invalid mastering denominators and cache invalidation on peak changes. The `65000.0` guard keeps PQ at exposure +10 finite. LUT, grading and scopes are deterministic.
- [ ] **Raster quality.** At 0.5×, 1× and 2.7×, hard masks have one output pixel of AA. Check outer columns and saturated transparent pixels for halos after resize and sharpen. Lanczos3 bounds alpha to [0, 1] and RGB to nonnegative values. Skip mipgen at `scale_ratio <= 2.5`. Text uses tight bounds and the GPU glyph atlas: animated `active_word` subtitles perform zero per-frame CPU rasterization or texture uploads while scale stays within the `raster_scale` bucket. Deterministic motion blur reuses one source decode.
- [ ] **Editing and proxies.** Edit a project with All-Intra proxies, inserts, transitions, adjustment layers, subtitles and constant/freeze retiming. Verify the 4.4b stack with golden and audio tests. Master and proxy agree on geometry and cut frame IDs. Retime hits preserve IDs across fractional starts and splits, and alpha bypasses the 8-bit cache. Concurrent writes, cancellation, relink and eviction preserve active files and fingerprints. Theme changes retain viewport neutrality and reject invalid themes without restart.
- [ ] **Audio.** Pitch-preserved stretch passes offline tests and forward 1× preserves impulse position. One PCM decode produces peaks, conform and RMS. At 44.1 kHz, 200 buckets span exactly 44,100 samples per channel. Cover silence, impulses, opposite polarity and a partial tail.
- [ ] **Export.** Fast Lossless passes `AV_EF_EXPLODE`, DTS and boundary-frame checks. Verify exact decoded CFR counts, all three publication outcomes, cancellation, video-only delivery and terminal diagnostics under log saturation. The AAC/Opus report flags an induced true-peak overshoot without altering the file.

## Phase 5: Extended Live MCP (5.4–5.5)

- [ ] **5.4.** Extend the MCP schema to all typed commands/properties in `CORE_SCHEMA.md` (markers, ripple/links, `RippleDeleteGap`, Copy/Paste Attributes, transitions, masks, speed ramp/reverse/freeze, pitch-preserved stretch, audio chain/ducking, adjustment/compound, `range` In/Out, v1.0 commands, 5-band `Eq`, `Sharpen`/`Vignette`/`Mosaic`, `ClipContent::Generator`), add `list_effects`, `export_still_frame`, `set_work_area`, `get_telemetry`; mutating tools check the active `PreviewOverride` and return `BusyInteractiveEdit { revision }`, `set_work_area` honors `expected_revision` — `MCP_SPEC.md` 2.
  - [ ] Expose transfer diagnostics and export verification results through the existing telemetry and export tools. Add opt-in RMS silence detection with the same duration and padding rules. Preserve peak-based results by default and prepare missing analysis data off the UI and audio threads.
- [ ] **5.5.** `MCP_SPEC.md` 4 acceptance scenario: `list_effects` → import → `detect_silences` → `set_work_area`/`apply_edits` → `render_frames_batch`/`render_contact_sheet` → `export_still_frame` → manual edit → `get_telemetry` → `Ctrl+Z`/`undo` → export with In/Out and `cancel_export`.
  - [ ] Compare default and RMS results on a short impulse inside a quiet interval. Check cache invalidation after relink and surface an unverified export warning to the client.

### DoD

- [ ] An external MCP client controls the open editor without UI desync; the 5.1–5.3 base and the 5.4 extended schema work on one `McpHost`.
- [ ] Any agent action is undone with a single `Ctrl+Z` or `undo`; an invalid transaction does not change the project; `BusyInteractiveEdit` protects an active drag; `render_frame`/`render_frames_batch`/`render_contact_sheet` match preview/export.
- [ ] All tools return structured errors and do not block UI/audio; `kerframe-mcp` depends only on `kerframe-core` (+ `McpHost`); `render_*` limits are enforced; `list_effects`, `export_still_frame`, `set_work_area`, `get_telemetry` are covered by tests and match the `MEDIA_AND_RENDER.md`/`CORE_SCHEMA.md` contracts.

## Phase 6: Zero-Copy, headless MCP and base cache hierarchy (v1.0)

- [ ] **6.1.** `kerframe-cli` headless mode for MCP without a GUI: own `ProjectEngine` + `McpHost`, same tools and `Transaction` — `MCP_SPEC.md` 1.
- [ ] **6.2.** Token overrides from `settings.json` and hot-reload of user themes (`notify`): user UI/mono fonts, base sizes and `ui_scale`, caching of selected family paths, background system font scan after the first frame, optional `load_font_file` in `vendor/iced_graphics` and explicit glyph fallback — `DESIGN_SYSTEM.md` 1/3, `MEDIA_AND_RENDER.md` 2.1.
- [ ] **6.3.** Zero-copy input on all platforms: `FramePayload::Gpu(ExternalSurface)` via `wgpu::hal` interop on the UI `GpuContext`; the native resource owner is retained until GPU work completes, the decode fence for UI preview is awaited on the decoder background thread; macOS/Windows/Linux paths and RAM fallback with reason — `MEDIA_AND_RENDER.md` 1.1/2.3.
- [ ] **6.4.** Zero-copy output on all platforms on an isolated `GpuContext`: Tier 1/Tier 2, dynamically sized output surface ring for `b_frames + lookahead_frames + pipeline_depth` bounded by `VramBudget`, `MediaEncoder` without readback/pipe, Windows only `wgpu DX12` (native `AV_PIX_FMT_D3D12`, one Shared NT Handle on the final `NV12`/`P010` ring or pinned staging), Linux `VkInstance`/timeline semaphores, macOS `realtime=0` and `MTLSharedEvent` — `MEDIA_AND_RENDER.md` 2.3.
- [ ] **6.5.** VRAM prefetch ring-buffer of 8–16 frames, slab surface pool, GOP cache at `preview_scale` via `copy_texture_to_texture` with `AVFrame` return, reverse GOP burst, `VramBudget` (DPB + OS telemetry once per second, L1 compression under shortage; on UMA a single pool of 35–45% RAM), Cut-Point Cache; at export start the broker releases preview HW sessions — `MEDIA_AND_RENDER.md` 2.3/5.1–5.2.
  - [ ] Use the live-byte estimates and admission rules from `MEDIA_AND_RENDER.md` 2.3 for prefetch and reverse bursts, counting UMA allocations once and reusing the 6.7 planner.
  - [ ] Implement Export Cut Pre-Roll in `kerframe-session::export` per `MEDIA_AND_RENDER.md` 2.1: open/seek/pre-decode the next clip ahead of cut boundaries under `ResourceBroker` (`HwDecodeLease`/`VramBudget`), release finished decoders immediately, and verify reduced cut-stall latency on multi-cut Long-GOP timelines in `kerframe bench --input --pipelined`.
- [ ] **6.6.** Shader fusion in the `RenderDag` compiler: merge per-pixel effects (Grade+LUT+Chroma Key+masks) into one WGSL pass via build-time module concatenation and `override` constants, active branches only; separate passes for Kawase/shadow — `MEDIA_AND_RENDER.md` 2.2.
  - [ ] Apply the 3.13b ABI checks to generated variants and compare fused and separate passes on the same golden scenes.
- [ ] **6.7.** Base L1/L2/L3 hierarchy: L1/L2 budgets (percentages and ranges, UMA pool), `ResourceBroker` with RAII leases `HwDecodeLease`/`HwEncodeLease`/`IoBudget`, `VramBudget`, closing preview HW sessions on export, L3 with separate Audio Conform/Proxies/Thumbnails quotas and paced background warm-up — `MEDIA_AND_RENDER.md` 5.
  - [x] Broker ownership rules are fixed in `AGENTS.md`, `ARCHITECTURE.md` 5.1, `CORE_SCHEMA.md` 1/3.7 and `MEDIA_AND_RENDER.md` 2.3/4: runtime `ResourceBroker` and the pure `VramBudget` admission planner live in `kerframe-session`, with serializable config/telemetry DTOs in `kerframe-core`.
  - [ ] Implement the pure session `VramBudget` planner and lease runtime per `MEDIA_AND_RENDER.md` 2.3: data-only time/adapter inputs, admission and unsettled-evidence rules, per-pass grants, reconciliation, stale-reading handling and UMA accounting; add `FakeClock`/`FakeVram` boundary tests from `MEDIA_AND_RENDER.md` 2.4.
  - [ ] Implement export priority, preview HW-session release, cooperative yield order/cooldown/cancellation, and degrade/defer behavior per `MEDIA_AND_RENDER.md` 2.3.
  - [ ] Implement worker containment and unconfirmed-cleanup accounting per `ARCHITECTURE.md` 5.1 and `MEDIA_AND_RENDER.md` 2.3.
- [ ] **6.8.** CI/CD: release builds/bundles for Windows/Linux/macOS, `kerframe-render` runs on DX12/Vulkan/Metal, up-to-date `README.md` and theme documentation, GPL notices and matching source archives per `ARCHITECTURE.md` 5.2.

### DoD (v1.0)

- [ ] Headless MCP works without a GUI on the same contracts as Live MCP; token overrides/hot-reload honor `lock_viewport_neutral`, broken user files are rejected.
- [ ] Zero-copy is active on supported GPUs: UI preview on a single device via `DeviceFactory`, export on an isolated `GpuContext`, Windows only `wgpu DX12`; surfaces are retained until `WaitForSubmissionIndex`/`on_submitted_work_done`; native fences/barriers, Tier 1/2 and RAM fallback are covered by tests; `ResourceBroker` coordinates HW sessions, `VramBudget`, `IoBudget` and closes preview sessions at export start; prefetch/GOP, Cut-Point Cache and the 1-layer fast path give measurable benchmark gains.
- [ ] L1/L2/L3 honor budgets and quotas; on UMA L1+L2 are a single pool; paced background warm-up does not compete with UI/playback/scrub/export; `ExportConfig.use_render_cache = false` by default; Audio Conform/Proxies/Thumbnails quotas are separate; Audio Conform is reused between preview and export.
- [ ] Repeat the 4.1 ownership, dynamic output-ring (`b_frames + lookahead`), and transfer tests on each supported backend, and verify Export Cut Pre-Roll eliminates Long-GOP cut stalls without exceeding `HwDecodeLease`/`VramBudget`. With `FakeClock` and `FakeVram`, test 4999/5000 ms yield and 19999/20000 ms commitment boundaries, stale readings, simultaneous grants, cancellation and UMA accounting. Two jobs cannot claim the same bytes.
- [ ] Exercise worker failure, cancellation during launch and parent exit with a descendant still running. Verify tree cleanup, timeout reporting and lease recovery.
- [ ] CI/CD builds and tests all platforms (including DX12/Vulkan software adapters and Metal); release checks verify the GPL build and source distribution in `ARCHITECTURE.md` 5.2 and real 8/10-bit CPU encoding; all gates and golden-frame tests are green.

## v1.1 / Post-v1.0

v1.1 includes functional tasks without a bench condition and performance tasks that are enabled after `kerframe bench` on target hardware (1080p/4K, p50/p95/p99 per stage) confirms that the corresponding stage is a measured bottleneck.

### Functional tasks

- [ ] **4.16.** Compound Clips: execution of `ClipContent::Compound { compound_id }` — nested `Project.compounds` with a cycle-free DAG, depth ≤ 8 and prohibition of shortening a nested `Timeline` below the outer clip's `source_end`; on `Video`, render visual tracks without sound, on `Audio`, mix audio tracks; expansion in `RenderDag` — `CORE_SCHEMA.md` 3.5.
- [ ] **4.17.** SpeedCurve: execution of `TimeRemap::SpeedCurve { curve, reverse }` — piecewise-linear speed, strictly increasing nodes, quadratic integral and inverse via `sqrt`, `O(log K)`, node insertion on `SplitClip`, `TrimClip` rules — `CORE_SCHEMA.md` 3.5, 4.1.
- [ ] **4.18.** Smart Cut: contract and acceptance criteria — `MEDIA_AND_RENDER.md` §7.
- [ ] **4.19.** Advanced Color & FX: `RGB/Luma Curves`, `HSL Secondary`, `Film Grain / Noise`, `Glow / Bloom`, `Directional/Radial Blur`, `Outline/Stroke`, `Camera Shake`, animated title templates, `Split-Screen Before/After`; effect contracts, AABB padding, golden-frame equivalence and determinism are fixed in the profile documents before implementation — `MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.2, `CORE_SCHEMA.md` 3.5/3.8.
  - [ ] Stabilization with libvidstab. Analyze motion in the background, apply the smoothed trajectory and auto-zoom in the shared GPU compositor, then compare preview and export frames.
  - [ ] Voice Isolate audio effect. Evaluate RNNoise and DeepFilterNet for speech quality, latency, CPU load and model distribution rights.
- [ ] **4.20.** Advanced editing tools: `Roll / Slip / Slide`, `Timeline Minimap`, `Audio Track Mixer`, `Export Queue`, `Consolidate / Collect`, `Workspace Presets`, clip color labels, GUI launch of `kerframe bench` — `DESIGN_SYSTEM.md` 2.1/4, `CORE_SCHEMA.md` 3.5/4.1, `MEDIA_AND_RENDER.md` 2.1/3.
- [ ] **4.20a.** Optional strict export mastering and post-publication QA for the Export Queue per `MEDIA_AND_RENDER.md` §7 and DTOs in `CORE_SCHEMA.md` 3.7–3.8: bounded audio-only retry with unchanged video remux, remeasurement and structural revalidation, then cancellable background `FileQA` honoring authored fades, gaps and silence.
- [ ] **4.20b.** Automatic audio sync for multicam and external microphones per `MEDIA_AND_RENDER.md` §7 and `CORE_SCHEMA.md` 3.8: streaming two-stage analysis through media/audio/session, UI display, and separate revalidated application through `sync_audio_clips` (`MCP_SPEC.md` 2.2) with drift correction independent of offset.

### Performance tasks (after `kerframe bench` confirmation)

- [ ] **4.21.** Tile-based fused compositor — contract and entry condition via `kerframe bench` in `MEDIA_AND_RENDER.md` §7.
- [ ] **6.9.** Parallel Segment Export: multi-engine scheduling (`max_concurrent_sessions` / Apple Media Engines / multi-NVENC), GOP/cut-aligned segment workers coordinated by `ResourceBroker`, lossless packet concatenation via `rsmpeg`, and automatic disable under 2-pass VBR or VRAM pressure — contract and bench entry condition in `MEDIA_AND_RENDER.md` §7.
- [ ] **6.10.** L3 Render Cache and `IdleRenderCache` — contract in `MEDIA_AND_RENDER.md` §7.
- [ ] **6.11.** Clean feed to a second monitor and detachable panels — research after v1.0.

### DoD (v1.1)

- [ ] Functional tasks 4.16–4.20 are completed without a bench gate and confirmed by tests: Compound Clips expand in `RenderDag`; `SpeedCurve` passes integrals/inverse/`SplitClip`/`TrimClip`; Smart Cut passes the `AV_EF_EXPLODE` test and all fallback conditions; Advanced Color & FX and advanced editing tools have fixed contracts, golden-frame/UI/queue tests and do not break v1.0 determinism/invariants.
- [ ] Strict mastering (4.20a) corrects a lossy true-peak overshoot with identical video packet payloads and timestamps. Test retry exhaustion. Background `FileQA` detects injected defects, accepts intentional fades, gaps and silence, and leaves published files intact on cancellation.
- [ ] Audio sync (4.20b) recovers known positive and negative delays and synthetic clock drift. Silence, periodic ambiguity, insufficient overlap, stale results and cancellation leave the timeline unchanged. Missing drift evidence yields `None`. UI and MCP apply the same offset in one undoable transaction. Peak PCM storage stays bounded as recording length grows.
- [ ] Parallel Segment Export (6.9) passes `AV_EF_EXPLODE`, exact CFR frame counts, ±2-frame seam parity at every segment boundary, and continuous audio muxing, with measurable wall-clock speedup on multi-engine hardware and deterministic fallback to single-stream export on single-engine GPUs or 2-pass VBR.
- [ ] Each performance task (4.21, 6.9, 6.10) is enabled only based on `kerframe bench` numbers on target hardware (1080p/4K, p50/p95/p99 per stage); the v1.0 path (rasterization + 1-layer fast path, mastering without Render Cache, All-Intra proxies) remains the reference and does not regress; golden-frame tests confirm tile-fused and raster path equivalence.

## v1.2+

- [ ] Evaluate local `whisper.cpp` transcription, word search and MCP edits for pauses and filler words.
- [ ] Add CLAP audio plugin hosting with isolated scanning and project state recall.
- [ ] For interlaced sources, test `bwdif` and `yadif` at input with field order and timestamp coverage.

## Related documents

- [`ARCHITECTURE.md`](ARCHITECTURE.md)
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
