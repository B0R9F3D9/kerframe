# Kerframe — Дизайн-система, UI и HUD (`kerframe-ui`)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над `kerframe-ui`: плеером, таймлайном, инспектором, темами, HUD и окном экспорта. Инвариант **Zero Hardcoded UI Styles** и `lock_viewport_neutral` обязательны для любого виджета и `Canvas`.

---

## 1. Визуальный язык (`Kerframe / Shadcn Zinc`)

Стиль: `shadcn/ui` + Zed Editor — строгая геометрия, высокая плотность, контрастные `1px` границы, без декоративных теней и градиентов.

- **Поверхности по умолчанию:** `bg_base #09090b`, `bg_panel #111113`, `bg_surface #18181b`, `bg_hover #27272a`, границы `border_subtle #27272a` / `border_strong #3f3f46`.
- **Акценты:** `accent #fafafa` (текст на нём `#09090b`) для активных кнопок; `danger`/`playhead #ef4444` только для playhead, деструктивных действий и ошибок; цвета клипов приглушённые, чтобы не влиять на восприятие цвета в плеере.
- **Геометрия:** `radius_sm = 4px` (кнопки, поля, клипы), `radius_md = 6px` (модальные окна, меню, Command Palette), разделители `panel_gap = 1.0px`.
- **Типографика:** `Geist` / `Geist Mono` (fallback `Inter` / `JetBrains Mono`), встроенные из `assets/fonts/`; размеры `11px` (HUD, линейка), `12px` (инспектор, списки), `13px` (кнопки, заголовки). Таймкод, координаты, параметры и HUD — `Geist Mono` с `tabular-nums`.
- **Индикация агента:** клипы последней транзакции `EditSource::Agent` получают `1px dashed` цвет `nle.agent_highlight` до следующего ручного действия; в истории `Undo/Redo` метки `[UI]`/`[MCP]`; в статус-баре живой статус моста (`MCP :9420 ●`).

---

## 2. Компоновка окна и производительность UI

### 2.1. Панели

- **Toolbar (36–40px):** имя проекта, переключатели соотношения сторон (`16:9 | 9:16 | 1:1 | Custom`) и разрешения превью (`Full | 1/2 | 1/4 | 1/8`), тумблер `Proxy`, `Undo/Redo`, `Export`, `Settings`, кнопка Command Palette; индикатор автосохранения `Saved / Unsaved / Recovered`.
- **Плеер (центр):** `iced::widget::Shader` с zero-copy текстурой из `kerframe-render`; поверх — интерактивный оверлей: рамка трансформации, кроп-ручки, безопасные зоны/сетка, on-canvas gizmos (перемещение/масштаб/поворот/кроп мышью), переключатель `Contain | Cover` («Заполнить кадр»), в перспективе ручки масок Rect/Ellipse. Под плеером — транспорт (`Play/Pause`, шаг ±1 кадр, таймкод, зум вьюпорта, скорость J/K/L `2×/4×/8×`). Подложка — `lock_viewport_neutral` / `nle.viewport_bg`.
- **Инспектор (справа):** свойства выбранного клипа/слоя (трансформ, fit, кроп, скругление, тень, эффекты, маски, переходы, аудио), редактор кейфреймов, drag-to-scrub поля с прямым вводом и `tabular-nums`. Аудио-блок: EQ (3 полосы), компрессор, noise gate, peak limiter, каналы (`Stereo | MonoMix | LeftOnly | RightOnly`), живой LUFS-метр (Momentary / Short-term / Integrated), ручной Master Gain, True Peak Limiter, stretch mode (`Varispeed | PitchPreserved`), ducking; в перспективе — Color Grade/LUT, tone mapping, GPU-скопы (`RGB Histogram` / `Waveform`) и Speed Ramp.
- **Таймлайн (снизу):** `iced::widget::Canvas` с зумом, скраббингом, snapping (клипы, ключевые кадры, маркеры), Razor/Split, GPU-вейвформами из mipmap-пирамиды `.peaks` и filmstrip из `ThumbnailAtlas` через `iced_wgpu::shader::Primitive` (`MEDIA_AND_RENDER.md` 1.3, 5.5), полосками субтитров, маркерами, переходами и ripple-сдвигами. Клипы вне `[viewport_start_us, viewport_end_us]` отсекаются `partition_point` по `timeline_start`, поэтому 1000+ клипов не дают per-frame работу. Возможности: мультивыделение (marquee/box select, `Shift`/`Ctrl`-клик) с групповыми операциями одной транзакцией; Copy/Paste Attributes; угловые ручки фейдов прямо на клипе (видео — `video_fade_in_us`/`video_fade_out_us`, аудио — `AudioParams.fade_*`, без изменения кейфреймов `opacity`); Track Lock/Hide и ресайз высоты дорожек (высота — UI-состояние сессии вне `Project`/`Undo/Redo`); Ripple Delete Gap; linked-подсветка A/V; J/L-cut; ripple-edit/delete с предпросмотром; J/K/L shuttle; в перспективе handles переходов, adjustment/compound clip, speed ramp-редактор.
- **Левая панель:** медиа-пул и фоновые задачи (All-Intra прокси, `.peaks`, статус рендера). При перетаскивании многодорожечной OBS-записи (3–4 аудиопотока) выполняется авто-раскладка: видео на видеодорожку, аудиопотоки (Игра/Микрофон/Discord) — на отдельные связанные аудиодорожки через `AudioParams.stream_index`, одной транзакцией.
- **Command Palette (`Ctrl+K` / `Cmd+K`):** fuzzy-поиск по действиям монтажа (включая Ripple Delete, Ripple Delete Gap, Copy/Paste Attributes, Track Lock/Hide, link/unlink, J/L-cut, маркеры), эффектам/маскам/переходам/audio FX, темам, пресетам превью/прокси, раскладкам клавиш, экспорту, настройкам и `Export Diagnostic Bundle`.
- **Раскладки клавиш:** `settings.json` хранит пресет `Premiere/Resolve` (`C` — Razor, `V` — Select) или `Vegas` (`S` — Split под курсором) с пользовательскими переопределениями; переключение через `Settings`/Command Palette.

### 2.2. Производительность UI (`iced 0.14`)

- **Ответственность `iced` и кастомных виджетов:** весь обычный интерфейс — кнопки, скроллы, дропдауны, чекбоксы, текстовые поля, фокус, темы, модалки, `Command Palette`, инспектор, медиапул, окно экспорта и настройки — строится на стандартных виджетах `iced`. Кастомные `Canvas`/`Widget` и `iced_wgpu::shader::Primitive` используются только в трёх горячих поверхностях: плеер с on-canvas gizmos (1 `TextureView` + оверлей рамок/масок), таймлайн (кэш-слой + GPU-вейвформы/filmstrip + оверлей playhead) и редактор кривых кейфреймов/Speed Ramp. Собственный UI-фреймворк не вводится.
- **Двухслойный `Canvas` и GPU-примитивы:** WGSL примитивов вынесены в standalone-файлы `shaders/peaks.wgsl`, `shaders/filmstrip.wgsl`, `shaders/player.wgsl`, `shaders/player_background.wgsl` (подключение `include_str!`, без inline WGSL в Rust). Статичный кэш-слой `Canvas` (дорожки, границы/подписи клипов, линейка, маркеры) отбирает видимые клипы через `partition_point` по `[viewport_start_us, viewport_end_us]` и перерисовывается только при смене `revision`, зума, скролла или темы; лёгкий оверлей рисует только линию playhead. Вейвформы и filmstrip отрисовываются через кастомный GPU `iced_wgpu::shader::Primitive` (instanced бары напрямую из `i16`-буфера `.peaks` и тайлы `ThumbnailAtlas`, `< 0.05 мс` на 10 дорожек при зуме, без `lyon`-тесселяции на CPU); `ThumbnailAtlas` (16 МиБ) и GPU-буферы `.peaks` живут на общем UI-устройстве `iced_wgpu`/`GpuContext` (заливка тайла `160×90` RGBA8 ≈ 57.6 КБ напрямую в UI-текстуру без копий и меж-девайсных барьеров).
- **Zero-message redraw:** `App::update` не получает `Tick`; playhead, таймкод, VU-метры и плеер — отдельные `Canvas`/кастомные `Widget`, которые обрабатывают `window::Event::RedrawRequested`, читают inline `Seqlock<ClockState>` (`Copy`-снимок `{ anchor_timeline_us, anchor_samples, played_samples, callback_monotonic_ns, output_latency_samples, device_rate, speed_num, speed_den }` с чётным/нечётным `AtomicU64` sequence counter) и вызывают `shell.request_redraw()` без отправки `Message`. Позиция интерполируется между аудиоколбэками с вычетом задержки вывода, поэтому UI не опережает звук. `App::view()` не пересобирается на кадре дисплея (60–360 Гц); инспектор, медиапул, тулбар и текстовый статус-бар обновляются только по реальным событиям или таймеру 2–4 Гц (раздел 4), поэтому UI-проход укладывается в бюджет.
- **Локальное состояние ввода и коалесценция `CursorMoved`:** горячие виджеты обрабатывают движение мыши (1000–4000 Гц на Windows) локально в `Canvas::Program`/`Widget`: последняя позиция сохраняется в состоянии виджета (`pending_cursor: Option<Point>`), на `CursorMoved` выставляется `Status::Captured` и вызывается `shell.request_redraw()` без отправки `Message` в `App`. Математика drag/snapping/`PreviewOverride` и ховер-состояние пересчитываются один раз за `RedrawRequested`, не чаще кадров дисплея. Пока тянется клип, ползунок или gizmo, `App::update` и `App::view()` не просыпаются; коммит выполняется одной `Transaction` на `MouseUp`, `Escape` отбрасывает `PreviewOverride` (`CORE_SCHEMA.md` 4.2).
- **Кадровый бюджет, `PresentMode::Fifo` и простой:** окно использует только `PresentMode::Fifo`; при паузе и отсутствии ввода `request_redraw()` не вызывается, поэтому приложение не крутит пустые кадры и не занимает GPU (0 FPS в простое). На 360 Гц слот кадра равен 2.77 мс; при видео 30/60 FPS `PreviewRenderer` обновляет кадр раз в 6–12 кадров дисплея, а `PlayerPrimitive` в остальные кадры рисует готовую текстуру (< 0.05 мс). Тяжёлый композитинг превью на кадре обновления ограничен бюджетом < 1.5–2.0 мс (`Preview 1/2` и Dynamic Scrub Downscale), чтобы сумма `Preview + UI` укладывалась в слот 360 Гц; фоновые GPU-задачи UI-контекста идут с pacing, экспорт работает на изолированном `GpuContext` (`MEDIA_AND_RENDER.md` 2.1).
- **Плеер:** единый UI+превью `GpuContext` создаётся замыканием из `kerframe-ui`, которое `vendor/iced_wgpu` (`[patch.crates-io]`, `iced_wgpu 0.14` pinned к `wgpu 27`) вызывает как `DeviceFactory(instance, adapter, ui_features, ui_limits) -> Result<(wgpu::Device, wgpu::Queue), ...>` после выбора `Adapter` с `compatible_surface: Some(&surface)`; замыкание создаёт устройство в `kerframe-render` через `wgpu::hal` с внешней памятью/video decode/`TEXTURE_FORMAT_16BIT_NORM`, сохраняет `Arc<GpuContext>` в `OnceLock`/канал и отдаёт в `iced_wgpu` только `(device, queue)`, поэтому UI, `Compositor` и `PreviewRenderer` работают на одном устройстве и очереди, а кадр превью передаётся в `PlayerPrimitive` как обычный `wgpu::TextureView` — без копий, shared handles и кросс-девайсных фенсов. Плеер сохраняет цвет полупрозрачных границ на светлой и тёмной подложках при смене темы и масштаба (`MEDIA_AND_RENDER.md` 2.2). Отдельный изолированный `GpuContext` создаётся только на время фонового экспорта; фоновые GPU-задачи UI-контекста идут с pacing по контракту [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1, не забивая очередь foreground; `DeviceLost` UI-контекста ведёт к recovery-дампу и контролируемому перезапуску окна (`ARCHITECTURE.md` 5.1). Во время playback `PreviewRenderer` читает мастер-клок, рендерит наперёд к `next_vsync_us` и кладёт `(pts_us, Arc<PreviewFrame>)` в очередь готовых GPU-кадров глубиной 2 (общее GPU-кольцо 4 слота: 2 готовых + UI lease + in-flight; CPU-путь сохраняет глубину 3); `Primitive::prepare()` забирает готовый кадр с ближайшим `pts_us <= playhead_us`. В паузе/скраббинге он ставит latest-wins `PreviewRequest` (снэпшот, `playhead_us`, `preview_scale`, viewport, `PreviewOverride`, `interactive_scrub`), кэширует bind group по `root_node_hash` из `PreviewFrame` и рисует; `dag_root_hash`/`root_node_hash` в `prepare()` не вычисляются. В `prepare()` нет CPU-копирования кадра, `map_async`, компиляции DAG, `queue.submit` и `device.poll(Wait)`. **Dynamic Scrub Downscale:** одиночный клик рендерит точный выбранный масштаб сразу; серия/drag (следующий seek в пределах `60 мс`) временно понижает эффективный `preview_scale` на 1–2 ступени (не ниже `1/8`) и заменяет тяжёлые `MotionBlur`/многопроходные blur/shadow дешёвым приближением; единый subscription-таймер `60 мс` от последнего события отправляет финальный `PreviewRequest` в выбранном масштабе и полном качестве, без пачки sleep-задач и сообщений на каждый seek; `Play`/`StepFrame`/смена масштаба/Undo/Redo/MoveClip и прочие переходы отменяют scrub и отложенное событие, в простое таймер не активен ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1). Один и тот же `FrameKey` (например, 30 FPS видео на 120 Гц) не перезаливается повторно; `LayerFrameCache` не сбрасывается при движении мыши/UI-взаимодействиях (смена темы очищает кэш `Canvas`/оверлеев, но не VRAM-кэш кадров). На macOS `CAMetalLayer` окна получает `colorspace = sRGB` через `iced::window::run` (хэндл окна) до первого кадра (`ARCHITECTURE.md` 5.4). Текст растеризуется в фоновом пуле только в tight bounding box и заливается асинхронно; `PreviewRenderer` не ждёт CPU-растеризацию.
- **Transient Preview:** во время drag (gizmos, ползунки, перемещение клипов) UI и превью используют легковесный `PreviewOverride` без вызовов `ProjectEngine::apply` на каждый `MouseMove`; на `MouseUp` коммитится одна транзакция, на `Escape` изменения отбрасываются (`CORE_SCHEMA.md` 4.2).
- **Границы `iced` (v1.0):** интерфейс однооконный и одномониторный; сложная интерактивность — таймлайн, редактор кривых Безье для кейфреймов и Speed Ramp, on-canvas gizmos, drag-and-drop между панелями с магнитным превью ripple, контекстные меню, IME/буфер обмена — реализуется в кастомных `Canvas`/GPU-виджетах `iced` поверх `RedrawRequested` и `shader::Primitive`; остальной интерфейс остаётся на стандартных виджетах `iced`. Clean feed на второй монитор (fullscreen preview) и открепляемые док-панели (скопы, микшер, медиапул) в v1.0 не входят и исследуются в v1.1 (ROADMAP): для них нужен отдельный уровень окон/докинга вне текущего однооконного `iced`-цикла.

---

## 3. Темы и токены

### Инвариант `lock_viewport_neutral`

- Настройка `"lock_viewport_neutral": true` живёт только в `settings.json` (по умолчанию `true`) и не входит в схему темы; одноимённое поле в файле темы игнорируется.
- При `true` эффективная подложка плеера принудительно `#050505` даже в светлых/насыщенных темах; при `false` используется `nle.viewport_bg` активной темы (с учётом overrides).

### Тема по умолчанию (`ThemeTokens`, `assets/themes/shadcn-zinc.json`)

```json
{
  "schema_version": 1,
  "id": "shadcn-zinc",
  "name": "Shadcn Zinc",
  "appearance": "dark",
  "ui": {
    "bg_base": "#09090b", "bg_panel": "#111113", "bg_surface": "#18181b", "bg_hover": "#27272a",
    "border_subtle": "#27272a", "border_strong": "#3f3f46",
    "text_primary": "#fafafa", "text_secondary": "#a1a1aa", "text_muted": "#71717a",
    "accent": "#fafafa", "accent_foreground": "#09090b",
    "danger": "#ef4444", "warning": "#eab308", "success": "#22c55e"
  },
  "metrics": { "radius_sm": 4.0, "radius_md": 6.0, "border_width": 1.0, "panel_gap": 1.0, "ui_scale": 1.0 },
  "nle": {
    "viewport_bg": "#050505", "playhead": "#ef4444", "selection_ring": "#fafafa", "snap_guide": "#eab308",
    "ruler_text": "#71717a", "ruler_tick": "#27272a",
    "clip_video_bg": "#1e293b", "clip_video_border": "#334155",
    "clip_audio_bg": "#142e25", "clip_audio_border": "#1f4d3d",
    "clip_text_bg": "#2e241b", "clip_text_border": "#4f3c2b",
    "waveform_fill": "#4ade80", "keyframe_diamond": "#fbbf24", "agent_highlight": "#818cf8"
  }
}
```

- **Встроенные темы:** `Shadcn Zinc` (default), `Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`.
- **Пользовательские темы:** `~/.config/kerframe/themes/*.json` (Linux/macOS) или `%APPDATA%\kerframe\themes\*.json` (Windows); невалидный файл отклоняется с записью в лог, активная тема сохраняется.
- **Overrides:** `settings.json` переопределяет отдельные токены поверх активной темы и хранит `lock_viewport_neutral`; hot-reload темы (`notify`) опционален.
- **Валидация:** `"schema_version": 1`, обязательные секции `ui`/`metrics`/`nle`, корректные hex-цвета и числовые диапазоны; ошибки не роняют приложение.
- **Реализация:** `kerframe-ui/src/theme/{tokens,registry,iced_adapter}.rs` (`ThemeTokens → iced::Theme::custom`), `kerframe-ui/src/style/` — чистые стилевые функции (`button_primary`, `button_secondary`, `button_ghost`, `button_danger`, `panel_container`, `card_surface`, `input_text`, `input_numeric`, `segmented_item`, `modal_backdrop`, `tooltip_box`), принимающие `&ThemeTokens`.
- **Zero Hardcoded UI Styles:** хардкод цветов/радиусов/границ запрещён во всех виджетах и `Canvas`; для новых элементов (маркеры, linked-обводка, переходы, adjustment layer, audio FX/gain reduction) токены добавляются в `ui`/`nle`, валидируются и обновляются во всех встроенных темах. При смене/hot-reload темы `timeline_cache` и кэши waveform/ruler очищаются, чтобы `Canvas` перерисовался за кадр; `lock_viewport_neutral` соблюдается.

### `settings.json`: пользовательские файлы и секция `hardware`

`settings.json` (`schema_version: 1`) хранит `theme`, `lock_viewport_neutral`, `theme_overrides`, `keymap_layout` и секцию `hardware`; отсутствующие поля секции заполняются дефолтами, невалидный файл логируется и заменяется дефолтами без падения при старте. GUI, CLI и headless MCP используют `kerframe-core::HardwareSettings`. JSON хранит `MemoryLimit::MiB(512)` как `{"mib":512}`, а `HwDecodeBackend::VideoToolbox` как `"videotoolbox"`. При чтении допустимы также `mi_b` и `video_toolbox`. Изменения лимитов памяти/кэшей и потоков применяются через `ResourceBroker` без перезапуска проекта; `gpu_adapter` и политика `hw_decode` действуют на новые устройства/сессии (при необходимости UI сообщает о перезапуске окна).

| Поле `hardware` | Тип | Контракт |
| :--- | :--- | :--- |
| `gpu_adapter` | `AutoHighPerformance \| AdapterId { vendor_id, device_id, name } \| SoftwareFallback` | По умолчанию `AutoHighPerformance` (дискретный GPU при наличии). `vendor/iced_wgpu` учитывает политику при выборе surface-совместимого `Adapter` до вызова `DeviceFactory` (`ARCHITECTURE.md` 5.1); `SoftwareFallback` выбирает WARP/llvmpipe; недоступный явный `AdapterId` логируется как `WARN` и откатывается на `AutoHighPerformance`. |
| `hw_decode` | `Auto \| Backend(D3D12VA \| D3D11VA \| CUDA \| VideoToolbox \| Vulkan \| VAAPI) \| CpuOnly` | По умолчанию `Auto` (платформенный приоритет `MEDIA_AND_RENDER.md` 1.1); `Backend` ограничивает HW-кандидатов выбранным бэкендом и при недоступности переходит на CPU с `WARN`; `CpuOnly` отключает HW-декод. |
| `hw_decode_sessions` | `Auto \| N` (`N >= 1`) | По умолчанию `Auto`; лимит одновременных HW-декодеров для `ResourceBroker::HwDecodeLease`; `Auto` использует эвристику по классу GPU и разрешению (ориентир ≤ 3–4 на 4K). |
| `cpu_decode_threads` | `Auto \| Manual(u16)` (`N >= 1`) | По умолчанию `Auto`; `Manual` задаёт `thread_count` CPU-декодера вместо адаптивных `2–4` (`MEDIA_AND_RENDER.md` 1.1). |
| `cpu_export_threads` | `Auto \| Manual(u16)` (`N >= 1`) | По умолчанию `Auto`; `Manual` ограничивает пул CPU-воркеров экспорта (audio pass, CPU-энкодер, JPEG/фоновые задачи), оставляя резерв для UI и декода. |
| `l1_vram_limit` | `Auto \| MiB(u64)` | По умолчанию `Auto`; `MiB(0)` отклоняется; пользовательский лимит L1 VRAM (`MEDIA_AND_RENDER.md` 5.1), дополнительно клампится живым бюджетом ОС в `ResourceBroker`. |
| `l2_ram_limit` | `Auto \| MiB(u64)` | По умолчанию `Auto`; `MiB(0)` отклоняется; пользовательский лимит L2 RAM (`MEDIA_AND_RENDER.md` 5.2), сжимается при memory pressure. |
| `l3_cache_dir` | `Option<PathBuf>` | В файл записывается только явно заданный непустой путь. При отсутствии поля или `null` каталог L3 определяется на текущей машине через `ProjectDirs::cache_dir()`. UI показывает свободное место выбранного диска; недоступный/незаписываемый каталог логируется и заменяется дефолтным. |
| `l3_total_limit` | `Auto \| MiB(u64)` | По умолчанию `Auto` (адаптивный бюджет `MEDIA_AND_RENDER.md` 5.3); `MiB(0)` отключает L3. |
| `l3_quotas` | `L3Quotas { audio_conform: Auto \| MiB(u64), proxies: Auto \| MiB(u64), thumbnails: Auto \| MiB(u64) }` | Отдельные квоты не дают импорту длинного VOD вытеснять прокси и миниатюры; `MiB(0)` отключает квоту; квота Render Cache резервируется только в opt-in v1.1. |
| `auto_proxy_policy` | `Off \| Above4K \| HeavyLongGop \| Always` | По умолчанию `Off` (только ручной запуск). `Above4K` — ширина `> 3840` или высота `> 2160`; `HeavyLongGop` — Long-GOP источники 4K60/10-bit H.265/AV1, превышающие бюджет HW-декода; `Always` — все видеоассеты. Генерация идёт в фоне через `MEDIA_AND_RENDER.md` 1.4 с прогрессом/отменой. |
| `proxy_codec`, `proxy_scale` | `ProResProxy \| DnxhrLb \| H264AllIntra`; `Half \| Quarter` | Кодек и масштаб All-Intra прокси (по умолчанию `ProResProxy`, `Half`); размеры прокси всегда чётные и не меньше `2×2`. |

- **Пользовательские шаблоны экспорта:** `~/.config/kerframe/export_presets/*.json` (Linux/macOS) или `%APPDATA%\kerframe\export_presets\*.json` (Windows); каждый файл — сериализованный `ExportConfig` (`CORE_SCHEMA.md` 3.7.1). Невалидный файл отклоняется с записью в лог, активный экспорт и остальные шаблоны сохраняются.

---

## 4. HUD телеметрии, экспорт и обслуживание

### Статус-бар

```text
GPU: <adapter> (DX12) │ Preview: 50% (960×540) │ Frame: 3.4ms (Dec 1.8 / Comp 1.2 / UI 0.4) │ VRAM/UMA: 380/1536 MB │ Cache: L2 640 MB · L3 8.7 GB (71% · Conform 1.1 / Proxy 2.1 / Thumbs 0.3) │ Audio: 48kHz WASAPI │ MCP :9420 ●
```

- Значения обновляются из реальной телеметрии: backend/адаптер `wgpu`, путь `texture_storage_2d`/Tier 2 GPU-копия/readback, масштаб/размер превью, тайминги стадий, занятый VRAM/UMA-пул и лимит глобального `VramBudget`/HW-сессий под управлением `ResourceBroker` (с учётом DPB декодеров/энкодера), занятость/доля попаданий L2/L3-кэшей и раздельные квоты L3 (Audio Conform / Proxies / Thumbnails; квота Render Cache резервируется под opt-in v1.1), аудиоустройство и частота, статус MCP. Тайминги и цифры — моноширинные `tabular-nums`.
- Индикатор `MCP :<port> ●` показывает фактический адрес/транспорт (Unix Socket/Named Pipe или loopback TCP с per-session Bearer-токеном), порт и состояние; при недоступности моста остальная телеметрия продолжает работать.
- **Частота обновления:** текстовые счётчики статус-бара (`Frame`, VRAM/UMA, кэши, ETA и т.п.) обновляются через `App::Message` по таймеру 2–4 раза в секунду; чаще глаз цифры не читает, а `App::view()` и шейпинг `cosmic-text` не запускаются на каждом кадре. Мгновенная телеметрия (playhead, таймкод, стрелки VU/LUFS) рисуется только кастомными виджетами через `RedrawRequested` и lock-free снимки без `Message` и пересборки `view()` (`DESIGN_SYSTEM.md` 2.2).

### Окно экспорта

- **Схема пайплайна:** в окне экспорта показывается только активная экспортная цепочка: `Decode [Windows D3D12VA/D3D11VA · macOS VideoToolbox · Linux Vulkan Video] → Composite [изолированный export GpuContext: Windows — wgpu DX12 + AV_PIX_FMT_D3D12 либо один Shared NT Handle только на финальное кольцо 3–4 NV12/P010 (промежуточные Rgba16Float в DX12 с DCC); macOS Metal; Linux Vulkan] → Encode + Mux [hevc_nvenc · rsmpeg]`. Для выхода показывается Tier 1/Tier 2/Tier 3 и число PCIe-копий; полные пути и HAL-контракты — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Прогрессивное раскрытие:** окно строится в три уровня. Верхняя полоса — пресеты (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB`, `Master 10-bit`, `Custom` и пользовательские шаблоны из `DESIGN_SYSTEM.md` 3) с сохранением/удалением шаблонов. Базовая форма всегда открыта: контейнер, кодек, энкодер (`AutoHw` или конкретный HW/CPU с бейджем скорости/причиной из `EncoderInfo`), разрешение/FPS (`Match Project` или `output_width`/`output_height`/`output_fps`), битность 8-bit/10-bit (`nv12`/`yuv420p` против `p010le`/`yuv420p10le`), Rate Control (`CBR / VBR / CQP / CRF`) с битрейтом/QP/CRF, диапазон `In/Out`, потоки (`include_video`/`include_audio`, аудио-only режим), `export_alpha` для поддерживаемых кодеков/контейнеров, аудиокодек/битрейт и цель LUFS, тумблеры `Chapters from Markers` и `Use Render Cache`; `Smart Cut` в v1.0 скрыт или задизейблен с пометкой v1.1 (поле `ExportConfig.smart_cut` остаётся в DTO; исполнение — v1.1), живой `Estimated File Size` (расчёт по длительности и CBR/VBR-битрейту, в `ExportConfig` не пишется). Сворачиваемый спойлер `Advanced` содержит `profile`/`level`, `keyframe_interval`, `b_frames`, `lookahead_frames`, `aq_strength`, `encoder_speed`, `resample_quality`, таблицу сырых пар `encoder_options` (`AVDictionary key = value`) и кнопку «Скопировать параметры экспорта (JSON)».
- **Совместимость и пресеты:** SDR-пресеты по умолчанию используют 8-bit (`nv12` для HW, `yuv420p` для software), 10-bit включается осознанно; `Master 10-bit` по умолчанию 10-bit. Несовместимые поля (10-bit или CRF для `libopenh264`, `aq_strength` для `VideoToolbox`, `export_alpha` без `supports_alpha`, недоступные профиль/уровень/B-frames/lookahead) дизейблятся по расширенному `EncoderInfo.capabilities` с причиной в тултипе; сырые `encoder_options` применяются последними и переопределяют типизированные поля. Комбинация проверяется до старта (`CORE_SCHEMA.md` 3.7.1, `MEDIA_AND_RENDER.md` 1.2). В превью показываются живой LUFS-метр, Master Gain и True Peak Limiter; при экспорте Pass 1 измеряет pre-master микс параллельно видео-экспорту (видео-пакеты при переполнении 64–128 МиБ уходят в NVMe temp), Pass 2 применяет только gain → True Peak Limiter → AAC/Opus, после чего потоки сливаются в муксер.
- **Монитор рендера:** текущий FPS, скорость (`4.2x`), скользящий ETA, узкое место (`Decode`/`Composite/GPU`/`Encode`/`AudioMix`), стадии конвейера, `audio_pass`, `render_cache_hit_rate`, `smart_cut` (в v1.0 неактивен: только `fallback_reason`/пометка v1.1; `copied_gops`/`reencoded_gops` и исполнение — v1.1), Tier выхода; на прогретом проекте при включённом opt-in показывается доля кадров из L3 Render Cache; Parallel Segment Export — v1.1 после профилирования.
- **Запуск из GUI:** кнопки `Export`/`Cancel` отправляют `ExportCommand::StartExport(ExportConfig)`/`CancelExport` в handle `kerframe-cli::ExportService` (`tokio::sync::mpsc`); статус приходит событиями `ExportStatus` (`ARCHITECTURE.md` 4.4, `CORE_SCHEMA.md` 3.7).
- **Auto-save/recovery:** периодическая фоновая атомарная запись; после аварийного завершения следующий запуск показывает `Recover / Discard`, не перезаписывая `.kerframe.json` без согласия.
- **Обслуживание:** `Ctrl+K → Export Diagnostic Bundle` собирает `.zip` (banner, последние 2 лога, crash-дамп, активный `ExportConfig`, санитайзнутый `.kerframe.json` без путей пользователя и медиафайлов); CLI-аналог — `kerframe doctor` (`MEDIA_AND_RENDER.md` 4).

---

## 5. Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — инварианты и техконтракты.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — рендер превью/экспорта, аудио, диагностика.
- [`MCP_SPEC.md`](MCP_SPEC.md) — статус моста, метки `[MCP]`.
- [`ROADMAP.md`](ROADMAP.md) — задачи UI, тем и HUD по фазам.
