# Kerframe

**Kerframe** — нативный кроссплатформенный видеоредактор (NLE) на Rust, спроектированный одновременно для человека (GUI) и ИИ-агента (MCP) на едином таймлайне. Ориентир по интерфейсу и отзывчивости — Zed Editor: строгий интерфейс, максимальная отзывчивость и полная прозрачность стека рендера.

> **Статус:** Фаза 1 (фундамент и headless-рендер) завершена: `kerframe-core`, `kerframe-media`, `kerframe-render` и `kerframe-cli` (`render`, `probe`, `encoders`) реализованы и покрыты тестами. GUI, аудио-движок и MCP-мост относятся к следующим фазам.

## Ключевые свойства

- **Единое пространство человек + агент:** все правки — и из UI, и из MCP — проходят через атомарные транзакции `ProjectEngine::apply(Transaction)` с общим `Undo/Redo`.
- **100% WYSIWYG:** превью, экспорт и MCP-инструмент `render_frame` используют один и тот же GPU-композитор `kerframe-render::Compositor`.
- **Нативный стек:** Rust (Edition 2024), `iced` + `iced_wgpu`, `wgpu` + WGSL (WESL-компоновка — с Фазы 4), `rsmpeg`/FFmpeg, `cpal` + `rtrb` + `rubato` (+ pitch-preserved stretch в Фазе 4), `rmcp`. Без Electron, WebView и JavaScript.
- **Дизайн-система:** `Shadcn Zinc` по умолчанию, data-driven темы через JSON (`ThemeTokens`), нейтральная подложка плеера (`lock_viewport_neutral`), HUD с телеметрией рендера.
- **Один процесс = один проект:** несколько проектов открываются независимыми экземплярами `kerframe`.

## Документация

| Документ | Содержание |
| :--- | :--- |
| [`AGENTS.md`](AGENTS.md) | Корневая карта проекта: DAG крейтов, Non-Goals, инварианты, команды проверки |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | Видение, стек, структура workspace и технические контракты (wgpu, FFmpeg, координаты, цвет, потоки, версионирование) |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md) | Модель данных `kerframe-core`, `.kerframe.json`, `EditCommand`, `Transaction`, `Undo/Redo` |
| [`docs/MEDIA_AND_RENDER.md`](docs/MEDIA_AND_RENDER.md) | Декодер, прокси, `wgpu`-композитор и шейдеры, экспорт, аудио-движок |
| [`docs/DESIGN_SYSTEM.md`](docs/DESIGN_SYSTEM.md) | `Shadcn Zinc`, `ThemeTokens`, компоновка окна, темизация, HUD телеметрии |
| [`docs/MCP_SPEC.md`](docs/MCP_SPEC.md) | Транспорт и инструменты MCP-моста для ИИ-агентов |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | Поэтапный план работ и Definition of Done |

`CLAUDE.md` — символическая ссылка на `AGENTS.md` для Claude Code.

## Целевые платформы

- **Приоритет 1:** Windows 10/11 (x86_64), GPU NVIDIA / AMD / Intel, `DX12` / `Vulkan`.
- **Приоритет 2:** macOS (`Metal`) и Linux (`Vulkan`).
- **Fallback:** программный рендеринг (`wgpu` software adapter) и software-кодеки LGPL-сборки (`libopenh264`/`libsvtav1`); `libx264`/`libx265` в официальные бинарные релизы не входят (допустимы только в локальной GPLv3-сборке FFmpeg).

## Дорожная карта

1. **Фаза 1 (завершена):** фундамент и headless-рендер (`kerframe-core` + `kerframe-media` + `kerframe-render`, видео-экспорт через pipe в `ffmpeg`; аудио-микс подключается в Фазе 2).
2. **Мини-шаг 1.5:** `Arc<DecodedFrame>`/`FramePayload`, кросс-платформенная валидация `kerframe-render` на DX12/Vulkan/Metal и расширение `ExportConfig` (In/Out, аудиокодек, пресеты).
3. **Фаза 2:** аудио-движок с выходным ресемплером и reconnect `cpal`, micro-fades/кроссфейды, EQ/компрессор/gate/limiter, ducking, живой LUFS-метр в превью и 2-pass `-14 LUFS` в экспорте; прямой `rsmpeg`-энкодер/муксер без двойного pipe, развязанный 3-стадийный конвейер экспорта и VFR PTS-маппинг.
4. **Фаза 3:** быстрый GUI-редактор на `iced` (двухслойный `Canvas`, атомарный playhead), on-canvas gizmos и Fill/Cover, мультивыделение/Copy-Paste Attributes/угловые фейды/Track Lock-Hide/Ripple Delete Gap, авто-раскладка многодорожечных OBS-записей, ripple/linked/J-L-cut, маркеры, J/K/L shuttle, пресеты раскладок клавиш, Async Decode Scheduler с Cut Lookahead/latest-wins, инспектор/Command Palette/HUD, экспорт и auto-save/crash recovery.
5. **Фаза 4:** оптимизация трафика VRAM (кэш YUV-плоскостей, direct YUV sampling, адаптивный VRAM-бюджет, single-pass экспорт), эффекты и кейфреймы, цветокоррекция/LUT, HDR→SDR tone mapping, GPU-скопы, маски, переходы, adjustment layers/compound clips, speed ramp/reverse/freeze + pitch-preserved stretch, субтитры, All-Intra прокси и пакет тем.
6. **Фаза 5:** Live MCP-мост для совместного монтажа человека и агента (включая маркеры и новые команды монтажа).
7. **Фаза 6:** полировка, headless MCP, zero-copy GPU-resident рендер (`VideoToolbox → IOSurface → Metal`, `D3D12VA → DX12`, `Vulkan Video → Vulkan` и прямой `rsmpeg`-энкодер), prefetch/GOP-кэш, WESL shader fusion, фоновый рендер-кэш и релиз v1.0.

Подробности и чеклисты — в [`docs/ROADMAP.md`](docs/ROADMAP.md).

## Лицензия

Исходный код и документация Kerframe распространяются по лицензии **MIT** — полный текст в [`LICENSE`](LICENSE).

Официальные бинарные релизы используют LGPL-сборку FFmpeg с динамической линковкой (`libopenh264`/`libsvtav1`, без `libx264`/`libx265`). GPLv3-сборка FFmpeg с `libx264`/`libx265` в официальные релизы не включается. Подробности — в [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) (раздел 5.2). Уведомления сторонних компонентов (шрифты `Geist`/`Inter`/`JetBrains Mono` под SIL OFL 1.1, LGPL FFmpeg и др.) включаются в `THIRD_PARTY_LICENSES` релизного архива.
