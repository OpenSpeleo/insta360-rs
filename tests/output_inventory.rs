//! Keep this test in its own process so unrelated workers cannot change the
//! descriptor count while a large export is waiting for registration.
#![cfg(feature = "media")]

use insta360_rs::staging::{DirectoryPlan, Rollback};
use std::fs;
use std::io::Write;
use std::time::Instant;

#[cfg(unix)]
fn descriptors() -> usize {
    fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn many_segments_and_records_release_handles_before_registration() {
    let root = tempfile::tempdir().unwrap();
    let plan = DirectoryPlan::new(root.path()).unwrap();
    let parent = plan.prepare().unwrap();
    #[cfg(unix)]
    let before = descriptors();
    for segments in [32, 128] {
        let mut batch = Rollback::for_directory(&parent);
        let start = Instant::now();
        for index in 0..segments {
            let name = format!("segment-{index}");
            let directory = batch.create_directory(&parent, &name).unwrap();
            for record in 0..8 {
                batch
                    .write(&directory, &format!("record-{record}"), |writer| {
                        writer.write_all(b"record")
                    })
                    .unwrap();
            }
        }
        let written = start.elapsed();
        let verified = batch.prepare().unwrap();
        let prepared = start.elapsed();
        assert_eq!(verified.files().len(), segments * 8);
        #[cfg(unix)]
        {
            let now = descriptors();
            eprintln!("segments={segments} descriptors={before}->{now}");
            assert!(now <= before + 2, "descriptors grew from {before} to {now}");
        }
        // A late edit must not cost unrelated segments their cleanup.
        let edited = &verified.files()[segments * 4].0;
        let keep = edited.clone();
        fs::write(edited, b"edited").unwrap();
        assert!(verified.commit().is_err());
        eprintln!(
            "files={} write={written:?} prepare={:?} reject_and_rollback={:?}",
            segments * 8,
            prepared - written,
            start.elapsed() - prepared
        );
        assert_eq!(fs::read(&keep).unwrap(), b"edited");
        let folder = keep.parent().unwrap();
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
        fs::remove_file(&keep).unwrap();
        fs::remove_dir(folder).unwrap();
    }
}
