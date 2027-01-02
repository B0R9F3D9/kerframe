//! Background still-frame export through the shared GPU context and media frame provider.

use crate::persistence::atomic_write;
use kerframe_core::{Project, TimeUs};
use kerframe_media::MediaEngine;
use kerframe_render::{GpuContext, StillFrameResult, resolve_still_format};
use std::path::{Path, PathBuf};

/// Renders the project frame at `time_us` in full canvas resolution to `path`.
pub fn export_still_frame(
    gpu: &GpuContext,
    project: &Project,
    project_dir: Option<PathBuf>,
    time_us: TimeUs,
    path: &Path,
) -> Result<StillFrameResult, String> {
    let format = resolve_still_format(path, None).map_err(|error| error.to_string())?;
    let mut engine = MediaEngine::new();
    if let Some(directory) = project_dir {
        engine = engine.with_project_dir(directory);
    }
    let bytes = gpu
        .render_still_frame(project, time_us, &mut engine, format)
        .map_err(|error| error.to_string())?;
    atomic_write(path, &bytes).map_err(|error| error.to_string())?;

    Ok(StillFrameResult {
        path: path.to_path_buf(),
        width: project.canvas.width,
        height: project.canvas.height,
        format,
        bytes_written: bytes.len() as u64,
    })
}
