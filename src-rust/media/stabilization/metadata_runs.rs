//! Select unambiguous portions of physical gyro runs for metadata observations.

use super::{raw_time, visit_gyro_runs};
use crate::{Error, Result};
use std::collections::BTreeSet;

/// Limits both the event index and the number of heap-backed fusion diagnostics.
pub(super) const MAX_SEGMENTS: usize = 4096;

/// Returns source slices ordered by camera time. Within each slice every original
/// sample is retained in physical order. Competing clock ranges have no owner.
pub(super) fn unique_runs(bytes: &[u8], recover_damaged: bool) -> Result<Vec<&[u8]>> {
    let mut runs = Vec::new();
    let mut events = Vec::new();
    visit_gyro_runs(bytes, recover_damaged, true, |run| {
        // A lone observation still contests its own clock tick. Only a
        // surviving slice with two or more observations can form a track.
        if !run.is_empty() {
            if runs.len() == MAX_SEGMENTS {
                return Err(Error::InvalidMedia("too many physical gyro runs".into()));
            }
            let index = runs.len();
            events.push((raw_time(run), true, index));
            events.push((raw_time(&run[run.len() - 20..]) + 1, false, index));
            runs.push(run);
        }
        Ok(())
    })?;
    // The exact camera timestamp bound guarantees that last + 1 fits in i64.
    events.sort_unstable();
    let mut active = BTreeSet::new();
    let mut left = 0;
    let mut result = Vec::new();
    for (right, begins, index) in events {
        if right > left && active.len() == 1 {
            let owner = *active.first().expect("one active gyro run");
            let run: &[u8] = runs[owner];
            let (rows, _) = run.as_chunks::<20>();
            let lo = rows.partition_point(|row| raw_time(row) < left);
            let hi = rows.partition_point(|row| raw_time(row) < right);
            if hi - lo >= 2 {
                if result.len() == MAX_SEGMENTS {
                    return Err(Error::InvalidMedia(
                        "too many unambiguous gyro intervals".into(),
                    ));
                }
                result.push(&run[lo * 20..hi * 20]);
            }
        }
        if begins {
            active.insert(index);
        } else {
            active.remove(&index);
        }
        left = right;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(times: &[i64]) -> Vec<u8> {
        times
            .iter()
            .flat_map(|&t| {
                let mut row = [128u8; 20];
                row[..8].copy_from_slice(&t.to_le_bytes());
                row
            })
            .collect()
    }

    #[test]
    fn clock_reset_preserves_unique_ranges_without_crossing_ambiguous_times() {
        let bytes = record(&[-20, -10, 0, 10, 20, 30, 40, 50, 0, 10, 20]);
        let runs = unique_runs(&bytes, true).unwrap();
        let times: Vec<Vec<_>> = runs
            .iter()
            .map(|run| {
                run.as_chunks::<20>()
                    .0
                    .iter()
                    .map(|row| raw_time(row))
                    .collect()
            })
            .collect();
        assert_eq!(times, [vec![-20, -10], vec![30, 40, 50]]);
        assert!(unique_runs(&bytes, false).is_err());
    }

    #[test]
    fn singleton_reset_contests_its_clock_tick_without_bridging_it() {
        let mut bytes = record(&[0, 10, 20, 30, 40, 20]);
        bytes[108] = 42; // A distinct physical observation at the repeated timestamp.
        assert_eq!(
            unique_runs(&bytes, true).unwrap(),
            [&bytes[..40], &bytes[60..100]]
        );
        assert!(super::super::gyro_segment(&bytes, Some((10, 30))).is_err());
        assert!(super::super::gyro_segment(&bytes, Some((20, 20))).is_err());
        assert_eq!(
            super::super::gyro_segment(&bytes, Some((30, 40))).unwrap(),
            &bytes[..100]
        );
    }

    #[test]
    fn isolated_tick_between_generated_samples_cannot_define_an_alternate_pose_interval() {
        // A lone generated tick lies between two continuous samples, respectively
        // 895 and 105 µs away, without defining another interpolation interval.
        let bytes = record(&[0, 1000, 2000, 3000, 1895]);
        assert_eq!(
            super::super::gyro_segment(&bytes, Some((1000, 3000))).unwrap(),
            &bytes[..80]
        );
        // Metadata keeps only raw intervals independently owned at every tick.
        assert_eq!(
            unique_runs(&bytes, true).unwrap(),
            [&bytes[..40], &bytes[40..80]]
        );
    }

    #[test]
    fn segment_limit_precedes_event_index_growth() {
        let times: Vec<_> = (0..=MAX_SEGMENTS)
            .flat_map(|i| {
                let start = i as i64 * 250_000;
                [start, start + 1000]
            })
            .collect();
        assert!(unique_runs(&record(&times), true)
            .unwrap_err()
            .to_string()
            .contains("too many physical"));
    }

    #[test]
    fn saturation_preserves_a_break_even_below_the_gap_threshold() {
        let mut bytes = record(&[0, 10, 20, 30, 40]);
        bytes[54..56].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            unique_runs(&bytes, true).unwrap(),
            [&bytes[..40], &bytes[60..]]
        );
        assert!(unique_runs(&bytes, false).is_err());
    }
}
