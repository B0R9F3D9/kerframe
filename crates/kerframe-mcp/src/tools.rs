use crate::{McpError, McpHost, PeaksRequest, SilenceRequest};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use kerframe_core::model::render::{FrameOutput, FrameRenderRequest, RenderQuality};
use kerframe_core::{
    EditCommand, EditSource, ProjectEvent, ProjectSnapshot, TimeUs, TrackId, Transaction,
    export::ExportConfig,
};
use rmcp::{
    handler::server::common::schema_for_type,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Tool},
};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Slice {
    start_us: TimeUs,
    end_us: TimeUs,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Edits {
    label: String,
    commands: Vec<EditCommand>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportAsset {
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportSubtitles {
    path: PathBuf,
    track_id: Option<TrackId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartExport {
    config: ExportConfig,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Job {
    job_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderFrame {
    #[schemars(range(min = 0))]
    time_us: TimeUs,
    max_width: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderBatch {
    #[schemars(length(min = 1, max = 32))]
    times_us: Vec<TimeUs>,
    max_width: Option<u32>,
    #[serde(default)]
    quality: RenderQuality,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContactSheet {
    #[schemars(length(min = 1, max = 64))]
    times_us: Vec<TimeUs>,
    tile_width: Option<u32>,
    #[schemars(range(min = 3, max = 4))]
    columns: Option<u32>,
}

async fn render(host: &dyn McpHost, name: &str, args: Value) -> Result<CallToolResponse, McpError> {
    let request = match name {
        "render_frame" => {
            let frame: RenderFrame = parse(args)?;
            FrameRenderRequest {
                times_us: vec![frame.time_us],
                output: FrameOutput::Frames {
                    max_width: frame.max_width,
                    quality: RenderQuality::HighQuality,
                },
            }
        }
        "render_frames_batch" => {
            let batch: RenderBatch = parse(args)?;
            FrameRenderRequest {
                times_us: batch.times_us,
                output: FrameOutput::Frames {
                    max_width: batch.max_width,
                    quality: batch.quality,
                },
            }
        }
        "render_contact_sheet" => {
            let sheet: ContactSheet = parse(args)?;
            let columns = sheet
                .columns
                .unwrap_or(if sheet.times_us.len() <= 9 { 3 } else { 4 });
            FrameRenderRequest {
                times_us: sheet.times_us,
                output: FrameOutput::ContactSheet {
                    tile_width: sheet.tile_width.unwrap_or(320),
                    columns,
                },
            }
        }
        _ => return Err(McpError::Unsupported("Unknown tool".into())),
    };
    request
        .validate()
        .map_err(|reason| McpError::Validation(reason.to_string()))?;

    let images = host.render_frames(request).await?;
    let mut metadata = json!(images);
    if name == "render_frame" {
        metadata["time_us"] = json!(images.times_us.first());
    }
    let mut response = CallToolResult::structured(metadata);
    response.content.extend(
        images
            .jpeg
            .into_iter()
            .map(|bytes| ContentBlock::image(BASE64_STANDARD.encode(bytes), "image/jpeg")),
    );

    Ok(response.into())
}

fn tool<T: JsonSchema + 'static>(name: &'static str, description: &'static str) -> Tool {
    Tool::new(name, description, schema_for_type::<T>())
}

pub(super) fn catalog() -> Vec<Tool> {
    vec![
        tool::<Empty>(
            "get_project_state",
            "Read the current revision, canvas, assets, bins, tracks, markers, work area and master audio.",
        ),
        tool::<Slice>(
            "get_timeline_slice",
            "Read clips intersecting [start_us, end_us) and their transitions, grouped by track.",
        ),
        tool::<Edits>(
            "apply_edits",
            "Commit one atomic undo step. Supply expected_revision to reject stale edits.",
        ),
        tool::<Empty>("undo", "Undo the latest project edit by any author."),
        tool::<ImportAsset>(
            "import_asset",
            "Probe a local media file and add it to the media pool.",
        ),
        tool::<ImportSubtitles>(
            "import_subtitles",
            "Import SRT, ASS or JSON cues into an overlay text track. Omit track_id to create a track.",
        ),
        tool::<RenderFrame>(
            "render_frame",
            "Render one JPEG at a timeline time in microseconds. Default maximum width is 1280.",
        ),
        tool::<RenderBatch>(
            "render_frames_batch",
            "Render up to 32 JPEGs in request order. Preview uses cached frames. HighQuality renders directly.",
        ),
        tool::<ContactSheet>(
            "render_contact_sheet",
            "Render up to 64 samples into a JPEG grid in request order. Default tile width is 320.",
        ),
        tool::<PeaksRequest>(
            "get_audio_peaks",
            "Read min/max audio peaks for an asset range at the requested minimum spacing.",
        ),
        tool::<SilenceRequest>(
            "detect_silences",
            "Find quiet intervals in an audio stream, in microseconds.",
        ),
        tool::<Empty>(
            "get_encoders",
            "List encoder availability and capabilities from the editor probes.",
        ),
        tool::<StartExport>(
            "start_export",
            "Start a background export. An omitted or null range exports the full timeline.",
        ),
        tool::<Job>(
            "get_export_status",
            "Read a job by ID or the current or last export.",
        ),
        tool::<Job>(
            "cancel_export",
            "Cancel the active export, optionally checking its job ID.",
        ),
    ]
}

fn project_state(snapshot: &ProjectSnapshot) -> Value {
    let tracks: Vec<_> = snapshot
        .timeline
        .tracks
        .iter()
        .map(|t| {
            json!({
                "id": t.id, "kind": t.kind, "name": t.name, "color": t.color, "gain_db": t.gain_db,
                "mute": t.mute, "solo": t.solo, "locked": t.locked, "hidden": t.hidden,
                "audio_effects": t.audio_effects, "ducking": t.ducking, "clip_count": t.clips.len()
            })
        })
        .collect();
    let assets: Vec<_> = snapshot
        .assets
        .values()
        .map(|a| {
            let mut asset = json!(a);
            asset["status"] = json!(a.status);
            asset
        })
        .collect();

    json!({
        "revision": snapshot.revision(), "canvas": snapshot.canvas, "assets": assets,
        "bins": snapshot.bins, "audio_master": snapshot.audio_master,
        "timeline": {"tracks": tracks, "markers": snapshot.timeline.markers, "work_area": snapshot.timeline.work_area}
    })
}

fn timeline_slice(snapshot: &ProjectSnapshot, range: &Slice) -> Value {
    let mut tracks = Vec::new();
    for track in &snapshot.timeline.tracks {
        let first = track
            .clips
            .partition_point(|c| c.timeline_end() <= range.start_us);
        let last = track
            .clips
            .partition_point(|c| c.timeline_start < range.end_us);
        if first >= last || range.start_us == range.end_us {
            continue;
        }

        let clips = &track.clips[first..last];
        let ids: BTreeSet<_> = clips.iter().map(|c| &c.id).collect();
        let transitions: Vec<_> = track
            .transitions
            .iter()
            .filter(|t| ids.contains(&t.left_clip_id) || ids.contains(&t.right_clip_id))
            .collect();

        tracks.push(json!({"track_id": track.id, "clips": clips, "transitions": transitions}));
    }

    json!({"revision": snapshot.revision(), "tracks": tracks})
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, McpError> {
    serde_json::from_value(args).map_err(|error| McpError::Validation(error.to_string()))
}

pub(super) async fn dispatch(
    host: &dyn McpHost,
    request: CallToolRequestParams,
) -> Result<CallToolResponse, McpError> {
    let args = Value::Object(request.arguments.unwrap_or_default());
    let result = match request.name.as_ref() {
        "get_project_state" => {
            parse::<Empty>(args)?;
            project_state(&host.project_snapshot().await?.snapshot)
        }
        "get_timeline_slice" => {
            let range = parse::<Slice>(args)?;
            if range.start_us > range.end_us {
                return Err(McpError::Validation("start_us exceeds end_us".into()));
            }

            timeline_slice(&host.project_snapshot().await?.snapshot, &range)
        }
        "apply_edits" => {
            let edits = parse::<Edits>(args)?;
            let tx = Transaction::new(edits.label, EditSource::Agent, edits.commands);
            json!(
                host.apply_transaction(tx, edits.expected_revision)
                    .await?
                    .event
            )
        }
        "undo" => {
            parse::<Empty>(args)?;
            json!(host.undo().await?.event)
        }
        "import_asset" => {
            let outcome = host.import_asset(parse::<ImportAsset>(args)?.path).await?;
            let ProjectEvent::TransactionApplied {
                changed_entities, ..
            } = &outcome.event
            else {
                return Err(McpError::Internal("missing import event".into()));
            };
            let asset = changed_entities
                .assets
                .first()
                .and_then(|id| outcome.snapshot.assets.get(id))
                .ok_or_else(|| McpError::Internal("missing imported asset".into()))?;
            let warning = asset.metadata.is_vfr.then_some("Variable frame rate (VFR)");

            json!({"asset_id": asset.id, "metadata": asset.metadata, "warning": warning, "revision": outcome.revision})
        }
        "import_subtitles" => {
            let import = parse::<ImportSubtitles>(args)?;
            json!(
                host.import_subtitles(import.path, import.track_id)
                    .await?
                    .event
            )
        }
        "render_frame" | "render_frames_batch" | "render_contact_sheet" => {
            return render(host, &request.name, args).await;
        }
        "get_audio_peaks" => json!(host.audio_peaks(parse(args)?).await?),
        "detect_silences" => {
            let intervals = host.detect_silences(parse(args)?).await?;
            Value::Array(
                intervals
                    .into_iter()
                    .map(|(start_us, end_us)| json!({ "start_us":start_us, "end_us":end_us }))
                    .collect(),
            )
        }
        "get_encoders" => {
            parse::<Empty>(args)?;
            json!(host.encoders().await?)
        }
        "start_export" => {
            json!({"job_id": host.start_export(parse::<StartExport>(args)?.config).await?})
        }
        "get_export_status" => json!(host.export_status(parse::<Job>(args)?.job_id).await?),
        "cancel_export" => json!(host.cancel_export(parse::<Job>(args)?.job_id).await?),
        _ => return Err(McpError::Unsupported("Unknown tool".into())),
    };

    let mut response = CallToolResult::structured(result);
    // MCP 2025-11-25 requires an object in structuredContent. Keep the raw array in text.
    if let Some(array) = response
        .structured_content
        .take_if(|value| value.is_array())
    {
        let field = if request.name == "get_encoders" {
            "encoders"
        } else {
            "intervals"
        };
        response.structured_content = Some(json!({(field): array}));
    }

    Ok(response.into())
}

#[cfg(test)]
mod tests {
    use super::{Slice, project_state, timeline_slice};
    use kerframe_core::{
        Asset, AssetKind, AssetMetadata, Clip, Project, ProjectSnapshot, TextClipData, Track,
        TrackKind,
    };
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn summary_includes_offline_status_and_slice_uses_half_open_intersections() {
        let mut project = Project::new(Default::default());
        let asset = Asset::new(
            "source".into(),
            AssetKind::Audio,
            "sound.wav",
            "/sound.wav",
            AssetMetadata {
                duration_us: 3000,
                ..Default::default()
            },
        );
        project.assets.insert(asset.id.clone(), Arc::new(asset));
        let mut track = Track::new("subtitles".into(), TrackKind::OverlayText, "Subtitles");
        for (id, start) in [("a", 0), ("b", 1000), ("c", 2000)] {
            track.push_clip(Clip::new_text(
                id.into(),
                TextClipData::plain(id),
                start,
                1000,
            ));
        }
        project.push_track(track);
        project.timeline.work_area = Some((500, 3000));
        let snapshot = ProjectSnapshot::new(8, project);

        let summary = project_state(&snapshot);
        let slice = |start_us, end_us| timeline_slice(&snapshot, &Slice { start_us, end_us });

        assert_eq!(summary["revision"], 8);
        assert_eq!(summary["assets"][0]["status"], "missing_media");
        assert_eq!(summary["timeline"]["work_area"], json!([500, 3000]));
        assert!(summary["timeline"]["tracks"][0].get("clips").is_none());
        assert_eq!(slice(1500, 1500)["tracks"], json!([]));
        assert_eq!(
            slice(1000, 2000)["tracks"][0]["clips"],
            json!([snapshot.timeline.tracks[0].clips[1]])
        );
        assert_eq!(
            slice(999, 1001)["tracks"][0]["clips"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}
