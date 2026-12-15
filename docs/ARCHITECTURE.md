# Kerframe — Архитектура и технические контракты

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над Cargo workspace, `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio`, `kerframe-ui`, `kerframe-mcp` и `kerframe-cli`.
>
> Документ фиксирует видение продукта, стек, границы крейтов и инженерные контракты, которые обязаны соблюдаться до написания первой строки кода. Детали модели данных — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md), медиа и рендера — в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), UI — в [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), MCP — в [`MCP_SPEC.md`](MCP_SPEC.md), порядок работ — в [`ROADMAP.md`](ROADMAP.md).

---

## 1. Видение продукта и границы скоупа

### 1.1. Цель

Создать **Kerframe** — быстрый, отзывчивый, кроссплатформенный десктопный видеоредактор (NLE) по принципу Парето (20% ключевых функций, закрывающих 80% реального монтажа), спроектированный одновременно для **человека (GUI)** и **ИИ-агента (MCP)** в едином рабочем пространстве.

**Позиционирование:** нативный, агент-ориентированный NLE с отзывчивостью и строгостью современного редактора кода (UX-ориентир — Zed Editor), без визуальной перегрузки и веб-прослоек.

### 1.2. Ключевые принципы

1. **Единое пространство человек + агент:** нет отдельных «режимов» или вкладок для агента. Человек и агент редактируют один и тот же таймлайн; любое действие (и от кнопки UI, и от MCP-вызова) проходит через единую шину атомарных транзакций (`Undo/Redo`).
2. **Один процесс = один проект:** мультипроектность внутри одного окна не реализуется. Работа с несколькими проектами решается запуском нескольких независимых экземпляров процесса (у каждого свой пул потоков, память, GUI и порт MCP).
3. **100% WYSIWYG (Preview == Export):** превью в окне и финальный рендер используют один и тот же GPU-композитор на `wgpu` (WGSL; WESL-компоновка подключается в Фазе 4).
4. **Техническая прозрачность:** пользователь видит и контролирует стек рендера (GPU backend, декодер, энкодер, разрешение превью, VRAM-кэш, точное время кадра по стадиям, реальный ETA и итоговые флаги кодирования).
5. **Нативная производительность:** ноль веб-технологий (без Electron, WebView, JS/HTML).
6. **IDE-grade UI и темизация:** строгий серо-чёрный `shadcn`-стиль по умолчанию (`Shadcn Zinc`), управление через Command Palette (`Ctrl+K`) и полноценная движковая смена тем через JSON (уровня Zed / VS Code: `Catppuccin`, `Tokyo Night`, `Gruvbox`, пользовательские темы).

### 1.3. Строгие Non-Goals (НЕ реализовывать)

Агенту **запрещено** добавлять или закладывать архитектуру под следующие функции:

- Захват экрана, вебкамеры или системного звука.
- Встроенный OCR, встроенный Whisper / ASR (транскрибация делается внешними CLI/сервисами, редактор только импортирует `.srt`/`.ass`/JSON).
- Встроенная генерация голоса / дубляж / локальные ML-модели.
- Встроенный 3D-движок (3D-графика из Blender импортируется как обычное видео с альфа-каналом или секвенция PNG).
- Повторение 100% функций Vegas Pro / After Effects / DaVinci Fusion (сложные нодовые композиторы, 3D-трекинг камеры и т.д.).

---

## 2. Целевые платформы и железо

- **Приоритет 1 (основная платформа):** Windows 10 / 11 (x86_64) с дискретными потребительскими GPU (NVIDIA GTX 1650S / RTX 2060 / 3050 Ti / 40xx / 5060, AMD Radeon RX, Intel Arc). Графический API: `DX12` / `Vulkan`.
- **Приоритет 2 (поддержка по умолчанию за счёт стека):** macOS (Apple Silicon / Intel, `Metal`) и Linux (Arch / Ubuntu / Debian, `Vulkan`).
- **Fallback:** CPU software-рендеринг (`wgpu` software adapter: WARP на Windows / llvmpipe на Linux) и software-кодеки LGPL-сборки (`libopenh264`/`libsvtav1`) при отсутствии совместимого GPU; `libx264`/`libx265` используются только в локальной/отдельной GPLv3-сборке FFmpeg и не входят в официальные релизы.

---

## 3. Технологический стек

| Слой | Технология / Крейт | Роль |
| :--- | :--- | :--- |
| **Язык** | Rust (Edition 2024, stable) | Вся кодовая база |
| **GUI** | `iced` (0.14+, `iced_wgpu`) | Интерфейс, двухслойный `Canvas` для таймлайна (статичный кэш + overlay playhead), атомарный `playhead_us`, zero-copy `shader::Primitive` для плеера |
| **Дизайн и темы** | `serde_json` + `directories` + опц. `notify` | Семантические JSON-темы, пользовательские конфиги, hot-reload тем; шрифты `Geist` / `Inter` + `Geist Mono` / `JetBrains Mono` |
| **GPU-композитор** | `wgpu` + `WGSL` (WESL-компоновка — с Фазы 4) | Многодорожечный композитинг, YUV→RGB, эффекты, трансформы, текст, превью и экспорт |
| **Медиа (Гибрид)** | `rsmpeg` (FFmpeg C API) + `ffmpeg`/`ffprobe` CLI | `rsmpeg`: покадровый декод, HW-декод, аудио-декод в `f32` PCM-блоки (по `stream_index`), `.peaks`, прямой энкодер/муксер (`AVCodecContext`/`AVFormatContext`, Фаза 2); весь FFI/`unsafe` — только в `kerframe-media`. CLI: быстрая lossless-обрезка (`-c copy`), прокси, probe, `Extra FFmpeg Args`/fallback |
| **Аудио-движок** | `rubato` + `signalsmith-stretch`/WSOLA + `cpal` + `rtrb` (+ готовые PCM-блоки из `kerframe-media`) | Детерминированный DSP-микшер (`f32` PCM), ресемплинг/varispeed, выходной ресемплер `project_rate → device_rate` и reconnect `cpal`, pitch-preserved time-stretch (Фаза 4), micro-fades/кроссфейды, EQ/компрессор/gate/limiter, живой LUFS-метр в превью и 2-pass нормализация `-14 LUFS` в offline-экспорте, ducking, real-time вывод и offline-микс; без `rsmpeg` |
| **Текст и вектор** | `cosmic-text` + `tiny-skia` (или `vello`) | Рендер субтитров и текстовых плашек в кэшированные `wgpu::Texture` |
| **Сериализация** | `serde`, `serde_json` | Человекочитаемый формат проекта (`.kerframe.json`), команд и тем |
| **MCP (Фаза 5; headless — Фаза 6)** | `rmcp` (официальный Rust MCP SDK) | Live-мост к запущенному процессу редактора (IPC / localhost HTTP); поднимается `kerframe-cli` через `McpHost` |
| **Асинхронность** | `tokio` + `rayon` | `tokio` для фоновых задач, IPC/MCP и CLI; `rayon` / выделенные OS-треды для декода и DSP |

---

## 4. Структура Cargo Workspace и правила зависимостей

Проект организован как строгий направленный ациклический граф (DAG) крейтов. **Нарушение границ зависимостей запрещено.**

### 4.1. Целевая структура

```text
kerframe/
├── AGENTS.md
├── Cargo.toml
├── LICENSE                  # MIT (лицензия проекта)
├── README.md
├── shaders/                 # Исходники WGSL-шейдеров (WESL-компоновка — с Фазы 4)
├── assets/
│   ├── fonts/               # Встраиваемые шрифты (Geist / Geist Mono)
│   └── themes/              # Встроенные JSON-темы (shadcn-zinc, catppuccin-mocha и др.)
├── scripts/
│   └── setup-ffmpeg-win.ps1 # Подготовка FFmpeg 8.x / LGPL shared окружения на Windows (см. 5.2)
├── docs/                    # Профильные документы (этот каталог)
└── crates/
    ├── kerframe-core/            # Модель проекта, таймлайн, кейфреймы, CommandBus, Undo/Redo
    ├── kerframe-media/           # rsmpeg (видео/аудио → f32 PCM), HW-детект, LRU-кэш, ffprobe, прокси, .peaks; весь FFI/unsafe
    ├── kerframe-render/          # wgpu композитор, граф эффектов, рендер текста, пайплайн экспорта
    ├── kerframe-audio/           # f32 DSP-микшер, rubato ресемплер, cpal playback, offline-экспорт
    ├── kerframe-ui/              # Iced GUI: плеер, таймлайн, инспектор, экспорт, HUD телеметрии, theme/style, Command Palette
    ├── kerframe-mcp/             # rmcp сервер + async trait McpHost (зависит только от kerframe-core)
    └── kerframe-cli/             # Composition root: бинарник `kerframe`, проводка UI/MCP/экспорта, McpHost, сабкоманды
```

### 4.2. Матрица допустимых зависимостей

- `kerframe-core` → **нет внутренних зависимостей** (0 зависимостей от GPU, FFmpeg, Iced, MCP).
- `kerframe-media` → `kerframe-core`.
- `kerframe-audio` → `kerframe-core`, `kerframe-media`.
- `kerframe-render` → `kerframe-core`, `kerframe-media`.
- `kerframe-mcp` → **только** `kerframe-core`: сервер `rmcp` и async trait `McpHost`; без `kerframe-render`, `kerframe-media`, `kerframe-audio`, `kerframe-ui`, `wgpu`, FFmpeg и `iced`.
- `kerframe-ui` → `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio`; **без** `kerframe-mcp` и `rmcp`.
- `kerframe-cli` → все крейты (composition root: сборка приложения, инициализация журналирования и аргументов CLI, реализация `McpHost`, проводка каналов и оркестрация экспорта).

### 4.3. Правила соблюдения границ

- Разрешены только зависимости по стрелкам; транзитивный обход графа (например, `kerframe-core → kerframe-render`, `kerframe-ui → kerframe-mcp` или `kerframe-mcp → kerframe-ui`) запрещён.
- `kerframe-core` не знает о GPU, FFmpeg, Iced, MCP и потоках выполнения: это чистые данные, валидация, транзакции и общие сериализуемые DTO. Единственное исключение для `std::fs` — модуль `persistence` (загрузка и атомарная запись `.kerframe.json`); `ProjectEngine::apply` I/O не выполняет.
- **Изоляция FFI:** весь `rsmpeg` и `unsafe` FFI сосредоточены строго в `kerframe-media`. `kerframe-audio` не зависит от `rsmpeg`: он получает готовые декодированные `f32` PCM-блоки от `kerframe-media` через API/канал и отвечает только за `rubato`, микширование и `cpal`/`rtrb`.
- `kerframe-render` и `kerframe-audio` не зависят друг от друга. В превью и playback их связывают только `ProjectSnapshot` и общий `playhead_us`; в экспорте — абстрактный `AudioSampleSource`, адаптер к `kerframe-audio` создаётся верхним слоем (`kerframe-cli`), см. 4.4.
- `kerframe-mcp` не получает доступа к `Project`, `kerframe-ui`, GPU, медиа- или аудио-крейтам. Все зависящие от хоста операции инструментов (`apply_edits`, импорт, `render_frame`, экспорт, энкодеры, peaks) выполняются через async trait `McpHost`, реализованный в `kerframe-cli`; транзакции агента попадают в `ProjectEngine::apply(Transaction)` через канал управляющего контура (см. 4.4, 5.5 и [`MCP_SPEC.md`](MCP_SPEC.md)).
- `kerframe-ui` не знает о `kerframe-mcp` и `rmcp`: UI получает входящие транзакции/запросы через канал управляющего контура, переданный из `kerframe-cli`, а статус/порт MCP — через события для HUD телеметрии.
- Единственный бинарник — `kerframe` в `kerframe-cli`; библиотечные крейты не запускают собственных процессов и не содержат `main`.

### 4.4. Проводка крейтов: `McpHost` и оркестрация экспорта

`kerframe-cli` — единственное место, где сходятся все крейты. Библиотечные крейты не знают о существовании друг друга сверх разрешённого DAG.

**Общие DTO (`kerframe-core`):**

- `ExportConfig`, `ExportCommand`, `ExportStatus`, `EncoderInfo` (модуль `kerframe_core::export`) и `AudioPeaks` (модуль `kerframe_core::media`) — чистые сериализуемые DTO, определённые **один раз в `kerframe-core`** (полный перечень — [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7). `ExportConfig` включает `range: Option<(TimeUs, TimeUs)>` (In/Out), аудиокодек/битрейт (`AAC` по умолчанию для MP4, `Opus` для MKV/WebM), целевой LUFS, пресеты и `extra_ffmpeg_args`; `ExportPreset`/калькулятор битрейта под целевой размер — в `kerframe-core::export`. Их используют `kerframe-ui`, `kerframe-cli::ExportService`, `kerframe-render`, `kerframe-media` и `kerframe-mcp`; дублирование этих структур в других крейтах запрещено.
- `McpHost`, каналы `kerframe-ui` ↔ `kerframe-cli` и `ExportService` передают именно эти типы; JSON-схемы MCP-инструментов строятся из них же (вместе с `EditCommand`/`PropertyChange`/`AnimatedProperty`).

**MCP-мост:**

- `kerframe-cli` запускает сервер `kerframe-mcp` в фоновой задаче `tokio` (в GUI-режиме и в headless-режиме) и передаёт ему реализацию async trait `McpHost`.
- `McpHost` определяется в `kerframe-mcp` и оперирует типами `kerframe-core` (включая DTO `ExportConfig`, `ExportStatus`, `EncoderInfo`, `AudioPeaks`) и сериализуемыми JSON-ответами; сигнатуры trait не содержат `wgpu`, FFmpeg, `cpal`, `iced` или типов `kerframe-ui`. Возврат кадра — это байты изображения (JPEG/PNG), а не GPU-текстура.
- Реализация `McpHost` живёт в `kerframe-cli`: она держит handle управляющего контура (`kerframe-ui` в GUI или собственный цикл в headless), отправляет `Transaction` с `EditSource::Agent` в очередь `ProjectEngine` и получает результат через response-канал; для `render_frame`, импорта, peaks, энкодеров и экспорта вызывает сервисы-обёртки над `kerframe-render`, `kerframe-media` и `kerframe-cli::ExportService`.
- `kerframe-ui` не зависит от `kerframe-mcp`: `kerframe-cli` прокидывает в UI приёмный конец `tokio::sync::mpsc`-канала управляющего контура (входящие `Transaction`/запросы + response-каналы) и события статуса MCP (порт, подключение) для HUD телеметрии.
- В headless-режиме (Фаза 6) `kerframe-cli` сам владеет управляющим контуром с `ProjectEngine` и реализует `McpHost` напрямую, используя те же контракты инструментов.

**Оркестрация экспорта:**

- `kerframe-render` определяет объект-безопасный trait `AudioSampleSource` (источник блоков `f32` PCM в частоте/канальности проекта, синхронный с таймлайном экспорта) и принимает его в API экспорта как `Option<Box<dyn AudioSampleSource>>`. `kerframe-render` ничего не знает о `kerframe-audio` и не зависит от него.
- `kerframe-cli::ExportService` — верхний слой оркестрации для GUI и headless: он только собирает зависимости (декодер/`MediaEncoder` из `kerframe-media`, `Compositor`), создаёт адаптер над offline-микшером `kerframe-audio` (включая micro-fades, DSP-цепочку, ducking и опциональную 2-pass LUFS-нормализацию), реализующий `AudioSampleSource`, передаёт его в `kerframe-render::export`, запускает фоновую задачу и прокидывает `ExportStatus` в UI и MCP (`McpHost`).
- **Прямой `rsmpeg`-экспорт (Фаза 2, задачи 2.4–2.5):** `kerframe-media` предоставляет безопасную обёртку над `AVCodecContext` + `AVFormatContext` (`MediaEncoder`) и API декодера. **`kerframe-render::export` владеет развязанным 3-стадийным циклом** (`Decode`-потоки по активным трекам → bounded channel → `GPU Composite` через `Compositor` с 2–3 кадрами в полёте → `Encode + Mux` через `MediaEncoder` в `rsmpeg`), принимает `AudioSampleSource` для аудиоветки и сводит видео и аудио в один контейнер без двойного pipe/`stdin`-канала в `ffmpeg`. Это сохраняет DAG (`kerframe-render` уже зависит от `kerframe-media`) и позволяет тестировать полный экспорт в `kerframe-render` без `kerframe-cli`. Весь FFI/`unsafe`/`rsmpeg` остаётся в `kerframe-media`; `kerframe-render` вызывает только безопасный API `MediaEncoder`/декодера. `ffmpeg` CLI остаётся для Fast Lossless (`-c copy`), `Extra FFmpeg Args` и fallback (в CLI-fallback с аудио PCM сбрасывается во временный WAV/PCM-файл и подаётся вторым входом `-i <temp_audio.wav>`, без второго pipe).
- **Запуск экспорта из GUI:** `kerframe-cli` прокидывает в `kerframe-ui` handle экспорта — `tokio::sync::mpsc`-канал команд (симметрично каналу MCP). UI отправляет через него `StartExport(ExportConfig)` и `CancelExport` (`ExportCommand` из `kerframe-core::export`), не зная о `kerframe-cli`. `ExportService` принимает команды, запускает или отменяет фоновую задачу и возвращает `ExportStatus` в UI по каналу событий (и в MCP через `McpHost::export_status`). `kerframe-ui` зависит только от DTO `kerframe-core` и переданного handle/канала.
- В Фазе 1 экспорт был **видео-экспортом без аудио-микса** (`ExportService`/CLI передают `None`; pipe в `ffmpeg` CLI — MVP-этап). С Фазы 2 подключаются `AudioSampleSource`-адаптер над offline-микшером `kerframe-audio` и прямой `rsmpeg`-энкодер/муксер; в Фазе 6 та же обёртка расширяется до GPU-resident zero-copy.
- `kerframe-audio` не зависит от `kerframe-render`: offline-микшер лишь выдаёт PCM-блоки по запросу адаптера.

---

## 5. Технические контракты и инварианты реализации

Этот раздел закрывает инженерные пробелы, на которых агент может принять несовместимые решения при стыковке крейтов. Все пункты обязательны к исполнению.

### 5.1. Синхронизация версий `wgpu`, `iced_wgpu` и offscreen-рендер

- **Единая версия `wgpu`:** `kerframe-render`, `kerframe-ui`/`iced_wgpu` и offscreen-рендер используют одну и ту же версию `wgpu` из `[workspace.dependencies]`, зафиксированную ровно под `iced_wgpu` (либо `wgpu` реэкспортируется через `iced_wgpu`). `kerframe-render` не добавляет собственную несовместимую версию `wgpu`; иначе типы `wgpu::Device`/`Queue`/`Texture` и zero-copy текстура для `iced::widget::Shader` не совместимы.
- **Ограничение `iced 0.14`:** `iced_wgpu` предоставляет `wgpu::Device`/`Queue` только внутри рендер-коллбэков `shader::Primitive`. Эти `Device`/`Queue` нельзя свободно передавать в фоновые задачи `tokio` (экспорт, MCP `render_frame`) или хранить как общий глобальный контекст.
- **Режимы и владение устройством:**
  - **GUI-превью:** `kerframe-render::Compositor` вызывается на `wgpu::Device`/`Queue` из `iced_wgpu` внутри рендер-коллбэка и передаёт готовую текстуру в `iced::widget::Shader` без копирования.
  - **Фоновый экспорт в GUI и MCP `render_frame`:** `kerframe-render` создаёт и использует отдельное **offscreen-устройство** `wgpu::Device` (+ `Queue`) на том же GPU-адаптере и бэкенде (`DX12`/`Vulkan`/`Metal`), что и `iced_wgpu`. Фоновые задачи не обращаются к `Device` из `iced_wgpu`; `render_frame` выполняется на этом же offscreen-устройстве.
  - **Headless-режим и golden-frame тесты:** используется тот же offscreen-путь `kerframe-render` на выбранном адаптере.
- **WYSIWYG:** гарантируется единым кодом `kerframe-render::Compositor`, общими WGSL-шейдерами и единым цветовым/альфа-пайплайном (5.4), а не общим `wgpu::Device`. Результат превью и offscreen-рендера на одном адаптере должен совпадать в пределах golden-frame допусков.
- **Контракт `Compositor`:** принимает `wgpu::Device` и `wgpu::Queue` снаружи и не создаёт собственный глобальный контекст; offscreen-устройство создаётся сервисом рендера `kerframe-render` (используется `kerframe-cli`) и переиспользуется между фоновым экспортом и `render_frame`.
- **Задел под zero-copy (Фаза 6):** создание offscreen-устройства изолируется в одной фабрике `GpuContext::new_offscreen()` (в `kerframe-render`), которой пользуются `kerframe-cli` и тесты; `Compositor` и вызывающие стороны не создают `wgpu::Device` самостоятельно. В Фазах 1–5 фабрика использует безопасный `Adapter::request_device` и логирует backend/адаптер и доступность внешней памяти. Безопасный `request_device` **не умеет** запрашивать сырые Vulkan-расширения (`VK_KHR_external_memory`/`_fd`/`_win32`, `VK_QUEUE_VIDEO_DECODE_BIT_KHR`) и DX12 heap flags (`D3D12_HEAP_FLAG_SHARED`); в Фазе 6 внутренности той же фабрики (отдельная `wgpu::hal`-ветка) подменяются на ручное создание устройства через `wgpu_hal` + `create_device_from_hal` и запрос этих расширений/флагов в одном месте, без правок `Compositor` и всех вызывающих сторон.
- **Проверка при обновлении:** перед обновлением `iced` или `wgpu` проверяется единство версии в графе зависимостей (`cargo tree`); расхождение версий — блокирующая ошибка, а не повод для локального патча.

### 5.2. Сборка `rsmpeg` / FFmpeg и лицензирование

- **Способ подключения:** `rsmpeg 0.18` (через `rusty_ffmpeg 0.16.7+ffmpeg.8`) целевой версией считает FFmpeg **8.x** (FFmpeg 9.x не линкуется). На Linux/macOS используется динамическая линковка к локальному FFmpeg 8.x через `pkg-config` и feature `link_system_ffmpeg`. На Windows `rusty_ffmpeg` не использует `pkg-config` и переменные `FFMPEG_PKG_CONFIG_PATH`/`PKG_CONFIG_PATH`; сборка требует `FFMPEG_LIBS_DIR=<InstallDir>\lib`, `FFMPEG_INCLUDE_DIR=<InstallDir>\include` и `FFMPEG_LINK_MODE=dynamic` (импортные библиотеки `.lib`/`.dll.a` из LGPL shared-архива), а `PATH` должен содержать `<InstallDir>\bin` для runtime-DLL (`avcodec-*.dll` и т.д.). Скрипт `scripts/setup-ffmpeg-win.ps1` для Windows x64 скачивает закреплённый prebuilt **LGPL shared** архив FFmpeg 8.x (BtbN; линии 8.0/8.1) с проверкой размера и SHA-256, валидирует обязательные артефакты (7 DLL, 7 import-lib, заголовки; `lib\pkgconfig` опционален), устанавливает его с backup/rollback и экспортирует перечисленные переменные, `LIBCLANG_PATH` и `PATH` в текущую сессию и пользовательские переменные. В dev-окружении macOS `Makefile` автоматически подхватывает keg-only `ffmpeg@8` из Homebrew.
- **Диапазон `yuvj420p`:** источники с пиксельным форматом `yuvj420p` декодируются как полнодиапазонный `YUV420P` (`ColorRange::Full`), а не как Limited.
- **Требования окружения:** для `bindgen` (`rusty_ffmpeg 0.16.7`) должны быть доступны `libclang` (`LIBCLANG_PATH`; на Windows — x64 LLVM) и заголовки, соответствующие версии библиотек FFmpeg 8.x; `rsmpeg` линкуется с теми же shared-библиотеками, что и `ffmpeg`/`ffprobe` CLI. Ошибка поиска FFmpeg должна проявляться на раннем этапе сборки с понятным сообщением, а не серией случайных правок.
- **CLI-утилиты:** `ffmpeg` и `ffprobe` для probe, прокси, fast lossless и MVP-экспорта берутся из того же окружения FFmpeg; выбранные версии фиксируются в диагностическом журнале.
- **Лицензия проекта:** исходный код и документация Kerframe распространяются по лицензии **MIT** (полный текст — в `LICENSE` в корне репозитория).
- **Политика FFmpeg в релизах:** официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (доступны HW-энкодеры: NVENC, AMF, QSV, VideoToolbox, VAAPI, а также software-кодеки `libsvtav1`/`libopenh264`). В LGPL-сборке `libx264`/`libx265` отсутствуют и не считаются доступными энкодерами. GPLv3-сборка FFmpeg с `libx264`/`libx265` в официальные MIT-релизы не включается и допустима только как локальная/отдельная конфигурация сборки при соблюдении GPLv3 для этой сборки FFmpeg. Набор кодеков в релизном бандле и заявленная лицензия должны совпадать.

### 5.3. Система координат и масштабирование

- **База координат (`kerframe-core`):** все позиции слоёв (`position.x`, `position.y`) хранятся в **нормализованных координатах относительно центра холста**:
  - `(0.0, 0.0)` — центр кадра;
  - видимый холст занимает диапазон от `(-1.0, -1.0)` (верхний левый угол) до `(+1.0, +1.0)` (нижний правый угол);
  - ось `+x` направлена вправо, ось `+y` — вниз;
  - **`position` не ограничен диапазоном `[-1.0; 1.0]`** (unclamped `f32` в этих нормализованных единицах): `[-1.0; 1.0]` — только границы видимого холста, значения за ними допустимы (например, для выхода текстовых и графических слоёв за пределы кадра) и не клампятся.
- **Якорь (`anchor`):** хранится в долях локальных границ слоя `[0.0; 1.0]` по каждой оси; значение по умолчанию — центр `(0.5, 0.5)`.
- **Кроп (`crop`):** хранится в долях `[0.0; 1.0]` для каждой стороны (лево / право / верх / низ) нетрансформированного логического слоя.
- **Масштаб (`scale`):** безразмерный множитель, где `1.0` = 100%. Базовая посадка слоя при `scale = 1.0` — вписывание исходника в холст проекта по принципу `contain` (без искажения пропорций, с полями по свободной оси). В Фазе 3 (задача 3.7) добавляется переключаемый режим посадки `fit: Contain | Cover` (по умолчанию `Contain`; `Cover` заполняет холст без искажения пропорций с обрезкой выходящих за кадр частей — кнопка «Заполнить кадр» для 16:9 → 9:16 Shorts/TikTok). Логический размер слоя определяется геометрией исходника и холста и **не зависит** от разрешения прокси или масштаба превью.
- **Применение:** рендерер пересчитывает нормализованные величины в пиксели конкретного фреймбуфера (`preview_scale`, размер экспорта или `max_width` в `render_frame`). Текстовые клипы и субтитры используют ту же систему координат.
- **Следствия:**
  - переключение превью (`100% / 50% / 25% / 12.5%` или кастомный масштаб) никогда не меняет `kerframe-core` и не сдвигает кроп/кейфреймы;
  - подмена исходника на 720p-прокси меняет только источник декодирования: рендерер раскладывает прокси-кадр в тот же логический слой, поэтому кроп, якорь, масштаб и кейфреймы остаются неизменными;
  - при смене соотношения сторон холста (`16:9 → 9:16` и т.п.) сохранённые нормализованные значения не переписываются, а пересчитываются относительно нового холста.

### 5.4. Цветовой и альфа-пайплайн (`kerframe-render`)

- **Рабочее пространство композитора:** `Rgba16Float` в **линейном свете (linear light)** с **premultiplied alpha**. Все проходы композитинга, включая блюр и тени, работают в этом пространстве, а видео-фейды (Фаза 3) умножают `opacity` на независимый коэффициент `fade_factor` (не изменяя кейфреймы `opacity`); исключение — single-pass fast path экспорта (задачи 4.2/4.4, см. ниже), который для простого непрозрачного кадра объединяет `YUV input → YUV output` (базовый проход/color-space/dither в 4.2; ветка Color Grade/LUT подключается в 4.4 поверх WESL) без промежуточной `Rgba16Float`. Первый слой кадра рисуется в work-текстуру с `LoadOp::Clear` и blend-free `replace`-пайплайном (для любого режима смешивания над `D = 0` результат равен источнику `S`); отдельный clear-проход выполняется только для пустого/полностью пропущенного кадра (`wgpu` 27 не имеет `LoadOp::DontCare`). Текстурные слои с уменьшением получают минимально необходимую mip-цепочку `ceil(log2(max_downscale))+1` на GPU (`shaders/mipgen.wgsl`, без лишних уровней до 1×1), общий сэмплер использует linear min/mip-фильтрацию и `anisotropy_clamp: 8`; исходные плоскости `NV12`/`P010` кэшируются в VRAM напрямую и сэмплируются Y+UV в `layer.wgsl` для слоёв без сильного downscale (Фаза 4, задача 4.1; в 3–5 раз меньше `Rgba16Float`/mip); сконвертированные `Rgba16Float`-текстуры (fallback для сильного downscale/эффектов, требующих RGB) кэшируются в ограниченном LRU VRAM-кэше композитора с адаптивным бюджетом 15–20% доступной VRAM (задача 4.1; до ~1.5–2 ГБ на 12–16 ГБ картах и ~512 МБ на 4–6 ГБ вместо хардкода `256 MiB`) по ключу `asset_id + source time + PTS + размеры/формат/цветовые метаданные + дешёвый отпечаток контента + глубина mip-цепочки`; при вытеснении запись дропает `TextureView` (и тем самым `Texture`), bind groups в кэше не удерживаются. Рабочая work-текстура и scratch-текстура `BACKDROP_MULTIPLY` переиспользуются между кадрами внутри `Compositor` и пересоздаются только при смене размера холста / росте AABB (scratch не уменьшается и не накапливается). Staging-буферы `MAP_READ` размапливаются (`unmap`) на всех путях, включая ошибки readback, отмену экспорта и `Drop` незавершённого `PendingReadback`.
- **Входной конвертер (GPU):**
  - видео `NV12` / `YUV420P` / `YUVA420P` / `Gray` / `P010` и `RGBA8`-семейство конвертируются в линейный RGB с учётом метаданных потока из `ffprobe`/`AVFrame`: матрица `BT.709` (fallback для HD при `width >= 1280 || height >= 720`) или `BT.601` (SD), диапазон `Limited (16–235)` vs `Full (0–255)`; `BT.2020` пока использует fallback на коэффициенты `BT.709` (ограничение Phase 1). `yuvj420p` нормализуется к `Yuv420p` с `Full`. Для превью `swscale` на CPU не используется (он допустим только как fallback декодера для неподдерживаемых нативных форматов, возвращающий `RGBA8` с `bit_depth = 8`, `Full`, `Unknown`-матрицей);
  - SDR-входы (`BT.709`/`sRGB`/`Unknown` transfer) используют единый display-referred transfer — точный **sRGB EOTF** для всех форматов (YUV8, P010, Gray, RGBA8), без BT.709 camera OETF/EOTF inverse; `Smpte2084` применяет PQ EOTF (100 нит = 1.0 SDR white), `Hlg` — BT.2100 HLG inverse OETF + luminance-based OOTF (`Y_S^0.2` gain с весами `0.2627/0.6780/0.0593`; номинальный пик 1000 нит = 10.0 SDR white, 100 нит = 1.0); HDR-значения выше 100 нит в v1 клиппятся SDR-выходом. В Фазе 4 (задача 4.5) добавляется селектируемый HDR→SDR tone mapping (Reinhard / BT.2390 / ACES) с экспозицией/white point, чтобы убрать пересвет PQ/HLG-исходников; цветокоррекция и `.cube` LUT расширяются в задаче 4.4;
  - хрома апсемплится билинейно (`ClampToEdge`) со смещением `AVCHROMA_LOC_LEFT` (`+0.25` хрома-текселя по X) относительно `(p + 0.5)`; все `textureLoad`/координаты клампятся к границам плоскости, поэтому нечётные размеры (AV1/VP9/кроп) не дают OOB-полос;
  - `P010` передаётся из `kerframe-media` как сырые MSB-aligned little-endian `u16` слова FFmpeg (`sample << 6`, младшие 6 бит padding/0) без CPU-сдвига: при наличии `Features::TEXTURE_FORMAT_16BIT_NORM` плоскости грузятся напрямую в `R16Unorm`/`Rg16Unorm` (аппаратный bilinear хромы; `65535/(1023*64)` свёрнут в аффинные строки), иначе fallback `R16Uint`/`Rg16Uint` с `>> 6`, `& 0x3FF`, `/1023` и ручным билинейным фильтром хромы в `input_p010_u32.wgsl`;
  - полностью непрозрачные `RGBA`/`BGRA` (все видимые alpha-байты `0xFF`) загружаются напрямую в `Rgba8UnormSrgb`/`Bgra8UnormSrgb` без convert-прохода (аппаратный sRGB-декод в TMU, премультиплицирование — тождество; mip-цепочка при downscale генерируется pipeline для соответствующего sRGB-формата); остальные `RGBA8`-кадры (полупрозрачные RGBA/BGRA, ARGB/ABGR) конвертируются в `Rgba16Float`, где `rgb *= a` выполняется один раз;
  - смешивание слоёв выполняется в premultiplied linear (source-over: `One` / `OneMinusSrcAlpha`), что исключает тёмные ореолы на границах прозрачности, PNG и Kawase Blur. `Multiply` поверх гарантированно непрозрачного фона (`Da == 1` на всём холсте, отслеживается по слоям кадра) использует fixed-function blend (`color Dst / OneMinusSrcAlpha`, `alpha One / OneMinusSrcAlpha`); при `Da < 1` копируется только screen-space AABB слоя в scratch-текстуру и слой рисует W3C-формулу `Co = S*(1-Da) + S*D + D*(1-Sa)`, `Ao = Sa + Da*(1-Sa)` в `layer.wgsl` (`BACKDROP_MULTIPLY`, blending disabled) без full-res промежуточной текстуры и ping-pong.
- **Оптимизация трафика VRAM (Фаза 4, задачи 4.1–4.2, расширение в 4.4):** помимо кэширования исходных YUV-плоскостей и адаптивного бюджета, для кадра с одним непрозрачным слоем без трансформа/кропа/пространственных эффектов (70–85% кадров реального монтажа) вводится single-pass fast path: в 4.2 — базовый `YUV input → YUV output` (passthrough/color-space/dither) одним compute-шейдером в обход `work_texture`/`Rgba16Float`, а в 4.4 поверх WESL подключается ветка `Color Grade/LUT` (без дублирования цветокора на сыром WGSL) — трафик VRAM снижается примерно в 10 раз; при неприменимости автоматически выбирается стандартный пайплайн.
- **Выходной проход (SDR, display-referred sRGB):**
  - единая передаточная функция выхода для всех SDR-форматов — точный **sRGB OETF**: `R'G'B' = sRGB_OETF(linear)` применяется и к `RGBA8`, и к `NV12`, и к 10-bit planar YUV420. В SDR-пути BT.709 camera OETF не используется; это устраняет гамма-разъезд: BT.709 YUV код 0.5 даёт sRGB код 0.5 в превью/экспорте, а sRGB PNG код 0.5 кодируется в NV12 код 0.5;
  - в превью (`Iced`): линейный `RGBA16F` → sRGB (с учётом формата swapchain `Bgra8UnormSrgb`, без двойного гамма-преобразования);
  - в экспорт: линейный `RGBA16F` → sRGB OETF → BT.709-матрица `Y' = 0.2126 R' + 0.7152 G' + 0.0722 B'`, `Cb = (B' - Y') / 1.8556`, `Cr = (R' - Y') / 1.5748` → Limited range `NV12` (Y 16..235, Cb/Cr 16..240) или 10-bit planar YUV420 (Y 64..940, Cb/Cr 64..960, точные целые коды `round(64 + 876 Y')` / `round(512 + 896 C')` в `0..=1023`). Параметры диапазона (`offset/range/max/bias/clamp/scale`) передаются в шейдер через `OutputParams` (row0/row1/row2), а row3 несёт `width, height` и базы плоскостей; per-row stride `width/4` выводится в шейдере; текущие публичные пути рендера передают Limited. Full range пока не подключён к `ExportConfig` и потребует явной настройки с совпадением метаданных контейнера;
  - стандартный вывод считается одним compute-шейдером (`shaders/output.wgsl`; редкий fallback `width % 4 == 2` — `shaders/output_atomic.wgsl`): для NV12/planar10 invocation обрабатывает 4×2 luma-пикселя (два 2×2 chroma-блока) в workgroup 16×4, читая work-текстуру один раз на пиксель; sRGB OETF считается векторизованно через `exp2(log2(x) * 1/2.4)` (без `pow`-обёрток драйвера), хрома факторизована в `(Y', B'-Y', R'-Y')` с одним предвычисленным `chroma_scale` на блок и обменом halo-колонки через два плоских `f32`-массива SoA и единственный `workgroupBarrier()` (Stage 1 без IGN/квантования и дивергенции); точные байты кадра FFmpeg (little-endian, без 256-байтного row padding) пишутся коалесцированными `u32`/`vec2<u32>`-записями без атомиков и без `clear_buffer`, атомарная упаковка осталась только в fallback и синхронизирована по цветовой математике/IGN/параметрам. RGBA8-путь использует 32×4 workgroup и `pack4x8unorm` (round-half-up); IGN-дизеринг ±0.495 LSB векторизован (`fract(dot(...))` до смещений), а веса/bias'ы и базы плоскостей предвычислены в `OutputParams` (64 байта — одна uniform-кэш-линия), а per-row stride `width/4` считается в шейдере. `OutputPassCache` переиспользует слоты (output/params-буферы + bind group) между кадрами с честным LRU-вытеснением (`remove`), 8-байтным выравниванием под `binding(3)` и ограничением переиспользования по размеру; каждый слот владеет своим `OutputParams`-буфером, поэтому кадры в полёте не гоняются за общие параметры. Один `copy_buffer_to_buffer` переносит вывод в staging из пула/кольца `MAP_READ`-буферов (2–3 буфера, async pipelining экспорта без ожидания на каждый кадр). 10-bit коды больше не проходят через `Rgba16Float` и CPU-квантование;
  - хрома выходная согласована с входной `AVCHROMA_LOC_LEFT` (сдвиг −0.5 luma px от центра блока 2×2): горизонтальный box-фильтр шириной 2 luma px с весами `[1/4, 1/2, 1/4]` по колонкам `(2bx−1, 2bx, 2bx+1)` (clamp-to-edge) и равным усреднением двух luma-строк; для сплошных цветов значения не меняются, градиенты при ре-энкоде не смещаются;
  - детерминированный дизеринг Interleaved Gradient Noise (чистая функция целочисленных координат, без времени/seed) амплитудой `±0.495` LSB (`(ign − 0.5) * 0.99`) перед округлением кодов NV12 Y/UV и 10-bit Y/U/V, причём U и V используют декоррелированные смещения решётки; точные ограниченные коды black/white/neutral (16/235, 128, 64/940, 512) сохраняются;
  - для `NV12`/10-bit альфа-канал не кодируется: перед конвертацией композит сводится в непрозрачный кадр (фон холста / чёрный). Для `RGBA8`-экспорта premultiplied alpha на выходе переводится обратно в straight с порогом `a > 1/512` (при меньшей альфе straight RGB = 0, альфа клампится в `0..1`), затем применяется точный sRGB OETF.

### 5.5. Модель потоков, владение состоянием и A/V sync

- **Владелец состояния:** `ProjectEngine` живёт в единственном управляющем контуре (`kerframe-ui` для GUI, `kerframe-cli` для headless) и монопольно владеет `Project`, историей `Undo/Redo` и ревизией. Прямой доступ воркеров к `Project` запрещён; `Arc<Mutex<Project>>` запрещён.
- **Снэпшоты:** после каждой применённой `Transaction` движок публикует иммутабельный `Arc<ProjectSnapshot>` и `ProjectEvent`. Воркеры и подписчики работают только со снэпшотами и результатными сообщениями.
- **Внешние команды (MCP):** `kerframe-cli` передаёт в управляющий контур `kerframe-ui` handle с каналом входящих запросов; адаптер `McpHost` в `kerframe-cli` отправляет туда `Transaction` с `EditSource::Agent` и получает ответ через response-канал. `kerframe-ui` не импортирует `kerframe-mcp`/`rmcp`.
- **Мастер-клок:** `kerframe-audio` обновляет `Arc<AtomicI64>` (`playhead_us`) по реальному числу воспроизведённых сэмплов в `cpal`. Видео-рендер и UI читают этот атомик без блокировок; во время воспроизведения видео выбирает кадр по `playhead_us` и не управляет временем. В паузе и при скраббинге позицию задаёт управляющий контур.
- **Каналы:** `crossbeam-channel` / `flume` — для синхронных медиа-воркеров (`kerframe-media`); `rtrb` — lock-free буфер между микшером и `cpal` callback; `tokio::sync::mpsc` — для IPC/MCP, очереди запросов к управляющему контуру и фоновых асинхронных задач. Ограничения callback: только чтение из заранее выделенного `rtrb` и запись атомарного `playhead_us`; без аллокаций, мьютексов, системных вызовов и логирования. При недостатке сэмплов callback выдаёт тишину и не блокируется. В Фазе 2 добавляются выходной ресемплер `project_rate → device_rate` и автоматическое переоткрытие `cpal`-потока при смене/отключении устройства без блокировки callback.
- **Декодирование и экспорт в Фазах 2–3:** `FrameProvider::frame` возвращает `Result<Arc<DecodedFrame>, MediaError>`, а `FramePayload::Cpu(Arc<DecodedFrame>)` несёт один `Arc` на кадр (без вложенного `Arc<CpuFrame>`) и исключает копии на cache-hit; Async Decode Scheduler (задача 3.9) декодирует параллельно по активным видимым клипам, делает Cut Lookahead (0.5–1.5 с / 4–8 кадров) и latest-wins скраббинг (только ключевые кадры при быстром драге, точный кадр на остановке). Экспорт (задачи 2.4–2.5) развязан на 3 независимые стадии с ограниченными очередями (3–4 слота): `Decode`-потоки по активным трекам → `GPU Composite` (2–3 кадра в полёте) → `Encode + Mux` (`rsmpeg`), результат — `max(Decode, GPU, Encode)`; владелец цикла — `kerframe-render::export`, `ExportService` только собирает зависимости и прокидывает статус.
- **Медиа-таймлайн и PTS:** все потоки одного контейнера нормализуются к общей базе (`format.start_time`, если известен, с клампингом отрицательного значения к `0`; иначе минимальный неотрицательный `start_time` потоков, иначе `0`), чтобы MPEG-TS с разными stream `start_time` и MP4 AAC priming оставались синхронными. `DecodedFrame.pts_us` и `AudioChunk.start_us`/сэмплы используют эту нормализованную шкалу; отрицательные priming-PTS до `0` отсекаются, перевод timebase в микросекунды округляется к ближайшей микросекунде. Для VFR-исходников (Фаза 2, задача 2.6) выбор кадра и позиция в источнике выполняются по реальным PTS (`PTS → кадр`), а не по `frame_index / fps`, чтобы не накапливать A/V-дрейф; playback всегда выбирает кадр по `playhead_us` мастер-клока.

```text
kerframe-cli — composition root (единственное место сборки всех крейтов)
  ├── kerframe-ui (GUI control loop) / headless control loop (Фаза 6)
  │     └── ProjectEngine — единственный владелец Project, revision, Undo/Redo
  │           │ apply(Transaction) → ProjectEvent + Arc<ProjectSnapshot>
  │           ├──► crossbeam-channel / flume ──► kerframe-media workers (probe, decode video/audio → f32 PCM, proxy, .peaks)
  │           ├──► kerframe-audio mixer (rubato, микширование) ◄── f32 PCM ── kerframe-media
  │           │        └──► rtrb ──► cpal callback ──► Arc<AtomicI64> playhead_us (мастер-клок)
  │           └──► kerframe-render: превью на Device/Queue из iced_wgpu; render_frame на offscreen-Device
  ├── kerframe-mcp (rmcp-сервер; зависит только от kerframe-core)
  │     └── McpHost (реализация в kerframe-cli)
  │           ├── apply_edits → Transaction (EditSource::Agent) ──► очередь ProjectEngine (mpsc)
  │           ├── render_frame / import / peaks / encoders ──► сервисы kerframe-cli (render/media)
  │           └── start_export / get_export_status ──► kerframe-cli::ExportService
  ├── kerframe-cli::ExportService ◄── StartExport(ExportConfig) / CancelExport ── kerframe-ui (handle, mpsc)
  │     ├── ExportStatus ──► kerframe-ui (канал событий) и MCP (через McpHost)
  │     └── kerframe-render::export (offscreen-Device из GpuContext::new_offscreen(); владеет 3-стадийным конвейером Decode → GPU Composite → Encode+Mux через безопасный MediaEncoder из kerframe-media; AudioSampleSource — адаптер над kerframe-audio из ExportService с Фазы 2, None в Фазе 1)
  └── события статуса MCP (порт, подключение) ──► kerframe-ui (HUD телеметрии)
```

### 5.6. Версионирование `.kerframe.json` и ассеты

- В корне файла проекта обязательно поле `"schema_version": 1`. Для файлов тем действует та же схема версионирования (`"schema_version": 1`).
- Пути к ассетам хранятся как `relative_path` (относительно директории, содержащей `.kerframe.json`) + `fallback_absolute_path`.
- Если файл не найден на диске, проект обязан открываться без паники: ассет получает runtime-статус `MissingMedia` (не сериализуется в `.kerframe.json`), его клипы остаются в модели, `kerframe-render` рендерит диагональную заглушку (одинаково в превью, экспорте и `render_frame`), а в UI доступна кнопка `Relink Asset`. Агент видит статус через `get_project_state`.
- Неподдерживаемая `schema_version` или структурно некорректный файл проекта дают явную ошибку загрузки без паники и без порчи существующего состояния. Детали полей и команд — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

### 5.7. Ошибки, линты и тесты

- **Ошибки:** `thiserror` во всех библиотечных крейтах; `anyhow` допустим только в `kerframe-cli`. `unwrap()` / `expect()` запрещены в парсинге, декодере, обработке медиа-путей и пользовательских JSON-темах; ошибка записывается в диагностический журнал, а на экране/в кадре отображается placeholder.
- **Линты:** workspace-линты включают `clippy::all` как ошибки; обязательные гейты — `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Тесты `kerframe-core`:** unit-тесты транзакций, `Undo/Redo`, интерполяции кейфреймов и сериализации/десериализации `.kerframe.json` (включая `MissingMedia`, runtime-статус `Asset.status` и несовместимую `schema_version`) обязательны с Фазы 1.
- **Тесты `kerframe-render`:** headless golden-frame тесты (синтетические 2 слоя + альфа + кроп + трансформ) с проверкой PSNR / попиксельного порога; обновление эталонов — только при осознанном изменении пайплайна. `render_frame(project, time_us)` детерминирован: одинаковый `Project` и `time_us` дают идентичный результат в превью, экспорте и MCP. В Фазе 4 добавляются golden-frame тесты масок, переходов, HDR→SDR tone mapping, `.cube` LUT, GPU-скопов, direct YUV sampling и эквивалентности single-pass экспорта; в Фазе 6 — сравнение zero-copy/pipe и fused/unfused шейдерных путей. Обязательна кросс-платформенная валидация вывода (включая алиас `binding(2)`/`binding(3)` на одном выходном буфере для 10-bit Y-пар) на DX12 (Windows), Vulkan (Linux) и Metal (macOS) в CI-матрице — первичный прогон на software-адаптерах (`WARP`/DX12 и `llvmpipe`/Vulkan на стандартных раннерах GitHub Actions) и Metal закрывается в задаче 1.5.2 до Фазы 2; этого достаточно для валидации `wgpu`/`naga`.
- **Тесты аудио:** детерминированные offline-тесты PCM/DSP (micro-fades/щелчки, crossfade, EQ/compressor/gate/limiter, LUFS-измерение и 2-pass нормализация, ducking), сравнение real-time/offline микса, тесты выходного ресемплера `project_rate → device_rate` и переоткрытия `cpal` при смене устройства; pitch-preserved stretch — в Фазе 4; тесты VFR/A-V sync на длинных фикстурах — в Фазе 2 (задача 2.6); тесты планировщика (Cut Lookahead/latest-wins) — в Фазе 3.

### 5.8. Критерии производительности и регрессии

- **Регрессионные тесты `kerframe-render`:** golden-frame тесты из 5.7 запускаются в CI на headless-адаптере.
- **Целевой бюджет кадра превью (1080p @ 50% на GTX 1650S / RTX 2060):**
  - композитинг GPU (`wgpu`): `< 2.0 ms`;
  - UI-проход (`iced`): `< 1.5 ms`;
  - холодный старт окна: `< 200 ms`.
- **Оптимизации Фазы 3–4 (измеримые цели):** двухслойный `Canvas` и атомарный `playhead_us`/уровни не пересобирают UI-дерево на 60–120 Гц; Async Decode Scheduler с Cut Lookahead/latest-wins убирает фризы на склейках и скраббинге 4K H.265/AV1; direct YUV sampling и single-pass экспорт снижают трафик VRAM на 4K на 50–90% (одна «голая» дорожка 4K: ~276 МБ трафика на кадр; single-pass — примерно в 10 раз меньше), адаптивный бюджет VRAM-кэша масштабируется под карты 4–16 ГБ; экспортный 3-стадийный конвейер даёт `max(Decode, GPU, Encode)`.
- **Оптимизации Фазы 6 (измеримые цели):** на поддерживаемом GPU/драйвере zero-copy путь по нативным API (`VideoToolbox → IOSurface → Metal`, `D3D12VA → DX12`, `Vulkan Video → Vulkan`) и прямой `rsmpeg`-энкодер убирают лишние PCIe round-trip'ы сырых кадров по сравнению с RAM-путём; prefetch ring-buffer (8–16 кадров), slab-пул (0 аллокаций в hot path) и GOP-кэш (2–4 с) ускоряют скраббинг/реверс; WESL shader fusion сокращает число промежуточных `Rgba16Float`-проходов; фоновый Render Cache/Render-in-Place и Smart Rendering не пересчитывают неизменённые нижние слои/нетронутые участки. Все пути имеют fallback на RAM/CLI с эквивалентным результатом.
- Значения таймингов и бюджетов отражаются в HUD телеметрии (см. [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md)); деградация сверх бюджета считается регрессией.

---

## 6. Связанные документы

- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель `kerframe-core`, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo`.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — декодер, прокси, GPU-композитор, шейдеры, экспорт, аудио.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — `Shadcn Zinc`, `ThemeTokens`, темизация, компоновка, HUD телеметрии.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-мост и контракты инструментов.
- [`ROADMAP.md`](ROADMAP.md) — фазы, чеклисты и Definition of Done.
