//! Background still-frame export through the shared GPU context and media frame provider.

use kerframe_core::{Project, TimeUs};
use kerframe_media::MediaEngine;
use kerframe_render::{GpuContext, StillFrameResult};
use std::path::{Path, PathBuf};

/// Renders the project frame at `time_us` in full canvas resolution to `path`.
pub fn export_still_frame(
    gpu: &GpuContext,
    project: &Project,
    project_dir: Option<PathBuf>,
    time_us: TimeUs,
    path: &Path,
) -> Result<StillFrameResult, String> {
    let mut engine = MediaEngine::new();
    if let Some(directory) = project_dir {
        engine = engine.with_project_dir(directory);
    }
    gpu.export_still_frame(project, time_us, &mut engine, path, None)
        .map_err(|error| error.to_string())
}
