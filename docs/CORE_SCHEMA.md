# Kerframe — Модель данных и транзакции (`kerframe-core`)

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Читать перед работой над `kerframe-core`, `.kerframe.json`, `EditCommand`, `Transaction`, `ProjectEngine`. Системные контракты — в [`ARCHITECTURE.md`](ARCHITECTURE.md).

---

## 1. Границы `kerframe-core`

- Ноль внутренних зависимостей и ноль зависимостей от GPU, FFmpeg, Iced, MCP, `tokio` и аудио-устройств. `std::fs` допускается только в `persistence` (атомарная запись `.kerframe.json`); `ProjectEngine::apply`, парсинг и вычисления не выполняют I/O.
- Крейт владеет моделью, валидацией, командами, историей `Undo/Redo`, ревизиями и генерацией событий/снэпшотов.
- **Единственный способ изменить `Project`** — `ProjectEngine::apply(Transaction)`. UI, MCP и воркеры не получают `&mut Project` и не мутируют модель напрямую.
- Все внешние операции (probe, импорт, декод, прокси, пики) завершаются до транзакции; команды фиксируют их результат в модели.
- Модель сериализуема в `.kerframe.json` и детерминирована: одинаковое состояние + одинаковая транзакция дают одинаковый результат и события.

---

## 2. Время, числовые типы и геометрия

### 2.1. Время

- `TimeUs = i64` — целочисленные микросекунды для всех таймингов таймлайна, клипов, исходников и кейфреймов; `f64` для времени запрещён.
- `Rational { num: i64, den: i64 }` (`den > 0`) — точные рациональные величины (FPS, дробные `24000/1001`, `30000/1001`, `60000/1001`). Пересчёт кадр ↔ время — целочисленной/рациональной арифметикой с явным детерминированным округлением.
- **Привязка к границам, без накопления:** номер кадра `n` переводится во время от начала клипа/проекта как `round_i128(n * 1_000_000 * fps.den / fps.num)` (округление к ближайшему, half-to-even); инкрементальное `time_us += frame_dur_us` запрещено. Граница аудиосэмплов задаётся чистой функцией `us_to_sample(t) = round_i128(t * sample_rate / 1_000_000)` (детерминированное округление к ближайшему, half-to-even); диапазон клипа в микшере — `[us_to_sample(timeline_start), us_to_sample(timeline_end))`, разность абсолютных границ, а не `us_to_sample(duration)`. Смежные клипы после `SplitClip` используют одну и ту же границу и стыкуются без зазора и лишнего сэмпла.

### 2.2. Семантика клипа во времени

- `timeline_start >= 0`, `source_in >= 0`, `duration > 0` (на таймлайне), `timeline_end = timeline_start + duration`.
- `time_remap: TimeRemap` (раздел 3.8) задаёт отображение времени таймлайна в время источника: `Constant { speed, reverse }`, `SpeedCurve { curve, reverse }` или `FreezeFrame { source_time_us }`. В `Constant` `speed` — конечный положительный множитель `(0.0; 1000.0]` (`MAX_CLIP_SPEED = 1000.0`, `1.0` — нормальная скорость); в `SpeedCurve` позиция в источнике — интеграл скорости по времени таймлайна, а не `dt * speed(t)`; `FreezeFrame` удерживает один кадр источника.
- Диапазон исходника: `[source_in, source_end)`, где `source_end` — производный аксессор `Clip::source_end()`, не сериализуемое поле: `source_in + scale_time_us(duration, speed)` для `Constant`, `source_in + ∫₀ᵗ v(τ)dτ` для `SpeedCurve`; для `FreezeFrame` источник фиксирован на `source_time_us`, а `source_end == source_in` (хэндлы не расходуются). Для `Video`/`Audio`/`ImageSequence` диапазон помещается в `metadata.duration_us` ассета; для статических (`Image`, текст, `Adjustment`) `source_in == 0` и разрешена любая положительная `duration`.
- Клипы на одной дорожке не перекрываются: интервалы `[timeline_start, timeline_end)` не пересекаются; переходы на стыке описываются отдельной сущностью 3.8 и не меняют это правило.
- Для CFR и VFR действует одно правило выбора: последний декодированный кадр с `pts_us <= target_pts_us + 2 µs` (на дробных FPS `24000/1001`, `30000/1001`, `60000/1001` допускается точное рациональное сравнение в `i128`: с микросекундами `pts_ticks * time_base.num * 1_000_000 <= target_us * time_base.den`, а при известном `fps` и номере кадра `n` `pts_ticks * time_base.num * fps.num <= n * fps.den * time_base.den`), а не по `frame_index / fps`; единое округление PTS и это правило исключают дубль кадра #0/пропуск #1 на границе вида `16684 <= 16683`. `is_vfr` в метаданных — информационный флаг и не управляет корректностью декода.

### 2.3. Координаты и посадка слоя

- `position: Animated<Vec2>` — нормализованные координаты центра относительно центра холста: `(0, 0)` — центр, `(-1, -1)` — левый верхний угол видимого холста, `(+1, +1)` — правый нижний; `+x` вправо, `+y` вниз; `position` не клампится.
- `anchor: Vec2` — доли `[0.0; 1.0]` локальных границ слоя, по умолчанию `(0.5, 0.5)`.
- `crop` — доли `[0.0; 1.0]` для `left`/`right`/`top`/`bottom` нетрансформированного логического слоя; сумма противоположных сторон `< 1.0`.
- `scale: Animated<f32>` (`1.0` = 100%) и `fit: Contain | Cover` (по умолчанию `Contain`): `Contain` вписывает исходник без искажения с полями, `Cover` заполняет холст без искажения с обрезкой выходящих частей.
- Значения не зависят от разрешения исходника/прокси/превью; рендерер пересчитывает их в пиксели конкретного фреймбуфера.

---

## 3. Модель проекта

### 3.1. `Project`

| Поле | Тип | Назначение |
| :--- | :--- | :--- |
| `schema_version` | `u32` | Версия `.kerframe.json`; для v1 строго `1` |
| `metadata` | `ProjectMetadata` | Имя/автор/описание, не влияют на рендер |
| `canvas` | `CanvasSettings` | Логические параметры холста и звука |
| `assets` | `AssetId → Arc<Asset>` | Реестр импортированных ассетов |
| `timeline` | `Timeline` | Упорядоченные дорожки и клипы |
| `compounds` | `BTreeMap<CompoundId, Timeline>` | Именованные вложенные таймлайны для `ClipContent::Compound`; DAG без циклов, вложенность ≤ 8 |
| `audio_master` | `AudioMaster` | Master bus: `gain_db` в `[-96.0; 24.0]` (по умолчанию `0.0`) и опциональный `true_peak_dbtp` в `[-40.0; 0.0]` |

`Project` использует структурное разделение: `Track` и `Asset` хранятся за `Arc`, а `Track.clips` — `Vec<Arc<Clip>>`. Правка одного клипа клонирует только указательный массив затронутой дорожки и сам изменённый `Clip`; остальные клипы, дорожки и ассеты разделяются. `ProjectEngine::apply` валидирует на рабочей копии с тем же разделением, а `Undo/Redo` хранит снэпшоты, разделяющие неизменённые `Clip`. `Project.compounds` хранит общие compound-таймлайны по `CompoundId`; вложенные `ClipContent::Compound` ссылаются на них по ID, циклы и глубина вложенности > 8 отклоняются.

### 3.2. `CanvasSettings`

| Поле | Тип | Контракт |
| :--- | :--- | :--- |
| `width`, `height` | `u32` | Логический холст; положительные и **чётные** |
| `fps` | `Rational` | Частота кадров проекта, поддерживает дробные значения |
| `sample_rate` | `u32` | Частота аудио проекта; по умолчанию `48000` |
| `color_space` | enum | Рабочее/выходное цветовое пространство; по умолчанию `bt709` |

Смена настроек холста (`16:9 → 9:16`) выполняется транзакцией и не переписывает нормализованные координаты, кропы и кейфреймы.

### 3.3. `Asset`

| Поле | Тип | Назначение |
| :--- | :--- | :--- |
| `id` | `AssetId` | Стабильный непрозрачный ID, не переиспользуется |
| `kind` | `Video \| Audio \| Image \| ImageSequence \| Lut` | Тип исходника; `Lut` — `.cube`-файл для `ColorGrade` (субтитры — не ассет, см. `ImportSubtitles`) |
| `relative_path` | путь | Относительно каталога `.kerframe.json` |
| `fallback_absolute_path` | путь | Абсолютный запасной путь |
| `status` | `Online \| MissingMedia` | Runtime-статус, `#[serde(skip)]`; при десериализации `MissingMedia`, инициализируется загрузчиком |
| `metadata` | `AssetMetadata` | Результаты probe: длительность, разрешение, FPS, альфа, аудиопотоки (`stream_index`, кодек, частота, каналы, язык), пиксельный формат, цветовые metadata, битность, `rotation_deg`, `is_vfr` (информационный флаг) |

- `AssetMetadata.sar: Rational` — Sample Aspect Ratio (по умолчанию `1/1`; `num > 0`, `den > 0`, нормализуется/валидируется без нулевых и отрицательных значений). Probe извлекает SAR из `AVStream.sample_aspect_ratio` (fallback из кадра); поле используется геометрией слоя и проверкой совместимости Smart Cut, сериализуется в `.kerframe.json` как часть метаданных ассета.
- Аудио-клип может ссылаться на видеоассет и использовать его аудиопоток (`stream_index`).
- `AssetKind::Lut` адресуется из `ColorGrade.lut_asset_id`; LUT использует те же `relative_path`/`fallback_absolute_path`, `MissingMedia`/`RelinkAsset`, кэш и санитайзинг Diagnostic Bundle, но не проходит медиаprobe: `.cube` парсится при первом использовании.
- Производные данные (прокси, `.peaks`, кэши) не входят в `Project` и не сериализуются; полный список — 3.8.
- `MissingMedia`: проект открывается без паники, клипы остаются в модели, рендерится детерминированная заглушка, доступна команда `RelinkAsset` (обновляет пути/метаданные/статус без смены ID и клипов; неудачный probe медиаассета или нечитаемый `.cube` отклоняет команду). Отсутствующий LUT даёт нейтральную цветокоррекцию (identity) до `RelinkAsset`.
- `ImageSequence`: путь может указывать на конкретный кадр, printf-шаблон (`%d`, `%Nd`, `%0Nd`, `1 <= N <= 12`, `%%`; правила FFmpeg `image2`) или каталог; первый кадр выбирается детерминированно по `(номер, длина числовой части)`. Для `Video`/`Audio`/`Image` шаблоны и каталоги не раскрываются.

### 3.4. `Timeline` и `Track`

- `Timeline` — упорядоченный список `Track` снизу вверх: первая дорожка — нижняя (фон), каждая следующая перекрывает предыдущие при композитинге; правило одинаково для превью, экспорта и `render_frame`.
- `Track`:
  - `id: TrackId`, `kind: Video | Audio | Overlay/Text`, `name`;
  - `clips: Vec<Arc<Clip>>`, отсортированы по `timeline_start`, без перекрытий; правка клипа клонирует только его `Arc` и изменённый `Clip`, указатели остальных клипов разделяются;
  - `mute`, `solo` — для аудиодорог (семантика — в `MEDIA_AND_RENDER.md` 3);
  - `audio_effects: Vec<AudioEffect>` (до 16, только для `Audio`-дорожек) и `ducking: Option<Ducking>` (сайдчейн после FX и mute источника, DAG без циклов и самоссылок);
  - `locked: bool` — запрещает ripple-сдвиги, разрезание и случайное перемещение клипов дорожки (остальные дорожки могут сдвигаться ripple-командами);
  - `hidden: bool` — исключает видеодорожку из композитинга/экспорта (остаётся на таймлайне);
  - `transitions: Vec<Transition>` — переходы на стыках соседних клипов этой дорожки, упорядочены по `left_clip.timeline_end`; пара `(left_clip_id, right_clip_id)` уникальна (структура и `TransitionParams` — 3.8).
- Высота дорожки в `Project` не входит: это UI-состояние сессии (вне `ProjectEngine`, `Undo/Redo`, `revision` и `Unsaved`; может храниться в настройках UI).
- Идентификаторы `AssetId`, `TrackId`, `ClipId`, `EffectId`, `CompoundId`, `TransitionId` глобально уникальны в проекте и не переиспользуются после удаления; команды адресуют существующий клип по `clip_id`.

### 3.5. `Clip`

| Поле | Тип | Контракт |
| :--- | :--- | :--- |
| `id` | `ClipId` | Стабильный ID |
| `content` | `ClipContent` | Tagged enum: `Media { asset_id }`, `Text(TextClipData)`, `Adjustment`, `Compound { compound_id }`; ровно один вариант |
| `link_group` | `Option<LinkGroupId>` | Группа связанных A/V-клипов для синхронных операций (раздел 3.8) |
| `timeline_start`, `source_in`, `duration` | `TimeUs` | Позиции/длительность по разделу 2.2 |
| `time_remap` | `TimeRemap` | `Constant { speed, reverse }` (по умолчанию `{ speed: 1.0, reverse: false }`), `SpeedCurve { curve, reverse }` или `FreezeFrame { source_time_us }` (раздел 3.8) |
| `enabled` | `bool` | Выключенный клип не участвует в рендере/миксе, но остаётся на таймлайне |
| `transform` | `Transform` | `position`, `scale`, `rotation`, `anchor`, `opacity`, `blend_mode`, `fit`; в расширениях 3.8 — `motion_blur` |
| `crop` | `Crop` | Нормализованный кроп по сторонам |
| `video_fade_in_us`, `video_fade_out_us` | `TimeUs` | Независимые видео-фейды от угловых ручек; по умолчанию `0`, неотрицательные, могут превышать длительность и сохраняются при `TrimClip`/`SplitClip` |
| `layer_params` | параметры слоя | Скругление углов, рамка и параметры Uber-Shader |
| `effects` | `Vec<Effect>` | Упорядоченный список эффектов слоя |
| `audio` | `AudioParams` | Параметры звука клипа (только для аудио/медиа с аудио) |

- `ClipContent` сериализуется как `#[serde(tag = "kind", rename_all = "snake_case")]`: `media` (`asset_id: AssetId`), `text` (`TextClipData`), `adjustment` (без полей, применяет эффекты/цветокоррекцию слоя к нижележащим дорожкам) или `compound` (`compound_id: CompoundId`, ссылка на `Project.compounds`). Допустимые дорожки: `Media` — только совместимая дорожка (`Video`/`Audio` по типу ассета и потока), `Text` — только `Overlay/Text`, `Adjustment` — только `Video` и `Overlay/Text` (не `Audio`), `Compound` — только `Video` (рендерит визуальные дорожки вложенного таймлайна) и `Audio` (микширует `Audio`-дорожки вложенного таймлайна); `Video`-compound звук не воспроизводит, для звука вложенного таймлайна используется отдельный `Compound`-клип на `Audio`-дорожке (обычно в одном `link_group` с видео-клипом). `Compound` не может ссылаться на себя прямо или транзитивно и не превышает глубину вложенности 8. Текстовые клипы (включая импортированные субтитры) — обычные `Clip`; с ними работают `AddClip`, `RemoveClip`, `SplitClip`, `MoveClip`, `TrimClip`, `SetProperty` и `get_timeline_slice` без специальных сущностей.
- `Transform`: `position`/`scale`/`rotation` — `Animated`, `rotation` в градусах по часовой стрелке, `opacity` в `[0.0; 1.0]`, `scale >= 0.0`, `anchor` в `[0.0; 1.0]`, `fit: Contain | Cover`, `blend_mode: Normal | Add | Screen | Multiply`; `position`/`rotation` не клампятся. `rotation`, `crop`, `layer_params`, `audio` не меняют координатную базу 2.3: кроп применяется к нетрансформированному слою, затем трансформация вокруг `anchor`. В расширениях 3.8 `Transform` получает `motion_blur: Option<MotionBlur>`.
- `video_fade_*`: коэффициент `fade_factor` линейно растёт `0→1` на `video_fade_in_us` и спадает `1→0` на `video_fade_out_us`; итоговый `opacity = opacity_value * fade_factor`. Кейфреймы `opacity` не изменяются; угловые ручки редактируют `video_fade_*`, не конфликтуя с пользовательской анимацией прозрачности.
- `layer_params`: `corner_radius`/`border_width` в `[0.0; 0.5]`, `border_color` — каналы `[0.0; 1.0]`.
- `AudioParams`: `volume: Animated<f32>` в `[0.0; 16.0]` (по умолчанию `1.0`), `pan` в `[-1.0; 1.0]` (`0.0`), `fade_in_us`/`fade_out_us` (неотрицательные, могут превышать длительность, сохраняются при `TrimClip`/`SplitClip`; при превышении пропорционально сжимаются до длительности клипа), `stream_index: u32` (по умолчанию `0`, проверяется наличие потока у ассета), `channel_mode: Stereo | MonoMix | LeftOnly | RightOnly` (по умолчанию `Stereo`), `time_stretch: Varispeed | PitchPreserved` (по умолчанию `Varispeed`; `PitchPreserved` допустим только с `TimeRemap::Constant` в диапазоне `speed` 0,125–8× и `reverse = false`), `effects: Vec<AudioEffect>` (до 16; lookahead-лимитер запрещён на клипе). `micro_fade_us` задаёт 5–20 мс (5 мс по умолчанию, `0` выключает); автоматический micro-fade применяется к неконтигуальному краю клипа (стык или обрезанный хэндл источника) и клампится к половине длительности клипа. `crossfade_out` хранит `next_clip_id`, положительную `duration_us` и форму `EqualPower | Linear | Exponential` (`lengths()`: головной хэндл `before = ceil(D/2)`, хвостовой `after = floor(D/2)`); переход требует соседства, касания, исходных хэндлов и непересекающихся окон переходов. Хэндлы считаются по тому же `time_remap` (для `SpeedCurve` головной хэндл до начала воспроизведения использует постоянную скорость крайнего левого узла), а исходником может быть медиаассет или вложенный `Timeline` `Compound`-клипа.
- `Effect` содержит стабильный `id`, `kind`, `enabled` и типизированные параметры (`DualKawaseBlur`, `DropShadow`, `ColorGrade`, `ChromaKey`); стадия эффекта (`PreTransform` для `ChromaKey`/`ColorGrade`, `PostTransform` для пространственных) задана его `kind`, список `effects` упорядочивает проходы только внутри стадии, а `ReorderEffect` не переносит эффект через границу стадий (`MEDIA_AND_RENDER.md` 2.2). Анимируемые параметры используют `Animated<T>`. Диапазоны: `DualKawaseBlur.radius` `[0.0; 256.0]`; `DropShadow.offset_x/y` `[-1024.0; 1024.0]`, `blur` `[0.0; 256.0]`, `opacity` `[0.0; 1.0]`; `ColorGrade.exposure` `[-10.0; 10.0]` (`Animated<f32>`), `contrast`/`saturation` `[0.0; 4.0]` (`Animated<f32>`), `temperature`/`tint` `[-1.0; 1.0]` (`Animated<f32>`), `lift` — `Animated<[f32; 3]>` с каждым каналом в `[-1.0; 1.0]` (по умолчанию `[0.0, 0.0, 0.0]`), `gamma` — `Animated<[f32; 3]>` с каждым каналом в `[0.1; 4.0]` (по умолчанию `[1.0, 1.0, 1.0]`), `gain` — `Animated<[f32; 3]>` с каждым каналом в `[0.0; 4.0]` (по умолчанию `[1.0, 1.0, 1.0]`); точные формулы White Balance и порядок операций — `MEDIA_AND_RENDER.md` 2.2. `ColorGrade.lut_asset_id: Option<AssetId>` при `Some` обязан ссылаться на существующий `Asset` с `kind = Lut`; `ChromaKey.key_color` каналы `[0.0; 1.0]`, `similarity`/`smoothness`/`spill` `[0.0; 1.0]`.
- `TextClipData.words`: `WordTiming.text` непустой после `trim()`, `0 <= start_us < end_us <= clip.duration`, слова упорядочены и не перекрываются; пустой список допустим. `TextStyle`: `font_size` `[0.0001; 2.0]`, `outline_width` `[0.0; 0.5]`, цвета — каналы `[0.0; 1.0]`.

### 3.6. `Animated<T>` и кейфреймы

- `Animated<T>` — `Static(T)` или `Keyframed(Vec<Keyframe<T>>)`; `Keyframe<T>`: `time_us` (относительное от `timeline_start`, `0 <= time_us <= duration`), `value`, `interpolation`.
- Интерполяция: `Linear`, `EaseIn`, `EaseOut`, `EaseInOut`, `CubicBezier(x1, y1, x2, y2)` с `x1, x2` в `[0.0; 1.0]`.
- Кейфреймы строго упорядочены по `time_us`, дубликаты запрещены; до первого/после последнего действует крайнее значение. Кейфреймы привязаны к клипу: перемещение не сдвигает анимацию; правила `SplitClip`/`TrimClip` — в 4.1.

### 3.7. Общие DTO (модули `export` и `media`)

| DTO | Модуль | Назначение |
| :--- | :--- | :--- |
| `ExportConfig` | `export` | Полная конфигурация экспорта: видео, аудио, контейнер, геометрия, выбор энкодера, rate control, пайплайн и метаданные; поля, типы и дефолты — в 3.7.1. Потребители: UI, `ExportService`, `kerframe-render`, MCP. |
| `ExportPreset` | `export` | Встроенный именованный пресет (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB`, `Master 10-bit`) и чистый калькулятор битрейта под целевой размер по длительности; без FFmpeg/wgpu-типов. SDR-пресеты по умолчанию используют 8-bit (`nv12` для HW, `yuv420p` для software), `Master 10-bit` — 10-bit (`p010le`/`yuv420p10le`). |
| `ExportCommand` | `export` | `StartExport(ExportConfig)` / `CancelExport`; UI → `ExportService`; в MCP-схему не входит. |
| `ExportStatus` | `export` | `job_id`, стадия (`Decode`/`Composite`/`Encode`/`AudioMix`; `AudioMix` может идти параллельно видео), `audio_pass: Option<u8>` (1 — анализ LUFS, 2 — gain/limiter/кодек), `render_cache_hit_rate: Option<f32>`, `smart_cut: Option<SmartCutStats>` (`None` при отключённом Smart Cut), прогресс, FPS, скорость `x`, скользящий ETA, узкое место, ошибка. |
| `SmartCutStats` | `export` | `copied_gops: u64`, `reencoded_gops: u64`, `copied_frames: u64`, `total_frames: u64`, `fallback_reason: Option<String>`; статистика Smart Cut в `ExportStatus`. |
| `EncoderInfo` | `export` | ID/кодек/вид кандидата, доступность, причина, `measured_ms`; `capabilities`: `supported_pixel_formats`, `supported_rate_controls`, `max_width`, `max_height`, `supports_alpha`, `supported_profiles`, `supported_levels`, `supports_b_frames`, `supports_lookahead`, `supports_aq` (например, `libopenh264` — только 8-bit `yuv420p`, bitrate/QP, без `CRF` и 10-bit). Пустые списки и нулевые пределы размеров оставляют соответствующие параметры без ограничений. Альфа-канал и расширенные настройки требуют явного флага поддержки. Для проверки размеров используются габариты вывода из 3.7.1. UI отключает недоступные поля с причиной в тултипе. |
| `AudioPeaks` | `media` | Пики амплитуды `asset_id` с шагом `step_ms` (min/max на блок) и mipmap-пирамида для отрисовки; источник — `kerframe-media`, файловый формат — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 1.3, потребители — UI и MCP. |

#### 3.7.1. `ExportConfig`

| Поле | Тип | Контракт |
| :--- | :--- | :--- |
| `output_path` | `String` | Путь выходного файла. Расширение должно соответствовать контейнеру без учёта регистра. `.m4v` и `.mp4` обозначают `Mp4`. Встроенные пресеты выбирают контейнер по расширению и проверяют совместимость с кодеком. Пустой путь допустим в шаблоне до запуска экспорта. |
| `container` | `ExportContainer` | `Mp4 \| Mkv \| Mov \| Webm`, по умолчанию `Mp4`; выбирает муксер. Аудиокодек по умолчанию: `AAC` для `Mp4`/`Mov`, `Opus` для `Mkv`/`Webm`. Совместимость контейнера с видео/аудиокодеком, `export_alpha` и главами проверяется до старта. |
| `codec` | `String` | Семейство целевого видеокодека (`h264`, `hevc`, `av1`, `prores`, `dnxhr`, `vp9`); при `include_video = false` не используется. |
| `encoder_id` | `EncoderSelection` | `AutoHw` (по умолчанию; доступный HW-энкодер для `codec`, затем software fallback) или `Specific(String)` (ID из `EncoderInfo`; недоступный энкодер или несовпадение кодека отклоняются). При экспорте только аудио видеоэнкодер не проверяется. |
| `rate_control` | `RateControl` | Tagged enum: `Cbr { bitrate_kbps }`, `Vbr { target_kbps, max_kbps }`, `Cqp { qp }`, `Crf { crf }`; по умолчанию `Crf { crf: 18.0 }`. Битрейты `> 0`, `max_kbps >= target_kbps`, `qp` в диапазоне энкодера, `crf >= 0`; режим проверяется против `capabilities.supported_rate_controls`. |
| `encoder_speed` | `EncoderSpeed` | `Fast \| Quality`, по умолчанию `Fast`; `Quality` включает archival-дефолты `p6`/`multipass=qres`/`rc-lookahead=24` (`MEDIA_AND_RENDER.md` 2.1). |
| `preset` | `Option<String>` | Непустое имя пресета скорости кодека (например, `medium`), если энкодер его поддерживает. |
| `export_preset` | `Option<ExportPreset>` | Встроенный пресет; `None` — пользовательская конфигурация. Пользовательские шаблоны хранятся как сериализованный `ExportConfig` в `export_presets/*.json` (`DESIGN_SYSTEM.md` 3). |
| `profile`, `level` | `Option<String>` | Явный профиль (`Main`, `High`, …) и уровень (`4.1`, `5.1`, …); допустимость проверяется по capabilities и ограничениям кодека. |
| `output_width`, `output_height` | `Option<u32>` | Ширина и высота задаются парой положительных чётных чисел. Если оба поля равны `None`, используются размеры холста. |
| `output_fps` | `Option<Rational>` | Переопределение частоты кадров; `None` — `canvas.fps`; `Some` — положительная рациональная величина. |
| `pixel_format` | `ExportPixelFormat` | `nv12`/`p010le` для HW-энкодеров, `yuv420p`/`yuv420p10le` для software-энкодеров; 8-bit для SDR-пресетов по умолчанию (HW `nv12`, software `yuv420p`), 10-bit (`p010le`/`yuv420p10le`) включается явно. Проверяется по `capabilities.supported_pixel_formats`. |
| `color_space` | `ColorSpace` | Рабочее/выходное цветовое пространство; по умолчанию `bt709`. |
| `include_video`, `include_audio` | `bool` | Какие потоки писать; минимум один `true`. `include_video = false` — экспорт только аудио. |
| `export_alpha` | `bool` | По умолчанию `false`; сохранять альфа-канал (ProRes 4444 в MOV, VP9+alpha в WebM, PNG-секвенция) при поддержке контейнера, кодека и энкодера (`capabilities.supports_alpha`); при `include_video = false` отклоняется. |
| `range` | `Option<(TimeUs, TimeUs)>` | Диапазон In/Out `[start; end)`, `0 <= start < end`. |
| `audio_codec`, `audio_bitrate_kbps` | `Option<AudioCodec>`, `Option<u32>` | `AAC` (по умолчанию для `Mp4`/`Mov`) или `Opus` (для `Mkv`/`Webm`); битрейт по умолчанию 192/128 kbps; `Some(0)` отклоняется. |
| `target_lufs` | `Option<f32>` | Цель 2-pass нормализации; по умолчанию `Some(-14.0)`; `None` отключает; диапазон `[-70.0; 0.0]`. |
| `resample_quality` | `ResampleQuality` | `Fast \| HighQuality`, по умолчанию `Fast`; `HighQuality` включает 2-pass separable Lanczos3 для скейла (`MEDIA_AND_RENDER.md` 2.2), `Fast` — фильтр превью-уровня. `render_frame` всегда использует `HighQuality`. |
| `keyframe_interval` | `KeyframeInterval` | `Auto \| Frames(u32)`; `Frames(0)` отклоняется; `Auto` — значение пресета энкодера. |
| `b_frames`, `lookahead_frames`, `aq_strength` | `Option<u8>`, `Option<u16>`, `Option<u8>` | Переопределения числа B-кадров, lookahead и силы AQ; `None` — дефолты по `encoder_speed`; `Some` отклоняется, если энкодер не поддерживает control (`capabilities.supports_b_frames`/`supports_lookahead`/`supports_aq`). |
| `progressive_download` | `bool` | По умолчанию `true`; для `Mp4`/`Mov` резервирует `moov` (`moov_size`, fallback `movflags=+faststart` по `MEDIA_AND_RENDER.md` 2.1); `false` отключает резерв `moov`/faststart. |
| `chapters_from_markers` | `bool` | По умолчанию `false`; маркеры `Timeline` в пределах `range` пишутся как `AVChapter` с временем относительно начала экспорта; контейнер без поддержки глав отклоняет конфигурацию до старта. |
| `smart_cut` | `bool` | По умолчанию `true`; целевой контракт частичного lossless remux неизменённых closed GOP по `MEDIA_AND_RENDER.md` 1.4 с автоматическим fallback на GPU-энкод (исполнение — v1.1 по ROADMAP; в v1.0 поле валидируется/сериализуется и экспорт идёт обычным GPU-энкодом с `fallback_reason`). |
| `use_render_cache` | `bool` | По умолчанию `false` — мастеринг напрямую из исходников без чтения/записи L3 Render Cache; `true` — opt-in «черновой экспорт» с чтением L3 Render Cache. |
| `encoder_options` | `BTreeMap<String, String>` | Сырые пары `AVDictionary`; применяются последними и переопределяют одноимённые ключи, сгенерированные типизированными полями; пустые ключи отклоняются; остаток нераспознанных опций обрабатывается по `MEDIA_AND_RENDER.md` 1.2. |

- UI-поле `Estimated File Size` вычисляется налету по длительности и `rate_control` (`Cbr`/`Vbr`) и в `ExportConfig` не сериализуется.
- Комбинация кодека, контейнера, пиксельного формата, rate control, геометрии и advanced-полей проверяется против `EncoderInfo.capabilities` до старта; ошибки возвращаются типизированно без паники.
- MCP-схемы и `McpHost` строятся из этих же типов и типизированных `EditCommand`/`PropertyChange`/`AnimatedProperty`; дублирующие структуры и строковые пути свойств запрещены.
- DTO не входят в `.kerframe.json`; их владение — соответствующий сервис.

### 3.8. Расширения модели

> Сущности ниже ещё не реализованы в v1; их контракт ниже обязателен при реализации, с валидацией, тестами и обновлением этого документа. До появления пользовательских файлов поля v1 фиксируются здесь; после релиза ломающие изменения увеличивают `schema_version`.

- **Маркеры:** `Marker { id, time_us, name, color? }` в `Timeline` (упорядочены по времени, ID уникальны); команды `AddMarker`, `RemoveMarker`, `MoveMarker`, `SetMarkerLabel`. Не участвуют в рендере, сериализуются и читаются через MCP.
- **Ripple, связи и J/L-cut:** `Clip.link_group: Option<LinkGroupId>`; `LinkClips { clip_ids, link_group? }` создаёт новую группу (или назначает переданный ID) для совместимых клипов, `UnlinkClips { clip_ids }` очищает `link_group`. `RippleScope = TrackOnly | AllUnlockedTracks | LinkedTracks` (по умолчанию `AllUnlockedTracks`); команды `RippleDelete { clip_id, ripple_scope: RippleScope = AllUnlockedTracks }`, `RippleTrimClip { clip_id, edge, new_boundary, ripple_scope: RippleScope = AllUnlockedTracks }`, `RippleDeleteGap { track_id, start_us, ripple_scope: RippleScope = AllUnlockedTracks }`. Ripple-команды атомарно сдвигают/обрезают последующие клипы на затронутых дорожках без перекрытий; `Track.locked` всегда исключает дорожку из ripple/разрезания независимо от `ripple_scope`; `LinkedTracks` ограничивает ripple участниками `link_group`, `TrackOnly` — только исходной дорожкой. `SplitClip` одиночного клипа с `link_group = Some(id)` оставляет `Some(id)` у левой части и ставит `None` правой; синхронный `SplitClip` всех участников группы в одной транзакции назначает правым половинам один новый `LinkGroupId`, левым сохраняет исходный. J/L-cut — `MoveClip`/`TrimClip` связанного аудио-клипа с модификатором в одной транзакции.
- **Эргономика таймлайна:** мультивыделение и Copy/Paste Attributes выполняются пакетными `SetProperty`/`MoveClip`/`RemoveClip` в одной транзакции (отдельных сущностей нет); поля и `PropertyChange`-варианты — в 3.4–3.5 и 4.1. Авто-раскладка многодорожечных OBS-файлов использует `AudioParams.stream_index` и создаёт видео-клип и связанные аудио-клипы на отдельных дорожках одной транзакцией.
- **Аудио-эффекты и ducking:** типизированный `AudioEffect` (`Eq3Band`, `Compressor`, `NoiseGate`, `PeakLimiter` и др.) на дорожке/клипе с параметрами и порядком (до 16 эффектов на сущность); `Ducking { source_track_id, threshold_db, ratio, attack_ms, release_ms }`; `Audio Crossfade` как переход между соседними аудио-клипами. Сайдчейн `Ducking` образует DAG: самоссылка и циклы (`A → B → A`) отклоняются, `source_track_id` обязан существовать, съём сигнала выполняется после FX и mute дорожки-источника; `RemoveTrack` в той же транзакции удаляет ссылающиеся `Ducking`. `Project.audio_master` хранит `gain_db` (по умолчанию `0`) и опциональный `true_peak_dbtp`; lookahead клипового лимитера должен быть нулевым, а дорожка и master компенсируют задержки. См. `MEDIA_AND_RENDER.md` 3.
- **Переходы:** хранятся в `Track.transitions: Vec<Transition>` (упорядочены по `left_clip.timeline_end`) и описывают стык двух соседних клипов этой дорожки; допустимы только на визуальных дорожках (`Video`, `Overlay/Text`), на `Audio` используются `AudioParams.crossfade_out`. `Transition { id, left_clip_id, right_clip_id, kind: TransitionKind, duration_us, alignment: TransitionAlignment, params: TransitionParams }`; пара `(left_clip_id, right_clip_id)` уникальна в рамках дорожки. `TransitionKind = CrossDissolve | DipToBlack | Slide | Wipe`, `TransitionAlignment = Center | StartAtCut | EndAtCut`. `TransitionParams` — tagged enum с вариантом, соответствующим `kind`: `CrossDissolve` (без параметров), `DipToBlack { dip_color: [f32; 3] }` (sRGB-каналы `[0.0; 1.0]`, по умолчанию `[0.0, 0.0, 0.0]`), `Slide { direction: SlideDirection }` (`SlideDirection = Left | Right | Up | Down`), `Wipe { angle_deg: f32 }` в `[0.0; 360.0)` и `feather: f32` в `[0.0; 1.0]`; несовпадение `kind` и варианта `params` отклоняется валидацией. `left_clip_id`/`right_clip_id` обязаны быть соседними клипами этой дорожки; хэндлы проверяются по `alignment`: `Center` требует материал слева после `source_end` и справа до `source_in` на половину `duration_us` каждый, `StartAtCut` — хвостовой хэндл левого клипа на всю длительность, `EndAtCut` — головной хэндл правого; у клипов с `reverse = true` стороны хэндлов меняются местами. Статические клипы (`Image`, `Text`, `Adjustment`, `FreezeFrame`) не требуют хэндла и держат кадр. `duration_us > 0` и не больше доступных хэндлов с учётом `time_remap`. Для клипа `C` переход на левом стыке (клип — правый участник) даёт `overlap_before_start`, на правом (клип — левый участник) — `overlap_after_end`; это производные величины, не сериализуемые поля: `Center` — `ceil(D/2)` и `floor(D/2)`, `StartAtCut` — `0` и `D`, `EndAtCut` — `D` и `0`. Инвариант: `overlap_before_start + overlap_after_end <= C.duration`; иначе два перехода на одном клипе пересекаются и на дорожке одновременно активны три клипа. Окно выборки клипа в рендере расширяется на эти величины (`MEDIA_AND_RENDER.md` 2.1). Команды `AddTransition`, `RemoveTransition`, `SetProperty`. Каскад `ProjectEngine` в одной транзакции: `RemoveClip`/`MoveClip`, разрывающий стык, удаляет переход; `TrimClip` клампит `duration_us` по доступным хэндлам и удаляет переход при нуле; `SplitClip`, затрагивающий стык, обновляет или удаляет переход по тем же правилам.
- **Маски:** `Clip.mask: Option<Mask>` и `Effect.mask: Option<Mask>`. `Mask { kind: Rect | Ellipse, center: Animated<Vec2>, size: Animated<Vec2>, rotation_deg: Animated<f32>, feather: Animated<f32>, invert: bool }`; `size` — доли `(0.0; 1.0]` от ширины/высоты области применения (единая шкала для `Clip.mask` и `Effect.mask`, `1.0` — полная ширина/высота), `feather` в `[0.0; 1.0]` задаёт ширину мягкой границы в пикселях целевого фреймбуфера как `feather * min(target_w, target_h)`. `rotation_deg` применяется в пиксельных (aspect-corrected) координатах относительно `center`, поэтому на неквадратном холсте поворот `Rect`/`Ellipse` не перекашивает форму. Система координат `center`: для `Clip.mask` и `Effect.mask` у Post-Transform Spatial FX — холст `[-1.0; 1.0]` по обеим осям (2.3), для `Effect.mask` у Pre-Transform FX — нетрансформированный источник `[0.0; 1.0]`. Маска слоя режет альфу после трансформа (garbage matte вокруг `ChromaKey`), маска эффекта смешивает `mix(input, output, mask)` в координатном пространстве своего эффекта. Редактируются в инспекторе и оверлее плеера, участвуют в golden-frame тестах.
- **Adjustment Layers и Compound Clips:** `ClipContent::Adjustment` — клип без ассета/текста на дорожке `Video` или `Overlay/Text`, чьи `effects` и `ColorGrade` применяются к нижележащим дорожкам в Z-порядке; `ClipContent::Compound { compound_id }` ссылается на `Project.compounds[compound_id]: Timeline` с собственными `timeline_start`/`duration` клипа-обёртки и временем вложенного таймлайна. На `Video` compound-клип рендерит визуальные дорожки (`Video`/`Overlay/Text`) вложенного таймлайна и не воспроизводит его звук; на `Audio` — микширует `Audio`-дорожки вложенного таймлайна и не рендерит видео. `Project.compounds` хранит общие compound-таймлайны по `CompoundId`, допускает повторное использование одного compound несколькими клипами; граф ссылок `Compound → ClipContent::Compound` обязан быть ацикличным, глубина вложенности ≤ 8; `RemoveAsset` проверяет ссылки во всех compounds. Вложенный `Timeline` не имеет собственной длительности сверх клипов: если правка делает его максимальный `timeline_end` меньше `source_end` любого внешнего `ClipContent::Compound`, транзакция отклоняется валидацией (кадр не удерживается, тишина не подставляется); внешний клип должен быть предварительно обрезан/сдвинут. Обе сущности — обычные сериализуемые узлы, изменения только через `EditCommand`, с `Undo/Redo`, `SplitClip`/`MoveClip`/`TrimClip`; удаление compound отклоняется, пока на него есть ссылки.
- **Time Remap, Speed Ramp, Reverse, Freeze Frame:** `Clip.time_remap: TimeRemap` — tagged enum без комбинируемых полей: `Constant { speed, reverse }`, `SpeedCurve { curve, reverse }` или `FreezeFrame { source_time_us }`. `Constant.speed` — конечный множитель в `(0.0; MAX_CLIP_SPEED]`; `reverse` инвертирует направление отображения времени (для `Constant` источник идёт от `source_end` к `source_in`, для `SpeedCurve` — обратный ход по интегралу). `SpeedCurve` — кусочно-линейная функция `v(t)` с узлами `(time_us, speed)`, `speed` в `(0.0; MAX_CLIP_SPEED]`, узлы строго возрастают по `time_us`. Интеграл `S(t) = ∫₀ᵗ v(τ)dτ` — строго монотонная кусочно-квадратичная функция; на сегменте `[t_i, t_{i+1}]` с `v_i`, `v_{i+1}`: `S(t) = S_i + v_i·Δ + (v_{i+1} - v_i)·Δ² / (2·(t_{i+1} - t_i))`, `Δ = t - t_i`. Обратная функция на сегменте решается в замкнутой форме через `sqrt`; поиск сегмента — бинарный `O(log K)`, без численной квадратуры и без `dt * speed(t)`. Вне диапазона узлов кривая продолжается постоянной скоростью крайнего узла. `FreezeFrame { source_time_us }` требует `0 <= source_time_us <= asset.metadata.duration_us`, удерживает кадр на `source_time_us` и не воспроизводит звук; комбинации `FreezeFrame` со `speed`/`reverse` не существуют. Правила `SplitClip`/`TrimClip` для `TimeRemap` — в 4.1. `Varispeed` и `PitchPreserved` используют то же отображение для позиции в источнике: первый меняет тон вместе со скоростью, второй сохраняет высоту тона и допустим только для `Constant` (`speed` 0.125–8×, `reverse = false`); аудио- и видеопозиция считаются по одной функции времени.
- **Transform Motion Blur:** `Transform.motion_blur: Option<MotionBlur>` с `shutter_angle_deg: f32` в `(0.0; 360.0]`; отсутствие поля (`None`) отключает эффект. Выдержка — `shutter_us = shutter_angle_deg / 360 * frame_duration_us`, число субкадров — `samples = clamp(ceil(shutter_angle_deg / 22.5), 2, 16)` (180° → 8, 360° → 16). Для субкадра `i` интерполируются только `position`/`scale`/`rotation` в момент `t + (i / (samples - 1) - 0.5) * shutter_us` с клампингом к локальному окну клипа; исходный кадр декодируется один раз в `t`, `Pre-Transform FX` выполняются один раз, субкадры накапливаются в `Rgba16Float` с равными весами, `Post-Transform FX` применяются после накопления. Статический трансформ даёт no-op. Число субкадров одинаково в превью, `render_frame` и экспорте; результат детерминирован.
- **Производные данные:** auto-save/recovery-файлы, L1/L2/L3-кэши (Audio Conform, Render Cache, прокси, `.peaks`, `.ptsidx`, `ThumbnailAtlas` `.tpack`, `wgpu::PipelineCache`) — не часть `Project`, живут в конфиг/кэш-директориях сервисов.

---

## 4. Команды, транзакции и `ProjectEngine`

### 4.1. `EditCommand`, `PropertyChange`, `AnimatedProperty`

Реализованный набор v1 (все команды сериализуемы, обратимы, валидируются детерминированно, не имеют побочных эффектов вне `Project` и покрыты тестами применения/отклонения/отката):

| Команда | Параметры | Семантика |
| :--- | :--- | :--- |
| `AddAsset` / `RemoveAsset` / `RelinkAsset` | `asset`; `asset_id`; новые пути/метаданные | Управление реестром ассетов; `RemoveAsset` запрещён при ссылающихся клипах (включая клипы внутри `Project.compounds`) и `ColorGrade.lut_asset_id`; `RelinkAsset` обновляет `MissingMedia` без смены ID |
| `AddTrack` / `RemoveTrack` / `ReorderTrack` | `track`; `track_id`; `track_id`, `new_index` | Управление дорожками (порядок снизу вверх); `RemoveTrack` удаляет клипы с обратимостью |
| `AddClip` / `RemoveClip` | `track_id`, `clip`; `clip_id` | Добавление/удаление клипа с проверкой типа дорожки, уникальности ID и перекрытий |
| `SplitClip` | `clip_id`, `at_us` | Разрез строго внутри клипа; части сохраняют непрерывность исходника, свойств и анимации; keyframes/слова делятся по границе |
| `TrimClip` | `clip_id`, `edge: Start \| End`, новая граница | Согласованное изменение `timeline_start`/`source_in`/`duration`; проверка границ исходника; keyframes сдвигаются/отбрасываются с граничным интерполированным ключом |
| `MoveClip` | `clip_id`, `target_track_id`, `timeline_start` | Перемещение по времени/совместимым дорожкам без изменения `source_in`/`duration` |
| `SetCanvasSettings` | новые параметры холста | Разрешение/FPS/аудио/цветовое пространство с валидацией чётности/положительности |
| `SetProperty` | `change: PropertyChange` | Строго типизированное изменение свойства; для `Animated<T>` без кейфрейма — `Static(value)` |
| `AddEffect` / `RemoveEffect` / `ReorderEffect` | `clip_id`, `effect`, `index?`; `effect_id`; `new_index` | Управление списком эффектов; порядок задаёт проходы только внутри стадии, `ReorderEffect` не переносит эффект через границу Pre-Transform/Post-Transform |
| `AddKeyframe` / `RemoveKeyframe` | `clip_id`, `property: AnimatedProperty`, `keyframe`/`time_us` | Управление кейфреймами; дубликат времени запрещён; после удаления последнего — `Static` |
| `ImportSubtitles` | `track_id`, `clips: Vec<Clip>` | Добавить непустой список заранее разобранных текстовых клипов на `Overlay/Text`; каждый `Clip` оборачивается в `Arc` при записи в `Track.clips`; без отдельной сущности субтитров |

Расширения модели из 3.8 (маркеры, ripple/связи, переходы, маски, adjustment/compound, speed ramp/reverse/freeze, motion blur) добавляются типизированными `EditCommand` с теми же гарантиями сериализации, валидации, обратимости и покрытия тестами. `AddClip`/`ImportSubtitles` принимают `Clip` по значению и оборачивают каждый в `Arc` при записи в `Track.clips`; правка адресует клип по `clip_id` и клонирует только его.

- `PropertyChange` — tagged enum без строковых путей. Базовые варианты v1: `ClipEnabled { clip_id, enabled }`, `TimeRemap { clip_id, value }`, `TransformPosition { clip_id, value }`, `TransformScale { clip_id, value }`, `TransformRotation { clip_id, value }`, `Opacity { clip_id, value }`, `Crop { clip_id, value }`, `BlendMode { clip_id, value }`, `LayerParam { clip_id, param, value }`, `EffectParam { clip_id, effect_id, param, value }` (scalar-параметры), `EffectColorParam { clip_id, effect_id, param, value: [f32; 3] }` (`ColorGrade.lift`/`gamma`/`gain`), `AudioVolume { clip_id, value }`, `AudioPan { clip_id, value }`, `AudioFade { clip_id, value }`, `AudioStreamIndex { clip_id, stream_index }`, `TrackMute { track_id, mute }`, `TrackSolo { track_id, solo }`. Расширения 3.8: `TransformFit { clip_id, value }`, `VideoFade { clip_id, edge, duration_us }`, `AudioChannelMode { clip_id, value }`, `TrackLocked { track_id, locked }`, `TrackHidden { track_id, hidden }` и др. Расширение — новым вариантом enum с обновлением JSON-схемы и тестов.
- `AnimatedProperty` — типизированный enum для `AddKeyframe`/`RemoveKeyframe` (`TransformPosition`, `TransformScale`, `TransformRotation`, `Opacity`, `AudioVolume`, `LayerParam { param }`, `EffectParam { effect_id, param }`); тип `Keyframe<T>` соответствует варианту.
- **`TrimClip` и `SplitClip` — краевые случаи:** для `TrimClip(Start)` `Δ = new_timeline_start - old_timeline_start`; у статических/текстовых/`Adjustment` клипов `source_in` остаётся `0`, у времязависимых с `TimeRemap::Constant { speed, reverse: false }` `source_in` меняется на `scale_time_us(Δ, speed)` и остаётся `>= 0` в пределах ассета; при `reverse = true` воспроизведение идёт `source_end → source_in`, поэтому `TrimClip(Start)` сохраняет `source_in` и сдвигает `source_end` на `-scale_time_us(Δ, speed)` (через `duration` с ограничением `source_end <= asset.duration`), а `TrimClip(End)` при `reverse = true` сохраняет `old_source_end` (кадр начала клипа на таймлайне) и обновляет `source_in = old_source_end - scale_time_us(duration, speed)` с клампом `duration` до `source_in >= 0`. Для `TimeRemap::FreezeFrame { source_time_us }` `TrimClip` меняет только `timeline_start`/`duration` и не трогает `source_time_us` и `source_in`. Кейфреймы при `TrimClip(Start)` сдвигаются на `-Δ`, при `TrimClip(End)` не сдвигаются; выпавшие отбрасываются, на срезе внутри сегмента интерполяции вставляется граничный кейфрейм с клампингом ограниченных свойств (`scale >= 0`, `opacity` в `[0; 1]`, `corner_radius`/`border_width` в `[0; 0.5]`, `volume` в `[0; 16]`, параметры эффектов по 3.5); `position`/`rotation` не клампятся; при растягивании вне диапазона крайние ключи не добавляются (действует clamp). `AudioParams.fade_*` и `video_fade_*` сохраняются без изменений, в том числе если длиннее новой длительности. `SplitClip`: `cut = at_us - old_timeline_start`; правая половина получает новый `ClipId` и новые `EffectId`, сдвиг `-cut` для keyframes/слов; слово, пересекающее границу, обрезается в обе половины, `TextClipData` пересобирается из оставшихся слов; `fade`-поля обеих половин сохраняются; для одиночного клипа с `link_group = Some(id)` левая половина сохраняет `Some(id)`, правая получает `None`, а синхронный разрез связанной группы одной транзакцией назначает правым половинам один новый `LinkGroupId`; `FreezeFrame` в обеих половинах сохраняет `source_time_us`. Для `TimeRemap::SpeedCurve { curve, reverse }` `SplitClip` вставляет узел `(cut, v(cut))`, делит узлы по `cut` и сдвигает `time_us` правой половины на `-cut`; `TrimClip(Start)` сдвигает стартовую границу воспроизведения в источнике (`source_in` для `reverse = false`, `source_end` для `reverse = true`) на `S(Δ)`, вставляет узел `(0, v(Δ))`, обрезает левые узлы и перебазирует оставшиеся `time_us` на `-Δ`; `TrimClip(End)` задаёт `duration = new_timeline_end - timeline_start`, отбрасывает узлы за новой границей (если отброшен хотя бы один узел и узла ровно на границе не было, добавляет граничный узел `(duration, v(duration))`, сохраняя форму кривой до конца клипа), для `reverse = false` сохраняет `source_in` и клампит длительность до `S⁻¹(asset.duration - source_in)`, а для `reverse = true` сохраняет `old_source_end`, клампит длительность до `S⁻¹(old_source_end)` и обновляет `source_in = old_source_end - S(duration)`.

### 4.2. `Transaction` и `PreviewOverride`

- `Transaction { label: String, source: EditSource, commands: Vec<EditCommand> }` — атомарная единица `Undo/Redo`: одна транзакция = один шаг отмены.
- `EditSource`: `Human` (UI) или `Agent` (MCP); `label` — непустое человекочитаемое описание; `commands` — непустой список.
- **Transient Preview (drag-to-scrub, gizmos, перемещение клипов):** во время зажатой мыши UI формирует легковесный `PreviewOverride` (локальные изменения свойств/трансформа для выделения) и передаёт его только в превью-рендер и оверлей. `PreviewOverride` не входит в `Project`, `ProjectSnapshot`, `Undo/Redo` и `revision`; `ProjectEngine` не вызывается на каждый `MouseMove`. На `MouseUp` накопленные изменения коммитятся **одной** `Transaction` (с коалесценцией промежуточных значений), на `Escape` — отбрасываются. Так драг на 120 Гц не засоряет историю и не клонирует проект.
- **Коалесценция Undo:** помимо drag на `MouseUp`, клавиатурный ввод и правки инспектора (набор текста субтитра, повторные стрелки/шаг, многократные `+/−`, scrub-поля) коалесцируются в один шаг `Undo` по производному ключу `(EditSource, merge_key, timeout)`/окну бездействия. `merge_key` — вычисляемый реализацией производный ключ (сущность + свойство + операция), а не поле `Transaction`/DTO и не новое публичное API; смена сущности, свойства или источника (`Human`/`Agent`) начинает новый шаг. Серия мелких правок не вытесняет историю (лимит 200) и откатывается одним `Ctrl+Z`; контракт задаёт требование и ключ/окно поверх существующих `Transaction`/`ProjectEngine`.
- `ProjectEngine::apply` использует структурное разделение `Project` (3.1): валидация на рабочей копии копирует только затронутые дорожки/ассеты и изменённые клипы; `Track.clips` работает как поклиповый copy-on-write.

### 4.3. `ProjectEngine::apply(tx)`

1. **Валидация на рабочей копии:** команды применяются последовательно к копии; любая ошибка (неизвестный ID, перекрытие, выход за границы исходника, несовместимая дорожка, невалидный enum/кейфрейм, дубликат времени и т.п.) отклоняет **всю** транзакцию; состояние, история и подписчики не меняются.
2. **Фиксация:** рабочая копия становится `Project`; снэпшот `Project` до транзакции вместе с `{ label, source, changed_entities }` кладётся в `Undo` (structurally-shared `Arc`, без генерации обратных команд), `Redo` очищается, `revision` увеличивается. Транзакции с одинаковым `EditSource` и производным `merge_key` (сущность + свойство + операция; ключ вычисляется реализацией и не является полем `Transaction`/DTO) в окне коалесценции 4.2 объединяются в один шаг `Undo` без роста истории; глубина ограничена 200 шагами, самые старые записи вытесняются.
3. **Публикация:** подписчики получают `ProjectEvent` и новый `Arc<ProjectSnapshot>`; UI и MCP видят изменения одновременно. Тот же снэпшот сохраняется в lock-free `ArcSwapOption<ProjectSnapshot>` для panic hook; `apply` не берёт мьютексов, которые может держать паникующий поток.
4. **Ошибка:** типизированная ошибка `kerframe-core` без паники/`unwrap`; состояние прежнее.

`undo()`/`redo()` меняют местами текущий снэпшот и верх `Undo`/`Redo` по тем же правилам атомарности и публикации, увеличивают `revision` и порождают события; обратимость любой транзакции следует из сохранённого снэпшота, а не из инверсии команд.

### 4.4. `ProjectEvent` и подписчики

- События: `TransactionApplied { revision, label, source, changed_entities }`, `Undone { revision, ... }`, `Redone { revision, ... }`, `ProjectLoaded { revision }`.
- `changed_entities` содержит ID изменённых клипов/дорожек/ассетов/эффектов; UI использует его для `agent_highlight` (последняя транзакция `Agent` подсвечивает клипы до следующего ручного действия).
- Подписчики (`kerframe-ui`, `kerframe-media`, `kerframe-audio`, `kerframe-render`) не блокируют `apply` длительными операциями: получают снэпшот/событие и работают асинхронно. `ProjectEngine` — единственный владелец `Project`, `revision`, `Undo/Redo`; `Arc<Mutex<Project>>` и прямые мутации запрещены.

---

## 5. Формат `.kerframe.json` (schema_version 1)

- UTF-8 JSON; корневые поля: `schema_version`, `metadata`, `canvas`, `assets`, `timeline`, `compounds` (отсутствующее поле при загрузке трактуется как пустой `BTreeMap`).
- `schema_version` обязателен и равен `1`; несовместимое/отсутствующее значение — явная ошибка загрузки без паники. Неизвестные необязательные поля игнорируются; ломающие изменения увеличивают версию.
- **Auto-save / recovery:** периодические восстановительные копии (`.kerframe.recovery.json`/журнал) не заменяют пользовательский файл; повреждённый recovery-файл логируется и игнорируется.
- **Ассеты:** относительный путь от каталога проекта, затем fallback; отсутствие файла → runtime `MissingMedia`, проект открывается без паники.
- **Не сохраняются:** `Undo/Redo`, runtime-поля (`Asset.status`), L1/L2/L3-кэши (кадры, композиты, Audio Conform, Render Cache), прокси, `.peaks`, `.ptsidx`, `.tpack`, `wgpu::PipelineCache`, состояние фоновых задач, кэш энкодеров, UI-состояние (высота дорожек и т.п.).
- **Запись:** атомарная — временный файл `.{file}.tmp-{pid}-{seq}` в той же директории, `sync_all`, `rename`; при ошибке временный файл удаляется.
- **Валидация при загрузке** повторяет инварианты: чётные размеры холста, `AssetMetadata.sar` (`num > 0`, `den > 0`, по умолчанию `1/1`), `TimeRemap` (положительный `speed`/скорости узлов в `(0.0; 1000.0]`, строгая монотонность узлов `SpeedCurve`, `FreezeFrame.source_time_us` в пределах ассета, совместимость `PitchPreserved` только с `Constant` 0.125–8× без `reverse`), неотрицательные тайминги, непересекающиеся клипы, корректные диапазоны кейфреймов, допустимый вариант `ClipContent` и совместимость с типом дорожки, ацикличность и глубину ≤ 8 `Project.compounds`, непревышение `source_end` внешних compound-клипов максимальным `timeline_end` вложенного `Timeline`, существующий `AssetKind::Lut` для `ColorGrade.lut_asset_id`, диапазоны эффектов/слоя/аудио (включая `ColorGrade.tint`/`lift`/`gamma`/`gain` с поканальными `[f32; 3]`-дефолтами), `MotionBlur.shutter_angle_deg` в `(0.0; 360.0]`, `channel_mode`/`time_stretch`/`fit`/`fade`-поля, границы источника с учётом `ImageSequence`, правила `Transition`/`TransitionParams`, валидность `RippleScope` и `LinkGroupId`, ацикличность `Ducking`, валидность хэндлов переходов и `overlap_before_start + overlap_after_end <= duration`. Значения по умолчанию и состав `Transform`/`Crop`/`Effect`/`AudioParams` фиксируются в коде, тестах сериализации и этом документе.
- **Селекторы маски:** для `Mask.size` оба компонента в `(0.0; 1.0]`, `rotation_deg` — конечное число в градусах, `feather` в `[0.0; 1.0]`; координаты, доли `size`, aspect-corrected поворот и `feather`-в-пикселях проверяются по 3.8.

---

## 6. Обязательные тесты `kerframe-core`

- Применение и отклонение каждой `EditCommand`; `RemoveAsset` при ссылках клипов и `ColorGrade.lut_asset_id` отклоняется; `RelinkAsset` при неудачном probe медиаассета или нечитаемом `.cube` отклоняется.
- Атомарность транзакции: ошибка в середине не меняет состояние; `Undo/Redo` на structurally-shared снэпшотах: обратимость, очистка `Redo`, лимит глубины 200, корректность `revision`/событий.
- `SplitClip`/`TrimClip`/`MoveClip`: непрерывность исходника, свойств, кейфреймов, `fade`-полей; запрет перекрытий; `SplitClip` текста/слов и сдвиг таймингов; граничные интерполированные кейфреймы и клампинг.
- Время: `round_i128` для кадров и `us_to_sample` для границ сэмплов не дают накопленного дрейфа; смежные клипы после `SplitClip` стыкуются бит-в-бит; дробные FPS `24000/1001`/`30000/1001`/`60000/1001` на границе `16684`/`16683` выбирают правильный кадр по правилу +2 µs/точного рационального сравнения (без дубля #0 и пропуска #1).
- `AssetMetadata.sar`: значение по умолчанию `1/1`, отклонение `num <= 0`/`den <= 0`, round-trip `.kerframe.json`, использование в геометрии слоя и проверке совместимости Smart Cut.
- Коалесценция Undo: клавиатурный ввод/правки инспектора в одном окне бездействия по производному `(EditSource, merge_key)` (сущность + свойство + операция; вычисляется реализацией и не является полем `Transaction`/DTO) дают один шаг `Undo`; смена сущности/свойства/источника начинает новый шаг; серия мелких правок не вытесняет историю 200 шагов и откатывается одним `Undo`.
- Структурное разделение `Project`: клон разделяет неизменённые `Arc<Track>`/`Arc<Asset>`/`Arc<Clip>`; правка одного клипа в дорожке из 600 субтитров не клонирует остальные клипы (`Arc::ptr_eq` сохраняется), а `Undo/Redo` на 200 шагов не создаёт 120 000 копий; `PreviewOverride` не меняет `Project`/`Undo`/`revision`, на `MouseUp` коммитится одна транзакция.
- `MotionBlur`: валидация `shutter_angle_deg`, детерминированное число субкадров (180° → 8, 360° → 16), no-op для статического трансформа, одинаковый результат в превью/`render_frame`/экспорте, отсутствие дополнительного декодирования исходника.
- `ExportConfig.use_render_cache`/`smart_cut`/`ExportStatus.audio_pass`/`render_cache_hit_rate`/`smart_cut`: serde round-trip, значения по умолчанию (`use_render_cache = false`, `smart_cut = true`), `false` отключает чтение и запись L3 Render Cache, `true` — opt-in черновой экспорт; `SmartCutStats` сериализуется и отдаётся в `ExportStatus`.
- `AudioParams.stream_index`/`channel_mode`/`time_stretch`, `Transform.fit`, `video_fade_*`, `Track.locked`/`hidden`: значения по умолчанию, валидация, сериализация, сохранение при `TrimClip`/`SplitClip`.
- `PropertyChange`/`AnimatedProperty`: serde round-trip tagged enum, отклонение неизвестных вариантов, без строковых путей.
- `Animated<T>`: режимы интерполяции, границы, `CubicBezier`, привязка к клипу при перемещении/разрезании.
- `.kerframe.json`: round-trip, `schema_version`, `MissingMedia`, неизвестные необязательные поля, повреждённый JSON, `Asset.status` не пишется в файл; координаты не зависят от прокси/превью.
- `ImageSequence`: паттерны/валидные формы/выбор первого кадра/отсутствие раскрытия для не-sequence.
- Валидация ограничений: `WordTiming`, `ColorGrade.lut_asset_id` (существующий `AssetKind::Lut`) и диапазоны `ColorGrade.tint`/`lift`/`gamma`/`gain`, `MotionBlur.shutter_angle_deg`, `video_fade_*`, `channel_mode`, клампинг граничных кейфреймов, сохранение fade-полей и пересборка `TextClipData.text`.
- Маркеры, ripple/связи/`RippleDeleteGap`/`RippleScope`/`LinkGroupId` (включая правила `SplitClip`), переходы в `Track.transitions` (`(left_clip_id, right_clip_id)`, `TransitionParams`, хэндлы, каскады, непересечение `overlap_before_start + overlap_after_end` на одном клипе), маски слоя/эффекта (координатные пространства, доли `size`, aspect-corrected `rotation_deg` и `feather`-в-пикселях), `ClipContent`/adjustment/compound (допустимые `Track.kind`, DAG без циклов, лимит вложенности 8, запрет сокращения вложенного `Timeline` ниже внешнего `source_end`), `TimeRemap` (`Constant`/`SpeedCurve`/`FreezeFrame`, монотонность, интеграл/обратная функция, узлы при `SplitClip`, граничные случаи, откат); аудио-модель (`AudioEffect`/`Ducking` DAG и `RemoveTrack`/кроссфейды); экспортные DTO (`ExportConfig` со всеми полями 3.7.1 и дефолтами, `ExportPreset`, `EncoderInfo.capabilities`, `SmartCutStats`, калькулятор битрейта) — serde round-trip, граничные случаи и отклонение невалидных комбинаций (нечётные размеры, `output_fps <= 0`, отсутствие обоих потоков, `export_alpha` без поддержки, `b_frames`/`lookahead_frames`/`aq_strength` без capability, диапазон `range`, битрейты/CRF, приоритет `encoder_options`).

---

## 7. Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — инварианты, DAG, потоки, координатные/цветовые контракты.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — как медиа/рендер/аудио читают модель.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — история, `[UI]`/`[MCP]`, `agent_highlight`.
- [`MCP_SPEC.md`](MCP_SPEC.md) — как инструменты MCP формируют `Transaction` и читают снэпшоты.
