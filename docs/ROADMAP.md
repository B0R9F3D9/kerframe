# Kerframe — Дорожная карта (Phased Roadmap)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Это живой бэклог проекта: отмечай выполненные пункты `[x]` только после фактической проверки и прохождения Definition of Done.
>
> **Текущий статус:** Фаза 1 завершена. Cargo workspace, `kerframe-core`, `kerframe-media`, `kerframe-render` и `kerframe-cli` (подкоманды `render`, `probe`, `encoders`) реализованы и проходят общие гейты; Фаза 2 не начата. Пункты чеклиста отмечаются `[x]` только после выполнения соответствующих критериев и Definition of Done.

## Правила ведения бэклога

- Фазы выполняются последовательно: сначала рабочий NLE с `CommandBus` и GUI, затем Live MCP-мост, затем headless MCP.
- Задача отмечается `[x]` после прохождения общих гейтов; фаза закрывается только когда отмечены все её задачи и все пункты Definition of Done.
- При изменении `kerframe-core` обязательно добавляются/обновляются unit-тесты транзакций, `Undo/Redo` и кейфреймов.
- При изменении `kerframe-render` обязательно обновляются/проходят golden-frame тесты.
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

## Фаза 2: Аудио-движок и GUI-редактор на `Iced`

- **Цель:** полноценный интерактивный NLE для человека с базовой дизайн-системой и движком тем.

### Задачи

- [ ] **2.1.** Реализовать `kerframe-audio`: приём готовых `f32` PCM-блоков от `kerframe-media` (без `rsmpeg` и FFI в `kerframe-audio`), `rubato` (включая varispeed при `speed != 1.0`), `f32` микшер, `cpal` playback (lock-free `rtrb`, мастер-клок `playhead_us`). `.peaks` не генерирует — владельцем кэша пиков является `kerframe-media` (задача 1.3).
- [ ] **2.2.** Спроектировать `kerframe-ui/src/theme/` (`ThemeTokens`, `Shadcn Zinc` по умолчанию, `iced_adapter`) и базовый набор стилевых хелперов `kerframe-ui/src/style/` + подключить шрифты `Geist` / `Geist Mono` (fallback `Inter` / `JetBrains Mono`) + базовый `settings.json` (выбранная тема и `lock_viewport_neutral`, default `true`).
- [ ] **2.3.** Собрать `kerframe-ui` на `iced`: окно плеера через `iced_wgpu` custom shader (zero-copy), переключатель разрешения превью (`Full | 1/2 | 1/4 | 1/8`).
- [ ] **2.4.** Написать кастомный виджет таймлайна на `iced::widget::Canvas` (зум, скраббинг, drag-and-drop, razor/split, waveform, snapping), полностью завязанный на `ThemeTokens`.
- [ ] **2.5.** Добавить инспектор свойств (drag-to-scrub + ввод), базовые горячие клавиши (`Space`, `J/K/L`, `I/O`, `Ctrl+Z/Y`), Command Palette (`Ctrl+K`), панель экспорта и статус-бар с телеметрией (HUD).
- [ ] **2.6.** Связать GUI и экспорт: `kerframe-cli` прокидывает в `kerframe-ui` handle (`tokio::sync::mpsc`-канал) для `StartExport(ExportConfig)` / `CancelExport` и канал событий `ExportStatus`; `kerframe-cli::ExportService` создаёт адаптер `AudioSampleSource` над offline-микшером `kerframe-audio` и передаёт его в `kerframe-render` (без прямой зависимости между `kerframe-render` и `kerframe-audio`).

### Definition of Done

- [ ] Можно открыть видеофайл, порезать на таймлайне, наложить второе видео и звук, воспроизвести превью с синхронизацией A/V и экспортировать через NVENC/AMF/QSV/VideoToolbox/CPU (в LGPL-сборке CPU-энкодеры — `libopenh264`/`libsvtav1`) в строгом `Shadcn Zinc` UI без захардкоженных цветов; видео и аудио в экспорте сведены через `ExportService`/`AudioSampleSource`.
- [ ] `lock_viewport_neutral` соблюдается (настройка из `settings.json`, default `true`); при смене темы кэш `Canvas` сбрасывается; аудио-микс детерминирован (включая varispeed при `speed != 1.0`) в real-time и offline.
- [ ] Проверки DoD пройдены.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-audio
cargo test -p kerframe-ui
```

Плюс ручная проверка в GUI: импорт, монтаж, воспроизведение с A/V sync, экспорт рабочего энкодера, переключение превью и отсутствие визуальных хардкодов вне `ThemeTokens`.

---

## Фаза 3: Эффекты, кейфреймы, субтитры, прокси и темизация

- **Цель:** довести монтажные возможности и кастомизацию UI до уровня, достаточного для повседневной работы.

### Задачи

- [ ] **3.1.** Добавить редактор кейфреймов (кривые easing) для трансформаций и громкости.
- [ ] **3.2.** Подключить WESL-компоновку (общие функции/модули, совместимая с `wgpu` версия тулчейна) и дописать пост-эффекты: `Dual Kawase Blur`, `Drop Shadow`, `Color Grade + 3D LUT`, `Chroma Key`, скругления и рамки.
- [ ] **3.3.** Реализовать импорт `.srt`/`.ass`/JSON в обычные текстовые клипы на дорожке `Overlay/Text` (inline `TextClipData`, `asset_id = None`) и рендер стилизованных субтитров/текста; редактирование — теми же `SplitClip`/`MoveClip`/`TrimClip`/`SetProperty`, что и для остальных клипов.
- [ ] **3.4.** Добавить фоновую генерацию All-Intra прокси и режим `Fast Lossless (-c copy)` для простых нарезок.
- [ ] **3.5.** Подключить встроенный пакет тем (`Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`), загрузку пользовательских JSON-тем из конфиг-директории и переключение темы без перезапуска через `Ctrl+K` / `Settings` с соблюдением `lock_viewport_neutral`.

### Definition of Done

- [ ] Можно собрать полноценный проект с масштабированием, блюром, вставками из Blender и субтитрами, редактируя 4K-исходники через прокси.
- [ ] Можно мгновенно переключать встроенные и кастомные темы с перерисовкой всех панелей и таймлайна; некорректные темы не приводят к аварийному завершению приложения; `lock_viewport_neutral` работает.
- [ ] Golden-frame тесты покрывают новые шейдеры/эффекты; тесты импорта субтитров и тем проходят.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-render
cargo test -p kerframe-core
```

Плюс ручная проверка: проект с эффектами, анимацией, субтитрами и прокси; переключение всех встроенных тем и пользовательской темы; проверка `lock_viewport_neutral` на светлой теме.

---

## Фаза 4: Live MCP-мост для ИИ-агентов

- **Цель:** совместный монтаж человека и агента в реальном времени.

### Задачи

- [ ] **4.1.** Интегрировать `rmcp` в `kerframe-mcp` (зависимость только от `kerframe-core`, async trait `McpHost`) и поднять локальный мост из `kerframe-cli` в фоне живого GUI-процесса (loopback/IPC, порт по умолчанию `:9420`, фактический порт в HUD); `kerframe-cli` реализует `McpHost`, прокидывает каналы в управляющий контур `kerframe-ui` и не добавляет `kerframe-ui → kerframe-mcp`.
- [ ] **4.2.** Реализовать все базовые MCP-инструменты по [`MCP_SPEC.md`](MCP_SPEC.md), включая `apply_edits` (через `McpHost` → `ProjectEngine::apply(Transaction)`) и `render_frame` (через `McpHost` → общий `Compositor`).
- [ ] **4.3.** Добавить визуальную индикацию правок агента на таймлайне (`agent_highlight`), метки `[UI]` / `[MCP]` в истории транзакций и индикатор статуса MCP в HUD телеметрии.
- [ ] **4.4.** Проверить сценарий: агент импортирует видео, вырезает паузы по `get_audio_peaks`, добавляет субтитры, эффекты и анимацию, проверяет кадры через `render_frame`, человек правит детали руками и запускает экспорт.

### Definition of Done

- [ ] Внешний MCP-клиент (Claude Code / Cursor и т.д.) управляет открытым редактором без рассинхрона UI.
- [ ] Любое действие агента откатывается по `Ctrl+Z`; невалидная транзакция не меняет проект; `render_frame` совпадает с превью/экспортом (WYSIWYG).
- [ ] Все инструменты возвращают структурированные ошибки и не блокируют UI/audio-тред; `kerframe-mcp` не тянет `wgpu`, FFmpeg, `cpal`, `iced` и зависит только от `kerframe-core` (+ `McpHost`).

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p kerframe-mcp
```

Плюс ручная/интеграционная проверка с внешним MCP-клиентом по приёмочному сценарию (раздел 4) из [`MCP_SPEC.md`](MCP_SPEC.md): импорт → `get_audio_peaks` → `apply_edits` → `render_frame` → ручная правка → `Ctrl+Z` → экспорт.

---

## Фаза 5: Полировка, оптимизация и Headless MCP (v1.0)

- **Цель:** готовность к open-source релизу.

### Задачи

- [ ] **5.1.** Добавить headless-режим в `kerframe-cli` для работы MCP без GUI.
- [ ] **5.2.** Опциональный перевод экспорта на прямой `rsmpeg` энкодер (`AVCodecContext`) через безопасную обёртку в `kerframe-media` (весь FFI/`unsafe` остаётся изолированным в `kerframe-media`).
- [ ] **5.3.** Добавить token overrides из `settings.json` и опциональный hot-reload пользовательских тем (`notify`).
- [ ] **5.4.** Настроить CI/CD (GitHub Actions) для сборок под Windows, Linux и macOS, актуализировать `README.md` под релиз v1.0, написать документацию по созданию тем и добавить в релизный архив `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для встроенных шрифтов `Geist`/`Inter`/`JetBrains Mono`, текст LGPL и уведомления для динамического FFmpeg и других сторонних компонентов).

### Definition of Done (v1.0)

- [ ] `kerframe` работает в headless-режиме MCP без GUI; live- и headless-режимы используют одни и те же контракты инструментов и `Transaction`.
- [ ] token overrides из `settings.json` и hot-reload тем работают; `lock_viewport_neutral` соблюдается; некорректные пользовательские файлы не приводят к аварийному завершению процесса.
- [ ] CI/CD собирает и тестирует проект на Windows, Linux и macOS; `README.md` актуализирован под v1.0, документация по созданию тем опубликована; лицензия проекта — MIT (`LICENSE`), официальный релизный бандл использует LGPL-сборку FFmpeg без `libx264`/`libx265`; в релизный архив включён `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для шрифтов, LGPL и уведомления для FFmpeg и сторонних компонентов).
- [ ] Все общие гейты и golden-frame тесты проходят на всех целевых платформах.

### Проверка DoD

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Плюс проверка зелёной CI-матрицы (Windows / Linux / macOS), ручная проверка headless MCP-сценария и проверка релизного бандла на соответствие политике MIT + LGPL FFmpeg (без `libx264`/`libx265`).

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — архитектура и техконтракты.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель данных и транзакции.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — медиа, рендер и аудио.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — дизайн-система, темы, HUD.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-инструменты и сценарий приёмки.
