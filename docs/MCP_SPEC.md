# Kerframe — MCP-мост для ИИ-агентов (`kerframe-mcp`)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над `kerframe-mcp`, `McpHost` и интеграцией MCP в `kerframe-cli` / `kerframe-ui`.
>
> `kerframe-mcp` зависит **только от `kerframe-core`** (плюс внешние `rmcp`, `tokio`, `serde`). Он не импортирует `kerframe-render`, `kerframe-media`, `kerframe-audio`, `kerframe-ui`, `wgpu`, FFmpeg, `cpal` или `iced`. Все зависящие от хоста операции инструментов выполняются через async trait **`McpHost`**, реализация которого живёт в `kerframe-cli` — composition root. Контракты — в [`ARCHITECTURE.md`](ARCHITECTURE.md) (4.4, 5.5) и [`CORE_SCHEMA.md`](CORE_SCHEMA.md).

---

## 1. Назначение и транспорт

> **Порядок реализации:** сначала полностью собирается рабочий NLE с `CommandBus` и GUI, затем подключается Live MCP-мост (Фаза 5). Headless CLI-режим добавляется после стабилизации Live-моста (Фаза 6).

- **Единое пространство человек + агент:** отдельного «режима агента» или второй копии проекта нет. Агент и человек редактируют один и тот же живой таймлайн.
- **Кто поднимает мост:** `kerframe-cli` — единственное место, где встречаются `kerframe-ui` и `kerframe-mcp`. В GUI-режиме `kerframe-cli` запускает сервер `kerframe-mcp` в фоновой задаче `tokio` и передаёт ему реализацию `McpHost`; `kerframe-ui` не зависит от `kerframe-mcp` и `rmcp`. В headless-режиме (Фаза 6) `kerframe-cli` сам владеет управляющим контуром с `ProjectEngine` и реализует `McpHost` напрямую.
- **Проводка каналов:** `kerframe-cli` получает от `kerframe-ui` handle управляющего контура (приёмный конец `tokio::sync::mpsc`-канала входящих запросов + response-каналы). `McpHost` отправляет туда `Transaction` с `EditSource::Agent`; `ProjectEngine` применяет его и возвращает результат. Статус и фактический порт MCP передаются в `kerframe-ui` событиями для HUD телеметрии.
- **Транспорт:** локальный сервер (`127.0.0.1:<port>` или Named Pipe / Unix Socket) на базе `rmcp`. Сервер слушает только loopback или локальный IPC-канал и не доступен из внешней сети. Каждый процесс `kerframe` (один процесс = один проект) имеет собственный порт/канал MCP.
- **Порт по умолчанию:** `127.0.0.1:9420`; порт настраивается. Если порт занят другим экземпляром, выбирается свободный порт или применяется явно заданный; фактический адрес и статус отображаются в HUD телеметрии (`MCP :9420 ●` — пример для порта по умолчанию). Ошибка запуска моста не приводит к аварийному завершению редактора: она записывается в диагностический журнал и отображается в HUD.
- **Поток команд:** MCP-инструмент → `McpHost` → (при необходимости `kerframe-media` / `kerframe-cli::ExportService` / `kerframe-render`) → `Transaction` с `EditSource::Agent` → очередь управляющего контура → `ProjectEngine::apply`. Прямой доступ к `Project`, `Arc<Mutex<Project>>` и обход `ProjectEngine` запрещены.
- **Живое отражение:** после успешного `apply` изменения мгновенно появляются на живом таймлайне и в плеере; `ProjectEvent` и `Arc<ProjectSnapshot>` получают UI и подписчики. Любое действие агента откатывается человеком обычным `Ctrl+Z` (одна транзакция = один шаг Undo/Redo).
- **Визуальная проверка:** `render_frame` вызывает `McpHost`, который использует тот же `kerframe-render::Compositor`, что превью и экспорт (100% WYSIWYG), и возвращает агенту байты JPEG/PNG. Отдельного «агентского» рендерера и GPU-зависимости в `kerframe-mcp` нет.
- **Ошибки:** все ошибки инструментов возвращаются структурированно (код + сообщение) и не приводят к аварийному завершению процесса; невалидная транзакция не изменяет проект. В парсинге аргументов и ответов запрещены `unwrap()` / `expect()`.

---

## 2. Набор MCP-инструментов

Минимальный набор, достаточный для полноценного монтажа агентом. Внутри `kerframe-mcp` инструменты — тонкие адаптеры над `McpHost`; бизнес-логика и доступ к медиа/рендеру остаются в `kerframe-cli`.

| Инструмент | Параметры | Контракт |
| :--- | :--- | :--- |
| `get_project_state` | — | Сводка проекта: ревизия, настройки холста, список ассетов (включая runtime-статус `Online`/`MissingMedia` и пути), список дорожек и их состояние, маркеры таймлайна (Фаза 3). Компактный JSON, достаточный агенту для планирования без чтения файла проекта с диска. |
| `get_timeline_slice` | `start_us`, `end_us` | Компактный JSON клипов (включая текстовые клипы/субтитры), переходов, масок, связей linked A/V и кейфреймов на участке `[start_us, end_us)` таймлайна: все клипы, пересекающие интервал, их позиции, `source_in`, `duration`, `speed`, трансформ, кроп, эффекты, аудио-параметры (включая `stream_index`, stretch mode, audio FX/ducking) и ключи. Невалидный интервал (`start_us > end_us`) — структурированная ошибка. |
| `get_audio_peaks` | `asset_id`, `step_ms` | Данные об амплитуде (min/max пиков на шаг `step_ms`) из `.peaks` ассета в виде DTO `AudioPeaks`; `.peaks` — зона ответственности `kerframe-media`. Позволяет агенту находить тишину, паузы и биты без встроенного ML. Если пики ещё не готовы, `McpHost` запускает/ожидает фоновую генерацию; UI-поток не блокируется. |
| `import_asset` | `path` | Добавление видео (в т.ч. рендеров из Blender), звука или изображения/секвенции. `McpHost` запускает `ffprobe` в `kerframe-media`, затем отправляет в `ProjectEngine` транзакцию с `AddAsset` и возвращает `asset_id` и метаданные (включая предупреждение о VFR). Ошибки probe/файла возвращаются агенту и не прерывают работу редактора. |
| `import_subtitles` | `path`, `track_id` (опционально) | Импорт субтитров `.srt` / `.ass` / JSON. `McpHost` парсит файл (через `kerframe-media`/хост) и отправляет транзакцию с `ImportSubtitles`, которая создаёт **обычные текстовые клипы** (inline `TextClipData`, `asset_id = None`). Если `track_id` передан — клипы размещаются на указанной существующей дорожке `Overlay/Text` (несовместимый тип дорожки — ошибка). Если `track_id` не передан — `McpHost` в той же транзакции создаёт новую дорожку `Overlay/Text` (`AddTrack`) и добавляет на неё клипы (`ImportSubtitles`). Отдельный ассет/сущность субтитров не создаётся; с клипами далее работают `SplitClip`/`MoveClip`/`TrimClip` и `get_timeline_slice`. |
| `apply_edits` | `label`, `commands` | Атомарная транзакция `Transaction { label, source: Agent, commands }`: нарезка, расстановка клипов, ассеты, дорожки, эффекты, кейфреймы, кроп/трансформ, текст, маркеры, ripple/linked-монтаж, переходы, маски, speed ramp/reverse/freeze, adjustment/compound-клипы, аудио-цепочка/ducking, настройки холста и т.п. `commands` — типизированный `Vec<EditCommand>` (включая `PropertyChange`/`AnimatedProperty`, без строковых путей свойств). При ошибке валидации не применяется ни одна команда; при успехе возвращает ревизию и затронутые сущности. Откатывается одним `Ctrl+Z`. |
| `render_frame` | `time_us`, `max_width` | Рендер конкретного кадра через `McpHost` → `kerframe-render::Compositor` в JPEG/PNG для визуальной проверки агентом. Использует тот же композитор, шейдеры и цветовой пайплайн, что превью/экспорт; в GUI-режиме рендер идёт на отдельном offscreen-устройстве `wgpu::Device` на том же GPU-адаптере, что и `iced_wgpu` (без доступа к `Device` из `iced_wgpu`). `max_width` ограничивает ширину результата с сохранением пропорций; результат детерминирован для одинакового `Project` и `time_us`. |
| `get_encoders` | — | Список кандидатов в виде DTO `EncoderInfo`: реально работающие на данном драйвере и в активной сборке FFmpeg энкодеры и причина недоступности остальных. Автодетект честно тестирует активный `ffmpeg` без хардкод-банов по лицензии: в официальном LGPL-бандле `libx264`/`libx265` отсутствуют и потому не найдутся, а в локальной сборке с системным FFmpeg могут быть доступны. |
| `start_export` | `config` (`ExportConfig`) | Запуск фонового экспорта через `kerframe-cli::ExportService` с DTO `ExportConfig` из `kerframe-core::export` (кодек, rate control, preset, profile, pixel format, color space, `range` In/Out, аудиокодек `AAC` по умолчанию для MP4 / `Opus` для MKV/WebM и битрейт, целевой LUFS, именованный пресет `ExportPreset`, `extra_ffmpeg_args` и т.п. — см. [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) 4). Возвращает `job_id`; конфликтующий параллельный экспорт отклоняется структурированной ошибкой. |
| `get_export_status` | `job_id` (опционально) | Статус задачи экспорта в виде DTO `ExportStatus`: если `job_id` передан — статус указанной задачи (неизвестный ID — структурированная ошибка); если параметр опущен — статус активной, а при её отсутствии последней задачи. Возвращает стадию (включая `AudioMix`), прогресс, текущий FPS, скорость (`x`), скользящий ETA, узкое место (`Decode`/`GPU`/`Encode`) и ошибку, если она возникла. |

### 2.1. Контракт async trait `McpHost`

`McpHost` определяется в `kerframe-mcp` и реализуется в `kerframe-cli`. Он является единственной границей между MCP-сервером и остальными крейтами; типы сигнатур — `kerframe-core` (включая общие DTO `ExportConfig`, `ExportStatus`, `EncoderInfo`, `AudioPeaks` из модулей `export`/`media`) и сериализуемые JSON-ответы, без `wgpu`, FFmpeg, `cpal`, `iced` и типов `kerframe-ui`.

| Группа методов `McpHost` | Инструменты | Реализация в `kerframe-cli` |
| :--- | :--- | :--- |
| Чтение состояния (`project_state`, `timeline_slice`) | `get_project_state`, `get_timeline_slice` | Читает актуальный снэпшот через handle управляющего контура (`kerframe-ui` в GUI, собственный цикл в headless) |
| Применение транзакции (`apply_transaction`) | `apply_edits` | Отправляет `Transaction` с `EditSource::Agent` в очередь `ProjectEngine` и ждёт результат/ошибку через response-канал |
| Импорт (`import_asset`, `import_subtitles`) | `import_asset`, `import_subtitles` | Выполняет `ffprobe`/парсинг в `kerframe-media`, затем отправляет `AddAsset` / `AddTrack` + `ImportSubtitles` в `ProjectEngine`; при `import_subtitles` без `track_id` новая дорожка `Overlay/Text` создаётся в той же транзакции |
| Медиа-анализ (`audio_peaks`) | `get_audio_peaks` | Запрашивает/ожидает `AudioPeaks` (`.peaks`) у `kerframe-media` |
| Рендер кадра (`render_frame`) | `render_frame` | Берёт снэпшот, вызывает `kerframe-render::Compositor` на offscreen-устройстве (тот же адаптер и пайплайн, что превью/экспорт), кодирует результат в JPEG/PNG и возвращает байты |
| Энкодеры (`encoders`) | `get_encoders` | Возвращает `Vec<EncoderInfo>` — кэшированный результат автодетекта активного `ffmpeg` (`kerframe-media`/`ExportService`) |
| Экспорт (`start_export`, `export_status`) | `start_export`, `get_export_status` | Делегирует в `kerframe-cli::ExportService` с DTO `ExportConfig`/`ExportStatus` (видео через `kerframe-render` на offscreen-устройстве + аудио через `AudioSampleSource`-адаптер над `kerframe-audio` в Фазе 2+) |

Требования к контрактам инструментов и `McpHost`:

- Все параметры и ответы — сериализуемые JSON-структуры со стабильными именами полей; общие DTO (`ExportConfig`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `AudioPeaks`) определены один раз в `kerframe-core` (см. `CORE_SCHEMA.md` 3.7) и не дублируются в `kerframe-mcp` или других крейтах; время — в целочисленных микросекундах (`TimeUs`).
- JSON-схема `apply_edits` строится из строго типизированных `EditCommand`, `PropertyChange` и `AnimatedProperty` (`kerframe-core`); произвольные строковые пути свойств запрещены. `rmcp` передаёт агенту точную схему этих enum.
- Любая мутация проекта выполняется только через `apply_transaction` (инструмент `apply_edits`) или инструменты импорта, которые внутри завершаются `Transaction` с `EditSource::Agent`. Инструменты только для чтения (`get_*`, `render_frame`) не изменяют проект.
- `apply_edits` возвращает ошибку при неизвестных ID, несовместимых дорожках, перекрытиях, выходе за границы исходника и других нарушениях инвариантов; состояние проекта при этом не меняется.
- Долгие операции (`import_asset`, `import_subtitles`, `start_export`, при необходимости `get_audio_peaks`) не блокируют UI-поток и `cpal` callback; они выполняются в фоновых задачах `tokio`/выделенных потоках.
- После успешной транзакции агента UI подсвечивает затронутые клипы пунктирной обводкой `agent_highlight` до следующего ручного действия человека, а запись в истории получает метку `[MCP]`.

### 2.2. Расширения для повседневного монтажа (Фаза 5)

- **Маркеры как якоря для агента (Фаза 3/5):** `get_project_state`/`get_timeline_slice` возвращают маркеры (`id`, `time_us`, `name`, `color?`), а `apply_edits` управляет ими типизированными командами `AddMarker`/`RemoveMarker`/`MoveMarker`/`SetMarkerLabel`. Это позволяет формулировать задачи вроде «вырежи всё между маркерами A и B» или «расставь переходы на маркерах».
- **Новые типизированные команды (Фазы 2–5):** ripple-edit/delete, Ripple Delete Gap, multi-select/Copy-Paste Attributes (пакетные `SetProperty`/`MoveClip` в одной транзакции), Track Lock/Hide, link/unlink групп, J/L-cut (обычные `MoveClip`/`TrimClip` связанного аудио-клипа в одной транзакции), режим посадки `Contain | Cover`, аудио-эффекты/ducking/time_stretch (`PitchPreserved` — Фаза 4), переходы, маски, speed ramp/reverse/freeze, adjustment/compound-клипы. Все они используют единый `EditCommand`/`PropertyChange`/`AnimatedProperty` и автоматически доступны через `apply_edits` без новых строковых путей; схема `rmcp` обновляется вместе с `kerframe-core`.
- **Многодорожечные OBS-записи (Фаза 3+):** `import_asset` возвращает аудиопотоки с реальными `stream_index`; авто-раскладка видео и связанных аудиодорожек (Игра/Микрофон/Discord) выполняется типизированными командами одной транзакцией и так же доступна агенту через `apply_edits`.
- **Loudness, диапазон и аудио-экспорт (Фаза 2+):** `ExportConfig` получает `range: Option<(TimeUs, TimeUs)>` (In/Out), аудиокодек (`AAC` по умолчанию для MP4, `Opus` для MKV/WebM) и битрейт, целевой LUFS для offline 2-pass нормализации (по умолчанию `-14 LUFS` для мастер-микса, `None` — отключено; в превью вместо этого живой LUFS-метр + Master Gain + True Peak Limiter) и именованные пресеты/калькулятор размера `ExportPreset`; `get_export_status` отражает этап `AudioMix`/нормализации наравне с видео-стадиями.

---

## 3. Интеграция с `kerframe-ui` и визуальная обратная связь

- **Изоляция UI:** `kerframe-ui` не зависит от `kerframe-mcp` и `rmcp`. Входящие запросы/транзакции агента приходят в управляющий контур UI по `tokio::sync::mpsc`-каналу, переданному из `kerframe-cli`; события статуса MCP (порт, подключение) приходят отдельным каналом для HUD.
- **Статус моста:** в правом краю статус-бара (HUD телеметрии) отображается живой статус `MCP :<port> ●`; при отключении или ошибке запуска статус меняется, редактор продолжает работать.
- **История `Undo/Redo`:** каждая запись помечается моноширинной меткой `[UI]` (`EditSource::Human`) или `[MCP]` (`EditSource::Agent`); отмена и повтор работают одинаково для обоих источников.
- **Подсветка правок агента:** `ProjectEvent` содержит `changed_entities`; UI хранит ID клипов, изменённых последней транзакцией с `EditSource::Agent`, и рисует `1px dashed` цветом `nle.agent_highlight`. Первое следующее ручное действие человека снимает подсветку.
- **Без рассинхрона:** UI и MCP читают один и тот же поток ревизий/снэпшотов; `render_frame` и экспорт используют актуальный `ProjectSnapshot`. Одновременные запросы сериализуются очередью команд управляющего контура.
- **Безопасность:** MCP-сервер не предоставляет произвольный доступ к файловой системе вне операций импорта/экспорта, не исполняет команды оболочки и не выставляет наружу сетевой сокет; пути импорта валидируются.

---

## 4. Приёмочный сценарий (Фаза 5)

1. Агент импортирует видео через `import_asset` (получая предупреждение о VFR, если применимо) и получает сводку через `get_project_state` (включая маркеры).
2. По `get_audio_peaks` находит паузы и через `apply_edits` вырезает их ripple-удалением (в т.ч. между маркерами), расставляет клипы, импортирует субтитры (`import_subtitles` → обычные текстовые клипы), добавляет кейфреймы/эффекты/маски/переходы и настраивает аудио-цепочку с loudness-нормализацией.
3. Агент проверяет ключевые кадры через `render_frame` и при необходимости корректирует проект следующими транзакциями.
4. Человек видит изменения на живом таймлайне (подсветка `agent_highlight`, метки `[MCP]`), правит детали руками и запускает экспорт.
5. Любое действие агента откатывается одним `Ctrl+Z`; внешний MCP-клиент (Claude Code / Cursor и т.п.) управляет открытым редактором без рассинхрона UI.

Definition of Done и задачи по фазам — в [`ROADMAP.md`](ROADMAP.md).

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — DAG, `McpHost`, потоки, владение состоянием, безопасность.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — `Transaction`, `EditCommand`, `ProjectEvent`, `ProjectSnapshot`.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — `render_frame`, энкодеры, экспорт, `.peaks`.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — HUD, метки `[UI]`/`[MCP]`, `agent_highlight`, окно экспорта.
