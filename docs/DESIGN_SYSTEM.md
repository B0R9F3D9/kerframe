# Kerframe — Дизайн-система, UI и HUD (`kerframe-design` и `kerframe-ui`)

Интерфейс, темы, плеер, таймлайн, инспектор, HUD и окно экспорта. Инвариант **Zero Hardcoded UI Styles** и `lock_viewport_neutral` действуют для любого виджета и `Canvas`.

## 1. Визуальный язык

Визуальный язык — минимализм и высокая плотность информации: контрастные `1px` границы, без декоративных теней и градиентов. Встроенные темы включают `Shadcn Zinc`, `Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`; тема по умолчанию задаётся в `settings.json`.

- **Поверхности по умолчанию:** `bg_base #09090b`, `bg_panel #111113`, `bg_surface #18181b`, `bg_hover #27272a`, границы `border_subtle #27272a` / `border_strong #3f3f46`.
- **Акценты:** `accent #fafafa` (текст на нём `#09090b`) для активных кнопок; `danger`/`playhead #ef4444` только для playhead, деструктивных действий и ошибок; цвета клипов приглушённые, чтобы не влиять на восприятие цвета в плеере.
- **Геометрия:** `radius_sm = 4px` (кнопки, поля, клипы), `radius_md = 6px` (модальные окна, меню, Command Palette), разделители `panel_gap = 1.0px`.
- **Типографика:** `Geist` / `Geist Mono`, встроенные из `assets/fonts/` через `crates/kerframe-design/src/fonts.rs`; размеры `11px` (HUD, линейка), `12px` (инспектор, списки), `13px` (кнопки, заголовки). Таймкод, координаты, параметры и HUD — `Geist Mono` с `tabular-nums`. Патч `vendor/iced_graphics` не вызывает `load_system_fonts()` на старте: базовый UI сразу рисуется встроенными шрифтами `assets/fonts/` (покрывают базовую кириллицу), а системные шрифты для fallback эмодзи/CJK/редкого Unicode догружаются фоновым потоком после первого кадра (`MEDIA_AND_RENDER.md` 2.1). Для пользовательского текста/титров контракт — явный fallback-шрифт.
- **Иконки.** [`kerframe_design::icons::Icon`](../crates/kerframe-design/src/icons.rs) использует встроенный набор [Lucide](../assets/fonts/Lucide-LICENSE) из `lucide-static@1.97.0`. Для виджетов используется `Icon::view`, для слоёв Canvas — `Icon::draw`, для выпадающих списков — `Icon::pick_handle`. Размер задаётся в логических пикселях с учётом `ui_scale`, цвет наследуется от кнопки или берётся из `ThemeTokens`. Шрифт загружается через `fonts::EMBEDDED_FONTS` до первого кадра. Для добавления иконки укажите код из `font/codepoints.json` и запустите [скрипт сборки](../scripts/lucide-font.py): `uv run --no-project --with fonttools scripts/lucide-font.py <путь-к-распакованному-пакету>`.
- **Индикация агента:** клипы последней транзакции `EditSource::Agent` получают `1px dashed` цвет `nle.agent_highlight` до следующего ручного действия; в истории `Undo/Redo` метки `[UI]`/`[MCP]`; в статус-баре живой статус моста (`MCP :9420`).

## 2. Компоновка окна и производительность UI

### 2.1. Панели

- **Сетка окна:** `Top Toolbar` (с меню проекта) + `Left Panel | Center Player | Right Inspector` + `Timeline` снизу + `Bottom Status Bar`. Между панелями — перетаскиваемые сплиттеры с минимальными размерами; кнопки скрытия/показа панелей стоят в правом верхнем углу тулбара. Ширины/высоты панелей, свёрнутость, активные вкладки и закладки `Explorer` сохраняются в `~/.config/kerframe/ui_layout.json` (`%APPDATA%\kerframe\ui_layout.json` на Windows) — вне `.kerframe.json`, `ProjectEngine`, `Undo/Redo` и `revision`; битый/отсутствующий файл даёт дефолтную раскладку с `WARN`.
- **Top Toolbar / Project Bar (36–40px):** `New Project`, `Open`, `Open Recent` (имя проекта и укороченный путь из `AppSettings.recent_projects`), `Save` (`Ctrl+S`), `Save As` (`Ctrl+Shift+S`), `Project Settings` (разрешение, FPS, sample rate, цветовое пространство — транзакция `SetCanvasSettings`), переключатели соотношения сторон (`16:9 | 9:16 | 1:1 | Custom`) и разрешения превью (`Full | 1/2 | 1/4 | 1/8`), тумблер `Proxy`, `Undo/Redo`, `Export`, `Settings` (`Ctrl+,`), кнопка Command Palette, кнопки скрытия/показа панелей, индикатор автосохранения `Saved / Unsaved / Recovered` и статус MCP.
  - `Welcome`-экран (`New Project`, `Open`, `Open Recent`) показывается при `general.startup = Welcome` без аргумента проекта; ошибки открытия/сохранения выводятся в статус-бар/диалог.
  - При `Unsaved` действия `New Project`/`Open`/`Open Recent`/закрытие окна показывают выбор `Save / Don't Save / Cancel`: `Cancel` или ошибка сохранения прерывают действие без потери проекта, `Don't Save` продолжает, `Save` атомарно сохраняет и продолжает.
  - Открытие/сохранение и экспорт стоп-кадра используют нативные асинхронные `rfd`-диалоги; проект сохраняется атомарно (`.kerframe.json`), `Open Recent` сохраняется в `settings.json`.
- **Верхнее меню (`File | Edit | View`) и `Open Recent`:** при закрытом меню наведение подсвечивает пункт, открытие — по клику; повторный клик закрывает меню. Пока меню открыто, наведение переключает `active_menu` и сбрасывает подменю; закрытие — клик вне меню, выбор пункта, `Esc` (первый закрывает подменю, второй — основное меню). Глобальная подписка `CursorMoved` активна только при открытом меню (в простое 0 событий и 0 FPS).
  - `Open Recent` показывает стрелку `›` и открывает каскадное подменю справа встык; при нехватке ширины подменю переносится влево и safe triangle зеркалируется. Подменю — `scrollable` до 260 px, строки по 24 px, динамическая ширина до 320 px, пустое состояние `No recent projects`. Safe triangle удерживает подменю при движении курсора; при выходе за строку/подменю/треугольник запускается grace-таймер 190 мс, возврат курсора отменяет закрытие.
- **Импорт из ОС и Match First Clip:** перетаскивание видео/аудио/изображений/`.cube`/`.srt`/`.ass` из файлового менеджера ОС (`iced::window::Event::FileDropped`) импортирует файлы через `kerframe-session` одной транзакцией: видео — на свободную совместимую `Video`-дорожку или новую выше (`V2`), каждый аудиопоток — отдельным связанным `Audio`-клипом на свободной/новой `Audio`-дорожке ниже (`A2`), `.cube` — `AssetKind::Lut`, субтитры — `ImportSubtitles`; импорт не перезаписывает и не накладывает клипы поверх существующих. При добавлении первого видеоклипа в пустой проект с `general.match_first_clip = Ask` показывается баннер «Подогнать холст под клип?»; `Always` применяет `SetCanvasSettings` в той же транзакции, `Never`/закрытие оставляет холст.
- **Левая панель (`Explorer | Media | Effects | History`):** активная вкладка хранится в `ui_layout.json`.
  - **`Explorer`:** асинхронный браузер ФС (фоновый листинг), навигация `↑ / ← / →`, breadcrumbs, `Favorites`, поиск с очисткой `×`, фильтр `All | Video | Audio | Images | LUTs`; режимы `List | Grid | Table` (Table: `Name | Size | Type | Modified`; Grid: колонки `2..=5`), скрытие dotfiles с тогглом `Show hidden`, состояния `Access denied` / `Folder is empty` с действиями `Go Back` / `Retry`; drag-and-drop запускает авто-импорт.
  - **`Media` (Project Media Pool):** дерево `Bins` (`Project.bins`), поиск, режимы `List | Grid | Table`, счётчик использований, бейджи `Proxy`/`MissingMedia`; размеры/даты читаются из фонового кэша, `std::fs::metadata` не вызывается из `App::view()`; пакетный `Relink Missing Media` по `RelinkAsset`; **Hover-Scrubbing** I-кадров через `AVDISCARD_NONKEY`/`.tpack` (`MEDIA_AND_RENDER.md` 5.5).
  - **Hover-превью и тултип карточек:** high-res превью декодируется отдельно от filmstrip-атласа: Explorer-тултип использует fast `384×216` и settle `768×432` и показывает метаданные файла, включая кодек; Source-скраббер — fast/exact `384×216` (без апскейла, 2× HiDPI). Ошибки декода логируются, вместо пустого кадра рисуется векторная заглушка. Префетч стартует через 60 мс после входа на элемент; LRU хранит 64 fast и 10 exact кадров; последний валидный кадр остаётся на экране до подмены и сбрасывается при смене файла. `ScrubPacer` задаёт throttle 30 мс для fast I-frame и debounce 200/270 мс для exact-кадра. Тултип папок и бинов не открывается.
  - **Компактные контролы:** иконочные кнопки навигации, режимов просмотра, Source Monitor и плотности Grid имеют `iced::widget::tooltip` в стиле `ThemeTokens` с задержкой 400 мс.
  - **`Effects`:** категории `Video FX`, `Audio FX`, `Transitions`, `Generators & Titles` (`Solid Color`, `Gradient`, `Text / Title`, `Adjustment Layer`), `LUTs`, `Favorites` (`AppSettings.appearance.effect_favorites`), `User Presets` и поиск; drag-and-drop на клип/стык/аудиодорожку, двойной клик к выделенным, пресеты из `effect_presets/*.json` (`CORE_SCHEMA.md` 3.7.3). Каталог и редактор эффектов подключаются вместе с базовыми эффектами (сейчас в планах); `Bypass All FX` и стек — в плеере/инспекторе.
  - **`History`:** список шагов `Undo/Redo` с метками `[UI]`/`[MCP]` из `ProjectEngine::history_entries()` (`Applied`/`Current`/`Redoable`); клик вызывает `jump_to_history(index)` (одна ревизия и событие `HistoryJumped`).
- **Плеер (центр):** `iced::widget::Shader` с zero-copy текстурой из `kerframe-render`; в шапке — переключатель `Source | Program`: `Source` показывает сырой клип из Media Pool/Explorer, позволяет отметить `I`/`O` и вставить/наложить фрагмент (`InsertClip`/`OverwriteClip`) одной транзакцией; `Program` показывает композицию таймлайна.
  - **Оверлей:** рамка трансформации, кроп-ручки, `Safe Zones: Off | Broadcast 16:9 | Shorts/Reels/TikTok 9:16`, on-canvas gizmos, `Contain | Cover`, кнопка `Bypass All FX` (флаг `bypass_all_fx` в `ViewportDisplayOptions`/`PreviewRequest`: отключает эффекты и грейд только в превью, не меняет проект, не входит в `PreviewOverride` и не блокирует MCP). Ручки масок — в планах; `Safe Zones` хранится в `ViewportDisplayOptions` и не влияет на экспорт.
  - **Транспорт и Source:** `Play/Pause`, шаг ±1 кадр, таймкод, зум `Fit | 50% | 100% | 200%`, `Loop`, J/K/L `2×/4×/8×`, кнопка `Export Still Frame` (PNG/JPEG полного разрешения через `kerframe_session::still_frame::export_still_frame`, асинхронный `rfd`-диалог, рендер в `spawn_blocking`, тост с `Reveal`) и аудио-блок (LUFS-метр, Master Gain/True Peak Limiter). В режиме `Source` — полоса `SourceScrubber` высотой `18 * ui_scale`, таймкод `MM:SS.mmm | MM:SS.mmm – MM:SS.mmm` в `GEIST_MONO` и строка кнопок; для аудио показывается Audio View с иконкой, метаданными и вейвформой из `.peaks`. После `SeekRelease` воспроизведение возобновляется только если оно шло до скраба; потеря фокуса отменяет скраб. Подложка — `lock_viewport_neutral` / `nle.viewport_bg`.
- **Вертикальный стерео-метр:** полоса Peak/VU L/R справа от таймлайна/плеера: обновляется через `RedrawRequested` + `try_meters()` без `Message` на кадр, клип-индикатор `> 0 dBFS` (`nle.meter_clip`), шкала `nle.meter_green/yellow/red`, блок LUFS (`Momentary / Short-term / Integrated`).
- **Инспектор (справа):** вкладки `Video | Color | Audio | Effects | File Info` (активная — в `ui_layout.json`), drag-to-scrub поля с прямым вводом и `tabular-nums`; правки коалесцируются в один шаг `Undo` (`CORE_SCHEMA.md` 4.2–4.3). Целевые виджеты 3-way Color Wheels, 5-полосного EQ, `Generator` и `Sharpen`/`Vignette`/`Mosaic` подключаются вместе с отложенными эффектами (`CORE_SCHEMA.md` 3.8).
  - **Цветовые поля (`ColorPicker`):** строка `[hex] [swatch]` с кнопкой сброса открывает GPU-поповер (`crates/kerframe-design/src/widgets/color_picker/`, `color_picker.wgsl`): 2D SV-квадрат, Hue/Alpha, `Original | Current`, hex-инпут, `RGB | HSV`, пресеты. Состояние — `(h, s, v, a)`; RGB-поля без альфы (`ChromaKey.key_color`) фиксируют `a = 1.0`. Drag идёт через `PreviewOverride` и коммитит одну транзакцию на отпускании; `Esc` откатывает, повторный закрывает; колесо перехватывает скролл (`±5°`/`±5%`, `Shift` — `±1`) и коалесцируется в `Undo`. В простое перерисовки не запрашиваются.
  - **`Video`:** трансформ, fit, кроп, скругление, рамка/тень, прозрачность, blend, фейды, маски, переходы, keyframe-редактор.
  - **`Color`:** `Lift / Gamma / Gain`, `Exposure`, `Contrast`, `Saturation`, `Temperature`/`Tint`, `ColorGrade.lut_asset_id` (`.cube`), сброс параметра.
  - **`Audio`:** компрессор, noise gate, peak limiter, channel mode (`Stereo | MonoMix | LeftOnly | RightOnly`), LUFS-метр, Master Gain, True Peak Limiter, stretch mode (`Varispeed | PitchPreserved`), ducking, `Detach Audio` и `Normalize Clip Peak` (по `.peaks`/`.conform` выставляет `AudioParams.volume` с пиком `-3 dBFS` и ограничением `[0.0; 16.0]`). Текущая Eq-цепочка — 3-полосная; 5-полосный `AudioEffect::Eq` — в планах.
  - **`Effects`:** чекбокс `enabled`/Bypass, drag-reorder внутри стадии (`ReorderEffect`), сброс параметра, `Save Effects Preset`, глобальный `Bypass All FX`.
  - **`File Info`:** полные метаданные `AssetMetadata` (кодек, контейнер, профиль, `pixel_format`, color primaries/transfer/matrix/range, SAR, VFR/CFR, битрейт, аудиопотоки, путь, статус прокси/conform); для текстовых клипов — тип и параметры.
- **Таймлайн (снизу):** `Canvas` с зумом, скраббингом, snapping (клипы, ключевые кадры, маркеры), Razor/Split, GPU-вейвформами `.peaks` и filmstrip `ThumbnailAtlas` через `iced_wgpu::shader::Primitive` (`MEDIA_AND_RENDER.md` 1.3, 5.5), маркерами, переходами и ripple-сдвигами. Клипы вне `[viewport_start_us, viewport_end_us]` отсекаются `partition_point`.
  - **Скраббинг:** во время playback нажатие на линейке ставит аудио на паузу с 5 мс fade-out, drag обновляет playhead/превью локально без `Locate`, отпускание запускает preroll-старт; быстрый клик отменяет `scrub_debounce_ms` и рендерит точный кадр.
  - **Track Headers:** фиксированная колонка: тип и номер (`V1`, `V2`, `T1`, `A1`, `A2`), имя (`TrackName`), `Lock`, `Hide`, `Mute`, `Solo`, фейдер (`TrackGain` через `LiveAudioOverride`), индикатор `fx`, цветовой маркер (`TrackColor`), кнопки `+ Video / + Audio / + Text Track`.
  - **Edge Trim:** наведение на край меняет курсор; drag меняет границу через `TrimClip` с transient preview и snapping, `MouseUp` — одна транзакция.
  - **Work Area и Loop:** `I`/`O` задают `Timeline.work_area`, `Alt+X` сбрасывает; диапазон рисуется (`nle.work_area_fill`), ручки перетаскиваются (одна транзакция `SetWorkArea` на `MouseUp`); `Loop` зацикливает воспроизведение; окно экспорта предзаполняет `ExportConfig.range` из `work_area`, `range = None` экспортирует весь таймлайн.
  - **Мышиная и клавиатурная эргономика:** `Ctrl+C/X/V` (буфер обмена — UI-состояние сессии `Clipboard { clips, anchor_time_us, track_indices }`, не входит в `Project`/`Undo/Redo`), `Alt+Drag`/`DuplicateClips`, `D` (`Clip.enabled`), `A` (Track Select Forward), линия громкости поверх аудиоклипа (`AudioVolume`, drag через `LiveAudioOverride` с 8-мс `GainSmoother`, коммит на `MouseUp`), бейджи `fx`/`link`/`speed`/`proxy`/`offline`. Клик по связанному клипу выделяет группу, `Ctrl/Cmd`+клик/перетаскивание/обрезка меняет только один клип (J/L-cut). `Alt`+край — ripple-обрезка (`RippleTrimClip`/`RippleTrimClips`), `Alt+Ctrl/Cmd` — только дорожка (`TrackOnly`). Перетаскивание поверх клипа показывает штриховку и на `MouseUp` одной транзакцией выполняет `RemoveClip` + `OverwriteClip`; перетаскивание на новую дорожку показывает ghost-зону и создаёт дорожку (`AddTrack` + `MoveClip`).
  - **Контекстное меню (ПКМ):** на клипе (`Split`, `Delete`, `Ripple Delete`, `Enable/Disable`, `Unlink/Link`, `Detach Audio`, `Speed/Duration`, `Freeze Frame`, `Copy/Paste Attributes`, `Generate Proxy`, `Reveal`, `Normalize Clip Peak`), на пустоте (`Ripple Delete Gap`), на заголовке (`Add/Rename/Delete Track`, `Lock/Hide`, `Mute/Solo`); мутации — через `ProjectEngine::apply` одной транзакцией. Ширина меню определяется метками и шорткатами; gutter `16 px` резервируется только для checkable-пунктов.
  - **Остальные возможности:** мультивыделение, Copy/Paste Attributes, угловые ручки фейдов (`video_fade_*`/`AudioParams.fade_*` без изменения `opacity`-кейфреймов), Track Lock/Hide и ресайз высоты дорожек (UI-состояние), Ripple Delete Gap, linked-подсветка A/V, J/L-cut, ripple-edit/delete, J/K/L shuttle.
- **Импорт многодорожечных записей:** при перетаскивании записи с 3–4 аудиопотоками видео идёт на `Video`-дорожку, каждый аудиопоток — на отдельную связанную `Audio`-дорожку (`AudioParams.stream_index`, общий `link_group`) одной транзакцией; повторный импорт не дублирует ассеты.
- **Command Palette** открывается `Ctrl+Shift+P` (`Cmd+Shift+P` на macOS) или кнопкой `>_`; сочетание меняется в `Settings → Keymaps`. Поиск учитывает название, категорию и синонимы, совпадения выделяет `ui.match_highlight`, при пустом запросе показаны до десяти недавних команд. `↑/↓`/`Ctrl+P`/`Ctrl+N`, `PageUp/PageDown`, `Home/End` перемещают выбор; `Enter`/клик запускает, `Ctrl+Enter` открывает запись сочетания; для недоступной команды указана причина; `Esc`/клик вне закрывает.
- **Раскладки клавиш:** `settings.json` хранит `keymap_layout` (`PremiereResolve`: `C` — Razor, `V` — Select; `Vegas`: `S` — Split под курсором) и `keymap_overrides`; переназначение и поиск — в `Settings → Keymaps` с предупреждением о конфликтах.

### 2.2. Производительность UI (`iced 0.14`)

- **Ответственность `iced` и кастомных виджетов:** обычный интерфейс строится на стандартных виджетах `iced`. Кастомные `Canvas`/`Widget` и `shader::Primitive` используются в горячих поверхностях: плеер с gizmos (1 `TextureView` + оверлей), таймлайн (кэш-слой + GPU-вейвформы/filmstrip + оверлей playhead/work area), редактор кривых кейфреймов/Speed Ramp, 3-way Color Wheels и график Telemetry Drawer. UI-треугольники рендерятся без MSAA (`antialiasing = false`); кривые, диагонали, колёса и графики рисуются через GPU `shader::Primitive` с SDF AA, а не через `Canvas::Path`/lyon, без ступенек (aliasing) на 1× дисплеях. Сплиттеры, вкладки, Hover-Scrubbing и контекстные меню — штатные виджеты/оверлеи `iced`; drag сплиттера хранится в состоянии сессии и не вызывает `App::update` на каждое движение (`ui_layout.json` обновляется на `MouseUp`).
- **Двухслойный `Canvas` и GPU-примитивы:** в `crates/kerframe-ui/shaders/` лежат `peaks.wgsl`, `filmstrip.wgsl`, `player.wgsl`, `player_background.wgsl`, `player_overlay.wgsl`; шейдеры общих виджетов (`telemetry_sparkline.wgsl`, `toast_ring.wgsl`) — в `crates/kerframe-design/shaders/`. Статичный кэш-слой `Canvas` отбирает видимые клипы через `partition_point` по `[viewport_start_us, viewport_end_us]` и перерисовывается при смене `revision`, зума, скролла или темы; оверлей рисует playhead. Вейвформы и filmstrip рисуются через `iced_wgpu::shader::Primitive` на UI-устройстве (instanced бары из `i16`-буфера `.peaks`, тайлы `ThumbnailAtlas` 2048×2048 с тайлами 160×90); вершинные буферы кэшируются по ревизии и не перезаписываются на каждом кадре.
- **Zero-message redraw:** `App::update` не получает `Tick`; playhead, таймкод, VU-метры и плеер — отдельные `Canvas`/`Widget`, обрабатывающие `RedrawRequested`, читающие inline `Seqlock<ClockState>` (`Copy`-снимок, поля и формула — `MEDIA_AND_RENDER.md` 3) и вызывающие `request_redraw()` без `Message`. `App::view()` не пересобирается на кадре дисплея; инспектор, медиапул, тулбар и текстовый статус-бар обновляются по событиям или таймеру 2–4 Гц.
- **Локальное состояние ввода и коалесценция `CursorMoved`:** горячие виджеты обрабатывают движение мыши локально: последняя позиция хранится в состоянии виджета, на `CursorMoved` выставляется `Status::Captured` и `request_redraw()` без `Message` в `App`. Drag/snapping/`PreviewOverride` и ховер пересчитываются один раз за `RedrawRequested`, не чаще кадров дисплея; пока тянется клип/ползунок/gizmo, `App::update`/`view()` не просыпаются; коммит — одной `Transaction` на `MouseUp`, `Escape` отбрасывает `PreviewOverride` (`CORE_SCHEMA.md` 4.2).
- **Кадровый бюджет, `PresentMode::Fifo` и простой:** окно использует `PresentMode::Fifo`; в простое без ввода `request_redraw()` не вызывается (0 FPS). Бюджет кадра — `1_000_000 / refresh_hz`; линия бюджета в `Telemetry Drawer` строится по `refresh_hz`. При видео 30/60 FPS `PreviewRenderer` обновляет кадр реже кадров дисплея, а `PlayerPrimitive` в остальные кадры рисует готовую текстуру; композитинг превью ограничен бюджетом (`Preview 1/2`, Dynamic Scrub Downscale), фоновые задачи идут с pacing, экспорт — на изолированном `GpuContext`.
- **Плеер:** UI-часть — `iced::widget::Shader` с `wgpu::TextureView` без копий; `PlayerPrimitive::prepare()` забирает кадр с ближайшим `pts_us <= playhead_us`, в паузе/скраббинге ставит latest-wins `PreviewRequest`, Dynamic Scrub Downscale понижает `preview_scale` на время серии seek с `scrub_debounce_ms`. Плеер сохраняет цвет полупрозрачных границ на светлой и тёмной подложках (`MEDIA_AND_RENDER.md` 2.2); на macOS `CAMetalLayer` окна получает `colorspace = sRGB` через `iced::window::run` до первого кадра (`ARCHITECTURE.md` 5.4). Текст растеризуется в фоновом пуле в tight bounding box и заливается асинхронно.
- **Отображение превью vs `PreviewOverride`:** `ViewportDisplayOptions { bypass_all_fx, safe_zones, viewport_zoom, loop }` — UI-состояние сессии, не меняет `Project`, не пишет `Undo`, не влияет на экспорт/`render_frame` и не считается `BusyInteractiveEdit`. `PreviewOverride` — транзиентная правка геометрии/параметров на время drag/gizmo; её активность блокирует мутирующие инструменты агента (`MCP_SPEC.md` 1/3) до `MouseUp`/`Escape`. На `MouseUp` коммитится одна транзакция, на `Escape` изменения отбрасываются (`CORE_SCHEMA.md` 4.2).
- **Границы `iced`:** интерфейс однооконный и одномониторный; сложная интерактивность реализуется в кастомных `Canvas`/GPU-виджетах поверх `RedrawRequested` и `shader::Primitive`, остальное — стандартные виджеты `iced`. Clean feed на второй монитор и открепляемые док-панели — в дорожной карте.

## 3. Темы и токены

### Инвариант `lock_viewport_neutral`

- Настройка `"lock_viewport_neutral": true` живёт только в `settings.json` (по умолчанию `true`) и не входит в схему темы; одноимённое поле в файле темы игнорируется.
- При `true` подложка плеера принудительно `#050505` даже в светлых/насыщенных темах; при `false` используется `nle.viewport_bg` активной темы (с учётом overrides).

### Встроенная тема (`ThemeTokens`, `assets/themes/shadcn-zinc.json`)

```json
{
  "schema_version": 1,
  "id": "shadcn-zinc",
  "name": "Shadcn Zinc",
  "appearance": "dark",
  "ui": {
    "bg_base": "#09090b",
    "bg_panel": "#111113",
    "bg_surface": "#18181b",
    "bg_hover": "#27272a",
    "border_subtle": "#27272a",
    "border_strong": "#3f3f46",
    "text_primary": "#fafafa",
    "text_secondary": "#a1a1aa",
    "text_muted": "#71717a",
    "accent": "#fafafa",
    "match_highlight": "#818cf8",
    "palette_backdrop": "#09090b33",
    "accent_foreground": "#09090b",
    "danger": "#ef4444",
    "warning": "#eab308",
    "success": "#22c55e",
    "context_menu_bg": "#18181b"
  },
  "metrics": { "radius_sm": 4.0, "radius_md": 6.0, "border_width": 1.0, "panel_gap": 1.0 },
  "nle": {
    "viewport_bg": "#050505",
    "playhead": "#ef4444",
    "selection_ring": "#fafafa",
    "linked_ring": "#fafafa8c",
    "snap_guide": "#eab308",
    "ruler_text": "#71717a",
    "ruler_tick": "#27272a",
    "clip_video_bg": "#1e293b",
    "clip_video_border": "#334155",
    "clip_audio_bg": "#142e25",
    "clip_audio_border": "#1f4d3d",
    "clip_text_bg": "#2e241b",
    "clip_text_border": "#4f3c2b",
    "waveform_fill": "#4ade80",
    "keyframe_diamond": "#fbbf24",
    "agent_highlight": "#818cf8",
    "work_area_fill": "#243b5399",
    "clip_volume_line": "#fbbf24",
    "meter_green": "#22c55e",
    "meter_yellow": "#eab308",
    "meter_red": "#ef4444",
    "meter_clip": "#ef4444",
    "badge_bg": "#27272a",
    "safe_zone_guide": "#a1a1aa99",
    "track_color_blue": "#3b82f6",
    "track_color_teal": "#2dd4bf",
    "track_color_green": "#22c55e",
    "track_color_yellow": "#eab308",
    "track_color_orange": "#f97316",
    "track_color_red": "#ef4444",
    "track_color_purple": "#a855f7",
    "track_color_gray": "#a1a1aa",
    "marker_color_blue": "#3b82f6",
    "marker_color_teal": "#2dd4bf",
    "marker_color_green": "#22c55e",
    "marker_color_yellow": "#eab308",
    "marker_color_orange": "#f97316",
    "marker_color_red": "#ef4444",
    "marker_color_purple": "#a855f7",
    "marker_color_gray": "#a1a1aa"
  }
}
```

- **Схема (`RawTheme → ThemeTokens`):** ядро схемы — `schema_version`, `id`, `name`, `appearance` (`dark | light`) и 14 базовых цветов `ui.*`; `ui.context_menu_bg` (по умолчанию `ui.bg_surface`), `ui.match_highlight` (`ui.accent`), `ui.palette_backdrop` (`ui.bg_base` с альфой `0x33`), `metrics` и `nle` опциональны. Недостающие `nle.*` выводятся из палитры `ui.*` и разрешённых цветов `nle.*` (`nle.playhead ← ui.danger`, `nle.meter_clip ← nle.meter_red`, `nle.meter_green/yellow/red ← ui.success/warning/danger`, `nle.work_area_fill ← ui.accent` с альфой, `clip_*_bg` — приглушённый микс `ui.bg_surface`), отсутствующие `metrics.*` получают дефолты встроенной темы (`4.0 / 6.0 / 1.0 / 1.0`). JSON Schema — [`schemas/theme.v1.schema.json`](../schemas/theme.v1.schema.json).
- **Цвета и альфа:** `HexColor` принимает `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`; альфа хранится в токене и передаётся в `iced::Color` без хардкода прозрачности в виджетах.
- **`ui_scale` не входит в тему:** масштаб задаётся только `settings.json` (`appearance.ui_scale`, `[0.5; 4.0]`) и подставляется в runtime `ThemeTokens.ui_scale`; `theme_overrides` не принимает `metrics.ui_scale`.
- **Встроенные и пользовательские темы:** `Shadcn Zinc`, `Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`; пользовательские — `~/.config/kerframe/themes/*.json` (Windows — `%APPDATA%\kerframe\themes\*.json`); невалидный файл отклоняется с записью в лог, активная тема сохраняется. `theme_overrides` переопределяет `ui.*`/`nle.*` и `metrics.*`; hot-reload (`notify`) опционален.
- **Валидация:** `schema_version: 1`, непустые `id`/`name`, корректные hex-цвета и диапазоны (`radius_*` `[0; 32]`, `border_width` `[0.5; 8]`, `panel_gap` `[0; 32]`); ошибки дают типизированную ошибку загрузки.
- **Реализация:** `crates/kerframe-design/src/theme/{tokens,registry,iced_adapter}.rs` (`RawTheme → ThemeTokens → iced::Theme::custom`), `crates/kerframe-design/src/style/` — чистые функции стилей (`button_*`, `panel_container`, `card_surface`, `modal_card`, `input_*`, `tooltip_box` и др.) и сетка `CONTROL_HEIGHT = 24px`, `COMPACT_HEIGHT = 22px`, `MODAL_HEIGHT = 28px`.
- **Zero Hardcoded UI Styles:** хардкод цветов/радиусов/границ запрещён во всех виджетах и `Canvas`; новые элементы (маркеры, linked-обводка, переходы, adjustment layer, audio FX/gain reduction, `work_area_fill`, линия громкости, сегменты метра, бейджи, безопасные зоны, цвета дорожек) получают опциональные токены с дефолтами во всех темах. При смене/hot-reload темы кэши `Canvas`/вейвформ/ruler/графиков очищаются; `lock_viewport_neutral` соблюдается.

### `settings.json`, `ui_layout.json`, пресеты и `ThemeTokens`

- **`settings.json`:** корневая схема — `AppSettings` (`CORE_SCHEMA.md` 3.7.2): `theme`, `lock_viewport_neutral`, `theme_overrides`, `keymap_layout`, `keymap_overrides`, `recent_projects`, `general`, `appearance`, `export_defaults`, `mcp`, `hardware`. Отсутствующие поля/секции заполняются дефолтами, невалидный файл заменяется дефолтами с логом. JSON-алиасы `MemoryLimit::MiB(512)` (`{"mib":512}`, допустимо `mi_b`) и `HwDecodeBackend::VideoToolbox` (`"videotoolbox"`, `video_toolbox`) сохраняются. `hardware` применяется через `ResourceBroker` к новым задачам; `gpu_adapter`/`zero_copy_policy` — на новое устройство; аудио-поля — через `ReconfigureAudio`/переоткрытие `cpal::Stream`.
- **Типографика и плотность (`appearance`):** UI/mono-шрифты, базовый размер, `ui_scale` (`1.0`, `[0.5; 4.0]`, единственный источник масштаба UI) и `effect_favorites`. Виджеты получают `Font::with_name(...)`, сопоставленный в `vendor/iced_graphics` с `Geist`/`Geist Mono`; резолв системного имени кэшируется, холодный старт загружает только файлы активного семейства; фоновый скан после первого кадра наполняет системный fallback и индекс пикера (`MEDIA_AND_RENDER.md` 2.1). `theme_overrides` задаёт только hex-цвета `ui.*`/`nle.*` и `metrics.*` кроме `ui_scale`.
- **`ui_layout.json`:** `UiLayout { schema_version: 1, left_width_px, inspector_width_px, timeline_height_px, left_collapsed, inspector_collapsed, timeline_collapsed, active_left_tab, active_inspector_tab, grid_columns, explorer_favorites }`. Ширины/высоты ограничиваются минимальными размерами панелей и viewport (`clamp_layout_values`: центральная область ≥ 320 px, плеер ≥ `MIN_PLAYER_HEIGHT_PX = 180 px`); битый файл даёт дефолтную раскладку с `WARN`. Файл не входит в `.kerframe.json`, `Undo/Redo`, `revision` и `Unsaved`.
- **Шаблоны экспорта:** `export_presets/*.json` — сериализованный `ExportConfig`; невалидный файл отклоняется с логом, остальные сохраняются.
- **Пресеты эффектов:** `effect_presets/*.json` — `EffectPreset` (`CORE_SCHEMA.md` 3.7.3), сохраняются из инспектора и показываются в `Effects`/`list_effects`.

## 4. HUD телеметрии, экспорт и обслуживание

### Статус-бар

```text
GPU: <Adapter> (<Backend>, Zero-Copy) │ Preview: 1/2 (960×540) │ Dec 1.8 / Comp 1.2 / UI 0.4 │ VRAM: 380/1536 MB │ L2: 640 MB │ L3: 8.7 GB (Conform 1.1 / Proxy 2.1 / Thumbs 0.3) │ Audio: 48 kHz <Host> │ MCP :9420 │ Jobs: 2
```

- Значения обновляются из `TelemetryStore::snapshot()` (`TelemetrySnapshot`, `MEDIA_AND_RENDER.md` 4): адаптер/бэкенд, путь `ZeroCopy`/`RamStaging` с `fallback_reason`, масштаб/размер превью, тайминги стадий, VRAM/UMA и лимит `VramBudget`/HW-сессий под `ResourceBroker`, заполнение и hit-rate L2/L3 с квотами (Audio Conform / Proxies / Thumbnails), аудиоустройство и частота, статус MCP, фоновые задачи. Цифры — `tabular-nums`.
- Индикатор `MCP :<port>` показывает адрес/транспорт (Unix Socket/Named Pipe или loopback TCP с per-session Bearer-токеном), порт и состояние; при недоступности моста остальная телеметрия работает.
- **Фоновая работа:** `Jobs: N` открывает `Background Jobs Popover`; без задач показывает `Jobs: 0`.
- **Частота обновления:** текстовые счётчики статус-бара обновляются через `App::Message` 2–4 раза в секунду; `App::view()` и шейпинг `cosmic-text` не запускаются на каждом кадре. Playhead, таймкод, VU/LUFS и стерео-метр обновляются кастомными виджетами через `RedrawRequested` и lock-free снимки без `Message`.
- **Уведомления:** позиция задаётся `appearance.toast_position` (`CORE_SCHEMA.md` 3.7.2); отступы 14 px по горизонтали, 46 px сверху, 36 px снизу с учётом масштаба UI; в `BottomRight` резервируется ширина VU-метра. Цвета `Info/Success/Warning/Error` — `ui.accent/success/warning/danger`. До одной кнопки действия (`Reveal`, `Copy`, `Relink`, `Undo`); одинаковые сообщения объединяются со счётчиком; путь сокращается посередине; `Esc` закрывает постоянное уведомление при свободном вводе. Вокруг `×` у `Timed` рисуется SDF-кольцо 20 px (штрих 1,5 px), убывающее по часовой стрелке от 12 часов; при наведении отсчёт останавливается, в простое запросы 0 FPS. Открытие модального окна скрывает уведомления до возврата в редактор.

### Telemetry Drawer

- **Открытие:** клик по свободной области статус-бара или `Ctrl+Shift+T`; закрывается тем же действием/`Escape`. Состояние открытости — UI-состояние сессии; в простое с закрытым drawer `request_redraw()` не вызывается.
- **График Frame-Time:** sparkline последних 120 кадров (`FrameTimingSample` из `TelemetryStore`) с разбивкой `Decode / Upload / Composite / Output / UI` и линией бюджета `1_000_000 / refresh_hz`; обновление по `RedrawRequested`.
- **Active Path:** `HW Decode (VideoToolbox / D3D12VA / Vulkan Video / …) → Zero-Copy Surface` либо `RAM Staging`, затем `1-Layer Fast Path` / `Raster` → `Tier 1 / Tier 2 / Tier 3 Output`, `fallback_reason` и активная `zero_copy_policy`.
- **Счётчики:** `Dropped Frames`, `rtrb` fill/`Underruns`, `Output Latency ms`, лизы `ResourceBroker` (`HW Decode`, `HW Encode`, `IO Budget`), hit-rate и заполнение `L1/L2/L3`; кнопка `Purge RAM/VRAM Cache` вызывает `ResourceBroker::purge_caches(L1 | L2)` (активные ресурсы освобождаются после использования).
- **Реализация:** `TelemetryStore` — lock-free (`Seqlock` над `Copy`-кольцом, атомики и строки в `ArcSwap`), `TelemetrySnapshot` собирается `snapshot()` 2–4 Гц. График рисуется только при открытом drawer, текстовые цифры обновляются 2–4 Гц.

### Background Jobs Popover

- Открывается по `Jobs: N`; показывает `.peaks`, `Audio Conform`, `ThumbnailAtlas`/`.tpack`, генерацию All-Intra прокси, фоновые GPU-задачи и экспорт (клик открывает окно экспорта). Для задачи — имя/ассет, статус, прогресс, причина ошибки и `Cancel` (для экспорта — `ExportCommand::CancelExport`).
- Прогресс приходит 2–4 Гц; отмена кооперативная через `CancellationToken` владельцев очередей; ошибка задачи остаётся в списке.

### Окно настроек (`Settings`)

Модальное окно (`Ctrl+,`, кнопка `Settings`, Command Palette) с боковой панелью разделов и поиском (`Ctrl+F`); `Esc` закрывает список/запись сочетания/поиск/окно. Значения хранятся в `AppSettings` (`CORE_SCHEMA.md` 3.7.2), сохраняются атомарно в `settings.json`, невалидный ввод отклоняется inline. Изменения применяются сразу или к новым задачам/устройству.

| Вкладка             | Что внутри                                                                                                                                                                                      | Применение                                                                            |
| :------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------ |
| **General**         | `autosave_interval_s`, `autosave_depth`, `default_canvas`, `Match First Clip`, `ui_language`, `startup`                                                                                         | Сразу / следующий автосейв                                                            |
| **Appearance**      | тема, `toast_position`, `lock_viewport_neutral`, `ui_scale`, UI/Mono шрифты, базовый размер, миниатюры/бейджи, стиль вейвформ `Bipolar \| Rectified`, `effect_favorites`                        | Сразу (сброс кэшей `Canvas`)                                                          |
| **Keymaps**         | пресет `PremiereResolve`/`Vegas`, поиск, `keymap_overrides`, конфликты                                                                                                                          | Сразу                                                                                 |
| **GPU & Render**    | карточка адаптера (Vendor/Device ID, backend, VRAM, `TEXTURE_FORMAT_16BIT_NORM`, Zero-Copy), `gpu_adapter`, `zero_copy_policy`, `PresentMode` (FIFO) как инфо, `scrub_*`, сброс `PipelineCache` | Новое устройство/сессия; смена адаптера/zero-copy — предупреждение о перезапуске окна |
| **Decode & Encode** | `hw_decode`, `hw_decode_by_codec`, `hw_decode_sessions`, `cpu_decode_threads`, `cpu_export_threads`, таблица `EncoderInfo`, `Re-run Codec Probes`                                               | Через `ResourceBroker`; пробы — фоновый self-spawn                                    |
| **Cache & Storage** | `l1_vram_limit`, `l2_ram_limit`, `l3_total_limit`, `l3_quotas`, `l3_cache_dir`, заполнение и кнопки `Purge L1/L2`, `Clear Thumbnails/Conform/All L3`                                            | `ResourceBroker::purge_caches`; лимиты — новые задачи/сжатие бюджета                  |
| **Proxies**         | `auto_proxy_policy`, `proxy_codec`, `proxy_scale`, `proxy_dir`                                                                                                                                  | Новые задачи                                                                          |
| **Audio Hardware**  | `audio_host`, `audio_device`, `audio_sample_rate`, `audio_buffer_frames`, тест-тон, `audio_default_micro_fade_us`, `audio_reconnect`                                                            | `ReconfigureAudio` без потери позиции; `false` — пауза до ручного применения          |
| **Export Defaults** | `default_preset`, `output_dir`, `target_lufs`, `progressive_download`, `encoder_speed`, шаблоны `export_presets/*.json`                                                                         | Сразу для новых задач                                                                 |
| **MCP & Agent**     | `mcp.enabled`, транспорт, `loopback_port`, копирование Bearer-токена и JSON-сниппета, журнал последних команд                                                                                   | Перезапуск моста; токен в файл не пишется                                             |
| **Diagnostics**     | startup banner, `Open Logs Folder`, `Export Diagnostic Bundle (.zip)`, запуск `kerframe bench` (в планах)                                                                                       | Сразу                                                                                 |

### Окно экспорта

- **Схема пайплайна:** `Decode [Windows D3D12VA/D3D11VA, macOS VideoToolbox, Linux Vulkan Video] → Composite [изолированный GpuContext: DX12/Metal/Vulkan] → Encode + Mux [<encoder>, rsmpeg]`; для выхода показывается Tier 1/2/3 и число PCIe-копий. Полные пути — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Прогрессивное раскрытие:** верхняя полоса — пресеты (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB`, `Master 10-bit`, `Custom` и пользовательские шаблоны). Базовая форма: контейнер, кодек, энкодер (`AutoHw` или конкретный HW/CPU с бейджем/причиной из `EncoderInfo`), разрешение/FPS, битность 8/10-bit, Rate Control (`CBR / VBR / CQP / CRF`), `range` In/Out (`Whole Timeline` сбрасывает в `None`), потоки, `export_alpha`, аудиокодек/битрейт и LUFS, `Chapters from Markers`; поля `Smart Cut` и `Use Render Cache` относятся к отложенным расширениям (`MEDIA_AND_RENDER.md` §7). `Estimated File Size` считается по длительности и битрейту и в `ExportConfig` не пишется. Спойлер `Advanced`: `profile`/`level`, `keyframe_interval`, `b_frames`, `lookahead_frames`, `aq_strength`, `encoder_speed`, `resample_quality`, `encoder_options` и кнопка копирования JSON.
- **Совместимость:** SDR-пресеты по умолчанию 8-bit (`nv12` для HW, `yuv420p` для software), `Master 10-bit` — 10-bit. Несовместимые поля (10-bit/CRF для `libopenh264`, `aq_strength` для `VideoToolbox`, `export_alpha` без `supports_alpha` и т.п.) отключаются по `EncoderInfo.capabilities` с причиной в тултипе; `encoder_options` применяются последними. Комбинация проверяется до старта (`CORE_SCHEMA.md` 3.7.1, `MEDIA_AND_RENDER.md` 1.2).
- **Монитор рендера:** FPS, скорость, ETA, узкое место (`Decode`/`Composite`/`Encode`/`AudioMix`), стадии, `audio_pass`, `render_cache_hit_rate`, Tier выхода; Pass 1 измеряет LUFS параллельно видео, Pass 2 применяет gain/limiter/кодек и сливается муксером (`MEDIA_AND_RENDER.md` 2.1).
- **Запуск из GUI:** `ExportBridge` публикует снимок; `Export`/`Cancel` отправляют `ExportCommand::StartExport(ExportConfig)`/`CancelExport` в `ExportService`, `ExportStatus` приходит через подписку Iced (`ARCHITECTURE.md` §4.4, `CORE_SCHEMA.md` §3.7).
- **Auto-save/recovery:** фоновая запись checkpoint + NDJSON-журнала и rolling-бэкапов; после аварийного завершения — модалка `Recover / Discard` (`Esc` не сбрасывает данные, `Recover` включает `Unsaved`-гвард, `Discard`/`Discard All` удаляют сессии; после последней редактор открывает запрошенный `.kerframe.json` или Welcome), без перезаписи `.kerframe.json` без явного `Save`.
- **Обслуживание:** `Export Diagnostic Bundle` собирает `.zip` (banner, последние 2 лога, crash-дамп, `ExportConfig`, очищенный `.kerframe.json`); CLI-аналог — `kerframe doctor` (`MEDIA_AND_RENDER.md` 4).

## 5. Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md)
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
