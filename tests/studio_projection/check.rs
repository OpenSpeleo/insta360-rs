//! Projection checks against emulated Studio ARM64 output.
use serde::Deserialize;

use crate::calibration::LensProjectionModel;
use crate::motion::studio::{project_v6, StudioV6Readout};
use crate::{Orientation, ParsedLens, ResolvedLensGeometry};

#[derive(Deserialize)]
struct References {
    distortion: Vec<f64>,
    poses_xyzw: Vec<[f64; 4]>,
    cutoff: Vec<Cutoff>,
    cases: Vec<Case>,
    held_out: Vec<Case>,
    bounds: Vec<Case>,
}

#[derive(Deserialize)]
struct Cutoff {
    sphere: [f64; 3],
    valid: bool,
    uv: [f64; 2],
}

#[derive(Deserialize)]
struct Case {
    vertical: bool,
    size: [u32; 2],
    cx: f64,
    angles: [f64; 3],
    lens: usize,
    mount_xyzw: [f64; 4],
    rotation_xyzw: [f64; 4],
    pose_xyzw: [f64; 4],
    target_xyzw: [f64; 4],
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    iterations: usize,
    readout_uv: [f32; 2],
    xy: [i32; 2],
    ray: [f64; 3],
    sphere: [f64; 3],
    valid: bool,
    uv: [f64; 2],
}

fn orientation([x, y, z, w]: [f64; 4]) -> Orientation {
    Orientation { x, y, z, w }
}

#[path = "../common/studio.rs"]
mod studio;
use studio::assert_components;

#[test]
fn dual_lens_v6_matches_studio_cpu_flow_map() {
    let reference: References = serde_json::from_str(include_str!("cases.json")).unwrap();
    assert_eq!(reference.cases.len(), 8);
    let geometry = ResolvedLensGeometry {
        full_fov_degrees: 200.,
        blend_angle_degrees: 185.,
        blend_angle_recorded: false,
    };
    assert_eq!(reference.held_out.len(), 6);
    let poses: [Orientation; 51] = reference
        .poses_xyzw
        .into_iter()
        .map(orientation)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let mut covered = [[false; 5]; 2];
    let mut lens = ParsedLens {
        model: LensProjectionModel::OmniRadtanPro,
        radius: None,
        xi: Some(1.0),
        cx: 128.,
        cy: 128.,
        fx: 100.,
        fy: 102.,
        k1: reference.distortion[0],
        k2: reference.distortion[1],
        k3: reference.distortion[2],
        distortion_coefficients: reference.distortion.clone(),
        polynomial_projection: None,
        euler_degrees: [0., -90., 0.],
        orientation: Orientation::IDENTITY,
        translation: [0.; 3],
        canvas_width: 256,
        canvas_height: 256,
        lens_type: 131,
    };
    assert_eq!(reference.cutoff.len(), 3);
    for check in reference.cutoff {
        let uv = project_v6(
            &lens,
            geometry,
            1,
            Orientation::IDENTITY,
            Orientation::IDENTITY,
            check.sphere,
        )
        .unwrap();
        assert_eq!(uv, check.valid.then_some(check.uv.map(|v| v as f32)));
    }
    let mut invalid = poses;
    invalid[50].x = f64::NAN;
    assert!(StudioV6Readout::new(
        &lens,
        geometry,
        0,
        Orientation::IDENTITY,
        Orientation::IDENTITY,
        &invalid,
        true
    )
    .is_err());
    assert_eq!(reference.bounds.len(), 2);
    let mut endpoints = [false; 2];
    for case in reference
        .cases
        .into_iter()
        .chain(reference.held_out)
        .chain(reference.bounds)
    {
        [lens.canvas_width, lens.canvas_height] = case.size;
        lens.euler_degrees = case.angles;
        lens.cx = case.cx;
        let map = |index, sphere| {
            project_v6(
                &lens,
                geometry,
                index,
                orientation(case.pose_xyzw),
                orientation(case.target_xyzw),
                sphere,
            )
        };
        assert!(map(2, [1., 0., 0.]).is_err());
        assert!(map(0, [0.; 3]).is_err());
        assert!(map(0, [f64::NAN, 0., 0.]).is_err());
        assert_eq!(case.samples.len(), 8);
        let readout = StudioV6Readout::new(
            &lens,
            geometry,
            case.lens,
            orientation(case.pose_xyzw),
            orientation(case.target_xyzw),
            &poses,
            case.vertical,
        )
        .unwrap();
        for (stage, q, expected) in [
            ("mount", readout.projection.mount, case.mount_xyzw),
            ("rotation", readout.projection.initial, case.rotation_xyzw),
        ] {
            assert_components(
                [q.x, q.y, q.z, q.w],
                expected,
                format_args!("{stage} of {:?}, lens {}", case.angles, case.lens),
            );
        }
        for sample in case.samples {
            let ray = super::rotate(readout.projection.initial, sample.sphere);
            assert_components(
                ray,
                sample.ray,
                format_args!(
                    "ray of {:?}, lens {}, xy {:?}",
                    case.angles, case.lens, sample.xy
                ),
            );
            // Isolate projection from platform trigonometry. In particular the
            // exact rear pole maps to the center, while any near miss clips.
            assert_eq!(
                readout.projection.project_ray(sample.ray).unwrap(),
                sample.valid.then_some(sample.uv),
                "unrounded projection of {:?}, lens {}, xy {:?}",
                case.angles,
                case.lens,
                sample.xy
            );
            let axis = usize::from(case.vertical);
            let (uv, iterations) = readout
                .projection
                .project(sample.sphere, Some(&readout))
                .unwrap();
            if sample.ray == [0., 0., -1.] && ray[..2] != [0., 0.] {
                assert_eq!((uv, iterations), (None, 0));
                assert_eq!(readout.project(sample.sphere).unwrap(), None);
                assert_eq!(map(case.lens, sample.sphere).unwrap(), None);
                continue;
            }
            assert_eq!(
                iterations, sample.iterations,
                "refinements of {:?}, lens {}, xy {:?}",
                case.angles, case.lens, sample.xy
            );
            covered[axis][iterations] = true;
            if sample.valid {
                endpoints[0] |= sample.uv[axis] < 0.;
                endpoints[1] |= sample.uv[axis] >= 1.;
            }
            let corrected = readout.project(sample.sphere).unwrap();
            assert_eq!(corrected, uv);
            assert_eq!(
                corrected,
                (sample.readout_uv != [-1.; 2]).then_some(sample.readout_uv),
                "readout lens {} angles {:?} xy {:?} iterations {}",
                case.lens,
                case.angles,
                sample.xy,
                sample.iterations
            );
            let projected = map(case.lens, sample.sphere).unwrap();
            assert_eq!(
                projected,
                sample.valid.then_some(sample.uv.map(|v| v as f32)),
                "lens {} angles {:?} xy {:?}",
                case.lens,
                case.angles,
                sample.xy
            );
        }
    }
    assert!(covered.into_iter().flatten().all(|hit| hit));
    assert!(endpoints.into_iter().all(|hit| hit));
}
