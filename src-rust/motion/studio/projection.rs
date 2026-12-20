//! Dual-lens V6 CPU flow mapping with caller-resolved poses.
use std::f64::consts::{FRAC_PI_2, PI};

use crate::calibration::LensProjectionModel;
use crate::{Error, Orientation, ParsedLens, ResolvedLensGeometry, Result};

/// Project a unit sphere ray through a dual-lens V6 Studio flow map.
///
/// Supply the unflipped projection parameters in the calibration canvas,
/// the zero-based native lens slot, and the already resolved Studio pose
/// (smoothed or sampled) and target rotation. Output is normalized to the
/// canvas at flow-map precision. A clipped direction returns `None`.
/// This isolated stage cannot derive the poses from a raw recording.
pub fn project_v6(
    lens: &ParsedLens,
    geometry: ResolvedLensGeometry,
    lens_index: usize,
    pose: Orientation,
    target: Orientation,
    sphere: [f64; 3],
) -> Result<Option<[f32; 2]>> {
    Projection::new(lens, geometry, lens_index, pose, target)?
        .project(sphere, None)
        .map(|(uv, _)| uv)
}

/// A prepared dual V6 CPU flow map for one lens and one exposure.
///
/// The caller supplies the 51 poses in Studio table order, plus the initial
/// pose and target. The scan axis is a separate input. The output uses the
/// normalized calibration canvas with zero output offset.
#[derive(Debug)]
pub struct StudioV6Readout<'a> {
    projection: Projection<'a>,
    poses: &'a [Orientation; 51],
    axis: usize,
}

impl<'a> StudioV6Readout<'a> {
    /// Prepare the fixed inputs once per frame. Set `vertical` for row lookup
    /// or clear it for column lookup. The caller resolves any scan reversal.
    pub fn new(
        lens: &'a ParsedLens,
        geometry: ResolvedLensGeometry,
        lens_index: usize,
        initial_pose: Orientation,
        target: Orientation,
        poses: &'a [Orientation; 51],
        vertical: bool,
    ) -> Result<Self> {
        for pose in poses {
            pose.validate()?;
        }
        Ok(Self {
            projection: Projection::new(lens, geometry, lens_index, initial_pose, target)?,
            poses,
            axis: usize::from(vertical),
        })
    }

    /// Project a unit ray with Studio's bounded readout correction.
    pub fn project(&self, sphere: [f64; 3]) -> Result<Option<[f32; 2]>> {
        self.projection
            .project(sphere, Some(self))
            .map(|(uv, _)| uv)
    }

    fn sample(&self, uv: [f64; 2]) -> Orientation {
        let position = uv[self.axis] * 50.;
        if position < 0. {
            return self.poses[0];
        }
        if position >= 50. {
            return self.poses[50];
        }
        let i = position as usize;
        let t = position - i as f64;
        slerp(self.poses[i], self.poses[i + 1], t)
    }
}

pub(super) fn slerp(a: Orientation, b: Orientation, t: f64) -> Orientation {
    // Eigen's two-lane reduction and near-collinear branch.
    let dot = (a.x * b.x + a.z * b.z) + (a.y * b.y + a.w * b.w);
    let (s, mut r) = if dot.abs() >= 1. - f64::EPSILON {
        (1. - t, t)
    } else {
        let theta = dot.abs().acos();
        let d = theta.sin();
        (((1. - t) * theta).sin() / d, (t * theta).sin() / d)
    };
    if dot < 0. {
        r = -r;
    }
    Orientation {
        x: a.x * s + b.x * r,
        y: a.y * s + b.y * r,
        z: a.z * s + b.z * r,
        w: a.w * s + b.w * r,
    }
}

#[derive(Debug)]
struct Projection<'a> {
    lens: &'a ParsedLens,
    mount: Orientation,
    target: Orientation,
    initial: Orientation,
    cutoff: f64,
    size: [f64; 2],
    scale: [f64; 2],
}

impl<'a> Projection<'a> {
    fn new(
        lens: &'a ParsedLens,
        geometry: ResolvedLensGeometry,
        lens_index: usize,
        pose: Orientation,
        target: Orientation,
    ) -> Result<Self> {
        lens.validate()?;
        if lens.model != LensProjectionModel::OmniRadtanPro
            || lens.lens_type == 0
            || lens_index > 1
            || !(180.0..=360.0).contains(&geometry.full_fov_degrees)
        {
            return Err(Error::MissingCalibration(
                "expected a dual V6 lens with resolved field of view".into(),
            ));
        }
        let mount = dual_mount(lens.euler_degrees, lens_index).validate()?;
        let initial = product(product(mount, pose.validate()?), target.validate()?);
        let size = [f64::from(lens.canvas_width), f64::from(lens.canvas_height)];
        Ok(Self {
            lens,
            mount,
            target,
            initial,
            cutoff: (geometry.full_fov_degrees * 0.5).to_radians().cos() - 0.01,
            size,
            scale: size.map(f64::recip),
        })
    }

    fn project(
        &self,
        sphere: [f64; 3],
        readout: Option<&StudioV6Readout<'_>>,
    ) -> Result<(Option<[f32; 2]>, usize)> {
        if !sphere.into_iter().all(f64::is_finite)
            || (sphere.iter().map(|x| x * x).sum::<f64>() - 1.0).abs() > 1e-6
        {
            return Err(Error::InvalidMedia(
                "Studio projection requires a unit direction".into(),
            ));
        }
        let Some(mut uv) = self.project_ray(rotate(self.initial, sphere))? else {
            return Ok((None, 0));
        };
        let mut iterations = 0;
        if let Some(readout) = readout {
            let refine = |current| {
                let rotation = product(product(self.mount, readout.sample(current)), self.target);
                self.project_ray(rotate(rotation, sphere))
            };
            while iterations < 4 {
                iterations += 1;
                // The callback writes a scaled sentinel on rejection. Only
                // the initial and final invocations check its validity flag.
                let next = refine(uv)?.unwrap_or(self.scale.map(|f| -f));
                let dx = (next[0] - uv[0]) * self.size[0];
                let dy = (next[1] - uv[1]) * self.size[1];
                uv = next;
                if (dx * dx + dy * dy).sqrt() < 4. {
                    break;
                }
            }
            let Some(last) = refine(uv)? else {
                return Ok((None, iterations));
            };
            uv = last;
        }
        let uv = uv.map(|value| value as f32);
        if !uv.into_iter().all(f32::is_finite) {
            return Err(Error::InvalidMedia(
                "Studio projection exceeded flow map precision".into(),
            ));
        }
        Ok((Some(uv), iterations))
    }

    fn project_ray(&self, [x, y, z]: [f64; 3]) -> Result<Option<[f64; 2]>> {
        let lens = self.lens;
        // OmniProjection::Project tests the optical axis before angular
        // clipping. The fused norm matters on the exact FOV boundary.
        let r2 = x.mul_add(x, y * y);
        let (u, v) = if r2 <= 0. {
            (lens.cx, lens.cy)
        } else {
            let norm = z.mul_add(z, r2).sqrt();
            if z / norm < self.cutoff {
                return Ok(None);
            }
            let inverse = lens.xi.expect("validated V6 xi").mul_add(norm, z).recip();
            let [u, v] =
                radtan_distort_pro([x * inverse, y * inverse], &lens.distortion_coefficients)
                    .expect("validated V6 coefficients");
            (lens.fx * u + lens.cx, lens.fy * v + lens.cy)
        };
        if !u.is_finite() || !v.is_finite() {
            return Err(Error::InvalidMedia("non-finite Studio projection".into()));
        }
        Ok(Some([u * self.scale[0], v * self.scale[1]]))
    }
}

// Preserve the ARM64 rounding order through the distortion polynomial.
fn radtan_distort_pro([x, y]: [f64; 2], coefficients: &[f64]) -> Option<[f64; 2]> {
    let &[k1, k2, k3, k4, k5, p1, p2, p3, p4, s1, s2, s3, s4] = coefficients else {
        return None;
    };
    let (xx, yy, xy) = (x * x, y * y, x * y);
    let r2 = xx + yy;
    let r4 = r2 * r2;
    let r6 = r4 * r2;
    let r8 = r6 * r2;
    let r10 = r8 * r2;
    let radial = k3.mul_add(r6, k2.mul_add(r4, k1.mul_add(r2, 1.)));
    let radial = k5.mul_add(r10, k4.mul_add(r8, radial));
    let tx = r2.mul_add(p3, p1);
    let ty = r2.mul_add(p4, p2);
    let u = x.mul_add(radial, tx * xx.mul_add(2., r2));
    let v = y.mul_add(radial, ty * yy.mul_add(2., r2));
    let u = (ty + ty).mul_add(xy, u);
    let v = (tx + tx).mul_add(xy, v);
    Some([
        s3.mul_add(r4, s1.mul_add(r2, u)),
        s4.mul_add(r4, s2.mul_add(r2, v)),
    ])
}

// OffsetParser builds Ry(b + 90°) Rz(a) Rx(c). The rotation matrix
// round-trip in MultiFlowstateSystem::init affects exact optical-axis hits.
pub(crate) fn dual_mount([a, b, c]: [f64; 3], index: usize) -> Orientation {
    let (sa, ca) = (a * PI / 180.0 * 0.5).sin_cos();
    let (sb, cb) = ((b * PI / 180.0 + FRAC_PI_2) * 0.5).sin_cos();
    let (sc, cc) = (c * PI / 180.0 * 0.5).sin_cos();
    let q = product(
        Orientation {
            w: cb * ca,
            x: sb * sa,
            y: sb * ca,
            z: cb * sa,
        },
        Orientation {
            w: cc,
            x: sc,
            y: 0.,
            z: 0.,
        },
    );
    let Orientation { w, x, y, z } = q;
    let xx = x * (x + x);
    let yy = y * (y + y);
    let zz = z * (z + z);
    let xy = x * (y + y);
    let xz = x * (z + z);
    let yz = y * (z + z);
    let wx = w * (x + x);
    let wy = w * (y + y);
    let wz = w * (z + z);
    let m = [
        [1. - (yy + zz), xy - wz, xz + wy],
        [xy + wz, 1. - (xx + zz), yz - wx],
        [xz - wy, yz + wx, 1. - (xx + yy)],
    ];
    let trace = m[0][0] + (m[1][1] + m[2][2]);
    let q = if trace > 0.0 {
        let root = (trace + 1.0).sqrt();
        let f = 0.5 / root;
        Orientation {
            w: root * 0.5,
            x: f * (m[2][1] - m[1][2]),
            y: f * (m[0][2] - m[2][0]),
            z: f * (m[1][0] - m[0][1]),
        }
    } else {
        let i = usize::from(m[1][1] > m[0][0]);
        let i = if m[2][2] > m[i][i] { 2 } else { i };
        let j = (i + 1) % 3;
        let k = (j + 1) % 3;
        let root = (m[i][i] - m[j][j] - m[k][k] + 1.).sqrt();
        let f = 0.5 / root;
        let mut v = [0.; 3];
        v[i] = root * 0.5;
        v[j] = f * (m[j][i] + m[i][j]);
        v[k] = f * (m[k][i] + m[i][k]);
        Orientation {
            w: f * (m[k][j] - m[j][k]),
            x: v[0],
            y: v[1],
            z: v[2],
        }
    };
    if index == 0 {
        Orientation {
            w: -q.z,
            x: q.y,
            y: -q.x,
            z: q.w,
        }
    } else {
        q
    }
}

// The ARM64 projector composes quaternions in this order without an
// intermediate normalization. Preserve the fused multiply-adds.
fn product(a: Orientation, b: Orientation) -> Orientation {
    Orientation {
        w: (-a.z).mul_add(b.z, (-a.y).mul_add(b.y, a.w.mul_add(b.w, -a.x * b.x))),
        x: (-a.z).mul_add(b.y, a.y.mul_add(b.z, a.w.mul_add(b.x, a.x * b.w))),
        y: (-a.x).mul_add(b.z, a.z.mul_add(b.x, a.w.mul_add(b.y, a.y * b.w))),
        z: (-a.y).mul_add(b.x, a.x.mul_add(b.y, a.w.mul_add(b.z, a.z * b.w))),
    }
}

fn rotate(q: Orientation, v: [f64; 3]) -> [f64; 3] {
    let cross = |[x, y, z]: [f64; 3]| {
        [
            q.y.mul_add(z, -q.z * y),
            q.z.mul_add(x, -q.x * z),
            q.x.mul_add(y, -q.y * x),
        ]
    };
    let u = cross(v).map(|n| n + n);
    let w = cross(u);
    std::array::from_fn(|i| v[i] + q.w * u[i] + w[i])
}

#[cfg(test)]
#[path = "../../../tests/studio_projection/check.rs"]
mod studio_projection;
