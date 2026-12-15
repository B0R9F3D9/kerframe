# Kerframe — Дорожная карта

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Живой чеклист: задача отмечается `[x]` только после фактической проверки и прохождения DoD; фаза закрывается, когда отмечены все её задачи и DoD. Профильные контракты — в [`ARCHITECTURE.md`](ARCHITECTURE.md), [`CORE_SCHEMA.md`](CORE_SCHEMA.md), [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), [`MCP_SPEC.md`](MCP_SPEC.md); в задачах ниже — только объём работ и ссылки.

**Текущий статус:** Фаза 1 завершена; выполняется мини-шаг 1.5, Фаза 2 не начата.

## Правила и гейты

- Фазы идут последовательно: 1 → 1.5 → 2 → 3 → 4 → 5 → 6.
- Обязательные гейты после каждой задачи:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- Тесты обязательны для каждой задачи: `kerframe-core` — транзакции/Undo/кейфреймы, `kerframe-render` — golden-frame/экспорт, `kerframe-media` — VFR/PTS/probe/декодер, `kerframe-audio` — offline PCM/DSP.

---

## Фаза 1: Фундамент и headless-рендер (завершена)

### Задачи

- [x] **1.1.** Cargo Workspace и сборка `rsmpeg` (FFmpeg 8.x, dynamic linking) под Windows/Linux/macOS; `scripts/setup-ffmpeg-win.ps1`; контракт — `ARCHITECTURE.md` 5.2.
- [x] **1.2.** `kerframe-core`: `Project`, `Timeline`, `Clip`, `Animated<T>`, `Transaction`, `Undo/Redo`, `.kerframe.json` и unit-тесты (`CORE_SCHEMA.md` 1–6).
- [x] **1.3.** `kerframe-media`: probe, `rsmpeg`-декодер (CPU + HW fallback), аудио-декод в `f32` PCM, LRU-кэш, фоновый `.peaks`.
- [x] **1.4.** `kerframe-render`: offscreen `wgpu`-композитор, WGSL-конвертация NV12→RGBA16F, Layer Uber-Shader (transform/crop/alpha), общие DTO в `kerframe-core`.
- [x] **1.5.** Видео-экспорт через pipe в `ffmpeg` CLI (без аудио) и 1-кадровый автодетект энкодеров с честным тестом `ffmpeg` без лицензионных банов.

### DoD

- [x] CLI `render`/`probe`/`encoders`: JSON-проект с 2 видеодорожками (альфа, кроп, трансформ) рендерит валидный MP4; тайминги стадий пишутся в диагностический журнал.
- [x] `render_frame(project, time_us)` детерминирован; golden-frame и core-тесты проходят; соблюдены единая версия `wgpu`, цветовой/альфа-пайплайн и чётные размеры вывода.

---

## Мини-шаг 1.5: Подготовка к Фазе 2

### Задачи

- [ ] **1.5.1.** Ввести контракт `VideoFrame { meta, payload: FramePayload }` с `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; `FrameProvider::frame -> Result<VideoFrame, MediaError>`; `ByteBufferPool` в `kerframe-media` для переиспользования `Vec<u8>` (`MEDIA_AND_RENDER.md` 1.1).
- [ ] **1.5.2.** Базовый CI-workflow (GitHub Actions): `cargo test -p kerframe-render` с валидацией на software-адаптерах `WARP` (Windows DX12), `llvmpipe` (Linux Vulkan) и Metal (macOS), включая алиас output-биндингов (`ARCHITECTURE.md` 5.7, `MEDIA_AND_RENDER.md` 2.4).
- [ ] **1.5.3.** Расширить `ExportConfig` (`CORE_SCHEMA.md` 3.7): `range` In/Out, аудиокодек/битрейт с дефолтами `AAC`/MP4 и `Opus`/MKV-WebM, целевой LUFS, `encoder_options: BTreeMap<String, String>` (параметры в `AVDictionary`), пресеты `ExportPreset` и калькулятор битрейта под целевой размер.
- [ ] **1.5.4.** Диагностика и устойчивость (`MEDIA_AND_RENDER.md` 4): `tracing-appender` с ротацией сессий (последние 10), стартовый баннер, panic hook с crash-файлом и немедленным recovery-дампом, обработчики `wgpu` `on_uncaptured_error`/`DeviceLost`, CLI `kerframe doctor` и сборка Diagnostic Bundle (`.zip` без медиафайлов и путей пользователя).
- [ ] **1.5.5.** CLI `kerframe bench`: синтетический прогон 1080p/4K по стадиям `decode`/`composite`/`output` с p50/p95/p99 и FPS; стадия `encode` подключается в 2.5 вместе с `MediaEncoder` (`ARCHITECTURE.md` 5.8).
- [ ] **1.5.6.** Output-конвейер (`MEDIA_AND_RENDER.md` 2.1–2.2): GPU entry points `RGBA8`/`NV12`/`P010LE`/`yuv420p10le`; для `yuv420p` (`libopenh264`) `NV12` раскладывается в U/V-плоскости `AVFrame` в `finish_with`; generic zero-alloc API `PendingReadback::finish_with(&[u8])` без промежуточного `Vec<u8>`; golden-frame тесты форматов.

### DoD

- [ ] `VideoFrame`/`FramePayload` — единый контракт без вложенных `Arc`; `ByteBufferPool` исключает аллокации плоскостей в горячем цикле.
- [ ] CI на software-адаптерах DX12/Vulkan и Metal зелёный, алиас подтверждён на трёх бэкендах.
- [ ] `ExportConfig` содержит `range`, аудиокодек/битрейт, LUFS, `encoder_options`, пресеты; unit-тесты проходят.
- [ ] Логи/баннер/`kerframe doctor`/crash-recovery работают; `kerframe bench` выдаёт p50/p95/p99.
- [ ] Форматы вывода и `PendingReadback::finish_with` подтверждены тестами.

---

## Фаза 2: Аудио-движок, `rsmpeg`-экспорт и VFR

### Задачи

- [ ] **2.1.** Ядро `kerframe-audio` (`MEDIA_AND_RENDER.md` 3): приём `f32` PCM без FFI, `rubato`/varispeed, `f32`-микшер, `cpal` playback с lock-free `rtrb` и мастер-клоком `playhead_us`, выходной ресемплер `project_rate → device_rate`, обработка ошибок `cpal` callback через флаг в управляющий поток и переоткрытие `cpal::Stream` с backoff при ошибке/смене/отключении устройства. В `kerframe-media` — персистентная `AudioStreamSession` на активный аудиоклип (один `AVFormatContext`/`AVCodecContext`/`SwrContext`, кольцевой PCM-буфер 0.5–1.0 с, seek только при перемотке/склейке). В `AudioParams` — `channel_mode: Stereo | MonoMix | LeftOnly | RightOnly` (`CORE_SCHEMA.md` 3.5).
- [ ] **2.2.** Micro-fades и аудио-переходы: автоматические fade-in/out 5–20 мс на склейках, fade-параметры клипа, `Audio Crossfade` (`MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.8).
- [ ] **2.3.** DSP-цепочка: 3-полосный EQ, компрессор, noise gate, peak limiter, volume envelopes, ducking; LUFS-контракт — живой LUFS-метр (Momentary/Short-term/Integrated), Master Gain и True Peak Limiter в превью; опциональная 2-pass нормализация к целевому LUFS (`-14` по умолчанию) в offline-экспорте (`MEDIA_AND_RENDER.md` 3).
- [ ] **2.4.** `rsmpeg`-only медиа-слой (`MEDIA_AND_RENDER.md` 1.2): probe через `avformat_open_input`/`avformat_find_stream_info`; автодетект энкодеров/декодеров через self-spawn `kerframe --internal-probe-encoders`/`--internal-probe-decoders` с записью кода краша драйвера; FFI-валидация (размеры ≤ 16384×16384, `linesize`/указатели, `AV_EF_EXPLODE`, без общего `AVCodecContext`); релизный путь без `ffmpeg`/`ffprobe` CLI.
- [ ] **2.5.** Прямой `MediaEncoder` (`AVCodecContext` + `AVFormatContext`, `AVDictionary`/`encoder_options`, форматы `NV12`/`P010LE` и `yuv420p`/`yuv420p10le`) и развязанный 3-стадийный экспорт: владелец цикла — `kerframe-render::export` (`Decode`-потоки → bounded channel → `GPU Composite` → `Encode + Mux`), `AudioSampleSource`-адаптер создаёт `ExportService`; подключить `PendingReadback::finish_with` к переиспользуемому пулу `AVFrame` (`av_frame_make_writable`, копирование строк с учётом `linesize`) без промежуточного `Vec<u8>`; поддержать `include_audio`, LUFS, аудиокодек/битрейт, `range`, телеметрию стадий `Decode`/`Composite`/`Encode`/`AudioMix` (`MEDIA_AND_RENDER.md` 2.1, `ARCHITECTURE.md` 4.4/5.5).
- [ ] **2.6.** VFR PTS-маппинг: индекс `PTS → кадр`, выбор кадра/позиция по реальным `pts_us`, синхронизация длительностей/смещений и прокси, предупреждение при импорте, тесты отсутствия A/V-дрейфа на длинных VFR-фикстурах (`MEDIA_AND_RENDER.md` 1.1).

### DoD

- [ ] Аудио принимает PCM без FFI, поддерживает ресемплинг/varispeed, каналы `Stereo/MonoMix/LeftOnly/RightOnly`, `cpal` playback с `rtrb`, выходным ресемплером и reconnect без краша; `AudioStreamSession` читает потоково.
- [ ] DSP-цепочка и ducking детерминированы в превью/offline; на склейках нет щелчков; живой LUFS-метр и 2-pass нормализация работают по контракту.
- [ ] Probe, автодетект и экспорт работают без `ffmpeg`/`ffprobe` CLI; краш драйвера при пробе возвращает причину и не роняет редактор; `kerframe-render::export` тестируется без `kerframe-cli`.
- [ ] Видео+аудио сводятся в один контейнер через `MediaEncoder`; `NV12`/`P010LE`/`yuv420p`/`yuv420p10le`, `range`/аудиокодек и readback в пул `AVFrame` без `Vec<u8>` работают; VFR-тесты без дрейфа проходят.

---

## Фаза 3: Быстрый GUI-редактор (`iced`)

### Задачи

- [ ] **3.1.** `kerframe-ui/src/theme/` (`ThemeTokens`, `Shadcn Zinc`, `iced_adapter`), `style/`, шрифты `Geist`/`Geist Mono` + fallback, `settings.json` (`lock_viewport_neutral`, тема) (`DESIGN_SYSTEM.md` 1, 3).
- [ ] **3.2.** Плеер на `iced_wgpu` custom shader (zero-copy), переключатель превью `Full | 1/2 | 1/4 | 1/8`, прокси/уменьшенный кадр при отсутствии zero-copy; один `FrameKey` не перезаливается повторно (например, 30 FPS на 120 Гц), `LayerFrameCache` не сбрасывается при движении мыши/UI-действиях (`DESIGN_SYSTEM.md` 2.2).
- [ ] **3.3.** Двухслойный `Canvas` таймлайна (`DESIGN_SYSTEM.md` 2.2): статичный кэш-слой (клипы/волны/линейка) + лёгкий оверлей playhead; `playhead_us` и VU-метры читаются атомарно без пересборки дерева `App::update` на 60–120 Гц; зум, скраббинг, drag-and-drop, Razor/Split, waveform, snapping, темы.
- [ ] **3.4.** Эргономика таймлайна (`CORE_SCHEMA.md` 3.4–3.5, 3.8, 4.2): мультивыделение (marquee/box select, `Shift`/`Ctrl`-клик) с групповыми операциями одной транзакцией; Copy/Paste Attributes; угловые ручки фейдов (`video_fade_*`/`AudioParams.fade_*` без изменения `opacity`-кейфреймов); Track Lock/Hide; ресайз высоты дорожек как UI-состояние сессии; Ripple Delete Gap; transient preview/коалесценция на `MouseUp`.
- [ ] **3.5.** Ripple Edit/Ripple Delete, Linked A/V, J/L-cut; команды и связи в модели (`CORE_SCHEMA.md` 3.8, 4.1).
- [ ] **3.6.** Маркеры таймлайна (время/имя/цвет, линейка, переход) и J/K/L shuttle `2×/4×/8×`; маркеры доступны MCP.
- [ ] **3.7.** On-canvas gizmos (перемещение/масштаб/поворот/кроп мышью) и режим посадки `Contain | Cover` («Заполнить кадр») (`ARCHITECTURE.md` 5.3, `CORE_SCHEMA.md` 2.3).
- [ ] **3.8.** Авто-раскладка многодорожечных OBS-записей (MKV/MP4 с 3–4 аудиопотоками) на связанные аудиодорожки через `AudioParams.stream_index` одной транзакцией (`CORE_SCHEMA.md` 3.8).
- [ ] **3.9.** Async Decode Scheduler: параллельный декод по активным видимым клипам, Cut Lookahead (0.5–1.5 с / 4–8 кадров), latest-wins скраббинг (`AVDISCARD_NONKEY` при быстром драге), лимиты потоков декодера (`thread_count = 1` HW, `2–4` CPU) (`MEDIA_AND_RENDER.md` 1.1).
- [ ] **3.10.** Инспектор (drag-to-scrub, аудио-блок с живым LUFS-метром/Master Gain/True Peak Limiter, channel mode, stretch mode, ducking; в перспективе Color Grade/LUT, tone mapping, GPU-скопы, Speed Ramp), горячие клавиши, раскладки `Premiere/Resolve` и `Vegas` в `settings.json`, Command Palette, панель экспорта (пресеты, In/Out, аудиокодек, `encoder_options`, LUFS, диагностический bundle), HUD-телеметрия (`DESIGN_SYSTEM.md` 2, 4).
- [ ] **3.11.** Связь GUI с экспортом: handle `StartExport(ExportConfig)`/`CancelExport` и канал `ExportStatus`; UI использует `ExportService` и адаптер `AudioSampleSource` над `kerframe-audio`; пресеты/калькулятор размера подключены к окну экспорта (`ARCHITECTURE.md` 4.4, `DESIGN_SYSTEM.md` 4).
- [ ] **3.12.** Auto-save и crash recovery: атомарный дамп `.kerframe.json`/журнала транзакций, восстановление с выбором `Recover`/`Discard`, повреждённый recovery-файл не ломает запуск (`DESIGN_SYSTEM.md` 4, `CORE_SCHEMA.md` 5).

### DoD

- [ ] Полный сценарий в GUI: импорт (включая многодорожечный OBS), мультивыделение, Copy/Paste Attributes, угловые фейды, Track Lock/Hide/высота, Ripple Delete Gap, ripple/linked/J-L-cut, on-canvas gizmos, Fill/Cover, маркеры, J/K/L, живой LUFS-метр, экспорт через `ExportService` с In/Out/пресетами/аудиокодеком/`encoder_options`.
- [ ] Скраббинг и склейки 4K H.265/AV1 плавные благодаря Async Decode Scheduler/Cut Lookahead/latest-wins; двухслойный `Canvas` и атомарный playhead не пересобирают UI на каждый кадр; `FrameKey` не перезаливается.
- [ ] `lock_viewport_neutral` соблюдается, смена темы сбрасывает кэш `Canvas`, `TrackHeight` не попадает в `Undo/Redo`, auto-save восстанавливает проект.
- [ ] Пресеты раскладок переключаются; визуальных хардкодов вне `ThemeTokens` нет.

---

## Фаза 4: Монтаж Pro и оптимизация трафика VRAM

### Задачи

- [ ] **4.1.** Трафик VRAM (`MEDIA_AND_RENDER.md` 1.1, 2.1–2.2): кэш исходных плоскостей `NV12`/`P010` в VRAM с адаптивным бюджетом 15–20% доступной VRAM, direct YUV sampling в `layer.wgsl` без `Input Convert Pass` для слоёв без сильного downscale, golden-frame и 4K-бенчмарки.
- [ ] **4.2.** Базовый single-pass fast path: для одного непрозрачного слоя без трансформа/кропа/пространственных эффектов — `YUV input → YUV output` (passthrough/color-space/dither) одним compute-шейдером в обход `work_texture`; автоматическая проверка применимости, fallback на стандартный пайплайн, golden-frame эквивалентность и диагностика (`MEDIA_AND_RENDER.md` 2.1–2.2).
- [ ] **4.3.** Редактор кейфреймов (кривые easing) для трансформаций, громкости и параметров эффектов/аудио-цепочки (`CORE_SCHEMA.md` 3.6).
- [ ] **4.4.** WESL-компоновка и Post-FX: общие модули, `Dual Kawase Blur`, `Drop Shadow`, `Color Grade + 3D LUT` (Exposure/Contrast/Saturation/White Balance/Lift-Gamma-Gain, валидация `.cube`), `Chroma Key`, скругления/рамки; ветка single-pass `YUV → Color Grade/LUT → YUV` на WESL (`MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.5.** HDR→SDR tone mapping (Reinhard/BT.2390/ACES с экспозицией/white point), корректные выходные метаданные, golden-frame тесты PQ/HLG (`MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.6.** GPU-скопы `RGB Histogram`/`Waveform` (compute по `work_texture`, живой оверлей) (`MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.1).
- [ ] **4.7.** Маски `Rect`/`Ellipse` с `Feather`/`Invert`, комбинирование с blur/color/chroma-key, оверлей в плеере (`CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.8.** Переходы `Cross-dissolve`/`Dip to Black`/`Slide/Wipe` с хэндлами и синхронным аудио-кроссфейдом (`CORE_SCHEMA.md` 3.8).
- [ ] **4.9.** Adjustment Layers и Compound Clips с обычными командами/Undo (`CORE_SCHEMA.md` 3.8).
- [ ] **4.10.** Speed Ramp, Reverse, Freeze Frame и pitch-preserved time stretch (`PitchPreserved` через `signalsmith-stretch`/WSOLA, синхронность с видео, детерминизм) (`MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.8).
- [ ] **4.11.** Импорт `.srt`/`.ass`/JSON в обычные текстовые клипы и стилизованный рендер субтитров/текста (`CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.12.** Фоновые All-Intra прокси и Fast Lossless remux через `rsmpeg` (без `ffmpeg` CLI) с прогрессом/отменой, привязкой к `AssetId`/fingerprint и сохранением VFR-тайминга (`MEDIA_AND_RENDER.md` 1.4).
- [ ] **4.13.** Встроенные темы, загрузка пользовательских JSON-тем, переключение без перезапуска, `lock_viewport_neutral` (`DESIGN_SYSTEM.md` 3).

### DoD

- [ ] Проект с эффектами, масками, переходами, adjustment/compound, speed ramp/reverse/freeze, pitch-preserved stretch, Blender-вставками и субтитрами собирается и редактируется через All-Intra прокси.
- [ ] HDR PQ/HLG тонмапится без пересвета; LUT/цветокор и GPU-скопы детерминированы; VFR/PTS-регрессии зелёные.
- [ ] Direct YUV sampling и single-pass дают измеримое снижение трафика VRAM на 4K без изменения результата; адаптивный кэш работает на картах 4–16 ГБ; `kerframe bench` фиксирует p50/p95/p99.
- [ ] Темы переключаются без перезапуска, битые темы не роняют приложение; golden-frame тесты покрывают новые проходы/форматы/эквивалентность.

---

## Фаза 5: Live MCP

### Задачи

- [ ] **5.1.** Поднять `rmcp`-мост из `kerframe-cli` в фоне GUI-процесса: `McpHost`, каналы управляющего контура, порт `:9420` в HUD, без зависимости `kerframe-ui → kerframe-mcp` (`MCP_SPEC.md` 1).
- [ ] **5.2.** Реализовать инструменты `MCP_SPEC.md` 2 через `McpHost` → `ProjectEngine::apply(Transaction)`/`Compositor`/`ExportService`.
- [ ] **5.3.** Визуальная индикация правок агента: `agent_highlight`, метки `[UI]`/`[MCP]`, статус MCP в HUD (`DESIGN_SYSTEM.md` 1).
- [ ] **5.4.** Расширить MCP-схему под все типизированные команды/свойства `CORE_SCHEMA.md` (маркеры, ripple/связи, `RippleDeleteGap`, Copy/Paste Attributes, переходы, маски, speed ramp/reverse/freeze, pitch-preserved stretch, аудио-цепочка/ducking, adjustment/compound, `range` In/Out) без строковых путей.
- [ ] **5.5.** Приёмочный сценарий `MCP_SPEC.md` 4: импорт → peaks → ripple/маркеры/субтитры/эффекты/звук → `render_frame` → ручная правка → `Ctrl+Z` → экспорт с In/Out.

### DoD

- [ ] Внешний MCP-клиент (Claude Code / Cursor) управляет открытым редактором без рассинхрона UI.
- [ ] Любое действие агента откатывается одним `Ctrl+Z`; невалидная транзакция не меняет проект; `render_frame` совпадает с превью/экспортом.
- [ ] Все инструменты возвращают структурированные ошибки и не блокируют UI/audio; `kerframe-mcp` зависит только от `kerframe-core` (+ `McpHost`).

---

## Фаза 6: Zero-Copy, Render Cache и headless MCP (v1.0)

### Задачи

- [ ] **6.1.** Headless-режим `kerframe-cli` для MCP без GUI: собственный управляющий контур `ProjectEngine` + `McpHost`, те же инструменты/`Transaction` (`MCP_SPEC.md` 1).
- [ ] **6.2.** Token overrides из `settings.json` и hot-reload пользовательских тем (`notify`) (`DESIGN_SYSTEM.md` 3).
- [ ] **6.3.** Zero-copy вход (`MEDIA_AND_RENDER.md` 2.3): `FramePayload::Gpu(ExternalSurface)` через `wgpu::hal` interop; внутренности `GpuContext::new_offscreen()` заменяются на `wgpu::hal`-инициализацию (`create_device_from_hal`, внешняя память/DX12 heap flags) в одном месте. Нативные пути: macOS `VideoToolbox → CVPixelBuffer → IOSurface → MTLTexture`; Windows `D3D12VA → DX12`; Linux `Vulkan Video → Vulkan` (NVIDIA) → `CUDA` → `VAAPI` (AMD/Intel); RAM-fallback с причиной в логе (`ARCHITECTURE.md` 5.1, `MEDIA_AND_RENDER.md` 1.1).
- [ ] **6.4.** Zero-copy выход: расширить `MediaEncoder` приёмом GPU-текстур (`Rgba16Float`/`NV12`/`P010LE`) напрямую в `NVENC`/`VideoToolbox`/`AMF`/`QSV`/`VAAPI` через нативные поверхности/`CVPixelBuffer` без readback/pipe; RAM-путь остаётся эталоном (`MEDIA_AND_RENDER.md` 2.3).
- [ ] **6.5.** VRAM prefetch ring-buffer (8–16 кадров), slab-пул поверхностей (0 аллокаций в hot path) и GOP-кэш 2–4 с для скраббинга назад/реверса; общий пул превью/экспорта (`MEDIA_AND_RENDER.md` 2.3).
- [ ] **6.6.** WESL shader fusion: объединение попиксельных эффектов (Grade+LUT+Chroma Key+маски и т.п.) в один WGSL-проход; отдельные проходы для Kawase/тени (`MEDIA_AND_RENDER.md` 2.2).
- [ ] **6.7.** Render Cache (VRAM/disk) с инвалидацией по хэшу графа, Render-in-Place, фоновый прогрев нижних слоёв и Smart Rendering для нетронутых участков без эффектов; журнал экспорта фиксирует использование (`MEDIA_AND_RENDER.md` 2.3).
- [ ] **6.8.** CI/CD: расширить workflow мини-шага 1.5.2 до релизных сборок/бандлов Windows/Linux/macOS, сохранить прогон `kerframe-render` на DX12/Vulkan/Metal (включая алиас output-биндингов); актуализировать `README.md`, документацию тем, добавить `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для шрифтов, LGPL FFmpeg и уведомления).

### DoD (v1.0)

- [ ] Headless MCP работает без GUI на тех же контрактах, что Live MCP; token overrides/hot-reload соблюдают `lock_viewport_neutral`, битые пользовательские файлы не роняют процесс.
- [ ] На поддерживаемых GPU активен zero-copy по нативным API (`VideoToolbox→IOSurface→Metal`, `D3D12VA→DX12`, `Vulkan Video→Vulkan`), RAM-fallback корректен и покрыт тестами; prefetch/GOP, shader fusion и Render Cache дают измеримый прирост на 4K/бенчмарках.
- [ ] CI/CD собирает и тестирует все платформы (включая software-адаптеры DX12/Vulkan и Metal); релизный бандл — MIT + LGPL FFmpeg (shared, без `libx264`/`libx265`) с `THIRD_PARTY_LICENSES`; все гейты и golden-frame тесты зелёные.

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — границы, DAG, потоки, контракты.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель, команды, DTO.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — медиа, шейдеры, экспорт, аудио, диагностика.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — UI, темы, HUD, окно экспорта.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-инструменты и сценарий приёмки.
