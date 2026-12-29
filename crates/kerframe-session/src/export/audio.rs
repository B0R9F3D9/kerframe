//! Worker-owned PCM adapter connecting export to the offline mixer.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread::JoinHandle;

use kerframe_audio::{NormalizationOptions, NormalizedAudio, OfflineMixer};
use kerframe_core::{Project, us_to_sample};
use kerframe_render::RenderError;

use super::audio_source::AudioSampleSource;
use super::native::export_range_us;
use kerframe_core::export::{AudioCodec, ExportConfig};

use crate::playback::MediaAudioSource;

struct Request {
    frames: usize,
}

enum ReadyState {
    Pending(Receiver<Result<(), RenderError>>),
    Ready,
    Failed(String),
}

struct WorkerPcm {
    rate: u32,
    ready: ReadyState,
    requests: Option<SyncSender<Request>>,
    replies: Receiver<Result<Vec<f32>, RenderError>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

enum AudioRead {
    Mix(Box<OfflineMixer<MediaAudioSource>>),
    Normalized(Box<NormalizedAudio>),
}

impl AudioRead {
    fn read_into(&mut self, left: &mut [f32], right: &mut [f32]) -> Result<usize, RenderError> {
        match self {
            Self::Mix(mixer) => mixer.mix_into(left, right),
            Self::Normalized(mixer) => mixer.read_into(left, right),
        }
        .map_err(audio_problem)
    }
}

impl Drop for WorkerPcm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.requests = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl AudioSampleSource for WorkerPcm {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> u16 {
        2
    }

    fn is_ready(&mut self) -> Result<bool, RenderError> {
        match &self.ready {
            ReadyState::Ready => return Ok(true),
            ReadyState::Failed(reason) => return Err(audio_problem(reason.clone())),
            ReadyState::Pending(_) => {}
        }
        let outcome = match &self.ready {
            ReadyState::Pending(receiver) => receiver.try_recv(),
            ReadyState::Ready | ReadyState::Failed(_) => unreachable!("readiness checked above"),
        };
        match outcome {
            Ok(Ok(())) => {
                self.ready = ReadyState::Ready;
                Ok(true)
            }
            Ok(Err(error)) => {
                self.ready = ReadyState::Failed(error.to_string());
                Err(error)
            }
            Err(TryRecvError::Empty) => Ok(false),
            Err(TryRecvError::Disconnected) => {
                let reason = "audio worker exited before sending PCM".to_owned();
                self.ready = ReadyState::Failed(reason.clone());
                Err(audio_problem(reason))
            }
        }
    }

    fn next_samples(&mut self, frames: usize) -> Result<Vec<f32>, RenderError> {
        if !self.is_ready()? {
            return Err(audio_problem("audio preparation is still running"));
        }
        let requests = self
            .requests
            .as_ref()
            .ok_or_else(|| audio_problem("audio worker request channel is closed"))?;
        requests.send(Request { frames }).map_err(audio_problem)?;
        self.replies.recv().map_err(audio_problem)?
    }
}

fn audio_problem(error: impl std::fmt::Display) -> RenderError {
    RenderError::AudioUnsupported(format!("audio mix: {error}"))
}

fn encoder_rate(project: u32, codec: AudioCodec) -> u32 {
    let rates: &[u32] = match codec {
        AudioCodec::Aac => &[
            8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
        ],
        AudioCodec::Opus => &[8000, 12000, 16000, 24000, 48000],
    };
    if rates.contains(&project) {
        project
    } else {
        48_000
    }
}

fn read_block(
    reader: &mut AudioRead,
    left: &mut Vec<f32>,
    right: &mut Vec<f32>,
    count: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<f32>, RenderError> {
    left.clear();
    right.clear();
    left.resize(count, 0.0);
    right.resize(count, 0.0);
    let mut filled = 0;
    while filled < count {
        if cancelled() {
            return Err(RenderError::ExportCancelled);
        }
        let written = reader.read_into(&mut left[filled..], &mut right[filled..])?;
        if written == 0 {
            break;
        }
        filled = filled
            .checked_add(written)
            .filter(|&value| value <= count)
            .ok_or_else(|| audio_problem("audio source exceeded the requested block"))?;
    }
    if filled != count {
        return Err(audio_problem("PCM ended before the selected export range"));
    }
    let mut interleaved = Vec::with_capacity(count * 2);
    for (&l, &r) in left.iter().zip(right.iter()) {
        interleaved.extend_from_slice(&[l, r]);
    }
    Ok(interleaved)
}

/// Starts the audio Pass 1 worker immediately. Render can begin GPU/video
/// work while that worker decodes, mixes and measures the selected range.
pub fn start_export_audio(
    project: &Project,
    project_dir: Option<PathBuf>,
    config: &ExportConfig,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Option<Box<dyn AudioSampleSource>>, RenderError> {
    if !config.include_audio {
        return Ok(None);
    }
    let rate = encoder_rate(project.canvas.sample_rate, config.resolved_audio_codec());
    let mut snapshot = project.clone();
    snapshot.canvas.sample_rate = rate;
    let (start_us, end_us) = export_range_us(project, config);
    let begin = us_to_sample(start_us, rate);
    let finish = us_to_sample(end_us, rate);
    let (requests, queue) = mpsc::sync_channel::<Request>(1);
    let (reply_queue, replies) = mpsc::sync_channel::<Result<Vec<f32>, RenderError>>(1);
    let (ready, prepare_status) = mpsc::sync_channel(1);

    // Dropping the PCM source also happens on successful mux completion.
    // Only the job owner may signal cancellation to the render pipeline.
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);

    let target = config.target_lufs;
    let default_ceiling = NormalizationOptions::default().ceiling_dbtp;
    let ceiling = project
        .audio_master
        .true_peak_dbtp
        .unwrap_or(default_ceiling);
    let worker = std::thread::Builder::new()
        .name("kerframe-export-audio".to_owned())
        .spawn(move || {
            let cancelled = || {
                worker_stop.load(Ordering::Acquire)
                    || cancel
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Acquire))
            };

            if cancelled() {
                let _ = ready.send(Err(RenderError::ExportCancelled));
                return;
            }
            let provider = MediaAudioSource::new(project_dir);
            let result = if let Some(target_lufs) = target {
                let settings = NormalizationOptions {
                    target_lufs,
                    ceiling_dbtp: ceiling,
                    ..NormalizationOptions::default()
                };
                NormalizedAudio::prepare_cancellable(
                    &snapshot, provider, begin, finish, &settings, cancelled,
                )
                .map(|pcm| AudioRead::Normalized(Box::new(pcm)))
                .map_err(|error| {
                    if matches!(error, kerframe_audio::AudioError::Cancelled) {
                        RenderError::ExportCancelled
                    } else {
                        audio_problem(error)
                    }
                })
            } else {
                OfflineMixer::with_frame_range(&snapshot, provider, begin, finish)
                    .map(|pcm| AudioRead::Mix(Box::new(pcm)))
                    .map_err(audio_problem)
            };
            let mut reader = match result {
                Ok(reader) => {
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    reader
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            let mut left = Vec::new();
            let mut right = Vec::new();
            while let Ok(request) = queue.recv() {
                if cancelled() {
                    let _ = reply_queue.send(Err(RenderError::ExportCancelled));
                    break;
                }
                let block = read_block(
                    &mut reader,
                    &mut left,
                    &mut right,
                    request.frames,
                    &cancelled,
                );
                if block.is_err() && cancelled() {
                    let _ = reply_queue.send(Err(RenderError::ExportCancelled));
                    break;
                }
                if reply_queue.send(block).is_err() {
                    break;
                }
            }
        })?;
    Ok(Some(Box::new(WorkerPcm {
        rate,
        ready: ReadyState::Pending(prepare_status),
        requests: Some(requests),
        replies,
        stop,
        worker: Some(worker),
    })))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::Duration;

    use kerframe_core::export::ExportConfig;
    use kerframe_core::{CanvasSettings, Project};

    use super::start_export_audio;

    #[test]
    fn cancelled_worker_stays_failed_on_repeated_is_ready() -> Result<(), Box<dyn std::error::Error>>
    {
        let project = Project::new(CanvasSettings {
            width: 64,
            height: 64,
            sample_rate: 48_000,
            ..CanvasSettings::default()
        });
        let config = ExportConfig {
            output_path: "cancelled.mkv".to_owned(),
            container: kerframe_core::export::ExportContainer::Mkv,
            include_audio: true,
            target_lufs: None,
            ..ExportConfig::default()
        };
        let cancel = Arc::new(AtomicBool::new(true));
        let mut source = start_export_audio(
            &project,
            Some(std::env::temp_dir()),
            &config,
            Some(Arc::clone(&cancel)),
        )?
        .ok_or("audio source expected")?;
        let pair = (Mutex::new(()), Condvar::new());
        let mut attempts = 2000usize;
        let first = loop {
            match source.is_ready() {
                Ok(false) if attempts > 0 => {
                    attempts -= 1;
                    let guard = pair.0.lock().unwrap_or_else(PoisonError::into_inner);
                    drop(pair.1.wait_timeout(guard, Duration::from_millis(1)));
                }
                other => break other,
            }
        };
        assert!(matches!(first, Err(error) if error.to_string().contains("cancelled")));
        let second = source.is_ready();
        assert!(second.is_err(), "repeated is_ready must stay failed");
        Ok(())
    }
}
