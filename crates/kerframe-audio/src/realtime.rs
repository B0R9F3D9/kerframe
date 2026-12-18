//! Wait-free handoff from the audio worker to a device callback.

use std::sync::atomic::{AtomicU64, Ordering};

use kerframe_core::TimeUs;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::clock::{ClockSeqlock, ClockState, ClockTag, NANOS_PER_SEC, ShuttleRate};
use crate::{AudioError, finite};

const MAX_QUEUE_FRAMES: usize = 1 << 20;
const CONTROL_SLOTS: usize = 4;
const MAX_EXTRA_DROPS_PER_CALLBACK: usize = 65_536;

static NEXT_WRITER_ID: AtomicU64 = AtomicU64::new(1);

fn ceil_samples_to_ns(samples: i128, rate: i128) -> u64 {
    if samples <= 0 {
        return 0;
    }
    let ns = (samples * NANOS_PER_SEC + rate - 1) / rate;
    u64::try_from(ns).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy)]
struct Anchor {
    generation: u64,
    time_us: TimeUs,
    speed: ShuttleRate,
    session_id: u64,
    command_id: u64,
}

#[derive(Clone, Copy)]
struct Frame {
    generation: u64,
    channels: [f32; 2],
}

/// Producer used by the mixing thread; payload remains stereo until device output.
pub struct AudioDeviceWriter {
    controls: Producer<Anchor>,
    samples: Producer<Frame>,
    generation: u64,
    writer_id: u64,
}

/// Callback-owned endpoints; work per invocation is bounded.
pub struct AudioDeviceReader {
    controls: Consumer<Anchor>,
    samples: Consumer<Frame>,
    writer_id: u64,
    anchor: Anchor,
    anchor_samples: u64,
    played_samples: u64,
    heard_floor: u64,
    pending: Option<Frame>,
    last_valid_end_ns: u64,
    has_valid_clock: bool,
    last_published: Option<ClockState>,
}

/// Allocates the bounded SPSC queues before device playback starts.
pub fn device_audio_ring(
    capacity_frames: usize,
) -> Result<(AudioDeviceWriter, AudioDeviceReader), AudioError> {
    if capacity_frames == 0 || capacity_frames > MAX_QUEUE_FRAMES {
        return Err(AudioError::InvalidPcm("invalid device queue size"));
    }
    let (control_tx, control_rx) = RingBuffer::new(CONTROL_SLOTS);
    let (sample_tx, sample_rx) = RingBuffer::new(capacity_frames);
    let writer_id = NEXT_WRITER_ID.fetch_add(1, Ordering::Relaxed);
    Ok((
        AudioDeviceWriter {
            controls: control_tx,
            samples: sample_tx,
            generation: 0,
            writer_id,
        },
        AudioDeviceReader {
            controls: control_rx,
            samples: sample_rx,
            writer_id,
            anchor: Anchor {
                generation: 0,
                time_us: 0,
                speed: ShuttleRate::PAUSED,
                session_id: 0,
                command_id: 0,
            },
            anchor_samples: 0,
            played_samples: 0,
            heard_floor: 0,
            pending: None,
            last_valid_end_ns: 0,
            has_valid_clock: false,
            last_published: None,
        },
    ))
}

impl AudioDeviceWriter {
    /// Queue the transport boundary before the first sample of its generation.
    /// The caller retries or coalesces the command if the queue is full.
    pub fn try_set_anchor(&mut self, time_us: TimeUs, speed: ShuttleRate) -> bool {
        self.try_set_anchor_tagged(time_us, speed, 0, 0)
    }

    /// Queues an anchor carrying the logical session and command identifiers published with
    /// every callback snapshot.
    pub fn try_set_anchor_tagged(
        &mut self,
        time_us: TimeUs,
        speed: ShuttleRate,
        session_id: u64,
        command_id: u64,
    ) -> bool {
        let generation = self.generation.wrapping_add(1);
        let anchor = Anchor {
            generation,
            time_us: time_us.max(0),
            speed,
            session_id,
            command_id,
        };
        if self.controls.push(anchor).is_err() {
            return false;
        }
        self.generation = generation;
        true
    }

    #[must_use]
    pub fn free_frames(&self) -> usize {
        self.samples.slots()
    }

    #[must_use]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub(crate) fn writer_id(&self) -> u64 {
        self.writer_id
    }

    #[must_use]
    pub(crate) fn has_anchor_slot(&self) -> bool {
        self.controls.slots() > 0
    }

    /// Enqueue the common prefix that fits; a full queue does not advance transport.
    pub fn push_planar(&mut self, left: &[f32], right: &[f32]) -> usize {
        let mut written = 0;
        for (&left, &right) in left.iter().zip(right).take(self.free_frames()) {
            let frame = Frame {
                generation: self.generation,
                channels: [finite(left), finite(right)],
            };
            if self.samples.push(frame).is_err() {
                break;
            }
            written += 1;
        }
        written
    }
}

/// Timing associated with the start of one device callback.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeviceTiming {
    pub device_rate: u32,
    pub callback_monotonic_ns: u64,
    pub output_latency_samples: u64,
}

impl AudioDeviceReader {
    /// Interleave to the device format and publish its audible-frame deadline.
    /// Authored silence counts; silence supplied because of an underrun does not.
    pub fn render<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        timing: DeviceTiming,
        clock: &ClockSeqlock,
        convert: impl Fn(f32) -> T,
    ) {
        let mut anchor_changed = false;
        for _ in 0..CONTROL_SLOTS {
            let Ok(anchor) = self.controls.pop() else {
                break;
            };
            self.anchor = anchor;
            self.anchor_samples = self.played_samples;
            anchor_changed = true;
        }
        if anchor_changed {
            self.heard_floor = 0;
            self.last_valid_end_ns = 0;
            self.has_valid_clock = false;
            self.last_published = None;
        }
        let silence = convert(0.0);
        output.fill(silence);
        let first = self.played_samples;
        let previous_heard = self.last_published.map_or(0, |state| {
            u64::try_from(
                state
                    .heard_since_anchor_samples(timing.callback_monotonic_ns)
                    .max(0),
            )
            .unwrap_or(u64::MAX)
        });
        if channels > 0 && self.anchor.speed != ShuttleRate::PAUSED {
            let mut drop_budget = MAX_EXTRA_DROPS_PER_CALLBACK;
            self.drop_stale(&mut drop_budget);
            for samples in output.chunks_exact_mut(channels) {
                let Some(frame) = self.next_frame() else {
                    break;
                };
                if frame.generation > self.anchor.generation {
                    // The sample queue can become visible after this call's
                    // control poll. Keep the sample for the next boundary.
                    self.pending = Some(frame);
                    break;
                }
                if frame.generation < self.anchor.generation {
                    break;
                }
                let [left, right] = frame.channels;
                if channels == 1 {
                    samples[0] = convert(0.5 * left + 0.5 * right);
                } else {
                    samples[0] = convert(left);
                    samples[1] = convert(right);
                }
                self.played_samples = self.played_samples.saturating_add(1);
            }
        }
        let available = first.saturating_sub(self.anchor_samples);
        self.heard_floor = self.heard_floor.max(previous_heard).min(available);
        let valid = self.played_samples.saturating_sub(first);
        let rate = i128::from(timing.device_rate.max(1));
        let valid_ns = ceil_samples_to_ns(i128::from(valid), rate);
        let period_ns = ceil_samples_to_ns(
            i128::from(valid.saturating_add(timing.output_latency_samples)),
            rate,
        );
        let (played_samples, callback_monotonic_ns) = if valid > 0 {
            self.last_valid_end_ns = timing.callback_monotonic_ns.saturating_add(valid_ns);
            self.has_valid_clock = true;
            (first, timing.callback_monotonic_ns)
        } else {
            let reference_ns = if self.has_valid_clock {
                self.last_valid_end_ns
            } else {
                timing.callback_monotonic_ns
            };
            (self.played_samples, reference_ns)
        };
        let state = ClockState {
            anchor_timeline_us: self.anchor.time_us,
            anchor_samples: self.anchor_samples,
            played_samples,
            heard_floor_samples: self.heard_floor,
            callback_monotonic_ns,
            output_latency_samples: timing.output_latency_samples,
            device_rate: timing.device_rate,
            speed: self.anchor.speed,
            callback_period_ns: period_ns,
        };
        self.last_published = Some(state);
        clock.publish_tagged(
            state,
            ClockTag {
                session_id: self.anchor.session_id,
                command_id: self.anchor.command_id,
                writer_id: self.writer_id,
                anchor_generation: self.anchor.generation,
            },
        );
    }

    fn drop_stale(&mut self, budget: &mut usize) {
        if self
            .pending
            .is_some_and(|frame| frame.generation < self.anchor.generation)
        {
            self.pending = None;
            *budget = budget.saturating_sub(1);
        }
        while *budget > 0 {
            let available = self.samples.slots().min(*budget);
            if available == 0 {
                break;
            }
            let Ok(chunk) = self.samples.read_chunk(available) else {
                break;
            };
            let (first, second) = chunk.as_slices();
            let stale = first
                .iter()
                .chain(second)
                .take_while(|frame| frame.generation < self.anchor.generation)
                .count();
            chunk.commit(stale);
            *budget -= stale;
            if stale < available {
                break;
            }
        }
    }

    fn next_frame(&mut self) -> Option<Frame> {
        self.pending.take().or_else(|| self.samples.pop().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceTiming, device_audio_ring};
    use crate::{ClockSeqlock, ClockState, ShuttleRate};

    #[test]
    fn short_callback_advances_only_published_prefix_and_authored_silence()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.5, 0.0], &[0.25, 0.0]), 2);
        let mut out = [9.0; 8];
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 0,
        };
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(out, [0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let first = clock.try_snapshot().ok_or("callback snapshot")?;
        assert_eq!(first.callback_period_ns, 2_000_000);
        assert_eq!(first.playhead_us(1_100_000_000), 1_002_000);
        reader.render(&mut out, 2, timing, &clock, |x| x);
        let stalled = clock.try_snapshot().ok_or("stalled snapshot")?;
        assert_eq!(stalled.played_samples, 2);
        assert_eq!(stalled.callback_period_ns, 0);
        assert_eq!(stalled.playhead_us(1_200_000_000), 1_002_000);
        Ok(())
    }

    #[test]
    fn silence_drains_output_latency_to_published_tail_without_passing_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.5, 0.0], &[0.25, 0.0]), 2);
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 5,
        };
        let mut out = [9.0; 8];
        reader.render(&mut out, 2, timing, &clock, |x| x);
        let valid = clock.try_snapshot().ok_or("valid snapshot")?;
        assert_eq!(valid.callback_period_ns, 7_000_000);
        assert_eq!(valid.playhead_us(1_003_000_000), 1_000_000);
        assert_eq!(valid.playhead_us(1_007_000_000), 1_002_000);

        let stalled_timing = DeviceTiming {
            callback_monotonic_ns: 1_002_000_000,
            ..timing
        };
        reader.render(&mut out, 2, stalled_timing, &clock, |x| x);
        let stalled = clock.try_snapshot().ok_or("stalled snapshot")?;
        assert_eq!(stalled.played_samples, 2);
        assert_eq!(stalled.callback_period_ns, 5_000_000);
        assert_eq!(stalled.playhead_us(1_004_000_000), 1_000_000);
        assert_eq!(stalled.playhead_us(1_007_000_000), 1_002_000);
        assert_eq!(stalled.playhead_us(1_100_000_000), 1_002_000);

        reader.render(&mut out, 2, stalled_timing, &clock, |x| x);
        let repeated = clock.try_snapshot().ok_or("repeated snapshot")?;
        assert_eq!(repeated.playhead_us(1_007_000_000), 1_002_000);
        assert_eq!(repeated.playhead_us(1_100_000_000), 1_002_000);
        Ok(())
    }

    #[test]
    fn paused_anchor_holds_position_before_media_starts() -> Result<(), Box<dyn std::error::Error>>
    {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(5_000_000, ShuttleRate::PAUSED));
        let mut out = [9.0; 8];
        reader.render(
            &mut out,
            2,
            DeviceTiming {
                device_rate: 48_000,
                ..DeviceTiming::default()
            },
            &clock,
            |x| x,
        );
        assert_eq!(out, [0.0; 8]);
        let state = clock.try_snapshot().ok_or("paused snapshot")?;
        assert_eq!(state.anchor_timeline_us, 5_000_000);
        assert_eq!(state.playhead_us(2_000_000_000), 5_000_000);
        Ok(())
    }

    #[test]
    fn callback_horizon_reaches_exact_tail_at_common_rates_and_latencies()
    -> Result<(), Box<dyn std::error::Error>> {
        for (rate, latency, valid) in [
            (48_000_u32, 512_u64, 500_u64),
            (44_100, 512, 441),
            (48_000, 1_024, 480),
            (48_000, 256, 480),
            (48_000, 128, 480),
        ] {
            let frames = usize::try_from(valid)?;
            let (mut writer, mut reader) = device_audio_ring(frames * 2 + 16)?;
            let clock = ClockSeqlock::new(ClockState::STOPPED);
            assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
            let left = vec![0.5_f32; frames];
            let right = vec![0.25_f32; frames];
            assert_eq!(writer.push_planar(&left, &right), frames);
            let mut output = vec![0.0_f32; frames * 2];
            let timing = DeviceTiming {
                device_rate: rate,
                callback_monotonic_ns: 1_000_000_000,
                output_latency_samples: latency,
            };
            reader.render(&mut output, 2, timing, &clock, |x| x);
            let state = clock.try_snapshot().ok_or("valid snapshot")?;
            let span = i128::from(valid.saturating_add(latency));
            let period =
                u64::try_from((span * 1_000_000_000 + i128::from(rate) - 1) / i128::from(rate))?;
            assert_eq!(state.callback_period_ns, period, "{rate} Hz / {latency}");
            let expected =
                1_000_000 + i64::try_from(i128::from(valid) * 1_000_000 / i128::from(rate))?;
            assert_eq!(
                state.playhead_us(timing.callback_monotonic_ns + period),
                expected
            );

            let silence_timing = DeviceTiming {
                callback_monotonic_ns: timing.callback_monotonic_ns + period,
                ..timing
            };
            reader.render(&mut output, 2, silence_timing, &clock, |x| x);
            let drained = clock.try_snapshot().ok_or("drained snapshot")?;
            let silence_period = u64::try_from(
                (i128::from(latency) * 1_000_000_000 + i128::from(rate) - 1) / i128::from(rate),
            )?;
            assert_eq!(drained.callback_period_ns, silence_period);
            assert_eq!(
                drained.playhead_us(drained.callback_monotonic_ns + silence_period),
                expected
            );
            assert_eq!(
                drained.playhead_us(
                    drained
                        .callback_monotonic_ns
                        .saturating_add(silence_period)
                        .saturating_add(1_000_000_000)
                ),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn underrun_recovery_holds_tail_and_resumes_without_rewind()
    -> Result<(), Box<dyn std::error::Error>> {
        let frames = 500_usize;
        let (mut writer, mut reader) = device_audio_ring(2_048)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        let left = vec![0.5_f32; frames];
        let right = vec![0.25_f32; frames];
        assert_eq!(writer.push_planar(&left, &right), frames);
        let mut output = vec![0.0_f32; frames * 2];
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 500,
        };
        reader.render(&mut output, 2, timing, &clock, |x| x);
        let tail_us = 1_500_000;

        let silence_time = timing.callback_monotonic_ns + 1_000_000_000;
        let silence_timing = DeviceTiming {
            callback_monotonic_ns: silence_time,
            ..timing
        };
        reader.render(&mut output, 2, silence_timing, &clock, |x| x);
        let drained = clock.try_snapshot().ok_or("drained snapshot")?;
        assert_eq!(drained.heard_floor_samples, 500);
        assert_eq!(drained.playhead_us(silence_time), tail_us);

        assert_eq!(writer.push_planar(&left, &right), frames);
        let recovery_time = silence_time + 500_000_000;
        let recovery_timing = DeviceTiming {
            callback_monotonic_ns: recovery_time,
            ..timing
        };
        reader.render(&mut output, 2, recovery_timing, &clock, |x| x);
        let recovered = clock.try_snapshot().ok_or("recovered snapshot")?;
        assert_eq!(recovered.played_samples, 500);
        assert_eq!(recovered.heard_floor_samples, 500);
        assert_eq!(recovered.callback_period_ns, 1_000_000_000);
        assert_eq!(recovered.playhead_us(recovery_time), tail_us);
        assert_eq!(recovered.playhead_us(recovery_time + 500_000_000), tail_us);
        assert_eq!(
            recovered.playhead_us(recovery_time + 1_000_000_000),
            2_000_000
        );
        Ok(())
    }

    #[test]
    fn new_anchor_resets_drain_reference_and_heard_floor() -> Result<(), Box<dyn std::error::Error>>
    {
        let (mut writer, mut reader) = device_audio_ring(16)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.5, 0.0], &[0.25, 0.0]), 2);
        let mut output = [0.0_f32; 4];
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 5,
        };
        reader.render(&mut output, 2, timing, &clock, |x| x);

        assert!(writer.try_set_anchor(2_000_000, ShuttleRate::NORMAL));
        let next = DeviceTiming {
            callback_monotonic_ns: 2_000_000_000,
            ..timing
        };
        reader.render(&mut output, 2, next, &clock, |x| x);
        let state = clock.try_snapshot().ok_or("anchor snapshot")?;
        assert_eq!(state.anchor_timeline_us, 2_000_000);
        assert_eq!(state.anchor_samples, 2);
        assert_eq!(state.played_samples, 2);
        assert_eq!(state.heard_floor_samples, 0);
        assert_eq!(state.callback_monotonic_ns, next.callback_monotonic_ns);
        assert_eq!(state.callback_period_ns, 5_000_000);
        assert_eq!(state.playhead_us(2_100_000_000), 2_000_000);
        Ok(())
    }

    #[test]
    fn seek_discards_stale_samples_and_routes_mono() -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor(0, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.4; 4], &[0.4; 4]), 4);
        let reverse = ShuttleRate::new(-2, 1).ok_or("reverse speed")?;
        assert!(writer.try_set_anchor(8_000_000, reverse));
        assert_eq!(writer.push_planar(&[0.5; 2], &[0.25; 2]), 2);
        let mut out = [9.0; 3];
        let timing = DeviceTiming {
            device_rate: 1000,
            ..DeviceTiming::default()
        };
        reader.render(&mut out, 1, timing, &clock, |x| x);
        assert_eq!(out, [0.375, 0.375, 0.0]);
        let state = clock.try_snapshot().ok_or("seek snapshot")?;
        assert_eq!(state.playhead_us(2_000_000), 7_996_000);
        Ok(())
    }

    #[test]
    fn local_generations_are_distinguished_by_writer_ids_and_session_tags()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer_one, mut reader_one) = device_audio_ring(8)?;
        let (mut writer_two, mut reader_two) = device_audio_ring(8)?;
        assert!(writer_one.try_set_anchor_tagged(1_000_000, ShuttleRate::NORMAL, 11, 21));
        assert!(writer_two.try_set_anchor_tagged(2_000_000, ShuttleRate::NORMAL, 12, 22));
        assert_eq!(writer_one.generation(), 1);
        assert_eq!(writer_two.generation(), 1);
        assert_ne!(writer_one.writer_id(), writer_two.writer_id());
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 0,
        };
        let mut output = [0.0_f32; 2];
        reader_one.render(&mut output, 1, timing, &clock, |sample| sample);
        let first = clock.try_snapshot_full().ok_or("first snapshot")?;
        assert_eq!(first.session_id, 11);
        assert_eq!(first.command_id, 21);
        assert_eq!(first.writer_id, writer_one.writer_id());
        assert_eq!(first.anchor_generation, 1);
        reader_two.render(&mut output, 1, timing, &clock, |sample| sample);
        let second = clock.try_snapshot_full().ok_or("second snapshot")?;
        assert_eq!(second.session_id, 12);
        assert_eq!(second.command_id, 22);
        assert_eq!(second.writer_id, writer_two.writer_id());
        // Generation is local to each new writer: both are 1, but the coherent snapshot
        // carries session/command/writer metadata to reject the previous writer's state.
        assert_eq!(second.anchor_generation, 1);
        assert_ne!(first.writer_id, second.writer_id);
        Ok(())
    }
}
