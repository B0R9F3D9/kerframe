use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kerframe_audio::{AudioError, AudioSourceProvider};
use kerframe_core::frames::AudioChunk;
use kerframe_core::{Asset, AssetId, AssetStatus, TimeUs, TrackId};
use kerframe_media::{
    AudioConformCache, AudioStreamHub, AudioStreamSession, MediaError, PreparedAudioWindow,
};

const MAX_UNITS: usize = 16;
const MAX_WINDOW_SPAN_US: TimeUs = 3_000_000;
const MICRO_FADE_US: TimeUs = 10_000;
const WAIT_LIMIT: Duration = Duration::from_millis(3_000);

pub(crate) struct StreamingMediaSource {
    hub: AudioStreamHub,
    units: Vec<Unit>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct UnitKey {
    asset: AssetId,
    lane: TrackId,
    stream: u32,
    relative_path: String,
    fallback_absolute_path: String,
    status: AssetStatus,
}

struct Unit {
    key: UnitKey,
    session: AudioStreamSession,
    window: Option<PreparedAudioWindow>,
    #[cfg(test)]
    transition_blends: usize,
}

impl StreamingMediaSource {
    pub(crate) fn new_with_shared_packet_rings(
        project_dir: Option<PathBuf>,
        shared_packet_rings: Arc<kerframe_media::SharedPacketRingCache>,
    ) -> Result<Self, AudioError> {
        Self::with_cache_and_shared_packet_rings(
            project_dir,
            AudioConformCache::user(),
            shared_packet_rings,
        )
    }

    #[cfg(test)]
    fn with_cache(
        project_dir: Option<PathBuf>,
        cache: Option<AudioConformCache>,
    ) -> Result<Self, AudioError> {
        Self::with_cache_and_shared_packet_rings(
            project_dir,
            cache,
            Arc::new(kerframe_media::SharedPacketRingCache::new()),
        )
    }

    fn with_cache_and_shared_packet_rings(
        project_dir: Option<PathBuf>,
        cache: Option<AudioConformCache>,
        shared_packet_rings: Arc<kerframe_media::SharedPacketRingCache>,
    ) -> Result<Self, AudioError> {
        let hub =
            AudioStreamHub::new_with_shared_packet_rings(cache, project_dir, shared_packet_rings)
                .map_err(audio_error)?;
        Ok(Self {
            hub,
            units: Vec::new(),
        })
    }

    fn unit(&self, key: UnitKey, asset: &Asset) -> Result<Unit, AudioError> {
        let session = self
            .hub
            .session(Arc::new(asset.clone()), key.lane.clone(), key.stream)
            .map_err(audio_error)?;
        Ok(Unit {
            key,
            session,
            window: None,
            #[cfg(test)]
            transition_blends: 0,
        })
    }

    fn read_unit(
        &self,
        unit: &mut Unit,
        asset: &Asset,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        match read_window(unit, start_us, duration_us) {
            Ok(chunk) => Ok(chunk),
            Err(_) if !unit.session.is_active() => {
                let key = unit.key.clone();
                *unit = self.unit(key, asset)?;
                read_window(unit, start_us, duration_us)
            }
            Err(error) => Err(error),
        }
    }

    fn decode_range(
        &self,
        unit: &mut Unit,
        asset: &Asset,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        let start_us = start_us.max(0);
        let duration_us = duration_us.max(0);
        if duration_us == 0 {
            return self.read_unit(unit, asset, start_us, 0);
        }
        let mut chunks = Vec::new();
        let mut position = start_us;
        let mut remaining = duration_us;
        while remaining > 0 {
            let piece = remaining.min(MAX_WINDOW_SPAN_US);
            let chunk = self.read_unit(unit, asset, position, piece)?;
            chunks.push(chunk);
            position = position
                .checked_add(piece)
                .ok_or(AudioError::InvalidPcm("playback source range overflows"))?;
            remaining -= piece;
        }
        combine_chunks(start_us, chunks)
    }

    #[cfg(test)]
    fn transition_blends(&self) -> usize {
        self.units.iter().map(|unit| unit.transition_blends).sum()
    }
}

fn unit_key(lane: &TrackId, asset: &Asset, stream: u32) -> UnitKey {
    UnitKey {
        asset: asset.id.clone(),
        lane: lane.clone(),
        stream,
        relative_path: asset.relative_path.clone(),
        fallback_absolute_path: asset.fallback_absolute_path.clone(),
        status: asset.status,
    }
}

impl AudioSourceProvider for StreamingMediaSource {
    fn decode(
        &mut self,
        lane: &TrackId,
        asset: &Asset,
        stream: u32,
        start_us: TimeUs,
        duration_us: TimeUs,
    ) -> Result<AudioChunk, AudioError> {
        let key = unit_key(lane, asset, stream);
        let slot = self.units.iter().position(|unit| unit.key == key);
        let mut unit = if let Some(slot) = slot {
            let previous = self.units.remove(slot);
            if previous.session.is_active() {
                previous
            } else {
                self.unit(key, asset)?
            }
        } else {
            if self.units.len() == MAX_UNITS {
                self.units.remove(0);
            }
            self.unit(key, asset)?
        };
        let result = self.decode_range(&mut unit, asset, start_us, duration_us);
        self.units.push(unit);
        result
    }
}

fn read_window(
    unit: &mut Unit,
    start_us: TimeUs,
    duration_us: TimeUs,
) -> Result<AudioChunk, AudioError> {
    let start_us = start_us.max(0);
    let duration_us = duration_us.max(0);
    if let Some(chunk) = unit.window.as_ref().and_then(|window| {
        let has_fade_margin = window.conformed
            || (start_us
                .saturating_add(duration_us)
                .saturating_add(MICRO_FADE_US)
                <= window.end_us
                && (window.start_us == 0
                    || start_us >= window.start_us.saturating_add(MICRO_FADE_US)));
        has_fade_margin
            .then(|| window.slice(start_us, duration_us))
            .flatten()
    }) {
        unit.session.touch();
        return Ok(chunk);
    }
    let deadline = Instant::now() + WAIT_LIMIT;
    // The device callback continues consuming its SPSC queue while its producer
    // waits for a new media window. This thread never opens or decodes files.
    let serial = loop {
        if let Some(serial) = unit.session.try_request(start_us) {
            break serial;
        }
        if !unit.session.is_active() || Instant::now() >= deadline {
            return Err(AudioError::InvalidPcm(
                "could not queue playback PCM request",
            ));
        }
        let seen = unit.session.ready_version();
        unit.session.wait_ready(seen, wait_slice(deadline));
    };
    loop {
        let seen = unit.session.ready_version();
        while let Some(next) = unit.session.try_ready() {
            if next.serial != serial {
                continue;
            }
            let window = next.window.map_err(audio_error)?;
            let chunk = window
                .slice(start_us, duration_us)
                .ok_or(AudioError::InvalidPcm(
                    "prepared window does not cover playback range",
                ))?;
            let previous = unit.window.take();
            let (chunk, blended) = match &previous {
                Some(previous) if window.conformed && !previous.conformed => {
                    blend_transition(previous, chunk, start_us)
                }
                _ => (chunk, false),
            };
            #[cfg(test)]
            if blended {
                unit.transition_blends += 1;
            }
            #[cfg(not(test))]
            let _ = blended;
            unit.window = Some(window);
            return Ok(chunk);
        }
        if !unit.session.is_active() || Instant::now() >= deadline {
            return Err(AudioError::InvalidPcm("playback PCM window timed out"));
        }
        unit.session.wait_ready(seen, wait_slice(deadline));
    }
}

fn wait_slice(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_millis(50))
}

fn blend_transition(
    previous: &PreparedAudioWindow,
    mut pcm: AudioChunk,
    start_us: TimeUs,
) -> (AudioChunk, bool) {
    let Some(dry) = previous.slice(start_us, MICRO_FADE_US) else {
        return (pcm, false);
    };
    if dry.sample_rate != pcm.sample_rate || dry.channels != pcm.channels {
        return (pcm, false);
    }
    let frames = dry.channel_stride.min(pcm.channel_stride);
    if frames < 2 {
        return (pcm, false);
    }
    let mut samples = pcm.samples.to_vec();
    for channel in 0..usize::from(pcm.channels) {
        let Some(prior) = dry.channel(channel) else {
            continue;
        };
        let plane_start = channel.saturating_mul(pcm.channel_stride);
        let Some(plane) = samples.get_mut(plane_start..plane_start.saturating_add(frames)) else {
            continue;
        };
        for (frame, value) in plane.iter_mut().enumerate() {
            let blend = frame as f32 / (frames - 1) as f32;
            *value = prior[frame] * (1.0 - blend) + *value * blend;
        }
    }
    pcm.samples = samples.into();
    (pcm, true)
}

fn combine_chunks(start_us: TimeUs, chunks: Vec<AudioChunk>) -> Result<AudioChunk, AudioError> {
    let mut parts = chunks.into_iter();
    let Some(first) = parts.next() else {
        return Err(AudioError::InvalidPcm("missing decoded playback window"));
    };
    let mut parts: Vec<AudioChunk> = std::iter::once(first).chain(parts).collect();
    if parts.len() == 1 {
        let mut chunk = parts.remove(0);
        chunk.start_us = start_us;
        return Ok(chunk);
    }
    let sample_rate = parts[0].sample_rate;
    let channels = parts[0].channels;
    let mut total = 0usize;
    for part in &parts {
        if part.sample_rate != sample_rate || part.channels != channels {
            return Err(AudioError::InvalidPcm(
                "playback window format changed while combining chunks",
            ));
        }
        total = total
            .checked_add(part.channel_stride)
            .ok_or(AudioError::InvalidPcm("playback window length overflow"))?;
    }
    let count = total
        .checked_mul(usize::from(channels))
        .ok_or(AudioError::InvalidPcm("playback window sample overflow"))?;
    let mut samples = Vec::new();
    samples.try_reserve_exact(count).map_err(AudioError::from)?;
    for channel in 0..usize::from(channels) {
        for part in &parts {
            let plane = part
                .channel(channel)
                .ok_or(AudioError::InvalidPcm("missing playback channel plane"))?;
            samples.extend_from_slice(plane);
        }
    }
    Ok(AudioChunk {
        sample_rate,
        channels,
        start_us,
        channel_stride: total,
        samples: samples.into(),
    })
}

fn audio_error(error: MediaError) -> AudioError {
    match error {
        MediaError::AssetOffline(id) => AudioError::AssetOffline(id),
        error => AudioError::Source(Box::new(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamingMediaSource, blend_transition};
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kerframe_audio::{AudioError, AudioSourceProvider};
    use kerframe_core::frames::AudioChunk;
    use kerframe_core::{
        Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, TrackId, online_asset,
    };
    use kerframe_media::{
        AudioConformCache, PreparedAudioWindow, decode_audio_chunk_in, prepare_audio,
    };

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> std::io::Result<Self> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("kerframe-stream-{}-{id}", std::process::id()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_wav(path: &Path, rate: u32, frames: usize) -> std::io::Result<()> {
        let data_len = u32::try_from(frames * 2).map_err(std::io::Error::other)?;
        let mut file = fs::File::create(path)?;
        file.write_all(b"RIFF")?;
        file.write_all(&(36 + data_len).to_le_bytes())?;
        file.write_all(b"WAVEfmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?;
        file.write_all(&rate.to_le_bytes())?;
        file.write_all(&(rate * 2).to_le_bytes())?;
        file.write_all(&2u16.to_le_bytes())?;
        file.write_all(&16u16.to_le_bytes())?;
        file.write_all(b"data")?;
        file.write_all(&data_len.to_le_bytes())?;
        for frame in 0..frames {
            let value = (((frame % 401) as i32 - 200) * 100) as i16;
            file.write_all(&value.to_le_bytes())?;
        }
        Ok(())
    }

    fn asset(id: &str, rate: u32, duration_us: i64) -> Asset {
        online_asset(Asset::new(
            AssetId::from(id),
            AssetKind::Audio,
            "tone.wav",
            "",
            AssetMetadata {
                duration_us,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm_s16le".to_owned(),
                    sample_rate: rate,
                    channels: 1,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ))
    }

    fn assert_same(actual: &AudioChunk, expected: &AudioChunk) -> Result<(), String> {
        if actual.sample_rate != expected.sample_rate
            || actual.channels != expected.channels
            || actual.channel_stride != expected.channel_stride
        {
            return Err(format!(
                "shape mismatch: {:?}/{} vs {:?}/{}",
                actual.sample_rate,
                actual.channel_stride,
                expected.sample_rate,
                expected.channel_stride
            ));
        }
        for (index, (a, b)) in actual
            .samples
            .iter()
            .zip(expected.samples.iter())
            .enumerate()
        {
            if (a - b).abs() > 1e-4 {
                return Err(format!("sample {index}: {a} vs {b}"));
            }
        }
        Ok(())
    }

    #[test]
    fn reverse_long_and_negative_ranges_match_reference() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new()?;
        write_wav(&fixture.0.join("tone.wav"), 8_000, 8_000 * 6)?;
        let source_asset = asset("tone", 8_000, 6_000_000);
        let cache = AudioConformCache::new(fixture.0.join("cache"));
        let mut source = StreamingMediaSource::with_cache(Some(fixture.0.clone()), Some(cache))?;
        let lane = TrackId::from("lane");
        for (start, duration) in [
            (2_500_000, 1_000_000),
            (1_500_000, 1_000_000),
            (500_000, 1_000_000),
            (-500_000, 1_000_000),
            (1_000_000, 3_500_000),
            (4_000_000, 1_000_000),
        ] {
            let actual = source.decode(&lane, &source_asset, 0, start, duration)?;
            let expected =
                decode_audio_chunk_in(&source_asset, Some(&fixture.0), 0, start.max(0), duration)?;
            assert_eq!(actual.start_us, start.max(0));
            assert_same(&actual, &expected)?;
        }
        let empty = source.decode(&lane, &source_asset, 0, 1_000_000, 0)?;
        assert_eq!((empty.start_us, empty.channel_stride), (1_000_000, 0));
        Ok(())
    }

    #[test]
    fn offline_asset_reports_asset_offline() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let mut asset = asset("offline", 8_000, 1_000_000);
        asset.status = kerframe_core::AssetStatus::MissingMedia;
        let cache = AudioConformCache::new(fixture.0.join("cache"));
        let mut source = StreamingMediaSource::with_cache(Some(fixture.0.clone()), Some(cache))?;
        let result = source.decode(&TrackId::from("lane"), &asset, 0, 0, 100_000);
        assert!(matches!(
            result,
            Err(AudioError::AssetOffline(id)) if id == AssetId::from("offline")
        ));
        Ok(())
    }

    #[test]
    fn more_than_sixteen_units_evict_and_recover() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        write_wav(&fixture.0.join("tone.wav"), 8_000, 8_000)?;
        let cache = AudioConformCache::new(fixture.0.join("cache"));
        let mut source = StreamingMediaSource::with_cache(Some(fixture.0.clone()), Some(cache))?;
        let lane = TrackId::from("lane");
        for index in 0..17 {
            let current = asset(&format!("asset-{index}"), 8_000, 1_000_000);
            let chunk = source.decode(&lane, &current, 0, 0, 100_000)?;
            assert_eq!(chunk.channel_stride, 800);
        }
        let oldest = asset("asset-0", 8_000, 1_000_000);
        let chunk = source.decode(&lane, &oldest, 0, 0, 100_000)?;
        assert_eq!(chunk.channel_stride, 800);
        Ok(())
    }

    #[test]
    fn playback_window_transitions_fallback_to_conform_with_fade()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        write_wav(&fixture.0.join("tone.wav"), 8_000, 8_000 * 6)?;
        let source_asset = asset("tone", 8_000, 6_000_000);
        let cache = AudioConformCache::new(fixture.0.join("cache"));
        let mut source =
            StreamingMediaSource::with_cache(Some(fixture.0.clone()), Some(cache.clone()))?;
        let lane = TrackId::from("lane");
        let first = source.decode(&lane, &source_asset, 0, 1_000_000, 100_000)?;
        assert_eq!(first.channel_stride, 800);
        prepare_audio(&cache, &source_asset, Some(&fixture.0), 0, 10)?;
        let before = source.transition_blends();
        let mut start = 1_100_000;
        while start < 4_000_000 {
            let block = source.decode(&lane, &source_asset, 0, start, 100_000)?;
            assert_eq!(block.channel_stride, 800);
            assert!(
                block.samples.iter().all(|sample| sample.is_finite()),
                "invalid block at {start}"
            );
            start += 100_000;
        }
        let after = source.transition_blends();
        assert!(
            after > before,
            "fallback -> conform transition did not fade"
        );
        Ok(())
    }

    #[test]
    fn transition_fade_starts_from_previous_window_tail_on_each_channel() {
        let mut prior = vec![0.25f32; 4_000];
        prior.extend(std::iter::repeat_n(-0.5f32, 4_000));
        let mut next = vec![1.0f32; 2_000];
        next.extend(std::iter::repeat_n(0.5f32, 2_000));
        let previous = PreparedAudioWindow {
            start_us: 0,
            end_us: 4_000_000,
            pcm: AudioChunk {
                sample_rate: 1_000,
                channels: 2,
                samples: prior.into(),
                channel_stride: 4_000,
                start_us: 0,
            },
            conformed: false,
        };
        let incoming = AudioChunk {
            sample_rate: 1_000,
            channels: 2,
            samples: next.into(),
            channel_stride: 2_000,
            start_us: 1_000_000,
        };
        let (blended, applied) = blend_transition(&previous, incoming, 1_000_000);
        assert!(applied);
        let left = blended.channel(0);
        let right = blended.channel(1);
        assert!(left.is_some() && right.is_some());
        let left = left.unwrap_or(&[]);
        let right = right.unwrap_or(&[]);
        assert!((left[0] - 0.25).abs() < 1e-6);
        assert!((left[9] - 1.0).abs() < 1e-6);
        assert!((right[0] + 0.5).abs() < 1e-6);
        assert!((right[9] - 0.5).abs() < 1e-6);
        assert_eq!(left[10], 1.0);
        assert!(left[1] > left[0] && left[1] < left[9]);
    }
}
