# Kerframe

Kerframe — видеоредактор (NLE) на Rust: монтаж, звук и экспорт на GPU. Работает как десктопный редактор и как MCP-сервер для ИИ-агента на том же проекте.

## Ключевые возможности

- **Монтаж:** многодорожечный таймлайн, ripple/linked/J-L-cut, мультивыделение, фейды, маркеры и J/K/L.
- **Инструменты:** Copy/Paste Attributes, Track Lock/Hide, удаление пустот, ручки фейдов, контекстные меню.
- **Цвет и композитинг:** слои с трансформацией, кропом и альфа-смешиванием, преобразование цвета по метаданным потока.
- **Звук:** микшер, EQ, компрессор, gate, limiter, ducking, живой LUFS-метр и 2-pass нормализация.
- **Экспорт:** H.264/HEVC/AV1/ProRes/DNxHR, 8/10-bit, встроенные пресеты, диапазон In/Out и главы.
- **MCP:** агент читает проект, импортирует и монтирует клипы, рендерит кадры и запускает экспорт; откат одним `Ctrl+Z`.
- **Интерфейс:** таймлайн с вейвформами и миниатюрами, инспектор, HUD, встроенные темы и пользовательские JSON-темы.
- **Производительность:** GPU-композитинг, Audio Conform-кэш для скраббинга, кэши превью, прокси и `.peaks`.
- **Диагностика:** телеметрия в HUD, логи, `kerframe doctor` и диагностический архив.

## В планах

Расширенные эффекты и цветокоррекция, маски, переходы, слои композитинга, редактор кейфреймов, управление скоростью и zero-copy. Подробности — в [дорожной карте](docs/ROADMAP.md).

## Как работает

- `kerframe-core` хранит модель проекта, команды, транзакции и `Undo/Redo`; UI и MCP меняют проект через `ProjectEngine::apply`.
- `kerframe_render::Compositor` собирает кадр на `wgpu`; превью, экспорт и MCP-рендер используют общие шейдеры и цветовой пайплайн.
- `kerframe-media` отвечает за FFmpeg через `rsmpeg`, `kerframe-audio` — за PCM/DSP и `cpal`, `kerframe-session` — за загрузку, воспроизведение и экспорт.
- Экспорт идёт конвейером `Decode → GPU Composite → Encode + Mux` на отдельном GPU-контексте.

## Платформы

Windows, macOS и Linux на `x86_64` и `arm64` с аппаратным GPU (дискретным или интегрированным/UMA). Для совместимости и CI доступны software-адаптеры `WARP`/`llvmpipe`.

## Быстрый старт

Нужны Rust (Edition 2024, stable), FFmpeg 8.x shared libraries и dev-заголовки. FFmpeg 9.x не поддерживается.

```bash
# Linux: ставит локальный FFmpeg 8 в ~/.local/share/kerframe/ffmpeg8
./scripts/setup-ffmpeg-linux.sh
# macOS: brew install ffmpeg@8; Windows: .\scripts\setup-ffmpeg-win.ps1
cargo run -p kerframe-cli -- encoders
cargo run -p kerframe-cli -- probe clip.mp4
cargo run -p kerframe-cli -- render project.kerframe.json out.mp4 --encoder libopenh264
```

## Документация

| Документ                                               | Содержание                                                    |
| :----------------------------------------------------- | :------------------------------------------------------------ |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)         | Границы системы, потоки, владение, координаты, цвет, лицензия |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md)           | Модель данных, `.kerframe.json`, команды, транзакции          |
| [`docs/MEDIA_AND_RENDER.md`](docs/MEDIA_AND_RENDER.md) | Декодер, шейдеры, экспорт, аудио, диагностика                 |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md)       | Темы, раскладка UI, HUD и окно экспорта                       |
| [`docs/MCP_SPEC.md`](docs/MCP_SPEC.md)                 | MCP-транспорт, `McpHost` и инструменты                        |
| [`docs/ROADMAP.md`](docs/ROADMAP.md)                   | Фазы, чеклисты и Definition of Done                           |

## Лицензия

Код и документация — **MIT** (`LICENSE`). Официальные сборки используют LGPL-версию FFmpeg с динамической линковкой (без `libx264`/`libx265`). Подробности — в [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) 5.2.

Уведомление `jpeg-encoder` (IJG)

> This software is based in part on the work of the Independent JPEG Group.
