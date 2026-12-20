//! Stage comparisons against isolated Studio ARM64 execution, without vendor binaries at runtime.
use insta360_rs::motion::studio::{StudioBatch, StudioFilter, StudioReadout};
use serde::Deserialize;

#[path = "common/studio.rs"]
mod studio;

#[derive(Deserialize)]
struct Time {
    exposure_ms: f64,
    delay_ms: f64,
    shutter_seconds: f64,
    sweep_ms: f64,
    filter_type: u8,
    effective_delay_ms: Option<f64>,
    center_ms: Option<f64>,
    #[serde(default)]
    seconds_bits: Vec<u64>,
}
#[derive(Deserialize)]
struct Grids {
    development: Vec<Time>,
    held_out: Vec<Time>,
}
#[derive(Deserialize)]
struct Batch {
    requested_filter: u8,
    timestamps: Vec<f64>,
    prior_interval: f64,
    interval: f64,
    selected_filter: u8,
    error: Option<i32>,
}
#[derive(Deserialize)]
struct Stages {
    timing: Vec<Time>,
    batch_dispatch: Vec<Batch>,
}
fn filter(id: u8) -> StudioFilter {
    match id {
        6 => StudioFilter::Filter,
        10 => StudioFilter::BoxGravity,
        21 => StudioFilter::OfflineVqf,
        _ => panic!("unknown reference filter {id}"),
    }
}
#[test]
fn studio_exposure_center_and_every_readout_sample_are_bit_exact() {
    let grids: Grids = serde_json::from_str(include_str!("studio_reference/readout.json")).unwrap();
    let stages: Stages =
        serde_json::from_str(include_str!("studio_reference/motion.json")).unwrap();
    for row in stages
        .timing
        .into_iter()
        .chain(grids.development)
        .chain(grids.held_out)
    {
        let time = StudioReadout::for_exposure(
            row.exposure_ms,
            row.delay_ms,
            row.shutter_seconds,
            row.sweep_ms,
            filter(row.filter_type),
        )
        .unwrap();
        assert_eq!(
            time.as_ref().map(|t| t.effective_delay_ms),
            row.effective_delay_ms
        );
        assert_eq!(time.as_ref().map(|t| t.center_ms), row.center_ms);
        if !row.seconds_bits.is_empty() {
            let actual = time.unwrap().sample_seconds;
            assert_eq!(row.seconds_bits.len(), actual.len());
            for (index, (sample, bits)) in actual.iter().zip(row.seconds_bits).enumerate() {
                assert_eq!(
                    sample.to_bits(),
                    bits,
                    "exposure {} sample {index}",
                    row.exposure_ms
                );
            }
        }
    }
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        assert!(StudioReadout::for_exposure(0., 0., 0., bad, StudioFilter::BoxGravity).is_err());
    }
}
#[test]
fn studio_short_batches_and_interval_rejections_follow_vendor_dispatch() {
    let stages: Stages =
        serde_json::from_str(include_str!("studio_reference/motion.json")).unwrap();
    for row in stages.batch_dispatch {
        let batch = StudioBatch::resolve(
            filter(row.requested_filter),
            &row.timestamps,
            row.prior_interval,
        );
        if row.error.is_some() {
            assert!(batch.is_err());
        } else {
            let batch = batch.unwrap();
            assert_eq!(batch.filter, filter(row.selected_filter));
            assert_eq!(batch.interval, row.interval);
        }
    }
}

#[test]
fn smoothed_cache_lookup_including_wrapped_and_antipodal_samples() {
    use insta360_rs::motion::studio::{StudioPoseStatus, StudioPoseTrack};
    use insta360_rs::Orientation;
    #[derive(Deserialize)]
    struct Query {
        at: f64,
        status: u8,
        xyzw_bits: [u64; 4],
    }
    #[derive(Deserialize)]
    struct Case {
        track: Vec<(f64, [f64; 4])>,
        queries: Vec<Query>,
    }
    #[derive(Deserialize)]
    struct Poses {
        cases: Vec<Case>,
    }
    let poses: Poses = serde_json::from_str(include_str!("studio_reference/poses.json")).unwrap();
    for case in poses.cases {
        let track: Vec<_> = case
            .track
            .into_iter()
            .map(|(t, [x, y, z, w])| (t, Orientation { x, y, z, w }))
            .collect();
        let track = StudioPoseTrack::new(&track).unwrap();
        for query in case.queries {
            let (q, status) = track.lookup(query.at).unwrap();
            assert_eq!(status as u8, query.status);
            assert_eq!(q, track.at(query.at).unwrap());
            let actual = [q.x, q.y, q.z, q.w];
            if status == StudioPoseStatus::Interpolated {
                studio::assert_components(
                    actual,
                    query.xyzw_bits.map(f64::from_bits),
                    format_args!("sample {} on {track:?}", query.at),
                );
            } else {
                assert_eq!(
                    actual.map(f64::to_bits),
                    query.xyzw_bits,
                    "sample {} on {track:?}",
                    query.at
                );
            }
        }
        assert!(track.at(f64::NAN).is_err());
    }
    assert!(StudioPoseTrack::new(&[]).is_err());
    assert!(StudioPoseTrack::new(&[(1.0, Orientation::IDENTITY); 2]).is_err());
}
