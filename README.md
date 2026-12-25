# Kerframe

Kerframe — открытый видеоредактор (NLE) на Rust для повседневного монтажа: YouTube-роликов, геймплея, стримов и коротких вертикальных видео. GPU-рендер на `wgpu`, единый таймлайн для человека и ИИ-агента (MCP). Ориентир по интерфейсу — Zed Editor: высокая плотность информации, строгая геометрия и прозрачная телеметрия.

## Платформы

Кроссплатформенный NLE под современные потребительские ПК и ноутбуки с аппаратным GPU: Windows (DX12/Vulkan), macOS (Metal), Linux (Vulkan), с software-fallback (WARP/llvmpipe) для совместимости и CI. Один процесс = один проект; несколько проектов открываются независимыми экземплярами.

## Статус

| Что работает сейчас                                                                                                                                                                                                                                                                                                                                                                                                                   | Что в разработке                                                                                                                                  |
| :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------ |
| Ядро проекта `kerframe-core`: `Project`, таймлайн, `Animated<T>`, транзакции, `Undo/Redo`, `.kerframe.json`, `ClipContent`, `TimeRemap`, `Project.compounds`, `Track.transitions`, `Mask`, `LinkGroupId`/`RippleScope`, поканальные `ColorGrade.lift`/`gamma`/`gain` (`[f32; 3]`), `ExportConfig` 3.7.1 (`smart_cut`, `SmartCutStats`, контейнер/геометрия/rate control/capabilities) и `HardwareSettings` (`settings.json.hardware`) | GUI-редактор на `iced` (в разработке): двухслойный `Canvas` таймлайна, инспектор с живыми VU/LUFS, HUD-телеметрия, live MCP и интеграция экспорта |
| `kerframe-ui` поддерживает темы, шрифты и `settings.json`. Плеер и UI используют одно GPU-устройство. При скраббинге плеер снижает разрешение и после остановки возвращается к выбранному масштабу. При потере устройства редактор сохраняет проект для восстановления и перезапускается.                                                                                                                                             | —                                                                                                                                                 |
| `kerframe-media`: probe и VFR `FramePtsIndex`, декодер видео/планарного PCM, `.peaks`, автодетект кодеков, нативный `MediaEncoder` (`AAC`/`Opus`), позиционный Audio Conform Cache, общий `PacketRing`, `MediaScheduler` и параллельный декод слоёв превью                                                                                                                                                                            | Эффекты, цветокоррекция/LUT, маски, переходы, кейфреймы, субтитры, Smart Cut (v1.1)                                                               |
| `kerframe-audio`: planar `f32` PCM, ресемплинг/varispeed, EQ/компрессор/gate/limiter/ducking с PDC, micro-fades/кроссфейды, pitch-preserved stretch, живой LUFS-метр и 2-pass нормализация `-14 LUFS`, `cpal` playback на `rtrb` с `ClockSeqlock` и J/K/L shuttle/reverse                                                                                                                                                             | Live MCP и headless MCP для ИИ-агентов, zero-copy GPU-конвейер и базовые кэши, L3 Render Cache — v1.1 после профилирования                        |
| `kerframe-render`: GPU-композитор `wgpu`, WGSL-шейдеры, color pipeline, передача превью в плеер без копирования через CPU, экспорт NV12/10-bit, копирование плоскостей Y/UV на GPU; `kerframe-cli`: `render`, `probe`, `encoders`, `doctor`, `bench`, `editor`                                                                                                                                                                        | Cut-Point Cache и `ResourceBroker`                                                                                                                |

## Ключевые возможности

- **Общий таймлайн с ИИ-агентом:** человек и агент правят один проект; любое действие агента откатывается одним `Ctrl+Z`; агент рендерит батчи кадров/контакт-листы и находит тишину без ML.
- **Монтаж:** ripple/linked/J-L-cut, мультивыделение, Copy/Paste Attributes, угловые ручки фейдов, Track Lock/Hide, удаление пустот, маркеры, J/K/L shuttle, авто-раскладка многодорожечных OBS-записей.
- **Геймплей и YouTube:** 10-bit H.264/HEVC/AV1, вертикальные `9:16` шортсы с режимом `Fill/Cover`, экспорт диапазона In/Out, пресеты `YouTube 1080p60` / `YouTube 4K60` / `Discord 10 MB` / `Master 10-bit`, Smart Cut (v1.1: lossless-копирование неизменённых closed GOP с перекодированием только границ/эффектов), раскладки клавиш Vegas и Premiere/Resolve.
- **Звук:** низкая задержка мониторинга, Audio Conform-кэш для мгновенного скраббинга и реверса, pitch-preserved time-stretch, micro-fades и кроссфейды, EQ/компрессор/gate/limiter/ducking, живой LUFS-метр в превью, 2-pass нормализация `-14 LUFS` при экспорте, режим моно-микрофона.
- **Цвет и прозрачность:** линейный `Rgba16Float`-композитинг, sRGB/PQ/HLG-пайплайн, HDR→SDR tone mapping, GPU-скопы, `.cube` LUT в корректном working-gamma, маски; `TimeRemap` (`Constant`/`SpeedCurve`/`FreezeFrame`), переходы и Compound/Adjustment-слои в модели проекта.
- **Производительность:** UI и превью работают на едином `GpuContext` через `vendor/iced_wgpu` (`DeviceFactory` после выбора surface-совместимого адаптера; `wgpu::TextureView` без копий и shared handles), фоновый экспорт — на изолированном контексте; минимальный `RenderDag` и `Transient Texture Pool` с логическими размерами/`uv_clamp_min`/`uv_clamp_max`/`AVCHROMA_LOC` из метаданных, растровый композитор с 1-слойным YUV→YUV fast path (чистый passthrough — GPU-копия плоскостей), прямой `rsmpeg`-экспорт, 3-стадийный конвейер `Decode → GPU Composite → Encode + Mux`, zero-copy `VideoToolbox → IOSurface → Metal` / `D3D12VA → DX12` / `Vulkan Video → Vulkan`. Windows-экспорт всегда идёт через `wgpu DX12`: нативный `AV_PIX_FMT_D3D12` при прямой поддержке энкодера либо один Shared NT Handle только на финальном кольце 3–4 текстур `NV12`/`P010` (промежуточные `Rgba16Float` в DX12 с DCC), иначе pinned staging. В v1.0 доступны `ResourceBroker` (HW-сессии, VRAM, дисковый I/O с закрытием HW-сессий превью при старте экспорта), Dynamic Scrub Downscale, All-Intra прокси, L1/L2-кэши, Audio Conform и Audio Pass 1 параллельно видео-экспорту; Cut-Point Cache и GOP/reverse burst входят в кэш-слой превью, Smart Cut — v1.1, tile-fused композитор, L3 Render Cache и Parallel Segment Export — opt-in v1.1 после профилирования `kerframe bench`.
- **Дизайн-система:** `Shadcn Zinc` по умолчанию, темы JSON (`Catppuccin`, `Tokyo Night`, `Gruvbox` и пользовательские), нейтральная подложка плеера (`lock_viewport_neutral`), HUD с телеметрией.

## Quick Start

Требования: Rust (Edition 2024, stable), FFmpeg **8.x** shared libraries + dev-заголовки (FFmpeg 9.x не поддерживается).

**macOS (Homebrew):**

```bash
brew install ffmpeg@8
make test          # Makefile сам подхватывает keg-only ffmpeg@8
cargo test --workspace  # .cargo/config.toml также направляет pkg-config на ffmpeg@8
```

**Windows x64 (PowerShell):**

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\setup-ffmpeg-win.ps1
cargo test --workspace
```

**Linux x64:** скрипт ставит pinned LGPL shared FFmpeg 8.0 в `~/.local/share/kerframe/ffmpeg8` (переопределяется `FFMPEG8_PREFIX`), не трогая системный FFmpeg 9.x; нужны `pkg-config` и `libclang`/`clang` (`libclang-dev`):

```bash
./scripts/setup-ffmpeg-linux.sh
cargo clean -p rusty_ffmpeg -p rsmpeg   # сбросить кэш сборки после установки FFmpeg 8
make check-ffmpeg
cargo test --workspace                  # link-search, rpath и тестовые хелперы находят локальный FFmpeg 8; или make test
```

Системный FFmpeg 8.x с dev-заголовками тоже подходит: `scripts/pkg-config-ffmpeg8.sh` и `Makefile` автоматически предпочитают `FFMPEG8_PREFIX`, `~/.local/share/kerframe/ffmpeg8`, `/opt/ffmpeg8` и Homebrew `ffmpeg@8`. При установке в нестандартный путь экспортируйте `FFMPEG8_PREFIX`. В Linux-сборке для всех крейтов прописывается `rustc-link-search` на `libdir` FFmpeg 8, чтобы линкер не выбрал системный FFmpeg 9 из `/usr/lib`, а в dev-профиле — `rpath` на этот `libdir`; для релизной упаковки с `KERFRAME_RELEASE_BUILD=1` используется `$ORIGIN/lib`.

**CLI уже сегодня:**

```bash
cargo run -p kerframe-cli -- encoders
cargo run -p kerframe-cli -- probe clip.mp4
cargo run -p kerframe-cli -- render project.kerframe.json out.mp4 --encoder libopenh264
```

## Документация

| Документ                                               | Содержание                                                       |
| :----------------------------------------------------- | :--------------------------------------------------------------- |
| [`AGENTS.md`](AGENTS.md)                               | Корневая карта: DAG крейтов, Non-Goals, инварианты, гейты        |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)         | Границы системы, потоки, владение, координаты, цвет, лицензия    |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md)           | Модель данных, `.kerframe.json`, команды, транзакции             |
| [`docs/MEDIA_AND_RENDER.md`](docs/MEDIA_AND_RENDER.md) | Декодер, шейдеры, экспорт, аудио, диагностика и устойчивость FFI |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md)       | `Shadcn Zinc`, темы, раскладка UI, HUD и окно экспорта           |
| [`docs/MCP_SPEC.md`](docs/MCP_SPEC.md)                 | MCP-транспорт, `McpHost` и инструменты                           |
| [`docs/ROADMAP.md`](docs/ROADMAP.md)                   | Фазы, чеклисты и Definition of Done                              |

## Лицензия

Исходный код и документация распространяются по лицензии **MIT** (`LICENSE`). Официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (`libopenh264`/`libsvtav1`, без `libx264`/`libx265`); GPLv3-сборка FFmpeg в официальные релизы не включается. Уведомления сторонних компонентов (шрифты `Geist`/`Geist Mono`/`Inter`/`JetBrains Mono` под SIL OFL 1.1, LGPL FFmpeg и др.) входят в `THIRD_PARTY_LICENSES` релизного архива. Подробности — в [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) 5.2.
