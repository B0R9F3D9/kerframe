# Kerframe — Архитектура и технические контракты

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над Cargo workspace и любым крейтом. Детали модели данных — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md), медиа/рендера — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), UI — в [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), MCP — в [`MCP_SPEC.md`](MCP_SPEC.md), порядок работ — в [`ROADMAP.md`](ROADMAP.md).

---

## 1. Продукт и границы

**Kerframe** — быстрый кроссплатформенный десктопный NLE на нативном Rust для повседневного монтажа (YouTube, геймплей, шортсы), спроектированный одновременно для человека (GUI) и ИИ-агента (MCP) на едином таймлайне. UX-ориентир — Zed Editor: высокая плотность информации, строгая геометрия, прозрачная телеметрия стека рендера.

### Принципы

1. **Единое пространство человек + агент:** все правки из UI и MCP проходят через `ProjectEngine::apply(Transaction)` с общей историей `Undo/Redo`.
2. **Один процесс = один проект:** несколько проектов открываются независимыми экземплярами `kerframe`.
3. **100% WYSIWYG:** превью, экспорт и `render_frame` используют один GPU-композитор и общие шейдеры.
4. **Прозрачность:** пользователь видит GPU-бэкенд, декодер, энкодер, VRAM-кэш, тайминги стадий и ETA.
5. **Нативный Rust UI и движок:** `iced` + `wgpu` + `rsmpeg` + `cpal`, без веб-слоя.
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
| GUI | `iced` 0.14+ (`iced_wgpu`) | Интерфейс, двухслойный `Canvas` таймлайна, zero-copy `shader::Primitive` плеера |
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
- `kerframe-audio` → `kerframe-core`, `kerframe-media`.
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

### 5.1 `wgpu`, `iced_wgpu` и offscreen-устройство

- Единая версия `wgpu` из `[workspace.dependencies]` строго под `iced_wgpu`; обновление `iced`/`wgpu` требует проверки `cargo tree` и единой мажорной версии.
- `iced_wgpu` отдаёт `Device`/`Queue` только внутри рендер-коллбэков `shader::Primitive`. Эти объекты используются для превью; фоновый экспорт, `render_frame` и headless/golden-тесты работают на отдельном offscreen-устройстве `wgpu::Device` на том же адаптере/бэкенде.
- Создание offscreen-устройства изолировано в единственной фабрике `GpuContext::new_offscreen()` (в `kerframe-render`); `Compositor` и вызывающие стороны не создают `wgpu::Device` самостоятельно. Безопасный `Adapter::request_device` не запрашивает сырые Vulkan-расширения/DX12 heap flags: для zero-copy фабрика получает отдельную `wgpu::hal`-ветку (`wgpu_hal` + `create_device_from_hal`), подменяемую в одном месте.
- WYSIWYG гарантируется общим `Compositor`, шейдерами и цветовым пайплайном (5.4), а не общим `Device`; превью и offscreen-рендер на одном адаптере совпадают в пределах golden-frame допусков.
- Ошибки `wgpu` (`on_uncaptured_error`, `set_device_lost_callback`, error scopes) обрабатываются без паники: при потере устройства `GpuContext` пересоздаётся, VRAM-кэши сбрасываются, проект сохраняется.

### 5.2 `rsmpeg`, FFmpeg и лицензирование

- **Единственный медиа-бэкенд — `rsmpeg 0.18` / FFmpeg 8.x** (`rusty_ffmpeg 0.16.7+ffmpeg.8`, FFmpeg 9.x не линкуется). Probe, автодетект энкодеров, декод, энкодер/муксер, прокси и Fast Lossless remux выполняются через API FFmpeg; `ffmpeg`/`ffprobe` CLI не являются обязательной зависимостью релиза.
- **Линковка:** динамическая к локальному FFmpeg 8.x через `pkg-config` (`PKG_CONFIG_PATH`) на Linux/macOS; на Windows — `FFMPEG_LIBS_DIR`, `FFMPEG_INCLUDE_DIR`, `FFMPEG_LINK_MODE=dynamic` (скрипт `scripts/setup-ffmpeg-win.ps1` ставит pinned LGPL shared FFmpeg 8.x, проверяет SHA-256 и артефакты). Нужны `libclang` для `bindgen` и заголовки FFmpeg 8.x; `Makefile` подхватывает Homebrew `ffmpeg@8`.
- **Опции энкодера:** дополнительные параметры передаются через `ExportConfig.encoder_options: BTreeMap<String, String>` в `AVDictionary` (`av_opt_set` при открытии кодека/контейнера).
- **Лицензия:** исходный код и документация — MIT (`LICENSE`). Официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (HW-энкодеры NVENC/AMF/QSV/VideoToolbox/VAAPI и software `libopenh264`/`libsvtav1`); `libx264`/`libx265` в них отсутствуют. GPLv3-сборка FFmpeg допустима только локально при соблюдении GPLv3 для этой сборки.
- **Безопасность FFI:** размеры кадра ограничиваются (≤ 16384×16384), проверяются `linesize`/указатели и ошибки декода (`AV_EF_EXPLODE`), один `AVCodecContext` не разделяется между потоками; опасные пробы HW-кодеков/энкодеров и импорт битых файлов выполняются в self-spawn процессе `kerframe --internal-*` (детали — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.2 и 4).

### 5.3 Система координат и масштабирование

- **База:** нормализованные координаты относительно центра холста: `(0, 0)` — центр, `(-1, -1)` — левый верхний угол видимого холста, `(+1, +1)` — правый нижний, `+x` вправо, `+y` вниз. `position` не клампится и может выходить за `[-1; 1]`.
- **Якорь (`anchor`):** доли `[0.0; 1.0]` локальных границ слоя; по умолчанию `(0.5, 0.5)`.
- **Кроп (`crop`):** доли `[0.0; 1.0]` для сторон нетрансформированного логического слоя; сумма противоположных сторон `< 1.0`.
- **Масштаб и посадка:** `scale = 1.0` — 100%; `fit: Contain` (по умолчанию, вписывание без искажения с полями) или `Cover` (заполнение холста без искажения с обрезкой краёв). Логический размер слоя определяется геометрией исходника и холста и не зависит от разрешения прокси/превью.
- Рендерер пересчитывает нормализованные величины в пиксели конкретного фреймбуфера; смена превью, прокси, холста (`16:9 → 9:16`) не переписывает координаты, кропы и кейфреймы.

### 5.4 Цвет и альфа

- **Рабочее пространство композитора:** `Rgba16Float`, linear light, premultiplied alpha. Все проходы работают в нём; single-pass fast path для простого непрозрачного кадра может обходить `work_texture`, но обязан давать эквивалентный результат в golden-frame тестах.
- **Вход:** конвертация по метаданным потока — матрица `BT.709` (HD) / `BT.601` (SD), диапазон `Limited`/`Full`, transfer: SDR использует точный sRGB EOTF; `Smpte2084` — PQ EOTF (100 нит = 1.0 SDR white); `Hlg` — BT.2100 HLG inverse OETF + luminance-based OOTF. `P010` передаётся MSB-aligned словами `sample << 6` без CPU-нормализации. Хрома апсемплится билинейно с `AVCHROMA_LOC_LEFT`.
- **Выход:** display-referred sRGB OETF; BT.709-матрица `Y'CbCr`; Limited range (8-bit 16..235/16..240, 10-bit 64..940/64..960). GPU entry points: `RGBA8`; `NV12`/`P010LE` для HW-энкодеров; `yuv420p10le` для software 10-bit; planar `yuv420p` для 8-bit software (`libopenh264`) получается разложением `NV12` в U/V-плоскости `AVFrame` при readback. Детерминированный IGN-дизеринг ±0.495 LSB; точные ограниченные коды black/white/neutral сохраняются. Альфа: композит для YUV сводится в непрозрачный кадр, RGBA8 экспорт возвращает straight alpha с порогом `a > 1/512`.
- **macOS Display P3:** дисплеи Apple работают в P3; для WYSIWYG `CAMetalLayer` окна превью обязан явно использовать `sRGB` цветовое пространство, иначе sRGB-значения выглядят перенасыщенными относительно QuickTime/экспорта.
- Детали шейдеров, форматов и output-пасса — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.2.

### 5.5 Потоки, владение и A/V sync

- **Владелец состояния:** `ProjectEngine` живёт в единственном управляющем контуре (`kerframe-ui` или headless `kerframe-cli`), монопольно владеет `Project`, `Undo/Redo` и `revision`. Прямой доступ воркеров к `Project` и `Arc<Mutex<Project>>` запрещены.
- **Снэпшоты:** после `apply` публикуется иммутабельный `Arc<ProjectSnapshot>` и `ProjectEvent`; подписчики работают только со снэпшотами. `Project` использует структурное разделение (`Arc<Track>`/`Arc<Asset>`), чтобы клон при правке одной дорожки не копировал весь проект; интерактивный drag использует transient preview и коммитит одну транзакцию на `MouseUp` (контракт — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 4.2–4.3).
- **Декод:** `VideoFrame { meta, payload }` с `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; Async Decode Scheduler декодирует параллельно по активным видимым клипам, делает Cut Lookahead (0.5–1.5 с / 4–8 кадров) и latest-wins скраббинг (ключевые кадры при быстром драге, точный кадр на остановке). Лимит потоков декодера: `thread_count = 1` для HW, `2–4` адаптивно для CPU.
- **Экспорт:** развязанный 3-стадийный конвейер с ограниченными очередями (3–4 слота) `Decode` (по потоку на активный трек) → `GPU Composite` (2–3 кадра в полёте) → `Encode + Mux` (`MediaEncoder`); пропускная способность — `max(Decode, GPU, Encode)`. Readback идёт через `PendingReadback::finish_with` сразу в переиспользуемый пул `AVFrame`, без промежуточного `Vec<u8>`.
- **Аудио и мастер-клок:** `kerframe-audio` наполняет lock-free `rtrb`, `cpal` callback только читает сэмплы и пишет `Arc<AtomicI64>` (`playhead_us`); без аллокаций/мьютексов/syscalls/логирования. Выходной ресемплер `project_rate → device_rate`, ошибка/смена устройства переоткрывает `cpal::Stream` с backoff через управляющий поток. Видео и UI выбирают кадр по `playhead_us`; в паузе/скраббинге позицию задаёт управляющий контур.
- **Каналы:** `crossbeam-channel`/`flume` для медиа-воркеров, `rtrb` для аудио-callback, `tokio::sync::mpsc` для IPC/MCP и управления.
- **Время и PTS:** все потоки контейнера нормализуются к общей базе (`format.start_time`, клампинг к `0`, иначе минимальный неотрицательный `start_time`, иначе `0`); `pts_us`/`AudioChunk.start_us` используют эту шкалу. Для VFR выбор кадра и позиция в источнике строятся по реальным PTS (`PTS → кадр`), без накопленного A/V-дрейфа.

### 5.6 Версионирование `.kerframe.json` и ассеты

- `"schema_version": 1` обязателен для проекта и тем. Добавление необязательных полей в рамках `schema_version: 1` допустимо; ломающие изменения увеличивают версию. Неизвестные необязательные поля игнорируются.
- Пути к ассетам: `relative_path` относительно каталога `.kerframe.json` + `fallback_absolute_path`. Отсутствующий файл даёт runtime-статус `MissingMedia` (не сериализуется), проект открывается без паники, рендерится детерминированная заглушка, доступен `Relink Asset`.
- Некорректный JSON/версия дают явную ошибку загрузки без паники и без порчи существующего состояния. Детали — [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

### 5.7 Ошибки, диагностика, линты и тесты

- **Ошибки:** `thiserror` во всех библиотечных крейтах, `anyhow` только в `kerframe-cli`; `unwrap()`/`expect()` запрещены в парсинге, декодере, медиа-путях и пользовательских JSON/темах.
- **Логи и устойчивость:** `tracing` + `tracing-appender` с ротацией `kerframe-<timestamp>.log` (последние 10 запусков) в `directories::ProjectDirs`; в файл `DEBUG` (по `RUST_LOG` — `TRACE`), в stderr `WARN/INFO`. Startup banner (версия/commit, OS/CPU/RAM, GPU/backend/limits, версии FFmpeg, результаты HW-проб, аудиоустройство), `kerframe doctor`/Diagnostic Bundle, panic hook с recovery-дампом и обработка `DeviceLost`/ошибок `cpal` обязательны (контракт — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 4).
- **Линты и гейты:** `clippy::all` как ошибки; обязательны `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Тесты:** `kerframe-core` — транзакции, `Undo/Redo`, кейфреймы, сериализация; `kerframe-render` — golden-frame тесты и экспортный конвейер; `kerframe-media` — VFR/PTS, probe/декодер; `kerframe-audio` — детерминированные offline PCM/DSP. Кросс-платформенная валидация `kerframe-render` (включая алиас storage-биндингов output-пасса) выполняется в CI на DX12 (`WARP`), Vulkan (`llvmpipe`) и Metal.

### 5.8 Производительность и бенчмарки

- **Команда `kerframe bench`** обязательна: синтетический прогон 1080p/4K по стадиям `decode`, `composite`, `output`, `encode` с выводом p50/p95/p99 и FPS. Любая оптимизация подтверждается цифрами до/после.
- **Бюджет превью 1080p @ 50% (GTX 1650S / RTX 2060):** GPU-композитинг `< 2.0 ms`, UI-проход `< 1.5 ms`, холодный старт окна `< 200 ms`. UI-таймлайн использует двухслойный `Canvas` и атомарный `playhead_us`, без пересборки дерева на 60–120 Гц.
- **Экспорт:** пропускная способность `max(Decode, GPU, Encode)`; readback без промежуточных `Vec<u8>`; 4K-трафик VRAM фиксируется в диагностике и снижается кэшем YUV-плоскостей, direct YUV sampling и single-pass экспортом (цель — 50–90%).
- **Zero-copy:** на поддерживаемом GPU активен нативный путь (`VideoToolbox → IOSurface → Metal`, `D3D12VA → DX12`, `Vulkan Video → Vulkan`), RAM-fallback эквивалентен по результату; метрики (backend, путь, число PCIe-копий, hit-rate кэшей, тайминги стадий) доступны в HUD и диагностике.

---

## 6. Связанные документы

- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo`.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — декодер, шейдеры, экспорт, аудио, диагностика и FFI-устойчивость.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — `Shadcn Zinc`, `ThemeTokens`, компоновка, HUD, окно экспорта.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-транспорт, `McpHost`, инструменты.
- [`ROADMAP.md`](ROADMAP.md) — фазы, чеклисты и Definition of Done.
