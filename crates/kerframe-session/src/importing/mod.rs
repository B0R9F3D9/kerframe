//! Headless media import: probe/parsing, layout planning and transaction assembly.

mod contract;

pub use contract::{
    Destination, PreparedImport, STILL_IMPORT_DURATION_US, SubtitleCue, merge_existing_asset_paths,
};

use std::path::{Path, PathBuf};

use kerframe_core::settings::MatchFirstClipPolicy;
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, CanvasSettings, Clip, CoreError,
    EditCommand, EditSource, MediaLayoutRequest, Project, ProjectEngine, TextClipData, TimeUs,
    Track, TrackId, TrackKind, Transaction,
};
use kerframe_media::{ProbeResult, probe_file};

#[derive(Clone, Debug, PartialEq)]
struct MediaImport {
    path: PathBuf,
    kind: AssetKind,
    metadata: AssetMetadata,
    relative_path: String,
    fallback_absolute_path: String,
}

/// Outcome of planning and applying an import transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportPlan {
    pub transaction: Option<Transaction>,
    pub selected_asset: Option<AssetId>,
    pub message: String,
    pub match_canvas: Option<CanvasSettings>,
}

/// Immutable context for planning one import.
#[derive(Clone, Copy)]
pub struct ImportContext<'a> {
    pub project: &'a Project,
    pub engine: &'a ProjectEngine,
    pub destination: &'a Destination,
    pub match_first_clip: MatchFirstClipPolicy,
    pub audio_default_micro_fade_us: TimeUs,
}

fn extension_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

fn timestamp_us(hours: i64, minutes: i64, seconds: i64, millis: i64) -> Option<TimeUs> {
    if hours < 0
        || !(0..60).contains(&minutes)
        || !(0..60).contains(&seconds)
        || !(0..1000).contains(&millis)
    {
        return None;
    }

    hours
        .checked_mul(3_600_000_000)?
        .checked_add((minutes * 60 + seconds) * 1_000_000 + millis * 1000)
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
    timestamp_us(hours, minutes, seconds, millis_value)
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
    timestamp_us(hours, minutes, seconds, centis)
}

/// Parses SubRip (`.srt`) cues into timeline intervals.
pub fn parse_srt(text: &str) -> Result<Vec<SubtitleCue>, String> {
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
pub fn parse_ass(text: &str) -> Result<Vec<SubtitleCue>, String> {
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

pub fn validate_cube(path: &Path) -> Result<(), String> {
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

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{0}")]
    Validation(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Media(#[from] kerframe_media::MediaError),
}

pub fn prepare_import(path: &Path, project_dir: Option<&Path>) -> Result<PreparedImport, String> {
    prepare_file(path, project_dir, None).map_err(|error| error.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImportType {
    Asset,
    Subtitles,
}

pub fn prepare_file(
    path: &Path,
    project_dir: Option<&Path>,
    expected: Option<ImportType>,
) -> Result<PreparedImport, ImportError> {
    let extension = extension_lower(path).unwrap_or_default();
    let subtitles = matches!(extension.as_str(), "srt" | "ssa" | "ass" | "json");
    if expected.is_some_and(|kind| (kind == ImportType::Subtitles) != subtitles) {
        return Err(ImportError::Validation(
            "unexpected file type for import".into(),
        ));
    }

    let absolute = absolute_normalized(path);
    if subtitles {
        let content = std::fs::read_to_string(path)?;
        let cues = match extension.as_str() {
            "srt" => parse_srt(&content).map_err(ImportError::Validation)?,
            "ass" | "ssa" => parse_ass(&content).map_err(ImportError::Validation)?,
            _ => {
                let cues: Vec<SubtitleCue> = serde_json::from_str(&content)
                    .map_err(|error| ImportError::Validation(error.to_string()))?;
                if cues.is_empty()
                    || cues.iter().any(|cue| {
                        cue.start_us < 0 || cue.end_us <= cue.start_us || cue.text.trim().is_empty()
                    })
                {
                    return Err(ImportError::Validation("invalid JSON subtitle cues".into()));
                }
                cues
            }
        };

        return Ok(PreparedImport::Subtitles {
            path: absolute,
            cues,
        });
    }

    let fallback_absolute_path = absolute.to_string_lossy().into_owned();
    let base_dir = project_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let relative_path = relative_to_dir(&absolute, &base_dir);

    if extension == "cube" {
        validate_cube(path).map_err(ImportError::Validation)?;
        return Ok(PreparedImport::Lut {
            relative_path,
            fallback_absolute_path,
            path: absolute,
        });
    }

    let probe: ProbeResult = probe_file(path)?;
    Ok(PreparedImport::Media {
        relative_path,
        fallback_absolute_path,
        path: absolute,
        kind: probe.kind,
        metadata: probe.metadata,
    })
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

/// Plans the transaction and UI-visible outcome for a prepared import.
pub fn plan_import(
    path: &Path,
    prepared: PreparedImport,
    context: ImportContext<'_>,
) -> Result<ImportPlan, CoreError> {
    let (playhead, target) = match context.destination {
        Destination::Timeline(at, track) => (*at, track.as_ref()),
        Destination::Pool => (0, None),
    };
    match prepared {
        PreparedImport::Lut {
            path: lut_path,
            relative_path,
            fallback_absolute_path,
        } => plan_lut_import(&lut_path, relative_path, fallback_absolute_path, context),
        PreparedImport::Subtitles { cues, .. } => plan_subtitles_import(path, cues, &context),
        PreparedImport::Media {
            path: media_path,
            kind,
            metadata,
            relative_path,
            fallback_absolute_path,
        } => plan_media_import(
            &MediaImport {
                path: media_path,
                kind,
                metadata,
                relative_path,
                fallback_absolute_path,
            },
            playhead,
            target,
            &context,
        ),
    }
}

fn plan_lut_import(
    lut_path: &Path,
    relative_path: String,
    fallback_absolute_path: String,
    context: ImportContext<'_>,
) -> Result<ImportPlan, CoreError> {
    let existing = context
        .project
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
        let id = context.engine.fresh_asset_id(&format!("lut_{base}"));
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
    let transaction =
        (!commands.is_empty()).then(|| Transaction::new("Import LUT", EditSource::Human, commands));
    Ok(ImportPlan {
        transaction,
        selected_asset: None,
        message: format!("Imported LUT {asset_id}"),
        match_canvas: None,
    })
}

fn plan_subtitles_import(
    path: &Path,
    cues: Vec<SubtitleCue>,
    context: &ImportContext<'_>,
) -> Result<ImportPlan, CoreError> {
    if matches!(context.destination, Destination::Pool) {
        return Err(CoreError::validation(
            "drop subtitles on the timeline to import cues",
        ));
    }
    let existing_empty_track = context
        .project
        .timeline
        .tracks
        .iter()
        .find(|track| {
            track.kind == TrackKind::OverlayText && !track.locked && track.clips.is_empty()
        })
        .map(|track| track.id.clone());
    let commands = subtitle_commands(context.engine, cues, existing_empty_track);

    Ok(ImportPlan {
        transaction: Some(Transaction::new(
            "Import subtitles",
            EditSource::Human,
            commands,
        )),
        selected_asset: None,
        message: format!("Imported subtitles from {}", path.display()),
        match_canvas: None,
    })
}

fn subtitle_commands(
    engine: &ProjectEngine,
    cues: Vec<SubtitleCue>,
    target: Option<TrackId>,
) -> Vec<EditCommand> {
    let mut commands = Vec::new();
    let track_id = if let Some(id) = target {
        id
    } else {
        let id = engine.fresh_track_id("track_subtitles");
        commands.push(EditCommand::AddTrack {
            track: Track::new(id.clone(), TrackKind::OverlayText, "Subtitles"),
        });
        id
    };
    let mut clips = Vec::with_capacity(cues.len());
    for (index, cue) in cues.into_iter().enumerate() {
        let duration = cue.end_us.saturating_sub(cue.start_us).max(1);
        let id = engine.fresh_clip_id(&format!("subtitle_{}", index + 1));
        clips.push(Clip::new_text(
            id,
            TextClipData::plain(cue.text),
            cue.start_us,
            duration,
        ));
    }
    commands.push(EditCommand::ImportSubtitles { track_id, clips });

    commands
}

pub fn agent_import_transaction(
    engine: &ProjectEngine,
    prepared: PreparedImport,
    target: Option<TrackId>,
) -> Result<Transaction, CoreError> {
    let mut asset = match prepared {
        PreparedImport::Subtitles { cues, .. } => {
            let commands = subtitle_commands(engine, cues, target);
            return Ok(Transaction::new(
                "import_subtitles",
                EditSource::Agent,
                commands,
            ));
        }
        PreparedImport::Media {
            path,
            kind,
            metadata,
            relative_path,
            fallback_absolute_path,
        } => {
            let id = engine.fresh_asset_id(&asset_base_name(&path));
            Asset::new(id, kind, relative_path, fallback_absolute_path, metadata)
        }
        PreparedImport::Lut {
            path,
            relative_path,
            fallback_absolute_path,
        } => {
            let id = engine.fresh_asset_id(&format!("lut_{}", asset_base_name(&path)));
            Asset::new(
                id,
                AssetKind::Lut,
                relative_path,
                fallback_absolute_path,
                AssetMetadata::default(),
            )
        }
    };
    asset.status = AssetStatus::Online;

    Ok(Transaction::new(
        "import_asset",
        EditSource::Agent,
        vec![EditCommand::AddAsset { asset }],
    ))
}

fn plan_media_import(
    request: &MediaImport,
    playhead: TimeUs,
    target: Option<&TrackId>,
    context: &ImportContext<'_>,
) -> Result<ImportPlan, CoreError> {
    let asset_base = asset_base_name(&request.path);
    let mut commands = Vec::new();
    let asset_id = resolve_import_media_asset(
        context.project,
        context.engine,
        request,
        &asset_base,
        &mut commands,
    );
    if matches!(context.destination, Destination::Pool) {
        let transaction = (!commands.is_empty())
            .then(|| Transaction::new("Import to Media", EditSource::Human, commands));
        return Ok(ImportPlan {
            transaction,
            selected_asset: Some(asset_id),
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
    let plan = context.engine.plan_media_layout(MediaLayoutRequest {
        asset_id: &asset_id,
        kind: request.kind,
        metadata: &request.metadata,
        start_us: start,
        duration_us: duration,
        target_track: target,
        asset_base: &asset_base,
        link_base: &format!("import_{asset_base}"),
        audio_default_micro_fade_us: context.audio_default_micro_fade_us,
    });
    if plan.clip_count == 0 {
        return Err(CoreError::validation(
            "imported asset has no compatible video or audio stream",
        ));
    }
    commands.extend(plan.commands);
    let first_visual_in_empty = has_visual && !project_has_visual_clip(context.project);
    let candidate_canvas = matched_canvas(&context.project.canvas, &request.metadata);
    let mut banner_canvas = None;
    if first_visual_in_empty && let Some(canvas) = candidate_canvas {
        match context.match_first_clip {
            MatchFirstClipPolicy::Always => {
                commands.insert(0, EditCommand::SetCanvasSettings { canvas });
            }
            MatchFirstClipPolicy::Ask => banner_canvas = Some(canvas),
            MatchFirstClipPolicy::Never => {}
        }
    }
    let label = request
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("media");
    Ok(ImportPlan {
        transaction: Some(Transaction::new(
            "Import media",
            EditSource::Human,
            commands,
        )),
        selected_asset: None,
        message: format!("Imported {label}"),
        match_canvas: banner_canvas,
    })
}

fn resolve_import_media_asset(
    project: &Project,
    engine: &ProjectEngine,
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
            || existing.status != AssetStatus::Online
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
    let id = engine.fresh_asset_id(&format!("media_{asset_base}"));
    commands.push(EditCommand::AddAsset {
        asset: Asset {
            id: id.clone(),
            kind: request.kind,
            relative_path: request.relative_path.clone(),
            fallback_absolute_path: request.fallback_absolute_path.clone(),
            status: AssetStatus::Online,
            metadata: request.metadata.clone(),
        },
    });
    id
}
