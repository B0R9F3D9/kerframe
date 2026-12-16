# Kerframe — Дорожная карта

> Профильный документ к [`AGENTS.md`](../AGENTS.md). Живой чеклист: задача отмечается `[x]` только после фактической проверки и прохождения DoD; фаза закрывается, когда отмечены все её задачи и DoD. Профильные контракты — в [`ARCHITECTURE.md`](ARCHITECTURE.md), [`CORE_SCHEMA.md`](CORE_SCHEMA.md), [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md), [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md), [`MCP_SPEC.md`](MCP_SPEC.md); в задачах ниже — только объём работ и ссылки.

**Текущий статус:** Фаза 1 завершена; выполняется мини-шаг 1.5, Фаза 2 не начата.

## Правила и гейты

- Фазы идут последовательно: 1 → 1.5 → 2 → 3 → 4 → 5 → 6.
- Обязательные гейты после каждой задачи:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- Тесты обязательны для каждой задачи: `kerframe-core` — транзакции/Undo/кейфреймы, `kerframe-render` — golden-frame/экспорт, `kerframe-media` — VFR/PTS/probe/декодер, `kerframe-audio` — offline PCM/DSP.

---

## Фаза 1: Фундамент и headless-рендер (завершена)

### Задачи

- [x] **1.1.** Cargo Workspace и сборка `rsmpeg` (FFmpeg 8.x, dynamic linking) под Windows/Linux/macOS; `scripts/setup-ffmpeg-win.ps1`; контракт — `ARCHITECTURE.md` 5.2.
- [x] **1.2.** `kerframe-core`: `Project`, `Timeline`, `Clip`, `Animated<T>`, `Transaction`, `Undo/Redo`, `.kerframe.json` и unit-тесты (`CORE_SCHEMA.md` 1–6).
- [x] **1.3.** `kerframe-media`: probe, `rsmpeg`-декодер (CPU + HW fallback), аудио-декод в `f32` PCM, LRU-кэш, фоновый `.peaks`.
- [x] **1.4.** `kerframe-render`: offscreen `wgpu`-композитор, WGSL-конвертация NV12→RGBA16F, Layer Uber-Shader (transform/crop/alpha), общие DTO в `kerframe-core`.
- [x] **1.5.** Видео-экспорт через pipe в `ffmpeg` CLI (без аудио) и 1-кадровый автодетект энкодеров с честным тестом `ffmpeg` без лицензионных банов.

### DoD

- [x] CLI `render`/`probe`/`encoders`: JSON-проект с 2 видеодорожками (альфа, кроп, трансформ) рендерит валидный MP4; тайминги стадий пишутся в диагностический журнал.
- [x] `render_frame(project, time_us)` детерминирован; golden-frame и core-тесты проходят; соблюдены единая версия `wgpu`, цветовой/альфа-пайплайн и чётные размеры вывода.

---

## Мини-шаг 1.5: Подготовка к Фазе 2

### Задачи

- [ ] **1.5.1.** Ввести контракт `VideoFrame { meta, payload: FramePayload }` с `FramePayload::Cpu(Arc<CpuPlanes>)`/`Gpu(ExternalSurface)`; `FrameRequest { target_pts_us, offsets }` и `FrameProvider::frames(request) -> Result<FrameSet, MediaError>`, в v1 `offsets = [0]` и кадры индекс-в-индекс; `CpuPlanes` держит `OwnedAvFrame` без копирования нативных плоскостей, `ByteBufferPool` — только для перепаковки и `swscale`-fallback (`MEDIA_AND_RENDER.md` 1.1).
- [ ] **1.5.2.** Базовый CI-workflow (GitHub Actions): `cargo test -p kerframe-render` с валидацией на software-адаптерах `WARP` (Windows DX12), `llvmpipe` (Linux Vulkan) и Metal (macOS), включая output-пасс с единым storage-буфером и atomic fallback (`ARCHITECTURE.md` 5.7, `MEDIA_AND_RENDER.md` 2.4).
- [ ] **1.5.3.** Расширить `ExportConfig` (`CORE_SCHEMA.md` 3.7): `range` In/Out, аудиокодек/битрейт с дефолтами `AAC`/MP4 и `Opus`/MKV-WebM, целевой LUFS, `encoder_options: BTreeMap<String, String>` (параметры в `AVDictionary`), `use_render_cache: bool` (по умолчанию `true`), пресеты `ExportPreset`, калькулятор битрейта под целевой размер и проверка комбинации кодека/пиксельного формата/rate control против `EncoderInfo.capabilities` до старта.
- [ ] **1.5.4.** Диагностика и устойчивость (`MEDIA_AND_RENDER.md` 4): `tracing-appender` с ротацией сессий (последние 10), стартовый баннер, panic hook с crash-файлом и recovery-дампом из lock-free `ArcSwapOption<ProjectSnapshot>`, обработчики `wgpu` `on_uncaptured_error`/`DeviceLost`, CLI `kerframe doctor` и сборка Diagnostic Bundle (`.zip` без медиафайлов и путей пользователя); инфраструктура guard режима `--internal-*` (без логов, recovery-файлов и инициализации `cpal`/UI).
- [ ] **1.5.5.** CLI `kerframe bench`: синтетический прогон 1080p/4K по стадиям `decode`/`composite`/`output` с p50/p95/p99 и FPS; стадия `encode` подключается в 2.5 вместе с `MediaEncoder` (`ARCHITECTURE.md` 5.8).
- [ ] **1.5.6.** Output-конвейер (`MEDIA_AND_RENDER.md` 2.1–2.2): GPU entry points `RGBA8`/`NV12`/`P010LE`/`yuv420p10le`/`yuv420p` (`cs_yuv420p` — 8×2 luma на invocation, atomic-free при `width % 8 == 0`; `cs_nv12`/`cs_p010`/`cs_yuv420p10le` — при `width % 4 == 0`; иначе atomic fallback); единый storage-буфер `array<u32>` без алиаса биндингов; generic zero-alloc API `PendingReadback::finish_with(|mapped: &[u8]| ...)` с построчным копированием в `AVFrame` и staging-кольцом `K = 3`; golden-frame тесты форматов.
- [ ] **1.5.7.** Синхронизировать `kerframe-core` с контрактами (`CORE_SCHEMA.md` 2.1, 3.1, 3.4–3.5, 3.8, 4.1–4.4): привязка кадров и аудиосэмплов к абсолютным границам (`round_i128`, `us_to_sample`, без накопления), snapshot-`Undo/Redo` с `{ label, source, changed_entities }` и лимитом 200 шагов, поклиповый CoW `Track.clips: Vec<Arc<Clip>>`, стабильные `revision`/`ProjectEvent`, `AssetKind::Lut`, `ColorGrade` с нейтральными дефолтами (`exposure=0`, `contrast=1`, `saturation=1`, `temperature=0`, `tint=0`, `lift=0`, `gamma=1`, `gain=1`) и `ColorGrade.lut_asset_id` с каскадом `RemoveAsset`/`RelinkAsset`; тесты транзакций, отката и сериализации.
- [ ] **1.5.8.** Бинарный `.peaks` v1 (`MEDIA_AND_RENDER.md` 1.3): 72-байтный заголовок с `path_hash`/fingerprint/`total_samples`, базовый уровень `(i16, i16)` и mipmap-пирамида, хранение в `cache_dir()/peaks`, квантование `f32 → i16` с clamp, атомарная запись, чтение нужного уровня без `serde_json`, API выбора уровня по ширине вьюпорта.

### DoD

- [ ] `VideoFrame`/`FramePayload`/`FrameRequest`/`FrameSet` — единый контракт без вложенных `Arc`; v1 `offsets = [0]`, `OwnedAvFrame` не копирует нативные плоскости, `ByteBufferPool` исключает аллокации на перепаковке/fallback.
- [ ] CI на software-адаптерах DX12/Vulkan и Metal зелёный; единый storage-буфер output-пасса и atomic fallback подтверждены на трёх бэкендах.
- [ ] `ExportConfig` содержит `range`, аудиокодек/битрейт, LUFS, `encoder_options`, `use_render_cache`, пресеты; комбинация проверяется против `EncoderInfo.capabilities`; unit-тесты проходят.
- [ ] Логи/баннер/`kerframe doctor`/crash-recovery из lock-free снэпшота работают; `kerframe bench` выдаёт p50/p95/p99.
- [ ] Форматы вывода, `cs_yuv420p` и `PendingReadback::finish_with` подтверждены тестами.
- [ ] Core использует абсолютные границы кадров/сэмплов без накопления, snapshot-`Undo/Redo` с лимитом 200 шагов и стабильным `revision`/событиями, `Track.clips: Vec<Arc<Clip>>` с поклиповым CoW, `AssetKind::Lut`/`ColorGrade.lut_asset_id` валидируются и каскадно удаляются; тесты зелёные.
- [ ] Бинарный `.peaks` v1 с 72-байтным заголовком читается/пишется атомарно в `cache_dir`, mipmap-уровень выбирается по ширине вьюпорта, квантование `f32 → i16` детерминировано.

---

## Фаза 2: Аудио-движок, `rsmpeg`-экспорт и VFR

### Задачи

- [ ] **2.1.** Ядро `kerframe-audio` (`MEDIA_AND_RENDER.md` 3): приём planar `f32` PCM без FFI (`AudioChunk { samples: Arc<[f32]>, channel_stride }`, interleaved только на выходе), `rubato`/varispeed, `f32`-микшер, `cpal` playback с lock-free `rtrb` и мастер-клоком `AtomicU64` + lock-free `seqlock`/`ArcSwap` якоря `{ anchor_timeline_us, anchor_samples, device_rate, speed_num, speed_den }` (J/K/L shuttle/реверс, underrun не инкрементирует счётчик, `playhead_us` через `i128`), выходной ресемплер `project_rate → device_rate`, обработка ошибок `cpal` callback через флаг в управляющий поток и переоткрытие `cpal::Stream` с backoff при ошибке/смене/отключении устройства. В `kerframe-media` — L3 Audio Conform Cache (`cache_dir/conform/<path_hash>-s<N>.conform`, planar `f32` чанки по 10 с, атомарная запись, инвалидация по fingerprint) и `spawn_audio_prepare`, который за один проход пишет `.peaks` и `.conform`; `AudioStreamSession` читает conform через `pread`/`mmap` без демуксера и seek, а пока файл строится — через базовый per-asset демуксер и аудио-буфер пакетов 2–4 с (этот буфер появляется здесь; в 3.9 тот же `PacketRing` расширяется до видео-GOP); окно `[playhead - 1 с, playhead + 3 с]`, LRU ≤ 16, переключение с micro-fade 5–20 мс; декод идёт в выделенном I/O-потоке и кладёт планарные блоки в per-session lock-free ring, DSP-поток не делает disk I/O. В `AudioParams` — `channel_mode: Stereo | MonoMix | LeftOnly | RightOnly` (`CORE_SCHEMA.md` 3.5).
- [ ] **2.2.** Micro-fades и аудио-переходы: автоматические fade-in/out 5–20 мс на склейках, fade-параметры клипа, `Audio Crossfade` (`MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.8).
- [ ] **2.3.** DSP-цепочка: 3-полосный EQ, компрессор, noise gate, peak limiter, volume envelopes, ducking как DAG без циклов/самоссылок (сайдчейн после FX и mute источника), PDC через `latency_samples()` и pre-roll с глобальным отбрасыванием первых `total_pdc_samples` (сэмпл `0` = кадр `0`) и pre-roll `PitchPreserved`-клипа на стыке, прогрев stateful DSP 100–250 мс до `range.start`; LUFS-контракт — живой LUFS-метр (Momentary/Short-term/Integrated), Master Gain и True Peak Limiter в превью; offline 2-pass — Pass 1 рендерит pre-master микс и сохраняет `f32` PCM (< 256 МиБ в RAM, иначе временный файл), Pass 2 применяет gain → True Peak Limiter → AAC/Opus с целевым `-14 LUFS` по умолчанию (`MEDIA_AND_RENDER.md` 3).
- [ ] **2.4.** `rsmpeg`-only медиа-слой (`MEDIA_AND_RENDER.md` 1.2): probe через `avformat_open_input`/`avformat_find_stream_info`; автодетект энкодеров/декодеров через self-spawn `kerframe --internal-probe-encoders`/`--internal-probe-decoders` с записью кода краша драйвера, асинхронным запуском после открытия окна и кэшем `encoder_cache.json` по `(kerframe_version, ffmpeg_version, gpu_adapter_id, gpu_driver_version)`; `EncoderInfo.capabilities`; FFI-валидация (размеры ≤ 16384×16384, `linesize`/указатели, `AV_EF_EXPLODE`, без общего `AVCodecContext`); режим `--internal-*` без логов, recovery-файлов и `cpal`/UI; релизный путь без `ffmpeg`/`ffprobe` CLI.
- [ ] **2.5.** Прямой `MediaEncoder` (`AVCodecContext` + `AVFormatContext`, `AVDictionary`/`encoder_options`, форматы `NV12`/`P010LE` и `yuv420p`/`yuv420p10le`) и развязанный 3-стадийный экспорт: владелец цикла — `kerframe-render::export` (`Decode` с clip-session lookahead и clip-affinity: `ClipDecoderSession` закреплена за одним воркером по `clip_id`, кадры адресуются `(frame_idx, layer_idx, offset_idx)` → bounded channel → `GPU Composite` → `Encode + Mux`), `AudioSampleSource`-адаптер создаёт `ExportService`; подключить `PendingReadback::finish_with` к переиспользуемому пулу `AVFrame` (`av_frame_make_writable`, построчное копирование с учётом `linesize`) без промежуточного `Vec<u8>`, кольцо staging-буферов `K = 3` и `device.poll(Wait)` только для `slot[N-K]`; проверять комбинацию кодека/формата/rate control против `EncoderInfo.capabilities`; поддержать `include_audio`, 2-pass LUFS (Pass 1 pre-master `f32` PCM стартует параллельно видео-экспорту, видео-`AVPacket` ждут в буфере 64–128 МиБ; Pass 2 стартует по готовности LUFS; temp-файл удаляется RAII), качественные defaults HW-энкодеров (`spatial-aq=1`, `temporal-aq=1`, `rc-lookahead=24`, `multipass=qres`, `bf=3`) и `libsvtav1` для CPU, аудиокодек/битрейт, `range`, телеметрию стадий `Decode`/`Composite`/`Encode`/`AudioMix` с `audio_pass` (`MEDIA_AND_RENDER.md` 2.1, `ARCHITECTURE.md` 4.4/5.5).
- [ ] **2.6.** VFR PTS-маппинг: единое правило «последний декодированный кадр с `pts_us <= target_pts_us`» для CFR и VFR; ленивый индекс ключевых кадров по GOP с использованием `AVStream::index_entries` без полного скана; `is_vfr` как информационный флаг и предупреждение при импорте; запросы `(clip_id, target_pts_us, offset_idx)` с `FrameSet` индекс-в-индекс (`[0]` в v1, temporal-эффекты добавляют `[-1, 0, +1]`); синхронизация длительностей/смещений и прокси; тесты отсутствия A/V-дрейфа на длинных VFR-фикстурах (`MEDIA_AND_RENDER.md` 1.1).

### DoD

- [ ] Аудио принимает planar `f32` PCM без FFI, поддерживает ресемплинг/varispeed, каналы `Stereo/MonoMix/LeftOnly/RightOnly`, `cpal` playback с `rtrb`, мастер-клок на `AtomicU64` + `seqlock`-якоре (`anchor_timeline_us`/`anchor_samples`/`device_rate`/`speed_num`/`speed_den`), выходным ресемплером и reconnect без краша; `AudioStreamSession` читает L3 Audio Conform Cache через `pread`/`mmap`, fallback идёт через общий на ассет демуксер и `PacketRing`, окно `[playhead - 1 с, playhead + 3 с]`, LRU ≤ 16 и переключение с micro-fade.
- [ ] DSP-цепочка и ducking-DAG детерминированы в превью/offline, PDC с глобальным отбрасыванием `total_pdc_samples`, pre-roll `PitchPreserved` на стыках и прогрев stateful DSP компенсируют задержки; на склейках нет щелчков; живой LUFS-метр и 2-pass нормализация с pre-master `f32` PCM работают по контракту; Pass 1 идёт параллельно видео-экспорту и не простаивает GPU.
- [ ] Probe, автодетект и экспорт работают без `ffmpeg`/`ffprobe` CLI; пробы асинхронны и кэшируются, режим `--internal-*` не создаёт логи/recovery и не инициализирует `cpal`/UI; краш драйвера при пробе возвращает причину и не роняет редактор; `kerframe-render::export` тестируется без `kerframe-cli`.
- [ ] Видео+аудио сводятся в один контейнер через `MediaEncoder`; `NV12`/`P010LE`/`yuv420p`/`yuv420p10le`, capabilities, `range`/аудиокодек и readback в пул `AVFrame` без `Vec<u8>` с кольцом `K = 3` работают; NVENC получает качественные defaults (`spatial-aq`, `temporal-aq`, `rc-lookahead`, `multipass`, `bf`), CPU-экспорт предпочитает `libsvtav1`; VFR-тесты без дрейфа проходят.

---

## Фаза 3: Быстрый GUI-редактор (`iced`)

### Задачи

- [ ] **3.1.** `kerframe-ui/src/theme/` (`ThemeTokens`, `Shadcn Zinc`, `iced_adapter`), `style/`, шрифты `Geist`/`Geist Mono` + fallback, `settings.json` (`lock_viewport_neutral`, тема); `CAMetalLayer.colorspace = sRGB` через `iced::window::run_with_handle` до первого кадра на macOS (`DESIGN_SYSTEM.md` 1, 3, `ARCHITECTURE.md` 5.4).
- [ ] **3.2.** Плеер на `iced_wgpu` custom shader (zero-copy), переключатель превью `Full | 1/2 | 1/4 | 1/8`, прокси/уменьшенный кадр при отсутствии zero-copy; `PreviewRenderer`-воркер вне UI-потока владеет `Compositor`/`LayerFrameCache`/`StagingUploadPool`, выполняет `OwnedAvFrame → StagingUploadPool`, композитинг и GPU-submit, публикует `Arc<PreviewFrame>` после `queue.submit()` из кольца 2–3 выходных текстур, а `Primitive::prepare()` только ставит latest-wins `PreviewRequest`, кэширует bind group по `root_node_hash` из `PreviewFrame` и рисует её без CPU-копирования/`device.poll(Wait)`; один `FrameKey` не перезаливается повторно (например, 30 FPS на 120 Гц), `LayerFrameCache` не сбрасывается при движении мыши/UI-действиях (`DESIGN_SYSTEM.md` 2.2, `MEDIA_AND_RENDER.md` 2.1).
- [ ] **3.3.** Двухслойный `Canvas` таймлайна (`DESIGN_SYSTEM.md` 2.2): статичный кэш-слой (клипы/волны/линейка) + лёгкий оверлей playhead; `playhead_us` и VU-метры читаются атомарно без пересборки дерева `App::update` на 60–120 Гц; зум, скраббинг, drag-and-drop, Razor/Split, waveform, snapping, темы.
- [ ] **3.4.** Эргономика таймлайна (`CORE_SCHEMA.md` 3.4–3.5, 3.8, 4.2): мультивыделение (marquee/box select, `Shift`/`Ctrl`-клик) с групповыми операциями одной транзакцией; Copy/Paste Attributes; угловые ручки фейдов (`video_fade_*`/`AudioParams.fade_*` без изменения `opacity`-кейфреймов); Track Lock/Hide; ресайз высоты дорожек как UI-состояние сессии; Ripple Delete Gap; transient preview/коалесценция на `MouseUp`.
- [ ] **3.5.** Ripple Edit/Ripple Delete, Linked A/V, J/L-cut; команды и связи в модели (`CORE_SCHEMA.md` 3.8, 4.1).
- [ ] **3.6.** Маркеры таймлайна (время/имя/цвет, линейка, переход) и J/K/L shuttle `2×/4×/8×`; маркеры доступны MCP.
- [ ] **3.7.** On-canvas gizmos (перемещение/масштаб/поворот/кроп мышью) и режим посадки `Contain | Cover` («Заполнить кадр») (`ARCHITECTURE.md` 5.3, `CORE_SCHEMA.md` 2.3).
- [ ] **3.8.** Авто-раскладка многодорожечных OBS-записей (MKV/MP4 с 3–4 аудиопотоками) на связанные аудиодорожки через `AudioParams.stream_index` одной транзакцией (`CORE_SCHEMA.md` 3.8).
- [ ] **3.9.** Async Decode Scheduler и единый `MediaScheduler`: приоритеты `ScrubCurrent > PlaybackPrefetch > FilmstripThumbnails > BackgroundProxyAndPeaks > IdleRenderCache`, параллельный декод по активным видимым клипам, Cut Lookahead (0.5–1.5 с / 4–8 кадров), latest-wins скраббинг (`AVDISCARD_NONKEY` при быстром драге) с обязательным `avcodec_flush_buffers()` и seek к предыдущему ключевому кадру перед точным декодом, per-asset `PacketRing` на 2–4 с сжатых `AVPacket` (аудио-буфер существует с 2.1; здесь расширяется на видео-GOP), HW→CPU spillover при ошибке/лимите HW-сессий (> 3–4 на 4K), запросы `(clip_id, target_pts_us, offset_idx)` с `FrameSet`, лимиты потоков декодера (`thread_count = 1` HW, `2–4` CPU) (`MEDIA_AND_RENDER.md` 1.1).
- [ ] **3.10.** Инспектор (drag-to-scrub, аудио-блок с живым LUFS-метром/Master Gain/True Peak Limiter, channel mode, stretch mode, ducking; в перспективе Color Grade/LUT, tone mapping, GPU-скопы, Speed Ramp), горячие клавиши, раскладки `Premiere/Resolve` и `Vegas` в `settings.json`, Command Palette, панель экспорта (пресеты, In/Out, аудиокодек, `encoder_options`, LUFS, диагностический bundle), HUD-телеметрия (`DESIGN_SYSTEM.md` 2, 4).
- [ ] **3.11.** Связь GUI с экспортом: handle `StartExport(ExportConfig)`/`CancelExport` и канал `ExportStatus`; UI использует `ExportService` и адаптер `AudioSampleSource` над `kerframe-audio`; пресеты/калькулятор размера подключены к окну экспорта (`ARCHITECTURE.md` 4.4, `DESIGN_SYSTEM.md` 4).
- [ ] **3.12.** Auto-save и crash recovery: атомарный дамп `.kerframe.json`/журнала транзакций, восстановление с выбором `Recover`/`Discard`, повреждённый recovery-файл не ломает запуск (`DESIGN_SYSTEM.md` 4, `CORE_SCHEMA.md` 5).

### DoD

- [ ] Полный сценарий в GUI: импорт (включая многодорожечный OBS), мультивыделение, Copy/Paste Attributes, угловые фейды, Track Lock/Hide/высота, Ripple Delete Gap, ripple/linked/J-L-cut, on-canvas gizmos, Fill/Cover, маркеры, J/K/L, живой LUFS-метр, экспорт через `ExportService` с In/Out/пресетами/аудиокодеком/`encoder_options`.
- [ ] Скраббинг и склейки 4K H.265/AV1 проходят без ошибок декода благодаря Async Decode Scheduler/Cut Lookahead/latest-wins с корректным flush/seek после `AVDISCARD_NONKEY`; двухслойный `Canvas` и производный атомарный playhead не пересобирают UI на каждый кадр; `PreviewRenderer` выполняет staging/композитинг вне UI-потока, `Primitive::prepare()` не делает CPU-копий/`device.poll(Wait)`, `FrameKey` и текстура превью не перезаливаются; на macOS окно получает sRGB `CAMetalLayer`.
- [ ] `lock_viewport_neutral` соблюдается, смена темы сбрасывает кэш `Canvas`, `TrackHeight` не попадает в `Undo/Redo`, auto-save восстанавливает проект.
- [ ] Пресеты раскладок переключаются; визуальных хардкодов вне `ThemeTokens` нет.

---

## Фаза 4: Монтаж Pro и оптимизация трафика VRAM

### Задачи

- [ ] **4.1.** Трафик VRAM (`MEDIA_AND_RENDER.md` 1.1, 2.1–2.3): кэш исходных плоскостей `NV12`/`P010` в VRAM в рамках глобального `VramBudget` (целевая доля 15–20% доступной VRAM), direct YUV sampling в `layer.wgsl` без `Input Convert Pass` для слоёв без сильного downscale, `StagingUploadPool` для RAM-пути (`copy_buffer_to_texture` с выравниванием 256 байт вместо `queue.write_texture`), golden-frame и 4K-бенчмарки.
- [ ] **4.2.** Базовый single-pass fast path: для одного непрозрачного слоя при `rotation_deg == 0`, совпадении разрешения исходника с холстом, `fade_factor == 1.0`, без альфы/HDR tone mapping, трансформа/кропа/масок/пространственных эффектов — `YUV input → YUV output` (passthrough/color-space/dither) одним compute-шейдером в обход `work_texture`; автоматическая проверка применимости, fallback на стандартный пайплайн, golden-frame эквивалентность и диагностика (`MEDIA_AND_RENDER.md` 2.1–2.2).
- [ ] **4.3.** Редактор кейфреймов (кривые easing) для трансформаций, громкости и параметров эффектов/аудио-цепочки (`CORE_SCHEMA.md` 3.6).
- [ ] **4.4.** WESL-компоновка и Post-FX: общие модули, парсер `.cube` и GPU-шейдер для `ColorGrade.lut_asset_id` (тип ассета и поле — уже в 1.5.7), Pre-Transform FX (`Chroma Key`, `Color Grade + 3D LUT` с Exposure/White Balance (`temperature`/`tint`) в linear light и Contrast/LGG/Saturation/3D LUT в working-gamma по фиксированному порядку `linear → working-gamma → apply → linear`) и Post-Transform Spatial FX (`Dual Kawase Blur`, `Drop Shadow`) с AABB padding, клампингом `effective_aabb` к `canvas_rect.expand(fx_margin)`/`max_texture_dimension_2d`, масками слоя и эффекта; скругления/рамки; ветка single-pass `YUV → Color Grade/LUT → YUV` на WESL (`MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.5.** HDR→SDR tone mapping (Reinhard/BT.2390/ACES с экспозицией/white point), полная матрица `BT.2020` с линейным gamut-маппингом `BT.2020 → BT.709`, безопасная sRGB OETF без `NaN`, корректные выходные метаданные, golden-frame тесты PQ/HLG (`MEDIA_AND_RENDER.md` 2.2, `ARCHITECTURE.md` 5.4).
- [ ] **4.6.** GPU-скопы `RGB Histogram`/`Waveform` (compute по `work_texture`, живой оверлей) (`MEDIA_AND_RENDER.md` 2.2, `DESIGN_SYSTEM.md` 2.1).
- [ ] **4.7.** Маски `Rect`/`Ellipse` с `Feather`/`Invert`, комбинирование с blur/color/chroma-key, оверлей в плеере (`CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.8.** Переходы `Cross-dissolve`/`Dip to Black`/`Slide/Wipe`, ключуемые по `(left_clip_id, right_clip_id)`, с `alignment: Center | StartAtCut | EndAtCut`, валидацией хэндлов, инвариантом `overlap_before_start + overlap_after_end <= clip.duration`, расширением окна выборки обоих клипов в рендере, каскадом `ProjectEngine` при `RemoveClip`/`MoveClip`/`TrimClip`/`SplitClip` и синхронным аудио-кроссфейдом (`CORE_SCHEMA.md` 3.8).
- [ ] **4.9.** Adjustment Layers и Compound Clips с обычными командами/Undo; вложенные графы раскрываются в узлы `RenderDag` (4.14) и компилируются в `Vec<RenderPassOp>` (`CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.10.** Speed Ramp на `SpeedCurve` (`Clip.speed_curve`, кусочно-линейная скорость, положительная скорость, строго возрастающие узлы, квадратичный интеграл и замкнутая обратная функция через `sqrt`, `O(log K)`, без `dt * speed(t)`, вставка узла при `SplitClip`), Reverse, Freeze Frame и pitch-preserved time stretch (`PitchPreserved` через `signalsmith-stretch`/WSOLA, синхронность с видео, детерминизм) (`MEDIA_AND_RENDER.md` 3, `CORE_SCHEMA.md` 3.8).
- [ ] **4.11.** Импорт `.srt`/`.ass`/JSON в обычные текстовые клипы и стилизованный рендер субтитров/текста: `cosmic-text` + `tiny-skia` растеризуют только tight bounding box (текст + обводка/тень + 2–4 px padding), позиционирование выполняет `LayerUniforms`, заливка в `wgpu::Texture` асинхронная и не ждёт `PreviewRenderer`; полнокадровые 4K-плашки не создаются (`CORE_SCHEMA.md` 3.5, `MEDIA_AND_RENDER.md` 2.2).
- [ ] **4.12.** Фоновые All-Intra прокси и Fast Lossless remux через `rsmpeg` (без `ffmpeg` CLI) с прогрессом/отменой, привязкой к `AssetId`/fingerprint и сохранением VFR-тайминга; remux только при границах `range` по I-кадрам всех видеопотоков, без Smart Cut, с аудио-перекодированием при LUFS-нормализации или audio FX (`MEDIA_AND_RENDER.md` 1.4).
- [ ] **4.13.** Встроенные темы, загрузка пользовательских JSON-тем, переключение без перезапуска, `lock_viewport_neutral` (`DESIGN_SYSTEM.md` 3).
- [ ] **4.14.** Двухфазный `RenderDag` (`MEDIA_AND_RENDER.md` 2.2): типизированные узлы `SourceFrame`/`PreFx`/`LayerComposite`/`SpatialFx`/`Transition`/`Adjustment` с `content_hash = BLAKE3(node_kind ‖ evaluated_params ‖ child_hashes ‖ frame_key)` и `NodeHash = BLAKE3(content_hash ‖ render_key)`, где `render_key = (target_width, target_height, target_color_space, quality_tier)`, `quality_tier ∈ { Preview, HighQuality }`; `cache_resolve` кэшированных поддеревьев с точным совпадением `render_key` для экспорта и компиляция в `Vec<RenderPassOp>` с интервалами жизни; bucket-квантование `Transient Texture Pool` (64/128 px) с `active_extent`/`scissor_rect`; дисковый `wgpu::PipelineCache` с инвалидацией по версии Kerframe/драйвера и фоновая компиляция fused-шейдеров с fallback на базовые проходы; ключ кэша превью — `root_node_hash`.
- [ ] **4.15.** Transform Motion Blur (`CORE_SCHEMA.md` 3.8, `MEDIA_AND_RENDER.md` 2.2): `Transform.motion_blur: Option<MotionBlur>` с `shutter_angle_deg` в `(0.0; 360.0]`, `samples = clamp(ceil(shutter_angle_deg / 22.5), 2, 16)`, интерполяция только `position`/`scale`/`rotation` в субкадровые моменты, все субкадровые значения входят в `evaluated_params` `LayerComposite`, накопление `Rgba16Float` с равными весами, один декод исходника, одинаковый результат в превью/`render_frame`/экспорте и no-op для статического трансформа.
- [ ] **4.16.** Фильтрация скейла по `quality_tier` (`MEDIA_AND_RENDER.md` 2.2): `Preview` — mip-цепочка + trilinear/aniso; `HighQuality` (экспорт и `render_frame`) — 2-pass separable Lanczos3 (6 tap, `a=3`) для downscale при `scale_ratio >= 2`, 1-pass Lanczos при меньшем downscale и Catmull-Rom (4 tap) для upscale; golden-frame тесты фиксируют разницу только в ресемплинге.

### DoD

- [ ] Проект с эффектами, масками, переходами, adjustment/compound, speed ramp/reverse/freeze, pitch-preserved stretch, Blender-вставками и субтитрами собирается и редактируется через All-Intra прокси.
- [ ] HDR PQ/HLG тонмапится без пересвета; LUT/цветокор и GPU-скопы детерминированы; VFR/PTS-регрессии зелёные.
- [ ] Direct YUV sampling и single-pass дают измеримое снижение трафика VRAM на 4K без изменения результата; глобальный `VramBudget` работает на картах 4–16 ГБ; `kerframe bench` фиксирует p50/p95/p99.
- [ ] Темы переключаются без перезапуска, битые темы не роняют приложение; golden-frame тесты покрывают новые проходы/форматы/эквивалентность.
- [ ] `RenderDag` компилируется в `RenderPassOp` с детерминированным `NodeHash`, включающим `render_key = (target_width, target_height, target_color_space, quality_tier)`; кэш поддеревьев не меняет кадр; буферы пула переиспользуются при анимированном AABB; `PipelineCache` сокращает холодный старт после перезапуска, а фоновая компиляция не блокирует UI.
- [ ] Tight-bbox текст/субтитры не создают полнокадровых 4K-текстур; Transform Motion Blur детерминирован и не декодирует исходник повторно; Preview использует mip+aniso, Export/HighQuality — Lanczos3/Catmull-Rom; golden-frame тесты подтверждают эквивалентность режимов.

---

## Фаза 5: Live MCP

### Задачи

- [ ] **5.1.** Поднять `rmcp`-мост из `kerframe-cli` в фоне GUI-процесса: `McpHost`, каналы управляющего контура, порт `:9420` в HUD, без зависимости `kerframe-ui → kerframe-mcp` (`MCP_SPEC.md` 1).
- [ ] **5.2.** Реализовать инструменты `MCP_SPEC.md` 2 через `McpHost` → `ProjectEngine::apply(Transaction)`/`Compositor`/`ExportService`; `apply_edits` принимает `expected_revision: Option<u64>` и возвращает `RevisionMismatch { expected, actual }` без изменения проекта; `get_audio_peaks` ограничивает ответ `start_us`/`end_us`/`max_points` (1000 по умолчанию, 10 000 максимум) из mipmap-уровня; `render_frame` обслуживается per-frame yield при активном экспорте.
- [ ] **5.3.** Визуальная индикация правок агента: `agent_highlight`, метки `[UI]`/`[MCP]`, статус MCP в HUD (`DESIGN_SYSTEM.md` 1).
- [ ] **5.4.** Расширить MCP-схему под все типизированные команды/свойства `CORE_SCHEMA.md` (маркеры, ripple/связи, `RippleDeleteGap`, Copy/Paste Attributes, переходы, маски, speed ramp/reverse/freeze, pitch-preserved stretch, аудио-цепочка/ducking, adjustment/compound, `range` In/Out) без строковых путей.
- [ ] **5.5.** Приёмочный сценарий `MCP_SPEC.md` 4: импорт → peaks → ripple/маркеры/субтитры/эффекты/звук → `render_frame` → ручная правка → `Ctrl+Z` → экспорт с In/Out.

### DoD

- [ ] Внешний MCP-клиент (Claude Code / Cursor) управляет открытым редактором без рассинхрона UI.
- [ ] Любое действие агента откатывается одним `Ctrl+Z`; невалидная транзакция не меняет проект; `render_frame` совпадает с превью/экспортом.
- [ ] Все инструменты возвращают структурированные ошибки и не блокируют UI/audio; `kerframe-mcp` зависит только от `kerframe-core` (+ `McpHost`).

---

## Фаза 6: Zero-Copy, Render Cache и headless MCP (v1.0)

### Задачи

- [ ] **6.1.** Headless-режим `kerframe-cli` для MCP без GUI: собственный управляющий контур `ProjectEngine` + `McpHost`, те же инструменты/`Transaction` (`MCP_SPEC.md` 1).
- [ ] **6.2.** Token overrides из `settings.json` и hot-reload пользовательских тем (`notify`) (`DESIGN_SYSTEM.md` 3).
- [ ] **6.3.** Zero-copy вход (`MEDIA_AND_RENDER.md` 2.3): `FramePayload::Gpu(ExternalSurface)` через `wgpu::hal` interop; `ExternalSurface` удерживает `AVFrame`/`AVBufferRef` и нативный fence/semaphore/shared event до `queue.on_submitted_work_done` только в окне активного префетча ≤ 4–6 кадров при `extra_hw_frames`; внутренности `GpuContext::new_offscreen()` заменяются на `wgpu::hal`-инициализацию (`create_device_from_hal`, внешняя память/DX12 heap flags) в одном месте. Нативные пути: macOS `VideoToolbox → CVPixelBuffer → IOSurface → MTLTexture` (на любом `MTLDevice`); Windows `D3D12VA → DX12`; Linux `Vulkan Video → Vulkan` (NVIDIA) → `CUDA` → `VAAPI` (AMD/Intel). Превью и экспорт используют разные `Device`; zero-copy превью на Vulkan/DX12 требует кастомной инициализации/хука `iced_wgpu`, иначе RAM-fallback с причиной в логе. Для 1080p @ 50% RAM-upload дешевле 0.1 ms; без патча/форка `iced_wgpu` Full 4K60 multi-cam идёт через All-Intra прокси (`ARCHITECTURE.md` 5.1/5.8, `MEDIA_AND_RENDER.md` 1.1/2.3).
- [ ] **6.4.** Zero-copy выход: `MediaEncoder` принимает `NV12`/`P010` из `AVHWFramesContext` напрямую в `NVENC`/`VideoToolbox`/`AMF`/`QSV`/`VAAPI` через нативные поверхности/`CVPixelBuffer` без readback/pipe; `Rgba16Float` в zero-copy путь не передаётся. Vulkan-энкодинг — `h264_vulkan`/`hevc_vulkan`; NVENC — CUDA (Linux/Windows) или D3D11 (Windows) interop. На Windows мост фиксирован: `ID3D12Device::CreateSharedHandle` на текстуру `NV12`/`P010` и `ID3D12Fence` → D3D11 `OpenSharedResource1`/`OpenSharedFence` или CUDA `cuImportExternalMemory`/`cuImportExternalSemaphore`, синхронизация по shared fence, 0 байт PCIe; при недоступности — pinned staging с причиной в логе. RAM-путь остаётся эталоном (`MEDIA_AND_RENDER.md` 2.3).
- [ ] **6.5.** VRAM prefetch ring-buffer (8–16 кадров в собственных текстурах), slab-пул поверхностей (0 аллокаций в hot path) и GOP-кэш 2–4 с через GPU→GPU `copy_texture_to_texture` с немедленным возвратом `AVFrame` в `AVHWFramesContext`; живые `AVFrame` только в окне ≤ 4–6 кадров и `extra_hw_frames`; раздельные пулы превью/экспорта на разных `Device`, глобальный `VramBudget` и сжатие/пауза превью-префетча на время экспорта (`MEDIA_AND_RENDER.md` 2.3).
- [ ] **6.6.** WESL shader fusion встраивается в компилятор `RenderDag`: объединение попиксельных эффектов (Grade+LUT+Chroma Key+маски и т.п.) в один WGSL-проход; отдельные проходы для Kawase/тени (`MEDIA_AND_RENDER.md` 2.2).
- [ ] **6.7.** Единая иерархия кэшей L1/L2/L3 (`MEDIA_AND_RENDER.md` 5): L1 VRAM 15–20% (кламп `512 MiB..2 GiB`, LRU; исходные плоскости, prefetch ring, GOP-кэш, `CachedTexture`), L2 RAM 15–20% (кламп `512 MiB..8 GiB`; `FrameCache`, `PacketRing`, асинхронные LZ4-композиты, страницы conform/`.peaks`), L3 NVMe LRU `20–50 GiB`; L3 Render Cache — сегменты 1–2 с/GOP в HW All-Intra 10-bit HEVC / ProRes 422 LT / DNxHR (lossless `LZ4-Rgba16Float`/`Rgba16Unorm` или ProRes 4444 для локальных узлов с альфой), `segment_id = BLAKE3(frame_hashes)`, манифест с `render_key`, атомарная запись; фоновый idle-прогрев после 2–3 с без ввода с приоритетом `IdleRenderCache` на полном разрешении; `CachedTexture(hash)`/отсечение поддерева, Render-in-Place и Smart Rendering; `ExportConfig.use_render_cache` переиспользует L3 на экспорте, `ExportStatus.render_cache_hit_rate` пишется в журнал и HUD.
- [ ] **6.8.** CI/CD: расширить workflow мини-шага 1.5.2 до релизных сборок/бандлов Windows/Linux/macOS, сохранить прогон `kerframe-render` на DX12/Vulkan/Metal (включая единый storage-буфер output-пасса и atomic fallback); актуализировать `README.md`, документацию тем, добавить `THIRD_PARTY_LICENSES` (SIL OFL 1.1 для шрифтов, LGPL FFmpeg и уведомления).

### DoD (v1.0)

- [ ] Headless MCP работает без GUI на тех же контрактах, что Live MCP; token overrides/hot-reload соблюдают `lock_viewport_neutral`, битые пользовательские файлы не роняют процесс.
- [ ] На поддерживаемых GPU активен zero-copy по нативным API (`VideoToolbox→IOSurface→Metal`, `D3D12VA→DX12`, `Vulkan Video→Vulkan`), поверхности удерживаются до `on_submitted_work_done`, RAM-fallback корректен и покрыт тестами; prefetch/GOP, shader fusion и Render Cache дают измеримый прирост на 4K/бенчмарках в рамках `VramBudget`. На Windows zero-copy выход идёт через DX12 shared NT handle и fence в D3D11/CUDA interop без readback (0 байт PCIe), fallback — pinned staging.
- [ ] L1/L2/L3 соблюдают бюджеты и ключи `render_key`; фоновый idle-прогрев не конкурирует с playback/scrub/экспортом; `ExportConfig.use_render_cache = false` полностью отключает чтение/запись L3, `true` даёт измеримый `render_cache_hit_rate` на прогретом проекте; Audio Conform переиспользуется между превью и экспортом.
- [ ] CI/CD собирает и тестирует все платформы (включая software-адаптеры DX12/Vulkan и Metal); релизный бандл — MIT + LGPL FFmpeg (shared, без `libx264`/`libx265`) с `THIRD_PARTY_LICENSES`; все гейты и golden-frame тесты зелёные.

---

## Post-1.0 (Backlog)

- [ ] **6.9.** Parallel Segment Export (post-1.0, `MEDIA_AND_RENDER.md` 2.1): при двух независимых HW-энкодерах (RTX 4080+/4090/50xx, Apple M2/M3/M4 Max/Ultra) диапазон делится по closed-GOP/keyframe, сегменты кодируются параллельно с идентичными codec params и склеиваются muxer-ом без перекодирования после проверки `extradata`/SPS/PPS; аудио кодируется один раз.

---

## Связанные документы

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — границы, DAG, потоки, контракты.
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md) — модель, команды, DTO.
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) — медиа, шейдеры, экспорт, аудио, диагностика.
- [`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) — UI, темы, HUD, окно экспорта.
- [`MCP_SPEC.md`](MCP_SPEC.md) — MCP-инструменты и сценарий приёмки.
