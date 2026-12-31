# Kerframe — Дорожная карта

Живой чеклист: задача отмечается `[x]` после проверки и прохождения DoD; фаза закрывается, когда отмечены все её задачи и DoD. Профильные контракты — в [`ARCHITECTURE.md`](ARCHITECTURE.md), [`CORE_SCHEMA.md`](CORE_SCHEMA.md), [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), [`MCP_SPEC.md`](MCP_SPEC.md).

**Текущий статус:** Фазы 1 и 2, мини-шаг 1.5 и задачи `3.1`–`3.12`, `5.1`–`5.3` завершены. Открыты проверка бюджета кадра относительно `refresh_hz`, Фаза 4, расширенный MCP (5.4–5.5) и Фаза 6.

## Правила и гейты

- Порядок: 1 → 1.5 → 2 → 3 → Live MCP 5.1–5.3 → 4 → 5 (5.4–5.5) → 6.
- Гейты после каждой задачи:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- Матрица тестов по подсистемам — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 6, [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4 и [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2.

## Фаза 1: Фундамент и headless-рендер (завершена)

- [x] **1.1.** Cargo Workspace, сборка `rsmpeg` (FFmpeg 8.x, dynamic linking) под Windows/Linux/macOS, скрипты `scripts/setup-ffmpeg-*` — `ARCHITECTURE.md` 5.2.
- [x] **1.2.** `kerframe-core`: модель, `Transaction`, `Undo/Redo`, `.kerframe.json`, unit-тесты — `CORE_SCHEMA.md` 1–6.
- [x] **1.3.** `kerframe-media`: probe, декодер CPU+HW, аудио в `f32` PCM, LRU-кэш, `.peaks`.
- [x] **1.4.** `kerframe-render`: headless `wgpu`-композитор, WGSL-конвертация, Layer Uber-Shader, общие DTO.
- [x] **1.5.** Видео-экспорт через pipe в `ffmpeg` CLI и автодетект энкодеров.

### DoD

- [x] CLI `render`/`probe`/`encoders` рендерит валидный MP4 с двумя дорожками, альфой, кропом и трансформом; тайминги стадий пишутся в лог.
- [x] `render_frame(project, time_us)` детерминирован; golden-frame и core-тесты зелёные; единая версия `wgpu`, цветовой/альфа-пайплайн, чётные размеры вывода.

## Мини-шаг 1.5: Подготовка к Фазе 2 (завершён)

- [x] **1.5.1.** Контракт `VideoFrame`/`FramePayload`/`FrameRequest`/`FrameSet`/`FrameProvider`, `OwnedAvFrame` без копирования и `ByteBufferPool` для перепаковки — `MEDIA_AND_RENDER.md` 1.1.
- [x] **1.5.2.** CI на software-адаптерах DX12/Vulkan и Metal: Tier 1 `texture_storage_2d`, Tier 3 `array<u32>` readback, atomic fallback — `MEDIA_AND_RENDER.md` 2.4.
- [x] **1.5.3.** Расширенный `ExportConfig`: `range`, аудиокодек/битрейт, LUFS, `encoder_options`, `use_render_cache`, пресеты, проверка `EncoderInfo.capabilities` — `CORE_SCHEMA.md` 3.7.
- [x] **1.5.4.** Диагностика: ротация логов, стартовый баннер, panic hook и recovery-дамп, `kerframe doctor`, Diagnostic Bundle, режим `--internal-*`.
- [x] **1.5.5.** `kerframe bench`: синтетический прогон 1080p/4K по стадиям, p50/p95/p99 и FPS — `MEDIA_AND_RENDER.md` 2.4.
- [x] **1.5.6.** Output-конвейер: Tier 1 и Tier 3, atomic fallback, `PendingReadback::finish_with`, staging-кольцо `K = 3` — `MEDIA_AND_RENDER.md` 2.1–2.2.
- [x] **1.5.7.** Синхронизация `kerframe-core` с контрактами: абсолютные границы времени, snapshot-Undo с лимитом 200, CoW клипов, `AssetKind::Lut`, `ColorGrade` — `CORE_SCHEMA.md` 2–4.
- [x] **1.5.8.** Бинарный `.peaks` v1 с 72-байтным заголовком, mipmap-пирамидой и атомарной записью — `MEDIA_AND_RENDER.md` 1.3.

### DoD

- [x] `VideoFrame`-контракт без вложенных `Arc`; `OwnedAvFrame` без копирования плоскостей; `ByteBufferPool` без аллокаций на перепаковке/fallback.
- [x] CI на software-адаптерах зелёный; Tier 1, Tier 3 и atomic fallback подтверждены на трёх бэкендах.
- [x] `ExportConfig` содержит `range`, аудио, LUFS, `encoder_options`, `use_render_cache`, пресеты; проверка capabilities и unit-тесты проходят.
- [x] Логи, баннер, `kerframe doctor`, crash-recovery и `kerframe bench` с p50/p95/p99 работают.
- [x] Форматы вывода, обе ветки, `cs_yuv420p` и `PendingReadback::finish_with` подтверждены тестами.
- [x] Core использует абсолютные границы без накопления, snapshot-Undo (200 шагов), CoW клипов, `AssetKind::Lut`; `.peaks` читается и пишется атомарно.

## Фаза 2: Аудио-движок, `rsmpeg`-экспорт и VFR (завершена)

- [x] **2.1.** `kerframe-audio`: planar `f32` PCM, `rubato`/varispeed, микшер, `cpal` + `rtrb`, inline `Seqlock<ClockState>`, J/K/L shuttle/reverse, reconnect с backoff; L3 Audio Conform Cache (`i16`/`f32`, чанки по 10 с, bitmap, lazy-генерация), `AudioParams.channel_mode` — `MEDIA_AND_RENDER.md` 3, 5.4.
- [x] **2.2.** Micro-fades 5–20 мс и `Audio Crossfade` — `MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.5.
- [x] **2.3.** DSP-цепочка: EQ, компрессор, gate, limiter, volume envelopes, ducking-DAG, PDC и pre-roll, LUFS-метр, 2-pass нормализация — `MEDIA_AND_RENDER.md` 3.
- [x] **2.4.** `rsmpeg`-only медиа-слой: probe без CLI, self-spawn автодетект энкодеров/декодеров, `encoder_cache.json`, `EncoderInfo.capabilities`, FFI-валидация — `MEDIA_AND_RENDER.md` 1.2.
- [x] **2.5.** `MediaEncoder` и 3-стадийный экспорт `Decode → GPU Composite → Encode + Mux`, `AudioSampleSource`, Pass 1 параллельно видео, readback в пул `AVFrame`, staging-кольцо, пресеты энкодеров — `MEDIA_AND_RENDER.md` 2.1.
- [x] **2.6.** VFR/PTS-маппинг и `FramePtsIndex`: `moov`-парсинг для MP4/MOV, ленивый индекс для fragmented/MKV/TS, `.ptsidx`, правило последнего кадра `pts_us <= target_pts_us + 2 µs` — `MEDIA_AND_RENDER.md` 1.1, `CORE_SCHEMA.md` 2.2.
- [x] **2.7.** Хотфикс FFmpeg-опций и `faststart`: `moov_size`, `movflags=+faststart` как fallback, проверка остатка `AVDictionary` — `MEDIA_AND_RENDER.md` 1.2, 2.1.
- [x] **2.8.** Синхронизация `kerframe-core` с `ClipContent`, `TimeRemap`, `Project.compounds`, `Track.transitions`, `Mask`, поканальным `ColorGrade`, `ExportConfig.smart_cut`, `ExportStatus.smart_cut` — `CORE_SCHEMA.md` 3.1–3.5.
- [x] **2.9.** Расширенный `ExportConfig` (контейнер, геометрия/FPS, `encoder_id`, `rate_control`, advanced-поля), `EncoderInfo.capabilities`, пресеты и `settings.json.hardware` — `CORE_SCHEMA.md` 3.7.1–3.7.2.

### DoD

- [x] Аудио принимает planar `f32` PCM без FFI, поддерживает ресемплинг/varispeed, каналы, `cpal`/`rtrb`, `ClockSeqlock`, reconnect; `AudioStreamSession` читает Audio Conform через `pread`, fallback через ограниченный декодер, окно `[playhead - 1 с, playhead + 3 с)`, LRU ≤ 16.
- [x] DSP-цепочка и ducking-DAG детерминированы, PDC/pre-roll/прогрев компенсируют задержки, LUFS-метр и 2-pass нормализация работают; Pass 1 параллелится по уровням ducking-DAG и не останавливает GPU.
- [x] Probe, автодетект и экспорт работают без `ffmpeg`/`ffprobe` CLI; пробы асинхронны и кэшируются, краш драйвера возвращает причину; `kerframe-session::export` тестируется без `kerframe-cli`.
- [x] Видео и аудио сводятся в контейнер через `MediaEncoder`; форматы, `faststart`, capabilities, `range`, readback без промежуточного `Vec<u8>` и `WaitForSubmissionIndex` работают; forward-coalescing и `FramePtsIndex` покрыты VFR-тестами.

## Фаза 3: GUI-редактор (`iced`, завершена кроме проверки бюджета кадра)

- [x] **3.1.** `kerframe-ui/src/theme/` (`ThemeTokens`, встроенные темы, `iced_adapter`), `style/`, шрифты `Geist`/`Geist Mono`, `settings.json`, `lock_viewport_neutral`, `CAMetalLayer.colorspace = sRGB` на macOS — `DESIGN_SYSTEM.md` 1, 3, `ARCHITECTURE.md` 5.4.
- [x] **3.2.** Плеер на `iced_wgpu`/`DeviceFactory`: единое устройство UI+превью, `PreviewRenderer` с 4-слотовым GPU-кольцом, lease/completion-контракт, `BackgroundPacer`, Dynamic Scrub Downscale, `DeviceLost` с recovery и перезапуском окна — `MEDIA_AND_RENDER.md` 2.1, `ARCHITECTURE.md` 5.1.
- [x] **3.3.** Двухслойный `Canvas` таймлайна, GPU-`PeaksPrimitive`/`FilmstripPrimitive`, `ThumbnailAtlas` 2048×2048 с тайлами 160×90, `.tpack`, zero-message `RedrawRequested`, локальная обработка `CursorMoved` до `RedrawRequested`, зум, скраббинг, snapping, Razor/Split, темы — `DESIGN_SYSTEM.md` 2.2, `MEDIA_AND_RENDER.md` 5.5.
- [x] **3.3b.** Эргономика таймлайна: Track Headers, Track Lock/Hide, Edge Trim, Work Area In/Out и Loop, Copy/Paste/Cut, `Alt+Drag`/`DuplicateClips`, `D`/`A`, линия громкости, бейджи, вертикальный стерео-метр — `CORE_SCHEMA.md` 3.4–3.5, `DESIGN_SYSTEM.md` 2.1.
- [x] **3.4.** Мультивыделение, Copy/Paste Attributes, угловые ручки фейдов, Ripple Delete Gap, transient preview и коалесценция Undo — `DESIGN_SYSTEM.md` 2.1, `CORE_SCHEMA.md` 4.1–4.3.
- [x] **3.4b.** Оболочка проекта: Top Menu/Project Bar, Welcome, `Unsaved`-гвард, `rfd`, OS drag-and-drop, `Match First Clip`, сплиттеры и `ui_layout.json`, Bins, `Relink Missing Media`, `Export Still Frame` — `DESIGN_SYSTEM.md` 2.1.
- [x] **3.4c.** Левая панель `Explorer | Media | History`, Source Preview и `Source | Program`, `InsertClip`/`OverwriteClip`, Hover-Scrubbing — `DESIGN_SYSTEM.md` 2.1.
- [x] **3.5.** Ripple Edit/Delete, Linked A/V, J/L-cut; команды в модели — `CORE_SCHEMA.md` 3.5, 4.1.
- [x] **3.6.** Маркеры таймлайна и J/K/L shuttle `2×/4×/8×` — `CORE_SCHEMA.md` 3.4, `MEDIA_AND_RENDER.md` 3.
- [x] **3.7.** On-canvas gizmos, `Contain | Cover`, `Safe Zones`, `Bypass All FX` — `DESIGN_SYSTEM.md` 2.1, `ARCHITECTURE.md` 5.3.
- [x] **3.8.** Авто-раскладка многодорожечных записей на связанные аудиодорожки через `AudioParams.stream_index`.
- [x] **3.9.** Асинхронный декод слоёв превью через `MediaScheduler`, `FrameCache`, Cut Lookahead, latest-wins, адаптивный seek, `PacketRing`, HW-лимиты и CPU-spillover — `MEDIA_AND_RENDER.md` 1.1, 2.1.
- [x] **3.10.** Инспектор, окно `Settings`, HUD, телеметрия, Command Palette, раскладки `PremiereResolve`/`Vegas`, панель экспорта — `DESIGN_SYSTEM.md` 2.1, 4, `CORE_SCHEMA.md` 3.7.2, `MEDIA_AND_RENDER.md` 4.
- [x] **3.10a–d.** Модальное окно `Settings` (11 вкладок), Command Palette, инспектор с drag-to-scrub, `TelemetryStore`/`TelemetrySnapshot`, `Telemetry Drawer` и `Background Jobs Popover`.
- [x] **3.11.** Связь GUI с `ExportService`: `StartExport`/`CancelExport`, канал `ExportStatus`, расширенный `ExportConfig`, проверка capabilities, пресеты.
- [x] **3.12.** Auto-save и crash recovery: атомарный дамп, журнал транзакций, `Recover`/`Discard` — `CORE_SCHEMA.md` 5, `DESIGN_SYSTEM.md` 4.

### Live MCP (5.1–5.3)

- [x] **5.1.** `rmcp`-мост в фоне GUI-процесса: `McpHost`, каналы управляющего контура, Unix Socket/Named Pipe или loopback TCP с per-session Bearer-токеном и проверкой `Origin`/`Host`, статус в HUD — `MCP_SPEC.md` 1.
- [x] **5.2.** Базовые инструменты Live MCP: состояние, правки, импорт, аудио, экспорт, рендер кадров и контакт-листов — `MCP_SPEC.md` 2.
- [x] **5.3.** Визуальная индикация правок агента: `agent_highlight`, метки `[UI]`/`[MCP]`, статус MCP в HUD — `DESIGN_SYSTEM.md` 1.

#### DoD Live MCP

- [x] Внешний MCP-клиент управляет открытым редактором без рассинхрона UI; транспорт использует Unix Socket/Named Pipe или loopback TCP только с per-session Bearer-токеном и проверкой `Origin`/`Host`.
- [x] Любое действие агента откатывается одним `Ctrl+Z` или `undo`; невалидная транзакция не меняет проект; `BusyInteractiveEdit` защищает активный drag; `cancel_export`/`undo` возвращают структурированные ошибки на неизвестный `job_id`/пустой `Undo`.
- [x] `render_frame`/`render_frames_batch`/`render_contact_sheet` совпадают с превью/экспортом; лимиты `render_*` соблюдаются и покрыты тестами; `kerframe-mcp` зависит только от `kerframe-core` (+ `McpHost`).

### DoD

- [x] Полный сценарий в GUI: импорт, мультивыделение, Copy/Paste Attributes, фейды, Track Lock/Hide, Ripple Delete Gap, ripple/linked/J-L-cut, gizmos, Fill/Cover, маркеры, J/K/L, LUFS-метр, экспорт через `ExportService` с расширенным `ExportConfig`, `hardware` в `settings.json`.
- [x] Оболочка и панели v1.0: Project Bar, Welcome, `Unsaved`-гвард, `rfd`, drag-and-drop, `Match First Clip`, сплиттеры и `ui_layout.json`, вкладки `Explorer | Media | History`, `Source | Program`, Track Headers, Edge Trim, Work Area/Loop, clipboard и `OverwriteClip`, `Alt+Drag`, `D`, `A`, линия громкости, бейджи, стерео-метр, контекстные меню, `Export Still Frame`, Safe Zones, `Bypass All FX`, `Relink Missing Media`, `Settings` (11 вкладок), `Telemetry Drawer`/`Background Jobs Popover`.
- [x] Скраббинг и склейки 4K H.265/AV1 проходят без ошибок декода; `App::update` не получает `Tick`; клипы отсекаются `partition_point`; вейвформы `.peaks` и `ThumbnailAtlas` рисуются GPU-примитивами; единое устройство UI+превью через `DeviceFactory`; слоты GPU-кольца возвращаются по completion-хуку; `DeviceLost` перезапускает окно с recovery-дампом; sRGB `CAMetalLayer` на macOS; `PresentMode::Fifo` и 0 FPS в простое; `CursorMoved` коалесцируется до `RedrawRequested` с коммитом одной транзакцией на `MouseUp`; текстовые счётчики HUD обновляются 2–4 раза в секунду.
- [ ] Бюджет кадра `Preview + UI` проверяется относительно `refresh_hz` (`1_000_000 / refresh_hz`, `Preview 1/2` + Dynamic Scrub Downscale) через `kerframe bench`.
- [x] `lock_viewport_neutral` соблюдается, смена темы сбрасывает кэш `Canvas`, высота дорожек не попадает в `Undo/Redo`, auto-save восстанавливает проект.
- [x] Раскладки клавиш (`PremiereResolve`/`Vegas` + `keymap_overrides`) переключаются; визуальных хардкодов вне `ThemeTokens` нет.

## Фаза 4: Эффекты, цвет и оптимизация рендера

- [ ] **4.0.** Минимальный `RenderDag` и `Transient Texture Pool`: `SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment` в `Composite(BaseVideoStack, OverlayStack)`, `FramePtsIndex` до декодера, occlusion culling, `Vec<RenderPassOp>`, bucket 64/128 px, `logical_dims`/`active_extent`/`scissor_rect`/`uv_clamp_min`/`uv_clamp_max`, `crop_origin`, `AVCHROMA_LOC`; golden-frame эквивалентность raster/fast path и правило дробных FPS — `MEDIA_AND_RENDER.md` 2.2, `CORE_SCHEMA.md` 2.2.
- [ ] **4.1.** Вертикальный срез zero-copy на macOS и GPU-инфраструктура: `VideoToolbox → IOSurface → Metal`, `CVMetalTextureCacheFlush`, Tier 1/2 на изолированном `GpuContext`, минимальные RAII-лизы HW-сессий, direct YUV sampling, `StagingUploadPool`, `kerframe bench` (`--synthetic`/`--input --pipelined`), `ExternalSurface` и HAL interop — `MEDIA_AND_RENDER.md` 1.1, 2.1–2.4, `ARCHITECTURE.md` 5.1/5.8.
- [ ] **4.2.** 1-слойный YUV→YUV fast path: passthrough GPU-копия и ветка `Color Grade/LUT` на WGSL, автоматическая применимость, fallback на растровый пайплайн, golden-frame и bench — `MEDIA_AND_RENDER.md` 2.1–2.2.
- [ ] **4.3.** Редактор кейфреймов (кривые easing) для трансформаций, громкости и эффектов/аудио, локальный drag без `Message` на движение мыши, SDF AA — `CORE_SCHEMA.md` 3.6, `DESIGN_SYSTEM.md` 2.2.
- [ ] **4.4.** Post-FX и общие модули WGSL: `.cube` LUT, Pre-Transform FX (`ChromaKey`, `ColorGrade`), Post-Transform Spatial FX (`DualKawaseBlur`, `DropShadow`), маски слоя/эффекта, скругления/рамки — `MEDIA_AND_RENDER.md` 2.2, `CORE_SCHEMA.md` 3.5.
- [ ] **4.4b.** Effects & Generators Browser, 3-way Color Wheels, базовые эффекты и аудио v1.0: вкладка `Effects`, стек эффектов, `Lift/Gamma/Gain`, `Transform.flip_x/flip_y`, `ClipContent::Generator`, spatial FX `Sharpen`/`Vignette`/`Mosaic`, `AudioEffect::Eq`, `DetachAudio`, `Normalize Clip Peak`, `AudioParams.enabled`, `EffectPreset` — `DESIGN_SYSTEM.md` 2.1, `CORE_SCHEMA.md` 3.5/3.7.3/3.8, `MEDIA_AND_RENDER.md` 2.2/3.
- [ ] **4.5.** HDR→SDR tone mapping (Reinhard/BT.2390/ACES), `BT.2020`/`Display P3` → `BT.709`, политика NCLC-тегов, безопасная sRGB OETF, golden-frame тесты PQ/HLG — `MEDIA_AND_RENDER.md` 2.2, `ARCHITECTURE.md` 5.4.
- [ ] **4.6.** GPU-скопы `RGB Histogram`/`Waveform` (compute по `work_texture`) — `MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.1.
- [ ] **4.7.** Маски `Rect`/`Ellipse` с `Feather`/`Invert`, комбинирование с эффектами, оверлей в плеере — `CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.8.** Переходы `Cross-dissolve`/`Dip to Black`/`Slide/Wipe`, валидация хэндлов, `overlap_before_start + overlap_after_end <= clip.duration`, каскад `ProjectEngine`, аудио-кроссфейд — `CORE_SCHEMA.md` 3.4.
- [ ] **4.9.** Adjustment Layers: `ClipContent::Adjustment` применяет эффекты/цветокоррекцию к нижележащим дорожкам, команды и Undo; рендер compound-клипов — v1.1.
- [ ] **4.10.** `TimeRemap` в объёме `Constant { speed, reverse } | FreezeFrame { source_time_us }` и pitch-preserved stretch (`Constant` 0.125–8× без reverse) — `MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.5.
- [ ] **4.11.** Импорт `.srt`/`.ass`/JSON и рендер субтитров/текста: `cosmic-text` + `tiny-skia`, tight bounding box, `raster_scale`, `active_word`, шрифты титров — `CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.12.** Фоновые All-Intra прокси по `auto_proxy_policy` и Fast Lossless remux через `rsmpeg` с прогрессом/отменой, привязкой к `AssetId`/fingerprint — `MEDIA_AND_RENDER.md` 1.4.
- [ ] **4.13.** Встроенные и пользовательские JSON-темы, переключение без перезапуска, `lock_viewport_neutral` — `DESIGN_SYSTEM.md` 3.
- [ ] **4.14.** Transform Motion Blur: `shutter_angle_deg`, субкадры `clamp(ceil(shutter_angle_deg / 22.5), 2, 16)`, накопление `Rgba16Float`, один декод исходника — `CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2.
- [ ] **4.15.** Фильтрация скейла по `quality_tier`, `scale_ratio` и `resample_quality`: Lanczos3 при `scale_ratio <= 2.5`, mip-цепочка выше порога, Catmull-Rom upscale, golden-frame тесты — `MEDIA_AND_RENDER.md` 2.2.

### DoD

- [ ] Проект с эффектами, масками, переходами, adjustment-слоями, `TimeRemap` (`Constant`/`FreezeFrame`), pitch-preserved stretch, импортированными вставками и субтитрами собирается и редактируется через All-Intra прокси; Fast Lossless remux проходит тест `AV_EF_EXPLODE`/DTS/граничных кадров; Compound Clips, `SpeedCurve` и Smart Cut — v1.1 (4.16–4.18).
- [ ] Effects/Color/Audio v1.0 (4.4b): Effects-браузер и стек, 3-way Color Wheels, `Transform.flip_x/flip_y`, `Generator`, `Sharpen`/`Vignette`/`Mosaic`, `AudioEffect::Eq`, `DetachAudio`, `EffectPreset`, `Normalize Clip Peak` детерминированы и покрыты golden-frame/аудио-тестами.
- [ ] HDR PQ/HLG и Display P3→BT.709 тонмапятся без пересвета; NCLC-теги выхода совпадают с превью по тону; LUT/цветокор и GPU-скопы детерминированы; VFR/PTS и дробные FPS зелёные.
- [ ] Вертикальный срез zero-copy подтверждает HAL-контракт; direct YUV sampling и 1-слойный YUV→YUV fast path дают измеримое снижение трафика VRAM без изменения результата; `kerframe bench` фиксирует p50/p95/p99; логические размеры/`uv_clamp_min`/`uv_clamp_max`/`AVCHROMA_LOC` подтверждены golden-frame тестами.
- [ ] Темы переключаются без перезапуска, битые темы отклоняются; ограничение `Rgba16Float` до `65000.0` защищает HDR PQ + `Exposure +10` от `Inf/NaN`; golden-frame тесты покрывают новые проходы/форматы/эквивалентность.
- [ ] `RenderDag` разрешает `FramePtsIndex` до декодера, компилируется в `RenderPassOp` с интервалами жизни; `Transient Texture Pool` переиспользует буферы при анимированном AABB и соблюдает `logical_dims`/`uv_clamp_min`/`uv_clamp_max`; `PipelineCache` сокращает холодный старт после перезапуска.
- [ ] Tight-bbox текст/субтитры не создают полнокадровых 4K-текстур; Motion Blur детерминирован и не декодирует исходник повторно; при `scale_ratio <= 2.5` mipgen не запускается; 1-слойный fast path и raster эквивалентны; после 2-pass Lanczos3 alpha ограничивается в `[0, 1]`, RGB `>= 0` до premultiplied blending.

## Фаза 5: Расширенный Live MCP (5.4–5.5)

- [ ] **5.4.** Расширить MCP-схему под все типизированные команды/свойства `CORE_SCHEMA.md` (маркеры, ripple/связи, `RippleDeleteGap`, Copy/Paste Attributes, переходы, маски, speed ramp/reverse/freeze, pitch-preserved stretch, аудио-цепочка/ducking, adjustment/compound, `range` In/Out, команды v1.0, 5-полосный `Eq`, `Sharpen`/`Vignette`/`Mosaic`, `ClipContent::Generator`), добавить `list_effects`, `export_still_frame`, `set_work_area`, `get_telemetry`; мутирующие инструменты проверяют активный `PreviewOverride` и возвращают `BusyInteractiveEdit { revision }`, `set_work_area` соблюдает `expected_revision` — `MCP_SPEC.md` 2.
- [ ] **5.5.** Приёмочный сценарий `MCP_SPEC.md` 4: `list_effects` → импорт → `detect_silences` → `set_work_area`/`apply_edits` → `render_frames_batch`/`render_contact_sheet` → `export_still_frame` → ручная правка → `get_telemetry` → `Ctrl+Z`/`undo` → экспорт с In/Out и `cancel_export`.

### DoD

- [ ] Внешний MCP-клиент управляет открытым редактором без рассинхрона UI; базовый контур 5.1–5.3 и расширенная схема 5.4 работают на одном `McpHost`.
- [ ] Любое действие агента откатывается одним `Ctrl+Z` или `undo`; невалидная транзакция не меняет проект; `BusyInteractiveEdit` защищает активный drag; `render_frame`/`render_frames_batch`/`render_contact_sheet` совпадают с превью/экспортом.
- [ ] Все инструменты возвращают структурированные ошибки и не блокируют UI/audio; `kerframe-mcp` зависит только от `kerframe-core` (+ `McpHost`); лимиты `render_*` соблюдаются; `list_effects`, `export_still_frame`, `set_work_area`, `get_telemetry` покрыты тестами и совпадают с контрактами `MEDIA_AND_RENDER.md`/`CORE_SCHEMA.md`.

## Фаза 6: Zero-Copy, headless MCP и базовая иерархия кэшей (v1.0)

- [ ] **6.1.** Headless-режим `kerframe-cli` для MCP без GUI: собственный `ProjectEngine` + `McpHost`, те же инструменты и `Transaction` — `MCP_SPEC.md` 1.
- [ ] **6.2.** Token overrides из `settings.json` и hot-reload пользовательских тем (`notify`): пользовательские UI/mono-шрифты, базовые размеры и `ui_scale`, кэширование путей выбранного семейства, фоновый скан системных шрифтов после первого кадра, опциональный `load_font_file` в `vendor/iced_graphics` и явный glyph fallback — `DESIGN_SYSTEM.md` 1/3, `MEDIA_AND_RENDER.md` 2.1.
- [ ] **6.3.** Zero-copy вход на всех платформах: `FramePayload::Gpu(ExternalSurface)` через `wgpu::hal` interop на UI-`GpuContext`; владелец нативного ресурса удерживается до завершения GPU-работы, decode fence для UI-превью ожидается в фоновом потоке декодера; пути macOS/Windows/Linux и RAM-fallback с причиной — `MEDIA_AND_RENDER.md` 1.1/2.3.
- [ ] **6.4.** Zero-copy выход на всех платформах на изолированном `GpuContext`: Tier 1/Tier 2, `MediaEncoder` без readback/pipe, Windows только `wgpu DX12` (нативный `AV_PIX_FMT_D3D12`, один Shared NT Handle на финальное кольцо `NV12`/`P010` либо pinned staging), Linux `VkInstance`/timeline semaphores, macOS `realtime=0` и `MTLSharedEvent` — `MEDIA_AND_RENDER.md` 2.3.
- [ ] **6.5.** VRAM prefetch ring-buffer 8–16 кадров, slab-пул поверхностей, GOP-кэш в `preview_scale` через `copy_texture_to_texture` с возвратом `AVFrame`, обратный GOP-burst, `VramBudget` (DPB + телеметрия ОС раз в секунду, сжатие L1 при дефиците; на UMA единый пул 35–45% RAM), Cut-Point Cache; при старте экспорта брокер освобождает HW-сессии превью — `MEDIA_AND_RENDER.md` 2.3/5.1–5.2.
- [ ] **6.6.** Shader fusion в компиляторе `RenderDag`: объединение попиксельных эффектов (Grade+LUT+Chroma Key+маски) в один WGSL-проход через build-time склейку модулей и `override`-константы, только активные ветки; отдельные проходы для Kawase/тени — `MEDIA_AND_RENDER.md` 2.2.
- [ ] **6.7.** Базовая иерархия L1/L2/L3: бюджеты L1/L2 (проценты и диапазоны, UMA-пул), `ResourceBroker` с RAII-лизами `HwDecodeLease`/`HwEncodeLease`/`IoBudget`, `VramBudget`, закрытие HW-сессий превью при экспорте, L3 с раздельными квотами Audio Conform/Proxies/Thumbnails и фоновым прогревом с pacing — `MEDIA_AND_RENDER.md` 5.
- [ ] **6.8.** CI/CD: релизные сборки/бандлы Windows/Linux/macOS, прогон `kerframe-render` на DX12/Vulkan/Metal, актуальные `README.md` и документация тем, `THIRD_PARTY_LICENSES`.

### DoD (v1.0)

- [ ] Headless MCP работает без GUI на тех же контрактах, что Live MCP; token overrides/hot-reload соблюдают `lock_viewport_neutral`, битые пользовательские файлы отклоняются.
- [ ] На поддерживаемых GPU активен zero-copy: UI-превью на едином устройстве через `DeviceFactory`, экспорт на изолированном `GpuContext`, Windows только `wgpu DX12`; поверхности удерживаются до `WaitForSubmissionIndex`/`on_submitted_work_done`; нативные fences/барьеры, Tier 1/2 и RAM-fallback покрыты тестами; `ResourceBroker` координирует HW-сессии, `VramBudget`, `IoBudget` и закрывает сессии превью при старте экспорта; prefetch/GOP, Cut-Point Cache и 1-слойный fast path дают измеримый прирост на бенчмарках.
- [ ] L1/L2/L3 соблюдают бюджеты и квоты; на UMA L1+L2 — единый пул; фоновый прогрев с pacing не конкурирует с UI/playback/scrub/экспортом; `ExportConfig.use_render_cache = false` по умолчанию; квоты Audio Conform/Proxies/Thumbnails раздельные; Audio Conform переиспользуется между превью и экспортом.
- [ ] CI/CD собирает и тестирует все платформы (включая software-адаптеры DX12/Vulkan и Metal); релизный бандл — MIT + LGPL FFmpeg (shared, без `libx264`/`libx265`) с `THIRD_PARTY_LICENSES`; все гейты и golden-frame тесты зелёные.

## v1.1 / После v1.0

v1.1 включает функциональные задачи без bench-условия и performance-задачи, которые включаются после подтверждения `kerframe bench` на целевом железе (1080p/4K, p50/p95/p99 по стадиям), что соответствующая стадия — измеренное узкое место.

### Функциональные задачи

- [ ] **4.16.** Compound Clips: исполнение `ClipContent::Compound { compound_id }` — вложенные `Project.compounds` с DAG без циклов, глубиной ≤ 8 и запретом сокращения вложенного `Timeline` ниже `source_end` внешнего клипа; на `Video` рендер визуальных дорожек без звука, на `Audio` микширование аудиодорожек; раскрытие в `RenderDag` — `CORE_SCHEMA.md` 3.5.
- [ ] **4.17.** SpeedCurve: исполнение `TimeRemap::SpeedCurve { curve, reverse }` — кусочно-линейная скорость, строго возрастающие узлы, квадратичный интеграл и обратная функция через `sqrt`, `O(log K)`, вставка узла при `SplitClip`, правила `TrimClip` — `CORE_SCHEMA.md` 3.5, 4.1.
- [ ] **4.18.** Smart Cut: контракт и критерии приёмки — `MEDIA_AND_RENDER.md` §7.
- [ ] **4.19.** Advanced Color & FX: `RGB/Luma Curves`, `HSL Secondary`, `Film Grain / Noise`, `Glow / Bloom`, `Directional/Radial Blur`, `Outline/Stroke`, `Camera Shake`, анимированные шаблоны титров, `Split-Screen Before/After`; контракты эффектов, AABB padding, golden-frame эквивалентность и детерминизм фиксируются в профильных документах до реализации — `MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.2, `CORE_SCHEMA.md` 3.5/3.8.
- [ ] **4.20.** Расширенные инструменты монтажа: `Roll / Slip / Slide`, `Timeline Minimap`, `Audio Track Mixer`, `Export Queue`, `Consolidate / Collect`, `Workspace Presets`, цветные метки клипов, GUI-запуск `kerframe bench` — `DESIGN_SYSTEM.md` 2.1/4, `CORE_SCHEMA.md` 3.5/4.1, `MEDIA_AND_RENDER.md` 2.1/3.

### Performance-задачи (после подтверждения `kerframe bench`)

- [ ] **4.21.** Tile-based fused композитор — контракт и условие входа по `kerframe bench` в `MEDIA_AND_RENDER.md` §7.
- [ ] **6.9.** Parallel Segment Export — контракт и условие входа в `MEDIA_AND_RENDER.md` §7.
- [ ] **6.10.** L3 Render Cache и `IdleRenderCache` — контракт в `MEDIA_AND_RENDER.md` §7.
- [ ] **6.11.** Clean feed на второй монитор и открепляемые панели — исследование после v1.0.

### DoD (v1.1)

- [ ] Функциональные задачи 4.16–4.20 выполнены без bench-гейта и подтверждены тестами: Compound Clips раскрываются в `RenderDag`; `SpeedCurve` проходит интегралы/обратную функцию/`SplitClip`/`TrimClip`; Smart Cut проходит `AV_EF_EXPLODE`-тест и все fallback-условия; Advanced Color & FX и расширенные инструменты монтажа имеют зафиксированные контракты, golden-frame/UI/очередь-тесты и не ломают детерминизм/инварианты v1.0.
- [ ] Каждая performance-задача (4.21, 6.9, 6.10) включена только по цифрам `kerframe bench` на целевом железе (1080p/4K, p50/p95/p99 по стадиям); путь v1.0 (растеризация + 1-слойный fast path, мастеринг без Render Cache, All-Intra прокси) остаётся эталоном и не деградирует; golden-frame тесты подтверждают эквивалентность tile-fused и растрового пути.

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md)
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
