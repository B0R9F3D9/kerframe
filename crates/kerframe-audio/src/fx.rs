//! Stateful stereo processing and sample-exact compensation delays.

use std::collections::VecDeque;

use crate::{AudioError, finite};
use kerframe_core::{AudioEffect, Ducking};

const FIR_HALF: usize = 8;
const FIR_TAPS: usize = 2 * FIR_HALF;
const PHASES: usize = 3;
const DENORMAL_FLOOR: f32 = 1e-20;
const ENVELOPE_HOLD_MS: u64 = 10;
const GATE_HYSTERESIS_DB: f32 = 3.0;

pub(crate) struct DelayLine {
    slots: Vec<[f32; 2]>,
    cursor: usize,
}

impl DelayLine {
    pub(crate) fn new(frames: usize) -> Result<Self, AudioError> {
        let mut slots = Vec::new();
        slots.try_reserve_exact(frames)?;
        slots.resize(frames, [0.0; 2]);
        Ok(Self { slots, cursor: 0 })
    }

    pub(crate) fn apply(&mut self, input: [f32; 2]) -> [f32; 2] {
        let Some(slot) = self.slots.get_mut(self.cursor) else {
            return input;
        };
        let prior = std::mem::replace(slot, input);
        self.cursor += 1;
        if self.cursor == self.slots.len() {
            self.cursor = 0;
        }
        prior
    }

    pub(crate) fn latency(&self) -> usize {
        self.slots.len()
    }
}

pub(crate) struct EffectChain {
    stages: Vec<Stage>,
}

enum Stage {
    Eq(Equalizer),
    Dynamics(Dynamics),
    TruePeak(Box<TruePeakLimiter>),
}

impl EffectChain {
    pub(crate) fn new(effects: &[AudioEffect], rate: u32) -> Result<Self, AudioError> {
        if !effects.is_empty() && !(1000..=384_000).contains(&rate) {
            return Err(AudioError::InvalidPcm("unsupported DSP sample rate"));
        }
        let mut stages = Vec::new();
        stages.try_reserve_exact(effects.len())?;
        for effect in effects {
            let stage = match *effect {
                AudioEffect::Eq3Band {
                    low_db,
                    mid_db,
                    high_db,
                } => Stage::Eq(Equalizer::new(rate, [low_db, mid_db, high_db])),
                AudioEffect::Compressor {
                    threshold_db,
                    ratio,
                    attack_ms,
                    release_ms,
                } => Stage::Dynamics(Dynamics::new(
                    rate,
                    threshold_db,
                    Mode::Compress {
                        exponent: 1.0 - ratio.recip(),
                    },
                    attack_ms,
                    release_ms,
                )),
                AudioEffect::NoiseGate {
                    threshold_db,
                    reduction_db,
                    attack_ms,
                    release_ms,
                } => Stage::Dynamics(Dynamics::new(
                    rate,
                    threshold_db,
                    Mode::Gate {
                        open: db_gain(threshold_db),
                        close: db_gain(threshold_db) * db_gain(-GATE_HYSTERESIS_DB),
                        closed_gain: db_gain(-reduction_db),
                    },
                    attack_ms,
                    release_ms,
                )),
                AudioEffect::PeakLimiter {
                    ceiling_dbfs,
                    release_ms,
                    lookahead_ms: 0,
                } => Stage::Dynamics(Dynamics::new(
                    rate,
                    ceiling_dbfs,
                    Mode::Limit,
                    0.0,
                    release_ms,
                )),
                AudioEffect::PeakLimiter {
                    ceiling_dbfs,
                    release_ms,
                    lookahead_ms,
                } => Stage::TruePeak(Box::new(TruePeakLimiter::new(
                    rate,
                    ceiling_dbfs,
                    lookahead_ms,
                    release_ms,
                )?)),
            };
            stages.push(stage);
        }
        Ok(Self { stages })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    pub(crate) fn latency_samples(&self) -> usize {
        self.stages
            .iter()
            .map(|stage| match stage {
                Stage::TruePeak(limiter) => limiter.latency_samples(),
                _ => 0,
            })
            .sum()
    }

    pub(crate) fn process(&mut self, mut pcm: [f32; 2]) -> [f32; 2] {
        for stage in &mut self.stages {
            pcm = match stage {
                Stage::Eq(eq) => eq.process(pcm),
                Stage::Dynamics(dynamics) => dynamics.apply(pcm, peak(pcm)),
                Stage::TruePeak(limiter) => limiter.process(pcm),
            };
        }
        pcm.map(finite)
    }
}

#[inline]
fn flush_small(value: f32) -> f32 {
    if value.abs() < DENORMAL_FLOOR {
        0.0
    } else if value.is_finite() {
        value
    } else {
        0.0
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    const fn unity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn normalized(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        if a0 == 0.0 || !a0.is_finite() {
            return Self::unity();
        }
        Self {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let output = self.b0 * input + self.z1;
        self.z1 = flush_small(self.b1 * input - self.a1 * output + self.z2);
        self.z2 = flush_small(self.b2 * input - self.a2 * output);
        flush_small(output)
    }
}

fn low_shelf(rate: f32, hz: f32, db: f32) -> Biquad {
    if db == 0.0 {
        return Biquad::unity();
    }
    let a = 10.0_f64.powf(f64::from(db) / 40.0);
    let w0 = std::f64::consts::TAU * f64::from(hz) / f64::from(rate);
    let cos = w0.cos();
    let sin = w0.sin();
    let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
    let sqrt_a = a.sqrt();
    let two_sqrt_a_alpha = 2.0 * sqrt_a * alpha;
    let b0 = a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha);
    let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos);
    let b2 = a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha);
    let a0 = (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha;
    let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos);
    let a2 = (a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha;
    Biquad::normalized(b0, b1, b2, a0, a1, a2)
}

fn peaking(rate: f32, hz: f32, db: f32, q: f32) -> Biquad {
    if db == 0.0 {
        return Biquad::unity();
    }
    let a = 10.0_f64.powf(f64::from(db) / 40.0);
    let w0 = std::f64::consts::TAU * f64::from(hz) / f64::from(rate);
    let cos = w0.cos();
    let alpha = w0.sin() / (2.0 * f64::from(q));
    let b0 = 1.0 + alpha * a;
    let b1 = -2.0 * cos;
    let b2 = 1.0 - alpha * a;
    let a0 = 1.0 + alpha / a;
    let a1 = -2.0 * cos;
    let a2 = 1.0 - alpha / a;
    Biquad::normalized(b0, b1, b2, a0, a1, a2)
}

fn high_shelf(rate: f32, hz: f32, db: f32) -> Biquad {
    if db == 0.0 {
        return Biquad::unity();
    }
    let a = 10.0_f64.powf(f64::from(db) / 40.0);
    let w0 = std::f64::consts::TAU * f64::from(hz) / f64::from(rate);
    let cos = w0.cos();
    let sin = w0.sin();
    let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
    let sqrt_a = a.sqrt();
    let two_sqrt_a_alpha = 2.0 * sqrt_a * alpha;
    let b0 = a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha);
    let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos);
    let b2 = a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha);
    let a0 = (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha;
    let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos);
    let a2 = (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha;
    Biquad::normalized(b0, b1, b2, a0, a1, a2)
}

/// Three-band equalizer built from RBJ low-shelf, peaking and high-shelf biquads.
struct Equalizer {
    bank: [[Biquad; 3]; 2],
    flat: bool,
}

impl Equalizer {
    fn new(rate: u32, gains: [f32; 3]) -> Self {
        let rate = rate as f32;
        let nyquist_limit = rate * 0.45;
        let bands = [
            low_shelf(rate, 180.0_f32.min(nyquist_limit), gains[0]),
            peaking(rate, 1_000.0_f32.min(nyquist_limit), gains[1], 0.8),
            high_shelf(rate, 5_000.0_f32.min(nyquist_limit), gains[2]),
        ];
        Self {
            bank: [bands; 2],
            flat: gains == [0.0; 3],
        }
    }

    fn process(&mut self, input: [f32; 2]) -> [f32; 2] {
        if self.flat {
            return input;
        }
        let mut out = [0.0; 2];
        for (channel, sample) in input.into_iter().enumerate() {
            let band = &mut self.bank[channel];
            let low = band[0].process(sample);
            let mid = band[1].process(low);
            out[channel] = band[2].process(mid);
        }
        out
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Compress {
        exponent: f32,
    },
    Gate {
        open: f32,
        close: f32,
        closed_gain: f32,
    },
    Limit,
}

pub(crate) struct Dynamics {
    threshold: f32,
    mode: Mode,
    attack: f32,
    release: f32,
    gain: f32,
    envelope: f32,
    hold: usize,
    hold_samples: usize,
    gate_open: bool,
}

impl Dynamics {
    fn new(rate: u32, threshold_db: f32, mode: Mode, attack_ms: f32, release_ms: f32) -> Self {
        let closed_gain = match mode {
            Mode::Gate { closed_gain, .. } => closed_gain,
            _ => 1.0,
        };
        let hold_samples = usize::try_from((u64::from(rate) * ENVELOPE_HOLD_MS) / 1000)
            .unwrap_or(0)
            .max(1);
        Self {
            threshold: db_gain(threshold_db),
            mode,
            attack: coefficient(rate, attack_ms),
            release: coefficient(rate, release_ms),
            gain: closed_gain,
            envelope: 0.0,
            hold: 0,
            hold_samples,
            gate_open: false,
        }
    }

    pub(crate) fn ducking(rate: u32, duck: &Ducking) -> Self {
        Self::new(
            rate,
            duck.threshold_db,
            Mode::Compress {
                exponent: 1.0 - duck.ratio.recip(),
            },
            duck.attack_ms,
            duck.release_ms,
        )
    }

    fn update_envelope(&mut self, input: f32) -> f32 {
        if input > self.envelope {
            self.envelope = input;
            self.hold = self.hold_samples;
        } else if self.envelope > 0.0 && input >= self.envelope * 0.99 {
            self.hold = self.hold_samples;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            let decayed = input + self.release * (self.envelope - input);
            self.envelope = if (decayed - input).abs() < DENORMAL_FLOOR {
                input
            } else {
                decayed
            };
        }
        self.envelope
    }

    pub(crate) fn apply(&mut self, pcm: [f32; 2], from: f32) -> [f32; 2] {
        let instantaneous = if from.is_finite() { from.abs() } else { 0.0 };
        let level = match self.mode {
            Mode::Limit => instantaneous,
            Mode::Compress { .. } | Mode::Gate { .. } => self.update_envelope(instantaneous),
        };
        let target = match self.mode {
            Mode::Compress { exponent } => {
                if level > self.threshold {
                    (self.threshold / level).powf(exponent)
                } else {
                    1.0
                }
            }
            Mode::Gate {
                open,
                close,
                closed_gain,
            } => {
                if self.gate_open {
                    if level < close {
                        self.gate_open = false;
                    }
                } else if level >= open {
                    self.gate_open = true;
                }
                if self.gate_open { 1.0 } else { closed_gain }
            }
            Mode::Limit => {
                if instantaneous > self.threshold {
                    self.threshold / instantaneous
                } else {
                    1.0
                }
            }
        };
        let faster = match self.mode {
            Mode::Gate { .. } => target > self.gain,
            Mode::Compress { .. } | Mode::Limit => target < self.gain,
        };
        let alpha = if faster { self.attack } else { self.release };
        let next = target + alpha * (self.gain - target);
        self.gain = if (next - target).abs() < DENORMAL_FLOOR {
            target
        } else {
            next
        };
        [pcm[0] * self.gain, pcm[1] * self.gain]
    }
}

#[must_use]
pub(crate) fn peak([left, right]: [f32; 2]) -> f32 {
    left.abs().max(right.abs())
}

#[must_use]
pub(crate) fn db_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

fn coefficient(rate: u32, ms: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1000.0 / (ms * rate as f32)).exp()
    }
}

fn coefficient64(rate: u32, ms: f32) -> f64 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1000.0 / (f64::from(ms) * f64::from(rate))).exp()
    }
}

/// Linked, lookahead true-peak limiter. Fractional phases of a band-limited
/// reconstruction are evaluated before the corresponding base samples emerge.
pub(crate) struct TruePeakLimiter {
    filter: [[f32; FIR_TAPS]; PHASES],
    history: [[f32; 2]; 2 * FIR_TAPS],
    next: usize,
    limits: VecDeque<(i64, f64)>,
    requirements: Vec<f32>,
    frames: usize,
    delay: DelayLine,
    ceiling: f32,
    attack_slope: f64,
    release: f64,
    gain: f64,
}

impl TruePeakLimiter {
    pub(crate) fn new(
        rate: u32,
        ceiling_db: f32,
        lookahead_ms: u16,
        release_ms: f32,
    ) -> Result<Self, AudioError> {
        if !(1000..=384_000).contains(&rate) {
            return Err(AudioError::InvalidPcm("unsupported true peak sample rate"));
        }
        let look = (u64::from(rate) * u64::from(lookahead_ms)).div_ceil(1000) as usize;
        let mut filter = [[0.0; FIR_TAPS]; PHASES];
        for (phase, taps) in filter.iter_mut().enumerate() {
            for (i, coefficient) in taps.iter_mut().enumerate() {
                let centre = (FIR_HALF - 1) as f64 + (phase + 1) as f64 / 4.0;
                let x = i as f64 - centre;
                let sine = (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x);
                let angle = std::f64::consts::PI * x / FIR_HALF as f64;
                let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
                *coefficient = (sine * window) as f32;
            }
            let sum = taps.iter().sum::<f32>();
            for coefficient in taps {
                *coefficient /= sum;
            }
        }
        let mut limits = VecDeque::new();
        limits.try_reserve_exact(look + 2)?;
        let mut requirements = Vec::new();
        requirements.try_reserve_exact(look + 2)?;
        requirements.resize(look + 2, 1.0);
        Ok(Self {
            filter,
            history: [[0.0; 2]; 2 * FIR_TAPS],
            next: 0,
            limits,
            requirements,
            frames: 0,
            delay: DelayLine::new(look + FIR_HALF)?,
            ceiling: db_gain(ceiling_db),
            attack_slope: 1.0 / look.max(1) as f64,
            release: coefficient64(rate, release_ms),
            gain: 1.0,
        })
    }

    pub(crate) fn latency_samples(&self) -> usize {
        self.delay.latency()
    }

    pub(crate) fn process(&mut self, pcm: [f32; 2]) -> [f32; 2] {
        let slot = self.next;
        self.history[slot] = pcm;
        self.history[slot + FIR_TAPS] = pcm;
        self.next += 1;
        if self.next == FIR_TAPS {
            self.next = 0;
        }
        if self.frames >= FIR_HALF {
            let centred = (self.frames - FIR_HALF) as i64;
            let window = &self.history[self.next..self.next + FIR_TAPS];
            let mut max = peak(window[FIR_HALF - 1]);
            for filter in &self.filter {
                let mut acc = [0.0f32; 2];
                for ([x, y], &tap) in window.iter().zip(filter) {
                    acc[0] += x * tap;
                    acc[1] += y * tap;
                }
                max = max.max(peak(acc));
            }
            let required = if max > self.ceiling {
                f64::from(self.ceiling / max)
            } else {
                1.0
            };
            let index = (centred as usize) % self.requirements.len();
            self.requirements[index] = required as f32;
            let key = required + centred as f64 * self.attack_slope;
            while self
                .limits
                .back()
                .is_some_and(|(_, previous)| *previous >= key)
            {
                self.limits.pop_back();
            }
            self.limits.push_back((centred, key));
        }
        let [left, right] = self.delay.apply(pcm);
        let latency = self.delay.latency();
        if self.frames >= latency {
            let sample = (self.frames - latency) as i64;
            while self
                .limits
                .front()
                .is_some_and(|(center, _)| *center < sample)
            {
                self.limits.pop_front();
            }
            let future_bound = self
                .limits
                .front()
                .map_or(1.0, |(_, key)| *key - sample as f64 * self.attack_slope);
            let previous = if sample > 0 {
                let index = ((sample - 1) as usize) % self.requirements.len();
                f64::from(self.requirements[index])
            } else {
                1.0
            };
            let bound = future_bound.clamp(0.0, 1.0).min(previous.clamp(0.0, 1.0));
            let released = 1.0 + self.release * (self.gain - 1.0);
            self.gain = released.min(bound);
            if (1.0 - self.gain).abs() < 1e-20 {
                self.gain = 1.0;
            }
        }
        self.frames = self.frames.saturating_add(1);
        let gain = self.gain as f32;
        [left * gain, right * gain]
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioEffect, EffectChain, TruePeakLimiter, db_gain};
    use crate::AudioError;

    #[test]
    fn eq_flat_preserves_pcm_and_low_band_gain_settles() -> Result<(), AudioError> {
        let mut flat = EffectChain::new(
            &[AudioEffect::Eq3Band {
                low_db: 0.0,
                mid_db: 0.0,
                high_db: 0.0,
            }],
            48_000,
        )?;
        assert_eq!(flat.process([0.3, -0.3]), [0.3, -0.3]);
        let mut boost = EffectChain::new(
            &[AudioEffect::Eq3Band {
                low_db: 6.0,
                mid_db: 0.0,
                high_db: 0.0,
            }],
            48_000,
        )?;
        let mut output = [0.0; 2];
        for _ in 0..2048 {
            output = boost.process([0.1, -0.1]);
        }
        assert!((output[0] - 0.199_526).abs() < 3e-5, "output={}", output[0]);
        assert!((output[0] + output[1]).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn compressor_is_linked_and_tracks_attack_and_release() -> Result<(), AudioError> {
        let mut chain = EffectChain::new(
            &[AudioEffect::Compressor {
                threshold_db: -20.0,
                ratio: 2.0,
                attack_ms: 10.0,
                release_ms: 50.0,
            }],
            48_000,
        )?;
        let start = chain.process([0.5, 0.25]);
        assert!(start[0] > 0.49 && start[0] < 0.5);
        let mut loud = [0.0; 2];
        for _ in 0..4_800 {
            loud = chain.process([0.5, 0.25]);
        }
        assert!((loud[0] - 0.223_607).abs() < 0.0001);
        assert!((loud[0] - 2.0 * loud[1]).abs() < 0.0002);
        let quiet = chain.process([0.05, 0.025]);
        assert!(quiet[0] < 0.03);
        let mut recovered = quiet;
        for _ in 0..24_000 {
            recovered = chain.process([0.05, 0.025]);
        }
        assert!((recovered[0] - 0.05).abs() < 0.0001);
        Ok(())
    }

    #[test]
    fn gate_and_compressor_are_stable_on_sine_waves() -> Result<(), AudioError> {
        let rate = 48_000u32;
        let hz = 440.0f32;
        let mut gate = EffectChain::new(
            &[AudioEffect::NoiseGate {
                threshold_db: -20.0,
                reduction_db: 60.0,
                attack_ms: 1.0,
                release_ms: 80.0,
            }],
            rate,
        )?;
        let mut compressor = EffectChain::new(
            &[AudioEffect::Compressor {
                threshold_db: -18.0,
                ratio: 4.0,
                attack_ms: 5.0,
                release_ms: 80.0,
            }],
            rate,
        )?;
        let mut gate_error = 0.0f32;
        let mut comp_peak = 0.0f32;
        let mut comp_error = 0.0f32;
        for i in 0..rate as usize {
            let sample = 0.5 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
            let gated = gate.process([sample, sample]);
            let compressed = compressor.process([sample, sample]);
            if i > rate as usize / 2 {
                gate_error = gate_error.max((gated[0] - sample).abs());
                comp_peak = comp_peak.max(compressed[0].abs());
                comp_error = comp_error.max((compressed[0] - sample).abs());
            }
        }

        assert!(gate_error < 1e-3, "gate ripple {gate_error}");
        assert!(comp_peak < 0.25 && comp_peak > 0.15);
        assert!(comp_error < 0.35);

        let mut closed_gate = EffectChain::new(
            &[AudioEffect::NoiseGate {
                threshold_db: -6.0,
                reduction_db: 60.0,
                attack_ms: 1.0,
                release_ms: 20.0,
            }],
            rate,
        )?;
        let mut closed_peak = 0.0f32;
        for i in 0..4_800 {
            let sample = 0.25 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
            let gated = closed_gate.process([sample, sample]);
            if i > 2_400 {
                closed_peak = closed_peak.max(gated[0].abs());
            }
        }
        assert!(closed_peak < 0.002, "closed gate leaked {closed_peak}");
        Ok(())
    }

    #[test]
    fn true_peak_limiter_ramps_attack_without_click() -> Result<(), AudioError> {
        let mut limiter = TruePeakLimiter::new(48_000, -6.0, 5, 50.0)?;
        let latency = limiter.latency_samples();
        let mut output = Vec::new();
        for i in 0..2_000 + latency {
            let input = if i < 1_000 { 0.2 } else { 1.0 };
            let [out_l, _] = limiter.process([input, input]);
            if i >= latency {
                output.push(out_l);
            }
        }
        assert_eq!(output.len(), 2_000);
        let peak = output
            .iter()
            .fold(0.0f32, |max, value| max.max(value.abs()));
        assert!(peak <= 0.63, "limited peak {peak}");
        let mut max_pre_step_change = 0.0f32;
        for pair in output[..999].windows(2) {
            max_pre_step_change = max_pre_step_change.max((pair[1] - pair[0]).abs());
        }
        assert!(
            max_pre_step_change < 0.002,
            "attack ramp click {max_pre_step_change}"
        );
        assert!((output[850] - 0.2).abs() < 1e-3);
        assert!(output[900] < 0.2);
        let mut untouched = TruePeakLimiter::new(48_000, -1.0, 5, 50.0)?;
        let below = db_gain(-1.05);
        let mut last = 0.0;
        for _ in 0..48_000 {
            let [out_l, _] = untouched.process([below, below]);
            last = out_l;
        }
        assert!((last - below).abs() < 1e-6, "{last} vs {below}");
        Ok(())
    }
}
