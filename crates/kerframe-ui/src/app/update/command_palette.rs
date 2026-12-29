use crate::app::{Action, App, AspectPreset, Message, PREVIEW_SCALES, PanelKind, ViewMode};
use crate::modals::command_palette::{Command, Run};
use crate::modals::settings::{SettingsMessage as S, SettingsTab as Tab};
use crate::panes::browser;
use crate::panes::timeline::{TimelineTool, timeline_bound_us};
use crate::panes::viewport::overlay::SafeZoneMode;
use crate::protocol::ui_layout::{InspectorTab, LeftTab};
use Message as M;
use browser::Event as B;
use kerframe_core::frames::{CacheScope, L3Category};
use kerframe_core::settings::{KeymapLayout, WaveformStyle};
use kerframe_core::{EditCommand, FitMode, TrackKind};
use std::sync::Arc;

impl Command {
    fn new(label: impl Into<String>, action: impl Into<Run>) -> Self {
        let label = label.into();
        Self {
            id: label.clone(),
            label,
            action: action.into(),
            keywords: "",
            binding: None,
            reason: None,
        }
    }
    fn bind(mut self, id: &'static str) -> Self {
        self.binding = Some(id);
        self
    }
    fn aliases(mut self, words: &'static str) -> Self {
        self.keywords = words;
        self
    }
    fn needs(mut self, ok: bool, reason: &'static str) -> Self {
        if !ok {
            self.reason = Some(reason)
        }
        self
    }
    fn id(mut self, id: String) -> Self {
        self.id = id;
        self
    }
}
impl From<M> for Run {
    fn from(m: M) -> Self {
        Self::Dispatch(Box::new(m))
    }
}
use Command as C;
impl App {
    fn ripple_gap_target(
        tracks: &[Arc<kerframe_core::Track>],
        now: i64,
    ) -> Option<&kerframe_core::Track> {
        tracks
            .iter()
            .filter(|track| !track.locked)
            .find(|target| {
                let next_index = target.clips.partition_point(|c| c.timeline_start < now);
                let previous = next_index.checked_sub(1).and_then(|i| target.clips.get(i));
                if previous.is_some_and(|clip| clip.timeline_end() > now) {
                    return false;
                }
                let Some(next) = target.clips.get(next_index) else {
                    return false;
                };
                let gap_start = previous.map_or(0, |clip| clip.timeline_end().max(0));
                let gap_end = next.timeline_start;
                if now < gap_start || now >= gap_end || gap_end <= gap_start {
                    return false;
                }
                let gap = gap_end - gap_start;
                tracks.iter().filter(|track| !track.locked).all(|track| {
                    let mut previous_end = None;
                    track.clips.iter().all(|clip| {
                        let start = if clip.timeline_start >= gap_end {
                            clip.timeline_start - gap
                        } else {
                            clip.timeline_start
                        };
                        let valid = start >= 0 && previous_end.is_none_or(|end| start >= end);
                        previous_end = Some(start + clip.duration);
                        valid
                    })
                })
            })
            .map(Arc::as_ref)
    }
    pub(crate) fn palette_commands(&self) -> Vec<C> {
        let mut v = vec![
            C::new("settings: open settings", Run::Tab(Tab::General))
                .aliases("preferences configuration"),
            C::new("settings: open settings.json", M::Settings(S::OpenFile)).aliases("config file"),
            C::new("file: new project", M::NewProject),
            C::new("file: open project…", M::OpenProject),
            C::new("file: save project", M::RequestSave).bind("save"),
            C::new("file: save project as…", M::RequestSaveAs),
            C::new("file: export still frame…", M::Action(Action::ExportStill))
                .bind("export_still")
                .aliases("snapshot png"),
            C::new("file: open export dialog", M::Action(Action::Export))
                .bind("export")
                .aliases("render encode"),
            C::new("project: settings", M::OpenProjectSettings)
                .aliases("fps resolution canvas sample rate"),
            C::new("project: relink missing media", M::RelinkMissingMedia),
            C::new("project: create media bin", M::CreateBin),
        ];
        self.palette_edits(&mut v);
        self.palette_tracks(&mut v);
        self.palette_media(&mut v);
        self.palette_transport(&mut v);
        self.palette_views(&mut v);
        self.palette_settings(&mut v);
        for id in self.theme_registry.ids() {
            if let Some(t) = self.theme_registry.get(id) {
                v.push(
                    C::new(format!("theme: {}", t.name), M::SetTheme(id.into()))
                        .id(format!("theme/{id}")),
                );
            }
        }
        for entry in &self.settings.recent_projects {
            let path = &entry.path;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let dir = path
                .parent()
                .and_then(|d| d.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            v.push(
                C::new(
                    if dir.is_empty() {
                        format!("recent: {name}")
                    } else {
                        format!("recent: {name} · {dir}")
                    },
                    M::OpenRecent(path.clone()),
                )
                .id(format!("recent/{}", path.display())),
            );
        }
        v
    }
    fn palette_edits(&self, v: &mut Vec<C>) {
        let timeline = &self.snapshot.project().timeline;
        let now = self.transport.playhead_us();
        let selected = !self.selected_clips.is_empty();
        let vegas = self.settings.keymap_layout == KeymapLayout::Vegas;
        let clip = |label, act| C::new(label, M::Action(act)).needs(selected, "Select a clip");
        let clips = timeline.tracks.iter().flat_map(|t| &t.clips);
        let primary = self.primary_selected_clip();
        let can_split = primary
            .as_ref()
            .and_then(|id| self.snapshot.project().find_clip(id))
            .is_some_and(|(track, _, c)| {
                !track.locked && c.timeline_start < now && now < c.timeline_end()
            });
        let linked = clips
            .clone()
            .any(|c| self.selected_clips.contains(&c.id) && c.link_group.is_some());
        let mut split = C::new("edit: split at playhead", M::SplitSelected)
            .aliases("cut razor blade")
            .needs(can_split, "Select a clip under the playhead");
        let mut razor = C::new(
            "timeline: razor tool",
            M::SetTimelineTool(TimelineTool::Razor),
        )
        .aliases("cut blade");
        if vegas {
            split = split.bind("razor")
        } else {
            razor = razor.bind("razor")
        }
        v.extend([
            C::new("edit: undo", M::Undo)
                .bind("undo")
                .needs(self.can_undo(), "Nothing to undo"),
            C::new("edit: redo", M::Redo)
                .bind("redo")
                .needs(self.can_redo(), "Nothing to redo"),
            clip("edit: cut", Action::Cut).bind("cut"),
            clip("edit: copy", Action::Copy).bind("copy"),
            C::new("edit: paste at playhead", M::Action(Action::Paste))
                .bind("paste")
                .needs(!self.clipboard.clips.is_empty(), "Copy a clip first"),
            clip("edit: delete selected clips", Action::Delete).bind("delete"),
            clip("edit: ripple delete selected clips", Action::RippleDelete).bind("ripple_delete"),
            split,
            clip("edit: toggle clip enabled", Action::Toggle),
            clip("edit: copy clip attributes", Action::CopyAttributes),
            clip("edit: paste clip attributes", Action::PasteAttributes)
                .needs(self.attributes_clipboard.is_some(), "Copy attributes first"),
            C::new("edit: link selected clips", M::Action(Action::Link))
                .needs(self.selected_clips.len() > 1, "Select two or more clips"),
            clip("edit: unlink selected clips", Action::Unlink)
                .needs(linked, "Select linked clips"),
            C::new("edit: select all clips", Run::SelectAll)
                .needs(clips.clone().next().is_some(), "Timeline is empty"),
            C::new("edit: select clips forward", M::Action(Action::Forward)),
            C::new("edit: deselect all", M::Select(None)),
            razor,
            C::new(
                "timeline: select tool",
                M::SetTimelineTool(TimelineTool::Move),
            )
            .bind("move"),
            C::new("timeline: toggle snapping", M::ToggleSnap),
            C::new("timeline: toggle linked selection", M::ToggleLink),
            C::new("timeline: zoom in", M::TimelineZoomIn),
            C::new("timeline: zoom out", M::TimelineZoomOut),
            C::new("timeline: fit timeline", M::TimelineFit),
            C::new("track: add video track", M::AddTrack(TrackKind::Video)).bind("add_video_track"),
            C::new("track: add audio track", M::AddTrack(TrackKind::Audio)).bind("add_audio_track"),
            C::new("track: add text track", M::AddTrack(TrackKind::OverlayText))
                .bind("add_text_track"),
            C::new(
                "marker: add marker at playhead",
                M::Action(Action::AddMarker),
            )
            .bind("add_marker"),
            C::new("marker: next marker", M::Action(Action::NextMarker)).needs(
                timeline.markers.iter().any(|m| m.time_us > now),
                "No later marker",
            ),
            C::new("marker: previous marker", M::Action(Action::PreviousMarker)).needs(
                timeline.markers.iter().any(|m| m.time_us < now),
                "No earlier marker",
            ),
        ]);
        self.palette_context_edits(v);
    }
    fn palette_context_edits(&self, v: &mut Vec<C>) {
        let timeline = &self.snapshot.project().timeline;
        let now = self.transport.playhead_us();
        let edit = |label, cmd: Option<EditCommand>, reason| {
            C::new(
                label,
                cmd.as_ref().map_or(M::Select(None), |c| {
                    M::Edit(
                        self.snapshot.identity(),
                        self.snapshot.revision(),
                        Box::new(c.clone()),
                    )
                }),
            )
            .needs(cmd.is_some(), reason)
        };
        let marker = timeline.markers.iter().find(|m| m.time_us == now);
        v.push(edit(
            "marker: remove marker at playhead",
            marker.map(|m| EditCommand::RemoveMarker {
                marker_id: m.id.clone(),
            }),
            "No marker here",
        ));
        let gap = Self::ripple_gap_target(&timeline.tracks, now);
        v.push(edit(
            "edit: ripple delete gap at playhead",
            gap.map(|t| EditCommand::RippleDeleteGap {
                track_id: t.id.clone(),
                start_us: now,
                ripple_scope: kerframe_core::RippleScope::AllUnlockedTracks,
            }),
            "No gap here",
        ));
    }

    fn palette_transport(&self, v: &mut Vec<C>) {
        let p = self.snapshot.project();
        let area = p.timeline.work_area;
        let source = self
            .browser
            .placement(self.transport.playhead_us())
            .is_ok_and(|p| p.is_some());
        let active = self.browser.is_active();
        v.extend([
            C::new("playback: play / pause", M::TogglePlayback),
            C::new("playback: step forward one frame", M::StepFrame(1)),
            C::new("playback: step backward one frame", M::StepFrame(-1)),
            C::new("playback: jump to start", M::Seek(0)),
            C::new("playback: jump to end", M::Seek(timeline_bound_us(p))),
            C::new(
                "playback: jump to work area in",
                M::Seek(area.unwrap_or_default().0),
            )
            .needs(area.is_some(), "Set work area"),
            C::new(
                "playback: jump to work area out",
                M::Seek(area.unwrap_or_default().1),
            )
            .needs(area.is_some(), "Set work area"),
            C::new("playback: toggle loop", M::ToggleLoop),
            C::new("playback: shuttle reverse", M::ShuttleReverse),
            C::new("playback: shuttle pause", M::ShuttleStop),
            C::new("playback: shuttle forward", M::ShuttleForward),
            C::new("timeline: set work area in", M::Action(Action::In))
                .needs(!active, "Switch to program"),
            C::new("timeline: set work area out", M::Action(Action::Out))
                .needs(!active, "Switch to program"),
            C::new("timeline: clear work area", M::Action(Action::Clear))
                .needs(area.is_some(), "No work area")
                .needs(!active, "Switch to program"),
            C::new(
                "player: switch to program monitor",
                M::Browser(B::Program(false)),
            ),
            C::new(
                "player: switch to source monitor",
                M::Browser(B::Program(true)),
            )
            .needs(source, "Open a source clip"),
            C::new("player: source mark in", M::Action(Action::In))
                .needs(active, "Switch to source"),
            C::new("player: source mark out", M::Action(Action::Out))
                .needs(active, "Switch to source"),
            C::new("player: insert clip", M::Browser(B::Place(true)))
                .bind("insert")
                .needs(source, "Open a source clip"),
            C::new("player: overwrite clip", M::Browser(B::Place(false)))
                .bind("overwrite")
                .needs(source, "Open a source clip"),
            C::new("player: toggle bypass all FX", M::ToggleBypassAllFx),
            C::new("player: viewport zoom — fit", Run::Zoom(false)),
            C::new("player: viewport zoom — 100%", Run::Zoom(true)),
        ]);
        for (name, scale) in ["full (1/1)", "half (1/2)", "quarter (1/4)", "eighth (1/8)"]
            .into_iter()
            .zip(PREVIEW_SCALES)
        {
            v.push(
                C::new(
                    format!("player: preview scale — {name}"),
                    M::SetPreviewScale(scale),
                )
                .aliases("quality resolution"),
            )
        }
        for (name, mode) in [
            ("off", SafeZoneMode::Off),
            ("broadcast 16:9", SafeZoneMode::Broadcast16x9),
            ("shorts 9:16", SafeZoneMode::VerticalShorts9x16),
        ] {
            v.push(
                C::new(
                    format!("player: safe zones — {name}"),
                    M::SetSafeZoneMode(mode),
                )
                .needs(!active, "Switch to program"),
            )
        }
        for (name, fit) in [("contain", FitMode::Contain), ("cover", FitMode::Cover)] {
            v.push(
                C::new(format!("player: clip fit — {name}"), M::SetClipFit(fit))
                    .aliases("crop")
                    .needs(self.fit_control_target().is_some(), "Select a video clip"),
            )
        }
        for (name, preset) in [
            ("16:9 widescreen", AspectPreset::Widescreen16x9),
            ("9:16 shorts", AspectPreset::Vertical9x16),
            ("1:1 square", AspectPreset::Square1x1),
        ] {
            v.push(C::new(
                format!("canvas: aspect {name}…"),
                Run::Aspect(preset),
            ))
        }
    }
    fn palette_views(&self, v: &mut Vec<C>) {
        for (name, panel) in [
            ("left panel", PanelKind::Left),
            ("inspector", PanelKind::Inspector),
            ("timeline", PanelKind::Timeline),
        ] {
            v.push(C::new(
                format!("view: toggle {name}"),
                M::TogglePanel(panel),
            ))
        }
        for (name, tab) in [
            ("explorer", LeftTab::Explorer),
            ("media pool", LeftTab::Media),
            ("effects", LeftTab::Effects),
            ("history", LeftTab::History),
        ] {
            v.push(C::new(format!("view: show {name}"), M::SetLeftTab(tab)))
        }
        for (name, tab) in [
            ("video", InspectorTab::Video),
            ("color", InspectorTab::Color),
            ("audio", InspectorTab::Audio),
            ("effects", InspectorTab::Effects),
            ("file info", InspectorTab::FileInfo),
        ] {
            v.push(C::new(
                format!("view: inspector — {name}"),
                M::SetInspectorTab(tab),
            ))
        }
        for (name, mode) in [
            ("list", ViewMode::List),
            ("grid", ViewMode::Grid),
            ("table", ViewMode::Table),
        ] {
            v.push(C::new(
                format!("explorer: {name} view"),
                M::Browser(B::ExplorerView(mode)),
            ));
            v.push(C::new(
                format!("media pool: {name} view"),
                M::Browser(B::MediaView(mode)),
            ));
        }
        let x = &self.settings.appearance;
        v.extend([
            C::new("explorer: toggle hidden files", M::Browser(B::Hidden)),
            C::new("explorer: toggle image sequences", M::Browser(B::Sequences)),
            C::new(
                "explorer: toggle favorites bar",
                M::Browser(B::FavoritesBar),
            ),
            C::new("view: toggle telemetry drawer", M::ToggleTelemetry),
            C::new("view: toggle background jobs", M::ToggleJobs),
            C::new("view: reset panel layout", M::ResetLayout),
            C::new(
                "view: toggle timeline thumbnails",
                M::Settings(S::SetShowTimelineThumbnails(!x.show_timeline_thumbnails)),
            ),
            C::new(
                "view: toggle clip badges",
                M::Settings(S::SetShowClipBadges(!x.show_clip_badges)),
            ),
            C::new(
                "view: toggle waveform style",
                M::Settings(S::SetWaveformStyle(
                    if x.waveform_style == WaveformStyle::Bipolar {
                        WaveformStyle::Rectified
                    } else {
                        WaveformStyle::Bipolar
                    },
                )),
            )
            .aliases("rectified bipolar"),
            C::new(
                "view: toggle neutral viewport background",
                M::Settings(S::SetLockViewportNeutral(
                    !self.settings.lock_viewport_neutral,
                )),
            ),
        ]);
    }
    fn palette_settings(&self, v: &mut Vec<C>) {
        for tab in Tab::ALL {
            let words = match tab {
                Tab::Export => "lufs codec",
                Tab::Proxies => "proxy",
                Tab::Appearance => "theme font scale",
                Tab::Keymaps => "shortcut hotkey binding",
                _ => "",
            };
            v.push(
                C::new(format!("settings: open — {}", tab.label()), Run::Tab(tab)).aliases(words),
            );
        }
        v.extend([
            C::new(
                "keymap: preset — Premiere / Resolve",
                M::Settings(S::SetKeymapLayout(KeymapLayout::PremiereResolve)),
            ),
            C::new(
                "keymap: preset — Vegas Pro",
                M::Settings(S::SetKeymapLayout(KeymapLayout::Vegas)),
            ),
            C::new(
                "cache: recalculate cache usage",
                Run::Tab(Tab::CacheStorage),
            )
            .aliases("refresh disk"),
            C::new("diagnostics: re-run codec probes", Run::Probe),
            C::new(
                "diagnostics: export diagnostic bundle…",
                M::ExportDiagnostics,
            )
            .needs(self.diagnostics.is_some(), "Diagnostics unavailable"),
            C::new("diagnostics: open logs folder", M::OpenLogs)
                .needs(self.diagnostics.is_some(), "Logs unavailable"),
            C::new("diagnostics: copy system summary", Run::Summary),
        ]);
        for (name, scope) in [
            ("purge L1 VRAM", CacheScope::L1),
            ("purge L2 RAM", CacheScope::L2),
            ("clear thumbnails", CacheScope::L3(L3Category::Thumbnails)),
            (
                "clear audio conform",
                CacheScope::L3(L3Category::AudioConform),
            ),
            ("clear all L3 files", CacheScope::AllL3),
        ] {
            v.push(
                C::new(format!("cache: {name}"), M::Settings(S::PurgeCache(scope)))
                    .aliases("purge clear cache"),
            )
        }
    }

    fn palette_tracks(&self, v: &mut Vec<C>) {
        use kerframe_core::PropertyChange as P;
        let Some(id) = self.primary_selected_clip() else {
            return;
        };
        let Some(t) = self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .find(|t| t.clips.iter().any(|c| c.id == id))
        else {
            return;
        };
        let mut add = |name, property| v.push(C::new(name, M::Property(Box::new(property))));
        add(
            "track: toggle lock",
            P::TrackLocked {
                track_id: t.id.clone(),
                locked: !t.locked,
            },
        );
        if t.kind == TrackKind::Audio {
            add(
                "track: toggle mute",
                P::TrackMute {
                    track_id: t.id.clone(),
                    mute: !t.mute,
                },
            );
            add(
                "track: toggle solo",
                P::TrackSolo {
                    track_id: t.id.clone(),
                    solo: !t.solo,
                },
            );
        } else {
            add(
                "track: toggle hide",
                P::TrackHidden {
                    track_id: t.id.clone(),
                    hidden: !t.hidden,
                },
            );
        }
        v.push(C::new("track: rename…", M::BeginRename(t.id.clone())));
    }

    fn palette_media(&self, v: &mut Vec<C>) {
        let project = self.snapshot.project();
        v.extend([
            C::new("explorer: toggle favorite folder", M::Browser(B::Favorite))
                .needs(self.browser.has_dir(), "Open a folder"),
            C::new("explorer: open selection", M::Browser(B::OpenSelection))
                .aliases("import media")
                .needs(
                    self.browser.selected_path().is_some()
                        && self.layout.active_left_tab == LeftTab::Explorer,
                    "Select a file in Explorer",
                ),
        ]);
        if let Some(bin) = self
            .browser
            .selected_bin_value()
            .as_ref()
            .filter(|id| project.bins.iter().any(|b| b.id == **id))
        {
            v.extend([
                C::new(
                    "media pool: create child bin",
                    M::CreateChildBin(bin.clone()),
                ),
                C::new("media pool: rename bin…", M::BeginRenameBin(bin.clone())),
                C::new("media pool: remove selected bin", M::RemoveBin(bin.clone())),
            ]);
        }
        if let Some(asset) = self
            .asset_selection
            .as_ref()
            .filter(|id| project.find_asset(id).is_some())
        {
            v.push(C::new(
                "media pool: open selected asset in source monitor",
                M::OpenAssetSource(asset.clone()),
            ));
            v.push(C::new(
                "media pool: move selected asset to root",
                M::MoveAssetToBin(asset.clone(), None),
            ));
            for bin in &project.bins {
                v.push(
                    C::new(
                        format!("media pool: move selected asset to {}", bin.name),
                        M::MoveAssetToBin(asset.clone(), Some(bin.id.clone())),
                    )
                    .id(format!("move/{:?}", bin.id)),
                );
            }
        }
    }
}

// RippleDeleteGap closes the target's full gap and shifts every unlocked
// track at the gap end. Mirror RippleEdit::validate so unavailable gaps are
// hidden from the palette instead of failing after selection.
