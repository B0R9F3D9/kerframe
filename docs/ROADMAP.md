# Kerframe — Дорожная карта (Phased Roadmap)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Это живой бэклог проекта: отмечай выполненные пункты `[x]` только после фактической проверки и прохождения Definition of Done.
>
> **Текущий статус:** Фаза 1 завершена. Cargo workspace, `kerframe-core`, `kerframe-media`, `kerframe-render` и `kerframe-cli` (подкоманды `render`, `probe`, `encoders`) реализованы и проходят общие гейты; перед Фазой 2 выполняется мини-шаг 1.5, Фаза 2 не начата. Пункты чеклиста отмечаются `[x]` только после выполнения соответствующих критериев и Definition of Done.

## Правила ведения бэклога

- Порядок работ: мини-шаг 1.5 → Фаза 2 (аудио, прямой экспорт, VFR) → Фаза 3 (быстрый GUI) → Фаза 4 (монтаж Pro и оптимизация трафика VRAM) → Фаза 5 (Live MCP) → Фаза 6 (Zero-Copy и v1.0). Фазы выполняются последовательно.
- Задача отмечается `[x]` после прохождения общих гейтов; фаза закрывается только когда отмечены все её задачи и все пункты Definition of Done.
- При изменении `kerframe-core` обязательно добавляются/обновляются unit-тесты транзакций, `Undo/Redo` и кейфреймов.
- При изменении `kerframe-render` обязательно обновляются/проходят golden-frame тесты.
- При изменении аудио-движка (`kerframe-audio`) добавляются детерминированные offline-тесты PCM/DSP (эталонный микс с допуском), а при изменении формата/декодера — тесты VFR и A/V sync.
- Если задача оказалась декомпозирована, подпункты добавляются в этот файл, а не трекаются вне него.

## Общие гейты (обязательны для каждой фазы)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## Фаза 1: Фундамент и Headless-рендер (Vertical Slice)

- **Цель:** доказать работоспособность связки `kerframe-core` + `kerframe-media` + `kerframe-render` без GUI.

### Задачи

- [x] **1.1.** Создать Cargo Workspace и настроить сборку `rsmpeg` (FFmpeg libs) под Windows/Linux/macOS в соответствии с контрактом [`ARCHITECTURE.md`](ARCHITECTURE.md) 5.2 (динамическая линковка: `pkg-config`/`FFMPEG_PKG_CONFIG_PATH` на Linux/macOS и `FFMPEG_LIBS_DIR`/`FFMPEG_INCLUDE_DIR`/`FFMPEG_LINK_MODE=dynamic` на Windows, `scripts/setup-ffmpeg-win.ps1`).
- [x] **1.2.** Реализовать `kerframe-core`: `Project`, `Timeline`, `Clip`, `Animated<T>`, `Transaction`, `Undo/Redo`, JSON-сериализация (`.kerframe.json`) по [`CORE_SCHEMA.md`](CORE_SCHEMA.md), с unit-тестами.
- [x] **1.3.** Реализовать `kerframe-media`: `ffprobe` импорт, `rsmpeg` декодер кадров (CPU + HW fallback), аудио-декод в `f32` PCM-блоки (по `AudioParams.stream_index`, без FFI в других крейтах), базовый LRU-кэш, фоновую генерацию `.peaks` (единственный владелец `.peaks` — `kerframe-media`).
- [x] **1.4.** Реализовать `kerframe-render`: `wgpu` offscreen-композитор, чистый WGSL-шейдер `NV12 → RGBA16F` (без WESL, через `include_str!`, с учётом матрицы/диапазона), базовый Layer Uber-Shader (transform, crop, alpha) по контрактам координат и цвета; общие DTO `ExportConfig`/`ExportStatus`/`ExportCommand`/`EncoderInfo`/`AudioPeaks` — в `kerframe-core`.
- [x] **1.5.** Реализовать видео-экспорт через pipe в `ffmpeg` CLI (без аудио-микса: `ExportService` передаёт `None` вместо `AudioSampleSource`; аудио подключается в Фазе 2) + 1-кадровый автодетект энкодеров (честный тест активного `ffmpeg` без хардкод-банов; официальная сборка использует LGPL-вариант FFmpeg без `libx264`/`libx265`).

### Definition of Done

- [x] CLI-команда принимает JSON-проект с 2 видеодорожками (одна с альфой), применяет кроп и трансформ на GPU и рендерит валидный видео-MP4 (без аудиодорожки; аудио-микс подключается в Фазе 2) с записью таймингов стадий в диагностический журнал.
- [x] `render_frame(project, time_us)` детерминирован; golden-frame тесты `kerframe-render` и unit-тесты `kerframe-core` проходят.
- [x] Соблюдены контракты единой версии `wgpu`, цветового/альфа-пайплайна и чётных размеров вывода.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-core
cargo test -p kerframe-render
```

Плюс ручная проверка: полученный MP4 открывается и визуально соответствует двум слоям с альфой, кропом и трансформом; в диагностическом журнале присутствуют тайминги стадий.

---

## Мини-шаг 1.5: Подготовка к Фазе 2

- **Цель:** закрыть риски, которые нельзя откладывать до Фазы 6: копирование кадров на границе `FrameProvider`, кросс-платформенную валидацию алиаса output-буфера и контракт `ExportConfig` для экспорта диапазона и аудио. LUFS-контракт (живой метр в превью, 2-pass нормализация при экспорте) уже зафиксирован в [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 3.1/3.3 и [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7.

### Задачи

- [ ] **1.5.1.** Убрать копирование на границе `FrameProvider`: возвращать `Result<Arc<DecodedFrame>, MediaError>` (0 копий на cache-hit) и обернуть кадр в `FramePayload::Cpu(Arc<DecodedFrame>)` — один `Arc` на кадр, без вложенного `Arc<CpuFrame>` — с заделом на `FramePayload::Gpu(ExternalSurface)` для zero-copy Фазы 6, чтобы не переписывать контракты между `kerframe-media`, `kerframe-render` и `kerframe-ui` позже.
- [ ] **1.5.2.** Прогнать `kerframe-render` с включённой валидацией `wgpu` на Windows DX12 и Linux Vulkan (на macOS Metal уже выполнено) для проверки алиаса `binding(2)`/`binding(3)` на одном выходном буфере (10-bit Y-пары) и добавить базовый CI-workflow (GitHub Actions) для этого прогона на software-адаптерах — `WARP` (Windows DX12) и `llvmpipe` (Linux Vulkan) — и Metal на macOS. Стандартные раннеры без аппаратных GPU достаточны для валидации `wgpu`/`naga` и алиаса.
- [ ] **1.5.3.** Расширить `ExportConfig` (и [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.7): диапазон экспорта `range: Option<(TimeUs, TimeUs)>` (In/Out), аудиокодек (`AAC` по умолчанию для MP4, `Opus` для MKV/WebM; битрейт), целевой LUFS; добавить в `kerframe-core::export` пресеты (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB`) и калькулятор битрейта под целевой размер по длительности.

### Definition of Done

- [ ] `FrameProvider` не копирует плоскости на cache-hit; `FramePayload::Cpu(Arc<DecodedFrame>)`/`FramePayload::Gpu` зафиксированы как единый контракт кадра с одним `Arc` для медиа/рендера/UI.
- [ ] `cargo test -p kerframe-render` с валидацией зелёный в базовом CI на software-адаптерах DX12 (`WARP`, Windows), Vulkan (`llvmpipe`, Linux) и Metal (macOS); алиас `binding(2)`/`binding(3)` подтверждён на всех трёх бэкендах.
- [ ] `ExportConfig` содержит `range`, настройки аудиокодека/битрейта (с дефолтами `AAC`/MP4, `Opus`/MKV-WebM), целевой LUFS; пресеты и калькулятор размера покрыты unit-тестами.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-core
cargo test -p kerframe-render
```

Плюс ручная/CI-проверка `kerframe-render` на DX12 (Windows), Vulkan (Linux) и Metal (macOS).

---

## Фаза 2: Аудио-движок, прямой экспорт и VFR

- **Цель:** полноценный детерминированный аудио-движок (real-time превью и offline-экспорт), надёжный прямой экспорт видео+аудио через `rsmpeg` без двойного pipe и корректная работа с VFR до появления GUI.

### Задачи

- [ ] **2.1.** Реализовать ядро `kerframe-audio`: приём готовых `f32` PCM-блоков от `kerframe-media` (без `rsmpeg` и FFI в `kerframe-audio`), `rubato` (включая varispeed при `speed != 1.0`), `f32` микшер, `cpal` playback (lock-free `rtrb`, мастер-клок `playhead_us`). Добавить выходной ресемплер `project_rate → device_rate` (устройства 44.1/48/96 кГц, Bluetooth-наушники, аудиоинтерфейсы) и автоматическое переоткрытие `cpal`-потока при смене/отключении устройства (WASAPI/CoreAudio) без краша и без блокировки callback. `.peaks` не генерирует — владельцем кэша пиков является `kerframe-media` (задача 1.3).
- [ ] **2.2.** Добавить micro-fades и аудио-переходы: автоматические короткие fade-in/out (5–20 мс) на склейках речи для устранения цифровых щелчков; fade in/out из `AudioParams`; `Audio Crossfade` на стыке соседних аудио-клипов одной дорожки (модель/команды — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.8).
- [ ] **2.3.** Реализовать базовую цепочку обработки звука: 3-полосный EQ, компрессор, noise gate, peak limiter и volume envelopes/ducking (приглушение музыки под голосом по огибающей/сайдчейну). Зафиксировать LUFS-контракт: в real-time превью — живой LUFS-метр (Momentary / Short-term / Integrated), ручной Master Gain и True Peak Limiter (интегральный `-14 LUFS` в реальном времени невозможен); в offline-экспорте — опциональная 2-pass нормализация (1-й проход измеряет итоговый микс, 2-й применяет точный коэффициент к целевому LUFS, по умолчанию `-14 LUFS` для YouTube, ITU-R BS.1770 / EBU R128). Всё детерминировано в превью и offline-экспорте.
- [ ] **2.4.** Реализовать в Фазе 2 прямой энкодер/муксер на `rsmpeg` (GPU-независимый RAM-путь): безопасная обёртка в `kerframe-media` над `AVCodecContext` + `AVFormatContext`, приём кадров как `AVFrame` из RAM (без GPU zero-copy на первом этапе), кодирование и муксинг видео и аудио в один контейнер без `stdin`-pipe и без второго pipe/канала в процесс `ffmpeg` (исключает дедлоки A/V-муксера и копирование через OS pipe). `ffmpeg` CLI остаётся только для `Fast Lossless (-c copy)`, опционального `Extra FFmpeg Args` и fallback для неподдерживаемых платформ/энкодеров; интерфейс обёртки сразу проектируется под будущий GPU-resident zero-copy (Фаза 6).
- [ ] **2.5.** Реализовать развязанный многопоточный конвейер экспорта (decoupled pipeline stages): **владелец цикла — `kerframe-render::export`**, который принимает `Option<Box<dyn AudioSampleSource>>`, вызывает безопасные декодер и `MediaEncoder` из `kerframe-media`, и сам крутит независимые стадии с ограниченными кольцевыми буферами/каналами (3–4 слота) — потоки `Decode` (по одному на активный трек) → `GPU Composite` через `Compositor` (2–3 кадра в полёте, не ждёт декод следующего кадра и энкодер) → `Encode + Mux` (`MediaEncoder`, параллельно с композитингом следующего кадра); пропускная способность упирается в `max(Decode, GPU, Encode)`, а не в их сумму. `kerframe-cli::ExportService` только собирает зависимости (декодер/`MediaEncoder`, `Compositor`), создаёт адаптер `AudioSampleSource` над offline-микшером `kerframe-audio`, передаёт его в `kerframe-render::export`, запускает фоновую задачу и прокидывает `ExportStatus` в UI/MCP (без прямой зависимости между `kerframe-render` и `kerframe-audio`); полный цикл экспорта тестируется в `kerframe-render` без `kerframe-cli`. Поддержать `include_audio`, целевой LUFS, аудиокодек/битрейт (`AAC`/MP4, `Opus`/MKV-WebM) и `range` (In/Out) из `ExportConfig`, вести телеметрию стадий `Decode`/`Composite`/`Encode`/`AudioMix`.
- [ ] **2.6.** Обеспечить корректную работу с VFR (Variable Frame Rate) до первого GUI-релиза: маппинг времени исходника строго по реальным PTS кадров (индекс `PTS → кадр`/поиск по времени вместо `frame_index / fps`), выбор кадра и позиция в исходнике по `pts_us`, длительность/смещения клипов и сохранение тайминга в прокси, предупреждение в UI/`import_asset`, отсутствие накопленного A/V дрейфа на длинных VFR-записях (телефоны, OBS/ShadowPlay), тесты дрейфа на длинных VFR-фикстурах.

### Definition of Done

- [ ] `kerframe-audio` принимает готовые `f32` PCM-блоки от `kerframe-media` без `rsmpeg`/FFI, поддерживает ресемплинг/varispeed, выходной ресемплер `project_rate → device_rate`, `cpal` playback с lock-free `rtrb` и мастер-клоком `playhead_us`; смена/отключение аудиоустройства переоткрывает поток без краша и блокировки callback.
- [ ] Звук проходит цепочку EQ → compressor → noise gate → limiter → ducking; на склейках нет щелчков (micro-fades/кроссфейды); в превью работают живой LUFS-метр (Momentary / Short-term / Integrated), ручной Master Gain и True Peak Limiter; offline-экспорт выполняет опциональную 2-pass нормализацию к целевому LUFS (`-14 LUFS` по умолчанию); аудио-микс детерминирован в real-time и offline.
- [ ] Экспорт идёт через прямой `rsmpeg`-энкодер/муксер (`AVCodecContext`/`AVFormatContext`) и развязанный 3-стадийный конвейер (Decode / GPU Composite / Encode+Mux работают параллельно с ограниченными очередями); владелец цикла — `kerframe-render::export`, `ExportService` только собирает зависимости и прокидывает статус, видео и аудио сводятся в валидный контейнер без двойного pipe; `ffmpeg` CLI используется только для Fast Lossless/Extra Args/fallback (с аудио во временном WAV/PCM-файле как втором входе `-i`).
- [ ] VFR-исходники воспроизводятся и экспортируются без расхождения A/V на длительном таймлайне; тесты `PTS → кадр` и дрейфа проходят.
- [ ] Проверки DoD пройдены.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-audio
cargo test -p kerframe-media
cargo test -p kerframe-cli
```

Плюс ручная/интеграционная проверка: экспорт проекта с аудио через `kerframe-cli` даёт валидный MP4 с синхронной аудиодорожкой, прошедшей цепочку обработки и 2-pass LUFS-нормализацию; offline-микс детерминирован; VFR-фикстуры не дают A/V дрейфа.

---

## Фаза 3: Быстрый GUI-редактор на `Iced`

- **Цель:** полноценный интерактивный NLE для повседневного монтажа с отзывчивым скраббингом и склейками (уровень «Zed + Vegas Pro»): базовая дизайн-система, эргономика таймлайна, связь с готовым аудио-движком и защита от потери проекта.

### Задачи

- [ ] **3.1.** Спроектировать `kerframe-ui/src/theme/` (`ThemeTokens`, `Shadcn Zinc` по умолчанию, `iced_adapter`) и базовый набор стилевых хелперов `kerframe-ui/src/style/` + подключить шрифты `Geist` / `Geist Mono` (fallback `Inter` / `JetBrains Mono`) + базовый `settings.json` (выбранная тема и `lock_viewport_neutral`, default `true`).
- [ ] **3.2.** Собрать `kerframe-ui` на `iced`: окно плеера через `iced_wgpu` custom shader (zero-copy), переключатель разрешения превью (`Full | 1/2 | 1/4 | 1/8`), режим прокси/уменьшенного кадра для превью при отсутствии zero-copy. Один и тот же `FrameKey` (например, 30 FPS видео на 120 Гц мониторе) не перезаливается повторно, а `LayerFrameCache` не сбрасывается при движении мыши/UI-взаимодействиях; при отсутствии zero-copy загрузка текстур не блокирует UI-поток.
- [ ] **3.3.** Написать кастомный виджет таймлайна на `iced::widget::Canvas` с **двухслойной архитектурой**: статичный кэш-слой (клипы, волны, линейка — перерисовывается только при смене `revision`/зума/скролла/темы) и лёгкий оверлей (вертикальная линия playhead); playhead и VU-метры читают `Arc<AtomicI64>` (`playhead_us`) и атомарные уровни пиков напрямую, без пересборки всего UI-дерева `App::update` на 60–120 Гц. Зум, скраббинг, drag-and-drop, razor/split, waveform, snapping; все цвета/метрики — из `ThemeTokens`.
- [ ] **3.4.** Реализовать эргономику таймлайна: **мультивыделение** (marquee/box select, `Shift`/`Ctrl`-клик; групповое перемещение/удаление/mute/громкость/разрезание одной транзакцией), **Copy/Paste Attributes** (перенос кропа, масштаба, цветокоррекции, аудио-цепочки с клипа на группу клипов), **угловые ручки фейдов прямо на клипе** (потянул верхний левый/правый угол — плавный Video Fade через `video_fade_in_us`/`video_fade_out_us` или Audio Fade через `AudioParams.fade_*` без инспектора и без изменения кейфреймов `opacity`), **Track Lock** (замок защищает дорожку от ripple-edit/случайного разреза), **Track Hide** (глаз для видеодорожки) и ресайз высоты дорожек (UI-состояние сессии, не пишется в `Project`/`Undo/Redo`; развернуть аудио под waveform), **Ripple Delete Gap** (клик по пустому промежутку + `Del` схлопывает дыру).
- [ ] **3.5.** Реализовать эргономику склеек: **Ripple Edit / Ripple Delete** (удаление/обрезка со сдвигом всего справа налево), **Linked A/V** (видео и звук двигаются/режутся вместе) и **J/L-cut** (модификатор, например `Alt`-drag, вытягивает край аудио под соседний кадр); команды `RippleDelete`/`RippleTrimClip`/`RippleDeleteGap` и группы связей — в модели.
- [ ] **3.6.** Добавить маркеры таймлайна (время, имя, цвет; отображение на линейке, переход к маркеру) и **J/K/L shuttle** с фиксированными скоростями `2×/4×/8×` для быстрого отсмотра; маркеры доступны ИИ-агенту через MCP (например, «вырежи всё между маркерами A и B»).
- [ ] **3.7.** Добавить **прямые манипуляции в плеере (on-canvas gizmos)** — таскать, масштабировать, крутить и кропать изображение/вебкамеру мышью прямо на видео (без открытия инспектора) — и режим посадки **`Fill / Cover`** помимо `Contain` (кнопка «Заполнить кадр» для 16:9 → 9:16 Shorts/TikTok), зафиксированный в модели и рендере.
- [ ] **3.8.** Реализовать **авто-раскладку многодорожечных OBS-записей**: при перетаскивании MKV/MP4 с 3–4 аудиодорожками (Игра + Микрофон + Discord) автоматически раскладывать видео на видеодорожку, а аудиопотоки — на отдельные связанные аудиодорожки на таймлайне через `AudioParams.stream_index` (одной транзакцией, с возможностью отмены/ручной правки).
- [ ] **3.9.** Реализовать **Async Decode Scheduler** (перенесён из Фазы 6): параллельный декод по активным видимым трекам/клипам (отдельный воркер/слот на видимый клип), **Cut Lookahead** (за 0.5–1.5 с до конца текущего клипа заранее открывается сессия следующего клипа и кладутся первые 4–8 кадров в буфер — «мгновенные склейки»), **Latest-wins скраббинг** (новый запрос позиции отменяет/заменяет устаревший ожидающий запрос; при быстром скраббинге декодируются только ключевые кадры `AVDISCARD_NONKEY`, точный кадр додекодируется при остановке мыши), ограниченные очереди и `FramePayload::Cpu(Arc<DecodedFrame>)` (один `Arc` на кадр) без копий на cache-hit.
- [ ] **3.10.** Добавить инспектор свойств (drag-to-scrub + ввод), расширенный под звук (EQ/компрессор/gate/limiter, живой LUFS-метр Momentary/Short-term/Integrated, ручной Master Gain, True Peak Limiter, stretch mode, ducking), горячие клавиши (`Space`, `J/K/L`, `I/O`, `Ctrl+Z/Y`, ripple/linked-модификаторы), **пресеты раскладок клавиш** в `settings.json` — `Premiere/Resolve` (`C` — Razor, `V` — Select) и `Vegas` (`S` — Split прямо под курсором), Command Palette (`Ctrl+K`), панель экспорта (пресеты `YouTube 1080p60`/`YouTube 4K60`/`Discord 10 MB` с калькулятором битрейта по длительности, `In/Out` диапазон, аудиокодек `AAC`/`Opus` и битрейт, целевой LUFS) и статус-бар с телеметрией (HUD).
- [ ] **3.11.** Связать GUI и экспорт: `kerframe-cli` прокидывает в `kerframe-ui` handle (`tokio::sync::mpsc`-канал) для `StartExport(ExportConfig)` / `CancelExport` и канал событий `ExportStatus`; UI использует `kerframe-cli::ExportService` и готовый с Фазы 2 адаптер `AudioSampleSource` над offline-микшером `kerframe-audio` (без прямой зависимости между `kerframe-render` и `kerframe-audio`); `kerframe-core::export`-пресеты и калькулятор размера подключены к окну экспорта.
- [ ] **3.12.** Реализовать auto-save и crash recovery: периодический атомарный дамп `.kerframe.json`/журнала транзакций в конфиг/временную директорию, восстановление несохранённой сессии при следующем запуске с явным выбором пользователя; повреждённый recovery-файл не ломает запуск.

### Definition of Done

- [ ] Можно открыть видеофайл, порезать на таймлайне с ripple/linked-монтажом и J/L-cut, работать с мультивыделением, Copy/Paste Attributes, угловыми ручками фейдов, Track Lock/Hide/высотой дорожек, Ripple Delete Gap, on-canvas gizmos и `Fill/Cover`, авто-раскладкой многодорожечных OBS-записей, наложить второе видео и звук, расставить маркеры, воспроизвести превью с синхронизацией A/V (включая J/K/L shuttle) и экспортировать через NVENC/AMF/QSV/VideoToolbox/CPU (в LGPL-сборке CPU-энкодеры — `libopenh264`/`libsvtav1`) в строгом `Shadcn Zinc` UI без захардкоженных цветов; видео и аудио в экспорте сведены через `ExportService`/`AudioSampleSource` с поддержкой `range` (In/Out), аудиокодека и пресетов.
- [ ] Скраббинг и склейки на 4K H.265/AV1 плавные: Async Decode Scheduler с Cut Lookahead и latest-wins не даёт фризов на склейках и при перетаскивании ползунка; таймлайн не пересобирает всё UI-дерево на каждый кадр воспроизведения (двухслойный `Canvas`, атомарный `playhead_us`/уровни); один и тот же `FrameKey` не перезаливается повторно.
- [ ] `lock_viewport_neutral` соблюдается (настройка из `settings.json`, default `true`); при смене темы кэш `Canvas` сбрасывается; auto-save восстанавливает проект после аварийного завершения; пресеты раскладок `Premiere/Resolve` и `Vegas` переключаются из `settings.json`/Command Palette.
- [ ] Проверки DoD пройдены.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-ui
cargo test -p kerframe-media
```

Плюс ручная проверка в GUI: импорт (включая многодорожечный OBS), монтаж (мультивыделение, Copy/Paste Attributes, угловые фейды, Track Lock/Hide, Ripple Delete Gap, ripple/linked/J-L-cut, маркеры, J/K/L, on-canvas gizmos, Fill/Cover), плавный скраббинг и склейки 4K VFR/H.265/AV1, воспроизведение с A/V sync, обработка звука (живой LUFS-метр/Master Gain/True Peak Limiter) и экспорт рабочего энкодера, переключение превью, отсутствие визуальных хардкодов вне `ThemeTokens`, восстановление после crash-recovery.

---

## Фаза 4: Монтаж Pro и оптимизация трафика VRAM

- **Цель:** довести монтажные возможности, цвет и кастомизацию UI до уровня, достаточного для повседневной работы с 4K/HDR, и снизить трафик VRAM/шины на 50–90% за счёт прямого YUV-семплинга и single-pass экспорта (до zero-copy Фазы 6).

### Задачи

- [ ] **4.1.** Снизить трафик VRAM: кэшировать в VRAM исходные плоскости (`NV12`/`P010`) вместо `Rgba16Float` (в 3–5 раз меньше: ~12–24 МБ против ~63–84 МБ на 4K-кадр с mip-цепочкой), сэмплировать Y + UV напрямую в `layer.wgsl` для слоёв без сильного downscale (без mipmaps) — это убирает отдельный `Input Convert Pass` и ~126 МБ трафика VRAM на слой за кадр; заменить хардкод `256 MiB` в `LayerFrameCache` адаптивным бюджетом 15–20% доступной VRAM (до ~1.5–2 ГБ на RTX 4070/5060, ~512 МБ на GTX 1660S); golden-frame эквивалентность и 4K-бенчмарки.
- [ ] **4.2.** Реализовать **базовый single-pass fast path экспорта**: если на кадре один непрозрачный слой без трансформа/кропа/пространственных эффектов (70–85% кадров реального монтажа), выполнять `YUV input → YUV output` (passthrough/color-space/dither) одним compute-шейдером, минуя `work_texture`/`Rgba16Float` вообще (трафик VRAM падает в ~10 раз); проверка применимости автоматическая, при отклонении — стандартный пайплайн, результат фиксируется в диагностическом журнале и golden-frame тестах эквивалентности. Ветка `Color Grade/LUT` подключается позже в задаче 4.4 поверх WESL, чтобы не писать цветокор дважды (сначала на сыром WGSL).
- [ ] **4.3.** Добавить редактор кейфреймов (кривые easing) для трансформаций, громкости и параметров эффектов/аудио-цепочки.
- [ ] **4.4.** Подключить WESL-компоновку (общие функции/модули, совместимая с `wgpu` версия тулчейна) и дописать пост-эффекты: `Dual Kawase Blur`, `Drop Shadow`, `Color Grade + 3D LUT`, `Chroma Key`, скругления и рамки; расширить `Color Grade` параметрами Exposure, Contrast, Saturation, White Balance (Temp/Tint), Lift/Gamma/Gain и загрузкой `.cube` 3D LUT с валидацией файла; расширить single-pass fast path из 4.2 веткой `YUV input → Color Grade/LUT → YUV output` на WESL (без дублирования цветокора на сыром WGSL).
- [ ] **4.5.** Реализовать HDR → SDR tone mapping на выходе: селектируемые операторы Reinhard / BT.2390 / ACES (с экспозицией/white point), чтобы PQ/HLG-входы выше 100 нит не клиппились в белый; корректные цветовые метаданные выхода и golden-frame тесты для HDR-входов.
- [ ] **4.6.** Добавить GPU-скопы (`RGB Histogram` / `Waveform`) в превью: compute-проход (~100 строк WGSL) по `work_texture`, живой оверлей в UI, чтобы цветокоррекция выполнялась не «вслепую»; тесты детерминированности.
- [ ] **4.7.** Реализовать маски слоя: Rect / Ellipse, Feather, Invert; комбинирование масок с blur/color/chroma-key для блюра лица/ника/номера карты и сплит-скрина; оверлей масок в плеере.
- [ ] **4.8.** Добавить базовые видеопереходы на стыке двух клипов одной дорожки: `Cross-dissolve`, `Dip to Black`, `Slide/Wipe`; детерминированная длительность/хэндлы и синхронный аудио-кроссфейд при необходимости.
- [ ] **4.9.** Добавить Adjustment Layers (стек эффектов/цветокоррекции одним верхним слоем сразу на нижние дорожки) и Compound Clips (вложенные группы: плашка + текст + иконка как единый блок с анимацией).
- [ ] **4.10.** Добавить Speed Ramp (кривая скорости/кейфреймы), Reverse (обратное воспроизведение видео и аудио) и Freeze Frame (удержание кадра), а также **pitch-preserved time stretch** (перенесён из Фазы 2): выбор режима на клипе `Varispeed` (`rubato`) или `PitchPreserved` (`signalsmith-stretch`/WSOLA) для ускорения/замедления речи и туториалов с сохранением высоты тона; детерминизм real-time/offline и синхронность с видео; согласовать с правилами `source_in`/`duration`.
- [ ] **4.11.** Реализовать импорт `.srt`/`.ass`/JSON в обычные текстовые клипы на дорожке `Overlay/Text` (inline `TextClipData`, `asset_id = None`) и рендер стилизованных субтитров/текста; редактирование — теми же `SplitClip`/`MoveClip`/`TrimClip`/`SetProperty`, что и для остальных клипов.
- [ ] **4.12.** Добавить фоновую генерацию All-Intra прокси (ProRes Proxy / DNxHR LB / H.264 All-Intra) с прогрессом/отменой и режим `Fast Lossless (-c copy)` для простых нарезок; прокси привязаны к `AssetId` и инвалидируются при смене исходника (тайминг VFR сохраняется через PTS-маппинг задачи 2.6).
- [ ] **4.13.** Подключить встроенный пакет тем (`Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`), загрузку пользовательских JSON-тем из конфиг-директории и переключение темы без перезапуска через `Ctrl+K` / `Settings` с соблюдением `lock_viewport_neutral`.

### Definition of Done

- [ ] Можно собрать полноценный проект с масштабированием, блюром, масками, переходами, adjustment layer/compound clip, speed ramp/reverse/freeze frame, pitch-preserved stretch, вставками из Blender и субтитрами, редактируя 4K-исходники через All-Intra прокси.
- [ ] HDR-исходник (PQ/HLG) корректно тонмапится в SDR без пересвета; `.cube` LUT и базовый color grading дают детерминированный результат; GPU-скопы показывают живую гистограмму/waveform; VFR/PTS-тесты из Фазы 2 остаются зелёными.
- [ ] Прямой YUV-семплинг и single-pass экспорт дают измеримое снижение трафика VRAM/шины на 4K без изменения результата (golden-frame эквивалентность); адаптивный бюджет VRAM-кэша работает на картах 4–16 ГБ.
- [ ] Можно мгновенно переключать встроенные и кастомные темы с перерисовкой всех панелей и таймлайна; некорректные темы не приводят к аварийному завершению приложения; `lock_viewport_neutral` работает.
- [ ] Golden-frame тесты покрывают новые шейдеры/эффекты (включая маски, переходы, tone mapping, LUT, GPU-скопы, single-pass эквивалентность); тесты импорта субтитров и прокси проходят.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-render
cargo test -p kerframe-core
```

Плюс ручная проверка: проект с эффектами, масками, переходами, GPU-скопами, анимацией, субтитрами, HDR-исходниками и прокси; замеры трафика VRAM/4K-бенчмарков single-pass и direct YUV; переключение всех встроенных тем и пользовательской темы; проверка `lock_viewport_neutral` на светлой теме.

---

## Фаза 5: Live MCP-мост для ИИ-агентов

- **Цель:** совместный монтаж человека и агента в реальном времени, включая новые команды повседневного монтажа и маркеры.

### Задачи

- [ ] **5.1.** Интегрировать `rmcp` в `kerframe-mcp` (зависимость только от `kerframe-core`, async trait `McpHost`) и поднять локальный мост из `kerframe-cli` в фоне живого GUI-процесса (loopback/IPC, порт по умолчанию `:9420`, фактический порт в HUD); `kerframe-cli` реализует `McpHost`, прокидывает каналы в управляющий контур `kerframe-ui` и не добавляет `kerframe-ui → kerframe-mcp`.
- [ ] **5.2.** Реализовать все базовые MCP-инструменты по [`MCP_SPEC.md`](MCP_SPEC.md), включая `apply_edits` (через `McpHost` → `ProjectEngine::apply(Transaction)`) и `render_frame` (через `McpHost` → общий `Compositor`).
- [ ] **5.3.** Добавить визуальную индикацию правок агента на таймлайне (`agent_highlight`), метки `[UI]` / `[MCP]` в истории транзакций и индикатор статуса MCP в HUD телеметрии.
- [ ] **5.4.** Расширить MCP-контракт под новые возможности монтажа: маркеры в `get_project_state`/`get_timeline_slice` и управление ими через `apply_edits`; типизированные команды ripple/linked-монтажа, ripple delete gap, маркеров, copy/paste attributes (batch `SetProperty`), переходов, масок, speed ramp/reverse/freeze, pitch-preserved stretch, аудио-цепочки, ducking и adjustment/compound-клипов доступны агенту через общую схему `EditCommand`/`PropertyChange`/`AnimatedProperty` без строковых путей; `range` (In/Out) в `ExportConfig` доступен в `start_export`.
- [ ] **5.5.** Проверить сценарий: агент импортирует видео, находит паузы по `get_audio_peaks`, вырезает их ripple-удалением (в т.ч. Ripple Delete Gap) между маркерами, импортирует субтитры, добавляет эффекты/маски/переходы/анимацию, применяет аудио-цепочку и loudness-нормализацию, проверяет кадры через `render_frame`, человек правит детали руками и запускает экспорт (включая диапазон In/Out).

### Definition of Done

- [ ] Внешний MCP-клиент (Claude Code / Cursor и т.д.) управляет открытым редактором без рассинхрона UI.
- [ ] Любое действие агента откатывается по `Ctrl+Z`; невалидная транзакция не меняет проект; `render_frame` совпадает с превью/экспортом (WYSIWYG).
- [ ] Все инструменты возвращают структурированные ошибки и не блокируют UI/audio-тред; `kerframe-mcp` не тянет `wgpu`, FFmpeg, `cpal`, `iced` и зависит только от `kerframe-core` (+ `McpHost`).
- [ ] Агент может читать маркеры, резать/переставлять клипы ripple/linked-командами, задавать аудио-обработку и новые эффекты той же моделью транзакций, что и человек.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-mcp
```

Плюс ручная/интеграционная проверка с внешним MCP-клиентом по приёмочному сценарию (раздел 4) из [`MCP_SPEC.md`](MCP_SPEC.md): импорт → `get_audio_peaks` → маркеры/`apply_edits` (ripple, субтитры, эффекты, звук) → `render_frame` → ручная правка → `Ctrl+Z` → экспорт.

---

## Фаза 6: Zero-Copy, рендер-кэш и Headless MCP (v1.0)

- **Цель:** готовность к open-source релизу v1.0: headless MCP, GPU-resident zero-copy пути на нативных API, GOP-кэш, shader fusion, рендер-кэш и стабильный CI/CD на всех платформах.

### Задачи

- [ ] **6.1.** Добавить headless-режим в `kerframe-cli` для работы MCP без GUI (управляющий контур с `ProjectEngine`, `McpHost` напрямую, те же контракты инструментов и `Transaction`, что и в Live-режиме).
- [ ] **6.2.** Добавить token overrides из `settings.json` и опциональный hot-reload пользовательских тем (`notify`).
- [ ] **6.3.** Реализовать zero-copy вход GPU через `wgpu::hal` interop и `FramePayload::Gpu(ExternalSurface)`: получать от `rsmpeg` аппаратную поверхность и оборачивать её в `wgpu::Texture` через `Device::create_texture_from_hal` без `hwframe_transfer_data`/`queue.write_texture`. Приоритетные нативные пути: **macOS** `VideoToolbox → CVPixelBuffer → IOSurface → MTLTexture` (первый прототип для обкатки интерфейса `FramePayload::Gpu`); **Windows** `D3D12VA (AV_HWDEVICE_TYPE_D3D12VA) → DX12` (нативные DX12-ресурсы под `wgpu DX12`, без моста D3D11↔DX12; `D3D11VA` требует `D3D11_RESOURCE_MISC_SHARED_NTHANDLE` и кастомной меж-API синхронизации и не является приоритетом); **Linux** `Vulkan Video (AV_HWDEVICE_TYPE_VULKAN) → Vulkan` на том же `VkDevice`/очереди, что у `wgpu Vulkan` (приоритет для NVIDIA) → `CUDA (NVDEC)` → `VAAPI` для AMD/Intel (учитывая ограничения `DMA-BUF`/multi-planar/tiling; без опоры на нестабильный `nvidia-vaapi-driver`). Создание offscreen-устройства изолировано в фабрике `GpuContext::new_offscreen()`; здесь её внутренности подменяются на `wgpu::hal`-инициализацию (`wgpu_hal` + `create_device_from_hal`) с запросом сырых расширений/флагов внешней памяти (`VK_KHR_external_memory`, `VK_QUEUE_VIDEO_DECODE_BIT_KHR`, `D3D12_HEAP_FLAG_SHARED`, Metal/IOSurface-совместимость) в одном месте без правок `Compositor` и вызывающих сторон — см. [`ARCHITECTURE.md`](ARCHITECTURE.md) 5.1. При несовместимом адаптере/пиксельном формате — явный fallback через RAM с записью причины в диагностический журнал. Весь FFI/`unsafe` остаётся изолирован в `kerframe-media`, `kerframe-render` получает безопасный handle/API.
- [ ] **6.4.** Расширить прямой `rsmpeg`-энкодер (реализован в Фазе 2) до GPU-resident выхода: передача готовой GPU-текстуры напрямую в `NVENC` / `VideoToolbox` / `AMF`/`QSV`/`VAAPI` через нативные поверхности (`CVPixelBuffer`/`IOSurface`, DX12/CUDA/Vulkan-поверхности) без `copy_buffer_to_buffer → MAP_READ → pipe`; для софтовых энкодеров допустим прямой readback/энкодер без `ffmpeg` CLI; текущий RAM/CLI-путь остаётся fallback и эталоном для тестов.
- [ ] **6.5.** Добавить асинхронный prefetch ring-buffer, slab-пул и GOP-кэш (Async Decode Scheduler, Cut Lookahead и latest-wins скраббинг уже реализованы в Фазе 3, задача 3.9): фоновый воркер декодирует на 8–16 кадров вперёд в кольцевой VRAM-пул, slab-пул переиспользуемых `Vec<u8>`/поверхностей (0 аллокаций в hot path), кэш последнего декодированного GOP (2–4 с) для быстрого скраббинга назад и реверса без повторного прохода от I-кадра; превью и экспорт используют один пул/политику.
- [ ] **6.6.** Реализовать shader fusion через WESL: объединять попиксельные эффекты (Color Grading + LUT + Chroma Key + Vignette/маски и т.п.) в один сгенерированный WGSL-проход вместо серии промежуточных `Rgba16Float`-текстур; отдельные проходы оставлять только для пространственных фильтров (Kawase Blur, Drop Shadow).
- [ ] **6.7.** Добавить кэш рендера участков таймлайна (VRAM/disk) с умной инвалидацией графа: хэшировать состояние стека эффектов/слоёв, переиспользовать кэш нижних слоёв при правке верхних (Render-in-Place), тихо прогревать тяжёлые нижние слои в фоне при простое/правке верхних (фоновый Render Cache), использовать Smart Rendering/`-c copy` для нетронутых участков без эффектов; всё фиксируется в диагностическом журнале экспорта.
- [ ] **6.8.** Расширить CI/CD (GitHub Actions) от базового workflow задачи 1.5.2 (тесты `kerframe-render` на software-адаптерах DX12/Vulkan + Metal) до релизных сборок и упаковки бандлов под Windows, Linux и macOS; сохранить обязательный прогон `cargo test -p kerframe-render` на DX12 (Windows), Vulkan (Linux) и Metal (macOS), включая алиас `binding(2)`/`binding(3)`; актуализировать `README.md` под релиз v1.0, написать документацию по созданию тем и добавить в релизный архив `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для встроенных шрифтов `Geist`/`Inter`/`JetBrains Mono`, текст LGPL и уведомления для динамического FFmpeg и других сторонних компонентов).

### Definition of Done (v1.0)

- [ ] `kerframe` работает в headless-режиме MCP без GUI; live- и headless-режимы используют одни и те же контракты инструментов и `Transaction`.
- [ ] token overrides из `settings.json` и hot-reload тем работают; `lock_viewport_neutral` соблюдается; некорректные пользовательские файлы не приводят к аварийному завершению процесса.
- [ ] На поддерживаемых GPU/драйверах активен zero-copy GPU-resident путь по нативным API (`VideoToolbox → IOSurface → Metal`, `D3D12VA → DX12`, `Vulkan Video → Vulkan`): сырые кадры не совершают лишние PCIe round-trip; fallback-путь через RAM/CLI остаётся корректным и покрыт тестами; prefetch/GOP-кэш, shader fusion и фоновый рендер-кэш дают измеримый прирост на 4K и регрессионных бенчмарках.
- [ ] CI/CD собирает и тестирует проект на Windows, Linux и macOS (включая `kerframe-render` на DX12/Vulkan/Metal); `README.md` актуализирован под v1.0, документация по созданию тем опубликована; лицензия проекта — MIT (`LICENSE`), официальный релизный бандл использует LGPL-сборку FFmpeg без `libx264`/`libx265`; в релизный архив включён `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для шрифтов, LGPL и уведомления для FFmpeg и сторонних компонентов).
- [ ] Все общие гейты и golden-frame тесты проходят на всех целевых платформах.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Плюс проверка зелёной CI-матрицы (Windows / Linux / macOS), ручная проверка headless MCP-сценария, замеры zero-copy/prefetch/shader-fusion/рендер-кэша бенчмарков и проверка релизного бандла на соответствие политике MIT + LGPL FFmpeg (без `libx264`/`libx265`).

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — архитектура и техконтракты.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель данных и транзакции.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — медиа, рендер и аудио.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — дизайн-система, темы, HUD.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-инструменты и сценарий приёмки.
