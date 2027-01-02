//! Background still-frame export through the shared GPU context and media frame provider.

use crate::persistence::atomic_write;
use kerframe_core::{Project, TimeUs};
use kerframe_media::MediaEngine;
use kerframe_render::{GpuContext, StillFormat, resolve_still_format};
use std::path::{Path, PathBuf};

/// Metadata returned after an atomic still-frame write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StillFrameResult {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub format: StillFormat,
    pub bytes_written: u64,
}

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

#[cfg(test)]
mod tests {
    use super::export_still_frame;
    use kerframe_core::Project;
    use kerframe_render::GpuContext;
    use std::fs;

    #[test]
    fn invalid_extension_preserves_existing_file() -> std::io::Result<()> {
        let Ok(gpu) = GpuContext::new() else {
            return Ok(());
        };
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("frame.invalid");
        fs::write(&path, b"existing")?;
        let project = Project::new(Default::default());

        let result = export_still_frame(&gpu, &project, None, 0, &path);

        assert!(result.is_err());
        assert_eq!(fs::read(path)?, b"existing");
        Ok(())
    }
}
