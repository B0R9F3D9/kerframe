//! Absolute-frame gain envelopes for trim edges, seams and source handles.

use kerframe_core::{AudioCrossfade, AudioTimeStretch, Clip, CrossfadeCurve, TimeUs, us_to_sample};

#[derive(Clone, Copy)]
pub(crate) struct Transition {
    pub(crate) start: i64,
    pub(crate) end: i64,
    curve: CrossfadeCurve,
    inv_width: f64,
}

impl Transition {
    pub(crate) fn new(cut: TimeUs, crossfade: &AudioCrossfade, rate: u32) -> Self {
        let (before, after) = crossfade.lengths();
        let start = us_to_sample(cut - before, rate);
        let end = us_to_sample(cut + after, rate);
        let width = end - start;
        Self {
            start,
            end,
            curve: crossfade.curve,
            inv_width: if width > 0 { 1.0 / width as f64 } else { 0.0 },
        }
    }

    fn gain(self, frame: i64, incoming: bool) -> f32 {
        let width = self.end - self.start;
        if width <= 0 {
            return 1.0;
        }
        let t = ((frame - self.start).clamp(0, width) as f64 * self.inv_width).clamp(0.0, 1.0);
        let gain = match self.curve {
            CrossfadeCurve::Linear => {
                if incoming {
                    t
                } else {
                    1.0 - t
                }
            }
            CrossfadeCurve::EqualPower => {
                if t == 0.0 {
                    return if incoming { 0.0 } else { 1.0 };
                }
                if t == 1.0 {
                    return if incoming { 1.0 } else { 0.0 };
                }
                let angle = t * std::f64::consts::FRAC_PI_2;
                if incoming { angle.sin() } else { angle.cos() }
            }
            CrossfadeCurve::Exponential => {
                // Complementary fast-attack / fast-decay pair; unity sum avoids a
                // midpoint dip for correlated material.
                let decay = ((4.0 * (1.0 - t)).exp2() - 1.0) / 15.0;
                if incoming { 1.0 - decay } else { decay }
            }
        };
        gain as f32
    }
}

pub(crate) struct Envelope {
    pub(crate) start: i64,
    pub(crate) end: i64,
    core_start: i64,
    core_end: i64,
    fade_in: i64,
    fade_in_inv: f64,
    fade_out: i64,
    fade_out_inv: f64,
    cross_in: Option<Transition>,
    cross_out: Option<Transition>,
}

impl Envelope {
    pub(crate) fn new(
        clip: &Clip,
        rate: u32,
        auto_in: bool,
        auto_out: bool,
        cross_in: Option<Transition>,
        cross_out: Option<Transition>,
    ) -> Self {
        let core_start = us_to_sample(clip.timeline_start, rate);
        let core_end = us_to_sample(clip.timeline_end(), rate);
        let core_width = (core_end - core_start).max(0);
        let auto_cap = clip.duration / 2;
        let fade_in_us = if clip.audio.fade_in_us > 0 {
            clip.audio.fade_in_us.min(clip.duration)
        } else if auto_in {
            clip.audio.micro_fade_us.min(auto_cap)
        } else {
            0
        };
        let fade_out_us = if clip.audio.fade_out_us > 0 {
            clip.audio.fade_out_us.min(clip.duration)
        } else if auto_out {
            clip.audio.micro_fade_us.min(auto_cap)
        } else {
            0
        };
        let mut fade_in = if cross_in.is_some() || fade_in_us <= 0 {
            0
        } else {
            us_to_sample(clip.timeline_start.saturating_add(fade_in_us), rate)
                .saturating_sub(core_start)
                .clamp(0, core_width)
        };
        let mut fade_out = if cross_out.is_some() || fade_out_us <= 0 {
            0
        } else {
            core_end
                .saturating_sub(us_to_sample(
                    clip.timeline_end().saturating_sub(fade_out_us),
                    rate,
                ))
                .clamp(0, core_width)
        };
        let total = fade_in.saturating_add(fade_out);
        if core_width > 0 && total > core_width {
            let scaled_in = (i128::from(fade_in) * i128::from(core_width) / i128::from(total))
                .try_into()
                .unwrap_or(0);
            fade_in = scaled_in;
            fade_out = core_width - scaled_in;
        }
        Self {
            start: cross_in.map_or(core_start, |t| t.start),
            end: cross_out.map_or(core_end, |t| t.end),
            core_start,
            core_end,
            fade_in,
            fade_in_inv: if fade_in > 0 {
                1.0 / fade_in as f64
            } else {
                0.0
            },
            fade_out,
            fade_out_inv: if fade_out > 0 {
                1.0 / fade_out as f64
            } else {
                0.0
            },
            cross_in,
            cross_out,
        }
    }

    pub(crate) fn changes_gain(&self) -> bool {
        self.fade_in > 0 || self.fade_out > 0 || self.cross_in.is_some() || self.cross_out.is_some()
    }

    pub(crate) fn gain(&self, frame: i64) -> f32 {
        let entry = self.cross_in.map_or_else(
            || {
                ramp(
                    frame.saturating_sub(self.core_start),
                    self.fade_in,
                    self.fade_in_inv,
                )
            },
            |t| t.gain(frame, true),
        );
        let exit = self.cross_out.map_or_else(
            || {
                ramp(
                    self.core_end.saturating_sub(frame),
                    self.fade_out,
                    self.fade_out_inv,
                )
            },
            |t| t.gain(frame, false),
        );
        entry * exit
    }

    pub(crate) fn gain_windows(&self) -> (Option<(i64, i64)>, Option<(i64, i64)>) {
        let entry = match self.cross_in {
            Some(transition) if transition.end > transition.start => {
                Some((transition.start, transition.end))
            }
            Some(_) => None,
            None if self.fade_in > 0 => Some((self.core_start, self.core_start + self.fade_in)),
            None => None,
        };
        let exit = match self.cross_out {
            Some(transition) if transition.end > transition.start => {
                Some((transition.start, transition.end))
            }
            Some(_) => None,
            None if self.fade_out > 0 => Some((self.core_end - self.fade_out, self.core_end)),
            None => None,
        };
        (entry, exit)
    }
}

fn ramp(distance: i64, width: i64, inv_width: f64) -> f32 {
    if width <= 0 {
        1.0
    } else {
        (distance.clamp(0, width) as f64 * inv_width).clamp(0.0, 1.0) as f32
    }
}

pub(crate) fn is_contiguous_source(left: &Clip, right: &Clip) -> bool {
    let (Some(left_asset), Some(right_asset)) = (left.asset_id(), right.asset_id()) else {
        return false;
    };
    left_asset == right_asset
        && left.time_remap.constant_speed().is_some()
        && left.time_remap == right.time_remap
        && !left.time_remap.is_reversed()
        && left.audio.stream_index == right.audio.stream_index
        && left.audio.channel_mode == right.audio.channel_mode
        && left.audio.pan == right.audio.pan
        && left.audio.fade_out_us == 0
        && right.audio.fade_in_us == 0
        && left.audio.volume.sample(left.duration) == right.audio.volume.sample(0)
        && left.audio.effects.is_empty()
        && right.audio.effects.is_empty()
        && left.audio.time_stretch == AudioTimeStretch::Varispeed
        && right.audio.time_stretch == AudioTimeStretch::Varispeed
        && left.source_end() == Some(right.source_in)
}

#[cfg(test)]
mod tests {
    use kerframe_core::{
        AssetId, AudioEffect, AudioTimeStretch, Clip, ClipId, CompoundId, TimeRemap, TimeUs,
    };

    use super::is_contiguous_source;

    fn clip(id: &str, timeline_start: TimeUs, source_in: TimeUs, duration: TimeUs) -> Clip {
        Clip::new_media(
            ClipId::from(id),
            AssetId::from("asset"),
            timeline_start,
            source_in,
            duration,
        )
    }

    #[test]
    fn clip_fx_and_pitch_preserved_break_source_continuity() {
        let left = clip("left", 0, 0, 20_000);
        let right = clip("right", 20_000, 20_000, 20_000);
        assert!(is_contiguous_source(&left, &right));

        let mut boosted = left.clone();
        boosted.audio.effects.push(AudioEffect::Eq3Band {
            low_db: 3.0,
            mid_db: 0.0,
            high_db: 0.0,
        });
        assert!(!is_contiguous_source(&boosted, &right));
        assert!(!is_contiguous_source(&left, &boosted));

        let mut preserved_left = left;
        preserved_left.audio.time_stretch = AudioTimeStretch::PitchPreserved;
        let mut preserved_right = right;
        preserved_right.audio.time_stretch = AudioTimeStretch::PitchPreserved;
        assert!(!is_contiguous_source(&preserved_left, &preserved_right));
    }

    #[test]
    fn compound_and_freeze_frame_clips_are_not_contiguous() {
        let left = Clip::new_compound(ClipId::from("left"), CompoundId::from("c1"), 0, 0, 20_000);
        let right = Clip::new_compound(
            ClipId::from("right"),
            CompoundId::from("c1"),
            20_000,
            20_000,
            20_000,
        );
        assert!(!is_contiguous_source(&left, &right));

        let mut frozen_left = clip("frozen-left", 0, 20_000, 20_000);
        let mut frozen_right = clip("frozen-right", 20_000, 20_000, 20_000);
        frozen_left.time_remap = TimeRemap::FreezeFrame {
            source_time_us: 5_000,
        };
        frozen_right.time_remap = TimeRemap::FreezeFrame {
            source_time_us: 5_000,
        };
        assert!(!is_contiguous_source(&frozen_left, &frozen_right));
    }
}
