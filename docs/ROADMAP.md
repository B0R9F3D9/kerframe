# Kerframe — Дорожная карта (Phased Roadmap)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Это живой бэклог проекта: отмечай выполненные пункты `[x]` только после фактической проверки и прохождения Definition of Done.
>
> **Текущий статус:** Фаза 1 завершена. Cargo workspace, `kerframe-core`, `kerframe-media`, `kerframe-render` и `kerframe-cli` (подкоманды `render`, `probe`, `encoders`) реализованы и проходят общие гейты; Фаза 2 не начата. Пункты чеклиста отмечаются `[x]` только после выполнения соответствующих критериев и Definition of Done.

## Правила ведения бэклога

- Фазы выполняются последовательно: сначала рабочий NLE с `CommandBus`, аудио-движком и GUI, затем Live MCP-мост, затем headless MCP и оптимизация рендера.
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

## Фаза 2: Аудио-движок

- **Цель:** полноценный детерминированный аудио-движок (real-time превью и offline-экспорт) с обработкой звука и подключением к экспорту.

### Задачи

- [ ] **2.1.** Реализовать ядро `kerframe-audio`: приём готовых `f32` PCM-блоков от `kerframe-media` (без `rsmpeg` и FFI в `kerframe-audio`), `rubato` (включая varispeed при `speed != 1.0`), `f32` микшер, `cpal` playback (lock-free `rtrb`, мастер-клок `playhead_us`). `.peaks` не генерирует — владельцем кэша пиков является `kerframe-media` (задача 1.3).
- [ ] **2.2.** Добавить micro-fades и аудио-переходы: автоматические короткие fade-in/out (5–20 мс) на склейках речи для устранения цифровых щелчков; fade in/out из `AudioParams`; `Audio Crossfade` на стыке соседних аудио-клипов одной дорожки (модель/команды — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 3.8).
- [ ] **2.3.** Добавить pitch-preserved time stretch для `speed != 1.0`: выбор режима на клипе (`Varispeed` через `rubato` или `PitchPreserved` через `signalsmith-stretch`/WSOLA), сохранение высоты тона речи при ускорении/замедлении, синхронность с видео и детерминизм real-time/offline.
- [ ] **2.4.** Реализовать базовую цепочку обработки звука: 3-полосный EQ, компрессор, noise gate, peak limiter и мастер-нормализация громкости к целевому LUFS (по умолчанию `-14 LUFS` для YouTube, ITU-R BS.1770 / EBU R128); volume envelopes/ducking (приглушение музыки под голосом по огибающей/сайдчейну). Всё детерминировано в превью и offline-экспорте.
- [ ] **2.5.** Подключить аудио к экспорту: в `kerframe-cli::ExportService` создать адаптер `AudioSampleSource` над offline-микшером `kerframe-audio` (с цепочкой обработки и LUFS-нормализацией) и передавать его в `kerframe-render` (без прямой зависимости между `kerframe-render` и `kerframe-audio`); поддержать `include_audio` и целевой LUFS в `ExportConfig`/`ExportService`.

### Definition of Done

- [ ] `kerframe-audio` принимает готовые `f32` PCM-блоки от `kerframe-media` без `rsmpeg`/FFI, поддерживает ресемплинг/varispeed, `cpal` playback с lock-free `rtrb` и мастер-клоком `playhead_us`; `speed != 1.0` работает в обоих режимах (`Varispeed` и pitch-preserved `PitchPreserved`).
- [ ] Звук проходит цепочку EQ → compressor → noise gate → limiter → loudness normalization (`-14 LUFS` по умолчанию), на склейках нет щелчков (micro-fades/кроссфейды), ducking/огибающие воспроизводятся одинаково в real-time и offline; аудио-микс детерминирован в real-time и offline.
- [ ] Экспорт через `kerframe-cli::ExportService` и адаптер `AudioSampleSource` сводит видео и аудио в валидный MP4 с синхронной аудиодорожкой.
- [ ] Проверки DoD пройдены.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-audio
cargo test -p kerframe-cli
```

Плюс ручная/интеграционная проверка: экспорт проекта с аудио через `kerframe-cli` даёт валидный MP4 с синхронной аудиодорожкой, прошедшей цепочку обработки и LUFS-нормализацию; offline-микс детерминирован.

---

## Фаза 3: GUI-редактор на `Iced`

- **Цель:** полноценный интерактивный NLE для повседневного монтажа — с базовой дизайн-системой, эргономикой таймлайна, связью с готовым аудио-движком и защитой от потери проекта.

### Задачи

- [ ] **3.1.** Спроектировать `kerframe-ui/src/theme/` (`ThemeTokens`, `Shadcn Zinc` по умолчанию, `iced_adapter`) и базовый набор стилевых хелперов `kerframe-ui/src/style/` + подключить шрифты `Geist` / `Geist Mono` (fallback `Inter` / `JetBrains Mono`) + базовый `settings.json` (выбранная тема и `lock_viewport_neutral`, default `true`).
- [ ] **3.2.** Собрать `kerframe-ui` на `iced`: окно плеера через `iced_wgpu` custom shader (zero-copy), переключатель разрешения превью (`Full | 1/2 | 1/4 | 1/8`).
- [ ] **3.3.** Написать кастомный виджет таймлайна на `iced::widget::Canvas` (зум, скраббинг, drag-and-drop, razor/split, waveform, snapping), полностью завязанный на `ThemeTokens`.
- [ ] **3.4.** Реализовать эргономику склеек: **Ripple Edit / Ripple Delete** (удаление/обрезка со сдвигом всего справа налево), **Linked A/V** (видео и звук двигаются/режутся вместе) и **J/L-cut** (модификатор, например `Alt`-drag, вытягивает край аудио под соседний кадр); команды `RippleDelete`/`RippleTrimClip` и группы связей — в модели.
- [ ] **3.5.** Добавить маркеры таймлайна (время, имя, цвет; отображение на линейке, переход к маркеру) и **J/K/L shuttle** с фиксированными скоростями `2×/4×/8×` для быстрого отсмотра; маркеры доступны ИИ-агенту через MCP (например, «вырежи всё между маркерами A и B»).
- [ ] **3.6.** Добавить инспектор свойств (drag-to-scrub + ввод), расширенный под звук (EQ/компрессор/gate/limiter/LUFS, stretch mode, ducking), горячие клавиши (`Space`, `J/K/L`, `I/O`, `Ctrl+Z/Y`, ripple/linked-модификаторы), Command Palette (`Ctrl+K`), панель экспорта и статус-бар с телеметрией (HUD).
- [ ] **3.7.** Связать GUI и экспорт: `kerframe-cli` прокидывает в `kerframe-ui` handle (`tokio::sync::mpsc`-канал) для `StartExport(ExportConfig)` / `CancelExport` и канал событий `ExportStatus`; UI использует `kerframe-cli::ExportService` и готовый с Фазы 2 адаптер `AudioSampleSource` над offline-микшером `kerframe-audio` (без прямой зависимости между `kerframe-render` и `kerframe-audio`).
- [ ] **3.8.** Реализовать auto-save и crash recovery: периодический атомарный дамп `.kerframe.json`/журнала транзакций в конфиг/временную директорию, восстановление несохранённой сессии при следующем запуске с явным выбором пользователя; повреждённый recovery-файл не ломает запуск.

### Definition of Done

- [ ] Можно открыть видеофайл, порезать на таймлайне с ripple/linked-монтажом и J/L-cut, наложить второе видео и звук, расставить маркеры, воспроизвести превью с синхронизацией A/V (включая J/K/L shuttle) и экспортировать через NVENC/AMF/QSV/VideoToolbox/CPU (в LGPL-сборке CPU-энкодеры — `libopenh264`/`libsvtav1`) в строгом `Shadcn Zinc` UI без захардкоженных цветов; видео и аудио в экспорте сведены через `ExportService`/`AudioSampleSource`.
- [ ] `lock_viewport_neutral` соблюдается (настройка из `settings.json`, default `true`); при смене темы кэш `Canvas` сбрасывается; auto-save восстанавливает проект после аварийного завершения.
- [ ] Проверки DoD пройдены.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-ui
```

Плюс ручная проверка в GUI: импорт, монтаж (ripple/linked/J-L-cut, маркеры, J/K/L), воспроизведение с A/V sync, обработка звука и экспорт рабочего энкодера, переключение превью, отсутствие визуальных хардкодов вне `ThemeTokens`, восстановление после crash-recovery.

---

## Фаза 4: Эффекты, кейфреймы, цвет, субтитры, прокси и темизация

- **Цель:** довести монтажные возможности, цвет и кастомизацию UI до уровня, достаточного для повседневной работы с 4K/HDR/VFR исходниками.

### Задачи

- [ ] **4.1.** Добавить редактор кейфреймов (кривые easing) для трансформаций, громкости и параметров эффектов/аудио-цепочки.
- [ ] **4.2.** Подключить WESL-компоновку (общие функции/модули, совместимая с `wgpu` версия тулчейна) и дописать пост-эффекты: `Dual Kawase Blur`, `Drop Shadow`, `Color Grade + 3D LUT`, `Chroma Key`, скругления и рамки; расширить `Color Grade` параметрами Exposure, Contrast, Saturation, White Balance (Temp/Tint), Lift/Gamma/Gain и загрузкой `.cube` 3D LUT с валидацией файла.
- [ ] **4.3.** Реализовать HDR → SDR tone mapping на выходе: селектируемые операторы Reinhard / BT.2390 / ACES (с экспозицией/white point), чтобы PQ/HLG-входы выше 100 нит не клиппились в белый; корректные цветовые метаданные выхода и golden-frame тесты для HDR-входов.
- [ ] **4.4.** Реализовать маски слоя: Rect / Ellipse, Feather, Invert; комбинирование масок с blur/color/chroma-key для блюра лица/ника/номера карты и сплит-скрина; оверлей масок в плеере.
- [ ] **4.5.** Добавить базовые видеопереходы на стыке двух клипов одной дорожки: `Cross-dissolve`, `Dip to Black`, `Slide/Wipe`; детерминированная длительность/хэндлы и синхронный аудио-кроссфейд при необходимости.
- [ ] **4.6.** Добавить Adjustment Layers (стек эффектов/цветокоррекции одним верхним слоем сразу на нижние дорожки) и Compound Clips (вложенные группы: плашка + текст + иконка как единый блок с анимацией).
- [ ] **4.7.** Добавить Speed Ramp (кривая скорости/кейфреймы), Reverse (обратное воспроизведение видео и аудио) и Freeze Frame (удержание кадра); согласовать с pitch-preserved stretch и правилами `source_in`/`duration`.
- [ ] **4.8.** Реализовать импорт `.srt`/`.ass`/JSON в обычные текстовые клипы на дорожке `Overlay/Text` (inline `TextClipData`, `asset_id = None`) и рендер стилизованных субтитров/текста; редактирование — теми же `SplitClip`/`MoveClip`/`TrimClip`/`SetProperty`, что и для остальных клипов.
- [ ] **4.9.** Обеспечить корректную работу с VFR (Variable Frame Rate): маппинг времени исходника строго по реальным PTS кадров (индекс `PTS → кадр`/поиск по времени вместо `frame_index / fps`), отсутствие накопленного A/V дрейфа на длинных VFR-записях (телефоны, OBS/ShadowPlay), предупреждение в UI/`import_asset`, сохранение тайминга в прокси.
- [ ] **4.10.** Добавить фоновую генерацию All-Intra прокси (ProRes Proxy / DNxHR LB / H.264 All-Intra) с прогрессом/отменой и режим `Fast Lossless (-c copy)` для простых нарезок; прокси привязаны к `AssetId` и инвалидируются при смене исходника.
- [ ] **4.11.** Подключить встроенный пакет тем (`Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`), загрузку пользовательских JSON-тем из конфиг-директории и переключение темы без перезапуска через `Ctrl+K` / `Settings` с соблюдением `lock_viewport_neutral`.

### Definition of Done

- [ ] Можно собрать полноценный проект с масштабированием, блюром, масками, переходами, adjustment layer/compound clip, speed ramp/reverse/freeze frame, вставками из Blender и субтитрами, редактируя 4K-исходники через All-Intra прокси.
- [ ] HDR-исходник (PQ/HLG) корректно тонмапится в SDR без пересвета; `.cube` LUT и базовый color grading дают детерминированный результат; VFR-исходники воспроизводятся и экспортируются без расхождения A/V на длительном таймлайне.
- [ ] Можно мгновенно переключать встроенные и кастомные темы с перерисовкой всех панелей и таймлайна; некорректные темы не приводят к аварийному завершению приложения; `lock_viewport_neutral` работает.
- [ ] Golden-frame тесты покрывают новые шейдеры/эффекты (включая маски, переходы, tone mapping, LUT); тесты импорта субтитров, VFR/PTS-drift, прокси и тем проходят.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-render
cargo test -p kerframe-core
```

Плюс ручная проверка: проект с эффектами, масками, переходами, анимацией, субтитрами, HDR/VFR исходниками и прокси; переключение всех встроенных тем и пользовательской темы; проверка `lock_viewport_neutral` на светлой теме.

---

## Фаза 5: Live MCP-мост для ИИ-агентов

- **Цель:** совместный монтаж человека и агента в реальном времени, включая новые команды повседневного монтажа и маркеры.

### Задачи

- [ ] **5.1.** Интегрировать `rmcp` в `kerframe-mcp` (зависимость только от `kerframe-core`, async trait `McpHost`) и поднять локальный мост из `kerframe-cli` в фоне живого GUI-процесса (loopback/IPC, порт по умолчанию `:9420`, фактический порт в HUD); `kerframe-cli` реализует `McpHost`, прокидывает каналы в управляющий контур `kerframe-ui` и не добавляет `kerframe-ui → kerframe-mcp`.
- [ ] **5.2.** Реализовать все базовые MCP-инструменты по [`MCP_SPEC.md`](MCP_SPEC.md), включая `apply_edits` (через `McpHost` → `ProjectEngine::apply(Transaction)`) и `render_frame` (через `McpHost` → общий `Compositor`).
- [ ] **5.3.** Добавить визуальную индикацию правок агента на таймлайне (`agent_highlight`), метки `[UI]` / `[MCP]` в истории транзакций и индикатор статуса MCP в HUD телеметрии.
- [ ] **5.4.** Расширить MCP-контракт под новые возможности монтажа: маркеры в `get_project_state`/`get_timeline_slice` и управление ими через `apply_edits`; типизированные команды ripple/linked-монтажа, маркеров, переходов, масок, speed ramp/reverse/freeze, аудио-цепочки, ducking и adjustment/compound-клипов доступны агенту через общую схему `EditCommand`/`PropertyChange`/`AnimatedProperty` без строковых путей.
- [ ] **5.5.** Проверить сценарий: агент импортирует видео, находит паузы по `get_audio_peaks`, вырезает их ripple-удалением между маркерами, импортирует субтитры, добавляет эффекты/маски/переходы/анимацию, применяет аудио-цепочку и loudness-нормализацию, проверяет кадры через `render_frame`, человек правит детали руками и запускает экспорт.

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

## Фаза 6: Полировка, оптимизация и Headless MCP (v1.0)

- **Цель:** готовность к open-source релизу v1.0: headless MCP, GPU-resident оптимизации рендера и стабильный CI/CD на всех платформах.

### Задачи

- [ ] **6.1.** Добавить headless-режим в `kerframe-cli` для работы MCP без GUI (управляющий контур с `ProjectEngine`, `McpHost` напрямую, те же контракты инструментов и `Transaction`, что и в Live-режиме).
- [ ] **6.2.** Добавить token overrides из `settings.json` и опциональный hot-reload пользовательских тем (`notify`).
- [ ] **6.3.** Реализовать zero-copy вход GPU через `wgpu::hal` interop: получать от `rsmpeg` аппаратную поверхность (Windows: `ID3D11Texture2D`/DX12 shared handle; macOS: `IOSurface`; Linux: `DMA-BUF`/VAAPI) и оборачивать её в `wgpu::Texture` через `Device::create_texture_from_hal` без `hwframe_transfer_data`/`queue.write_texture`; при отсутствии поддержки — текущий fallback через RAM. Весь FFI/`unsafe` остаётся изолирован в `kerframe-media`, `kerframe-render` получает безопасный handle/API.
- [ ] **6.4.** Реализовать прямой `rsmpeg`-энкодер (`AVCodecContext`) через безопасную обёртку в `kerframe-media` и GPU-resident выход: передача готовой GPU-текстуры напрямую в `NVENC` / `VideoToolbox` / `VAAPI` (через нативные поверхности/CVPixelBuffer) без `readback → stdin pipe → ffmpeg`; текущий pipe-путь остаётся fallback для неподдерживаемых платформ/энкодеров.
- [ ] **6.5.** Добавить асинхронный prefetch ring-buffer и пул буферов кадров: фоновый воркер декодирует на 8–16 кадров вперёд в кольцевой VRAM-пул, slab-пул переиспользуемых `Vec<u8>`/поверхностей (0 аллокаций в hot path), кэш последнего декодированного GOP (2–4 с) для быстрого скраббинга/реверса; превью и экспорт используют один пул/политику.
- [ ] **6.6.** Реализовать shader fusion через WESL: объединять попиксельные эффекты (Color Grading + LUT + Chroma Key + Vignette/маски и т.п.) в один сгенерированный WGSL-проход вместо серии промежуточных `Rgba16Float`-текстур; отдельные проходы оставлять только для пространственных фильтров (Kawase Blur, Drop Shadow).
- [ ] **6.7.** Добавить кэш рендера участков таймлайна (RAM/disk) и умную инвалидацию графа: хэшировать состояние стека эффектов/слоёв, переиспользовать VRAM/дисковый кэш нижних слоёв при правке верхних (Render-in-Place), использовать Smart Rendering/`-c copy` для нетронутых участков без эффектов (фиксируется в диагностическом журнале экспорта).
- [ ] **6.8.** Настроить CI/CD (GitHub Actions) для сборок под Windows, Linux и macOS, актуализировать `README.md` под релиз v1.0, написать документацию по созданию тем и добавить в релизный архив `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для встроенных шрифтов `Geist`/`Inter`/`JetBrains Mono`, текст LGPL и уведомления для динамического FFmpeg и других сторонних компонентов).

### Definition of Done (v1.0)

- [ ] `kerframe` работает в headless-режиме MCP без GUI; live- и headless-режимы используют одни и те же контракты инструментов и `Transaction`.
- [ ] token overrides из `settings.json` и hot-reload тем работают; `lock_viewport_neutral` соблюдается; некорректные пользовательские файлы не приводят к аварийному завершению процесса.
- [ ] На поддерживаемых GPU/драйверах активен zero-copy GPU-resident путь (вход `wgpu::hal` и прямой `rsmpeg`-энкодер): сырые кадры не совершают лишние PCIe round-trip; fallback-путь через RAM/pipe остаётся корректным и покрыт тестами; prefetch/GOP-кэш и shader fusion дают измеримый прирост на 4K и регрессионных бенчмарках.
- [ ] CI/CD собирает и тестирует проект на Windows, Linux и macOS; `README.md` актуализирован под v1.0, документация по созданию тем опубликована; лицензия проекта — MIT (`LICENSE`), официальный релизный бандл использует LGPL-сборку FFmpeg без `libx264`/`libx265`; в релизный архив включён `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для шрифтов, LGPL и уведомления для FFmpeg и сторонних компонентов).
- [ ] Все общие гейты и golden-frame тесты проходят на всех целевых платформах.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Плюс проверка зелёной CI-матрицы (Windows / Linux / macOS), ручная проверка headless MCP-сценария, замеры zero-copy/prefetch/shader-fusion бенчмарков и проверка релизного бандла на соответствие политике MIT + LGPL FFmpeg (без `libx264`/`libx265`).

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — архитектура и техконтракты.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель данных и транзакции.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — медиа, рендер и аудио.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — дизайн-система, темы, HUD.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-инструменты и сценарий приёмки.
