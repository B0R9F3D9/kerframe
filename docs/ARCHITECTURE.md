# Kerframe — Архитектура и технические контракты

Границы системы, потоки, владение, координаты, цвет и лицензия. Детали модели — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md), медиа и рендера — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), UI — в [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), MCP — в [`MCP_SPEC.md`](MCP_SPEC.md).

## 1. Продукт и границы

**Kerframe** — кроссплатформенный десктопный NLE на Rust для повседневного монтажа (видео для веба, геймплей, короткие ролики), спроектированный для человека (GUI) и ИИ-агента (MCP) на едином таймлайне.

### Принципы

1. **Единое пространство человек + агент:** все правки из UI и MCP проходят через `ProjectEngine::apply(Transaction)` с общей историей `Undo/Redo`.
2. **Один процесс = один проект:** несколько проектов открываются независимыми экземплярами `kerframe`.
3. **Единый пайплайн рендера:** превью, экспорт и MCP-рендер (`render_frame`/`render_frames_batch`/`render_contact_sheet`) используют один GPU-композитор и общие шейдеры.
4. **Прозрачность:** пользователь видит GPU-бэкенд, декодер, энкодер, VRAM-кэш, тайминги стадий и ETA.
5. **Нативный Rust UI и движок:** `iced` + `wgpu` + `rsmpeg` + `cpal`.
6. **Темы и клавиатура:** JSON-темы (встроенные, включая `Shadcn Zinc`, и пользовательские), Command Palette (`DESIGN_SYSTEM.md` 2.1) и горячие клавиши.

### Non-Goals

- Захват экрана, вебкамеры или системного звука.
- Встроенные ML/ASR/OCR/TTS: импортируются только `.srt`/`.ass`/JSON.
- Встроенный 3D-движок: 3D-рендеры импортируются как видео с альфой или PNG-секвенции.
- Мультипроектность в одном окне.

## 2. Платформы и железо

- **Направление:** потребительские ПК и ноутбуки на `x86_64` и `arm64` с аппаратным GPU (дискретным или интегрированным/UMA) под Windows, macOS и Linux. Выбор графического API описан в разделе [«GPU-бэкенды редактора»](#gpu-бэкенды-редактора).
- **Fallback:** software-адаптеры `wgpu` (`WARP` на Windows, `llvmpipe` на Linux) и software-кодеки LGPL-сборки (`libopenh264`/`libsvtav1`) для совместимости и CI.
- **Целевые форматы:** 8/10-bit H.264, HEVC, AV1, ProRes/DNxHR; многодорожечные записи и VFR-клипы.

## 3. Технологический стек

| Слой           | Технологии                                                                             | Роль                                                                                                                              |
| :------------- | :------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------- |
| Язык           | Rust (Edition 2024, stable)                                                            | Вся кодовая база                                                                                                                  |
| GUI            | `iced` 0.14+ (локальный патч `vendor/iced_wgpu`), двухслойный `Canvas`                 | Интерфейс, таймлайн, `shader::Primitive` плеера с `wgpu::TextureView` без копий, GPU-примитивы вейвформ/filmstrip                 |
| GPU            | `wgpu` 27 + WGSL (`crates/kerframe-{render,design,ui}/shaders/*.wgsl`, `include_str!`) | Композитинг, конвертация цвета, эффекты, текст, превью и экспорт                                                                  |
| Медиа          | `rsmpeg` (FFmpeg 8.x C API)                                                            | Декод, probe, HW-декод, аудио → `f32` PCM, `.peaks`, энкодер/муксер, прокси, remux; весь FFI/`unsafe` — в `kerframe-media`        |
| Аудио          | `rubato`, `signalsmith-stretch`/WSOLA, `cpal`, `rtrb`                                  | DSP-микшер `f32`, ресемплинг/varispeed, pitch-preserved stretch, живой LUFS-метр и 2-pass нормализация, ducking, lock-free вывод  |
| Текст          | `cosmic-text` + `tiny-skia`                                                            | Растеризация субтитров/плашек в `wgpu::Texture`                                                                                   |
| Данные         | `serde`, `serde_json`                                                                  | `.kerframe.json`, команды, темы, настройки                                                                                        |
| Диалоги файлов | `rfd` (асинхронный API)                                                                | Нативные диалоги `Open`/`Save As`/`Relink Missing Media`/`l3_cache_dir`/`Export Still Frame`/путь экспорта; не блокируют UI-поток |
| MCP            | `rmcp`                                                                                 | Локальный сервер и async trait `McpHost`                                                                                          |
| Асинхронность  | `tokio`, `rayon`, OS-треды                                                             | Фоновые задачи, IPC/MCP, декод, DSP, экспорт                                                                                      |
| Диагностика    | `tracing`, `tracing-appender`, `directories`                                           | Ротация логов по сессиям, стартовый баннер, `kerframe doctor`, crash-recovery                                                     |
| Аллокатор      | `mimalloc` (в `kerframe-cli`)                                                          | Снижение фрагментации и page-fault на 4K-потоках                                                                                  |

### GPU-бэкенды редактора

Для окна и превью редактор по умолчанию создаёт `wgpu::Instance` с одним бэкендом: Vulkan на Linux работает без инициализации EGL, DX12 на Windows — без загрузки Vulkan-слоёв.

| Платформа             | Основной бэкенд | При ошибке инициализации                                                                                                                                                                |
| :-------------------- | :-------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS                 | Metal           | Редактор сообщает об ошибке без повторной попытки.                                                                                                                                      |
| Windows               | DX12            | Редактор создаёт отдельный `wgpu::Instance` с Vulkan и заново выбирает совместимый с окном адаптер.                                                                                     |
| Linux (Wayland и X11) | Vulkan          | Редактор пишет диагностику в лог. Для ручной проверки OpenGL ES доступен запуск `WGPU_BACKEND=gl make editor`. На NVIDIA под Wayland освобождение EGL при выходе может вызвать SIGSEGV. |

Переменная `WGPU_BACKEND` задаёт список бэкендов вместо платформенных настроек и отключает автоматическую повторную попытку. Если выбран программный адаптер (`wgpu::DeviceType::Cpu`), редактор пишет в лог предупреждение `WARN` с именем адаптера и бэкендом.

## 4. Workspace DAG и проводка крейтов

Граф крейтов ацикличен; нарушение зависимостей запрещено.

### 4.1 Структура

```text
kerframe/
├── AGENTS.md
├── Cargo.toml
├── LICENSE                  # MIT
├── README.md
├── assets/
│   ├── fonts/               # Встроенные шрифты (DESIGN_SYSTEM.md §1)
│   └── themes/              # Встроенные JSON-темы
├── scripts/
│   ├── check-ui.awk             # границы модулей kerframe-ui
│   ├── ffmpeg8_rpath.rs         # общий build.rs-хелпер link-search/rpath для Linux-таргета
│   ├── pkg-config-ffmpeg8.sh    # маршрутизация pkg-config на локальный FFmpeg 8.x (Linux/macOS)
│   ├── setup-ffmpeg-linux.sh    # pinned LGPL shared FFmpeg 8.x для Linux x64
│   └── setup-ffmpeg-win.ps1     # pinned LGPL shared FFmpeg 8.x для Windows x64
├── vendor/
│   ├── iced_graphics/           # локальный патч шрифтовой БД cosmic_text
│   ├── iced_wgpu/               # локальный патч DeviceFactory и выбора адаптера
│   └── bindgen/                 # shim bindgen 0.73.2 для rusty_ffmpeg 0.16.7 (слот 0.71.x)
├── docs/
└── crates/
    ├── kerframe-core/       # Project, таймлайн, Transaction, Undo/Redo, pure JSON, runtime DTOs
    ├── kerframe-media/      # rsmpeg: декод/probe/энкодер/муксер, HW, кэш, .peaks, прокси
    ├── kerframe-render/     # wgpu-композитор, шейдеры, текст, GPU primitive outputs
    ├── kerframe-audio/      # f32 DSP-микшер, rubato, cpal playback, offline-микс
    ├── kerframe-session/    # persistence/recovery, автосохранение, импорт, превью, still-frame, экспорт, каналы управления
    ├── kerframe-design/     # темы, стили, шрифты, общие виджеты и их WGSL
    ├── kerframe-ui/         # Iced GUI, панели, диалоги, App, WGSL плеера и таймлайна
    ├── kerframe-mcp/        # rmcp-сервер + async trait McpHost
    └── kerframe-cli/        # бинарник kerframe, запуск редактора, CLI и реализация McpHost
```

### 4.2 Матрица зависимостей

Стрелка обозначает прямую зависимость внутри workspace. `make check-dag` сверяет состав workspace и проверяет дерево обычных зависимостей с `--all-features`.

- `kerframe-core` → нет внутренних зависимостей (0 GPU / FFmpeg / Iced / MCP); модель, транзакции, JSON-сериализация и сериализуемые DTO без файлового I/O.
- `kerframe-media` → `kerframe-core`.
- `kerframe-audio` → `kerframe-core`.
- `kerframe-render` → `kerframe-core` (без `kerframe-media`/FFmpeg).
- `kerframe-mcp` → только `kerframe-core` (+ `rmcp`/`tokio`/`serde`; без GPU, FFmpeg, Iced, audio, UI).
- `kerframe-session` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`.
- `kerframe-design` → нет внутренних зависимостей.
- `kerframe-ui` → `kerframe-core`, `kerframe-render`, `kerframe-session`, `kerframe-design` (прямые `kerframe-media`/`kerframe-audio` запрещены).
- `kerframe-cli` → `kerframe-core`, `kerframe-media`, `kerframe-audio`, `kerframe-render`, `kerframe-session`, `kerframe-ui`, `kerframe-mcp`.

### 4.3 Правила границ

- `kerframe-core` — чистые данные, валидация, транзакции, сериализуемые DTO и FFI-независимый контракт кадров (`FrameMeta`/`VideoFrame`/`FramePayload`/`FrameProvider` с `FrameError`); файловый I/O, persistence и recovery живут в `kerframe-session`. `ProjectEngine::apply` I/O не выполняет.
- Весь FFI для `rsmpeg`/FFmpeg и `MediaError` изолированы в `kerframe-media`. `kerframe-render` получает `VideoFrame`/`FramePayload` из `kerframe-core`; `kerframe-audio` получает готовые `f32` PCM-блоки.
- `kerframe-render` и `kerframe-audio` не зависят друг от друга: в превью их связывают `ProjectSnapshot` и `playhead_us`, в экспорте — `AudioSampleSource`-адаптер.
- `kerframe-session` предоставляет сервисы без GUI. В дереве зависимостей запрещены `iced*`, `kerframe-design`, `kerframe-ui`, `kerframe-mcp`, `rmcp`, `rfd`, `clap` и `anyhow`.
- `kerframe-design` поставляет общие виджеты, стили и темы без зависимостей от `kerframe-*`. CLI получает дизайн-систему через UI.
- `kerframe-ui` не зависит от `kerframe-cli`, `kerframe-mcp` и `rmcp`. Внутренние уровни и правила импорта описаны в [AGENTS.md](../AGENTS.md).
- Единственный бинарник — `kerframe` в `kerframe-cli`; библиотечные крейты не содержат `main`.

### 4.4 `McpHost` и оркестрация экспорта

- **Общие DTO (`kerframe-core`):** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo` (модуль `export`), `AudioPeaks` и контракт кадров (`FrameMeta`/`VideoFrame`/`FramePayload`/`FrameProvider`/`FrameError`, модуль `frames`), `AppSettings`/`HardwareSettings` (модуль `settings`), `TelemetryStore`/`TelemetrySnapshot` (модуль `telemetry`). Поля — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7.
- **MCP:** в режиме редактора `kerframe-cli` запускает `kerframe_mcp::start_server` в фоновой задаче Tokio. `GuiMcpHost` реализует `McpHost` и передаёт запросы через `kerframe_session::control::Bridge` в управляющий контур UI. Он владеет `ProjectEngine` и применяет транзакции с `EditSource::Agent`. Контракт headless-режима и каналов описан в [MCP_SPEC.md](MCP_SPEC.md) §1.
- **Экспорт:** `kerframe-session::export` определяет `AudioSampleSource` (блоки `f32` PCM в частоте/канальности проекта) и владеет развязанным 3-стадийным циклом `Decode → GPU Composite → Encode + Mux` (`kerframe_session::export::native`), который вызывает `MediaEncoder` из `kerframe-media` и `Compositor` из `kerframe-render`, после чего сводит видео/PCM в контейнер. `kerframe_session::ExportService` создаёт адаптер над offline-микшером `kerframe-audio`, собирает зависимости, запускает/отменяет задачу и прокидывает `ExportStatus` в UI и MCP.
- **GUI-экспорт:** `kerframe-cli` создаёт `ExportService` и передаёт редактору `kerframe_session::ExportBridge`. UI публикует `ExportProjectSnapshot`, отправляет `ExportCommand` по каналу `mpsc` и получает события `ExportStatus`.

## 5. Технические контракты

### 5.1 `wgpu`, `iced_wgpu` и GPU-контекст рендера

- **Версия и GPU-контекст:** версия `wgpu` из `[workspace.dependencies]` совпадает с `iced_wgpu`. В GUI локальный патч `vendor/iced_wgpu` (`iced_wgpu 0.14`, pinned к `wgpu 27`) после создания окна выбирает surface-совместимый `Adapter` по `settings.json.hardware.gpu_adapter` (`DESIGN_SYSTEM.md` 3) и вызывает `DeviceFactory` из `kerframe-render`, создающую единые `wgpu::Device`/`Queue`. Локальный патч `vendor/iced_graphics` держит шрифтовую БД `cosmic_text` без сканирования системных шрифтов на старте (загрузка в фоновом потоке). UI, `Compositor`, `PreviewRenderer` и MCP-рендер работают на одном устройстве и очереди; кадр превью передаётся в `PlayerPrimitive` как `wgpu::TextureView` без копий. Отдельный изолированный `GpuContext` создаётся на время фонового экспорта; headless CLI/MCP и golden-frame тесты используют один контекст. Политика выбора адаптера, лимиты и HAL-контракты — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Превью:** `PreviewRenderer`-воркер владеет `Compositor`, кэшами и 4-слотовым GPU-кольцом; в playback рендерит к `next_vsync_us`, `Primitive::prepare()` забирает готовый кадр и ставит latest-wins `PreviewRequest` в паузе/скраббинге; `BackgroundPacer` ограничивает фоновые GPU-задачи. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1.
- **Экспорт и `render_*`:** фоновый экспорт идёт на изолированном `GpuContext`, создаваемом на время задачи. `render_frame`/`render_frames_batch`/`render_contact_sheet` работают на UI-контексте (в headless — на единственном контексте) в `quality_tier = HighQuality`, координируются с экспортом через `ResourceBroker` и обслуживаются с per-frame yield; каждый фоновый рендер (`render_*`, `export_still_frame`) использует отдельный `Compositor` с собственными `work_texture` и staging-пулом. Ограничения `max_width`/`tile_width` и лимиты `times_us` — [`MCP_SPEC.md`](MCP_SPEC.md) 2.
- **GPU-ресурсы и zero-copy:** `FramePayload::Gpu(ExternalSurface)` в `kerframe-core` несёт FFI-free дескриптор `{ format, width, height, handle_id: u64 }`; нативный ресурс (`OwnedAvFrame`, fence/semaphore/shared event) удерживается в `kerframe-media`/`kerframe-render` до `PollType::WaitForSubmissionIndex`/`on_submitted_work_done`. Для UI-превью decode fence ожидается в фоновом потоке декодера до публикации `ExternalSurface`; на изолированном экспортном контексте допустим GPU-side wait. Платформенные пути, HAL-требования и пересоздание HW-сессии VideoToolbox — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.3.
- **Пайплайн и ресурсы:** `Compositor` собирает `RenderDag` (`SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment`) в `Composite(BaseVideoStack, OverlayStack)`, разрешает `FramePtsIndex` до декодера, выполняет occlusion culling и компилирует `Vec<RenderPassOp>` с `Transient Texture Pool`; простой непрозрачный кадр может идти через 1-слойный `YUV → YUV` fast path. `ResourceBroker` — конкретная потокобезопасная структура в `kerframe-core`: координирует HW-сессии декода/энкода, `VramBudget` (DPB + телеметрия ОС), `IoBudget` и закрывает HW-сессии превью при старте экспорта. Бюджеты L1/L2/L3, UMA-пул и формат кэшей — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 5.
- **Единый рендер и ошибки:** превью, экспорт и MCP-рендер используют общий `Compositor` и шейдеры и совпадают в пределах golden-frame допусков. На Windows экспорт идёт только через `wgpu DX12`: нативный `AV_PIX_FMT_D3D12` либо один Shared NT Handle на финальном кольце 3–4 `NV12`/`P010`-текстур (промежуточные `Rgba16Float` остаются в DX12 с DCC), иначе pinned staging; macOS/Linux — Tier 1/2 (`MEDIA_AND_RENDER.md` 2.3). При `DeviceLost` на UI-контексте GPU callback сохраняет событие и будит подписчиков; однократный handler пишет recovery-дамп и запускает контролируемый перезапуск окна без restart-loop; потеря экспортного `GpuContext` затрагивает только текущую задачу. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1.

### 5.2 `rsmpeg`, FFmpeg и лицензирование

- **Медиа-бэкенд:** `rsmpeg 0.18` / FFmpeg 8.x (`rusty_ffmpeg 0.16.7+ffmpeg.8`, FFmpeg 9.x не линкуется). Probe, автодетект энкодеров, декод, энкодер/муксер, прокси и Fast Lossless remux выполняются через API FFmpeg; `ffmpeg`/`ffprobe` CLI не являются зависимостью релиза.
- **Биндинги:** `rusty_ffmpeg 0.16.7+ffmpeg.8` требует `bindgen ^0.71`, но `bindgen 0.71` с `libclang 23` генерирует непрозрачные FFmpeg-структуры (`AVFormatContext`, `AVBitStreamFilter`); в `[patch.crates-io]` подключён `vendor/bindgen` (версия `0.71.1`, реэкспорт `bindgen 0.73.2`), поэтому биндинги генерируются из заголовков установленного FFmpeg на каждой ОС. Нужны `libclang`/`clang` для bindgen и заголовки/библиотеки FFmpeg 8.x.
- **Линковка:** динамическая к локальному FFmpeg 8.x через `pkg-config` на Linux/macOS; `.cargo/config.toml` направляет `pkg-config` через `scripts/pkg-config-ffmpeg8.sh` на `FFMPEG8_PREFIX`, `~/.local/share/kerframe/ffmpeg8`, `/opt/ffmpeg8` или Homebrew `ffmpeg@8`. `scripts/setup-ffmpeg-linux.sh` ставит pinned LGPL shared FFmpeg 8.x в `~/.local/share/kerframe/ffmpeg8`, проверяет SHA-256/артефакты и переписывает `prefix=` в `.pc`; `scripts/setup-ffmpeg-win.ps1` делает то же для Windows x64 и настраивает `FFMPEG_LIBS_DIR`, `FFMPEG_INCLUDE_DIR`, `FFMPEG_LINK_MODE=dynamic`. `Makefile` экспортирует `PKG_CONFIG_PATH`/`PATH` и на Linux `LD_LIBRARY_PATH`. На Linux сборочные скрипты `kerframe-media`, `kerframe-session`, `kerframe-ui` и `kerframe-cli` подключают `scripts/ffmpeg8_rpath.rs` и добавляют `rustc-link-search=native=<libdir>` и dev-`rpath` на `libdir` FFmpeg 8 (при `KERFRAME_RELEASE_BUILD=1` — `$ORIGIN/lib`), чтобы `-L /usr/lib` от других pkg-config зависимостей не выбирал системный FFmpeg 9. Нужны `pkg-config` и заголовки/библиотеки FFmpeg 8.x.
- **Опции энкодера:** CLI принимает пары `--ffmpeg-arg -имя --ffmpeg-arg значение` и `--encoder-option имя=значение`. При совпадении ключей после удаления ведущего дефиса и суффикса `:v` приоритет имеет `--encoder-option`. Дополнительные параметры передаются через `ExportConfig.encoder_options: BTreeMap<String, String>` в `AVDictionary` (`av_opt_set` при открытии кодека/контейнера). Остаток нераспознанных ключей после `avcodec_open2`/`avformat_write_header` логируется как `WARN`, а для внутренних опций `MediaEncoder` отклоняется тестом.
- **Лицензия:** исходный код и документация — MIT (`LICENSE`). Официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (HW-энкодеры NVENC/AMF/QSV/VideoToolbox/VAAPI и software `libopenh264`/`libsvtav1`); `libx264`/`libx265` в них отсутствуют. GPLv3-сборка FFmpeg допустима только локально при соблюдении GPLv3 для этой сборки.
- **Безопасность FFI:** размеры кадра ограничиваются (`max_pixels = 16384 * 16384`), проверяются `linesize`/указатели, повреждённый кадр (`AV_FRAME_FLAG_CORRUPT`) логируется; `AV_EF_EXPLODE` в продакшн-декодерах не используется, один `AVCodecContext` не разделяется между потоками; опасные пробы HW-кодеков/энкодеров и импорт битых файлов выполняются в self-spawn процессе `kerframe --internal-*` (детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.2 и 4).

### 5.3 Система координат и масштабирование

- **База:** нормализованные координаты относительно центра холста: `(0, 0)` — центр, `(-1, -1)` — левый верхний угол видимого холста, `(+1, +1)` — правый нижний, `+x` вправо, `+y` вниз. `position` не ограничивается и может выходить за `[-1; 1]`.
- **Якорь (`anchor`):** доли `[0.0; 1.0]` локальных границ слоя; по умолчанию `(0.5, 0.5)`.
- **Кроп (`crop`):** доли `[0.0; 1.0]` для сторон нетрансформированного логического слоя; сумма противоположных сторон `< 1.0`.
- **Масштаб и посадка:** `scale = 1.0` — 100%; `fit: Contain` (по умолчанию, вписывание без искажения с полями) или `Cover` (заполнение холста без искажения с обрезкой краёв). Логический размер слоя определяется геометрией исходника и холста и не зависит от разрешения прокси/превью.
- Рендерер пересчитывает нормализованные величины в пиксели конкретного фреймбуфера; смена превью, прокси, холста (`16:9 → 9:16`) не переписывает координаты, кропы и кейфреймы.

### 5.4 Цвет и альфа

- **Рабочее пространство композитора:** `Rgba16Float`, linear light, premultiplied alpha. 1-слойный YUV→YUV fast path ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2) обходит `work_texture`/`Rgba16Float` для простого непрозрачного кадра и даёт эквивалентный результат в golden-frame тестах. Ограничение линейных значений и замена `Inf`/`NaN` — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Грейд и `.cube` LUT:** `Exposure` и `White Balance` (`temperature`/`tint`) считаются в linear light. `Contrast`, `Saturation`, `Lift`/`Gamma`/`Gain` и 3D LUT — display-referred операции: `linear → working-gamma (sRGB/BT.709 или PQ/HLG) → apply → linear`; порядок `Exposure → White Balance → Contrast → LGG → Saturation → LUT`, contrast вокруг pivot `0.5`, LGG `pow(max(in * gain + lift, 0), 1 / gamma)`. `.cube` применяется в своём domain, `DOMAIN_MIN`/`DOMAIN_MAX` ограничиваются; отсутствующий LUT даёт identity. Полупрозрачный слой проходит `unpremultiply → цепочка → re-premultiply`; `ChromaKey` переводит unpremultiplied цвет через sRGB OETF в BT.709 `Y'CbCr`. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.
- **Вход и выход:** матрица по метаданным (`BT.709` HD, `BT.601` SD, `BT.2020`, `Display P3` → `BT.709`), диапазон `Limited`/`Full`, transfer (sRGB EOTF, PQ EOTF, BT.2100 HLG inverse OETF + OOTF); `P010` — `sample << 6` без CPU-нормализации; хрома со смещением `AVFrame.chroma_location`; `logical_dims`/`crop_origin`/`uv_clamp_min`/`uv_clamp_max` передаются явно. Выход — display-referred sRGB OETF, BT.709 `Y'CbCr`, Limited range и NCLC-теги для совпадения тона с системным проигрывателем macOS (`sRGB 1-13-1`, QuickTime-вариант `1-1-1` только с компенсацией gamma shift). Детали форматов, Tier 1/2/3 и IGN-дизеринга — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1–2.2.
- **Альфа и macOS Display P3:** композит для YUV сводится в непрозрачный кадр, `RGBA8` экспорт возвращает straight alpha с порогом `a > 1/512`; превью-слот `Rgba8UnormSrgb` хранит sRGB-кодированный линейный premultiplied RGB. На macOS дисплеи работают в P3; `CAMetalLayer` окна превью явно использует `sRGB`, иначе цвета выглядят перенасыщенными относительно экспорта. Настройка выполняется хуком `surface_ready` в `iced_wgpu` до первого кадра и повторяется через `iced::window::run`.

### 5.5 Потоки, владение и A/V sync

- **Владелец состояния:** `ProjectEngine` живёт в единственном управляющем контуре (`kerframe-ui` или headless `kerframe-cli`) и монопольно владеет `Project`, `Undo/Redo` и `revision`. После `apply` публикуется `Arc<ProjectSnapshot>` и `ProjectEvent`; подписчики работают только со снэпшотами. `Project` и `Undo/Redo` используют структурное разделение (`Arc<Track>`/`Arc<Asset>`/`Arc<Clip>`), лимит истории 200 шагов. Контракт — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 4.2–4.3.
- **Декод и экспорт:** `VideoFrame { meta, payload }` содержит `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; видеослои превью декодирует `MediaScheduler`, аудио/миниатюры/прокси имеют отдельные очереди, лимиты координирует `ResourceBroker` (§5.1). Экспорт идёт на изолированном `GpuContext` 3-стадийным конвейером `Decode → GPU Composite → Encode + Mux`; детали стадий, LUFS Pass 1/2 и readback — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1 и 2.1.
- **Аудио и мастер-клок:** `kerframe-audio` наполняет lock-free `rtrb`; `cpal` callback только читает сэмплы и публикует inline `Seqlock<ClockState>` (`Copy`-структура в статической памяти, без `Arc`/аллокаций/мьютексов/syscalls/логирования). Публикация арбитрируется CAS-захватом write-guard; позиция интерполируется между колбэками по монотонным часам с вычетом задержки вывода. Поля `ClockState`, формула `playhead_us`, `DevicePlayback`, `ReconfigureAudio` и reconnect — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 3.
- **Каналы:** `crossbeam-channel`/`flume` для медиа-воркеров, `rtrb` для аудио-callback, `tokio::sync::mpsc` для IPC/MCP и управления.
- **Время и PTS:** потоки контейнера нормализуются к общей базе, PTS сводятся в микросекунды; выбор кадра для CFR/VFR — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 2.1–2.2. `FramePtsIndex` строится из `moov`-атома MP4/MOV или лениво из заголовков пакетов с кэшем `.ptsidx` (детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.1).

### 5.6 Версионирование `.kerframe.json` и ассеты

- `"schema_version": 1` требуется для проекта и тем. Добавление необязательных полей в рамках `schema_version: 1` допустимо; ломающие изменения увеличивают версию. Неизвестные необязательные поля игнорируются.
- Пути к ассетам: `relative_path` относительно каталога `.kerframe.json` + `fallback_absolute_path`. Отсутствующий файл даёт runtime-статус `MissingMedia` (не сериализуется), рендерится детерминированная заглушка, доступна команда `RelinkAsset`.
- Некорректный JSON/версия дают явную ошибку загрузки без потери существующего состояния. Детали — [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

### 5.7 Ошибки, диагностика, линты и тесты

- **Ошибки:** `thiserror` во всех библиотечных крейтах, включая `kerframe-session` и `kerframe-design`, `anyhow` только в `kerframe-cli`. Паники и `unwrap()`/`expect()` запрещены в парсинге, декодере, медиа-путях и пользовательских JSON/темах; ошибки возвращаются типизированными.
- **Инварианты состояния:** UI-состояние сессии, временные preview-переопределения и производные кэши не входят в `Project`, `Undo/Redo` и `revision`.
- **Логи и устойчивость:** настройка сессии, диагностика и восстановление описаны в [MEDIA_AND_RENDER.md, §4](MEDIA_AND_RENDER.md).
- **Линты и гейты:** `clippy::all` как ошибки; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Тесты:** матрица тестов по подсистемам — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 6, [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4, [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2; кросс-платформенная валидация `kerframe-render` (Tier 1 `texture_storage_2d`, Tier 2 GPU planar copy, Tier 3 `array<u32>` readback) выполняется в CI на DX12 (`WARP`), Vulkan (`llvmpipe`) и Metal; golden-frame тесты — в `MEDIA_AND_RENDER.md` 2.4.

### 5.8 Производительность и бенчмарки

- **Команда `kerframe bench`:** синтетический прогон `--synthetic` (1080p/4K по стадиям `decode`, `composite`, `output`, `encode` с p50/p95/p99 и пометкой о последовательном замере стадий) и реальный `--input <file.mp4> --encoder <id> --pipelined` (wall-clock FPS, seek'и, PCIe-копии, `finalize`). При debug build выводится `WARNING: debug build`; автодетект энкодеров выполняется один раз на запуск. Детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.4.
- **Критерии оптимизаций:** перед оптимизацией на целевом железе фиксируются p50/p95/p99 по всем стадиям для 1080p и 4K. Если `decode` или `encode` доминируют, оптимизация `composite` (tile-fused, L3 Render Cache, параллельный экспорт) не внедряется. Любая оптимизация подтверждается цифрами до/после.
- **Интерактивный UI:** окно использует `PresentMode::Fifo`; в простое без ввода `request_redraw()` не вызывается (0 FPS). `CursorMoved` обрабатывается локально и коалесцируется до одного пересчёта за `RedrawRequested`; текстовые счётчики статус-бара обновляются 2–4 раза в секунду. Бюджет кадра для HUD и `Telemetry Drawer` вычисляется как `1_000_000 / refresh_hz`. Playhead, таймкод и VU-метры обновляются через `RedrawRequested` без `Tick`/`Message`; `App::view()` не пересобирается на каждом кадре дисплея. Детали — [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 2.2 и 4.
- **Таймлайн и GPU-примитивы:** двухслойный `Canvas` с `partition_point` по видимому диапазону; вейвформы и filmstrip рисуются GPU `iced_wgpu::shader::Primitive` на UI-устройстве. `ThumbnailAtlas` 2048×2048 с тайлами 160×90 и буферами `.peaks` не требуют CPU-растеризации. Метрики backend, путь zero-copy/fallback, число PCIe-копий, hit-rate кэшей, занятость `VramBudget`/HW-сессий и тайминги стадий доступны в HUD и диагностике.

## 6. Связанные документы

- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
