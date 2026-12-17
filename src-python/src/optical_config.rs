//! Typed optical and underwater configuration conversions.
use pyo3::prelude::*;

macro_rules! optical_enum {
    ($py:ident, $core:ident, $name:literal, $first:ident $(, $variant:ident)* $(,)?) => {
        #[pyclass(name=$name, module="insta360_rs._native", eq, eq_int, from_py_object, rename_all="SCREAMING_SNAKE_CASE")]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum $py { $first $(, $variant)* }
        impl From<$py> for insta360_rs::$core {
            fn from(value: $py) -> Self { match value { $py::$first => Self::$first, $($py::$variant => Self::$variant),* } }
        }
        impl From<insta360_rs::$core> for $py {
            fn from(value: insta360_rs::$core) -> Self { match value { insta360_rs::$core::$first => Self::$first, $(insta360_rs::$core::$variant => Self::$variant,)* _ => Self::$first } }
        }
    };
}
optical_enum!(
    PyHousing,
    Housing,
    "Housing",
    Auto,
    None,
    VentureCase,
    DiveCase,
    SphericalDiveCase,
    InvisibleDiveCase,
    DiveCasePro
);
optical_enum!(
    PyEnvironment,
    Environment,
    "Environment",
    Auto,
    Air,
    Underwater
);
optical_enum!(
    PyLensAccessory,
    LensAccessory,
    "LensAccessory",
    Auto,
    None,
    ClipOnLensGuard,
    AdhesiveSphereLensGuard,
    ProtectorA,
    ProtectorS,
    ProtectorAS,
    Nd16,
    Nd32,
    Nd64,
    Nd128
);
optical_enum!(
    PyMountingAccessory,
    MountingAccessory,
    "MountingAccessory",
    Auto,
    None,
    DiveBuddy
);
optical_enum!(
    PyUnderwaterColorMode,
    UnderwaterColorMode,
    "UnderwaterColorMode",
    Off,
    Ai
);

/// Named underwater AI presets. Only members of this enum compare as styles.
#[pyclass(
    name = "UnderwaterColorStyle",
    module = "insta360_rs._native",
    eq,
    from_py_object
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PyUnderwaterColorStyle {
    A,
    B,
    C,
    D,
}

impl From<PyUnderwaterColorStyle> for insta360_rs::UnderwaterColorStyle {
    fn from(value: PyUnderwaterColorStyle) -> Self {
        match value {
            PyUnderwaterColorStyle::A => Self::A,
            PyUnderwaterColorStyle::B => Self::B,
            PyUnderwaterColorStyle::C => Self::C,
            PyUnderwaterColorStyle::D => Self::D,
        }
    }
}

#[pyclass(
    name = "UnderwaterColorOptions",
    module = "insta360_rs._native",
    frozen,
    from_py_object
)]
#[derive(Clone, Debug)]
pub(crate) struct PyUnderwaterColorOptions {
    #[pyo3(get)]
    pub mode: PyUnderwaterColorMode,
    #[pyo3(get)]
    pub strength: Option<f32>,
    #[pyo3(get)]
    pub style: Option<PyUnderwaterColorStyle>,
}
impl Default for PyUnderwaterColorOptions {
    fn default() -> Self {
        Self {
            mode: PyUnderwaterColorMode::Off,
            strength: None,
            style: None,
        }
    }
}
#[pymethods]
impl PyUnderwaterColorOptions {
    #[new]
    #[pyo3(signature=(*, mode=None, strength=None, style=None))]
    fn new(
        mode: Option<PyUnderwaterColorMode>,
        strength: Option<f32>,
        style: Option<PyUnderwaterColorStyle>,
    ) -> PyResult<Self> {
        let value = Self {
            mode: mode.unwrap_or(PyUnderwaterColorMode::Off),
            strength,
            style,
        };
        value.to_core().map_err(super::to_py_error)?;
        Ok(value)
    }
    fn __repr__(&self) -> String {
        format!(
            "UnderwaterColorOptions(mode={:?}, strength={:?}, style={:?})",
            self.mode, self.strength, self.style
        )
    }
}
impl PyUnderwaterColorOptions {
    pub fn to_core(&self) -> insta360_rs::Result<insta360_rs::UnderwaterColorOptions> {
        let options = insta360_rs::UnderwaterColorOptions {
            mode: self.mode.into(),
            strength: self.strength,
            style: self.style.map(Into::into),
        };
        options.validate()?;
        Ok(options)
    }
}
pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyHousing>()?;
    module.add_class::<PyEnvironment>()?;
    module.add_class::<PyLensAccessory>()?;
    module.add_class::<PyMountingAccessory>()?;
    module.add_class::<PyUnderwaterColorMode>()?;
    module.add_class::<PyUnderwaterColorStyle>()?;
    module.add_class::<PyUnderwaterColorOptions>()?;
    module.add_class::<PyOpticalConfig>()?;
    module.add_class::<PyOpticalInspection>()?;
    module.add_class::<PyOpticalResolution>()?;
    Ok(())
}

/// Immutable optical settings. Each omitted component uses automatic detection.
#[pyclass(
    name = "OpticalConfig",
    module = "insta360_rs._native",
    frozen,
    eq,
    from_py_object
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PyOpticalConfig(insta360_rs::OpticalConfig);

impl From<insta360_rs::OpticalConfig> for PyOpticalConfig {
    fn from(value: insta360_rs::OpticalConfig) -> Self {
        Self(value)
    }
}

impl From<PyOpticalConfig> for insta360_rs::OpticalConfig {
    fn from(value: PyOpticalConfig) -> Self {
        value.0
    }
}

#[pymethods]
impl PyOpticalConfig {
    #[new]
    #[pyo3(signature = (*, housing=None, environment=None, lens_accessory=None, mounting_accessory=None))]
    pub(crate) fn new(
        housing: Option<PyHousing>,
        environment: Option<PyEnvironment>,
        lens_accessory: Option<PyLensAccessory>,
        mounting_accessory: Option<PyMountingAccessory>,
    ) -> Self {
        Self(insta360_rs::OpticalConfig {
            housing: housing.map(Into::into).unwrap_or_default(),
            environment: environment.map(Into::into).unwrap_or_default(),
            lens_accessory: lens_accessory.map(Into::into).unwrap_or_default(),
            mounting_accessory: mounting_accessory.map(Into::into).unwrap_or_default(),
        })
    }

    #[getter]
    fn housing(&self) -> PyHousing {
        self.0.housing.into()
    }

    #[getter]
    fn environment(&self) -> PyEnvironment {
        self.0.environment.into()
    }

    #[getter]
    fn lens_accessory(&self) -> PyLensAccessory {
        self.0.lens_accessory.into()
    }

    #[getter]
    fn mounting_accessory(&self) -> PyMountingAccessory {
        self.0.mounting_accessory.into()
    }

    pub(crate) fn __repr__(&self) -> String {
        format!(
            "OpticalConfig(housing={:?}, environment={:?}, lens_accessory={:?}, mounting_accessory={:?})",
            self.0.housing, self.0.environment, self.0.lens_accessory, self.0.mounting_accessory
        )
    }
}

#[pyclass(name = "OpticalInspection", module = "insta360_rs._native", frozen)]
#[derive(Clone, Debug)]
pub(crate) struct PyOpticalInspection {
    #[pyo3(get)]
    detected: Option<PyOpticalConfig>,
    #[pyo3(get)]
    evidence: Option<String>,
    #[pyo3(get)]
    encoded_lens_id: Option<u32>,
    #[pyo3(get)]
    ambiguity: Option<String>,
}
impl From<insta360_rs::optics::OpticalInspection> for PyOpticalInspection {
    fn from(value: insta360_rs::optics::OpticalInspection) -> Self {
        Self {
            detected: value.detected.map(Into::into),
            evidence: value.evidence.map(evidence_name),
            encoded_lens_id: value.encoded_lens_id,
            ambiguity: value.ambiguity,
        }
    }
}
#[pyclass(name = "OpticalResolution", module = "insta360_rs._native", frozen)]
#[derive(Clone, Debug)]
pub(crate) struct PyOpticalResolution {
    #[pyo3(get)]
    requested: PyOpticalConfig,
    #[pyo3(get)]
    detected: PyOpticalConfig,
    #[pyo3(get)]
    effective: PyOpticalConfig,
    #[pyo3(get)]
    evidence: String,
    #[pyo3(get)]
    source_lens_id: u32,
    #[pyo3(get)]
    target_lens_id: u32,
    #[pyo3(get)]
    sensor_crop_applied: bool,
    #[pyo3(get)]
    cooling_shell: bool,
    #[pyo3(get)]
    bullet_time: bool,
    #[pyo3(get)]
    guard_material_unknown: bool,
}
impl From<insta360_rs::optics::OpticalResolution> for PyOpticalResolution {
    fn from(value: insta360_rs::optics::OpticalResolution) -> Self {
        Self {
            requested: value.requested.into(),
            detected: value.detected.into(),
            effective: value.effective.into(),
            evidence: evidence_name(value.evidence),
            source_lens_id: value.source_lens_id,
            target_lens_id: value.target_lens_id,
            sensor_crop_applied: value.sensor_crop_applied,
            cooling_shell: value.cooling_shell,
            bullet_time: value.bullet_time,
            guard_material_unknown: value.guard_material_unknown,
        }
    }
}

fn evidence_name(value: insta360_rs::optics::OpticalEvidence) -> String {
    match value {
        insta360_rs::optics::OpticalEvidence::RecordedState => "recorded_state",
        insta360_rs::optics::OpticalEvidence::EncodedLens => "encoded_lens",
        insta360_rs::optics::OpticalEvidence::ImageAlignment => "image_alignment",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta360_rs::UnderwaterColorStyle;

    #[test]
    fn ai_styles_reach_core_without_numeric_conversion() {
        let mode = Some(PyUnderwaterColorMode::Ai);
        let default = PyUnderwaterColorOptions::new(mode, None, None)
            .unwrap()
            .to_core()
            .unwrap();
        assert_eq!(default.style, None);
        assert_eq!(default.effective_style(), UnderwaterColorStyle::A);
        for (style, expected) in [
            (PyUnderwaterColorStyle::A, UnderwaterColorStyle::A),
            (PyUnderwaterColorStyle::B, UnderwaterColorStyle::B),
            (PyUnderwaterColorStyle::C, UnderwaterColorStyle::C),
            (PyUnderwaterColorStyle::D, UnderwaterColorStyle::D),
        ] {
            let options = PyUnderwaterColorOptions::new(mode, None, Some(style)).unwrap();
            assert_eq!(options.to_core().unwrap().style, Some(expected));
        }
    }
}
