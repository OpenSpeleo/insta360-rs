//! Opt-in SDR processing after projection, camera color conversion and restoration.
//! A renderer owns its models and its history. No full panorama is retained.
use crate::{PanoramaFrame, Result, StitchConfig};

/// Applies the renderer's ColorPlus stage to independent, already restored
/// panorama stills. Reuses the model, never the previous image's color curve.
#[cfg(feature = "ai-stitching")]
pub struct StillColorPlus(Enhancements);

#[cfg(feature = "ai-stitching")]
impl StillColorPlus {
    /// Loads the same verified model as the panorama renderer.
    pub fn new() -> Result<Self> {
        Enhancements::new(&StitchConfig {
            color_plus: true,
            ..Default::default()
        })
        .map(Self)
    }

    /// Analyzes this image alone and returns its corrected pixels.
    pub fn process(&mut self, frame: PanoramaFrame) -> Result<PanoramaFrame> {
        self.0.reset();
        self.0.process(frame, 0)
    }
}

#[derive(Default)]
pub(super) struct Enhancements {
    #[cfg(feature = "ai-stitching")]
    color: Option<models::ColorPlus>,
    #[cfg(feature = "ai-stitching")]
    flicker: Option<models::Deflicker>,
    last_timestamp: Option<i64>,
}

impl Enhancements {
    pub(super) fn new(config: &StitchConfig) -> Result<Self> {
        #[cfg(feature = "ai-stitching")]
        {
            Ok(Self {
                color: config.color_plus.then(models::ColorPlus::new).transpose()?,
                flicker: config.deflicker.then(models::Deflicker::new).transpose()?,
                last_timestamp: None,
            })
        }
        #[cfg(not(feature = "ai-stitching"))]
        {
            if config.color_plus || config.deflicker {
                return Err(crate::Error::MissingCapability(
                    "ColorPlus and deflicker require the ai-stitching feature".into(),
                ));
            }
            Ok(Self::default())
        }
    }

    pub(super) fn enabled(&self) -> bool {
        #[cfg(feature = "ai-stitching")]
        {
            self.color.is_some() || self.flicker.is_some()
        }
        #[cfg(not(feature = "ai-stitching"))]
        {
            false
        }
    }

    pub(super) fn reset(&mut self) {
        self.last_timestamp = None;
    }

    pub(super) fn process(
        &mut self,
        frame: PanoramaFrame,
        timestamp: i64,
    ) -> Result<PanoramaFrame> {
        #[cfg(not(feature = "ai-stitching"))]
        {
            let _ = timestamp;
            Ok(frame)
        }
        #[cfg(feature = "ai-stitching")]
        {
            if !self.enabled() {
                return Ok(frame);
            }
            let (width, height) = (frame.width(), frame.height());
            let mut pixels = frame.into_rgb8();
            // A failed inference must not let a later frame continue a partial update.
            let previous = self.last_timestamp.take().and_then(|last| {
                timestamp
                    .checked_sub(last)
                    .filter(|delta| (1..200_000).contains(delta))
            });
            if let Some(model) = &mut self.flicker {
                model.apply(&mut pixels, width, height, previous)?;
            }
            if let Some(model) = &mut self.color {
                model.apply(&mut pixels, width, height, previous)?;
            }
            self.last_timestamp = Some(timestamp);
            PanoramaFrame::new(width, height, pixels)
        }
    }
}

#[cfg(feature = "ai-stitching")]
mod models {
    use crate::assets::{AssetPolicy, BundledAssetProvider};
    use crate::color::CubeLut;
    use crate::mnn::{BackendPreference, Model, COLOR_PLUS_MODEL_ID, DEFLICKER_MODEL_ID};
    use crate::underwater::resize::rgb8;
    use crate::Result;
    use rayon::prelude::*;

    fn open(name: &str, id: u32) -> Result<Model> {
        let asset = BundledAssetProvider::manifest()?
            .load_verified(&BundledAssetProvider, name, AssetPolicy::Required)?
            .expect("required asset");
        Model::open_with_backend(&asset.bytes, id, 1, BackendPreference::Auto)
    }

    pub(super) struct ColorPlus {
        model: Model,
        resized: Vec<u8>,
        input: Vec<f32>,
        output: Vec<f32>,
        lut: CubeLut,
    }

    impl ColorPlus {
        pub(super) fn new() -> Result<Self> {
            Ok(Self {
                model: open("desktop-colorplus-lut", COLOR_PLUS_MODEL_ID)?,
                resized: vec![0; 3 * 256 * 256],
                input: vec![0.; 3 * 256 * 256],
                output: vec![0.; 3 * 33 * 33 * 33],
                lut: CubeLut::color_plus(),
            })
        }

        pub(super) fn apply(
            &mut self,
            pixels: &mut [u8],
            width: u32,
            height: u32,
            elapsed: Option<i64>,
        ) -> Result<()> {
            rgb8(
                pixels,
                width as usize,
                height as usize,
                &mut self.resized,
                256,
                256,
            );
            for (index, pixel) in self.resized.as_chunks::<3>().0.iter().enumerate() {
                for (c, &channel) in pixel.iter().enumerate() {
                    self.input[c * 256 * 256 + index] = f32::from(channel) / 255.;
                }
            }
            self.model.run(&[&self.input], &mut [&mut self.output])?;
            // Studio's base profile analyzes every frame and uses a 0.1 update weight.
            let weight = if elapsed.is_some() { 0.1 } else { 1.0 };
            self.lut.update_color_plus(&self.output, weight);
            self.lut.apply_rgb8(pixels)
        }
    }

    const WIDTH: usize = 960;
    const HEIGHT: usize = 544;
    const STRIDE: usize = 4;
    const GRID: usize = WIDTH * HEIGHT / (STRIDE * STRIDE);

    pub(super) struct Deflicker {
        model: Model,
        resized: Vec<u8>,
        current: Vec<f32>,
        previous: Vec<f32>,
        flow: Vec<f32>,
        ratios: Vec<f32>,
        gain: f32,
    }

    impl Deflicker {
        pub(super) fn new() -> Result<Self> {
            Ok(Self {
                model: open("desktop-deflicker-86ccba0d", DEFLICKER_MODEL_ID)?,
                resized: vec![0; WIDTH * HEIGHT * 3],
                current: vec![0.; WIDTH * HEIGHT],
                previous: vec![0.; WIDTH * HEIGHT],
                flow: vec![0.; GRID * 2],
                ratios: Vec::with_capacity(GRID),
                gain: 1.,
            })
        }

        pub(super) fn apply(
            &mut self,
            pixels: &mut [u8],
            width: u32,
            height: u32,
            elapsed: Option<i64>,
        ) -> Result<()> {
            rgb8(
                pixels,
                width as usize,
                height as usize,
                &mut self.resized,
                WIDTH,
                HEIGHT,
            );
            for (luma, rgb) in self.current.iter_mut().zip(self.resized.as_chunks::<3>().0) {
                *luma = (0.299 * f32::from(rgb[0])
                    + 0.587 * f32::from(rgb[1])
                    + 0.114 * f32::from(rgb[2]))
                .round();
            }
            if let Some(delta) = elapsed {
                self.model
                    .run(&[&self.previous, &self.current], &mut [&mut self.flow])?;
                let ratio = self.exposure_ratio();
                // Causal low-pass in log exposure. Limit gain to avoid amplifying
                // noise and reset on cuts or an unsupported brightness change.
                let retained = (-(delta as f32) / 100_000.).exp();
                self.gain = ratio.map_or(1., |r| (self.gain * r).powf(retained).clamp(0.8, 1.25));
                if self.gain != 1. {
                    pixels.par_chunks_mut(12_288).for_each(|chunk| {
                        for value in chunk {
                            *value = (f32::from(*value) * self.gain).round() as u8;
                        }
                    });
                }
            } else {
                self.gain = 1.;
            }
            std::mem::swap(&mut self.current, &mut self.previous);
            Ok(())
        }

        // Use the forward field to compensate motion for exposure estimation only.
        // The output is never spatially resampled. Horizontal indices wrap in a panorama.
        fn exposure_ratio(&mut self) -> Option<f32> {
            self.ratios.clear();
            for i in 0..GRID {
                let x = (i % (WIDTH / STRIDE)) * STRIDE + STRIDE / 2;
                let y = (i / (WIDTH / STRIDE)) * STRIDE + STRIDE / 2;
                let a = self.previous[y * WIDTH + x];
                let tx = (x as f32 + self.flow[i] * STRIDE as f32).round();
                let ty = (y as f32 + self.flow[i + GRID] * STRIDE as f32).round();
                if !(0.0..HEIGHT as f32).contains(&ty) || tx.abs() > (2 * WIDTH) as f32 {
                    continue;
                }
                let b = self.current
                    [ty as usize * WIDTH + (tx as isize).rem_euclid(WIDTH as isize) as usize];
                if (16.0..=239.0).contains(&a) && (16.0..=239.0).contains(&b) {
                    self.ratios.push(a / b);
                }
            }
            let n = self.ratios.len();
            if n < GRID / 4 {
                return None;
            }
            let median = *self.ratios.select_nth_unstable_by(n / 2, f32::total_cmp).1;
            let inliers = self
                .ratios
                .iter()
                .filter(|&&x| (x - median).abs() <= 0.08 * median)
                .count();
            ((0.67..=1.5).contains(&median) && inliers * 2 > n).then_some(median)
        }
    }

    #[test]
    fn deflicker_motion_uses_forward_grid_units() {
        // Translate a texture eight pixels to the right. The output vectors
        // should point forward by two cells on the quarter-resolution grid.
        let texture = |shift: usize| {
            let mut rgb = Vec::with_capacity(WIDTH * HEIGHT * 3);
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let cell = (y / 7 * WIDTH + (x + WIDTH - shift) % WIDTH / 7) as u32;
                    let seed = cell.wrapping_mul(0x9e3779b9);
                    let value = 40 + ((seed ^ (seed >> 13)) % 170) as u8;
                    rgb.extend_from_slice(&[value; 3]);
                }
            }
            rgb
        };
        let mut model = Deflicker::new().unwrap();
        model
            .apply(&mut texture(0), WIDTH as u32, HEIGHT as u32, None)
            .unwrap();
        model
            .apply(&mut texture(8), WIDTH as u32, HEIGHT as u32, Some(33_333))
            .unwrap();
        for (field, expected) in model
            .flow
            .as_chunks_mut::<GRID>()
            .0
            .iter_mut()
            .zip([2., 0.])
        {
            let median = *field.select_nth_unstable_by(GRID / 2, f32::total_cmp).1;
            assert!((median - expected).abs() < 0.5, "{median}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(level: u8) -> PanoramaFrame {
        PanoramaFrame::new(128, 64, vec![level; 128 * 64 * 3]).unwrap()
    }

    #[test]
    fn disabled_preserves_bytes_and_older_settings() {
        let mut encoded = serde_json::to_value(StitchConfig::default()).unwrap();
        for key in ["color_plus", "deflicker"] {
            encoded.as_object_mut().unwrap().remove(key);
        }
        let config: StitchConfig = serde_json::from_value(encoded).unwrap();
        let mut session = Enhancements::new(&config).unwrap();
        assert!(!session.enabled());
        let original = frame(124);
        let bytes = original.as_rgb8().as_ptr();
        assert_eq!(
            session.process(original, 0).unwrap().as_rgb8().as_ptr(),
            bytes
        );
    }

    #[test]
    #[cfg(feature = "ai-stitching")]
    fn deflicker_uses_adjacent_frames_and_resets_at_boundaries() {
        let mut session = Enhancements::new(&StitchConfig {
            deflicker: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(session.process(frame(100), 0).unwrap().as_rgb8()[0], 100);
        let attenuated = session.process(frame(120), 33_333).unwrap();
        assert!((101..120).contains(&attenuated.as_rgb8()[0]));
        for timestamp in [233_333, 233_333, 10] {
            assert_eq!(
                session.process(frame(110), timestamp).unwrap().as_rgb8()[0],
                110
            );
        }
        session.reset();
        assert_eq!(
            session.process(frame(144), 30_000).unwrap().as_rgb8()[0],
            144
        );
        assert_eq!(session.process(frame(42), 60_000).unwrap().as_rgb8()[0], 42);
    }

    #[test]
    #[cfg(feature = "ai-stitching")]
    fn color_plus_uses_model_lut_and_resets_on_seeks() {
        let mut session = Enhancements::new(&StitchConfig {
            color_plus: true,
            ..Default::default()
        })
        .unwrap();
        let colored = || PanoramaFrame::new(128, 64, [168, 112, 49].repeat(128 * 64)).unwrap();
        let first = session.process(colored(), 0).unwrap();
        assert_ne!(first.as_rgb8(), colored().as_rgb8());
        let pixel = first.as_rgb8();
        assert!(pixel[0] > pixel[1] && pixel[1] > pixel[2]);
        session.process(frame(90), 40_000).unwrap();
        session.reset();
        let repeated = session.process(colored(), 50_000).unwrap();
        assert_eq!(&pixel[..3], &repeated.as_rgb8()[..3]);
    }

    #[test]
    #[cfg(not(feature = "ai-stitching"))]
    fn unsupported_models_fail_before_rendering() {
        for flags in [(true, false), (false, true)] {
            let result = Enhancements::new(&StitchConfig {
                color_plus: flags.0,
                deflicker: flags.1,
                ..Default::default()
            });
            assert!(matches!(result, Err(crate::Error::MissingCapability(_))));
        }
    }
}
