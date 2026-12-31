//! Channel-averaged power for cut warnings and silence analysis.
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use kerframe_core::TimeUs;

use super::peaks::peaks_path_hash;
use crate::contract::MediaError;
use crate::paths::{SourceFingerprint, fingerprint_file};

pub const INTERVAL_MS: u32 = 5;
const HEADER: usize = 80;
const MAX_BUCKETS: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct RmsEnvelope {
    pub duration_us: TimeUs,
    pub codes: Vec<u8>,
}

impl RmsEnvelope {
    /// Both sides must carry energy above the default silence threshold.
    pub fn crosses_cut(&self, time_us: TimeUs) -> bool {
        if time_us <= 0 || time_us >= self.duration_us {
            return false;
        }

        let step = i64::from(INTERVAL_MS) * 1000;
        let right = time_us.saturating_add(step / 2) / step;
        let Ok(right) = usize::try_from(right) else {
            return false;
        };
        let Some(left) = right.checked_sub(1) else {
            return false;
        };

        self.codes
            .get(left..=right)
            .is_some_and(|pair| pair.iter().all(|&code| code >= 160))
    }

    pub fn below(&self, db: f32) -> impl Iterator<Item = bool> + '_ {
        self.codes
            .iter()
            .map(move |&code| code == 0 || f32::from(code) * 0.5 - 120.0 < db)
    }
}

#[derive(Default)]
pub(super) struct Accumulator {
    codes: Vec<u8>,
    frames: u64,
    energy: f64,
    samples: u64,
}

impl Accumulator {
    pub(super) fn push<'a, P>(&mut self, rate: u32, frames: usize, planes: impl Fn() -> P)
    where
        P: Iterator<Item = &'a [f32]>,
    {
        let mut start = 0;
        while start < frames {
            let end = ((self.codes.len() as u128 + 1) * u128::from(rate) * u128::from(INTERVAL_MS)
                / 1000) as u64;
            let remaining = end.saturating_sub(self.frames).max(1);
            let take = (frames - start).min(remaining as usize);
            for plane in planes() {
                for &sample in &plane[start..start + take] {
                    let x = if sample.is_finite() {
                        f64::from(sample.clamp(-1.0, 1.0))
                    } else {
                        0.0
                    };
                    self.energy += x * x;
                }
                self.samples += take as u64;
            }
            self.frames += take as u64;
            if self.frames >= end {
                self.flush();
            }
            start += take;
        }
    }

    fn flush(&mut self) {
        let code = if self.energy > 0.0 {
            let power = self.energy / self.samples as f64;
            ((10.0 * power.log10() + 120.0) * 2.0)
                .round()
                .clamp(0.0, 255.0) as u8
        } else {
            0
        };
        self.codes.push(code);
        self.energy = 0.0;
        self.samples = 0;
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        if self.samples > 0 {
            self.flush();
        }
        self.codes
    }
}

pub(super) struct Source<'a> {
    pub path: &'a Path,
    pub fingerprint: &'a SourceFingerprint,
    pub stream: u32,
    pub rate: u32,
    pub channels: u32,
}

impl Source<'_> {
    fn header(&self, frames: u64, count: u64) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        let fp = self.fingerprint;
        bytes[..4].copy_from_slice(b"KFRM");
        bytes[4..6].copy_from_slice(&1_u16.to_le_bytes());
        bytes[6..8].copy_from_slice(&(HEADER as u16).to_le_bytes());
        bytes[8..12].copy_from_slice(&INTERVAL_MS.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.rate.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.channels.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.stream.to_le_bytes());
        bytes[24..32].copy_from_slice(&peaks_path_hash(self.path));
        bytes[32..40].copy_from_slice(&fp.size.to_le_bytes());
        bytes[40..48].copy_from_slice(&fp.mtime_ns.to_le_bytes());
        bytes[48..56].copy_from_slice(&fp.dev.to_le_bytes());
        bytes[56..64].copy_from_slice(&fp.ino.to_le_bytes());
        bytes[64..72].copy_from_slice(&frames.to_le_bytes());
        bytes[72..80].copy_from_slice(&count.to_le_bytes());
        bytes
    }

    pub(super) fn save(&self, path: &Path, frames: u64, codes: &[u8]) -> Result<(), MediaError> {
        let dir = path
            .parent()
            .ok_or_else(|| MediaError::InvalidData("missing RMS cache directory".into()))?;
        std::fs::create_dir_all(dir)?;

        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(&self.header(frames, codes.len() as u64))?;
        temp.write_all(codes)?;
        temp.as_file().sync_all()?;
        if !fingerprint_file(self.path).is_some_and(|fp| fp.same_content_identity(self.fingerprint))
        {
            return Err(MediaError::InvalidData(
                "source changed during RMS analysis".into(),
            ));
        }
        temp.persist(path).map_err(|e| e.error)?;

        Ok(())
    }

    pub(super) fn load(&self, path: &Path) -> Option<RmsEnvelope> {
        let mut file = File::open(path).ok()?;
        let mut bytes = [0; HEADER];
        file.read_exact(&mut bytes).ok()?;
        let frames = u64::from_le_bytes(bytes[64..72].try_into().ok()?);
        let count = u64::from_le_bytes(bytes[72..80].try_into().ok()?);
        if self.rate < 200
            || self.channels == 0
            || count > MAX_BUCKETS
            || bytes != self.header(frames, count)
            || file.metadata().ok()?.len() != HEADER as u64 + count
            || u128::from(count)
                != (u128::from(frames) * 1000)
                    .div_ceil(u128::from(self.rate) * u128::from(INTERVAL_MS))
        {
            return None;
        }

        let mut codes = vec![0; count as usize];
        file.read_exact(&mut codes).ok()?;
        let duration_us =
            TimeUs::try_from(u128::from(frames) * 1_000_000 / u128::from(self.rate)).ok()?;

        Some(RmsEnvelope { duration_us, codes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_audible_neighbors_mark_an_interior_cut() {
        let rms = RmsEnvelope {
            codes: vec![0, 160, 240, 159],
            duration_us: 19_500,
        };

        assert!(rms.crosses_cut(10_000));
        for time in [-1, 0, 5_000, 15_000, 19_500, 20_000] {
            assert!(!rms.crosses_cut(time));
        }
    }

    #[test]
    fn rational_boundaries_split_decoder_frames_without_drift() {
        let mut rms = Accumulator::default();
        let mut left = vec![0.0; 44101];
        left[220] = 1.0;
        left[44100] = 2.0;
        let right: Vec<_> = left.iter().map(|x| -x).collect();

        for (a, b) in left.chunks(137).zip(right.chunks(137)) {
            rms.push(44100, a.len(), || [a, b].into_iter());
        }
        let codes = rms.finish();

        assert_eq!(codes.len(), 201);
        assert_eq!(codes[0], 0);
        assert_eq!(codes[1], 193);
        assert!(codes[2..200].iter().all(|&x| x == 0));
        assert_eq!(codes[200], 240);
    }

    #[test]
    fn averages_power_across_channels_and_sanitizes_non_finite_samples() {
        let mut rms = Accumulator::default();

        rms.push(48000, 2, || {
            [&[1.0, -1.0][..], &[f32::NAN, f32::INFINITY]].into_iter()
        });

        assert_eq!(rms.finish(), [234]);
    }
}
