# Kerframe — Архитектура и технические контракты

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над Cargo workspace и любым крейтом. Детали модели данных — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md), медиа/рендера — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), UI — в [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), MCP — в [`MCP_SPEC.md`](MCP_SPEC.md), порядок работ — в [`ROADMAP.md`](ROADMAP.md).

---

## 1. Продукт и границы

**Kerframe** — кроссплатформенный десктопный NLE на Rust для повседневного монтажа (YouTube, геймплей, шортсы), спроектированный одновременно для человека (GUI) и ИИ-агента (MCP) на едином таймлайне. UX-ориентир — Zed Editor: высокая плотность информации, строгая геометрия, прозрачная телеметрия стека рендера.

### Принципы

1. **Единое пространство человек + агент:** все правки из UI и MCP проходят через `ProjectEngine::apply(Transaction)` с общей историей `Undo/Redo`.
2. **Один процесс = один проект:** несколько проектов открываются независимыми экземплярами `kerframe`.
3. **100% WYSIWYG:** превью, экспорт и MCP-рендер (`render_frame`/`render_frames_batch`/`render_contact_sheet`) используют один GPU-композитор и общие шейдеры.
4. **Прозрачность:** пользователь видит GPU-бэкенд, декодер, энкодер, VRAM-кэш, тайминги стадий и ETA.
5. **Нативный Rust UI и движок:** `iced` + `wgpu` + `rsmpeg` + `cpal`.
6. **IDE-grade UI и темы:** `Shadcn Zinc` по умолчанию, Command Palette (`Ctrl+K`), JSON-темы и горячие клавиши.

### Non-Goals

- Захват экрана, вебкамеры или системного звука.
- Встроенные ML/ASR/OCR/TTS: импортируются только `.srt`/`.ass`/JSON.
- Встроенный 3D-движок: 3D-рендеры импортируются как видео с альфой или PNG-секвенции.
- Мультипроектность в одном окне.

---

## 2. Платформы и железо

- **Направление:** современные потребительские ПК и ноутбуки с аппаратным GPU, без компромиссов под устаревшее железо; Windows (DX12/Vulkan), macOS (Metal), Linux (Vulkan).
- **Fallback:** software-адаптеры `wgpu` (`WARP` на Windows, `llvmpipe` на Linux) и software-кодеки LGPL-сборки (`libopenh264`/`libsvtav1`) для совместимости и CI.
- **Целевые форматы:** 8/10-bit H.264, HEVC, AV1, ProRes/DNxHR; многодорожечные записи OBS и VFR-клипы.

---

## 3. Технологический стек

| Слой | Технологии | Роль |
| :--- | :--- | :--- |
| Язык | Rust (Edition 2024, stable) | Вся кодовая база |
| GUI | `iced` 0.14+ (`vendor/iced_wgpu` через `[patch.crates-io]`, `DeviceFactory` единого устройства) | Интерфейс, двухслойный `Canvas` таймлайна, `shader::Primitive` плеера с `wgpu::TextureView` без копий и GPU-`Primitive` вейвформ/filmstrip |
| GPU | `wgpu` + WGSL (WESL-компоновка) | Композитинг, конвертация цвета, эффекты, текст, превью и экспорт |
| Медиа | `rsmpeg` (FFmpeg 8.x C API) | Декод, probe, HW-декод, аудио → `f32` PCM, `.peaks`, энкодер/муксер, прокси, remux; весь FFI/`unsafe` — в `kerframe-media` |
| Аудио | `rubato`, `signalsmith-stretch`/WSOLA, `cpal`, `rtrb` | DSP-микшер `f32`, ресемплинг/varispeed, pitch-preserved stretch, живой LUFS-метр и 2-pass нормализация, ducking, lock-free вывод |
| Текст | `cosmic-text` + `tiny-skia` (или `vello`) | Растеризация субтитров/плашек в `wgpu::Texture` |
| Данные | `serde`, `serde_json` | `.kerframe.json`, команды, темы, настройки |
| MCP | `rmcp` | Локальный сервер и async trait `McpHost` |
| Асинхронность | `tokio`, `rayon`, OS-треды | Фоновые задачи, IPC/MCP, декод, DSP, экспорт |
| Диагностика | `tracing`, `tracing-appender`, `directories` | Ротация логов по сессиям, стартовый баннер, `kerframe doctor`, crash-recovery |
| Аллокатор | `mimalloc` (в `kerframe-cli`) | Снижение фрагментации/page-fault на 4K-потоках |

---

## 4. Workspace DAG и проводка крейтов

Граф крейтов строго ацикличен; нарушение зависимостей запрещено.

### 4.1 Структура

```text
kerframe/
├── AGENTS.md
├── Cargo.toml
├── LICENSE                  # MIT
├── README.md
├── shaders/                 # WGSL-исходники (WESL-компоновка — build-time)
├── assets/
│   ├── fonts/               # Geist / Geist Mono (fallback Inter / JetBrains Mono)
│   └── themes/              # Встроенные JSON-темы
├── scripts/
│   └── setup-ffmpeg-win.ps1 # LGPL shared FFmpeg 8.x для Windows
├── docs/
└── crates/
    ├── kerframe-core/       # Project, таймлайн, кейфреймы, Transaction, Undo/Redo, DTO
    ├── kerframe-media/      # rsmpeg: декод/probe/энкодер/муксер, HW, кэш, .peaks, прокси
    ├── kerframe-render/     # wgpu-композитор, шейдеры, текст, kerframe-render::export
    ├── kerframe-audio/      # f32 DSP-микшер, rubato, cpal playback, offline-микс
    ├── kerframe-ui/         # Iced GUI: плеер, таймлайн, инспектор, HUD, темы
    ├── kerframe-mcp/        # rmcp-сервер + async trait McpHost
    └── kerframe-cli/        # Composition root: бинарник kerframe, ExportService, CLI
```

### 4.2 Матрица зависимостей

- `kerframe-core` → нет внутренних зависимостей (0 GPU / FFmpeg / Iced / MCP).
- `kerframe-media` → `kerframe-core`.
- `kerframe-audio` → `kerframe-core`.
- `kerframe-render` → `kerframe-core`, `kerframe-media`.
- `kerframe-mcp` → только `kerframe-core` (+ `rmcp`/`tokio`/`serde`; без GPU, FFmpeg, Iced, audio, UI).
- `kerframe-ui` → `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio` (без `kerframe-mcp`).
- `kerframe-cli` → все крейты.

### 4.3 Правила границ

- `kerframe-core` — чистые данные, валидация, транзакции и сериализуемые DTO; единственное I/O — модуль `persistence` (атомарная запись `.kerframe.json`), `ProjectEngine::apply` I/O не выполняет.
- Весь `rsmpeg`/FFmpeg и `unsafe` FFI изолированы в `kerframe-media`. `kerframe-render` получает `VideoFrame`/`FramePayload` и вызывает безопасный `MediaEncoder`/декодер; `kerframe-audio` получает готовые `f32` PCM-блоки.
- `kerframe-render` и `kerframe-audio` не зависят друг от друга: в превью их связывают `ProjectSnapshot` и `playhead_us`, в экспорте — `AudioSampleSource`-адаптер.
- `kerframe-mcp` работает с хостом только через async trait `McpHost` (реализация в `kerframe-cli`); `kerframe-ui` не импортирует `kerframe-mcp`/`rmcp`.
- Единственный бинарник — `kerframe` в `kerframe-cli`; библиотечные крейты не содержат `main`.

### 4.4 `McpHost` и оркестрация экспорта

- **Общие DTO (`kerframe-core`):** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo` (модуль `export`) и `AudioPeaks` (модуль `media`). Дублирование в других крейтах запрещено; поля — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7.
- **MCP:** `kerframe-cli` поднимает `kerframe-mcp` в `tokio`-задаче и передаёт реализацию `McpHost`; хост отправляет `Transaction` с `EditSource::Agent` в очередь `ProjectEngine`, вызывает сервисы `kerframe-media`/`kerframe-render`/`ExportService` и возвращает сериализуемые ответы. В headless-режиме `kerframe-cli` владеет управляющим контуром сам.
- **Экспорт:** `kerframe-render` определяет `AudioSampleSource` (блоки `f32` PCM в частоте/канальности проекта). **`kerframe-render::export` владеет развязанным 3-стадийным циклом** `Decode → GPU Composite → Encode + Mux`, сам вызывает безопасные декодер/`MediaEncoder` из `kerframe-media` и сводит видео/PCM в контейнер. `kerframe-cli::ExportService` создаёт адаптер над offline-микшером `kerframe-audio`, собирает зависимости, запускает/отменяет задачу и прокидывает `ExportStatus` в UI и MCP.
- **GUI-экспорт:** `kerframe-cli` передаёт в `kerframe-ui` handle (`tokio::sync::mpsc`) для `StartExport(ExportConfig)`/`CancelExport` и канал событий `ExportStatus`; UI зависит только от DTO `kerframe-core`.

---

## 5. Технические контракты

### 5.1 `wgpu`, `iced_wgpu` и GPU-контекст рендера

- Единая версия `wgpu` из `[workspace.dependencies]` строго под `iced_wgpu`; обновление `iced`/`wgpu` требует проверки `cargo tree` и единой мажорной версии.
- **Рендер-контекст и интеграция с UI:** в GUI используется локальный патч `vendor/iced_wgpu` (`iced_wgpu 0.14`, pinned к `wgpu 27`, подключён через `[patch.crates-io]` в корневом `Cargo.toml`): после создания окна `iced_wgpu` выбирает `Adapter` с `compatible_surface: Some(&surface)` с учётом `settings.json.hardware.gpu_adapter` (`AutoHighPerformance`/`AdapterId`/`SoftwareFallback`, `DESIGN_SYSTEM.md` 3; недоступный явный адаптер логируется и откатывается на `AutoHighPerformance`) и внутри своей инициализации вызывает колбэк-фабрику `DeviceFactory(instance, adapter, ui_features, ui_limits) -> Result<(wgpu::Device, wgpu::Queue), ...>`; замыкание из `kerframe-ui` создаёт в `kerframe-render` устройство через `wgpu::hal` (`create_device_from_hal`, внешняя память, video decode, `TEXTURE_FORMAT_16BIT_NORM`), сохраняет `Arc<GpuContext>` в `OnceLock`/канал и отдаёт в `vendor/iced_wgpu` только `(device, queue)` (`iced_wgpu` не зависит от `kerframe-render`), поэтому `GpuContext::new()` не вызывается до выбора surface-совместимого адаптера. UI, `Compositor`, `PreviewRenderer` и MCP-рендер работают на одном устройстве и очереди, а превью передаётся в `PlayerPrimitive` как обычный `wgpu::TextureView` — без копий, shared handles и кросс-девайсных фенсов. Отдельный изолированный `GpuContext` создаётся только на время фонового экспорта; headless CLI/MCP и golden-frame тесты используют один контекст. L1, LUT, текстовые текстуры и `PipelineCache` не дублируются; фоновые GPU-задачи на UI-контексте идут с pacing. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Превью и pacing:** `PreviewRenderer`-воркер владеет `Compositor`, `LayerFrameCache`, `StagingUploadPool` и 3-слотовым кольцом выходных текстур; во время playback он читает мастер-клок, рендерит наперёд к `next_vsync_us` и кладёт `(pts_us, Arc<PreviewFrame>)` в очередь глубиной 2–3. `Primitive::prepare()` забирает готовый кадр с ближайшим `pts_us <= playhead_us`, в паузе/скраббинге ставит latest-wins `PreviewRequest` (включая `interactive_scrub`), кэширует bind group по `root_node_hash` и не делает CPU-копий, `map_async`, компиляции DAG, `queue.submit` и `device.poll(Wait)`. `iced_wgpu::shader::Primitive` не отдаёт `SubmissionIndex`, поэтому слот возвращается в пул после снятия UI-ссылок (`Arc::strong_count == 1`) и вызова `queue.on_submitted_work_done` сразу после `present()` через маленький хук патча `iced_wgpu` (либо задержка возврата на 2 UI-кадра). Dynamic Scrub Downscale с debounce 60 мс и контракт `PreviewRequest` — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1; фоновые GPU-задачи (`IdleRenderCache`, contact sheet, `render_frames_batch`) выполняются с pacing там же.
- **Экспорт и `render_frame`:** фоновый экспорт идёт на изолированном `GpuContext`, создаваемом на время задачи; `render_frame`/`render_frames_batch`/`render_contact_sheet` работают на UI-контексте (в headless — на единственном контексте) в `quality_tier = HighQuality`, координируются с экспортом через `ResourceBroker` и обслуживаются с per-frame yield; клампы `max_width`/`tile_width` и лимиты `times_us` — `MCP_SPEC.md` 2. На время экспорта превью-префетч сжимается или паузится. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Синхронизация и владение GPU-ресурсами:** `FramePayload::Gpu(ExternalSurface)` удерживает `AVFrame`/`AVBufferRef` и нативный fence/semaphore/shared event до завершения GPU-работы; ожидание — `PollType::WaitForSubmissionIndex(idx)` и GPU-side wait через `wgpu_hal`; `AVFrame` возвращается в пул `AVHWFramesContext` только после завершения GPU-работы. Живые кадры — ≤ 4–6; GOP-кэш и Cut-Point Cache хранятся в `preview_scale` в собственных `wgpu`-текстурах/L2 (детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3/5.2).
- **Пайплайн кадра:** `Compositor` собирает `RenderDag` (`SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment`), выделяя `BaseVideoStack` строго по Z-порядку (максимальный нижний префикс до первого верхнего `Overlay/Text` или `Adjustment` слоя), вычисляет `content_hash`/`NodeHash` с `render_key = (target_width, target_height, target_color_space, quality_tier)` и компилирует в `Vec<RenderPassOp>`. `FramePtsIndex` разрешает `actual_pts_us` до декодера, поэтому `cache_resolve` отсекает скрытые и закэшированные поддеревья до декода; front-to-back occlusion culling отсекает нижние слои под непрозрачным полнокадровым `Normal`-слоем. `NodeHash` канонизирует float (`-0.0`/NaN/`1e-6`) и не содержит `ClipId`/`timeline_start`/`target_pts_us`. В v1.0 кадры рендерятся raster-проходом с `set_scissor_rect` по AABB; кадр с одним непрозрачным слоем без Spatial FX может идти через 1-слойный `YUV → YUV` fast path (включая ветку Color Grade/LUT) в обход `work_texture` (ROADMAP). Tile-based fused проход (`16×16` тайлы = workgroup `8×8`, halo-столбец в shared memory, WESL `override`-специализация; front-to-back early-out при `BlendMode::Normal`) — v1.1 после профилирования; `IdleRenderCache`/L3 Render Cache — opt-in v1.1. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Бюджет кэшей и `ResourceBroker`:** на дискретном GPU целевой потолок L1 — 15–20% VRAM (`512 MiB..2 GiB`), L2 — 15–20% RAM (кламп `512 MiB..8 GiB`); на UMA (Apple Silicon) L1+L2 — единый пул 35–45% RAM без потолка 2 GiB. `ResourceBroker` — конкретная потокобезопасная структура в `kerframe-core` (атомики/семафоры/счётчики, без FFI и `dyn`-трейта; `kerframe-render` раз в ~1 с пушит `update_os_vram_telemetry(budget, used)`), координирует HW-сессии декода/энкода, `VramBudget` (DPB + живой бюджет ОС + сжатие L1 ниже `512 MiB` при дефиците) и дисковый I/O; L3 — NVMe-LRU `20–50 GiB` с отдельными квотами Audio Conform, Proxies и Thumbnails. Полный контракт брокера, формат L3 и opt-in Render Cache — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3/5.
- WYSIWYG гарантируется общим `Compositor`, общими шейдерами и цветовым пайплайном (5.4); превью на UI-контексте, экспорт на изолированном контексте и `render_frame` совпадают в пределах golden-frame допусков (включая D3D11/HLSL-подмножество Windows-экспорта — 1-слойный fast path и простой растровый стек без Spatial FX/масок/переходов/Compound; сложные кадры идут через общий `wgpu DX12` + `AV_PIX_FMT_D3D12`).
- Ошибки `wgpu` (`on_uncaptured_error`, `set_device_lost_callback`, error scopes) обрабатываются без паники: при `DeviceLost` на UI-контексте пишется crash/recovery-дамп из `ArcSwapOption<ProjectSnapshot>` и выполняется контролируемый перезапуск/пересоздание окна (`iced 0.14` не пересоздаёт `wgpu::Device`, пайплайны и атласы глифов на лету); потеря экспортного `GpuContext` затрагивает только текущую экспортную задачу.

### 5.2 `rsmpeg`, FFmpeg и лицензирование

- **Единственный медиа-бэкенд — `rsmpeg 0.18` / FFmpeg 8.x** (`rusty_ffmpeg 0.16.7+ffmpeg.8`, FFmpeg 9.x не линкуется). Probe, автодетект энкодеров, декод, энкодер/муксер, прокси и Fast Lossless remux выполняются через API FFmpeg; `ffmpeg`/`ffprobe` CLI не являются обязательной зависимостью релиза.
- **Линковка:** динамическая к локальному FFmpeg 8.x через `pkg-config` (`PKG_CONFIG_PATH`) на Linux/macOS; на Windows — `FFMPEG_LIBS_DIR`, `FFMPEG_INCLUDE_DIR`, `FFMPEG_LINK_MODE=dynamic` (скрипт `scripts/setup-ffmpeg-win.ps1` ставит pinned LGPL shared FFmpeg 8.x, проверяет SHA-256 и артефакты). Нужны `libclang` для `bindgen` и заголовки FFmpeg 8.x; `Makefile` подхватывает Homebrew `ffmpeg@8`.
- **Опции энкодера:** CLI принимает пары `--ffmpeg-arg -имя --ffmpeg-arg значение` и `--encoder-option имя=значение`. При совпадении ключей после удаления ведущего дефиса и суффикса `:v` приоритет имеет `--encoder-option`. Дополнительные параметры передаются через `ExportConfig.encoder_options: BTreeMap<String, String>` в `AVDictionary` (`av_opt_set` при открытии кодека/контейнера); остаток нераспознанных ключей после `avcodec_open2`/`avformat_write_header` логируется как `WARN`, а для внутренних опций `MediaEncoder` отклоняется тестом.
- **Лицензия:** исходный код и документация — MIT (`LICENSE`). Официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (HW-энкодеры NVENC/AMF/QSV/VideoToolbox/VAAPI и software `libopenh264`/`libsvtav1`); `libx264`/`libx265` в них отсутствуют. GPLv3-сборка FFmpeg допустима только локально при соблюдении GPLv3 для этой сборки.
- **Безопасность FFI:** размеры кадра ограничиваются (`max_pixels = 16384 * 16384`), проверяются `linesize`/указатели, повреждённый кадр (`AV_FRAME_FLAG_CORRUPT`) логируется; `AV_EF_EXPLODE` в продакшн-декодерах не используется, один `AVCodecContext` не разделяется между потоками; опасные пробы HW-кодеков/энкодеров и импорт битых файлов выполняются в self-spawn процессе `kerframe --internal-*` (детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.2 и 4).

### 5.3 Система координат и масштабирование

- **База:** нормализованные координаты относительно центра холста: `(0, 0)` — центр, `(-1, -1)` — левый верхний угол видимого холста, `(+1, +1)` — правый нижний, `+x` вправо, `+y` вниз. `position` не клампится и может выходить за `[-1; 1]`.
- **Якорь (`anchor`):** доли `[0.0; 1.0]` локальных границ слоя; по умолчанию `(0.5, 0.5)`.
- **Кроп (`crop`):** доли `[0.0; 1.0]` для сторон нетрансформированного логического слоя; сумма противоположных сторон `< 1.0`.
- **Масштаб и посадка:** `scale = 1.0` — 100%; `fit: Contain` (по умолчанию, вписывание без искажения с полями) или `Cover` (заполнение холста без искажения с обрезкой краёв). Логический размер слоя определяется геометрией исходника и холста и не зависит от разрешения прокси/превью.
- Рендерер пересчитывает нормализованные величины в пиксели конкретного фреймбуфера; смена превью, прокси, холста (`16:9 → 9:16`) не переписывает координаты, кропы и кейфреймы.

### 5.4 Цвет и альфа

- **Рабочее пространство композитора:** `Rgba16Float`, linear light, premultiplied alpha. Все проходы работают в нём; 1-слойный YUV→YUV fast path (2.2) обходит `work_texture`/`Rgba16Float` для простого непрозрачного кадра и обязан давать эквивалентный результат в golden-frame тестах; tile-fused проход (2.2, v1.1 после профилирования) обязан давать эквивалентный результат там же. В конце `InputConvert` и `PreFx` перед записью в `Rgba16Float` линейные RGB-значения клампятся к `[0.0, 65000.0]` (до gamut-клиппинга допустим `[-65000.0, 65000.0]` с клампом `>= 0.0` перед `pow`/`log2`/blur), `Inf`/`NaN` заменяются граничными значениями: HDR PQ с `Exposure +10` и blur иначе переполняют half-float.
- **Грейд и `.cube` LUT:** `Exposure` и `White Balance` (`temperature`/`tint`) считаются в linear light. `Contrast`, `Saturation`, `Lift`/`Gamma`/`Gain` и 3D LUT — display-referred операции: linear → working-gamma (SDR — sRGB/BT.709 OETF; HDR — PQ/HLG; Log — при явных метаданных LUT) → операция/LUT → linear. Порядок фиксирован: Exposure → White Balance → Contrast → LGG → Saturation → LUT; contrast идёт вокруг pivot `0.5`, LGG — `pow(max(in * gain + lift, 0), 1 / gamma)`. Полупрозрачный слой проходит `unpremultiply → цепочка → re-premultiply`, а `ChromaKey` переводит unpremultiplied цвет через sRGB OETF в BT.709 `Y'CbCr`; формулы — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2. `.cube` применяется в своём domain, `DOMAIN_MIN`/`DOMAIN_MAX` клампятся; отсутствующий LUT даёт identity. Детали и golden-frame тесты — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Вход:** конвертация по метаданным потока — матрица `BT.709` (HD) / `BT.601` (SD) / полная матрица `BT.2020` при primaries `BT.2020` (HDR и SDR), линейный 3×3 gamut-маппинг `BT.2020 → BT.709`, диапазон `Limited`/`Full`, transfer: SDR использует точный sRGB EOTF; `Smpte2084` — PQ EOTF (100 нит = 1.0 SDR white); `Hlg` — BT.2100 HLG inverse OETF + luminance-based OOTF. `P010` передаётся MSB-aligned словами `sample << 6` без CPU-нормализации. Хрома апсемплится билинейно с `AVCHROMA_LOC_LEFT`.
- **Выход:** display-referred sRGB OETF (безопасная ветка `0.0031308`: clamp отрицательных значений и линейный сегмент `12.92·x`, без `NaN` от `log2(0)`); BT.709-матрица `Y'CbCr`; Limited range (8-bit 16..235/16..240, 10-bit 64..940/64..960). HW-выход использует Tier 1 (`texture_storage_2d` напрямую в plane views `NV12`/`P010`) или Tier 2 (запись в отдельные `R8`/`RG8`/`R16`/`RG16` с GPU→GPU копией `CopyTextureRegion`/`vkCmdCopyImage` в `AVHWFramesContext`); CPU readback (Tier 3) использует `RGBA8` и плотный `array<u32>` с entry points `NV12`/`P010LE`/`yuv420p10le`/`yuv420p` (`cs_yuv420p`) — детали в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1–2.2. Детерминированный IGN-дизеринг ±0.495 LSB; точные ограниченные коды black/white/neutral сохраняются. Альфа: композит для YUV сводится в непрозрачный кадр, RGBA8 экспорт возвращает straight alpha с порогом `a > 1/512`.
- **macOS Display P3:** дисплеи Apple работают в P3; для WYSIWYG `CAMetalLayer` окна превью обязан явно использовать `sRGB` цветовое пространство, иначе sRGB-значения выглядят перенасыщенными относительно QuickTime/экспорта. `NSView`/`CAMetalLayer` получается через `iced::window::run` (хэндл окна) при создании окна, colorspace выставляется до первого кадра.
- Детали шейдеров, форматов и output-пасса — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.

### 5.5 Потоки, владение и A/V sync

- **Владелец состояния:** `ProjectEngine` живёт в единственном управляющем контуре (`kerframe-ui` или headless `kerframe-cli`), монопольно владеет `Project`, `Undo/Redo` и `revision`. Прямой доступ воркеров к `Project` и `Arc<Mutex<Project>>` запрещены.
- **Снэпшоты:** после `apply` публикуется иммутабельный `Arc<ProjectSnapshot>` и `ProjectEvent`; подписчики работают только со снэпшотами. `Project` использует структурное разделение (`Arc<Track>`/`Arc<Asset>`/`Arc<Clip>`), чтобы клон при правке одной дорожки не копировал весь проект и 500+ субтитров; `Undo/Redo` хранит такие же structurally-shared снэпшоты с метаданными истории и лимитом глубины (контракт — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 4.2–4.3). Интерактивный drag использует transient preview и коммитит одну транзакцию на `MouseUp`.
- **Декод:** `VideoFrame { meta, payload }` с `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; все запросы чтения/декода идут через `MediaScheduler` с приоритетами `ScrubCurrent > PlaybackPrefetch > CutPointCache > FilmstripThumbnails > BackgroundProxyAndPeaks > IdleRenderCache`; Async Decode Scheduler декодирует параллельно активные видимые потоки, делает Cut Lookahead (0.5–1.5 с / 4–8 кадров), Cut-Point Cache (15–30 кадров после ближайших склеек в ±30 с от playhead) и latest-wins скраббинг: `av_seek_frame(AVSEEK_FLAG_BACKWARD)` на ближайший I-frame из `FramePtsIndex`, `avcodec_flush_buffers()` и `AVDISCARD_NONKEY` декодируют ровно один пакет, а на остановке выполняется seek к тому же I-frame и точный декод. Запросы адресуются `(asset_id, stream_index, virtual_track_lane, target_pts_us, offset_idx)` и возвращают `FrameSet` индекс-в-индекс с `request.offsets`; в v1 `offsets = [0]`, temporal-эффекты добавляют `[-1, 0, +1]` без смены контракта. Аудио читает L3 Audio Conform Cache (`i16`/`f32`), а на время его построения — `MixerAudioDecoder` (LRU до 16 потоков) с per-reader `PacketRing`; общий читатель `(AssetId, time_cluster)` и общий `PacketRing` на 2–4 с обслуживают также видео-декод/скраббинг (контракт — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1/5.4). Лимит потоков декодера: `thread_count = 1` для HW, `2–4` адаптивно для CPU; адаптивный `SEEK_PENALTY_FRAMES` и буфер `AVIOContext` 1–4 МиБ — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1. После остановки скраббинга Long-GOP остаточная задержка старта (точный декод от I-frame) смягчается prefetch вокруг playhead в простое и All-Intra прокси; CPU-spillover ограничен по потокам, чтобы программный 4K60 10-bit HEVC не занимал 60–80% 6-ядерного CPU и не душил audio/UI.
- **Экспорт:** фоновый экспорт идёт на изолированном `GpuContext` (5.1) развязанным 3-стадийным конвейером с ограниченными очередями (3–4 слота) `Decode` (сессии по `(AssetId, stream_index, virtual_track_lane)`; forward-coalescing считает `frames_to_skip = idx(target) - idx(current)` и `frames_from_kf = idx(target) - idx(prev_keyframe)` и продолжает `AVCodecContext` без seek при `target_pts >= current_pts && frames_to_skip <= frames_from_kf + SEEK_PENALTY_FRAMES` (адаптивный порог из [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1), иначе делает seek на keyframe; переходы декодируют два клипа одновременно; кадры адресуются `(frame_idx, layer_idx, offset_idx)`) → `GPU Composite` (2–3 кадра в полёте; при `root_node_hash(N) == root_node_hash(N-1)` переиспользуется финальная выходная поверхность `NV12`/`P010` после output-пасса или readback-буфер Tier 3 и передаётся в `MediaEncoder` с новым `pts`) → `Encode + Mux` (`MediaEncoder` с `moov_size` и `movflags=+faststart` только как fallback, без синхронного flush на каждый кадр: `avcodec_send_frame` + `avcodec_receive_packet` до `EAGAIN`, 4–8 кадров в работе, `realtime=0` для VideoToolbox); пропускная способность — `max(Decode, GPU, Encode, AudioMix)`. При `ExportConfig.smart_cut = true` неизменённые closed GOP копируются байт-в-байт, граничные/грязные GOP и участки с эффектами перекодируются, статистика идёт в `ExportStatus.smart_cut`; MP4 использует `avc3`/`hev1` с in-band SPS/PPS/VPS, совместимость проверяется по `(codec_id, width, height, pixel_format, SAR, color_primaries, color_trc, color_space, color_range)` и профилю/уровню, а `rotation_deg != 0`, VFR/несовпадение FPS, скейл, активные фейды и превышение целевого размера/битрейта отключают Smart Cut с `fallback_reason` (контракт — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.4). При `target_lufs` Pass 1 идёт параллельно видео-экспорту: дорожки рендерятся с поуровневым топологическим параллелизмом по `Ducking` DAG на `rayon` (непрерывный проход на дорожку сохраняет фазу `signalsmith-stretch`), master bus и блоки EBU R128 400 мс — последовательный SIMD-проход; сжатые видео-`AVPacket` при переполнении 64–128 МиБ уходят в NVMe temp, Pass 2 стартует по готовности LUFS, оба потока сливаются через `av_interleaved_write_frame`. `ExportConfig.use_render_cache = false` по умолчанию — мастеринг напрямую из исходников; `true` — opt-in черновой экспорт с L3-кадрами (сам L3 Render Cache — v1.1 после профилирования), найденными по `content_hash` с точным `(width, height, color_space, quality_tier)`, чтобы финальный мастер не пересжимался через lossy 4:2:0 HEVC-кэш; `ExportStatus` отдаёт `render_cache_hit_rate`, `smart_cut` и `audio_pass` ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/5.3). Readback идёт через `PendingReadback::finish_with` сразу в переиспользуемый пул `AVFrame`, без промежуточного `Vec<u8>`; кольцо staging-буферов `K = 3`, `device.poll(PollType::WaitForSubmissionIndex(idx_{N-K}))` вызывается только для самого старого слота.
- **Аудио и мастер-клок:** `kerframe-audio` наполняет lock-free `rtrb`, `cpal` callback только читает сэмплы и публикует в inline `Seqlock<ClockState>` (`Copy`-структура в статической памяти без `Arc`/heap-аллокаций, чётный/нечётный `AtomicU64` sequence counter) снимок `{ anchor_timeline_us, anchor_samples, played_samples, heard_floor_samples, callback_monotonic_ns, output_latency_samples, device_rate, speed: ShuttleRate, callback_period_ns }` (тишина при underrun счётчик не инкрементирует); без аллокаций/мьютексов/syscalls/логирования. Пока `cpal::Stream` активен, единственным писателем `Seqlock<ClockState>` выступает `cpal` callback (новый якорь `{ time_us, speed }` с generation-номером передаётся управляющим потоком через lock-free SPSC-очередь и применяется в начале колбэка); при остановке/паузе или пересоздании стрима пишет управляющий поток. Позиция интерполируется между колбэками: `delta_ns` клампится к `[0, callback_period_ns]`, `heard_since_anchor = max(played_samples + delta_ns * device_rate / 1e9 - output_latency_samples - anchor_samples, heard_floor_samples)` (чтение монотонных часов без syscall), затем `playhead_us = anchor_timeline_us + heard_since_anchor * 1_000_000 * speed_num / (device_rate * speed_den)` в `i128`, без накопления микросекунд; `heard_floor_samples` удерживает уже услышанный прогресс после underrun и сбрасывается при смене якоря. `output_latency_samples` учитывает буфер устройства и задержку драйвера/Bluetooth, поэтому UI не опережает слышимый звук. Выходной ресемплер `project_rate → device_rate`, ошибка/смена устройства переоткрывает `cpal::Stream` с backoff через управляющий поток. `DevicePlayback` принимает `PlaybackCommand::{Locate, Pause}`, `update_project(Arc<ProjectSnapshot>)` без пересоздания `cpal::Stream`, отдаёт `PlaybackEvent::{Device, WaitingForDevice, EndOfInput, Fault}`, снимок через `try_clock`/`try_playhead_us` и lock-free `try_meters`/`try_loudness`; фатальные ошибки устройства/рендера/чтения источника публикуют `Fault` и ставят транспорт на паузу без завершения воркера, `EndOfInput` приходит после достижения хвоста с учётом дренажа латентности, `Drop` join-ит воркер (контракт — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 3). PCM для `ProjectPcmSource` готовит `StreamingMediaSource` поверх `AudioStreamHub`/`AudioStreamSession` (отдельный I/O-воркер `kerframe-audio-io`, окно `[playhead - 1 с, playhead + 3 с)`, LRU ≤ 16, micro-fade 10 мс при переходе fallback→conform). Видео и UI выбирают кадр по `playhead_us`; в паузе/скраббинге позицию задаёт управляющий контур.
- **Каналы:** `crossbeam-channel`/`flume` для медиа-воркеров, `rtrb` для аудио-callback, `tokio::sync::mpsc` для IPC/MCP и управления.
- **Время и PTS:** все потоки контейнера нормализуются к общей базе (`format.start_time`, клампинг к `0`, иначе минимальный неотрицательный `start_time`, иначе `0`); `pts_us`/`AudioChunk.start_us` используют эту шкалу. Кадр `n` и граница сэмплов считаются от начала клипа/проекта целочисленно-рациональной арифметикой (`CORE_SCHEMA.md` 2.1), без накопления `frame_dur_us`. Для CFR и VFR действует одно правило выбора: последний декодированный кадр с `pts_us <= target_pts_us`; `next_frame` с большим PTS остаётся в lookahead, `FramePtsIndex` для MP4/MOV строится прямым парсингом `moov`-атома (`stts`/`ctts`/`stss`/`elst`) с точными PTS для B-кадров, для fragmented MP4 (`entry_count == 0` в `moov`) и MKV/TS — лениво из заголовков пакетов с кэшем `.ptsidx`.

### 5.6 Версионирование `.kerframe.json` и ассеты

- `"schema_version": 1` обязателен для проекта и тем. Добавление необязательных полей в рамках `schema_version: 1` допустимо; ломающие изменения увеличивают версию. Неизвестные необязательные поля игнорируются.
- Пути к ассетам: `relative_path` относительно каталога `.kerframe.json` + `fallback_absolute_path`. Отсутствующий файл даёт runtime-статус `MissingMedia` (не сериализуется), проект открывается без паники, рендерится детерминированная заглушка, доступен `Relink Asset`.
- Некорректный JSON/версия дают явную ошибку загрузки без паники и без порчи существующего состояния. Детали — [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

### 5.7 Ошибки, диагностика, линты и тесты

- **Ошибки:** `thiserror` во всех библиотечных крейтах, `anyhow` только в `kerframe-cli`; `unwrap()`/`expect()` запрещены в парсинге, декодере, медиа-путях и пользовательских JSON/темах.
- **Логи и устойчивость:** `tracing` + `tracing-appender` с ротацией `kerframe-<timestamp>.log` (последние 10 запусков) в `directories::ProjectDirs`; в файл `DEBUG` (по `RUST_LOG` — `TRACE`), в stderr `WARN/INFO`. Startup banner (версия/commit, OS/CPU/RAM, GPU/backend/limits, версии FFmpeg, кэшированные результаты HW-проб, аудиоустройство), `kerframe doctor`/Diagnostic Bundle, panic hook с recovery-дампом из lock-free `ArcSwapOption<ProjectSnapshot>` и обработка `DeviceLost`/ошибок `cpal` обязательны (контракт — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 4). Автодетект HW-проб запускается в фоне после открытия окна и не задерживает холодный старт; режим `--internal-*` не создаёт логи и не трогает recovery-файлы.
- **Линты и гейты:** `clippy::all` как ошибки; обязательны `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Тесты:** `kerframe-core` — транзакции, `Undo/Redo`, кейфреймы, сериализация; `kerframe-render` — golden-frame тесты и экспортный конвейер; `kerframe-media` — VFR/PTS, probe/декодер; `kerframe-audio` — детерминированные offline PCM/DSP. Кросс-платформенная валидация `kerframe-render` (Tier 1 `texture_storage_2d`, Tier 2 GPU planar copy где доступен, Tier 3 `array<u32>` readback) выполняется в CI на DX12 (`WARP`), Vulkan (`llvmpipe`) и Metal.

### 5.8 Производительность и бенчмарки

- **Команда `kerframe bench`** обязательна: синтетический прогон `--synthetic` (1080p/4K по стадиям `decode`, `composite`, `output`, `encode` с p50/p95/p99 и явной пометкой о последовательном замере стадий) и реальный `--input <file.mp4> --encoder <id> --pipelined` (wall-clock FPS, seek'и, PCIe-копии, `finalize`); при debug build выводится `WARNING: debug build`, автодетект энкодеров выполняется один раз на запуск. Любая оптимизация подтверждается цифрами до/после: перед оптимизацией на целевом железе фиксируются p50/p95/p99 по всем стадиям для 1080p и 4K; если `decode`/`encode` доминируют, оптимизация `composite` (tile-fused, L3 Render Cache, параллельный экспорт) не внедряется. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4.
- **Бюджет превью 1080p @ 50% (GTX 1650S / RTX 2060):** GPU-композитинг `< 2.0 ms`, UI-проход `< 1.5 ms` на событийном кадре, холодный старт окна `< 200 ms` (HW-пробы не блокируют старт и кэшируются). На 360 Гц слот кадра равен 2.77 мс: окно использует строго `PresentMode::Fifo`, в простое без ввода `request_redraw()` не вызывается (0 FPS), кадр видео обновляется реже кадров дисплея, а композитинг превью ограничен `< 1.5–2.0 ms` (`Preview 1/2`, Dynamic Scrub Downscale), чтобы `Preview + UI` укладывались в слот; `CursorMoved` высокой частоты обрабатывается локально и коалесцируется до одного пересчёта за `RedrawRequested`, а текстовые счётчики статус-бара обновляются 2–4 раза в секунду (`DESIGN_SYSTEM.md` 2.2, раздел 4). UI-таймлайн использует двухслойный `Canvas` с `partition_point` по видимому диапазону и GPU `iced_wgpu::shader::Primitive` для вейвформ/filmstrip (`< 0.05 ms` на 10 дорожек); playhead, таймкод и VU обновляются через `RedrawRequested` без `Tick`/`Message`, `App::view()` не пересобирается на 60–360 Гц.
- **Экспорт:** пропускная способность `max(Decode, GPU, Encode, AudioMix)`; Smart Cut копирует неизменённые closed GOP и перекодирует только граничные/изменённые участки с fallback на полный GPU-энкод ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.4); Audio Pass 1 идёт параллельно видео-экспорту (дорожки параллелятся по уровням `Ducking` DAG через `rayon` непрерывным проходом на дорожку, master bus и EBU R128 — последовательный SIMD-проход) и не оставляет GPU в простое при переполнении буфера; forward-coalescing декодера убирает повторный проход ведущего GOP на jump-cut; 1-слойный YUV→YUV fast path и direct YUV sampling снижают трафик VRAM; на среднем железе приоритет — decode/encode и All-Intra прокси, а tile-fused и opt-in L3 Render Cache внедряются только в v1.1 после `kerframe bench`; `ResourceBroker` ограничивает одновременные HW-сессии, VRAM и дисковый I/O ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3/5). Readback без промежуточных `Vec<u8>`; 4K-трафик VRAM фиксируется в диагностике.
- **Кэш-иерархия:** L1/L2 и L3-квоты для Audio Conform, прокси, `.peaks`/`.ptsidx` и `.tpack` сокращают повторный декод и дисковый I/O: просмотр прогретого аудио идёт из conform без демуксера, `.tpack` переживает повторное открытие проекта; `ThumbnailAtlas` 2048×2048 с тайлами 160×90 и буферами `.peaks` живёт на UI-устройстве `iced_wgpu`, декодирует только I-кадры (`.tpack`) и рисует filmstrip/вейвформы через `iced_wgpu::shader::Primitive` без CPU-растеризации. L3 Render Cache (покадровые All-Intra pack-файлы, `IdleRenderCache`, 100% попаданий по неизменённым кадрам после ripple) — opt-in v1.1 после профилирования; `ExportConfig.use_render_cache = false` по умолчанию. Бюджеты, формат и ключи — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 5.
- **Zero-copy:** UI-превью идёт на едином с `iced_wgpu` устройстве (`vendor/iced_wgpu` + `DeviceFactory`): macOS `VideoToolbox → IOSurface → MTLTexture`; Windows `D3D12VA → wgpu DX12` same-device без shared handles; Linux `Vulkan Video → Vulkan`; Windows-экспорт на изолированном контексте выбирает (1) нативный `AV_PIX_FMT_D3D12` через `wgpu DX12`, если энкодер принимает его напрямую без моста и без отключения DCC, иначе (2) D3D11VA → D3D11 fast-path (1-слойный `YUV→YUV` + простой растровый стек без Spatial FX/масок/переходов/Compound) на HLSL, транслированных из WGSL через `naga` на build-time → D3D11 NVENC/AMF/QSV/Media Foundation; сложные кадры рендерятся на `wgpu DX12` и при необходимости кодируются через один shared NT handle только для финальной `NV12`/`P010`-текстуры либо pinned staging; macOS/Linux-экспорт используют `AVHWFramesContext`/Tier 1/2 (`texture_storage_2d`/GPU-копия) и `h264_vulkan`/`hevc_vulkan` на Vulkan. RAM-fallback эквивалентен по результату; All-Intra прокси служат пользовательской оптимизацией и основным лечением задержки старта после скраббинга Long-GOP. Parallel Segment Export, tile-fused и L3 Render Cache в v1.0 не входят — v1.1 после профилирования. Полные HAL-контракты и пути — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3/5. Метрики (backend, путь, число PCIe-копий, hit-rate кэшей, `VramBudget`/HW-сессии, тайминги стадий) доступны в HUD и диагностике.

---

## 6. Связанные документы

- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo`.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — декодер, шейдеры, экспорт, аудио, диагностика и FFI-устойчивость.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — `Shadcn Zinc`, `ThemeTokens`, компоновка, HUD, окно экспорта.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-транспорт, `McpHost`, инструменты.
- [`ROADMAP.md`](ROADMAP.md) — фазы, чеклисты и Definition of Done.
