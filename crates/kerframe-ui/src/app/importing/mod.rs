//! OS drag-and-drop import: background probe/parsing and one atomic import transaction.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use iced::Task;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, Clip, EditCommand, EditSource,
    MatchFirstClipPolicy, MediaLayoutRequest, Project, TextClipData, TimeUs, Track, TrackId,
    TrackKind, Transaction,
};
use kerframe_media::{ProbeResult, probe_file};

use super::{App, Message};

pub(super) use super::import_contract::{
    Destination, PreparedImport, STILL_IMPORT_DURATION_US, SubtitleCue, merge_existing_asset_paths,
};

#[derive(Clone, Debug, PartialEq)]
struct ImportOutcome {
    pub message: String,
    pub match_canvas: Option<CanvasSettings>,
}

struct MediaImport {
    path: PathBuf,
    kind: AssetKind,
    metadata: AssetMetadata,
    relative_path: String,
    fallback_absolute_path: String,
}

fn extension_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

fn parse_timestamp_srt(value: &str) -> Option<TimeUs> {
    let value = value.trim();
    let (clock, millis) = value.split_once(',').or_else(|| value.split_once('.'))?;
    let mut parts = clock.split(':');
    let hours = parts.next()?.trim().parse::<i64>().ok()?;
    let minutes = parts.next()?.trim().parse::<i64>().ok()?;
    let seconds = parts.next()?.trim().parse::<i64>().ok()?;
    if parts.next().is_some() || millis.trim().len() > 3 {
        return None;
    }
    let millis_value = format!("{:0<3}", millis.trim()).parse::<i64>().ok()?;
    if hours < 0 || minutes < 0 || seconds < 0 || millis_value < 0 {
        return None;
    }
    Some((((hours * 60 + minutes) * 60 + seconds) * 1000 + millis_value) * 1000)
}

fn parse_timestamp_ass(value: &str) -> Option<TimeUs> {
    let value = value.trim();
    let mut parts = value.split(':');
    let hours = parts.next()?.trim().parse::<i64>().ok()?;
    let minutes = parts.next()?.trim().parse::<i64>().ok()?;
    let third = parts.next()?.trim();
    let (seconds, fraction) = match third.split_once('.') {
        Some(pair) => pair,
        None => (third, "0"),
    };
    let seconds = seconds.parse::<i64>().ok()?;
    let fraction = fraction.trim();
    if fraction.len() != 2 && fraction.len() != 3 {
        return None;
    }
    let centis = if fraction.len() == 2 {
        fraction.parse::<i64>().ok()? * 10
    } else {
        fraction.parse::<i64>().ok()?
    };
    Some((((hours * 60 + minutes) * 60 + seconds) * 1000 + centis) * 1000)
}

/// Parses SubRip (`.srt`) cues into timeline intervals.
pub(super) fn parse_srt(text: &str) -> Result<Vec<SubtitleCue>, String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let Some(time_line_index) = lines.iter().position(|line| line.contains("-->")) else {
            continue;
        };
        let Some((left, right)) = lines[time_line_index].split_once("-->") else {
            continue;
        };
        let start =
            parse_timestamp_srt(left).ok_or_else(|| "invalid SRT start timestamp".to_owned())?;
        let end_text = right.split_whitespace().next().unwrap_or("");
        let end =
            parse_timestamp_srt(end_text).ok_or_else(|| "invalid SRT end timestamp".to_owned())?;
        if end <= start {
            return Err("SRT cue end must be after start".to_owned());
        }
        let text = lines
            .iter()
            .skip(time_line_index + 1)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            continue;
        }
        cues.push(SubtitleCue {
            start_us: start,
            end_us: end,
            text,
        });
    }
    if cues.is_empty() {
        return Err("SRT file contains no valid cues".to_owned());
    }
    Ok(cues)
}

fn strip_ass_overrides(text: &str) -> String {
    let mut output = String::new();
    let mut in_braces = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => in_braces = true,
            '}' => in_braces = false,
            '\\' if !in_braces => match chars.peek() {
                Some('N' | 'n') => {
                    chars.next();
                    output.push('\n');
                }
                Some('h') => {
                    chars.next();
                    output.push(' ');
                }
                _ => output.push(ch),
            },
            _ if !in_braces => output.push(ch),
            _ => {}
        }
    }
    output.trim().to_owned()
}

/// Parses Advanced SubStation Alpha (`.ass`/`.ssa`) `Events` dialogue lines.
pub(super) fn parse_ass(text: &str) -> Result<Vec<SubtitleCue>, String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut fields: Vec<String> = vec![
        "Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let mut cues = Vec::new();
    let mut in_events = false;
    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_events = trimmed.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            fields = rest
                .split(',')
                .map(|field| field.trim().to_owned())
                .collect();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Dialogue:") {
            let field_count = fields.len().max(1);
            let parts: Vec<&str> = rest.splitn(field_count, ',').map(str::trim).collect();
            if parts.len() != fields.len() {
                continue;
            }
            let lookup = |name: &str| {
                fields
                    .iter()
                    .position(|field| field.eq_ignore_ascii_case(name))
                    .and_then(|index| parts.get(index).copied())
            };
            let Some(start) = lookup("Start").and_then(parse_timestamp_ass) else {
                return Err("invalid ASS start timestamp".to_owned());
            };
            let Some(end) = lookup("End").and_then(parse_timestamp_ass) else {
                return Err("invalid ASS end timestamp".to_owned());
            };
            if end <= start {
                return Err("ASS dialogue end must be after start".to_owned());
            }
            let text = lookup("Text").map(strip_ass_overrides).unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            cues.push(SubtitleCue {
                start_us: start,
                end_us: end,
                text,
            });
        }
    }
    if cues.is_empty() {
        return Err("ASS file contains no dialogue cues".to_owned());
    }
    Ok(cues)
}

fn validate_cube(path: &Path) -> Result<(), String> {
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err("LUT file is empty or not a regular file".to_owned());
    }
    let content = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let has_size = content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("LUT_3D_SIZE")
            .or_else(|| trimmed.strip_prefix("LUT_1D_SIZE"))
            .is_some_and(|value| value.trim().parse::<u32>().is_ok_and(|size| size > 0))
    });
    if !has_size {
        return Err("LUT file is missing LUT_3D_SIZE/LUT_1D_SIZE".to_owned());
    }
    Ok(())
}

fn absolute_normalized(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn relative_to_dir(path: &Path, directory: &Path) -> String {
    let absolute = absolute_normalized(path);
    let base = absolute_normalized(directory);
    match absolute.strip_prefix(&base) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => String::new(),
    }
}

pub(super) fn prepare_import(
    path: &Path,
    project_dir: Option<&Path>,
) -> Result<PreparedImport, String> {
    let extension = extension_lower(path).unwrap_or_default();
    let absolute = absolute_normalized(path);
    let fallback_absolute_path = absolute.to_string_lossy().into_owned();
    let base_dir = project_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    match extension.as_str() {
        "srt" => {
            let content = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            Ok(PreparedImport::Subtitles {
                path: absolute,
                cues: parse_srt(&content)?,
            })
        }
        "ass" | "ssa" => {
            let content = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            Ok(PreparedImport::Subtitles {
                path: absolute,
                cues: parse_ass(&content)?,
            })
        }
        "cube" => {
            validate_cube(path)?;
            Ok(PreparedImport::Lut {
                relative_path: relative_to_dir(&absolute, &base_dir),
                fallback_absolute_path,
                path: absolute,
            })
        }
        _ => {
            let probe: ProbeResult = probe_file(path).map_err(|error| error.to_string())?;
            Ok(PreparedImport::Media {
                relative_path: relative_to_dir(&absolute, &base_dir),
                fallback_absolute_path,
                path: absolute,
                kind: probe.kind,
                metadata: probe.metadata,
            })
        }
    }
}

fn asset_base_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| {
            stem.chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                        ch
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "import".to_owned())
}

fn matched_canvas(existing: &CanvasSettings, metadata: &AssetMetadata) -> Option<CanvasSettings> {
    if metadata.width == 0 || metadata.height == 0 {
        return None;
    }
    let fps = metadata.fps.unwrap_or(existing.fps);
    let canvas = CanvasSettings {
        width: metadata.width,
        height: metadata.height,
        fps,
        sample_rate: existing.sample_rate,
        color_space: existing.color_space,
    };
    canvas.validate().ok()?;
    Some(canvas)
}

fn project_has_visual_clip(project: &Project) -> bool {
    project.timeline.tracks.iter().any(|track| {
        track.kind != TrackKind::Audio
            && track
                .clips
                .iter()
                .any(|clip| matches!(clip.content, kerframe_core::ClipContent::Media { .. }))
    })
}

impl App {
    pub(super) fn handle_file_dropped(&mut self, path: PathBuf) -> Task<Message> {
        let destination = if self.cursor_over_media_pool() {
            Destination::Pool
        } else {
            Destination::Timeline(self.transport.playhead_us(), None)
        };
        self.drop_at(path, destination)
    }

    pub(super) fn drop_existing_asset(
        &mut self,
        asset_id: AssetId,
        at: Destination,
    ) -> Task<Message> {
        let destination = match at {
            Destination::Pool => {
                self.asset_selection = Some(asset_id);
                return Task::none();
            }
            Destination::Timeline(at, target) => (at, target),
        };
        let Some(asset) = self.snapshot.project().find_asset(&asset_id).cloned() else {
            self.record_action_error("Dropped asset is no longer in the media pool".to_owned());
            return Task::none();
        };
        let (playhead, target) = destination;
        let kind = asset.kind;
        let metadata = asset.metadata.clone();
        let duration = match kind {
            AssetKind::Image => STILL_IMPORT_DURATION_US,
            _ => metadata.duration_us,
        }
        .max(1);
        let start = playhead.max(0);
        let plan = self.engine.plan_media_layout(MediaLayoutRequest {
            asset_id: &asset.id,
            kind,
            metadata: &metadata,
            start_us: start,
            duration_us: duration,
            target_track: target.as_ref(),
            asset_base: "asset",
            link_base: &format!("drop_{}", asset.id),
            audio_default_micro_fade_us: self.settings.hardware.audio_default_micro_fade_us,
        });
        if plan.clip_count == 0 {
            self.record_action_error("Dropped asset has no compatible stream".to_owned());
            return Task::none();
        }
        match self.apply_transaction(Transaction::new(
            "Add media to timeline",
            EditSource::Human,
            plan.commands,
        )) {
            Ok(_) => {
                self.action_error = None;
                self.notify(format!("Added {}", asset.id), None);
            }
            Err(error) => self.record_action_error(format!("Drop rejected: {error}")),
        }
        Task::none()
    }

    pub(super) fn drop_at(&mut self, path: PathBuf, at: Destination) -> Task<Message> {
        let generation = self.project_generation;
        let project_dir = self.project_dir.clone();
        Task::perform(
            async move {
                let drop_path = path.clone();
                let result = tokio::task::spawn_blocking(move || {
                    prepare_import(&drop_path, project_dir.as_deref())
                })
                .await
                .map_err(|error| format!("import task failed: {error}"))
                .and_then(|result| result);
                Message::ImportCompleted {
                    generation,
                    path,
                    destination: at,
                    result: Box::new(result),
                }
            },
            |message| message,
        )
    }

    pub(super) fn handle_import_finished(
        &mut self,
        generation: u64,
        path: &Path,
        result: Result<PreparedImport, String>,
        at: &Destination,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.record_action_warning(format!("Import failed ({}): {error}", path.display()));
                return Task::none();
            }
        };
        match self.apply_prepared_import(path, prepared, at) {
            Ok(outcome) => {
                self.action_error = None;
                self.notify(outcome.message, None);
                self.show_welcome = false;
                if outcome.match_canvas.is_some() {
                    self.match_banner = outcome.match_canvas;
                }
            }
            Err(error) => {
                self.record_action_error(format!("Import rejected ({}): {error}", path.display()));
            }
        }
        Task::none()
    }

    fn apply_prepared_import(
        &mut self,
        path: &Path,
        prepared: PreparedImport,
        destination: &Destination,
    ) -> Result<ImportOutcome, kerframe_core::CoreError> {
        let (playhead, target) = match destination {
            Destination::Timeline(at, track) => (*at, track.as_ref()),
            Destination::Pool => (0, None),
        };
        match prepared {
            PreparedImport::Lut {
                path: lut_path,
                relative_path,
                fallback_absolute_path,
            } => self.apply_lut_import(&lut_path, relative_path, fallback_absolute_path),
            PreparedImport::Subtitles { cues, .. } => {
                self.apply_subtitles_import(path, cues, destination)
            }
            PreparedImport::Media {
                path: media_path,
                kind,
                metadata,
                relative_path,
                fallback_absolute_path,
            } => self.apply_media_import(
                &MediaImport {
                    path: media_path,
                    kind,
                    metadata,
                    relative_path,
                    fallback_absolute_path,
                },
                playhead,
                target,
                destination,
            ),
        }
    }

    fn apply_lut_import(
        &mut self,
        lut_path: &Path,
        relative_path: String,
        fallback_absolute_path: String,
    ) -> Result<ImportOutcome, kerframe_core::CoreError> {
        let project = self.snapshot.project();
        let existing = project
            .assets
            .values()
            .find(|asset| {
                asset.kind == AssetKind::Lut
                    && (asset.fallback_absolute_path == fallback_absolute_path
                        || (asset.relative_path == relative_path && !relative_path.is_empty()))
            })
            .map(|asset| asset.id.clone());
        let mut commands = Vec::new();
        let asset_id = if let Some(id) = existing {
            id
        } else {
            let base = asset_base_name(lut_path);
            let id = self.engine.fresh_asset_id(&format!("lut_{base}"));
            commands.push(EditCommand::AddAsset {
                asset: Asset::new(
                    id.clone(),
                    AssetKind::Lut,
                    relative_path,
                    fallback_absolute_path,
                    AssetMetadata::default(),
                ),
            });
            id
        };
        if !commands.is_empty() {
            self.apply_transaction(Transaction::new("Import LUT", EditSource::Human, commands))?;
        }
        Ok(ImportOutcome {
            message: format!("Imported LUT {}", asset_id),
            match_canvas: None,
        })
    }

    fn apply_subtitles_import(
        &mut self,
        path: &Path,
        cues: Vec<SubtitleCue>,
        destination: &Destination,
    ) -> Result<ImportOutcome, kerframe_core::CoreError> {
        if matches!(destination, Destination::Pool) {
            return Err(kerframe_core::CoreError::validation(
                "drop subtitles on the timeline to import cues",
            ));
        }
        let project = self.snapshot.project();
        let existing_empty_track = project
            .timeline
            .tracks
            .iter()
            .find(|track| {
                track.kind == TrackKind::OverlayText && !track.locked && track.clips.is_empty()
            })
            .map(|track| track.id.clone());
        let mut commands = Vec::new();
        let track_id = if let Some(id) = existing_empty_track {
            id
        } else {
            let id = self.engine.fresh_track_id("track_subtitles");
            commands.push(EditCommand::AddTrack {
                track: Track::new(id.clone(), TrackKind::OverlayText, "Subtitles"),
            });
            id
        };
        let mut clips = Vec::with_capacity(cues.len());
        for (index, cue) in cues.into_iter().enumerate() {
            let duration = cue.end_us.saturating_sub(cue.start_us).max(1);
            let id = self
                .engine
                .fresh_clip_id(&format!("subtitle_{}", index + 1));
            clips.push(Clip::new_text(
                id,
                TextClipData::plain(cue.text),
                cue.start_us,
                duration,
            ));
        }
        commands.push(EditCommand::ImportSubtitles { track_id, clips });
        self.apply_transaction(Transaction::new(
            "Import subtitles",
            EditSource::Human,
            commands,
        ))?;
        Ok(ImportOutcome {
            message: format!("Imported subtitles from {}", path.display()),
            match_canvas: None,
        })
    }

    fn apply_media_import(
        &mut self,
        request: &MediaImport,
        playhead: TimeUs,
        target: Option<&TrackId>,
        destination: &Destination,
    ) -> Result<ImportOutcome, kerframe_core::CoreError> {
        let asset_base = asset_base_name(&request.path);
        let mut commands = Vec::new();
        let snapshot = std::sync::Arc::clone(&self.snapshot);
        let asset_id = {
            let project = snapshot.project();
            self.resolve_import_media_asset(project, request, &asset_base, &mut commands)
        };
        if *destination == Destination::Pool {
            if !commands.is_empty() {
                self.apply_transaction(Transaction::new(
                    "Import to Media",
                    EditSource::Human,
                    commands,
                ))?;
            }
            self.asset_selection = Some(asset_id);
            return Ok(ImportOutcome {
                message: "Media imported".to_owned(),
                match_canvas: None,
            });
        }
        let duration = match request.kind {
            AssetKind::Image => STILL_IMPORT_DURATION_US,
            _ => request.metadata.duration_us,
        }
        .max(1);
        let start = playhead.max(0);
        let has_visual = request.kind.is_visual();
        let plan = self.engine.plan_media_layout(MediaLayoutRequest {
            asset_id: &asset_id,
            kind: request.kind,
            metadata: &request.metadata,
            start_us: start,
            duration_us: duration,
            target_track: target,
            asset_base: &asset_base,
            link_base: &format!("import_{asset_base}"),
            audio_default_micro_fade_us: self.settings.hardware.audio_default_micro_fade_us,
        });
        if plan.clip_count == 0 {
            return Err(kerframe_core::CoreError::validation(
                "imported asset has no compatible video or audio stream",
            ));
        }
        commands.extend(plan.commands);
        let project = self.snapshot.project();
        let first_visual_in_empty = has_visual && !project_has_visual_clip(project);
        let candidate_canvas = matched_canvas(&project.canvas, &request.metadata);
        let mut banner_canvas = None;
        if first_visual_in_empty && let Some(canvas) = candidate_canvas {
            match self.settings.general.match_first_clip {
                MatchFirstClipPolicy::Always => {
                    commands.insert(0, EditCommand::SetCanvasSettings { canvas });
                }
                MatchFirstClipPolicy::Ask => banner_canvas = Some(canvas),
                MatchFirstClipPolicy::Never => {}
            }
        }
        self.apply_transaction(Transaction::new(
            "Import media",
            EditSource::Human,
            commands,
        ))?;
        let label = request
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("media");
        Ok(ImportOutcome {
            message: format!("Imported {label}"),
            match_canvas: banner_canvas,
        })
    }

    fn resolve_import_media_asset(
        &mut self,
        project: &Project,
        request: &MediaImport,
        asset_base: &str,
        commands: &mut Vec<EditCommand>,
    ) -> AssetId {
        let existing_asset = project
            .assets
            .values()
            .find(|asset| {
                asset.kind == request.kind
                    && (asset.fallback_absolute_path == request.fallback_absolute_path
                        || (!request.relative_path.is_empty()
                            && asset.relative_path == request.relative_path))
            })
            .cloned();
        if let Some(existing) = existing_asset {
            let (relative_path, fallback_absolute_path) = merge_existing_asset_paths(
                &existing.relative_path,
                &existing.fallback_absolute_path,
                &request.relative_path,
                &request.fallback_absolute_path,
            );
            if existing.metadata != request.metadata
                || existing.relative_path != relative_path
                || existing.fallback_absolute_path != fallback_absolute_path
                || existing.status != kerframe_core::AssetStatus::Online
            {
                commands.push(EditCommand::RelinkAsset {
                    asset_id: existing.id.clone(),
                    relative_path,
                    fallback_absolute_path,
                    metadata: request.metadata.clone(),
                });
            }
            return existing.id.clone();
        }
        let id = self.engine.fresh_asset_id(&format!("media_{asset_base}"));
        commands.push(EditCommand::AddAsset {
            asset: Asset {
                id: id.clone(),
                kind: request.kind,
                relative_path: request.relative_path.clone(),
                fallback_absolute_path: request.fallback_absolute_path.clone(),
                status: kerframe_core::AssetStatus::Online,
                metadata: request.metadata.clone(),
            },
        });
        id
    }

    pub(super) fn accept_match_first_clip(&mut self) -> Task<Message> {
        let Some(canvas) = self.match_banner.take() else {
            return Task::none();
        };
        let _ = self.apply_transaction(Transaction::new(
            "Match first clip",
            EditSource::Human,
            vec![EditCommand::SetCanvasSettings { canvas }],
        ));
        Task::none()
    }

    pub(super) fn dismiss_match_first_clip(&mut self) -> Task<Message> {
        self.match_banner = None;
        Task::none()
    }

    pub(super) fn set_match_first_clip_policy(
        &mut self,
        policy: MatchFirstClipPolicy,
    ) -> Task<Message> {
        if self.settings.general.match_first_clip != policy {
            self.settings.general.match_first_clip = policy;
            self.schedule_settings_save();
        }
        if policy != MatchFirstClipPolicy::Ask {
            self.match_banner = None;
        }
        Task::none()
    }
}

/// Formats a canvas settings summary for the Match First Clip banner.
#[must_use]
pub(super) fn canvas_summary(canvas: &CanvasSettings) -> String {
    format!(
        "{}×{} {} fps",
        canvas.width,
        canvas.height,
        crate::format::fps(canvas.fps)
    )
}
