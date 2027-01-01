use kerframe_core::{Animated, Clip, Mask, Project, PropertyChange};

use super::update_clip;
use crate::protocol::inspector::{MaskField, MaskParam};

impl MaskField {
    pub(super) fn range(&self) -> (f32, f32) {
        match self.param {
            MaskParam::CenterX | MaskParam::CenterY if self.source_space => (0., 1.),
            MaskParam::CenterX | MaskParam::CenterY => (-1., 1.),
            MaskParam::Width | MaskParam::Height => (0.001, 1.),
            MaskParam::Angle => (-360., 360.),
            MaskParam::Feather => (0., 1.),
        }
    }

    pub(super) fn reset(&self) -> f32 {
        match self.param {
            MaskParam::CenterX | MaskParam::CenterY if self.source_space => 0.5,
            MaskParam::Width | MaskParam::Height => 1.,
            _ => 0.,
        }
    }

    pub(super) fn step(&self) -> f32 {
        if self.param == MaskParam::Angle {
            0.5
        } else {
            0.005
        }
    }

    fn mask<'a>(&self, clip: &'a Clip) -> Option<&'a Mask> {
        match &self.effect_id {
            Some(id) => clip.effects.iter().find(|fx| &fx.id == id)?.mask.as_ref(),
            None => clip.mask.as_ref(),
        }
    }

    pub(super) fn read(&self, project: &Project) -> Option<f32> {
        let mask = self.mask(project.find_clip(&self.clip_id)?.2)?;
        Some(match self.param {
            MaskParam::CenterX => mask.center.sample(0).x,
            MaskParam::CenterY => mask.center.sample(0).y,
            MaskParam::Width => mask.size.sample(0).x,
            MaskParam::Height => mask.size.sample(0).y,
            MaskParam::Angle => mask.rotation_deg.sample(0),
            MaskParam::Feather => mask.feather.sample(0),
        })
    }

    fn edited(&self, project: &Project, value: f32) -> Option<Mask> {
        let mut mask = self.mask(project.find_clip(&self.clip_id)?.2)?.clone();
        match self.param {
            MaskParam::CenterX | MaskParam::CenterY | MaskParam::Width | MaskParam::Height => {
                let target = if matches!(self.param, MaskParam::CenterX | MaskParam::CenterY) {
                    &mut mask.center
                } else {
                    &mut mask.size
                };
                let mut pair = target.sample(0);
                if matches!(self.param, MaskParam::CenterX | MaskParam::Width) {
                    pair.x = value;
                } else {
                    pair.y = value;
                }
                *target = Animated::Static(pair);
            }
            MaskParam::Angle => mask.rotation_deg = Animated::Static(value),
            MaskParam::Feather => mask.feather = Animated::Static(value),
        }

        Some(mask)
    }

    pub(super) fn change(&self, project: &Project, value: f32) -> Option<PropertyChange> {
        Some(PropertyChange::Mask {
            clip_id: self.clip_id.clone(),
            effect_id: self.effect_id.clone(),
            value: Some(self.edited(project, value)?),
        })
    }

    pub(super) fn preview(&self, project: &mut Project, value: f32) -> bool {
        let Some(mask) = self.edited(project, value) else {
            return false;
        };

        update_clip(project, &self.clip_id, |clip| {
            if let Some(id) = &self.effect_id {
                if let Some(fx) = clip.effects.iter_mut().find(|fx| &fx.id == id) {
                    fx.mask = Some(mask);
                }
            } else {
                clip.mask = Some(mask);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_mask_centers_share_canvas_range_even_with_effect_id() {
        let mut field = MaskField {
            clip_id: "clip".into(),
            effect_id: Some("effect".into()),
            source_space: false,
            param: MaskParam::CenterX,
        };

        assert_eq!(field.range(), (-1., 1.));
        assert_eq!(field.reset(), 0.);

        field.source_space = true;

        assert_eq!(field.range(), (0., 1.));
        assert_eq!(field.reset(), 0.5);
    }
}
