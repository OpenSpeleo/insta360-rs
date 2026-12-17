//! Optional timestamps for the same command buffer as the rendered pixels.
//! No extra submissions, mappings or device waits are needed.

const PASSES: u32 = 6;
pub(super) const STITCH: u32 = 4;
pub(super) const PACK: u32 = 5;
pub(super) const BYTES: u64 = PASSES as u64 * 16;

/// Elapsed GPU time in milliseconds. Skipped passes have no duration.
/// These intervals exclude upload, download and any underwater processing.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPassTimings {
    pub radiometry_ms: Option<f64>,
    pub stitch_ms: f64,
    pub pack_ms: Option<f64>,
}

pub(super) struct Queries {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    period_ns: f64,
}

impl Queries {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("stitch pass timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: PASSES * 2,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("stitch timestamp results"),
                size: BYTES,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            period_ns: queue.get_timestamp_period().into(),
        }
    }

    pub fn writes(&self, pass: u32) -> wgpu::ComputePassTimestampWrites<'_> {
        wgpu::ComputePassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(2 * pass),
            end_of_pass_write_index: Some(2 * pass + 1),
        }
    }

    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        destination: &wgpu::Buffer,
        offset: u64,
        radiometry: bool,
        pack: bool,
    ) {
        let first = if radiometry { 0 } else { STITCH };
        let end = if pack { PASSES } else { PACK };
        encoder.resolve_query_set(&self.set, 2 * first..2 * end, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(
            &self.resolve,
            0,
            destination,
            offset,
            u64::from(end - first) * 16,
        );
    }

    pub fn decode(&self, bytes: &[u8], radiometry: bool, pack: bool) -> Option<GpuPassTimings> {
        decode(bytes, self.period_ns, radiometry, pack)
    }
}

fn decode(bytes: &[u8], period_ns: f64, radiometry: bool, pack: bool) -> Option<GpuPassTimings> {
    let mut timestamps = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes);
    let mut duration = || {
        let start = timestamps.next()?;
        let ticks = timestamps.next()?.checked_sub(start)?;
        Some(ticks as f64 * period_ns / 1e6)
    };
    Some(GpuPassTimings {
        radiometry_ms: if radiometry {
            let mut total = 0.;
            for _ in 0..STITCH {
                total += duration()?;
            }
            Some(total)
        } else {
            None
        },
        stitch_ms: duration()?,
        pack_ms: if pack { Some(duration()?) } else { None },
    })
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn timestamps_include_only_dispatched_passes_and_ignore_gaps() {
        let values = [1u64, 3, 11, 15, 18, 25, 32, 39, 45, 76, 77, 80];
        let bytes = bytemuck::cast_slice(&values);
        let all = decode(bytes, 1e6, true, true).unwrap();
        assert_eq!(all.radiometry_ms, Some(20.));
        assert_eq!(all.stitch_ms, 31.);
        assert_eq!(all.pack_ms, Some(3.));
        let stitch = decode(&bytes[64..80], 1e6, false, false).unwrap();
        assert_eq!(stitch.stitch_ms, 31.);
        assert_eq!(stitch.radiometry_ms, None);
        assert_eq!(stitch.pack_ms, None);
        assert!(decode(&[1; 8], 1.0, false, false).is_none());
        assert!(decode(bytemuck::cast_slice(&[3u64, 1]), 1., false, false).is_none());
    }
}
