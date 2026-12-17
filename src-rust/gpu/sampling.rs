//! Specialize the expensive texture reads once per format, independent of
//! frame dimensions. Both lenses always share the input family. Ten-bit
//! byte order and chroma layout remain per-lens parameters.

use super::{GpuAdapterInfo, GpuInputKind, GpuResourceKey, Result};
use std::sync::OnceLock;
use wgpu::{
    ComputePipeline, ComputePipelineDescriptor, Device, PipelineCompilationOptions, ShaderModule,
};

#[derive(Default)]
struct Variants {
    radiometry: OnceLock<[ComputePipeline; 2]>,
    stitch: [OnceLock<ComputePipeline>; 2],
}

pub(super) struct Cache {
    shader: ShaderModule,
    formats: [Variants; 4],
}

pub(super) struct Pipelines {
    pub radiometry: [ComputePipeline; 2],
    pub stitch: ComputePipeline,
}

impl GpuInputKind {
    // Matches INPUT_KIND in stitch_gpu.wgsl.
    fn shader_index(self) -> usize {
        match self {
            Self::Rgb => 0,
            Self::Yuv420 => 1,
            Self::Nv12 => 2,
            Self::Yuv10 { .. } => 3,
        }
    }
}

impl Cache {
    pub fn new(shader: ShaderModule) -> Self {
        Self {
            shader,
            formats: Default::default(),
        }
    }

    pub fn prepare(
        &self,
        device: &Device,
        key: GpuResourceKey,
        adapter: &GpuAdapterInfo,
    ) -> Result<Pipelines> {
        let index = key.input_kind.shader_index();
        let format = &self.formats[index];
        let stitch = &format.stitch[key.single_band as usize];
        if let (Some(radiometry), Some(stitch)) = (format.radiometry.get(), stitch.get()) {
            return Ok(Pipelines {
                radiometry: radiometry.clone(),
                stitch: stitch.clone(),
            });
        }
        // Validate specialization before querying the inferred binding layouts.
        // Keep a failed variant out of the cache so later frames can retry.
        let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let compile = |entry: &str, constants: &[(&str, f64)]| {
            device.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &self.shader,
                entry_point: Some(entry),
                compilation_options: PipelineCompilationOptions {
                    constants,
                    ..Default::default()
                },
                cache: None,
            })
        };
        let input = ("INPUT_KIND", index as f64);
        let pipelines = Pipelines {
            radiometry: format.radiometry.get().cloned().unwrap_or_else(|| {
                ["radiometry_first", "radiometry_second"].map(|entry| compile(entry, &[input]))
            }),
            stitch: stitch.get().cloned().unwrap_or_else(|| {
                compile(
                    "stitch",
                    &[input, ("SINGLE_BAND", f64::from(key.single_band))],
                )
            }),
        };
        super::check_pipeline_errors(
            pollster::block_on(validation.pop()),
            pollster::block_on(out_of_memory.pop()),
            adapter,
        )?;
        format
            .radiometry
            .get_or_init(|| pipelines.radiometry.clone());
        stitch.get_or_init(|| pipelines.stitch.clone());
        Ok(pipelines)
    }
}
