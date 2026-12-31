//! Pixel coverage of axis-aligned layers before submitting a decoder batch.
use super::geometry::LayerGeometry;

#[derive(Clone, Copy)]
pub(super) struct Rect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Rect {
    pub(super) fn from_quad(quad: LayerGeometry, output: [u32; 2]) -> Option<Self> {
        if quad.x_axis[1] != 0.0 || quad.y_axis[0] != 0.0 {
            return None;
        }
        let [w, h] = output.map(f64::from);
        let x = f64::from(quad.origin[0]);
        let y = f64::from(quad.origin[1]);
        let left = (1.0 + x) * w * 0.5;
        let right = (1.0 + x + f64::from(quad.x_axis[0])) * w * 0.5;
        let top = (1.0 - y) * h * 0.5;
        let bottom = (1.0 - y - f64::from(quad.y_axis[1])) * h * 0.5;
        if ![left, right, top, bottom].into_iter().all(f64::is_finite) {
            return None;
        }

        let rect = Self {
            left: left.max(0.),
            right: right.min(w),
            top: top.max(0.),
            bottom: bottom.min(h),
        };
        (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
    }

    // SDF coverage spans half a pixel on either side of the geometric edge.
    // Fractionally covered pixels can contribute but cannot hide a background.
    pub(super) fn opaque(self) -> Self {
        Self {
            left: self.left.ceil(),
            top: self.top.ceil(),
            right: self.right.floor(),
            bottom: self.bottom.floor(),
        }
    }

    pub(super) fn covered_by(self, covers: &[Self]) -> bool {
        let mut x = self.left.floor();
        let top = self.top.floor();
        let bottom = self.bottom.ceil();
        while x < self.right.ceil() {
            let mut y = top;
            let mut next = self.right.ceil();
            while y < bottom {
                let Some(rect) = covers
                    .iter()
                    .filter(|r| r.left <= x && r.right > x && r.top <= y && r.bottom > y)
                    .max_by(|a, b| a.bottom.total_cmp(&b.bottom))
                else {
                    return false;
                };
                y = rect.bottom;
                next = next.min(rect.right);
            }
            x = next;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_accepts_integer_seams_and_rejects_partial_coverage() {
        let full = Rect {
            left: 0.,
            top: 0.,
            right: 100.,
            bottom: 100.,
        };
        let left = Rect { right: 50., ..full };
        let top = Rect {
            left: 50.,
            bottom: 40.,
            ..full
        };
        let bottom = Rect {
            left: 50.,
            top: 40.,
            ..full
        };

        assert!(full.covered_by(&[left, top, bottom]));
        assert!(
            !full.covered_by(&[
                Rect {
                    right: 49.999,
                    ..left
                }
                .opaque(),
                top,
                bottom
            ])
        );
        assert!(
            !full.covered_by(&[
                left,
                top,
                Rect {
                    top: 40.001,
                    ..bottom
                }
                .opaque()
            ])
        );
    }
}
