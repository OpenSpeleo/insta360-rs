use super::*;
use std::io::Write;
use tempfile::tempdir;

#[test]
fn immediate_child_is_exclusive_and_cannot_escape() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("images");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    let directory = OutputDirectory::open(&root).unwrap();
    for name in [
        "",
        ".",
        "..",
        "../escape",
        "nested/picture",
        temp.path().join("absolute").to_str().unwrap(),
    ] {
        assert!(directory.create_file(name).is_err(), "{name}");
    }
    directory
        .create_file("image")
        .unwrap()
        .write_all(b"owned")
        .unwrap();
    assert_eq!(
        directory.create_file("image").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(root.join("image")).unwrap(), b"owned");
}

#[test]
fn a_displaced_tempfile_is_disarmed_before_ownership_transfer() {
    let temp = tempdir().unwrap();
    let file = NamedTempFile::new_in(temp.path()).unwrap();
    let path = file.path().to_owned();
    fs::rename(&path, temp.path().join("moved")).unwrap();
    fs::write(&path, b"someone else's file").unwrap();
    assert!(StagedFile::from_tempfile(file).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"someone else's file");
}

#[test]
fn displacement_of_a_parent_invalidates_even_a_hard_link_to_the_same_file() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("batch");
    let moved = temp.path().join("moved");
    fs::create_dir(&root).unwrap();
    let path = root.join("draft");
    let (guard, mut file) = StagedFile::create(&path).unwrap();
    file.write_all(b"saved").unwrap();
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::hard_link(moved.join("draft"), &path).unwrap();
    assert!(guard.publish_noclobber(&root.join("final")).is_err());
    assert_eq!(fs::read(path).unwrap(), b"saved");
    assert!(!root.join("final").exists());
}

#[test]
fn failed_and_unwound_writes_roll_back_only_the_registered_entries() {
    for panic in [false, true] {
        let temp = tempdir().unwrap();
        let root = temp.path().join("job");
        let result = std::panic::catch_unwind(|| {
            let mut batch = Rollback::default();
            let directory = batch.create_directory(&root).unwrap();
            batch
                .write(&directory, "owned", |file| file.write_all(b"owned"))
                .unwrap();
            fs::write(root.join("extra"), b"keep").unwrap();
            let result: io::Result<()> = batch.write(&directory, "partial", |file| {
                file.write_all(b"partial")?;
                if panic {
                    panic!("interrupted write")
                }
                Err(io::Error::other("aborted"))
            });
            assert!(result.is_err());
        });
        assert_eq!(result.is_err(), panic);
        assert!(!root.join("partial").exists());
        assert!(!root.join("owned").exists());
        assert_eq!(fs::read(root.join("extra")).unwrap(), b"keep");
    }
}

#[test]
fn retained_outputs_can_detect_edits_but_cannot_undo_them() {
    let temp = tempdir().unwrap();
    let mut batch = Rollback::default();
    let root = temp.path().join("job");
    let directory = batch.create_directory(&root).unwrap();
    batch
        .write(&directory, "sidecar", |file| file.write_all(b"encoded"))
        .unwrap();
    let prepared = batch.prepare().unwrap();
    assert_eq!(prepared.files().len(), 1);
    let (path, stamp) = &prepared.files()[0];
    assert_eq!(*path, root.join("sidecar"));
    stamp.verify(path).unwrap();
    let retained = prepared.commit();
    retained.verify().unwrap();
    fs::write(root.join("sidecar"), b"updated by owner").unwrap();
    assert!(retained.verify().is_err());
    drop(retained);
    assert_eq!(fs::read(root.join("sidecar")).unwrap(), b"updated by owner");
}

#[test]
fn default_batch_binds_the_parent_and_cannot_commit_or_unlink_a_new_link() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("original");
    let moved = temp.path().join("moved");
    fs::create_dir(&root).unwrap();
    let parent = OutputDirectory::open(&root).unwrap();
    let mut batch = Rollback::default();
    batch
        .write(&parent, "output", |file| file.write_all(b"content"))
        .unwrap();
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::hard_link(moved.join("output"), root.join("output")).unwrap();
    assert!(batch.prepare().is_err());
    assert_eq!(fs::read(root.join("output")).unwrap(), b"content");
}

#[test]
fn failed_final_marker_does_not_commit_any_file() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("project");
    let mut batch = Rollback::default();
    let parent = batch.create_directory(&root).unwrap();
    batch
        .write(&parent, "data", |f| f.write_all(b"data"))
        .unwrap();
    let result: io::Result<((), RetainedOutputs)> =
        batch
            .prepare()
            .unwrap()
            .commit_with_file(&parent, "manifest", |file| {
                file.write_all(b"partial")?;
                Err(io::Error::other("cancelled"))
            });
    assert!(result.is_err());
    assert!(!root.exists());
}

#[test]
fn reopening_a_replaced_parent_cannot_redirect_writes_or_links() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("batch");
    fs::create_dir(&root).unwrap();
    let mut batch = Rollback::for_directory(&OutputDirectory::open(&root).unwrap());
    fs::rename(&root, temp.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    let fresh = OutputDirectory::open(&root).unwrap();
    let (staged, _) = StagedFile::create(&root.join("temporary")).unwrap();
    assert!(batch
        .write(&fresh, "direct", |file| file.write_all(b"output"))
        .is_err());
    assert!(batch.publish_copy(&staged, "linked").is_err());
    assert!(batch.create_directory(&root.join("subdir")).is_err());
    drop(batch);
    drop(staged);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn a_created_directory_cannot_be_rebound_after_displacement() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("job");
    let moved = temp.path().join("original");
    let mut batch = Rollback::default();
    let directory = batch.create_directory(&root).unwrap();
    batch
        .write(&directory, "data", |file| file.write_all(b"owned"))
        .unwrap();
    fs::rename(&root, &moved).unwrap();
    let rebound = batch.create_directory(&root);
    if rebound.is_err() {
        fs::create_dir(&root).unwrap();
    }
    fs::hard_link(moved.join("data"), root.join("data")).unwrap();
    drop(batch);
    assert_eq!(fs::read(root.join("data")).unwrap(), b"owned");
    assert!(rebound.is_err());
}

#[test]
fn a_displaced_root_invalidates_rollback_even_if_its_child_is_returned() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("job");
    let moved = temp.path().join("original");
    fs::create_dir(&root).unwrap();
    let parent = OutputDirectory::open(&root).unwrap();
    let mut batch = Rollback::for_directory(&parent);
    let child = batch.create_directory(&root.join("child")).unwrap();
    batch
        .write(&child, "data", |file| file.write_all(b"owned"))
        .unwrap();
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::rename(moved.join("child"), root.join("child")).unwrap();
    assert!(batch.prepare().is_err());
    assert_eq!(fs::read(root.join("child/data")).unwrap(), b"owned");
}

#[test]
fn created_descendants_require_the_registered_parent_path() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("job");
    let nested = temp.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let mut batch = Rollback::default();
    let directory = batch.create_directory(&root).unwrap();
    let alias = nested.join("..").join("job").join("child");
    assert!(batch.create_directory(&alias).is_err());
    assert!(!root.join("child").exists());
    batch
        .create_directory(&directory.path().join("child"))
        .unwrap();
    drop(batch);
    assert!(!root.exists());
    assert!(nested.is_dir());
}

#[test]
fn changing_the_writer_cannot_transfer_rollback_ownership() {
    let temp = tempdir().unwrap();
    let directory = OutputDirectory::open(temp.path()).unwrap();
    let path = temp.path().join("image");
    let mut batch = Rollback::default();
    let result: io::Result<()> = batch.write(&directory, "image", |file| {
        file.write_all(b"original")?;
        fs::rename(&path, temp.path().join("moved"))?;
        fs::write(&path, b"other writer")?;
        *file = File::open(&path)?;
        Err(io::Error::other("aborted"))
    });
    assert!(result.is_err());
    drop(batch);
    assert_eq!(fs::read(path).unwrap(), b"other writer");
}

#[test]
fn reporting_success_after_replacing_the_writer_cannot_commit_an_empty_file() {
    let temp = tempdir().unwrap();
    let directory = OutputDirectory::open(temp.path()).unwrap();
    let mut batch = Rollback::default();
    let other = temp.path().join("other");
    fs::write(&other, b"untouched").unwrap();
    let result: io::Result<()> = batch.write(&directory, "output", |file| {
        *file = File::open(&other)?;
        Ok(())
    });
    assert!(result.is_err());
    assert!(batch.prepare().is_err());
    assert!(!temp.path().join("output").exists());
    assert_eq!(fs::read(other).unwrap(), b"untouched");
}

#[test]
fn a_caught_write_failure_cannot_be_committed_as_a_finished_file() {
    for panic in [false, true] {
        let temp = tempdir().unwrap();
        let parent = OutputDirectory::open(temp.path()).unwrap();
        let mut batch = Rollback::default();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result: io::Result<()> = batch.write(&parent, "incomplete", |file| {
                file.write_all(b"partial")?;
                if panic {
                    panic!("interrupted write");
                }
                Err(io::Error::other("aborted"))
            });
            assert!(result.is_err());
        }));
        assert_eq!(outcome.is_err(), panic);
        batch
            .write(&parent, "next", |file| file.write_all(b"finished"))
            .unwrap();
        assert!(batch.prepare().is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}

#[test]
fn a_dependency_edited_during_the_final_write_invalidates_the_marker() {
    let temp = tempdir().unwrap();
    let directory = OutputDirectory::open(temp.path()).unwrap();
    let data = temp.path().join("data");
    let mut batch = Rollback::default();
    batch
        .write(&directory, "data", |file| file.write_all(b"original"))
        .unwrap();
    let result: io::Result<_> =
        batch
            .prepare()
            .unwrap()
            .commit_with_file(&directory, "manifest", |file| {
                file.write_all(b"references data")?;
                fs::write(&data, b"changed by owner")
            });
    assert!(result.is_err());
    assert!(!temp.path().join("manifest").exists());
    assert_eq!(fs::read(data).unwrap(), b"changed by owner");
}

#[test]
fn displacing_a_child_during_publication_does_not_strand_the_marker() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("job");
    let raw = root.join("raw");
    let moved = temp.path().join("original");
    let mut batch = Rollback::default();
    let directory = batch.create_directory(&root).unwrap();
    let child = batch.create_directory(&raw).unwrap();
    batch
        .write(&child, "data", |file| file.write_all(b"owned"))
        .unwrap();
    let result: io::Result<_> =
        batch
            .prepare()
            .unwrap()
            .commit_with_file(&directory, "manifest", |file| {
                file.write_all(b"references raw/data")?;
                fs::rename(&raw, &moved)?;
                fs::create_dir(&raw)?;
                fs::hard_link(moved.join("data"), raw.join("data"))
            });
    assert!(result.is_err());
    assert!(!root.join("manifest").exists());
    assert_eq!(fs::read(raw.join("data")).unwrap(), b"owned");
    assert_eq!(fs::read(moved.join("data")).unwrap(), b"owned");
}

#[test]
fn replacing_a_marker_checks_both_sides_of_the_rename() {
    for replace_source in [false, true] {
        let root = tempdir().unwrap();
        let marker = root.path().join("manifest.json");
        let temp = root.path().join("pending");
        let moved = root.path().join("moved");
        fs::write(&marker, b"initial").unwrap();
        let initial = File::open(&marker).unwrap();
        let (staged, mut file) = StagedFile::create(&temp).unwrap();
        file.write_all(b"complete").unwrap();
        drop(file);
        let displaced = if replace_source { &temp } else { &marker };
        fs::rename(displaced, &moved).unwrap();
        fs::write(displaced, b"unrelated").unwrap();
        assert!(staged.replace_verified(&marker, &initial).is_err());
        assert_eq!(fs::read(displaced).unwrap(), b"unrelated");
        if replace_source {
            assert_eq!(fs::read(&marker).unwrap(), b"initial");
            assert_eq!(fs::read(&moved).unwrap(), b"complete");
        } else {
            assert!(!temp.exists());
            assert_eq!(fs::read(&moved).unwrap(), b"initial");
        }
    }
}

#[cfg(unix)]
#[test]
fn selected_directories_reject_named_pipes_without_waiting_for_a_writer() {
    use std::sync::mpsc;
    use std::time::Duration;
    let root = tempdir().unwrap();
    let path = root.path().join("selected");
    fs::create_dir(&path).unwrap();
    let selected = OutputDirectory::open_selected(&path).unwrap();
    fs::rename(&path, root.path().join("moved")).unwrap();
    assert!(std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let (done, result) = mpsc::channel();
    let pipe = path.clone();
    let worker = std::thread::spawn(move || {
        assert!(OutputDirectory::open_selected(&pipe).is_err());
        assert!(selected.checked().is_err());
        done.send(()).unwrap();
    });
    let finished = result.recv_timeout(Duration::from_secs(5));
    // Release any blocking read-open before failing a regression.
    let _release = finished
        .is_err()
        .then(|| File::options().read(true).write(true).open(&path).unwrap());
    worker.join().unwrap();
    finished.expect("directory checks tried to open a named pipe for reading");
}
