# Kerframe — Design System, UI and HUD (`kerframe-design` and `kerframe-ui`)

Interface, themes, player, timeline, inspector, HUD, and export window. The **Zero Hardcoded UI Styles** invariant and `lock_viewport_neutral` apply to every widget and `Canvas`.

## 1. Visual Language

The visual language is minimalism and high information density: contrasting `1px` borders, no decorative shadows or gradients. Built-in themes include `Shadcn Zinc`, `Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`; the default theme is set in `settings.json`.

- **Default surfaces:** `bg_base #09090b`, `bg_panel #111113`, `bg_surface #18181b`, `bg_hover #27272a`, borders `border_subtle #27272a` / `border_strong #3f3f46`.
- **Accents:** `accent #fafafa` (text on it `#09090b`) for active buttons; `danger`/`playhead #ef4444` only for the playhead, destructive actions, and errors; clip colors are muted so they do not affect color perception in the player.
- **Geometry:** `radius_sm = 4px` (buttons, fields, clips), `radius_md = 6px` (modal windows, menus, Command Palette), dividers `panel_gap = 1.0px`.
- **Typography:** `Geist` / `Geist Mono`, embedded from `assets/fonts/` via `crates/kerframe-design/src/fonts.rs`; sizes `11px` (HUD, ruler), `12px` (inspector, lists), `13px` (buttons, headings). Timecode, coordinates, parameters, and HUD use `Geist Mono` with `tabular-nums`. The `vendor/iced_graphics` patch does not call `load_system_fonts()` at startup: the base UI renders immediately with the embedded fonts from `assets/fonts/` (they cover basic Cyrillic), while system fonts for emoji/CJK/rare Unicode fallback are loaded in a background thread after the first frame (`MEDIA_AND_RENDER.md` 2.1). For user text/titles, the contract is an explicit fallback font.
- **Icons.** [`kerframe_design::icons::Icon`](../crates/kerframe-design/src/icons.rs) uses the embedded [Lucide](../assets/fonts/Lucide-LICENSE) set from `lucide-static@1.97.0`. Widgets use `Icon::view`, Canvas layers use `Icon::draw`, and dropdowns use `Icon::pick_handle`. The size is specified in logical pixels taking `ui_scale` into account; color is inherited from the button or taken from `ThemeTokens`. The font is loaded via `fonts::EMBEDDED_FONTS` before the first frame. To add an icon, specify the code from `font/codepoints.json` and run the [build script](../scripts/lucide-font.py): `uv run --no-project --with fonttools scripts/lucide-font.py <path-to-unpacked-package>`.
- **Agent indication:** clips from the latest `EditSource::Agent` transaction get a `1px dashed` `nle.agent_highlight` outline until the next manual action; `Undo/Redo` history shows `[UI]`/`[MCP]` labels; the status bar shows live bridge status (`MCP :9420`).

## 2. Window Layout and UI Performance

### 2.1. Panels

- **Window grid:** `Top Toolbar` (with the project menu) + `Left Panel | Center Player | Right Inspector` + `Timeline` at the bottom + `Bottom Status Bar`. Draggable splitters with minimum sizes sit between panels; panel hide/show buttons are in the top-right corner of the toolbar. Panel widths/heights, collapsed state, active tabs, and `Explorer` favorites are saved in `~/.config/kerframe/ui_layout.json` (`%APPDATA%\kerframe\ui_layout.json` on Windows) — outside `.kerframe.json`, `ProjectEngine`, `Undo/Redo`, and `revision`; a corrupt/missing file yields the default layout with a `WARN`.
- **Top Toolbar / Project Bar (36–40px):** `New Project`, `Open`, `Open Recent` (project name and shortened path from `AppSettings.recent_projects`), `Save` (`Ctrl+S`), `Save As` (`Ctrl+Shift+S`), `Project Settings` (resolution, FPS, sample rate, color space — `SetCanvasSettings` transaction), aspect ratio switches (`16:9 | 9:16 | 1:1 | Custom`) and preview resolution (`Full | 1/2 | 1/4 | 1/8`), `Proxy` toggle, `Undo/Redo`, `Export`, `Settings` (`Ctrl+,`), Command Palette button, panel hide/show buttons, autosave indicator `Saved / Unsaved / Recovered`, and MCP status.
  - The `Welcome` screen (`New Project`, `Open`, `Open Recent`) is shown when `general.startup = Welcome` with no project argument; open/save errors are shown in the status bar/dialog.
  - When `Unsaved`, `New Project`/`Open`/`Open Recent`/window close show a `Save / Don't Save / Cancel` choice: `Cancel` or a save error aborts the action without losing the project, `Don't Save` continues, `Save` saves atomically and continues.
  - Open/save and still-frame export use native asynchronous `rfd` dialogs; the project is saved atomically (`.kerframe.json`), and `Open Recent` is persisted in `settings.json`.
- **Top menu (`File | Edit | View`) and `Open Recent`:** when the menu is closed, hover highlights an item, and click opens it; clicking again closes the menu. While a menu is open, hover switches `active_menu` and resets the submenu; closing happens by clicking outside the menu, selecting an item, or `Esc` (first closes the submenu, second closes the main menu). The global `CursorMoved` subscription is active only while a menu is open (0 events and 0 FPS at idle).
  - `Open Recent` shows a `›` arrow and opens a cascading submenu flush to the right; when there is insufficient width the submenu flips to the left and the safe triangle is mirrored. The submenu is `scrollable` up to 260 px, rows are 24 px, dynamic width is up to 320 px, and the empty state is `No recent projects`. The safe triangle keeps the submenu open as the cursor moves; leaving the row/submenu/triangle starts a 190 ms grace timer, and returning the cursor cancels closing.
- **OS import and Match First Clip:** dragging video/audio/images/`.cube`/`.srt`/`.ass` from the OS file manager (`iced::window::Event::FileDropped`) imports files through `kerframe-session` in one transaction: video goes to a free compatible `Video` track or a new one above (`V2`), each audio stream becomes a separate linked `Audio` clip on a free/new `Audio` track below (`A2`), `.cube` becomes `AssetKind::Lut`, subtitles use `ImportSubtitles`; import does not overwrite or place clips over existing ones. When adding the first video clip to an empty project with `general.match_first_clip = Ask`, a banner asks "Fit canvas to clip?"; `Always` applies `SetCanvasSettings` in the same transaction, while `Never`/closing leaves the canvas unchanged.
- **Left Panel (`Explorer | Media | Effects | History`):** the active tab is stored in `ui_layout.json`.
  - **`Explorer`:** asynchronous filesystem browser (background listing), navigation `↑ / ← / →`, breadcrumbs, `Favorites`, search with `×` clear, filter `All | Video | Audio | Images | LUTs`; `List | Grid | Table` modes (Table: `Name | Size | Type | Modified`; Grid: `2..=5` columns), dotfiles hidden with the `Show hidden` toggle, `Access denied` / `Folder is empty` states with `Go Back` / `Retry` actions; drag-and-drop triggers auto-import.
  - **`Media` (Project Media Pool):** `Bins` tree (`Project.bins`), search, `List | Grid | Table` modes, usage count, `Proxy`/`MissingMedia` badges; sizes/dates are read from a background cache, `std::fs::metadata` is not called from `App::view()`; batch `Relink Missing Media` via `RelinkAsset`; **Hover-Scrubbing** of I-frames via `AVDISCARD_NONKEY`/`.tpack` (`MEDIA_AND_RENDER.md` 5.5).
  - **Card hover preview and tooltip:** high-res preview is decoded separately from the filmstrip atlas: the Explorer tooltip uses fast `384×216` and settle `768×432` and shows file metadata including codec; the Source scrubber uses fast/exact `384×216` (no upscaling, 2× HiDPI). Decode errors are logged; a vector placeholder is drawn instead of an empty frame. Prefetch starts 60 ms after hovering an item; the LRU keeps 64 fast and 10 exact frames; the last valid frame stays on screen until replaced and is reset when the file changes. `ScrubPacer` sets a 30 ms throttle for fast I-frame and a 200/270 ms debounce for the exact frame. Tooltips do not open for folders and bins.
  - **Compact controls:** icon buttons for navigation, view modes, Source Monitor, and Grid density have `iced::widget::tooltip` styled with `ThemeTokens` with a 400 ms delay.
  - **`Effects`:** categories `Video FX`, `Audio FX`, `Transitions`, `Generators & Titles` (`Solid Color`, `Gradient`, `Text / Title`, `Adjustment Layer`), `LUTs`, `Favorites` (`AppSettings.appearance.effect_favorites`), `User Presets`, and search; drag-and-drop onto a clip/junction/audio track, double-click to apply to selected items, presets from `effect_presets/*.json` (`CORE_SCHEMA.md` 3.7.3). The effect catalog and editor are wired in together with the base effects (currently planned); `Bypass All FX` and the stack are in the player/inspector.
  - **`History`:** `Undo/Redo` step list with `[UI]`/`[MCP]` labels from `ProjectEngine::history_entries()` (`Applied`/`Current`/`Redoable`); click calls `jump_to_history(index)` (one revision and a `HistoryJumped` event).
- **Player (center):** `iced::widget::Shader` with a zero-copy texture from `kerframe-render`; the header has a `Source | Program` switch: `Source` shows the raw clip from Media Pool/Explorer, allows marking `I`/`O` and inserting/overwriting a fragment (`InsertClip`/`OverwriteClip`) in one transaction; `Program` shows the timeline composition.
  - **Overlay:** transform frame, crop handles, `Safe Zones: Off | Broadcast 16:9 | Shorts/Reels/TikTok 9:16`, on-canvas gizmos, `Contain | Cover`, `Bypass All FX` button (`bypass_all_fx` flag in `ViewportDisplayOptions`/`PreviewRequest`: disables effects and grade in preview only, does not modify the project, is not part of `PreviewOverride`, and does not block MCP). Mask handles are planned; `Safe Zones` is stored in `ViewportDisplayOptions` and does not affect export.
  - **Transport and Source:** `Play/Pause`, step ±1 frame, timecode, zoom `Fit | 50% | 100% | 200%`, `Loop`, J/K/L `2×/4×/8×`, `Export Still Frame` button (full-resolution PNG/JPEG via `kerframe_session::still_frame::export_still_frame`, async `rfd` dialog, render in `spawn_blocking`, toast with `Reveal`), and audio block (LUFS meter, Master Gain/True Peak Limiter). In `Source` mode: `SourceScrubber` strip `18 * ui_scale` high, timecode `MM:SS.mmm | MM:SS.mmm – MM:SS.mmm` in `GEIST_MONO`, and a button row; for audio, an Audio View is shown with icon, metadata, and waveform from `.peaks`. After `SeekRelease`, playback resumes only if it was running before the scrub; losing focus cancels the scrub. The backdrop is `lock_viewport_neutral` / `nle.viewport_bg`.
- **Vertical stereo meter:** Peak/VU L/R strip to the right of the timeline/player: updated via `RedrawRequested` + `try_meters()` with no `Message` per frame, clip indicator `> 0 dBFS` (`nle.meter_clip`), scale `nle.meter_green/yellow/red`, LUFS block (`Momentary / Short-term / Integrated`).
- **Inspector (right):** tabs `Video | Color | Audio | Effects | File Info` (active tab in `ui_layout.json`), drag-to-scrub fields with direct input and `tabular-nums`; edits are coalesced into one `Undo` step (`CORE_SCHEMA.md` 4.2–4.3). Target widgets for 3-way Color Wheels, 5-band EQ, `Generator`, and `Sharpen`/`Vignette`/`Mosaic` are wired in with the deferred effects (`CORE_SCHEMA.md` 3.8).
  - **Color fields (`ColorPicker`):** a `[hex] [swatch]` row with a reset button opens a GPU popover (`crates/kerframe-design/src/widgets/color_picker/`, `color_picker.wgsl`): 2D SV square, Hue/Alpha, `Original | Current`, hex input, `RGB | HSV`, presets. State is `(h, s, v, a)`; RGB fields without alpha (`ChromaKey.key_color`) fix `a = 1.0`. Dragging goes through `PreviewOverride` and commits one transaction on release; `Esc` reverts, pressing again closes; the wheel captures scroll (`±5°`/`±5%`, `Shift` — `±1`) and coalesces into `Undo`. At idle, no redraws are requested.
  - **`Video`:** transform, fit, crop, corner radius, border/shadow, opacity, blend, fades, masks, transitions, keyframe editor.
  - **`Color`:** `Lift / Gamma / Gain`, `Exposure`, `Contrast`, `Saturation`, `Temperature`/`Tint`, `ColorGrade.lut_asset_id` (`.cube`), parameter reset.
  - **`Audio`:** compressor, noise gate, peak limiter, channel mode (`Stereo | MonoMix | LeftOnly | RightOnly`), LUFS meter, Master Gain, True Peak Limiter, stretch mode (`Varispeed | PitchPreserved`), ducking, `Detach Audio`, and `Normalize Clip Peak` (sets `AudioParams.volume` from `.peaks`/`.conform` with a `-3 dBFS` peak and clamped to `[0.0; 16.0]`). The current EQ chain is 3-band; 5-band `AudioEffect::Eq` is planned.
  - **`Effects`:** `enabled`/Bypass checkbox, drag-reorder within a stage (`ReorderEffect`), parameter reset, `Save Effects Preset`, global `Bypass All FX`.
  - **`File Info`:** full `AssetMetadata` (codec, container, profile, `pixel_format`, color primaries/transfer/matrix/range, SAR, VFR/CFR, bitrate, audio streams, path, proxy/conform status); for text clips — type and parameters.
- **Timeline (bottom):** `Canvas` with zoom, scrubbing, snapping (clips, keyframes, markers), Razor/Split, GPU waveforms from `.peaks` and `ThumbnailAtlas` filmstrip via `iced_wgpu::shader::Primitive` (`MEDIA_AND_RENDER.md` 1.3, 5.5), markers, transitions, and ripple shifts. Clips outside `[viewport_start_us, viewport_end_us]` are culled via `partition_point`.
  - **Scrubbing:** during playback, pressing on the ruler pauses audio with a 5 ms fade-out, dragging updates the playhead/preview locally without `Locate`, and release starts a preroll start; a quick click cancels `scrub_debounce_ms` and renders the exact frame.
  - **Track Headers:** fixed column: type and number (`V1`, `V2`, `T1`, `A1`, `A2`), name (`TrackName`), `Lock`, `Hide`, `Mute`, `Solo`, fader (`TrackGain` via `LiveAudioOverride`), `fx` indicator, color marker (`TrackColor`), buttons `+ Video / + Audio / + Text Track`.
  - **Edge Trim:** hovering an edge changes the cursor; dragging moves the boundary via `TrimClip` with transient preview and snapping, `MouseUp` commits one transaction.
  - **Cut-edge warning:** when the 5 ms RMS sidecar (`MEDIA_AND_RENDER.md` 1.3) shows energy continuing across a proposed clip cut, a subtle warning marker appears on that edge. It is informational and never moves the cut; colors and geometry come from existing `ThemeTokens` (`ui.warning`/`text_muted` and current metrics), with no hardcoded style values.
  - **Work Area and Loop:** `I`/`O` set `Timeline.work_area`, `Alt+X` resets it; the range is drawn (`nle.work_area_fill`), its handles are draggable (one `SetWorkArea` transaction on `MouseUp`); `Loop` loops playback; the export window pre-fills `ExportConfig.range` from `work_area`, and `range = None` exports the entire timeline.
  - **Mouse and keyboard ergonomics:** `Ctrl+C/X/V` (clipboard is UI session state `Clipboard { clips, anchor_time_us, track_indices }`, not part of `Project`/`Undo/Redo`), `Alt+Drag`/`DuplicateClips`, `D` (`Clip.enabled`), `A` (Track Select Forward), volume line over an audio clip (`AudioVolume`, drag via `LiveAudioOverride` with an 8-ms `GainSmoother`, commit on `MouseUp`), badges `fx`/`link`/`speed`/`proxy`/`offline`. Clicking a linked clip selects the group; `Ctrl/Cmd`+click/drag/trim edits only one clip (J/L-cut). `Alt`+edge is ripple trim (`RippleTrimClip`/`RippleTrimClips`), `Alt+Ctrl/Cmd` is track-only (`TrackOnly`). Dragging over a clip shows hatching and on `MouseUp` performs `RemoveClip` + `OverwriteClip` in one transaction; dragging onto a new track shows a ghost zone and creates a track (`AddTrack` + `MoveClip`).
  - **Context menu (RMB):** on a clip (`Split`, `Delete`, `Ripple Delete`, `Enable/Disable`, `Unlink/Link`, `Detach Audio`, `Speed/Duration`, `Freeze Frame`, `Copy/Paste Attributes`, `Generate Proxy`, `Reveal`, `Normalize Clip Peak`), on empty space (`Ripple Delete Gap`), on a header (`Add/Rename/Delete Track`, `Lock/Hide`, `Mute/Solo`); mutations go through `ProjectEngine::apply` in one transaction. Menu width is determined by labels and shortcuts; a `16 px` gutter is reserved only for checkable items.
  - **Other features:** multi-selection, Copy/Paste Attributes, fade corner handles (`video_fade_*`/`AudioParams.fade_*` without modifying `opacity` keyframes), Track Lock/Hide and track height resize (UI state), Ripple Delete Gap, A/V linked highlighting, J/L-cut, ripple-edit/delete, J/K/L shuttle.
- **Multi-track recording import:** when dragging a recording with 3–4 audio streams, video goes to a `Video` track and each audio stream goes to a separate linked `Audio` track (`AudioParams.stream_index`, shared `link_group`) in one transaction; re-importing does not duplicate assets.
- **Command Palette** opens with `Ctrl+Shift+P` (`Cmd+Shift+P` on macOS) or the `>_` button; the shortcut is changed in `Settings → Keymaps`. Search matches title, category, and synonyms; matches are highlighted with `ui.match_highlight`; with an empty query, up to ten recent commands are shown. `↑/↓`/`Ctrl+P`/`Ctrl+N`, `PageUp/PageDown`, `Home/End` move the selection; `Enter`/click runs, `Ctrl+Enter` opens shortcut recording; an unavailable command shows the reason; `Esc`/clicking outside closes.
- **Keymaps:** `settings.json` stores `keymap_layout` (`PremiereResolve`: `C` — Razor, `V` — Select; `Vegas`: `S` — Split under cursor) and `keymap_overrides`; reassignment and search are in `Settings → Keymaps` with a conflict warning.

### 2.2. UI Performance (`iced 0.14`)

- **Responsibilities of `iced` and custom widgets:** the regular interface is built on standard `iced` widgets. Custom `Canvas`/`Widget` and `shader::Primitive` are used in hot surfaces: player with gizmos (1 `TextureView` + overlay), timeline (cache layer + GPU waveforms/filmstrip + playhead/work area overlay), keyframe curve editor/Speed Ramp, 3-way Color Wheels, and Telemetry Drawer graph. UI triangles are rendered without MSAA (`antialiasing = false`); curves, diagonals, wheels, and graphs are drawn via GPU `shader::Primitive` with SDF AA rather than `Canvas::Path`/lyon, without aliasing on 1× displays. Splitters, tabs, Hover-Scrubbing, and context menus are standard `iced` widgets/overlays; splitter drag is stored in session state and does not call `App::update` on every movement (`ui_layout.json` is updated on `MouseUp`).
- **Two-layer `Canvas` and GPU primitives:** `crates/kerframe-ui/shaders/` contains `peaks.wgsl`, `filmstrip.wgsl`, `player.wgsl`, `player_background.wgsl`, `player_overlay.wgsl`; shared widget shaders (`telemetry_sparkline.wgsl`, `toast_ring.wgsl`) are in `crates/kerframe-design/shaders/`. The static `Canvas` cache layer selects visible clips via `partition_point` over `[viewport_start_us, viewport_end_us]` and redraws when `revision`, zoom, scroll, or theme changes; the overlay draws the playhead. Waveforms and filmstrip are drawn via `iced_wgpu::shader::Primitive` on the UI device (instanced bars from the `i16` `.peaks` buffer, `ThumbnailAtlas` tiles 2048×2048 with 160×90 tiles); vertex buffers are cached by revision and are not rewritten on every frame.
- **Zero-message redraw:** `App::update` receives no `Tick`; playhead, timecode, VU meters, and player are separate `Canvas`/`Widget` instances that handle `RedrawRequested`, read the inline `Seqlock<ClockState>` (`Copy` snapshot, fields and formula in `MEDIA_AND_RENDER.md` 3), and call `request_redraw()` without a `Message`. `App::view()` is not rebuilt on display frames; inspector, media pool, toolbar, and text status bar update on events or a 2–4 Hz timer.
- **Local input state and `CursorMoved` coalescing:** hot widgets handle mouse movement locally: the last position is stored in widget state, `CursorMoved` sets `Status::Captured` and calls `request_redraw()` without a `Message` to `App`. Drag/snapping/`PreviewOverride` and hover are recomputed once per `RedrawRequested`, no more often than display frames; while a clip/slider/gizmo is being dragged, `App::update`/`view()` do not wake; commits are a single `Transaction` on `MouseUp`, and `Escape` discards `PreviewOverride` (`CORE_SCHEMA.md` 4.2).
- **Frame budget, `PresentMode::Fifo`, and idle:** the window uses `PresentMode::Fifo`; at idle without input, `request_redraw()` is not called (0 FPS). The frame budget is `1_000_000 / refresh_hz`; the budget line in the `Telemetry Drawer` is built from `refresh_hz`. With 30/60 FPS video, `PreviewRenderer` updates the frame less often than display frames, and `PlayerPrimitive` draws the ready texture on other frames; preview compositing is budget-limited (`Preview 1/2`, Dynamic Scrub Downscale), background tasks run with pacing, and export uses an isolated `GpuContext`.
- **Player:** the UI part is `iced::widget::Shader` with a zero-copy `wgpu::TextureView`; `PlayerPrimitive::prepare()` picks the frame with the nearest `pts_us <= playhead_us`, and in pause/scrubbing issues a latest-wins `PreviewRequest`; Dynamic Scrub Downscale lowers `preview_scale` during a series of seeks with `scrub_debounce_ms`. The player preserves the color of semi-transparent edges on light and dark backdrops (`MEDIA_AND_RENDER.md` 2.2); on macOS the window `CAMetalLayer` gets `colorspace = sRGB` via `iced::window::run` before the first frame (`ARCHITECTURE.md` 5.4). Text rasterizes in a background pool into a tight bounding box and is filled asynchronously.
- **Preview display vs `PreviewOverride`:** `ViewportDisplayOptions { bypass_all_fx, safe_zones, viewport_zoom, loop }` is UI session state; it does not modify `Project`, does not write `Undo`, does not affect export/`render_frame`, and is not considered `BusyInteractiveEdit`. `PreviewOverride` is a transient geometry/parameter edit during drag/gizmo; its activity blocks mutating agent tools (`MCP_SPEC.md` 1/3) until `MouseUp`/`Escape`. On `MouseUp` one transaction is committed; on `Escape` changes are discarded (`CORE_SCHEMA.md` 4.2).
- **`iced` boundaries:** the interface is single-window and single-monitor; complex interactivity is implemented in custom `Canvas`/GPU widgets on top of `RedrawRequested` and `shader::Primitive`, with standard `iced` widgets for everything else. Clean feed to a second monitor and detachable dock panels are on the roadmap.

## 3. Themes and Tokens

### `lock_viewport_neutral` Invariant

- The `"lock_viewport_neutral": true` setting lives only in `settings.json` (default `true`) and is not part of the theme schema; a same-named field in a theme file is ignored.
- When `true`, the player backdrop is forced to `#050505` even in light/saturated themes; when `false`, the active theme's `nle.viewport_bg` is used (including overrides).

### Built-in Theme (`ThemeTokens`, `assets/themes/shadcn-zinc.json`)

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

- **Schema (`RawTheme → ThemeTokens`):** the core schema is `schema_version`, `id`, `name`, `appearance` (`dark | light`) and 14 base `ui.*` colors; `ui.context_menu_bg` (defaults to `ui.bg_surface`), `ui.match_highlight` (`ui.accent`), `ui.palette_backdrop` (`ui.bg_base` with alpha `0x33`), `metrics`, and `nle` are optional. Missing `nle.*` values are derived from the `ui.*` palette and allowed `nle.*` colors (`nle.playhead ← ui.danger`, `nle.meter_clip ← nle.meter_red`, `nle.meter_green/yellow/red ← ui.success/warning/danger`, `nle.work_area_fill ← ui.accent` with alpha, `clip_*_bg` is a muted mix of `ui.bg_surface`); missing `metrics.*` get built-in theme defaults (`4.0 / 6.0 / 1.0 / 1.0`). JSON Schema — [`schemas/theme.v1.schema.json`](../schemas/theme.v1.schema.json).
- **Colors and alpha:** `HexColor` accepts `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`; alpha is stored in the token and passed to `iced::Color` without hardcoded transparency in widgets.
- **`ui_scale` is not part of the theme:** scale is set only in `settings.json` (`appearance.ui_scale`, `[0.5; 4.0]`) and injected into runtime `ThemeTokens.ui_scale`; `theme_overrides` does not accept `metrics.ui_scale`.
- **Built-in and user themes:** `Shadcn Zinc`, `Shadcn OLED`, `Catppuccin Mocha/Latte`, `Tokyo Night`, `Gruvbox Dark`; user themes — `~/.config/kerframe/themes/*.json` (Windows — `%APPDATA%\kerframe\themes\*.json`); an invalid file is rejected with a log entry and the active theme is preserved. `theme_overrides` overrides `ui.*`/`nle.*` and `metrics.*`; hot-reload (`notify`) is optional.
- **Validation:** `schema_version: 1`, non-empty `id`/`name`, valid hex colors and ranges (`radius_*` `[0; 32]`, `border_width` `[0.5; 8]`, `panel_gap` `[0; 32]`); errors return a typed load error.
- **Implementation:** `crates/kerframe-design/src/theme/{tokens,registry,iced_adapter}.rs` (`RawTheme → ThemeTokens → iced::Theme::custom`), `crates/kerframe-design/src/style/` — pure style functions (`button_*`, `panel_container`, `card_surface`, `modal_card`, `input_*`, `tooltip_box`, etc.) and the grid `CONTROL_HEIGHT = 24px`, `COMPACT_HEIGHT = 22px`, `MODAL_HEIGHT = 28px`.
- **Zero Hardcoded UI Styles:** hardcoded colors/radii/borders are forbidden in all widgets and `Canvas`; new elements (markers, linked outline, transitions, adjustment layer, audio FX/gain reduction, `work_area_fill`, volume line, meter segments, badges, safe zones, track colors) get optional tokens with defaults in all themes. On theme change/hot-reload, `Canvas`/waveform/ruler/graph caches are cleared; `lock_viewport_neutral` is honored.

### `settings.json`, `ui_layout.json`, Presets, and `ThemeTokens`

- **`settings.json`:** root schema is `AppSettings` (`CORE_SCHEMA.md` 3.7.2): `theme`, `lock_viewport_neutral`, `theme_overrides`, `keymap_layout`, `keymap_overrides`, `recent_projects`, `general`, `appearance`, `export_defaults`, `mcp`, `hardware`. Missing fields/sections are filled with defaults; an invalid file is replaced with defaults and logged. JSON aliases `MemoryLimit::MiB(512)` (`{"mib":512}`, `mi_b` also accepted) and `HwDecodeBackend::VideoToolbox` (`"videotoolbox"`, `video_toolbox`) are preserved. `hardware` is applied via `ResourceBroker` to new tasks; `gpu_adapter`/`zero_copy_policy` — to a new device; audio fields — via `ReconfigureAudio`/reopening `cpal::Stream`.
- **Typography and density (`appearance`):** UI/mono fonts, base size, `ui_scale` (`1.0`, `[0.5; 4.0]`, the sole source of UI scaling), and `effect_favorites`. Widgets receive `Font::with_name(...)`, mapped in `vendor/iced_graphics` to `Geist`/`Geist Mono`; system name resolution is cached, cold start loads only files of the active family; a background scan after the first frame populates the system fallback and picker index (`MEDIA_AND_RENDER.md` 2.1). `theme_overrides` sets only hex colors for `ui.*`/`nle.*` and `metrics.*` except `ui_scale`.
- **`ui_layout.json`:** `UiLayout { schema_version: 1, left_width_px, inspector_width_px, timeline_height_px, left_collapsed, inspector_collapsed, timeline_collapsed, active_left_tab, active_inspector_tab, grid_columns, explorer_favorites }`. Widths/heights are clamped to panel minimum sizes and the viewport (`clamp_layout_values`: center area ≥ 320 px, player ≥ `MIN_PLAYER_HEIGHT_PX = 180 px`); a corrupt file yields the default layout with a `WARN`. The file is not part of `.kerframe.json`, `Undo/Redo`, `revision`, or `Unsaved`.
- **Export templates:** `export_presets/*.json` — serialized `ExportConfig`; an invalid file is rejected with a log entry, the rest are preserved.
- **Effect presets:** `effect_presets/*.json` — `EffectPreset` (`CORE_SCHEMA.md` 3.7.3), saved from the inspector and shown in `Effects`/`list_effects`.

## 4. Telemetry HUD, Export, and Maintenance

### Status Bar

```text
GPU: <Adapter> (<Backend>, Zero-Copy) │ Preview: 1/2 (960×540) │ Dec 1.8 / Comp 1.2 / UI 0.4 │ VRAM: 380/1536 MB │ L2: 640 MB │ L3: 8.7 GB (Conform 1.1 / Proxy 2.1 / Thumbs 0.3) │ Audio: 48 kHz <Host> │ MCP :9420 │ Jobs: 2
```

- Values are updated from `TelemetryStore::snapshot()` (`TelemetrySnapshot`, `MEDIA_AND_RENDER.md` 4): adapter/backend, `ZeroCopy`/`RamStaging` path with `fallback_reason`, preview scale/size, stage timings, VRAM/UMA and `VramBudget`/HW-session limits under `ResourceBroker`, L2/L3 fill and hit-rate with quotas (Audio Conform / Proxies / Thumbnails), audio device and sample rate, MCP status, and background jobs. Numbers use `tabular-nums`.
- The `MCP :<port>` indicator shows address/transport (Unix Socket/Named Pipe or loopback TCP with a per-session Bearer token), port, and state; if the bridge is unavailable, the rest of telemetry keeps working.
- **Background work:** `Jobs: N` opens the `Background Jobs Popover`; with no jobs it shows `Jobs: 0`.
- **Update rate:** text counters in the status bar update via `App::Message` 2–4 times per second; `App::view()` and `cosmic-text` shaping are not run on every frame. Playhead, timecode, VU/LUFS, and stereo meter update in custom widgets via `RedrawRequested` and lock-free snapshots without a `Message`.
- **Notifications:** position is set by `appearance.toast_position` (`CORE_SCHEMA.md` 3.7.2); margins are 14 px horizontal, 46 px top, 36 px bottom, scaled with UI scale; `BottomRight` reserves the width of the VU meter. `Info/Success/Warning/Error` colors are `ui.accent/success/warning/danger`. Up to one action button (`Reveal`, `Copy`, `Relink`, `Undo`); identical messages are grouped with a counter; paths are shortened in the middle; `Esc` closes a persistent notification when input is idle. Around `×` on a `Timed` toast, a 20 px SDF ring (1.5 px stroke) is drawn, decreasing clockwise from 12 o'clock; hovering pauses the countdown, and at idle requests are 0 FPS. Opening a modal hides notifications until returning to the editor.

### Telemetry Drawer

- **Opening:** click on free area of the status bar or `Ctrl+Shift+T`; closes by the same action/`Escape`. Open state is UI session state; at idle with the drawer closed, `request_redraw()` is not called.
- **Frame-Time graph:** sparkline of the last 120 frames (`FrameTimingSample` from `TelemetryStore`) broken down into `Decode / Upload / Composite / Output / UI` with a budget line `1_000_000 / refresh_hz`; updates on `RedrawRequested`.
- **Active Path:** `HW Decode (VideoToolbox / D3D12VA / Vulkan Video / …) → Zero-Copy Surface` or `RAM Staging`, then `1-Layer Fast Path` / `Raster` → `Tier 1 / Tier 2 / Tier 3 Output`, `fallback_reason`, and active `zero_copy_policy`.
- **Counters:** `Dropped Frames`, `rtrb` fill/`Underruns`, `Output Latency ms`, `ResourceBroker` leases (`HW Decode`, `HW Encode`, `IO Budget`), `VramBudgetTelemetry` (`used_bytes`/`budget_bytes` occupancy and admission terms), `L1/L2/L3` hit-rate and fill, and transfer metrics from `TransferRange`: `hw_download_bytes`, `upload_bytes`, `gpu_copy_bytes`, `readback_bytes`, `slot_wait_us`, `map_us`, `encode_us`, plus per-range `backend`/`input_route`/`output_route`/`fallback_reason`. Unknown values (`None`/`null`) render as an unknown placeholder rather than `0`; byte counters are labeled as logical payload. The `Purge RAM/VRAM Cache` button calls `ResourceBroker::purge_caches(L1 | L2)` (active resources are freed after use).
- **Implementation:** `TelemetryStore` is lock-free (`Seqlock` over a `Copy` ring, atomics, and strings in `ArcSwap`); `TelemetrySnapshot` is assembled by `snapshot()` at 2–4 Hz. The graph is drawn only while the drawer is open; text numbers update at 2–4 Hz.

### Background Jobs Popover

- Opens from `Jobs: N`; shows `.peaks`, `Audio Conform`, `ThumbnailAtlas`/`.tpack`, All-Intra proxy generation, background GPU tasks, and export (click opens the export window). Each job shows name/asset, status, progress, error reason, and `Cancel` (for export — `ExportCommand::CancelExport`). A completed export row also shows its publication outcome (`Verified`, `Unverified` warning with reason, or `Invalid` with publication blocked and the existing destination preserved) and measured LUFS/True Peak when available (`ExportValidationOutcome`/`ExportLoudnessReport`, `CORE_SCHEMA.md` 3.7), using `ui.success`/`ui.warning`/`ui.danger` tokens.
- Progress arrives at 2–4 Hz; cancellation is cooperative via the queue owners' `CancellationToken`; a failed job remains in the list.

### Settings Window (`Settings`)

Modal window (`Ctrl+,`, the `Settings` button, Command Palette) with a sidebar of sections and search (`Ctrl+F`); `Esc` closes the shortcut list/recording/search/window. Values are stored in `AppSettings` (`CORE_SCHEMA.md` 3.7.2), saved atomically to `settings.json`, and invalid input is rejected inline. Changes apply immediately or to new tasks/device.

| Tab | What's inside | Application |
| :--- | :--- | :--- |
| **General** | `autosave_interval_s`, `autosave_depth`, `default_canvas`, `Match First Clip`, `ui_language`, `startup` | Immediately / next autosave |
| **Appearance** | theme, `toast_position`, `lock_viewport_neutral`, `ui_scale`, UI/Mono fonts, base size, thumbnails/badges, waveform style `Bipolar \| Rectified`, `effect_favorites` | Immediately (clears `Canvas` caches) |
| **Keymaps** | preset `PremiereResolve`/`Vegas`, search, `keymap_overrides`, conflicts | Immediately |
| **GPU & Render** | adapter card (Vendor/Device ID, backend, VRAM, `TEXTURE_FORMAT_16BIT_NORM`, Zero-Copy), `gpu_adapter`, `zero_copy_policy`, `PresentMode` (FIFO) as info, `scrub_*`, reset `PipelineCache` | New device/session; adapter/zero-copy change warns about window restart |
| **Decode & Encode** | `hw_decode`, `hw_decode_by_codec`, `hw_decode_sessions`, `cpu_decode_threads`, `cpu_export_threads`, `EncoderInfo` table, `Re-run Codec Probes` | Via `ResourceBroker`; probes — background self-spawn |
| **Cache & Storage** | `l1_vram_limit`, `l2_ram_limit`, `l3_total_limit`, `l3_quotas`, `l3_cache_dir`, fill and `Purge L1/L2`, `Clear Thumbnails/Conform/All L3` buttons | `ResourceBroker::purge_caches`; limits — new tasks/budget compression |
| **Proxies** | `auto_proxy_policy`, `proxy_codec`, `proxy_scale`, `proxy_dir` | New tasks |
| **Audio Hardware** | `audio_host`, `audio_device`, `audio_sample_rate`, `audio_buffer_frames`, test tone, `audio_default_micro_fade_us`, `audio_reconnect` | `ReconfigureAudio` without losing position; `false` — paused until manual apply |
| **Export Defaults** | `default_preset`, `output_dir`, `target_lufs`, `progressive_download`, `encoder_speed`, `export_presets/*.json` templates | Immediately for new tasks |
| **MCP & Agent** | `mcp.enabled`, transport, `loopback_port`, copy Bearer token and JSON snippet, recent command log | Bridge restart; token is not written to file |
| **Diagnostics** | startup banner, `Open Logs Folder`, `Export Diagnostic Bundle (.zip)`, launch `kerframe bench` (planned) | Immediately |

### Export Window

- **Pipeline diagram:** `Decode [Windows D3D12VA/D3D11VA, macOS VideoToolbox, Linux Vulkan Video] → Composite [isolated GpuContext: DX12/Metal/Vulkan] → Encode + Mux [<encoder>, rsmpeg]`; the output shows Tier 1/2/3 and logical transfer accounting/routes from `TransferRange` (`CORE_SCHEMA.md` 3.7), not physical bus traffic. Full paths — [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md) 2.1/2.3.
- **Progressive disclosure:** top strip — presets (`YouTube 1080p60`, `YouTube 4K60`, `Discord 10 MB`, `Master 10-bit`, `AV1 CPU 10-bit`, `Custom`, and user templates). Base form: container, codec, encoder (`AutoHw` or a specific HW/CPU with badge/reason from `EncoderInfo`), resolution/FPS, 8/10-bit depth with 10-bit 4:2:2 on compatible encoders, Rate Control (`CBR / VBR / CQP / CRF`), `range` In/Out (`Whole Timeline` resets to `None`), streams, `export_alpha`, audio codec/bitrate and LUFS, `Chapters from Markers`; `Smart Cut` and `Use Render Cache` fields belong to deferred extensions (`MEDIA_AND_RENDER.md` §7). `Estimated File Size` is computed from duration and bitrate and is not written to `ExportConfig`. `Advanced` spoiler: `profile`/`level`, `keyframe_interval`, `b_frames`, `lookahead_frames`, `aq_strength`, `encoder_speed`, `resample_quality`, `encoder_options`, and a JSON copy button.
- **Compatibility:** SDR presets default to 8-bit (`nv12` for HW, `yuv420p` for software), `Master 10-bit` is 10-bit. Incompatible fields (10-bit/CRF for `libopenh264`, `aq_strength` for `VideoToolbox`, `export_alpha` without `supports_alpha`, etc.) are disabled based on `EncoderInfo.capabilities` with the reason in a tooltip; `encoder_options` are applied last. The combination is validated before start (`CORE_SCHEMA.md` 3.7.1, `MEDIA_AND_RENDER.md` 1.2).
- **Render monitor:** FPS, speed, ETA, bottleneck (`Decode`/`Composite`/`Encode`/`AudioMix`), stages, `audio_pass`, `render_cache_hit_rate`, output Tier; Pass 1 measures LUFS in parallel with video, Pass 2 applies gain/limiter/codec and is muxed in (`MEDIA_AND_RENDER.md` 2.1). On completion the export card shows `validation` (`Verified`/`Unverified` warning with reason/`Invalid` with reason and blocked publication) and measured LUFS/True Peak with target deviations from `loudness_report`; unavailable measurements show the reported reason instead of zeros, with status colors from `ThemeTokens`.
- **Launch from GUI:** `ExportBridge` publishes a snapshot; `Export`/`Cancel` send `ExportCommand::StartExport(ExportConfig)`/`CancelExport` to `ExportService`, and `ExportStatus` arrives via an Iced subscription (`ARCHITECTURE.md` §4.4, `CORE_SCHEMA.md` §3.7).
- **Auto-save/recovery:** background writing of checkpoints + NDJSON journal and rolling backups; after a crash, a `Recover / Discard` modal appears (`Esc` does not discard data, `Recover` enables the `Unsaved` guard, `Discard`/`Discard All` delete sessions; after the last one, the editor opens the requested `.kerframe.json` or Welcome), without overwriting `.kerframe.json` unless `Save` is explicitly invoked.
- **Maintenance:** `Export Diagnostic Bundle` assembles a `.zip` (banner, last 2 logs, crash dump, `ExportConfig`, sanitized `.kerframe.json`); the CLI equivalent is `kerframe doctor` (`MEDIA_AND_RENDER.md` 4).

## 5. Related Documents

- [`ARCHITECTURE.md`](ARCHITECTURE.md)
- [`CORE_SCHEMA.md`](CORE_SCHEMA.md)
- [`MEDIA_AND_RENDER.md`](MEDIA_AND_RENDER.md)
- [`MCP_SPEC.md`](MCP_SPEC.md)
