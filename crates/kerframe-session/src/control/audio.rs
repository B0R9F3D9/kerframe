use kerframe_core::{
    Asset, TimeUs,
    frames::{AudioPeaks, SilenceMode},
};
use kerframe_media::audio::rms::INTERVAL_MS;
use kerframe_media::{
    AudioConformCache, MediaError, select_peaks_level_for_span, spawn_audio_prepare,
};
use std::path::Path;

pub const PEAK_STEP_MS: u32 = 10;

#[derive(Debug, thiserror::Error)]
pub enum AnalysisError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Media(#[from] MediaError),
}

pub struct AudioAnalysis<'a> {
    pub asset: &'a Asset,
    pub project_dir: Option<&'a Path>,
    pub cache: AudioConformCache,
}

impl AudioAnalysis<'_> {
    fn resolve_stream(&self, stream: Option<u32>) -> Result<u32, AnalysisError> {
        let metadata = &self.asset.metadata;
        stream
            .or_else(|| metadata.audio_streams.first().map(|s| s.stream_index))
            .filter(|&s| metadata.has_audio_stream(s))
            .ok_or(AnalysisError::Invalid("audio stream not found"))
    }

    fn prepare(&self, stream: u32) -> Result<(), AnalysisError> {
        spawn_audio_prepare(
            self.cache.clone(),
            self.asset.clone(),
            self.project_dir.map(Path::to_owned),
            stream,
            PEAK_STEP_MS,
        )
        .recv()
        .map_err(|_| MediaError::Other("audio preparation stopped".into()))??;

        Ok(())
    }

    fn waveform(
        &self,
        stream: Option<u32>,
        select: impl Fn(TimeUs) -> (u16, std::ops::Range<TimeUs>),
    ) -> Result<AudioPeaks, AnalysisError> {
        let stream = self.resolve_stream(stream)?;
        let read = || {
            self.cache
                .cached_peaks(self.asset, self.project_dir, stream, PEAK_STEP_MS, &select)
        };

        if let Some(peaks) = read()? {
            return Ok(peaks);
        }

        self.prepare(stream)?;
        read()?.ok_or_else(|| MediaError::Other("prepared waveform unavailable".into()).into())
    }

    pub fn peaks(
        &self,
        start_us: Option<TimeUs>,
        end_us: Option<TimeUs>,
        step_ms: Option<u32>,
        max_points: Option<u32>,
    ) -> Result<AudioPeaks, AnalysisError> {
        let start = start_us.unwrap_or(0);
        let end = end_us.unwrap_or(TimeUs::MAX);
        let step = step_ms.unwrap_or(PEAK_STEP_MS);
        let limit = max_points.unwrap_or(1000);
        if start < 0 || end < start || step == 0 || !(1..=10_000).contains(&limit) {
            return Err(AnalysisError::Invalid(
                "invalid waveform range, step_ms or max_points",
            ));
        }

        let min_level = step.div_ceil(PEAK_STEP_MS).next_power_of_two().ilog2() as u16;
        let mut waveform = self.waveform(None, |duration| {
            let level = select_peaks_level_for_span(
                PEAK_STEP_MS,
                start.min(duration),
                end.min(duration),
                limit,
            );
            (level.max(min_level), start..end)
        })?;
        // Beyond the coarsest stored level the single remaining block spans the whole asset.
        waveform.step_ms = waveform.step_ms.max(step);

        Ok(waveform)
    }

    pub fn detect_silences(
        &self,
        stream: Option<u32>,
        threshold_db: Option<f32>,
        min_duration_ms: Option<u32>,
        padding_ms: Option<u32>,
    ) -> Result<Vec<(TimeUs, TimeUs)>, AnalysisError> {
        self.detect_silences_with_mode(
            SilenceMode::Peak,
            stream,
            threshold_db,
            min_duration_ms,
            padding_ms,
        )
    }

    pub fn detect_silences_with_mode(
        &self,
        mode: SilenceMode,
        stream: Option<u32>,
        threshold_db: Option<f32>,
        min_duration_ms: Option<u32>,
        padding_ms: Option<u32>,
    ) -> Result<Vec<(TimeUs, TimeUs)>, AnalysisError> {
        let db = threshold_db.unwrap_or(-40.0);
        if !db.is_finite() || db > 0.0 {
            return Err(AnalysisError::Invalid(
                "threshold_db must be finite and at most 0 dBFS",
            ));
        }

        let min_us = i64::from(min_duration_ms.unwrap_or(300)) * 1000;
        let padding = i64::from(padding_ms.unwrap_or(100)) * 1000;
        if mode == SilenceMode::Rms {
            let stream = self.resolve_stream(stream)?;
            let read = || self.cache.cached_rms(self.asset, self.project_dir, stream);
            let rms = match read()? {
                Some(rms) => rms,
                None => {
                    self.prepare(stream)?;
                    read()?.ok_or_else(|| MediaError::Other("prepared RMS unavailable".into()))?
                }
            };

            return Ok(intervals(
                rms.below(db),
                INTERVAL_MS,
                rms.duration_us,
                min_us,
                padding,
            ));
        }

        let peaks = self.waveform(stream, |duration| (0, 0..duration))?;
        let threshold = 10.0_f32.powf(db / 20.);
        Ok(quiet_intervals(&peaks, threshold, min_us, padding))
    }
}

fn quiet_intervals(
    peaks: &AudioPeaks,
    threshold: f32,
    min_us: TimeUs,
    padding: TimeUs,
) -> Vec<(TimeUs, TimeUs)> {
    let quiet = peaks
        .peaks
        .iter()
        .map(|p| p.min.abs().max(p.max.abs()) < threshold);
    intervals(quiet, peaks.step_ms, peaks.duration_us, min_us, padding)
}

fn intervals(
    quiet: impl Iterator<Item = bool>,
    step_ms: u32,
    duration_us: TimeUs,
    min_us: TimeUs,
    padding: TimeUs,
) -> Vec<(TimeUs, TimeUs)> {
    let mut result = Vec::new();
    let mut pending = None;
    let step = i64::from(step_ms) * 1000;
    for (index, silent) in quiet.chain([false]).enumerate() {
        let time = (index as i64 * step).min(duration_us);
        if silent {
            pending.get_or_insert(time);
        } else if let Some(start) = pending.take()
            && time - start >= min_us
            && time - start > 2 * padding
        {
            result.push((start + padding, time - padding));
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::quiet_intervals;
    use kerframe_core::frames::{AudioPeak, AudioPeaks};

    #[test]
    fn both_polarities_split_pauses_and_final_partial_block_is_clamped() {
        let quiet = AudioPeak {
            min: -0.002,
            max: 0.001,
        };
        let mut peaks = AudioPeaks {
            asset_id: "voice".into(),
            duration_us: 995_000,
            step_ms: 10,
            peaks: vec![quiet; 100],
        };
        peaks.peaks[30].min = -0.25;
        peaks.peaks[50].max = 0.01;

        let result = quiet_intervals(&peaks, 0.01, 300_000, 100_000);

        assert_eq!(result, [(100_000, 200_000), (610_000, 895_000)]);
    }
}
