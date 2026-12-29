//! Wait-free handoff from the audio worker to a device callback.

use std::sync::Arc;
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

fn fade_frames(rate: u32) -> u32 {
    let frames = (u64::from(rate).saturating_mul(5).saturating_add(999)) / 1_000;
    frames.clamp(1, u64::from(u32::MAX)) as u32
}

#[derive(Clone, Copy)]
struct Anchor {
    generation: u64,
    time_us: TimeUs,
    speed: ShuttleRate,
    session_id: u64,
    command_id: u64,
    armed: bool,
    token: u64,
}

#[derive(Clone, Copy)]
enum Control {
    Anchor(Anchor),
    StartArmed { generation: u64, token: u64 },
    EndOfStream,
    TestTone(bool),
}

#[derive(Clone, Copy)]
struct Frame {
    generation: u64,
    channels: [f32; 2],
}

/// Producer used by the mixing thread; payload remains stereo until device output.
pub struct AudioDeviceWriter {
    underruns: Arc<AtomicU64>,
    controls: Producer<Control>,
    samples: Producer<Frame>,
    generation: u64,
    writer_id: u64,
    armed_token: Option<u64>,
}

/// Callback-owned endpoints; work per invocation is bounded.
pub struct AudioDeviceReader {
    pub(crate) telemetry: Option<Arc<kerframe_core::telemetry::TelemetryStore>>,
    last_fill: Option<u16>,
    capacity: usize,
    underruns: Arc<AtomicU64>,
    controls: Consumer<Control>,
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
    armed: bool,
    fade_out_remaining: u32,
    fade_out_total: u32,
    fade_out_start: [f32; 2],
    fade_in_remaining: u32,
    fade_in_total: u32,
    last_output: [f32; 2],
    end_of_stream: bool,
    test_tone: bool,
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
    let underruns = Arc::new(AtomicU64::new(0));
    let writer_id = NEXT_WRITER_ID.fetch_add(1, Ordering::Relaxed);
    Ok((
        AudioDeviceWriter {
            underruns: Arc::clone(&underruns),
            controls: control_tx,
            samples: sample_tx,
            generation: 0,
            writer_id,
            armed_token: None,
        },
        AudioDeviceReader {
            telemetry: None,
            last_fill: None,
            capacity: capacity_frames,
            underruns,
            controls: control_rx,
            samples: sample_rx,
            writer_id,
            anchor: Anchor {
                generation: 0,
                time_us: 0,
                speed: ShuttleRate::PAUSED,
                session_id: 0,
                command_id: 0,
                armed: false,
                token: 0,
            },
            anchor_samples: 0,
            played_samples: 0,
            heard_floor: 0,
            pending: None,
            last_valid_end_ns: 0,
            has_valid_clock: false,
            last_published: None,
            armed: false,
            fade_out_remaining: 0,
            fade_out_total: 0,
            fade_out_start: [0.0; 2],
            fade_in_remaining: 0,
            fade_in_total: 0,
            last_output: [0.0; 2],
            end_of_stream: false,
            test_tone: false,
        },
    ))
}

impl AudioDeviceWriter {
    /// Drains the callback counter once per reporting interval.
    pub fn take_underruns(&self) -> u64 {
        self.underruns.swap(0, Ordering::Relaxed)
    }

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
        self.push_anchor(time_us, speed, session_id, command_id, false, 0)
    }

    /// Queues a preroll gate anchor. The callback drops stale frames, fades out any current
    /// output, keeps the new samples queued and publishes a frozen clock at `time_us` until
    /// [`Self::try_start_armed`] opens the gate for the matching token.
    pub(crate) fn try_arm_tagged(
        &mut self,
        time_us: TimeUs,
        speed: ShuttleRate,
        session_id: u64,
        command_id: u64,
        token: u64,
    ) -> bool {
        if token == 0 || !self.push_anchor(time_us, speed, session_id, command_id, true, token) {
            return false;
        }
        self.armed_token = Some(token);
        true
    }

    pub(crate) fn try_start_armed(&mut self, token: u64) -> bool {
        if self.armed_token != Some(token) {
            return false;
        }
        let control = Control::StartArmed {
            generation: self.generation,
            token,
        };
        if self.controls.push(control).is_err() {
            return false;
        }
        self.armed_token = None;
        true
    }

    /// Marks the current generation as fully supplied; later callbacks drain queued frames
    /// as authored silence instead of counting an underrun. The next anchor clears the mark.
    pub(crate) fn try_end_of_stream(&mut self) -> bool {
        self.controls.push(Control::EndOfStream).is_ok()
    }

    /// Enables or disables calibration tone playback through the same device callback.
    pub fn try_set_test_tone(&mut self, enabled: bool) -> bool {
        self.controls.push(Control::TestTone(enabled)).is_ok()
    }

    fn push_anchor(
        &mut self,
        time_us: TimeUs,
        speed: ShuttleRate,
        session_id: u64,
        command_id: u64,
        armed: bool,
        token: u64,
    ) -> bool {
        let generation = self.generation.wrapping_add(1);
        let anchor = Anchor {
            generation,
            time_us: time_us.max(0),
            speed,
            session_id,
            command_id,
            armed,
            token,
        };
        if self.controls.push(Control::Anchor(anchor)).is_err() {
            return false;
        }
        self.generation = generation;
        self.armed_token = None;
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

fn write_output<T: Copy>(
    samples: &mut [T],
    channels: usize,
    left: f32,
    right: f32,
    convert: &impl Fn(f32) -> T,
) {
    if channels == 1 {
        samples[0] = convert(0.5 * left + 0.5 * right);
    } else {
        samples[0] = convert(left);
        samples[1] = convert(right);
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
    pub(crate) fn report_fill(&mut self, us: u64) {
        if let Some(t) = &self.telemetry {
            let fill = (self.samples.slots() * 1000 / self.capacity) as u16;
            t.report_output(
                us,
                (self.last_fill.replace(fill) != Some(fill)).then_some(fill),
            );
        }
    }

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
        self.apply_controls(timing.device_rate);
        output.fill(convert(0.0));
        let first = self.played_samples;
        let previous_heard = self.last_published.map_or(0, |state| {
            u64::try_from(
                state
                    .heard_since_anchor_samples(timing.callback_monotonic_ns)
                    .max(0),
            )
            .unwrap_or(u64::MAX)
        });
        if channels > 0 {
            self.fill_blocks(output, channels, &convert);
        }
        self.publish_clock(timing, clock, first, previous_heard);
    }

    fn apply_controls(&mut self, device_rate: u32) {
        let mut previous_was_active = !self.armed
            && self.anchor.speed != ShuttleRate::PAUSED
            && (self.played_samples > self.anchor_samples || self.has_valid_clock);
        for _ in 0..CONTROL_SLOTS {
            let Ok(control) = self.controls.pop() else {
                break;
            };
            match control {
                Control::Anchor(anchor) => {
                    self.install_anchor(anchor, device_rate, previous_was_active);
                    previous_was_active = false;
                }
                Control::EndOfStream => self.end_of_stream = true,
                Control::TestTone(enabled) => self.test_tone = enabled,
                Control::StartArmed { generation, token } => {
                    self.open_armed(device_rate, generation, token);
                }
            }
        }
    }

    fn install_anchor(&mut self, anchor: Anchor, device_rate: u32, previous_was_active: bool) {
        self.end_of_stream = false;
        let new_is_gated = anchor.armed || anchor.speed == ShuttleRate::PAUSED;
        if previous_was_active && new_is_gated {
            let frames = fade_frames(device_rate);
            self.fade_out_total = frames;
            self.fade_out_remaining = frames;
            self.fade_out_start = self.last_output;
        } else {
            self.fade_out_total = 0;
            self.fade_out_remaining = 0;
        }
        self.fade_in_total = 0;
        self.fade_in_remaining = 0;
        self.anchor = anchor;
        self.armed = anchor.armed;
        self.anchor_samples = self.played_samples;
        self.heard_floor = 0;
        self.last_valid_end_ns = 0;
        self.has_valid_clock = false;
        self.last_published = None;
    }

    fn open_armed(&mut self, device_rate: u32, generation: u64, token: u64) {
        if self.armed && self.anchor.generation == generation && self.anchor.token == token {
            self.armed = false;
            self.anchor_samples = self.played_samples;
            self.heard_floor = 0;
            self.last_valid_end_ns = 0;
            self.has_valid_clock = false;
            self.last_published = None;
            self.fade_out_total = 0;
            self.fade_out_remaining = 0;
            let frames = fade_frames(device_rate);
            self.fade_in_total = frames;
            self.fade_in_remaining = frames;
        }
    }

    fn fill_blocks<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        convert: &impl Fn(f32) -> T,
    ) {
        let mut drop_budget = MAX_EXTRA_DROPS_PER_CALLBACK;
        if self.test_tone {
            self.fill_test_tone(output, channels, convert);
        } else if self.fade_out_remaining > 0 {
            self.fill_fade_out(output, channels, convert);
        } else if self.armed {
            self.drop_stale(&mut drop_budget);
            self.last_output = [0.0, 0.0];
        } else if self.anchor.speed != ShuttleRate::PAUSED {
            self.fill_playing(output, channels, convert);
        } else {
            self.drop_stale(&mut drop_budget);
            self.last_output = [0.0, 0.0];
        }
    }

    fn fill_test_tone<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        convert: &impl Fn(f32) -> T,
    ) {
        for samples in output.chunks_exact_mut(channels) {
            let Some(frame) = self.next_frame() else {
                break;
            };
            if frame.generation < self.anchor.generation {
                continue;
            }
            let [left, right] = frame.channels;
            self.last_output = [left, right];
            write_output(samples, channels, left, right, convert);
        }
    }

    fn fill_fade_out<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        convert: &impl Fn(f32) -> T,
    ) {
        let mut drop_budget = MAX_EXTRA_DROPS_PER_CALLBACK;
        self.drop_stale(&mut drop_budget);
        let mut emitted = 0usize;
        for samples in output.chunks_exact_mut(channels) {
            if self.fade_out_remaining == 0 {
                break;
            }
            let factor = self.fade_out_remaining as f32 / self.fade_out_total.max(1) as f32;
            self.fade_out_remaining -= 1;
            let left = self.fade_out_start[0] * factor;
            let right = self.fade_out_start[1] * factor;
            write_output(samples, channels, left, right, convert);
            self.last_output = [left, right];
            emitted += 1;
        }
        if (emitted == 0 || self.fade_out_remaining == 0) && emitted < output.len() / channels {
            self.last_output = [0.0, 0.0];
        }
    }

    fn fill_playing<T: Copy>(
        &mut self,
        output: &mut [T],
        channels: usize,
        convert: &impl Fn(f32) -> T,
    ) {
        let mut drop_budget = MAX_EXTRA_DROPS_PER_CALLBACK;
        self.drop_stale(&mut drop_budget);
        let mut completed = true;
        for samples in output.chunks_exact_mut(channels) {
            let Some(frame) = self.next_frame() else {
                if !self.end_of_stream {
                    self.underruns.fetch_add(1, Ordering::Relaxed);
                    if let Some(t) = &self.telemetry {
                        t.underrun()
                    }
                }
                completed = false;
                break;
            };
            if frame.generation > self.anchor.generation {
                self.pending = Some(frame);
                completed = false;
                break;
            }
            if frame.generation < self.anchor.generation {
                completed = false;
                break;
            }
            let mut left = frame.channels[0];
            let mut right = frame.channels[1];
            if self.fade_in_remaining > 0 {
                let total = self.fade_in_total.max(1);
                let elapsed = total.saturating_sub(self.fade_in_remaining);
                let factor = elapsed as f32 / total as f32;
                self.fade_in_remaining -= 1;
                left *= factor;
                right *= factor;
            }
            self.last_output = [left, right];
            write_output(samples, channels, left, right, convert);
            self.played_samples = self.played_samples.saturating_add(1);
        }
        if !completed {
            self.last_output = [0.0, 0.0];
        }
    }

    fn publish_clock(
        &mut self,
        timing: DeviceTiming,
        clock: &ClockSeqlock,
        first: u64,
        previous_heard: u64,
    ) {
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
        let published_speed = if self.armed {
            ShuttleRate::PAUSED
        } else {
            self.anchor.speed
        };
        let state = ClockState {
            anchor_timeline_us: self.anchor.time_us,
            anchor_samples: self.anchor_samples,
            played_samples,
            heard_floor_samples: self.heard_floor,
            callback_monotonic_ns,
            output_latency_samples: timing.output_latency_samples,
            device_rate: timing.device_rate,
            speed: published_speed,
            callback_period_ns: period_ns,
        };
        if clock.try_publish_tagged(
            state,
            ClockTag {
                session_id: self.anchor.session_id,
                command_id: self.anchor.command_id,
                writer_id: self.writer_id,
                anchor_generation: self.anchor.generation,
            },
        ) {
            self.last_published = Some(state);
        }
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
    use super::{ClockTag, DeviceTiming, device_audio_ring};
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
        assert_eq!(writer.take_underruns(), 2);
        assert_eq!(writer.take_underruns(), 0);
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
    fn suspended_pause_blocks_stale_callback_publication_and_last_published()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        assert!(writer.try_set_anchor_tagged(1_000_000, ShuttleRate::NORMAL, 5, 1));
        assert_eq!(writer.push_planar(&[0.5, 0.5], &[0.5, 0.5]), 2);
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 0,
        };
        let mut out = [0.0; 8];
        reader.render(&mut out, 2, timing, &clock, |x| x);
        let published = reader.last_published.ok_or("published state")?;
        let playing = clock.try_snapshot().ok_or("playing snapshot")?;
        assert_eq!(playing.anchor_timeline_us, 1_000_000);
        assert_eq!(playing.speed, ShuttleRate::NORMAL);

        clock.publish_paused_tagged(
            ClockState {
                anchor_timeline_us: 500_000,
                ..ClockState::STOPPED
            },
            ClockTag {
                session_id: 5,
                command_id: 2,
                ..ClockTag::default()
            },
        );
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(reader.last_published, Some(published));
        assert_eq!(
            clock
                .try_snapshot()
                .ok_or("paused snapshot")?
                .anchor_timeline_us,
            500_000
        );

        assert!(writer.try_set_anchor_tagged(500_000, ShuttleRate::PAUSED, 5, 2));
        clock.grant_publisher(writer.writer_id(), writer.generation());
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_ne!(reader.last_published, Some(published));
        let paused = clock.try_snapshot_full().ok_or("granted snapshot")?;
        assert_eq!(paused.state.anchor_timeline_us, 500_000);
        assert_eq!(paused.state.speed, ShuttleRate::PAUSED);
        assert_eq!(paused.anchor_generation, 2);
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

    struct StereoRig {
        writer: super::AudioDeviceWriter,
        reader: super::AudioDeviceReader,
        clock: ClockSeqlock,
        timing: DeviceTiming,
    }

    fn stereo_rig(capacity: usize) -> Result<StereoRig, Box<dyn std::error::Error>> {
        let (writer, reader) = device_audio_ring(capacity)?;
        Ok(StereoRig {
            writer,
            reader,
            clock: ClockSeqlock::new(ClockState::STOPPED),
            timing: DeviceTiming {
                device_rate: 1000,
                callback_monotonic_ns: 1_000_000_000,
                output_latency_samples: 0,
            },
        })
    }

    fn prime_armed_preroll(rig: &mut StereoRig) -> Result<(), Box<dyn std::error::Error>> {
        assert!(
            rig.writer
                .try_set_anchor_tagged(1_000_000, ShuttleRate::NORMAL, 7, 3)
        );
        assert_eq!(rig.writer.push_planar(&[0.8; 4], &[0.4; 4]), 4);
        let mut old = [9.0_f32; 8];
        rig.reader
            .render(&mut old, 2, rig.timing, &rig.clock, |x| x);
        assert_eq!(rig.writer.push_planar(&[0.6; 8], &[0.3; 8]), 8);
        assert!(
            rig.writer
                .try_arm_tagged(5_000_000, ShuttleRate::NORMAL, 7, 4, 11)
        );
        assert_eq!(rig.writer.push_planar(&[0.5; 8], &[0.25; 8]), 8);
        assert!(
            !rig.writer.try_start_armed(10),
            "stale token must not open gate"
        );
        Ok(())
    }

    #[test]
    fn armed_preroll_discards_stale_audio_holds_clock_and_ramps_open()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut rig = stereo_rig(64)?;
        assert!(
            rig.writer
                .try_set_anchor_tagged(1_000_000, ShuttleRate::NORMAL, 7, 3)
        );
        assert_eq!(rig.writer.push_planar(&[0.8; 4], &[0.4; 4]), 4);
        let mut old = [9.0_f32; 8];
        rig.reader
            .render(&mut old, 2, rig.timing, &rig.clock, |x| x);
        assert!((old[0] - 0.8).abs() < 1e-6);
        assert!((old[1] - 0.4).abs() < 1e-6);
        let playing = rig.clock.try_snapshot_full().ok_or("old snapshot")?;
        assert_eq!(playing.state.speed, ShuttleRate::NORMAL);
        assert_eq!(playing.command_id, 3);

        assert_eq!(rig.writer.push_planar(&[0.6; 8], &[0.3; 8]), 8);
        assert!(
            rig.writer
                .try_arm_tagged(5_000_000, ShuttleRate::NORMAL, 7, 4, 11)
        );
        assert_eq!(rig.writer.push_planar(&[0.5; 8], &[0.25; 8]), 8);
        assert!(
            !rig.writer.try_start_armed(10),
            "stale token must not open gate"
        );

        let mut armed_out = [9.0_f32; 24];
        rig.reader.render(
            &mut armed_out,
            2,
            DeviceTiming {
                callback_monotonic_ns: 2_000_000_000,
                ..rig.timing
            },
            &rig.clock,
            |x| x,
        );
        assert!((armed_out[0] - 0.8).abs() < 1e-6);
        assert!(armed_out[2] < armed_out[0] && armed_out[2] > 0.0);
        for frame in 5..12 {
            assert_eq!(armed_out[frame * 2], 0.0, "armed gate holds silence");
            assert_eq!(armed_out[frame * 2 + 1], 0.0);
        }
        let armed = rig.clock.try_snapshot_full().ok_or("armed snapshot")?;
        assert_eq!(armed.command_id, 4);
        assert_eq!(armed.anchor_generation, 2);
        assert_eq!(armed.state.speed, ShuttleRate::PAUSED);
        assert_eq!(armed.state.anchor_timeline_us, 5_000_000);
        assert_eq!(armed.state.playhead_us(9_000_000_000), 5_000_000);
        assert_eq!(armed.state.played_samples, 4);

        let mut idle = [9.0_f32; 8];
        rig.reader.render(
            &mut idle,
            2,
            DeviceTiming {
                callback_monotonic_ns: 2_010_000_000,
                ..rig.timing
            },
            &rig.clock,
            |x| x,
        );
        assert_eq!(idle, [0.0; 8]);
        Ok(())
    }

    #[test]
    fn start_armed_opens_gate_with_fade_in_and_resumes_clock()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut rig = stereo_rig(64)?;
        prime_armed_preroll(&mut rig)?;
        let mut armed_out = [9.0_f32; 24];
        rig.reader.render(
            &mut armed_out,
            2,
            DeviceTiming {
                callback_monotonic_ns: 2_000_000_000,
                ..rig.timing
            },
            &rig.clock,
            |x| x,
        );

        assert!(rig.writer.try_start_armed(11));
        let mut open = [9.0_f32; 16];
        rig.reader.render(
            &mut open,
            2,
            DeviceTiming {
                callback_monotonic_ns: 3_000_000_000,
                ..rig.timing
            },
            &rig.clock,
            |x| x,
        );
        assert_eq!(open[0], 0.0);
        for frame in 1..5 {
            let factor = frame as f32 / 5.0;
            assert!((open[frame * 2] - 0.5 * factor).abs() < 1e-6);
            assert!((open[frame * 2 + 1] - 0.25 * factor).abs() < 1e-6);
        }
        for frame in 5..8 {
            assert!((open[frame * 2] - 0.5).abs() < 1e-6);
            assert!((open[frame * 2 + 1] - 0.25).abs() < 1e-6);
        }
        let resumed = rig.clock.try_snapshot_full().ok_or("resumed snapshot")?;
        assert_eq!(resumed.command_id, 4);
        assert_eq!(resumed.state.speed, ShuttleRate::NORMAL);
        assert_eq!(resumed.state.anchor_timeline_us, 5_000_000);
        assert_eq!(resumed.state.playhead_us(3_008_000_000), 5_008_000);
        assert_eq!(resumed.state.played_samples, 4);
        assert_eq!(resumed.state.callback_period_ns, 8_000_000);
        Ok(())
    }

    #[test]
    fn newer_arm_invalidates_previous_start_token() -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, _reader) = device_audio_ring(64)?;
        assert!(writer.try_arm_tagged(5_000_000, ShuttleRate::NORMAL, 7, 4, 11));
        assert!(writer.try_arm_tagged(9_000_000, ShuttleRate::NORMAL, 7, 5, 12));
        assert!(!writer.try_start_armed(11));
        assert!(writer.try_start_armed(12));
        Ok(())
    }

    #[test]
    fn end_of_stream_drains_queued_tail_without_counting_underruns()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(8)?;
        let t = std::sync::Arc::new(kerframe_core::telemetry::TelemetryStore::default());
        reader.telemetry = Some(std::sync::Arc::clone(&t));
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 0,
        };
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.5, 0.5], &[0.25, 0.25]), 2);
        reader.report_fill(1250);
        let a = t.snapshot().audio;
        assert_eq!(a.rtrb_fill_permille, 250);
        assert_eq!(a.output_latency_ms, 1.25);
        assert!(writer.try_end_of_stream());
        let mut out = [9.0_f32; 8];
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(out[..4], [0.5, 0.25, 0.5, 0.25]);
        assert_eq!(out[4..], [0.0; 4]);
        assert_eq!(writer.take_underruns(), 0);
        assert_eq!(t.snapshot().audio.underruns, 0);

        assert!(writer.try_set_anchor(2_000_000, ShuttleRate::NORMAL));
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(out, [0.0; 8]);
        assert_eq!(writer.take_underruns(), 1);
        assert_eq!(t.snapshot().audio.underruns, 1);
        Ok(())
    }

    #[test]
    fn pause_anchor_followed_by_end_marker_drains_without_underruns()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut writer, mut reader) = device_audio_ring(16)?;
        let clock = ClockSeqlock::new(ClockState::STOPPED);
        let timing = DeviceTiming {
            device_rate: 1000,
            callback_monotonic_ns: 1_000_000_000,
            output_latency_samples: 0,
        };
        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        assert_eq!(writer.push_planar(&[0.5; 4], &[0.25; 4]), 4);
        let mut out = [9.0_f32; 8];
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(writer.take_underruns(), 0);

        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::PAUSED));
        assert!(writer.try_end_of_stream());
        reader.render(&mut out, 2, timing, &clock, |x| x);
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(writer.take_underruns(), 0);

        assert!(writer.try_set_anchor(1_000_000, ShuttleRate::NORMAL));
        reader.render(&mut out, 2, timing, &clock, |x| x);
        assert_eq!(writer.take_underruns(), 1);
        Ok(())
    }
}
