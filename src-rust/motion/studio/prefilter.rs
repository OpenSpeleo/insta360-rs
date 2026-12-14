//! Constructor-default jitter suppression and optional FIR prefilter.

use crate::{Error, Result};

/// Intermediate sample presented to Studio's prefilter before axis alignment.
/// The three vectors retain the worker's native units. The first two contain
/// acceleration and angular velocity, respectively. The third passes through
/// the same filtering without assuming a physical interpretation.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct StudioGyroSample {
    pub vectors: [[f64; 3]; 3],
    /// Preserved from one of the input rows without clock conversion.
    pub timestamp: f64,
}

// Constructor taps captured from createFIRCoefs(20, 300, 13). Keep each
// binary64 value separately because the right side is not a bitwise mirror.
const TAPS: [f64; 13] = [
    0.0,
    0.003320301245878508,
    0.019584249574752983,
    0.053611567747288695,
    0.10066945860905652,
    0.14699081721650886,
    0.1758236056065144,
    0.1758236056065144,
    0.1469908172165089,
    0.10066945860905656,
    0.05361156774728869,
    0.019584249574753024,
    0.003320301245878505,
];

/// Three-sample jitter rejection followed optionally by the default FIR.
/// Construct a fresh value for each independent run. Explicit filter overrides
/// and the batch dispatcher's special handling of its first output are outside
/// this primitive.
#[derive(Debug, Clone)]
pub struct StudioGyroPrefilter {
    history: [StudioGyroSample; 2],
    received: usize,
    fir: Option<[StudioGyroSample; TAPS.len()]>,
}

impl StudioGyroPrefilter {
    /// Select the optional FIR explicitly, after resolving the caller's settings.
    pub fn new(use_default_fir: bool) -> Self {
        Self {
            history: [StudioGyroSample::default(); 2],
            received: 0,
            fir: use_default_fir.then_some([StudioGyroSample::default(); TAPS.len()]),
        }
    }

    /// Feed one worker sample. The first two inputs establish the window.
    /// The third and later inputs each produce one output. No synthetic tail
    /// samples are added. A rejected non-finite input leaves the state intact.
    pub fn push(&mut self, sample: StudioGyroSample) -> Result<Option<StudioGyroSample>> {
        if !sample.timestamp.is_finite() || sample.vectors.iter().flatten().any(|x| !x.is_finite())
        {
            return Err(Error::InvalidMedia("non-finite Studio gyro sample".into()));
        }
        if self.received < 2 {
            self.history[self.received] = sample;
            self.received += 1;
            return Ok(None);
        }
        let [left, middle] = self.history;
        let mut cleaned = middle;
        let products: [f64; 3] = std::array::from_fn(|i| {
            let v = middle.vectors[1][i];
            (v - left.vectors[1][i]) * (v - sample.vectors[1][i])
        });
        let score = (products[0] + products[1]) + products[2];
        if !score.is_finite() {
            return Err(Error::InvalidMedia("gyro jitter score overflow".into()));
        }
        if score > 25.0 * (2.0 * 25.0) {
            cleaned.vectors = std::array::from_fn(|v| {
                std::array::from_fn(|i| (left.vectors[v][i] + sample.vectors[v][i]) * 0.5)
            });
            if cleaned.vectors.iter().flatten().any(|x| !x.is_finite()) {
                return Err(Error::InvalidMedia("gyro interpolation overflow".into()));
            }
        }
        self.history = [middle, sample];
        let Some(fir) = &mut self.fir else {
            return Ok(Some(cleaned));
        };
        fir.rotate_left(1);
        fir[TAPS.len() - 1] = cleaned;
        self.received = (self.received + 1).min(TAPS.len() + 2);
        let count = self.received - 2;
        let start = TAPS.len() - count;
        let mut result = StudioGyroSample {
            timestamp: fir[start + count / 2].timestamp,
            ..StudioGyroSample::default()
        };
        // An incomplete window uses a suffix of the taps without normalization.
        for (row, tap) in fir[start..].iter().zip(&TAPS[start..]) {
            for (dst, src) in result
                .vectors
                .iter_mut()
                .flatten()
                .zip(row.vectors.iter().flatten())
            {
                *dst += src * tap;
            }
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_default_fir_taps_match_the_constructor_bit_for_bit() {
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/studio_reference/filters.json"))
                .unwrap();
        let bits = serde_json::json!(TAPS.map(f64::to_bits));
        for case in reference["prefilters"].as_array().unwrap() {
            assert_eq!(case["coefficients"], bits);
        }
    }
}
