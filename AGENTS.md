# AGENTS.md — Kerframe

Kerframe — нативный кроссплатформенный NLE на Rust (`iced` + `wgpu` + `rsmpeg`/`ffmpeg` + `rmcp`), спроектированный одновременно для человека (GUI) и ИИ-агента (MCP) на едином таймлайне.

## Documentation Map (Read Before Coding)

Перед работой над конкретным крейтом обязательно прочитай профильный документ — не полагайся на предположения:

- Архитектура, техконтракты (координаты, цвет, потоки, линковка FFmpeg): `docs/ARCHITECTURE.md`
- Модель данных, `.kerframe.json`, `EditCommand`, `Transaction`: `docs/CORE_SCHEMA.md`
- Декодер, прокси, `wgpu`/WGSL композитор и `f32` аудио-движок: `docs/MEDIA_AND_RENDER.md`
- Дизайн-система (`Shadcn Zinc`), `ThemeTokens`, Iced-стили и HUD: `docs/DESIGN_SYSTEM.md`
- MCP-сервер (`rmcp`) и контракты инструментов: `docs/MCP_SPEC.md`
- Текущая фаза, чеклист задач и Definition of Done: `docs/ROADMAP.md`

## Workspace DAG (Strict Dependency Rules)

Нарушение графа зависимостей запрещено:

- `kerframe-core` → **нет внутренних зависимостей** (0 GPU / FFmpeg / Iced / MCP)
- `kerframe-media` → `kerframe-core`
- `kerframe-audio` → `kerframe-core`, `kerframe-media`
- `kerframe-render` → `kerframe-core`, `kerframe-media`
- `kerframe-mcp` → `kerframe-core` **только** (сервер `rmcp` + async trait `McpHost`; без `kerframe-render`, `kerframe-media`, `kerframe-audio`, `kerframe-ui` и без `wgpu`)
- `kerframe-ui` → `kerframe-core`, `kerframe-media`, `kerframe-render`, `kerframe-audio` (**без** `kerframe-mcp`)
- `kerframe-cli` → все крейты (composition root: единый бинарник `kerframe`; поднимает `kerframe-ui` и `kerframe-mcp`, реализует `McpHost`, прокидывает каналы в управляющий контур и оркестрирует экспорт)
- **FFI/`rsmpeg`:** весь `rsmpeg` и `unsafe` FFI — строго в `kerframe-media`; `kerframe-audio` получает готовые `f32` PCM-блоки через API/канал и не зависит от `rsmpeg`.
- **Общие DTO:** `ExportConfig`, `ExportCommand`, `ExportStatus`, `EncoderInfo`, `AudioPeaks` определены один раз в `kerframe-core` (модули `export`/`media`) и не дублируются в других крейтах.

## Strict Non-Goals (NEVER Implement)

- Захват экрана, вебкамеры или системного звука.
- Встроенные ML/ASR/OCR/TTS (Whisper, дубляж и т.д.) — только импорт `.srt`/`.ass`/JSON.
- Встроенный 3D-движок — рендеры из Blender импортируются как видео с альфой или PNG-секвенции.
- Мультипроектность в одном окне (1 процесс = 1 проект).
- Любые веб-технологии (Electron, WebView, JS/HTML).

## Core Engineering Invariants

1. **Единая шина мутаций:** ни `kerframe-ui`, ни `kerframe-mcp` не меняют `Project` напрямую — только через `ProjectEngine::apply(Transaction)`. `kerframe-mcp` зависит только от `kerframe-core` и работает с остальными крейтами через async trait `McpHost`, который реализует `kerframe-cli`.
2. **100% WYSIWYG:** превью, экспорт и `render_frame` для MCP обязаны использовать один и тот же `kerframe-render::Compositor`.
3. **Единая версия `wgpu`:** `kerframe-render` обязан использовать строго ту же версию `wgpu`, что и `iced_wgpu`.
4. **Никаких блокировок UI и Audio-треда:**
   - Декод, `ffprobe`, прокси, I/O и экспорт работают только в фоновых потоках/задачах.
   - В `cpal` audio callback запрещены аллокации (`Vec`/`Box`), мьютексы и системные вызовы — только lock-free `rtrb`.
5. **Безопасность медиа-путей:** запрещены `unwrap()` / `expect()` в парсинге, декодере и пользовательских JSON-темах; ошибки не приводят к аварийному завершению процесса, а записываются в диагностический журнал (повреждённый кадр → placeholder).
6. **Zero Hardcoded UI Styles:** в `kerframe-ui` запрещено хардкодить цвета, радиусы и толщины границ — всё читается из `ThemeTokens`; при смене темы очищается кэш `Canvas`. Инвариант `lock_viewport_neutral` сохраняет тёмную подложку плеера по умолчанию.
7. **Чётные размеры вывода:** ширина/высота кадра перед YUV420-энкодером всегда выравниваются до кратных 2.
8. **Обработка ошибок:** `thiserror` во всех библиотечных крейтах, `anyhow` допустим только в `kerframe-cli`.
9. **Лицензия и FFmpeg:** исходный код и документация проекта распространяются по лицензии MIT (`LICENSE`). Официальные бинарные релизы используют LGPL-сборку FFmpeg без `libx264`/`libx265`; GPLv3-сборка FFmpeg в официальные релизы не включается.

## Workflow

1. Определи крейт и задачу в `docs/ROADMAP.md`, прочитай профильные документы из карты выше.
2. Соблюдай DAG, Non-Goals и инварианты; не обходи `ProjectEngine::apply(Transaction)` и не добавляй обходных путей для MCP.
3. Пиши тесты вместе с изменением: для `kerframe-core` — транзакции, `Undo/Redo`, кейфреймы; для `kerframe-render` — golden-frame тесты при изменении пайплайна.
4. Перед завершением задачи запусти все Verification Gates.
5. Отмечай пункт в `docs/ROADMAP.md` как `[x]` только после прохождения DoD соответствующей фазы.

## Verification Gates (Run Before Finishing Any Task)

Любая завершённая задача должна проходить:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
