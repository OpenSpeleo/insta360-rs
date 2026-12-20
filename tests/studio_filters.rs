//! Independent gyro, orientation and gravity vectors from scripts/reference/studio_filters.py.
use insta360_rs::assets::sha256;
use insta360_rs::motion::studio::filter_box_gravity;
use insta360_rs::Error;
use serde::Deserialize;

#[path = "common/studio.rs"]
mod studio;

#[derive(Deserialize)]
struct Case {
    signal: String,
    rate_hz: f64,
    count: usize,
    input_sha256: String,
    branch: String,
    first: Option<[u64; 3]>,
    output_sha256: Option<String>,
}

fn digest(rows: &[[f64; 3]]) -> String {
    let bytes: Vec<_> = rows
        .iter()
        .flatten()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    sha256(&bytes).to_hex()
}

fn check(set: &str) {
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("studio_reference/filters.json")).unwrap();
    let motion: serde_json::Value =
        serde_json::from_str(include_str!("studio_reference/motion.json")).unwrap();
    assert_eq!(vectors["arm64_sha256"], motion["arm64_sha256"]);
    assert!(motion["batch_dispatch"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| { row["selected_filter"] == 10 && row["target"] == "WithBoxGravityFilter" }));
    let cases: Vec<Case> = serde_json::from_value(vectors[set].clone()).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let n = case.count;
        let input: Vec<_> = (0..n)
            .map(|i| match case.signal.as_str() {
                "upright" => [0.0, 0.0, -(i as f64) - 1.0],
                "step" => [
                    i.saturating_sub(n / 2) as f64,
                    f64::from(i >= n / 3),
                    -(i as f64) - 1.0,
                ],
                "mixed" => [
                    ((19 * i) % 37) as f64 - 18.0,
                    (i % 101) as f64 / 8.0,
                    -(i as f64) - 1.0 + (i % 5) as f64 / 16.0,
                ],
                "zero" => [1.0, -1.0, 0.0],
                _ => panic!("unknown reference signal"),
            })
            .collect();
        assert_eq!(digest(&input), case.input_sha256);
        let actual = filter_box_gravity(&input, 1.0 / case.rate_hz);
        if case.branch == "short" {
            assert!(matches!(actual, Err(Error::MissingCapability(_))));
        } else {
            let actual = actual.unwrap();
            assert_eq!(actual.len(), n);
            assert_eq!(
                actual[0].map(f64::to_bits),
                case.first.unwrap(),
                "first of {n}"
            );
            assert_eq!(digest(&actual), case.output_sha256.unwrap(), "all {n} rows");
        }
    }
}

#[test]
fn studio_gravity_development_vectors() {
    check("development");
}

#[test]
fn studio_gravity_held_out_vectors() {
    check("held_out");
}

#[test]
fn studio_gravity_rejects_invalid_clocks_and_non_finite_or_overflowing_sums() {
    let mut sums = [[0.0; 3]; 16];
    for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, 6.0] {
        assert!(matches!(
            filter_box_gravity(&sums, invalid),
            Err(Error::InvalidMedia(_))
        ));
    }
    for value in [f64::NAN, f64::INFINITY, f64::MAX] {
        sums[0][0] = value;
        assert!(matches!(
            filter_box_gravity(&sums, 1.0),
            Err(Error::InvalidMedia(_))
        ));
    }
}

#[test]
fn studio_gyro_prefilters_match_warmup_and_rolling_windows() {
    use insta360_rs::motion::studio::{StudioGyroPrefilter, StudioGyroSample};
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("studio_reference/filters.json")).unwrap();
    let cases = vectors["prefilters"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for case in cases {
        for use_fir in [false, true] {
            let mut stage = StudioGyroPrefilter::new(use_fir);
            let mut emitted = Vec::new();
            let mut inputs = Vec::new();
            let mut withheld = Vec::new();
            let append = |target: &mut Vec<u8>, sample: StudioGyroSample| {
                for v in sample
                    .vectors
                    .into_iter()
                    .flatten()
                    .chain([sample.timestamp])
                {
                    target.extend(v.to_le_bytes());
                }
            };
            for i in 0..case["count"].as_u64().unwrap() {
                let omega = match i {
                    1 => [25.0, 25.0, 0.0],
                    6 => [0.0, -36.0, 0.0],
                    24 => [25.0, 25.0, 1.0],
                    _ => [0.0; 3],
                };
                let sample = StudioGyroSample {
                    vectors: [
                        [
                            i as f64 / 16.0,
                            if i % 2 == 0 { 1.0 } else { -1.0 },
                            (i % 5) as f64,
                        ],
                        omega,
                        [(i % 3) as f64, (i % 7) as f64, i as f64 / 4.0],
                    ],
                    timestamp: i as f64 / 512.0,
                };
                append(&mut inputs, sample);
                if i == 4 {
                    let invalid = StudioGyroSample {
                        timestamp: f64::NAN,
                        ..sample
                    };
                    assert!(matches!(stage.push(invalid), Err(Error::InvalidMedia(_))));
                }
                match stage.push(sample).unwrap() {
                    Some(filtered) => append(&mut emitted, filtered),
                    None => withheld.push(i),
                }
            }
            assert_eq!(case["input_sha256"], sha256(&inputs).to_hex());
            assert_eq!(case["without_output"], serde_json::json!(withheld));
            let key = if use_fir {
                "fir_sha256"
            } else {
                "jitter_sha256"
            };
            assert_eq!(case[key], sha256(&emitted).to_hex());
        }
    }
}

#[test]
fn studio_filter10_orientation_and_gravity_correction() {
    use insta360_rs::{
        motion::studio::{correct_box_gravity, integrate_box_gyro, StudioGyro, StudioGyroSample},
        CameraModel,
    };
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("studio_reference/filters.json")).unwrap();
    let hash = |values: Vec<f64>| {
        sha256(
            &values
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .to_hex()
    };
    let long = vectors["long_orientations"].as_array().unwrap();
    assert!(long.iter().any(|c| c["correction"] == "mean"));
    assert!(long
        .iter()
        .any(|c| c["correction"] == "incremental" && c["signal"] == "held_out"));
    let poses: serde_json::Value =
        serde_json::from_str(include_str!("studio_reference/poses.json")).unwrap();
    assert_eq!(poses["arm64_sha256"], vectors["arm64_sha256"]);
    let batches = poses["batches"].as_array().unwrap();
    let selectors = [
        (CameraModel::One, 13, 0),
        (CameraModel::X1, 19, 0),
        (CameraModel::OneR, 33, 0),
        (CameraModel::X2, 41, 1),
        (CameraModel::X2, 41, 0),
        (CameraModel::OneRS, 62, 0),
        (CameraModel::X4Air, 131, 4),
        (CameraModel::X4Air, 142, 0),
        (CameraModel::X4, 71, 12),
    ]
    .map(|(model, lens, version)| StudioGyro::from_lens(&model, lens, version).unwrap());
    for sensor in selectors {
        assert_eq!(
            batches
                .iter()
                .filter(|case| case["gyro_type"] == sensor.gyro_type())
                .count(),
            4
        );
    }
    for case in vectors["orientations"]
        .as_array()
        .unwrap()
        .iter()
        .chain(long)
        .chain(batches)
    {
        let id = case["gyro_type"].as_u64().unwrap_or(145);
        let gyro = selectors
            .iter()
            .copied()
            .find(|g| u64::from(g.gyro_type()) == id)
            .unwrap();
        let rate = case["rate_hz"].as_f64().unwrap_or(512.0);
        let n = case["count"].as_u64().unwrap() as usize;
        let rows: Vec<_> = (0..n)
            .map(|i| {
                let speed = if i < 620 {
                    ((i % 7) as f64 - 3.0) / 256.0
                } else {
                    ((i % 11) as f64 - 5.0) * 0.5
                };
                let mut gravity = [1.0, (i % 8) as f64 / 16.0, 0.25];
                let mut omega = [speed, 1.0 / 512.0, 0.0];
                match case["signal"].as_str().unwrap_or("spin") {
                    "spin" => {}
                    "held_out" => {
                        gravity = [-1.0, (i % 9) as f64 / 8.0, -0.125];
                        omega = [
                            speed,
                            ((i % 5) as f64 - 2.0) / 16.0,
                            ((i % 17) as f64 - 8.0) / 4.0,
                        ];
                    }
                    "zero_start" => {
                        if i == 1 {
                            gravity = [0.0; 3];
                        }
                    }
                    "low_start" => {
                        gravity[0] = -1.0;
                        if i == 1 {
                            gravity = [0.0, 0.0, 0.005];
                        }
                    }
                    "inverted" => {
                        gravity = [1.0, 0.0, 0.0];
                        omega = [0.0; 3];
                    }
                    "vertical" => {
                        gravity = [-1.0, 0.0, 0.0];
                        omega = [0.0; 3];
                    }
                    _ => panic!("unknown orientation signal"),
                }
                StudioGyroSample {
                    timestamp: i as f64 / rate,
                    vectors: [gravity, omega, [0.0; 3]],
                }
            })
            .collect();
        assert_eq!(
            case["input_sha256"],
            hash(
                rows.iter()
                    .flat_map(|r| r.vectors.into_iter().flatten().chain([r.timestamp]))
                    .collect()
            )
        );
        let mut track = integrate_box_gyro(&rows, gyro, case["bias"].as_bool().unwrap()).unwrap();
        assert_eq!(track.len(), n - 2);
        assert_eq!(
            case["timestamp_sha256"],
            hash(track.iter().map(|r| r.timestamp_secs).collect()),
            "time at {n}"
        );
        assert_eq!(
            case["attitude_sha256"],
            hash(track.iter().flat_map(|r| r.xyzw).collect()),
            "orientation at {n}"
        );
        assert_eq!(
            case["gravity_sha256"],
            digest(
                &track
                    .iter()
                    .map(|r| r.cumulative_gravity)
                    .collect::<Vec<_>>()
            ),
            "sum at {n}"
        );
        let key = if case["long_sha256"].is_string() {
            let sums: Vec<_> = track.iter().map(|r| r.cumulative_gravity).collect();
            let filtered = filter_box_gravity(&sums, 1.0 / rate).unwrap();
            assert_eq!(
                case["filtered_sha256"],
                digest(&filtered),
                "filtered gravity at {n}"
            );
            "long_sha256"
        } else {
            "short_sha256"
        };
        correct_box_gravity(&mut track, 1.0 / rate).unwrap();
        assert_eq!(
            case[key],
            hash(track.iter().flat_map(|r| r.xyzw).collect()),
            "corrected orientation at {n}"
        );
        if let Some(queries) = case["queries"].as_array() {
            use insta360_rs::motion::studio::{StudioPoseStatus, StudioPoseTrack};
            let poses =
                StudioPoseTrack::from_box_gyro(&rows, gyro, case["bias"].as_bool().unwrap())
                    .unwrap();
            assert_eq!(queries.len(), 10);
            for query in queries {
                let time = query["at"].as_f64().unwrap();
                let (q, status) = poses.lookup(time).unwrap();
                assert_eq!(query["status"], status as u8);
                let bits: [u64; 4] = serde_json::from_value(query["xyzw_bits"].clone()).unwrap();
                let actual = [q.x, q.y, q.z, q.w];
                if status == StudioPoseStatus::Interpolated {
                    studio::assert_components(
                        actual,
                        bits.map(f64::from_bits),
                        format_args!("pose at {time} with {n} samples"),
                    );
                } else {
                    assert_eq!(
                        actual.map(f64::to_bits),
                        bits,
                        "pose at {time} with {n} samples"
                    );
                }
            }
        }
    }
}

#[test]
fn studio_filter10_rejects_invalid_batch_and_unsupported_corrections() {
    use insta360_rs::{
        motion::studio::{correct_short_gravity, integrate_box_gyro, StudioGyro, StudioGyroSample},
        CameraModel,
    };
    let gyro = StudioGyro::from_lens(&CameraModel::X4Air, 131, 1).unwrap();
    let mut rows = [StudioGyroSample::default(); 5];
    assert!(integrate_box_gyro(&rows, gyro, false).is_err());
    for (i, row) in rows.iter_mut().enumerate() {
        row.timestamp = i as f64 / 512.0;
        row.vectors[0][0] = 1.0;
    }
    assert!(integrate_box_gyro(&rows[..2], gyro, false).is_err());
    let mut track = integrate_box_gyro(&rows, gyro, true).unwrap();
    assert!(matches!(
        correct_short_gravity(&mut track, 1.0 / 512.0),
        Err(Error::MissingCapability(_))
    ));
    assert_eq!(track[0].xyzw, [0.0, 0.0, 0.0, 1.0]);
    track[2].cumulative_gravity = [0.0; 3];
    assert!(matches!(
        correct_short_gravity(&mut track, 1.0 / 512.0),
        Err(Error::InvalidMedia(_))
    ));
    rows[3].vectors[1][0] = f64::NAN;
    assert!(integrate_box_gyro(&rows, gyro, true).is_err());
}

#[test]
fn gravity_rejects_bad_poses_and_clocks_before_mutating_any_row() {
    use insta360_rs::motion::studio::{correct_box_gravity, StudioOrientation};

    for count in [3, 16] {
        let original: Vec<_> = (0..count)
            .map(|i| StudioOrientation {
                xyzw: [0.0, 0.0, 0.0, 1.0],
                timestamp_secs: i as f64,
                cumulative_gravity: [1.0, 2.0, -(i as f64 + 1.0)],
            })
            .collect();
        for (q, time) in [
            ([1e-300, 0.0, 0.0, 0.0], count as f64),
            ([0.25, 0.0, 0.0, 0.0], count as f64),
            (original[0].xyzw, f64::NAN),
            (original[0].xyzw, (count - 2) as f64),
        ] {
            let mut track = original.clone();
            track[count - 1].xyzw = q;
            track[count - 1].timestamp_secs = time;
            let before: Vec<_> = track.iter().map(|row| row.xyzw).collect();
            let result = correct_box_gravity(&mut track, 1.0);
            assert!(
                matches!(result, Err(Error::InvalidMedia(_))),
                "n={count}, got {result:?} and {:?}",
                track[count - 1].xyzw
            );
            assert!(track.iter().zip(before).all(|(row, q)| row.xyzw == q));
        }
    }
}
