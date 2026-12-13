//! Validated projection transfer; native coefficient vectors are never copied as fisheye k values.
use super::ResolvedCalibration;
use crate::{Error, Result};
use serde::Serialize;

/// Independent-grid projection residuals and optional qualified Metashape XML.
#[derive(Debug, Serialize)]
pub struct MetashapeFit {
    pub status: String,
    pub rms_px: f64,
    pub max_px: f64,
    pub validation_samples: usize,
    /// Actual maximum angle evaluated, not the untested native FOV limit.
    pub maximum_theta_rad: f64,
    pub declared_maximum_theta_rad: f64,
    /// Source circle transformed into the output image (an ellipse after resize).
    pub support_ellipse_center_px: [f64; 2],
    pub support_ellipse_radii_px: [f64; 2],
    pub validation_boundary_samples: usize,
    pub validation_sector_samples: [usize; 8],
    pub xml: Option<String>,
    /// Independent initialization contract; excluded from legacy projection diagnostics.
    #[serde(skip)]
    pub initialization: MetashapeInitialization,
}

/// Numerically usable camera seed, distinct from a strictly qualified calibration.
#[derive(Debug, Serialize)]
pub struct MetashapeInitialization {
    pub status: &'static str,
    pub xml: Option<String>,
    pub requires_refinement: bool,
    pub reason: Option<String>,
}

/// Fits a fisheye model over source image support intersected with the native FOV.
/// Independent angular/radial samples qualify the approximation; failures retain residuals.
pub fn fit_metashape(
    calibration: &ResolvedCalibration,
    lens_index: usize,
    width: u32,
    height: u32,
) -> Result<MetashapeFit> {
    let lens = calibration
        .lenses
        .get(lens_index)
        .ok_or_else(|| Error::InvalidMedia("invalid lens index".into()))?;
    calibration.validate_for_stitching()?;
    // The legacy synthetic renderer reverses image Y, unlike native lens
    // projections. It cannot be transferred as a positive-focal Metashape
    // calibration without also changing the camera-axis convention.
    if lens.lens_type == 0 {
        return Err(Error::MissingCalibration(
            "legacy synthetic Y-up projection cannot be transferred as native camera calibration"
                .into(),
        ));
    }
    if width == 0 || height == 0 {
        return Err(Error::InvalidMedia("empty output dimensions".into()));
    }
    let geometry = calibration.geometry_for_lens(lens_index)?;
    let theta_max = geometry.half_fov_radians();
    let mut ata = [[0.0; 7]; 7];
    let mut atb = [0.0; 7];
    // Define support before resizing. A nonuniform resize transforms this
    // circle to an ellipse; an inscribed output circle would discard valid rays.
    let source_width = f64::from(lens.canvas_width) / 2.0;
    let source_height = f64::from(lens.canvas_height);
    let source_radius = source_width.min(source_height) / 2.0;
    let source_center = [source_width / 2.0, source_height / 2.0];
    let center = [width as f64 / 2.0, height as f64 / 2.0];
    let radii = [
        source_radius * width as f64 / source_width,
        source_radius * height as f64 / source_height,
    ];
    let projected = |theta: f64, phi: f64| -> Result<Option<([f64; 3], [f64; 2])>> {
        let ray = [
            theta.sin() * phi.cos(),
            theta.sin() * phi.sin(),
            theta.cos(),
        ];
        let (x, y) =
            crate::stitch::project_camera_ray(lens, ray, Some(geometry)).ok_or_else(|| {
                Error::MissingCalibration("projection unavailable within fitting domain".into())
            })?;
        let local_x = x - source_width * lens_index as f64;
        if local_x < 0.0
            || local_x >= source_width
            || y < 0.0
            || y >= source_height
            || (local_x - source_center[0]).hypot(y - source_center[1]) > source_radius
        {
            return Ok(None);
        }
        let (x, y) = crate::stitch::calibration_to_source_dimensions(
            (width, height),
            lens,
            lens_index,
            x,
            y,
        );
        Ok(Some((
            [theta * phi.cos(), theta * phi.sin(), theta * theta],
            [x, y],
        )))
    };
    let samples = |offset: f64, boundary: bool| -> Result<Vec<([f64; 3], [f64; 2])>> {
        let mut out = Vec::new();
        for az in 0..48 {
            let phi = std::f64::consts::TAU * (az as f64 + offset) / 48.0;
            if projected(0.0, phi)?.is_none() {
                return Err(Error::MissingCalibration(
                    "optical center outside source support".into(),
                ));
            }
            // Stay infinitesimally inside strict native FOV clipping. Locate the
            // image-circle boundary along this azimuth, then explicitly test it.
            let mut limit = theta_max * (1.0 - 1e-10);
            if projected(limit, phi)?.is_none() {
                let mut low = 0.0;
                let mut high = limit;
                for _ in 0..48 {
                    let mid = (low + high) * 0.5;
                    if projected(mid, phi)?.is_some() {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                limit = low;
            }
            for r in 0..40 {
                let theta = limit * (r as f64 + offset) / 40.0;
                out.push(projected(theta, phi)?.ok_or_else(|| {
                    Error::MissingCalibration("disconnected source support".into())
                })?);
            }
            if boundary {
                out.push(projected(limit, phi)?.ok_or_else(|| {
                    Error::MissingCalibration("unsupported calibration boundary".into())
                })?);
                out.push(projected(0.0, phi)?.ok_or_else(|| {
                    Error::MissingCalibration("unsupported optical center".into())
                })?);
            }
        }
        Ok(out)
    };
    // Linear common focal/radial terms and two independent principal point terms.
    let row = |p: [f64; 3], axis: usize| {
        let mut a = [0.0; 7];
        let mut power = 1.0;
        for v in a.iter_mut().take(5) {
            *v = p[axis] * power;
            power *= p[2];
        }
        a[5 + axis] = 1.0;
        a
    };
    for (p, uv) in samples(0.25, false)? {
        for (axis, measured) in uv.iter().enumerate() {
            let a = row(p, axis);
            for i in 0..7 {
                atb[i] += a[i] * measured;
                for j in 0..7 {
                    ata[i][j] += a[i] * a[j];
                }
            }
        }
    }
    for i in 0..7 {
        let pivot = (i..7)
            .max_by(|a, b| ata[*a][i].abs().total_cmp(&ata[*b][i].abs()))
            .ok_or_else(|| Error::MissingCalibration("empty calibration fit".into()))?;
        ata.swap(i, pivot);
        atb.swap(i, pivot);
        let d = ata[i][i];
        if d.abs() < 1e-12 {
            return Err(Error::MissingCalibration("singular calibration fit".into()));
        }
        for value in ata[i].iter_mut().skip(i) {
            *value /= d;
        }
        atb[i] /= d;
        for k in 0..7 {
            if k == i {
                continue;
            }
            let m = ata[k][i];
            let pivot_row = ata[i];
            for (value, pivot) in ata[k].iter_mut().zip(pivot_row).skip(i) {
                *value -= m * pivot;
            }
            atb[k] -= m * atb[i];
        }
    }
    // Radial coefficients are normalized by the fitted focal length. A
    // nonpositive or numerically zero seed cannot define that normalization.
    let focal_floor = f64::EPSILON.sqrt() * f64::from(width.max(height));
    if !atb.iter().all(|value| value.is_finite()) || atb[0] <= focal_floor {
        return Err(Error::MissingCalibration(
            "calibration fit has no finite positive focal initialization".into(),
        ));
    }
    // Refine full supported model, including anisotropy, skew and tangential terms.
    let mut parameters = [
        atb[0],
        atb[5],
        atb[6],
        atb[1] / atb[0],
        atb[2] / atb[0],
        atb[3] / atb[0],
        atb[4] / atb[0],
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let training = samples(0.25, false)?;
    refine(&mut parameters, &training)?;
    let validation = samples(0.75, true)?;
    let mut sum = 0.0;
    let mut maximum: f64 = 0.0;
    let mut evaluated_theta: f64 = 0.0;
    let mut sectors = [0usize; 8];
    for (p, uv) in &validation {
        evaluated_theta = evaluated_theta.max(p[2].sqrt());
        let angle = p[1].atan2(p[0]).rem_euclid(std::f64::consts::TAU);
        let sector = ((angle / std::f64::consts::TAU * 8.0) as usize).min(7);
        sectors[sector] += 1;
        let predicted = project(parameters, *p);
        let e = (predicted[0] - uv[0]).hypot(predicted[1] - uv[1]);
        sum += e * e;
        maximum = maximum.max(e);
    }
    let rms = (sum / validation.len() as f64).sqrt();
    let residuals_pass = rms <= 0.25 && maximum <= 1.0;
    let initialization = initialization(
        parameters,
        &training,
        &validation,
        residuals_pass,
        width,
        height,
    );
    let valid = initialization.status == "validated";
    let xml = if valid {
        initialization.xml.clone()
    } else {
        None
    };
    Ok(MetashapeFit {
        status: if valid { "validated" } else { "rejected" }.into(),
        rms_px: rms,
        max_px: maximum,
        validation_samples: validation.len(),
        maximum_theta_rad: evaluated_theta,
        declared_maximum_theta_rad: theta_max,
        support_ellipse_center_px: center,
        support_ellipse_radii_px: radii,
        validation_boundary_samples: 48,
        validation_sector_samples: sectors,
        xml,
        initialization,
    })
}

fn calibration_xml(parameters: [f64; 11], width: u32, height: u32) -> String {
    let mut xml = format!("<?xml version=\"1.0\"?>\n<calibration><projection>fisheye</projection><width>{width}</width><height>{height}</height>");
    for (name, value) in [
        "f", "cx", "cy", "k1", "k2", "k3", "k4", "b1", "b2", "p1", "p2",
    ]
    .iter()
    .zip(parameters)
    {
        let value = match *name {
            "cx" => value - width as f64 / 2.0,
            "cy" => value - height as f64 / 2.0,
            _ => value,
        };
        xml.push_str(&format!("<{name}>{value}</{name}>"));
    }
    xml.push_str("</calibration>\n");
    xml
}

// Residual size is intentionally not an initialization gate. Check the complete
// fitted model's local Jacobian on both grids, including the optical center and
// independently sampled source-support boundaries. This is a sampled local
// nonfolding check, not a claim of global invertibility outside tested support.
fn initialization(
    p: [f64; 11],
    training: &[([f64; 3], [f64; 2])],
    validation: &[([f64; 3], [f64; 2])],
    strict_valid: bool,
    width: u32,
    height: u32,
) -> MetashapeInitialization {
    let reason = if !p.iter().all(|v| v.is_finite()) {
        Some("nonfinite_initialization")
    } else if p[0] <= 0.0 || p[0] + p[7] <= 0.0 {
        Some("nonpositive_focal_initialization")
    } else if training.is_empty()
        || validation.is_empty()
        || training
            .iter()
            .chain(validation)
            .any(|(point, _)| !locally_nonfolding(p, *point))
    {
        Some("folding_or_singular_initialization")
    } else {
        None
    };
    MetashapeInitialization {
        status: if reason.is_some() {
            "unavailable"
        } else if strict_valid {
            "validated"
        } else {
            "approximate"
        },
        xml: reason.is_none().then(|| calibration_xml(p, width, height)),
        requires_refinement: reason.is_none() && !strict_valid,
        reason: reason
            .or((!strict_valid).then_some("strict_projection_validation_rejected"))
            .map(str::to_owned),
    }
}

fn locally_nonfolding(p: [f64; 11], point: [f64; 3]) -> bool {
    let [x, y, r2] = point;
    let radial = 1.0 + r2 * (p[3] + r2 * (p[4] + r2 * (p[5] + r2 * p[6])));
    let derivative = p[3] + r2 * (2.0 * p[4] + r2 * (3.0 * p[5] + r2 * 4.0 * p[6]));
    let xx = radial + 2.0 * x * x * derivative + 6.0 * p[9] * x + 2.0 * p[10] * y;
    let yy = radial + 2.0 * y * y * derivative + 6.0 * p[10] * y + 2.0 * p[9] * x;
    let xy = 2.0 * x * y * derivative + 2.0 * p[9] * y + 2.0 * p[10] * x;
    // Positive definite distortion derivative excludes radial reversal as well
    // as orientation-reversing folds. Normalize the determinant tolerance so
    // output resolution and pixel residuals do not affect this gate.
    let scale = xx.abs().max(yy.abs()).max(xy.abs());
    let determinant = (xx / scale) * (yy / scale) - (xy / scale).powi(2);
    project(p, point).iter().all(|v| v.is_finite())
        && [xx, yy, xy, determinant].iter().all(|v| v.is_finite())
        && xx > 0.0
        && yy > 0.0
        && determinant > 64.0 * f64::EPSILON
}

fn project(p: [f64; 11], point: [f64; 3]) -> [f64; 2] {
    let [x, y, r2] = point;
    let radial = 1.0 + r2 * (p[3] + r2 * (p[4] + r2 * (p[5] + r2 * p[6])));
    let xd = x * radial + p[9] * (r2 + 2.0 * x * x) + 2.0 * p[10] * x * y;
    let yd = y * radial + p[10] * (r2 + 2.0 * y * y) + 2.0 * p[9] * x * y;
    [p[1] + (p[0] + p[7]) * xd + p[8] * yd, p[2] + p[0] * yd]
}
fn refine(parameters: &mut [f64; 11], data: &[([f64; 3], [f64; 2])]) -> Result<()> {
    let cost = |p: [f64; 11]| {
        data.iter()
            .map(|(x, y)| {
                let v = project(p, *x);
                (v[0] - y[0]).powi(2) + (v[1] - y[1]).powi(2)
            })
            .sum::<f64>()
    };
    let mut damping = 1e-4;
    for _ in 0..40 {
        let mut normal = [[0.0; 11]; 11];
        let mut rhs = [0.0; 11];
        for (point, target) in data {
            let predicted = project(*parameters, *point);
            let mut derivatives = [[0.0; 2]; 11];
            for i in 0..11 {
                let h = 1e-6 * parameters[i].abs().max(1.0);
                let mut p = *parameters;
                p[i] += h;
                let v = project(p, *point);
                derivatives[i] = [(v[0] - predicted[0]) / h, (v[1] - predicted[1]) / h];
            }
            for i in 0..11 {
                for axis in 0..2 {
                    rhs[i] += derivatives[i][axis] * (target[axis] - predicted[axis]);
                    for j in 0..11 {
                        normal[i][j] += derivatives[i][axis] * derivatives[j][axis];
                    }
                }
            }
        }
        for (i, row) in normal.iter_mut().enumerate() {
            row[i] += damping * row[i].max(1e-12);
        }
        for i in 0..11 {
            let pivot = (i..11)
                .max_by(|a, b| normal[*a][i].abs().total_cmp(&normal[*b][i].abs()))
                .ok_or_else(|| Error::MissingCalibration("empty nonlinear fit".into()))?;
            normal.swap(i, pivot);
            rhs.swap(i, pivot);
            let d = normal[i][i];
            if d.abs() < 1e-15 {
                return Err(Error::MissingCalibration(
                    "singular nonlinear calibration".into(),
                ));
            }
            for value in normal[i].iter_mut().skip(i) {
                *value /= d;
            }
            rhs[i] /= d;
            for k in 0..11 {
                if k == i {
                    continue;
                }
                let m = normal[k][i];
                let pivot_row = normal[i];
                for (value, pivot) in normal[k].iter_mut().zip(pivot_row).skip(i) {
                    *value -= m * pivot;
                }
                rhs[k] -= m * rhs[i];
            }
        }
        let candidate = std::array::from_fn(|i| parameters[i] + rhs[i]);
        if cost(candidate) < cost(*parameters) {
            *parameters = candidate;
            damping = (damping * 0.3).max(1e-12);
            if rhs.iter().map(|v| v.abs()).fold(0.0, f64::max) < 1e-9 {
                break;
            }
        } else {
            damping *= 10.0;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initialization_rejects_nonfinite_nonpositive_and_folded_models() {
        let good = [
            1000.0, 1440.0, 1440.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        let grid = vec![
            ([0.0, 0.0, 0.0], [1440.0, 1440.0]),
            ([1.0, 0.0, 1.0], [2440.0, 1440.0]),
        ];
        for (index, value, reason) in [
            (0, f64::NAN, "nonfinite_initialization"),
            (1, f64::INFINITY, "nonfinite_initialization"),
            (0, 0.0, "nonpositive_focal_initialization"),
            (7, -1001.0, "nonpositive_focal_initialization"),
            (3, -1.0, "folding_or_singular_initialization"),
            (9, -0.3, "folding_or_singular_initialization"),
        ] {
            let mut p = good;
            p[index] = value;
            let seed = initialization(p, &grid, &grid, false, 2880, 2880);
            assert_eq!(seed.status, "unavailable");
            assert_eq!(seed.reason.as_deref(), Some(reason));
            assert!(seed.xml.is_none());
            assert!(!seed.requires_refinement);
        }
    }

    #[test]
    fn approximate_initialization_has_no_pixel_residual_cap() {
        let parameters = [
            1000.0, 1440.0, 1440.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        // Arbitrarily large target residuals do not disqualify a sound local model.
        let grid = vec![
            ([0.0, 0.0, 0.0], [1e9, -1e9]),
            ([1.0, 0.0, 1.0], [1e9, -1e9]),
        ];
        let seed = initialization(parameters, &grid, &grid, false, 2880, 2880);
        assert_eq!(seed.status, "approximate");
        assert!(seed.requires_refinement);
        assert_eq!(
            seed.reason.as_deref(),
            Some("strict_projection_validation_rejected")
        );
        assert!(seed.xml.unwrap().contains("<cx>0</cx>"));
        let validated = initialization(parameters, &grid, &grid, true, 2880, 2880);
        assert_eq!(validated.status, "validated");
        assert!(!validated.requires_refinement);
        assert!(validated.reason.is_none());
    }

    /// Opt-in native-data qualification writes only into a newly created scratch directory.
    #[test]
    #[ignore = "requires native calibration JSON and a new scratch output directory"]
    fn native_calibration_initialization_scratch() {
        let input =
            std::env::var_os("FRAMEFORGE_NATIVE_CALIBRATION").expect("native calibration JSON");
        let output = std::path::PathBuf::from(
            std::env::var_os("FRAMEFORGE_NATIVE_CALIBRATION_OUTPUT")
                .expect("new scratch directory"),
        );
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
        let calibration: ResolvedCalibration =
            serde_json::from_value(value["native"].clone()).unwrap();
        std::fs::create_dir(&output).unwrap();
        for (i, label) in ["A", "B"].iter().enumerate() {
            let fit = fit_metashape(
                &calibration,
                i,
                value["width"].as_u64().unwrap() as u32,
                value["height"].as_u64().unwrap() as u32,
            )
            .unwrap();
            std::fs::write(
                output.join(format!("{label}-projection.json")),
                serde_json::to_vec_pretty(&fit).unwrap(),
            )
            .unwrap();
            std::fs::write(
                output.join(format!("{label}-initialization.json")),
                serde_json::to_vec_pretty(&fit.initialization).unwrap(),
            )
            .unwrap();
            if let Some(xml) = &fit.initialization.xml {
                std::fs::write(output.join(format!("{label}-initialization.xml")), xml).unwrap();
            }
            assert_eq!(fit.status, "rejected");
            assert_eq!(fit.initialization.status, "approximate");
            assert!(fit.xml.is_none());
            assert!(fit.initialization.requires_refinement);
        }
    }

    #[test]
    fn rectangular_resize_preserves_source_support_and_checks_boundaries() {
        let mut calibration =
            crate::calibration::synthetic_dual_fisheye_calibration(100, 100).unwrap();
        let geometry = crate::calibration::ResolvedLensGeometry {
            full_fov_degrees: 200.0,
            blend_angle_degrees: 190.0,
            blend_angle_recorded: false,
        };
        calibration.lens_geometry = [Some(geometry); 2];
        for lens in &mut calibration.lenses {
            // Exercise the native Y-down projection path, not the old
            // synthetic renderer's Y-up compatibility projection.
            lens.lens_type = 1;
            lens.model = crate::calibration::LensProjectionModel::PinholePolynomialV2;
            lens.radius = Some(50.0);
            lens.fx = 50.0;
            lens.fy = 50.0;
            lens.distortion_coefficients = vec![1.0, 0.0, 0.0, 0.0];
            lens.refresh_polynomial_projection().unwrap();
        }
        let square = fit_metashape(&calibration, 0, 100, 100).unwrap();
        let wide = fit_metashape(&calibration, 0, 200, 100).unwrap();
        assert_eq!(square.status, "validated");
        assert_eq!(wide.status, "validated");
        assert_eq!(wide.initialization.status, "validated");
        assert_eq!(wide.initialization.xml, wide.xml);
        assert!(!wide.initialization.requires_refinement);
        assert!(serde_json::to_value(&wide)
            .unwrap()
            .get("initialization")
            .is_none());
        assert_eq!(wide.support_ellipse_radii_px, [100.0, 50.0]);
        assert_eq!(wide.validation_boundary_samples, 48);
        assert!(wide.validation_sector_samples.iter().all(|n| *n > 0));
        assert!((square.maximum_theta_rad - wide.maximum_theta_rad).abs() < 1e-12);
        let expected_boundary = (1.0
            / calibration.lenses[0]
                .polynomial_projection
                .unwrap()
                .focal_scale)
            .min(geometry.half_fov_radians());
        assert!((wide.maximum_theta_rad - expected_boundary).abs() < 1e-9);
        assert!(wide.maximum_theta_rad <= wide.declared_maximum_theta_rad);
    }

    #[test]
    fn exact_transfer_of_a_folding_native_polynomial_cannot_publish_xml() {
        let mut calibration =
            crate::calibration::synthetic_dual_fisheye_calibration(100, 100).unwrap();
        calibration.lens_geometry[0] = Some(crate::calibration::ResolvedLensGeometry {
            full_fov_degrees: 200.0,
            blend_angle_degrees: 190.0,
            blend_angle_recorded: false,
        });
        let lens = &mut calibration.lenses[0];
        lens.lens_type = 1;
        lens.model = crate::calibration::LensProjectionModel::PinholePolynomialV2;
        lens.radius = Some(10.0);
        lens.fx = 10.0;
        lens.fy = 10.0;
        // r = f θ (1 − 0.2 θ²) is represented exactly by Metashape, but
        // dr/dθ changes sign at sqrt(1/0.6) within this 100° half-FOV.
        lens.distortion_coefficients = vec![1.0, 0.0, -0.2 / 3282.806350011744, 0.0];
        lens.refresh_polynomial_projection().unwrap();
        let fit = fit_metashape(&calibration, 0, 100, 100).unwrap();
        assert!(fit.rms_px < 1e-6 && fit.max_px < 1e-6);
        assert_eq!(fit.status, "rejected");
        assert!(fit.xml.is_none());
        assert_eq!(fit.initialization.status, "unavailable");
        assert!(fit.initialization.xml.is_none());
        assert_eq!(
            fit.initialization.reason.as_deref(),
            Some("folding_or_singular_initialization")
        );
    }

    #[test]
    fn rejects_legacy_synthetic_axis_convention_before_numerical_fitting() {
        let calibration = crate::calibration::synthetic_dual_fisheye_calibration(100, 100).unwrap();
        let error = fit_metashape(&calibration, 0, 100, 100).unwrap_err();
        assert!(error.to_string().contains("synthetic Y-up projection"));
    }

    #[test]
    fn recovers_affine_and_tangential_terms_on_independent_grid() {
        let truth = [
            1000.0, 1441.0, 1430.0, 0.01, -0.002, 0.0002, 0.0, 8.0, 2.0, 0.001, -0.002,
        ];
        let data: Vec<_> = (1..30)
            .flat_map(|r| {
                (0..32).map(move |a| {
                    let t = r as f64 / 25.0;
                    let phi = a as f64 * std::f64::consts::TAU / 32.0;
                    let point = [t * phi.cos(), t * phi.sin(), t * t];
                    (point, project(truth, point))
                })
            })
            .collect();
        let mut fit = [
            990.0, 1440.0, 1440.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        refine(&mut fit, &data).unwrap();
        for a in 0..100 {
            let t = (a as f64 + 0.4) / 90.0;
            let point = [t * 0.6, t * 0.8, t * t];
            let x = project(fit, point);
            let y = project(truth, point);
            assert!((x[0] - y[0]).hypot(x[1] - y[1]) < 1e-5);
        }
    }
}
