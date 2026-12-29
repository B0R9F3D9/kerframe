# AGENTS.md — Kerframe

Kerframe — нативный кроссплатформенный NLE на Rust (`iced` + `wgpu` + `rsmpeg` + `rmcp`) для монтажа человеком (GUI) и ИИ-агентом (MCP) на едином таймлайне.

## Documentation Map (Read Before Coding)

- `docs/ARCHITECTURE.md` — границы системы, DAG крейтов, потоки, владение, координаты, цвет, лицензия
- `docs/CORE_SCHEMA.md` — модель данных, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo`
- `docs/MEDIA_AND_RENDER.md` — декодер, шейдеры, экспорт, аудио, диагностика и устойчивость FFI
- `docs/DESIGN_SYSTEM.md` — `Shadcn Zinc`, `ThemeTokens`, раскладка UI, темы, HUD и окно экспорта
- `docs/MCP_SPEC.md` — MCP-транспорт, `McpHost` и инструменты
- `docs/ROADMAP.md` — фазы, чеклисты и Definition of Done

## Workspace DAG (Strict Dependency Rules)

- `kerframe-core` → нет внутренних зависимостей (0 GPU / FFmpeg / Iced / MCP)
- `kerframe-media` → `kerframe-core`
- `kerframe-audio` → `kerframe-core`
- `kerframe-render` → `kerframe-core`, `kerframe-media`
- `kerframe-mcp` → `kerframe-core` только (`rmcp` + async trait `McpHost`)
- `kerframe-ui` → `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio` (без `kerframe-mcp`)
- `kerframe-cli` → все крейты (composition root: бинарник `kerframe`, проводка UI/MCP, адаптер PCM, `ExportService`)
- **FFI:** весь `rsmpeg`/FFmpeg-FFI — только в `kerframe-media` (`kerframe-render`/`kerframe-audio`/`kerframe-cli` используют безопасные API `FramePayload`, `MediaEncoder`, PCM-блоки); платформенный `unsafe` вне `kerframe-media` допускается только точечно для `wgpu::hal`, DXGI/D3D12 interop Windows-экспорта (`kerframe-render`) и OS/Win32-телеметрии (под `#[expect(unsafe_code)]`). Полный экспортный цикл принадлежит `kerframe-render::export`; `ExportService` собирает зависимости и прокидывает статус. На Windows экспорт всегда рендерит через `wgpu DX12`: нативный `AV_PIX_FMT_D3D12` при прямой поддержке энкодера либо один Shared NT Handle только на финальном кольце 3–4 текстур `NV12`/`P010` (промежуточные `Rgba16Float` остаются в DX12 с DCC), иначе pinned staging.
- **Общие DTO:** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `AudioPeaks` определены один раз в `kerframe-core`.

## Non-Goals (Never Implement)

- Захват экрана, вебкамеры или системного звука.
- Встроенные ML/ASR/OCR/TTS — только импорт `.srt`/`.ass`/JSON.
- Встроенный 3D-движок — рендеры из Blender импортируются как видео с альфой или PNG-секвенции.
- Мультипроектность в одном окне: 1 процесс = 1 проект.

## Core Engineering Invariants

1. **Единая шина мутаций:** `Project` меняется только через `ProjectEngine::apply(Transaction)`; UI и MCP не мутируют модель напрямую. UI-состояние сессии и transient preview при drag не входят в `Project` и `Undo/Redo`.
2. **100% WYSIWYG:** превью, экспорт и MCP `render_frame`/`render_frames_batch`/`render_contact_sheet` используют один `kerframe-render::Compositor`, общие шейдеры и цветовой пайплайн; на Windows экспорт идёт через `wgpu DX12` с нативным `AV_PIX_FMT_D3D12` либо одним Shared NT Handle только на финальном кольце `NV12`/`P010` (промежуточные `Rgba16Float` в DX12 с DCC) либо pinned staging, с golden-frame эквивалентностью.
3. **GPU-контекст рендера и UI:** версия `wgpu` строго та же, что у `iced_wgpu` (`wgpu 27`). В GUI локальный патч `vendor/iced_wgpu` (подключён через `[patch.crates-io]`, `iced_wgpu 0.14` pinned к `wgpu 27`) после выбора `Adapter` с `compatible_surface: Some(&surface)` вызывает колбэк-фабрику `DeviceFactory(instance, adapter, ui_features, ui_limits) -> Result<(wgpu::Device, wgpu::Queue), ...>`; замыкание из `kerframe-ui` создаёт в `kerframe-render` устройство через `wgpu::hal` с флагами внешней памяти/video decode/`TEXTURE_FORMAT_16BIT_NORM`, сохраняет `Arc<GpuContext>` в `OnceLock`/канал и отдаёт в `vendor/iced_wgpu` только `(device, queue)` (`iced_wgpu` не зависит от `kerframe-render`); `GpuContext` нельзя создавать до выбора surface-совместимого адаптера. UI, `Compositor`, `PreviewRenderer` и MCP-рендер работают на одном `wgpu::Device`/`Queue`, а кадр превью передаётся в `PlayerPrimitive` как обычный `wgpu::TextureView` — без копий, shared handles и кросс-девайсных фенсов. Отдельный изолированный `GpuContext` создаётся только на время фонового экспорта (изоляция очереди и `DeviceLost` от UI); headless CLI/MCP используют один `GpuContext`. Фоновые GPU-задачи на UI-контексте идут с pacing, чтобы не забивать очередь foreground; `DeviceLost` UI-контекста пишет recovery-дамп и выполняет контролируемый перезапуск/пересоздание окна, потеря экспортного контекста завершает только экспорт.
4. **Без блокировок UI и audio-треда:** декод, probe, прокси, I/O и экспорт — в фоновых потоках/задачах; экспорт — развязанный конвейер `Decode → GPU Composite → Encode + Mux`. В `cpal` callback запрещены аллокации, мьютексы, syscalls и логирование — только lock-free `rtrb`.
5. **Безопасность медиа и FFI:** без `unwrap()`/`expect()` в парсинге, декодере, пользовательских JSON и темах; ошибки — типизированные, повреждённый кадр → placeholder. Опасные HW/кодек-пробы изолируются self-spawn воркером. После `avcodec_open2` и `avformat_write_header` проверяется остаток `AVDictionary`: нераспознанные имена логируются как `WARN`, а для внутренних опций `MediaEncoder` приводят к ошибке в тестах.
6. **Zero Hardcoded UI Styles:** цвета, радиусы и границы только из `ThemeTokens`; при смене темы очищается кэш `Canvas`; `lock_viewport_neutral` сохраняет нейтральную подложку плеера.
7. **Чётные размеры вывода:** ширина и высота кадра перед YUV420-энкодером всегда выравниваются до кратных 2.
8. **Ошибки, логи и тесты:** `thiserror` в библиотеках, `anyhow` только в `kerframe-cli`; краши и потери устройства пишутся в лог и не теряют проект; изменения сопровождаются тестами (транзакции/Undo для core, golden-frame для render, VFR/PTS для media, offline PCM/DSP для audio).
9. **Ресурсный брокер:** HW-сессии декода/энкода, `VramBudget` и дисковый I/O централизованно координирует `ResourceBroker` — конкретная потокобезопасная структура в `kerframe-core` (без `dyn`-трейта; `kerframe-render` пушит `update_os_vram_telemetry(budget, used)` раз в ~1 с); активный экспорт имеет высший приоритет, при его старте брокер явно закрывает/освобождает открытые HW-сессии превью (их `AVHWFramesContext`/DPB), вытесняет фоновые прокси/кэш, а на 6–8 ГБ GPU не допускает одновременного исчерпания VRAM и HW-слотов (детали — `MEDIA_AND_RENDER.md` 2.3).
10. **Smart Cut (целевой контракт v1.1; в v1.0 работают All-Intra прокси, Fast Lossless и обычный GPU-энкод):** при `ExportConfig.smart_cut = true` неизменённые closed GOP копируются байт-в-байт, а граничные/грязные (Open-GOP) GOP и участки с эффектами перекодируются. В MP4 Smart Cut использует in-band parameter sets (`avc3`/`hev1`) и проверяет совместимость по `(codec_id, width, height, pixel_format, SAR, color_primaries, color_trc, color_space, color_range)` и профилю/уровню; при `rotation_deg != 0`, VFR/несовпадении FPS, скейле, активных фейдах, превышении целевого размера/битрейта, несовместимости параметров, `hev1`-несовместимости QuickTime/Finder, смене `max_num_reorder_frames`/`pic_order_cnt_type` на стыке GOP, intra-refresh без/с малым числом IDR или отказе контейнера участок откатывается на полный GPU-энкод с `fallback_reason`. Обязателен тест декодирования результата с `AV_EF_EXPLODE`, строгой монотонностью DTS, нулём `AV_FRAME_FLAG_CORRUPT` и совпадением граничных кадров (точное число кадров — для CFR с `metadata.fps == ExportConfig.output_fps.unwrap_or(canvas.fps)`) (`MEDIA_AND_RENDER.md` 1.4).

## Hygiene (Docs & Code)

- В спеках и комментариях кода фиксируется только актуальный целевой контракт; история переписки («перенесено из Фазы X», «вместо старого Y», «раньше было Z», «чтобы не писать дважды», «эквивалент X») запрещена.
- Запрещены ИИ-шаблоны и защитные оговорки («это X, а не Y», «никакого Electron/веб-прослоек», «не вслепую», «5 систем, 1 программа», рекламные эпитеты, вводная вода); писать прямо, что система делает.
- Строгий SSOT: факт, структура или список полей описываются ровно в одном профильном документе, в остальных — только ссылка. Номера фаз и задач живут только в `docs/ROADMAP.md`.
- Комментарии в коде объясняют только *почему* (инварианты, unsafe/FFI-контракты, неочевидная математика/layout GPU); пересказ кода и changelog-заметки запрещены.
- После правок документации перепроверять ссылки на разделы и актуальность имён типов/структур во всех файлах.

## Agent Code Hygiene

- Отделять пустой строкой валидацию, подготовку, действие и возврат результата, методы и фазы Arrange / Act / Assert в тестах. Не добавлять комментарии-заголовки для разделения шагов. Импорты `use` размещать на уровне модуля.
- Сохранять читаемый симметричный `match`. Для раннего выхода использовать `let ... else` или `?`. Не дробить связную функцию на одноразовые хелперы с пятью и более параметрами ради лимита строк.
- Мягкие бюджеты: файл до ~1000 строк, функция до 100 строк, каталог модуля до ~12 записей; при превышении делить по предметным границам, не механически. Не расширять уже переполненные каталоги (`kerframe-core/src`, `kerframe-audio/src`, `kerframe-cli/src/bench.rs` + `bench/tests.rs`) без выделения нового модуля.
- Модуль-каталог оформляется как `foo/mod.rs` с предметными дочерними файлами; не смешивать `foo.rs` и `foo/` для одного модуля.
- Не добавлять тривиальные геттеры/сеттеры и не раскрывать приватные поля ради обхода линта или «уменьшения связности»; исправлять владение и API либо фиксировать узкое исключение с причиной.
- В тестах не ждать реальные таймеры (`sleep`/wall-clock); использовать управляемые часы, ручные события и детерминированные дедлайны.
- Не создавать механические файлы `part1.rs`, `part2.rs`, ... : новые файлы и тесты именовать по предметной области; существующие `partN` не расширять.
- `.githooks/pre-commit` запускает быстрый контур (`fmt-check`, `check-dag`, `deslop`); `.githooks/pre-push` и обязательный финальный шаг агента — полный `make gate` с исправлением всех падений.

## Workflow

1. Определи задачу в `docs/ROADMAP.md` и прочитай профильные документы по карте.
2. Соблюдай DAG, Non-Goals, инварианты и SSOT документов; обход `ProjectEngine::apply` запрещён.
3. Отмечай пункт `[x]` только после прохождения DoD и всех гейтов.

## Verification Gates

Канонический полный гейт:

```bash
make gate
```

Он покрывает `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, проверку DAG, `deslop-please`, `cargo deny check` и `cargo machete`.

**Лицензия:** проект и документация — MIT (`LICENSE`). Официальные релизы используют LGPL-сборку FFmpeg (shared libs, без `libx264`/`libx265`); GPLv3-сборка FFmpeg допустима только локально.
