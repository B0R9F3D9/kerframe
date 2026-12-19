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

- **Двухслойный `Canvas` и GPU-примитивы:** статичный кэш-слой `Canvas` (дорожки, границы/подписи клипов, линейка, маркеры) отбирает видимые клипы через `partition_point` по `[viewport_start_us, viewport_end_us]` и перерисовывается только при смене `revision`, зума, скролла или темы; лёгкий оверлей рисует только линию playhead. Вейвформы и filmstrip отрисовываются через кастомный GPU `iced_wgpu::shader::Primitive` (instanced бары напрямую из `i16`-буфера `.peaks` и тайлы `ThumbnailAtlas`, `< 0.05 мс` на 10 дорожек при зуме, без `lyon`-тесселяции на CPU); `ThumbnailAtlas` (16 МиБ) и GPU-буферы `.peaks` живут на общем UI-устройстве `iced_wgpu`/`GpuContext` (заливка тайла `160×90` RGBA8 ≈ 57.6 КБ напрямую в UI-текстуру без копий и меж-девайсных барьеров).
- **Zero-message redraw:** `App::update` не получает `Tick`; playhead, таймкод, VU-метры и плеер — отдельные `Canvas`/кастомные `Widget`, которые обрабатывают `window::Event::RedrawRequested`, читают inline `Seqlock<ClockState>` (`Copy`-снимок `{ anchor_timeline_us, anchor_samples, played_samples, callback_monotonic_ns, output_latency_samples, device_rate, speed_num, speed_den }` с чётным/нечётным `AtomicU64` sequence counter) и вызывают `shell.request_redraw()` без отправки `Message`. Позиция интерполируется между аудиоколбэками с вычетом задержки вывода, поэтому UI не опережает звук. `App::view()` не пересобирается на 60–120 Гц; инспектор, медиапул и тулбар обновляются только по реальным событиям, поэтому UI-проход укладывается в бюджет.
- **Плеер:** единый UI+превью `GpuContext` создаётся замыканием из `kerframe-ui`, которое `vendor/iced_wgpu` (`[patch.crates-io]`, `iced_wgpu 0.14` pinned к `wgpu 27`) вызывает как `DeviceFactory(instance, adapter, ui_features, ui_limits) -> Result<(wgpu::Device, wgpu::Queue), ...>` после выбора `Adapter` с `compatible_surface: Some(&surface)`; замыкание создаёт устройство в `kerframe-render` через `wgpu::hal` с внешней памятью/video decode/`TEXTURE_FORMAT_16BIT_NORM`, сохраняет `Arc<GpuContext>` в `OnceLock`/канал и отдаёт в `iced_wgpu` только `(device, queue)`, поэтому UI, `Compositor` и `PreviewRenderer` работают на одном устройстве и очереди, а кадр превью передаётся в `PlayerPrimitive` как обычный `wgpu::TextureView` — без копий, shared handles и кросс-девайсных фенсов. Отдельный изолированный `GpuContext` создаётся только на время фонового экспорта; фоновые GPU-задачи UI-контекста идут с pacing по контракту [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1, не забивая очередь foreground; `DeviceLost` UI-контекста ведёт к recovery-дампу и контролируемому перезапуску окна (`ARCHITECTURE.md` 5.1). Во время playback `PreviewRenderer` читает мастер-клок, рендерит наперёд к `next_vsync_us` и кладёт `(pts_us, Arc<PreviewFrame>)` в очередь глубиной 2–3; `Primitive::prepare()` забирает готовый кадр с ближайшим `pts_us <= playhead_us`. В паузе/скраббинге он ставит latest-wins `PreviewRequest` (снэпшот, `playhead_us`, `preview_scale`, viewport, `PreviewOverride`, `interactive_scrub`), кэширует bind group по `root_node_hash` из `PreviewFrame` и рисует; `dag_root_hash`/`root_node_hash` в `prepare()` не вычисляются. В `prepare()` нет CPU-копирования кадра, `map_async`, компиляции DAG, `queue.submit` и `device.poll(Wait)`. **Dynamic Scrub Downscale:** при быстром drag playhead эффективный `preview_scale` временно понижается на 1–2 ступени (не ниже `1/8`), тяжёлые `MotionBlur`/многопроходные blur/shadow заменяются дешёвым приближением, а через `60 мс` после остановки (debounce) отправляется финальный `PreviewRequest` в выбранном пользователем масштабе и полном качестве ([`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1). Один и тот же `FrameKey` (например, 30 FPS видео на 120 Гц) не перезаливается повторно; `LayerFrameCache` не сбрасывается при движении мыши/UI-взаимодействиях (смена темы очищает кэш `Canvas`/оверлеев, но не VRAM-кэш кадров). На macOS `CAMetalLayer` окна получает `colorspace = sRGB` через `iced::window::run` (хэндл окна) до первого кадра (`ARCHITECTURE.md` 5.4). Текст растеризуется в фоновом пуле только в tight bounding box и заливается асинхронно; `PreviewRenderer` не ждёт CPU-растеризацию.
- **Transient Preview:** во время drag (gizmos, ползунки, перемещение клипов) UI и превью используют легковесный `PreviewOverride` без вызовов `ProjectEngine::apply` на каждый `MouseMove`; на `MouseUp` коммитится одна транзакция, на `Escape` изменения отбрасываются (`CORE_SCHEMA.md` 4.2).
- **Границы `iced` (v1.0):** интерфейс однооконный и одномониторный; сложная интерактивность — таймлайн, редактор кривых Безье для кейфреймов и Speed Ramp, on-canvas gizmos, drag-and-drop между панелями с магнитным превью ripple, контекстные меню, IME/буфер обмена — пишется как собственный мини-движок внутри кастомных `Canvas`/GPU-виджетов `iced` поверх `RedrawRequested` и `shader::Primitive`, а не на стандартных виджетах. Clean feed на второй монитор (fullscreen preview) и открепляемые док-панели (скопы, микшер, медиапул) в v1.0 не входят и исследуются в v1.1 (ROADMAP): для них нужен отдельный уровень окон/докинга вне текущего однооконного `iced`-цикла.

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

---

## 4. HUD телеметрии, экспорт и обслуживание

### Статус-бар

```text
GPU: <adapter> (DX12) │ Preview: 50% (960×540) │ Frame: 3.4ms (Dec 1.8 / Comp 1.2 / UI 0.4) │ VRAM/UMA: 380/1536 MB │ Cache: L2 640 MB · L3 8.7 GB (71% · Conform 1.1 / Proxy 2.1 / Thumbs 0.3) │ Audio: 48kHz WASAPI │ MCP :9420 ●
```

- Значения обновляются из реальной телеметрии: backend/адаптер `wgpu`, путь `texture_storage_2d`/Tier 2 GPU-копия/readback, масштаб/размер превью, тайминги стадий, занятый VRAM/UMA-пул и лимит глобального `VramBudget`/HW-сессий под управлением `ResourceBroker` (с учётом DPB декодеров/энкодера), занятость/доля попаданий L2/L3-кэшей и раздельные квоты L3 (Audio Conform / Proxies / Thumbnails; квота Render Cache резервируется под opt-in v1.1), аудиоустройство и частота, статус MCP. Тайминги и цифры — моноширинные `tabular-nums`.
- Индикатор `MCP :<port> ●` показывает фактический порт и состояние; при недоступности моста остальная телеметрия продолжает работать.

### Окно экспорта

- **Схема пайплайна:** в окне экспорта показывается только активная экспортная цепочка: `Decode [Windows D3D12VA/D3D11VA · macOS VideoToolbox · Linux Vulkan Video] → Composite [изолированный export GpuContext: Windows — wgpu DX12 + AV_PIX_FMT_D3D12, либо D3D11 fast-path/простой растровый стек + HLSL(naga); macOS Metal; Linux Vulkan] → Encode + Mux [hevc_nvenc · rsmpeg]`. Для выхода показывается Tier 1/Tier 2/Tier 3 и число PCIe-копий; полные пути и HAL-контракты — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Параметры:** пресеты (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB` с калькулятором битрейта под 10/25 МБ по длительности), диапазон `In/Out` (`ExportConfig.range`), кодек, Rate Control (`CQP / VBR / CRF`), `encoder_speed` (`Fast` / `Quality`), encoder preset, Profile, Pixel Format (`nv12`/`p010le` для HW-энкодеров, `yuv420p`/`yuv420p10le` для software), Color Space (`bt709`), аудиокодек (`AAC` по умолчанию для MP4, `Opus` для MKV/WebM) и битрейт, цель loudness-нормализации (`-14 LUFS` по умолчанию, опция отключения), `encoder_options` (пары ключ/значение для `AVDictionary`), тумблер «Использовать Render Cache» (`ExportConfig.use_render_cache`, выключен по умолчанию — мастеринг напрямую из исходников; включение — явный opt-in «чернового экспорта» поверх L3 Render Cache, чтобы не пересжимать мастер через 4:2:0), тумблер «Smart Cut» (`ExportConfig.smart_cut`, включён по умолчанию — lossless-копирование неизменённых closed GOP с автоматическим fallback), кнопка «Скопировать параметры экспорта (JSON)». Комбинация кодека/пиксельного формата/rate control проверяется против `EncoderInfo.capabilities` до старта; недоступные варианты disabled с причиной. В превью показываются живой LUFS-метр, Master Gain и True Peak Limiter; при экспорте Pass 1 измеряет pre-master микс параллельно видео-экспорту (видео-пакеты при переполнении 64–128 МиБ уходят в NVMe temp), Pass 2 применяет только gain → True Peak Limiter → AAC/Opus, после чего потоки сливаются в муксер.
- **Монитор рендера:** текущий FPS, скорость (`4.2x`), скользящий ETA, узкое место (`Decode`/`Composite/GPU`/`Encode`/`AudioMix`), стадии конвейера, `audio_pass`, `render_cache_hit_rate`, `smart_cut` (`copied_gops`/`reencoded_gops`/`fallback_reason`), Tier выхода; на прогретом проекте при включённом opt-in показывается доля кадров из L3 Render Cache; Parallel Segment Export — v1.1 после профилирования.
- **Запуск из GUI:** кнопки `Export`/`Cancel` отправляют `ExportCommand::StartExport(ExportConfig)`/`CancelExport` в handle `kerframe-cli::ExportService` (`tokio::sync::mpsc`); статус приходит событиями `ExportStatus` (`ARCHITECTURE.md` 4.4, `CORE_SCHEMA.md` 3.7).
- **Auto-save/recovery:** периодическая фоновая атомарная запись; после аварийного завершения следующий запуск показывает `Recover / Discard`, не перезаписывая `.kerframe.json` без согласия.
- **Обслуживание:** `Ctrl+K → Export Diagnostic Bundle` собирает `.zip` (banner, последние 2 лога, crash-дамп, активный `ExportConfig`, санитайзнутый `.kerframe.json` без путей пользователя и медиафайлов); CLI-аналог — `kerframe doctor` (`MEDIA_AND_RENDER.md` 4).

---

## 5. Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — инварианты и техконтракты.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — рендер превью/экспорта, аудио, диагностика.
- [`MCP_SPEC.md`](MCP_SPEC.md) — статус моста, метки `[MCP]`.
- [`ROADMAP.md`](ROADMAP.md) — задачи UI, тем и HUD по фазам.
