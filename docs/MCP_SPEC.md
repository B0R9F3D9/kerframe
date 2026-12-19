# Kerframe — MCP-мост (`kerframe-mcp`)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над `kerframe-mcp`, `McpHost` и интеграцией MCP в `kerframe-cli`/`kerframe-ui`. Контракты DAG и проводки — в [`ARCHITECTURE.md`](ARCHITECTURE.md) 4.4/5.5, модель и команды — в [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

---

## 1. Назначение и транспорт

- **Единое пространство:** человек и ИИ-агент редактируют один живой таймлайн; отдельного «режима агента» и второй копии проекта нет.
- **Границы:** `kerframe-mcp` зависит только от `kerframe-core` (+ `rmcp`/`tokio`/`serde`) и не импортирует `kerframe-render`, `kerframe-media`, `kerframe-audio`, `kerframe-ui`, `wgpu`, FFmpeg, `cpal`, `iced`. Все хостовые операции — через async trait `McpHost`, реализация которого живёт в `kerframe-cli`.
- **Кто поднимает мост:** `kerframe-cli` запускает сервер в фоновой `tokio`-задаче в GUI-режиме и в headless-режиме (последний владеет управляющим контуром `ProjectEngine` сам). В GUI `kerframe-cli` передаёт в `McpHost` handle управляющего контура (`tokio::sync::mpsc` + response-каналы), а в `kerframe-ui` — канал событий статуса MCP (порт/подключение) для HUD.
- **Транспорт и безопасность:** по умолчанию Unix Socket (macOS/Linux) или Named Pipe (Windows) на `rmcp` с правами текущего пользователя. Loopback TCP `127.0.0.1:<port>` (порт по умолчанию `9420`; при занятости выбирается свободный или используется явно заданный) допустим только с обязательным per-session Bearer-токеном и отклонением запросов с HTTP `Origin` или не-loopback `Host` (защита от DNS rebinding). Фактический адрес, транспорт и статус видны в HUD (`MCP :9420 ●`); ошибка запуска не роняет редактор.
- **Поток команд:** MCP-инструмент → `McpHost` → (при необходимости `kerframe-media`/`kerframe-render`/`kerframe-cli::ExportService`) → `Transaction` с `EditSource::Agent` → очередь управляющего контура → `ProjectEngine::apply`. Прямой доступ к `Project`, `Arc<Mutex<Project>>` и обход `ProjectEngine` запрещены.
- **Живое отражение:** после `apply` изменения сразу видны на таймлайне и в плеере через `ProjectEvent`/`Arc<ProjectSnapshot>`; действие агента откатывается человеком одним `Ctrl+Z`.
- **WYSIWYG:** `render_frame`/`render_frames_batch`/`render_contact_sheet` используют тот же `kerframe-render::Compositor`, шейдеры и цветовой пайплайн, что превью/экспорт, на UI-`GpuContext` (в headless — на единственном контексте), возвращают JPEG/PNG; вызовы координируются с активным экспортом через `ResourceBroker` и обслуживаются с per-frame yield, а не после его завершения.
- **Ошибки:** структурированный код + сообщение; невалидная транзакция не меняет проект; конфликт ревизии возвращает `RevisionMismatch { expected, actual }`; активный `PreviewOverride` (drag человека) возвращает `BusyInteractiveEdit { revision }` для мутирующих инструментов без изменения проекта; без паник и `unwrap()`/`expect()`.

---

## 2. Инструменты

| Инструмент | Параметры | Контракт |
| :--- | :--- | :--- |
| `get_project_state` | — | Сводка: ревизия, настройки холста, ассеты (включая `Online`/`MissingMedia` и пути), дорожки и их состояние, маркеры. Компактный JSON для планирования без чтения файла с диска. |
| `get_timeline_slice` | `start_us`, `end_us` | Клипы, пересекающие `[start_us, end_us)`, включая текстовые/субтитры, с `source_in`, `duration`, `time_remap`, трансформом, кропом, эффектами, аудио-параметрами (включая `stream_index`, `channel_mode`, stretch mode, FX/ducking), переходами, масками, связями linked A/V и кейфреймами. `start_us > end_us` — ошибка. |
| `get_audio_peaks` | `asset_id`, `step_ms`?, `start_us`?, `end_us`?, `max_points`? | `AudioPeaks` из `.peaks` (владелец — `kerframe-media`); `max_points` по умолчанию `1000`, жёсткий лимит `10_000`, уровень mipmap выбирается так, чтобы точек было ≤ `max_points`; `step_ms` — желаемый минимальный шаг (ответ не мельче него), фактический шаг уровня возвращается в `step_ms` ответа; `start_us`/`end_us` ограничивают диапазон, без них отдаётся весь диапазон с прореживанием. При отсутствии готового кэша `McpHost` запускает/ждёт фоновую генерацию, не блокируя UI. |
| `import_asset` | `path` | Probe через `rsmpeg` (`kerframe-media`), затем транзакция `AddAsset`; возвращает `asset_id` и метаданные (включая предупреждение о VFR и список аудиопотоков). Ошибки probe возвращаются агенту. |
| `import_subtitles` | `path`, `track_id`? | Парсинг `.srt`/`.ass`/JSON и транзакция `ImportSubtitles` (обычные текстовые клипы с `ClipContent::Text(TextClipData)`). Без `track_id` в той же транзакции создаётся дорожка `Overlay/Text`; с несовместимым `track_id` — ошибка. |
| `apply_edits` | `label`, `commands`, `expected_revision: Option<u64>` | Атомарная `Transaction { label, source: Agent, commands: Vec<EditCommand> }` по [`CORE_SCHEMA.md`](CORE_SCHEMA.md) 4.1 (без строковых путей свойств). Если `expected_revision` передан и не совпал с текущим, возвращается `RevisionMismatch { expected, actual }`, проект не меняется. При активном `PreviewOverride` возвращается `BusyInteractiveEdit { revision }` без мутации; read-only инструменты остаются доступны, после `MouseUp`/`Escape` агент повторяет вызов. Ошибка валидации отклоняет все команды; при успехе возвращает ревизию и затронутые сущности; откат одним `Ctrl+Z`. |
| `render_frame` | `time_us`, `max_width?` | Кадр через `McpHost` → `kerframe-render::Compositor` на UI-`GpuContext` (per-frame yield при активном экспорте) в JPEG/PNG; `max_width` по умолчанию `min(1280, canvas.width)` и клампится к `[64; canvas.width]` (никогда не апскейлит выше холста; ширина/высота результата — чётные), задаёт целевой размер рендера напрямую (`Compositor` рендерит в `(target_w, target_h)`, без композитинга в 4K и CPU-ресайза) и сохраняет пропорции; результат детерминирован для `Project` + `time_us`. |
| `render_frames_batch` | `times_us`, `quality: Preview \| HighQuality`? (`Preview` по умолчанию), `max_width?` | Массив кадров за один вызов, `times_us.len() <= 32` (превышение — структурированная ошибка до рендера); `times_us` сортируются по возрастанию и группируются по GOP с переиспользованием декодера через `forward-coalescing`; `quality = Preview` читает L1/L2 и доступный L3 (Render Cache — opt-in v1.1), `HighQuality` рендерит напрямую. Каждый кадр рендерится сразу в целевом размере (`max_width` с дефолтом `min(1280, canvas.width)` и клампом `[64; canvas.width]`, чётная высота); JPEG quality ~85 кодируется параллельно на `rayon`-пуле SIMD-энкодером (`zune-jpeg`/`turbojpeg`), а не однопоточным `image::save_buffer`. Ответ — JPEG/PNG на каждый `time_us` плюс фактическое время кадра. |
| `render_contact_sheet` | `times_us`, `columns: 3 \| 4`?, `tile_width?` | Один JPEG-контакт-лист 3×3 или 4×4 из кадров `times_us` (порядок сохраняется), `times_us.len() <= 64` (превышение — структурированная ошибка до рендера); `tile_width` по умолчанию `320` и клампится к `[64; 1024]`; каждый тайл рендерится сразу в `tile_width × tile_height` (чётные, например 320×180 или 480×270) через `Compositor` напрямую в `(target_w, target_h)` без 4K-композитинга и CPU-ресайза; декод идёт по возрастанию времени, сжатие — SIMD/`rayon`. |
| `detect_silences` | `asset_id`, `stream_index`?, `threshold_db`?, `min_duration_ms`?, `padding_ms`? | Интервалы тишины из `.peaks`/`.conform` без ML: порог по умолчанию `-40 dBFS`, минимальная длительность `300 мс`, padding `100 мс`; возвращает `[{start_us, end_us}]`. Не блокирует UI; при отсутствии кэша ждёт фоновую генерацию. |
| `get_encoders` | — | Список `EncoderInfo` из `kerframe-media` (`rsmpeg`-пробы, изолированные self-spawn); включает `available`, `reason`, `measured_ms`, `capabilities` по `CORE_SCHEMA.md` 3.7 (`supported_pixel_formats`, `supported_rate_controls`, `max_width`, `max_height`, `supports_alpha`, `supported_profiles`, `supported_levels`, `supports_b_frames`, `supports_lookahead`, `supports_aq`). В LGPL-сборке `libx264`/`libx265` отсутствуют и не находятся. |
| `start_export` | `config: ExportConfig` | Фоновый экспорт через `kerframe-cli::ExportService` с полным `ExportConfig` из `CORE_SCHEMA.md` 3.7.1 (`container`, геометрия/FPS, `include_video`/`include_audio`/`export_alpha`, `encoder_id`, типизированный `rate_control` `CBR/VBR/CQP/CRF`, advanced-поля, `progressive_download`, `chapters_from_markers`, `resample_quality`, `use_render_cache` — по умолчанию `false`, `smart_cut` — по умолчанию `true`; целевой контракт v1.1, в v1.0 поле валидируется и экспорт идёт обычным GPU-энкодом с `fallback_reason`). Комбинация контейнера, кодека, пиксельного формата, rate control, геометрии и advanced-полей проверяется против `EncoderInfo.capabilities` до старта. Возвращает `job_id`; параллельный конфликтующий экспорт отклоняется ошибкой. |
| `get_export_status` | `job_id`? | `ExportStatus` указанной/активной/последней задачи (неизвестный ID — ошибка): стадия (включая `AudioMix`), `audio_pass`, `render_cache_hit_rate`, `smart_cut` (`SmartCutStats`: `copied_gops`, `reencoded_gops`, `copied_frames`, `total_frames`, `fallback_reason`), прогресс, FPS, скорость `x`, ETA, узкое место, ошибка. |
| `cancel_export` | `job_id`? | Отменяет активную или указанную задачу через `ExportCommand::CancelExport`/`ExportService` и возвращает обновлённый `ExportStatus`; неизвестный `job_id` — структурированная ошибка. |
| `undo` | — | Откатывает верх `Undo` через `ProjectEngine::undo` и возвращает ревизию/описание отменённой записи; пустой `Undo` — структурированная ошибка. |

### 2.1. Async trait `McpHost`

Определяется в `kerframe-mcp`, реализуется в `kerframe-cli`. Сигнатуры используют только типы `kerframe-core` и сериализуемые JSON-ответы, без `wgpu`/FFmpeg/`cpal`/`iced`/`kerframe-ui`.

| Группа методов | Реализация в `kerframe-cli` |
| :--- | :--- |
| Чтение состояния | Читает актуальный снэпшот через handle управляющего контура |
| `apply_transaction` | Проверяет активный `PreviewOverride` (`BusyInteractiveEdit { revision }` без мутации проекта), затем отправляет `Transaction` с `EditSource::Agent` в очередь `ProjectEngine`, ждёт результат/ошибку через response-канал |
| `undo` | Отправляет команду `ProjectEngine::undo` в очередь управляющего контура; пустой `Undo` возвращает структурированную ошибку; при активном `PreviewOverride` — `BusyInteractiveEdit { revision }` |
| Импорт | Probe/парсинг в `kerframe-media`, затем `AddAsset`/`AddTrack` + `ImportSubtitles` через `ProjectEngine` |
| `audio_peaks` | Запрашивает/ждёт `AudioPeaks` с `start_us`/`end_us`/`max_points` и необязательным `step_ms` у `kerframe-media`, выбирая уровень mipmap-пирамиды |
| `render_frame` | Берёт снэпшот, рендерит через `kerframe-render::Compositor` сразу в целевом размере (`max_width` в `[64; canvas.width]`, по умолчанию `min(1280, canvas.width)`, чётная высота) на UI-`GpuContext` с per-frame yield, кодирует JPEG/PNG; batch/contact sheet используют тот же путь с GOP-группировкой `times_us` (`<= 32`/`<= 64`), `rayon`-пулом SIMD JPEG и `tile_width` по умолчанию `320` в `[64; 1024]`; превышение лимитов `times_us` — структурированная ошибка до рендера |
| `detect_silences` | Читает `.peaks`/`.conform` из `kerframe-media`, считает интервалы ниже порога; при отсутствии кэша инициирует `spawn_audio_prepare` |
| `encoders` | Возвращает `Vec<EncoderInfo>` из автодетекта `kerframe-media` |
| Экспорт | Делегирует в `ExportService` с DTO `ExportConfig`/`ExportStatus`; видео — через `kerframe-render::export`, аудио — через `AudioSampleSource`-адаптер |
| `cancel_export` | Передаёт `ExportCommand::CancelExport` в `ExportService`, возвращает обновлённый статус; неизвестный `job_id` — структурированная ошибка |

Требования: все параметры/ответы — сериализуемые JSON с стабильными именами; общие DTO определены один раз в `kerframe-core`; время — `TimeUs`; JSON-схема `apply_edits` строится из типизированных `EditCommand`/`PropertyChange`/`AnimatedProperty`, `expected_revision` обеспечивает optimistic concurrency без изменения проекта при `RevisionMismatch`; мутация проекта возможна только через `apply_transaction`/импорт; долгие операции не блокируют UI и `cpal` callback; после транзакции агента UI подсвечивает затронутые клипы `agent_highlight` и помечает запись `[MCP]`.

---

## 3. Интеграция с UI

- `kerframe-ui` не зависит от `kerframe-mcp`/`rmcp`: входящие запросы и транзакции приходят по `tokio::sync::mpsc`-каналу, события статуса моста (порт/подключение) — отдельным каналом для HUD.
- После транзакции `EditSource::Agent` UI подсвечивает затронутые клипы цветом `nle.agent_highlight` (`1px dashed`) до следующего ручного действия, а запись истории получает метку `[MCP]` (ручные действия — `[UI]`).
- UI и MCP читают один поток ревизий/снэпшотов; одновременные запросы сериализуются очередью управляющего контура.
- **Активный PreviewOverride:** пока человек удерживает drag (транзиентный `PreviewOverride` в UI, не в `Project`), мутирующие инструменты (`apply_edits`, `import_asset`, `import_subtitles`, `undo` и аналогичные изменения проекта) возвращают `BusyInteractiveEdit { revision }` с текущей ревизией без изменения проекта; read-only инструменты (`get_project_state`, `get_timeline_slice`, `get_audio_peaks`, `render_frame` и т.п.) доступны. После `MouseUp`/`Escape` блокировка снимается, агент повторяет вызов.

---

## 4. Приёмочный сценарий

1. Агент импортирует видео через `import_asset` (с предупреждением о VFR) и читает `get_project_state` (включая маркеры).
2. По `detect_silences` находит паузы, через `apply_edits` вырезает их ripple-удалением (включая `RippleDeleteGap` между маркерами), раскладывает клипы, импортирует субтитры, добавляет кейфреймы/эффекты/маски/переходы и настраивает аудио-цепочку с loudness-нормализацией.
3. Проверяет ключевые кадры через `render_frames_batch`/`render_contact_sheet` и при необходимости правит проект следующими транзакциями.
4. Человек видит изменения на живом таймлайне (подсветка `agent_highlight`, метки `[MCP]`), правит детали и запускает экспорт (включая диапазон In/Out).
5. Любое действие агента откатывается одним `Ctrl+Z` или `undo`; внешний MCP-клиент (Claude Code / Cursor) управляет открытым редактором без рассинхрона UI; активный drag человека блокирует мутации через `BusyInteractiveEdit { revision }`, а активная задача экспорта отменяется `cancel_export`.

---

## 5. Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — DAG, `McpHost`, потоки, владение, безопасность.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — `Transaction`, `EditCommand`, `PropertyChange`, DTO.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — `render_frame`/`render_frames_batch`/`render_contact_sheet`, `detect_silences`, энкодеры, экспорт, `.peaks`.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — HUD, метки `[UI]`/`[MCP]`, `agent_highlight`, окно экспорта.
