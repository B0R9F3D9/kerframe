//! Optional fixture helpers used by integration suites that run encoder smoke tests or
//! background `.peaks` receivers.
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use crossbeam_channel::Receiver;
use kerframe_core::frames::AudioPeaks;
use kerframe_media::MediaError;

use crate::common::{path_str, run_ffmpeg, strs};

const RECV_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn recv_peaks(
    receiver: &Receiver<Result<AudioPeaks, MediaError>>,
) -> Result<AudioPeaks, MediaError> {
    receiver
        .recv_timeout(RECV_TIMEOUT)
        .map_err(|err| MediaError::Other(format!("peaks receiver failed: {err}")))?
}

fn vaapi_render_node() -> Result<String, Box<dyn Error>> {
    let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let number = name.strip_prefix("renderD")?.parse::<u32>().ok()?;
            Some((number, entry.path()))
        })
        .collect();
    nodes.sort_by_key(|(number, _)| *number);
    nodes
        .first()
        .and_then(|(_, path)| path.to_str())
        .map(str::to_owned)
        .ok_or_else(|| std::io::Error::other("no /dev/dri/renderD* node for VAAPI").into())
}

/// Runs a real one-frame encode with an encoder selected from `detect_encoders`.
pub(crate) fn encode_one_frame(
    encoder_id: &str,
    output: &std::path::Path,
) -> Result<(), Box<dyn Error>> {
    let mut args = strs(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=64x64:d=0.1",
        "-frames:v",
        "1",
    ]);
    if encoder_id.ends_with("_vaapi") {
        let device = vaapi_render_node()?;
        args.extend([
            "-vaapi_device".to_owned(),
            device,
            "-vf".to_owned(),
            "format=nv12,hwupload".to_owned(),
        ]);
    }
    args.extend(strs(&["-c:v", encoder_id]));
    let quality: &[&str] = match encoder_id {
        "libx264" => &["-preset", "ultrafast"],
        "libx265" => &["-preset", "ultrafast", "-x265-params", "log-level=error"],
        "libsvtav1" => &["-preset", "12"],
        "libopenh264" => &["-b:v", "2M"],
        _ => &["-b:v", "2M"],
    };
    args.extend(strs(quality));
    if !encoder_id.ends_with("_vaapi") {
        args.extend(strs(&["-pix_fmt", "yuv420p"]));
    }
    args.push(path_str(output)?.to_owned());
    run_ffmpeg(&args)
}
