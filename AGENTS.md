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
- `kerframe-audio` → `kerframe-core`, `kerframe-media`
- `kerframe-render` → `kerframe-core`, `kerframe-media`
- `kerframe-mcp` → `kerframe-core` только (`rmcp` + async trait `McpHost`)
- `kerframe-ui` → `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio` (без `kerframe-mcp`)
- `kerframe-cli` → все крейты (composition root: бинарник `kerframe`, проводка UI/MCP, `ExportService`)
- **FFI:** весь `rsmpeg`/FFmpeg-FFI — только в `kerframe-media` (`kerframe-render`/`kerframe-audio`/`kerframe-cli` используют безопасные API `FramePayload`, `MediaEncoder`, PCM-блоки); платформенный `unsafe` вне `kerframe-media` допускается только точечно для `wgpu::hal`/shared-handle interop и OS/Win32-телеметрии (под `#[expect(unsafe_code)]`). Полный экспортный цикл принадлежит `kerframe-render::export`; `ExportService` собирает зависимости и прокидывает статус.
- **Общие DTO:** `ExportConfig`, `ExportPreset`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `AudioPeaks` определены один раз в `kerframe-core`.

## Non-Goals (Never Implement)

- Захват экрана, вебкамеры или системного звука.
- Встроенные ML/ASR/OCR/TTS — только импорт `.srt`/`.ass`/JSON.
- Встроенный 3D-движок — рендеры из Blender импортируются как видео с альфой или PNG-секвенции.
- Мультипроектность в одном окне: 1 процесс = 1 проект.

## Core Engineering Invariants

1. **Единая шина мутаций:** `Project` меняется только через `ProjectEngine::apply(Transaction)`; UI и MCP не мутируют модель напрямую. UI-состояние сессии и transient preview при drag не входят в `Project` и `Undo/Redo`.
2. **100% WYSIWYG:** превью, экспорт и MCP `render_frame`/`render_frames_batch`/`render_contact_sheet` используют один `kerframe-render::Compositor`, общие шейдеры и цветовой пайплайн.
3. **GPU-контекст рендера и UI:** версия `wgpu` строго та же, что у `iced_wgpu`. Единый рендер-контекст `GpuContext::new()` в `kerframe-render` создаётся через `wgpu::hal` и обслуживает `Compositor`, `PreviewRenderer`, экспорт, MCP и тесты без дублирования кэшей; непатченный `iced_wgpu` работает на своём UI-устройстве и читает кадр превью через 3-слотовое shared-handle кольцо (`IOSurface` / `DX12 Shared NT Handle` / `DMA-BUF`) с pacing фоновых GPU-задач.
4. **Без блокировок UI и audio-треда:** декод, probe, прокси, I/O и экспорт — в фоновых потоках/задачах; экспорт — развязанный конвейер `Decode → GPU Composite → Encode + Mux`. В `cpal` callback запрещены аллокации, мьютексы, syscalls и логирование — только lock-free `rtrb`.
5. **Безопасность медиа и FFI:** без `unwrap()`/`expect()` в парсинге, декодере, пользовательских JSON и темах; ошибки — типизированные, повреждённый кадр → placeholder. Опасные HW/кодек-пробы изолируются self-spawn воркером.
6. **Zero Hardcoded UI Styles:** цвета, радиусы и границы только из `ThemeTokens`; при смене темы очищается кэш `Canvas`; `lock_viewport_neutral` сохраняет нейтральную подложку плеера.
7. **Чётные размеры вывода:** ширина и высота кадра перед YUV420-энкодером всегда выравниваются до кратных 2.
8. **Ошибки, логи и тесты:** `thiserror` в библиотеках, `anyhow` только в `kerframe-cli`; краши и потери устройства пишутся в лог и не теряют проект; изменения сопровождаются тестами (транзакции/Undo для core, golden-frame для render, VFR/PTS для media, offline PCM/DSP для audio).

## Hygiene (Docs & Code)

- В спеках и комментариях кода фиксируется только актуальный целевой контракт; история переписки («перенесено из Фазы X», «вместо старого Y», «раньше было Z», «чтобы не писать дважды», «эквивалент X») запрещена.
- Запрещены ИИ-шаблоны и защитные оговорки («это X, а не Y», «никакого Electron/веб-прослоек», «не вслепую», «5 систем, 1 программа», рекламные эпитеты, вводная вода); писать прямо, что система делает.
- Строгий SSOT: факт, структура или список полей описываются ровно в одном профильном документе, в остальных — только ссылка. Номера фаз и задач живут только в `docs/ROADMAP.md`.
- Комментарии в коде объясняют только *почему* (инварианты, unsafe/FFI-контракты, неочевидная математика/layout GPU); пересказ кода и changelog-заметки запрещены.
- После правок документации перепроверять ссылки на разделы и актуальность имён типов/структур во всех файлах.

## Workflow

1. Определи задачу в `docs/ROADMAP.md` и прочитай профильные документы по карте.
2. Соблюдай DAG, Non-Goals, инварианты и SSOT документов; обход `ProjectEngine::apply` запрещён.
3. Отмечай пункт `[x]` только после прохождения DoD и всех гейтов.

## Verification Gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

**Лицензия:** проект и документация — MIT (`LICENSE`). Официальные релизы используют LGPL-сборку FFmpeg (shared libs, без `libx264`/`libx265`); GPLv3-сборка FFmpeg допустима только локально.
