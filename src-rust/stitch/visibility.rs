//! Conservative visibility before the sensor-coordinate readout solve.

use super::{
    FrameMotion, LensProjectionModel, Orientation, ReadoutPoseTable, ResolvedCalibration,
    COLOR_ADJUSTMENT_SAMPLE_STRIDE, PI,
};
use std::ops::Range;

pub(super) const OMNI_FOV_MARGIN: f64 = 0.01;
// Round outwards for normalized quaternion tolerance and GPU f32 math.
// Final projection still tests the original calibrated FOV.
const ANGULAR_PADDING: f64 = 0.005;

#[derive(Clone, Copy)]
pub(crate) struct Visibility {
    pub axis: [f64; 3],
    pub min_dot: f64,
    radius: f64,
}

impl Visibility {
    pub fn for_frame(calibration: &ResolvedCalibration, motion: &FrameMotion) -> [Self; 2] {
        std::array::from_fn(|i| {
            let lens = &calibration.lenses[i];
            let fov = calibration.lens_geometry[i]
                .filter(|_| lens.lens_type != 0)
                .map_or(PI, |geometry| {
                    let half = geometry.half_fov_radians();
                    match lens.model {
                        LensProjectionModel::OmniRadtan | LensProjectionModel::OmniRadtanPro => {
                            (half.cos() - OMNI_FOV_MARGIN).max(-1.0).acos()
                        }
                        _ => half,
                    }
                });
            Self::new(lens.orientation, fov, motion.readout()[i].as_ref())
        })
    }

    fn new(orientation: Orientation, fov: f64, readout: Option<&ReadoutPoseTable>) -> Self {
        let axis = orientation.inverse().rotate_vector([0., 0., 1.]);
        // Normalize before acos, which is sensitive to small length errors
        // for nearly antipodal lens axes.
        let length = dot(axis, axis).sqrt();
        let axis = axis.map(|x| x / length);
        let radius = (fov + readout.map_or(0., max_rotation) + ANGULAR_PADDING).min(PI);
        Self {
            axis,
            radius,
            min_dot: radius.cos() - 0.0001,
        }
    }

    pub fn excludes(self, direction: [f64; 3]) -> bool {
        dot(self.axis, direction) < self.min_dot
    }

    /// Statistics use colatitude about lens zero. By the triangle inequality,
    /// any ray seen by both lenses must be at least separation - radius[1]
    /// from that axis. Keep the original grid phase and accumulation order.
    pub fn overlap_rows([first, second]: [Self; 2], height: usize) -> Range<usize> {
        let separation = dot(first.axis, second.axis).clamp(-1., 1.).acos();
        let scale = height as f64 / PI;
        let start = ((separation - second.radius).max(0.) * scale - 0.5).floor() as usize;
        let end = (first.radius * scale).ceil() as usize;
        start / COLOR_ADJUSTMENT_SAMPLE_STRIDE * COLOR_ADJUSTMENT_SAMPLE_STRIDE..end.min(height)
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn max_rotation(table: &ReadoutPoseTable) -> f64 {
    // Below 90 degrees the shortest quaternion arc has endpoints in
    // the same hemisphere after choosing positive w. A normalized positive
    // combination cannot have smaller w than both endpoints. This covers
    // linear interpolation and SLERP. For larger motion keep the full sphere.
    let min_w = table.poses().iter().map(|p| p.w.abs()).fold(1.0, f64::min);
    if min_w <= std::f64::consts::FRAC_1_SQRT_2 + 1e-5 {
        PI
    } else {
        2.0 * min_w.acos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::ReadoutDirection;

    #[test]
    fn overlap_contains_all_visible_samples_on_original_grid() {
        for separation in [0., 1.1, 2.94, PI] {
            let a = Orientation::IDENTITY;
            let b = Orientation::from_axis_angle([0., 1., 0.], separation).unwrap();
            let poses = vec![
                Orientation::from_axis_angle([1., 0., 0.], -0.2).unwrap(),
                Orientation::new(-1., 0., 0., 0.).unwrap(),
                Orientation::from_axis_angle([0., 1., 0.], 0.3).unwrap(),
            ];
            let table =
                ReadoutPoseTable::new(ReadoutDirection::LeftToRight, [0., 1.], poses).unwrap();
            let cones = [
                Visibility::new(a, 1.6, Some(&table)),
                Visibility::new(b, 1.72, Some(&table)),
            ];
            let rows = Visibility::overlap_rows(cones, 257);
            assert_eq!(rows.start % COLOR_ADJUSTMENT_SAMPLE_STRIDE, 0);
            if separation == PI {
                assert!(rows.len() < 100);
            }
            for row in (0..257).step_by(COLOR_ADJUSTMENT_SAMPLE_STRIDE) {
                for column in (0..514).step_by(9) {
                    let ray = super::super::equirectangular_direction(column, row, 514, 257);
                    for step in 0..=12 {
                        let capture = table
                            .rotation_at_fraction(step as f64 / 12.)
                            .rotate_vector(ray);
                        let visible = [
                            a.rotate_vector(capture)[2] >= 1.6_f64.cos(),
                            b.rotate_vector(capture)[2] >= 1.72_f64.cos(),
                        ];
                        for i in 0..2 {
                            assert!(!visible[i] || !cones[i].excludes(ray));
                        }
                        assert!(!visible[0] || !visible[1] || rows.contains(&row));
                    }
                }
            }
        }
    }

    #[test]
    fn large_rotations_disable_rejection() {
        let pose = Orientation::from_axis_angle([1., 0., 0.], 2.0).unwrap();
        let table =
            ReadoutPoseTable::new(ReadoutDirection::TopToBottom, [0., 1.], vec![pose; 2]).unwrap();
        let cone = Visibility::new(Orientation::IDENTITY, 1.6, Some(&table));
        assert!(!cone.excludes([0., 0., -1.]));
        assert_eq!(Visibility::overlap_rows([cone; 2], 255), 0..255);
    }
}
