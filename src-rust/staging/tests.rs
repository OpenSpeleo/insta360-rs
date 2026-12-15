use super::*;
use std::fs;
fn create(directory: &OutputDirectory, name: &str) -> io::Result<WritableFile> {
    WritableFile::checked_content(directory, OsStr::new(name))
}
fn create_dir(batch: &mut Rollback, path: &Path) -> io::Result<OutputDirectory> {
    batch.create_directory(
        &OutputDirectory::open(path.parent().unwrap())?,
        path.file_name().unwrap().to_str().unwrap(),
    )
}
use std::io::Write;
use tempfile::tempdir;

#[cfg(unix)]
pub(crate) fn directory_near_path_limit(root: &Path, remaining: usize) -> std::path::PathBuf {
    // PATH_MAX includes the trailing NUL. Leave room for the caller's suffix.
    let length = libc::PATH_MAX as usize - 1 - remaining;
    let mut path = root.canonicalize().unwrap();
    while path.as_os_str().len() < length {
        let left = length - path.as_os_str().len();
        let component = if left > 200 { 198 } else { left - 1 };
        path.push("x".repeat(component));
        fs::create_dir(&path).unwrap();
    }
    path
}

#[cfg(unix)]
#[test]
fn relative_link_checks_absolute_child_path_before_creation() {
    const CHILD: &str = "INSV_RELATIVE_LINK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let parent = OutputDirectory::open_selected(Path::new("alias")).unwrap();
        parent.create_child("ok".as_ref()).unwrap();
        assert!(parent.create_child("x".repeat(40).as_ref()).is_err());
        return;
    }
    // Only the child process changes cwd, leaving parallel tests unaffected.
    let temp = tempdir().unwrap();
    let cwd = directory_near_path_limit(temp.path(), 23);
    let real = temp.path().join("real");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(real.canonicalize().unwrap(), cwd.join("alias")).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "staging::tests::relative_link_checks_absolute_child_path_before_creation",
        ])
        .current_dir(cwd)
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert!(real.join("ok").is_dir());
    assert_eq!(fs::read_dir(real).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn full_path_limit_is_checked_before_named_mutations() {
    let root = tempdir().unwrap();
    let path = directory_near_path_limit(root.path(), 10);
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    for selected in [&path, &alias] {
        let directory = OutputDirectory::open_selected(selected).unwrap();
        let long = "frame_001.jpg";
        assert!(create(&directory, long).is_err());
        assert!(directory.create_child(long.as_ref()).is_err());
        let mut draft = create(&directory, "short").unwrap();
        draft.write_all(b"frame").unwrap();
        let mut sealed = draft.finish().unwrap();
        assert!(Rollback::default().publish_copy(&mut sealed, long).is_err());
        assert!(sealed.publish_noclobber(long.as_ref()).is_err());
        // stat of an over-limit path cannot prove that it is absent.
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn companion_probe_respects_the_filesystems_leaf_limit() {
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path()).unwrap();
    for length in 253..=255 {
        let name = "x".repeat(length);
        let mut draft = create(&parent, &name).unwrap();
        draft.write_all(b"abort").unwrap();
        drop(draft);
        assert!(!root.path().join(&name).exists());
        let mut file = create(&parent, "temporary").unwrap();
        file.write_all(b"publish").unwrap();
        file.finish()
            .unwrap()
            .publish_noclobber(name.as_ref())
            .unwrap();
        assert_eq!(fs::read(root.path().join(name)).unwrap(), b"publish");
    }
    assert!(create(&parent, &"x".repeat(256)).is_err());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
}

#[cfg(unix)]
#[test]
fn trailing_separators_do_not_hide_a_directory_link() {
    use std::os::unix::fs::symlink;
    for spelling in ["link/", "link//", "link/."] {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("real")).unwrap();
        let path = root.path().join(spelling);
        let link = root.path().join("link");
        symlink("real", &link).unwrap();
        let selected = DirectoryPlan::new(&path).unwrap();
        assert_eq!(
            selected.prepare().unwrap().path().as_os_str(),
            path.as_os_str()
        );
        let ordinary = OutputDirectory::open(&path);
        fs::rename(&link, root.path().join("old")).unwrap();
        symlink("real", &link).unwrap();
        assert!(selected.prepare().is_err(), "{spelling}");
        assert!(ordinary.is_err(), "{spelling}");
        OutputDirectory::open(&root.path().join("real/")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn camera_selection_keeps_the_original_linked_parent() {
    use std::os::unix::fs::symlink;
    let temp = tempdir().unwrap();
    let path = temp.path();
    let real = path.join("real");
    let other = path.join("other");
    let store = real.join("store");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir(&other).unwrap();
    symlink("pointer", path.join("selected")).unwrap();
    symlink("real", path.join("pointer")).unwrap();
    symlink(&store, real.join("camera")).unwrap();
    let root = DirectoryPlan::new(&path.join("selected")).unwrap();
    let camera = root.camera_child("camera".as_ref(), &root).unwrap();
    let prepared = camera.prepare().unwrap();
    assert_eq!(prepared.resolved(), store.canonicalize().unwrap());
    let mut draft = create(&prepared, "pending").unwrap();
    draft.write_all(b"sealed").unwrap();
    let sealed = draft.finish().unwrap();
    fs::rename(real.join("camera"), other.join("camera")).unwrap();
    fs::rename(path.join("pointer"), path.join("saved")).unwrap();
    symlink("other", path.join("pointer")).unwrap();
    assert!(root.prepare().is_err());
    assert!(camera.prepare().is_err());
    assert!(create(&prepared, "frame").is_err());
    assert!(sealed.publish_noclobber("frame".as_ref()).is_err());
    assert_eq!(fs::read_dir(&store).unwrap().count(), 1);
    assert_eq!(fs::read(store.join("pending")).unwrap(), b"sealed");
}

#[cfg(unix)]
#[test]
fn camera_selection_binds_intermediate_links_and_their_ancestors() {
    use std::os::unix::fs::symlink;
    for (route, change_parent) in [
        ("routes/router", false),
        ("routes/router/", false),
        ("routes/router/.", false),
        ("routes/router", true),
    ] {
        let temp = tempdir().unwrap();
        let path = temp.path();
        fs::create_dir(path.join("real")).unwrap();
        let routes = path.join("routes");
        let router = routes.join("router");
        fs::create_dir(&routes).unwrap();
        symlink("../real", &router).unwrap();
        symlink(route, path.join("camera")).unwrap();
        let root = DirectoryPlan::new(path).unwrap();
        let camera = root.camera_child("camera".as_ref(), &root).unwrap();
        let prepared = camera.prepare().unwrap();
        let target = prepared.resolved();
        if change_parent {
            fs::rename(&routes, path.join("saved")).unwrap();
            fs::create_dir(&routes).unwrap();
            fs::rename(path.join("saved/router"), &router).unwrap();
        } else {
            fs::rename(&router, path.join("saved")).unwrap();
            symlink("../real", &router).unwrap();
        }
        assert_eq!(prepared.path().canonicalize().unwrap(), target);
        assert!(camera.prepare().is_err());
        assert!(create(&prepared, "frame").is_err());
        assert_eq!(fs::read_dir(target).unwrap().count(), 0);
    }
}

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
        assert!(create(&directory, name).is_err(), "{name}");
    }
    let mut file = create(&directory, "image").unwrap();
    file.write_all(b"owned").unwrap();
    let _sealed = file.finish().unwrap();
    assert_eq!(
        create(&directory, "image").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(root.join("image")).unwrap(), b"owned");
}

#[test]
fn a_displaced_tempfile_is_disarmed_before_ownership_transfer() {
    let temp = tempdir().unwrap();
    let file =
        WritableFile::temporary(&OutputDirectory::open(temp.path()).unwrap(), "test-").unwrap();
    let path = file.path().to_owned();
    fs::rename(&path, temp.path().join("moved")).unwrap();
    fs::write(&path, b"someone else's file").unwrap();
    assert!(file.finish().is_err());
    assert_eq!(fs::read(&path).unwrap(), b"someone else's file");
}

#[test]
fn displacement_of_a_parent_invalidates_even_a_hard_link_to_the_same_file() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("batch");
    let moved = temp.path().join("moved");
    fs::create_dir(&root).unwrap();
    let path = root.join("draft");
    let mut file = create(&OutputDirectory::open(&root).unwrap(), "draft").unwrap();
    file.write_all(b"saved").unwrap();
    let guard = file.finish().unwrap();
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::hard_link(moved.join("draft"), &path).unwrap();
    assert!(guard.publish_noclobber("final".as_ref()).is_err());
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
            let directory = create_dir(&mut batch, &root).unwrap();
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
    let directory = create_dir(&mut batch, &root).unwrap();
    batch
        .write(&directory, "sidecar", |file| file.write_all(b"encoded"))
        .unwrap();
    let prepared = batch.prepare().unwrap();
    assert_eq!(prepared.files().len(), 1);
    let (path, stamp) = &prepared.files()[0];
    assert_eq!(*path, root.join("sidecar"));
    stamp.verify(path).unwrap();
    let retained = prepared.commit().unwrap();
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
    let parent = create_dir(&mut batch, &root).unwrap();
    batch
        .write(&parent, "data", |f| f.write_all(b"data"))
        .unwrap();
    let result: io::Result<(PublishedMarker, RetainedOutputs)> = batch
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
    let mut staged = create(&fresh, "temporary").unwrap().finish().unwrap();
    assert!(batch
        .write(&fresh, "direct", |file| file.write_all(b"output"))
        .is_err());
    assert!(batch.publish_copy(&mut staged, "linked").is_err());
    assert!(batch.create_directory(&fresh, "subdir").is_err());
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
    let directory = create_dir(&mut batch, &root).unwrap();
    batch
        .write(&directory, "data", |file| file.write_all(b"owned"))
        .unwrap();
    fs::rename(&root, &moved).unwrap();
    let rebound = create_dir(&mut batch, &root);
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
    let child = batch.create_directory(&parent, "child").unwrap();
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
    let directory = create_dir(&mut batch, &root).unwrap();
    let alias = nested.join("..").join("job").join("child");
    assert!(batch
        .create_directory(&directory, alias.to_str().unwrap())
        .is_err());
    assert!(!root.join("child").exists());
    batch.create_directory(&directory, "child").unwrap();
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
        file.write_all(b" still owned")?;
        Err(io::Error::other("aborted"))
    });
    assert!(result.is_err());
    drop(batch);
    assert_eq!(fs::read(path).unwrap(), b"other writer");
}

#[test]
fn reassigned_reader_cannot_write_or_transfer_rollback_authority() {
    let temp = tempdir().unwrap();
    let directory = OutputDirectory::open(temp.path()).unwrap();
    let mut batch = Rollback::default();
    let other = temp.path().join("other");
    fs::write(&other, b"untouched").unwrap();
    let source = create(&directory, "source").unwrap().finish().unwrap();
    let result: io::Result<()> = batch.write(&directory, "output", |file| {
        file.write_all(b"owned")?;
        let mut reader = source.reader()?;
        assert!(reader.write_all(b"cannot write").is_err());
        reader = File::open(&other)?;
        reader.write_all(b"cannot write")?;
        Ok(())
    });
    assert!(result.is_err());
    assert!(batch.prepare().is_err());
    assert!(!temp.path().join("output").exists());
    source.verify().unwrap();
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
    let directory = create_dir(&mut batch, &root).unwrap();
    let child = batch.create_directory(&directory, "raw").unwrap();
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
        let moved = root.path().join("moved");
        let directory = OutputDirectory::open(root.path()).unwrap();
        let (initial, _) = Rollback::default()
            .prepare()
            .unwrap()
            .commit_with_file(&directory, "manifest.json", |file| {
                file.write_all(b"initial")
            })
            .unwrap();
        let mut file = initial.replacement().unwrap();
        let temp = file.path().to_owned();
        file.write_all(b"complete").unwrap();
        let staged = file.finish().unwrap();
        let displaced = if replace_source { &temp } else { &marker };
        fs::rename(displaced, &moved).unwrap();
        fs::write(displaced, b"unrelated").unwrap();
        assert!(initial.replace(staged).is_err());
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
    let parent = OutputDirectory::open(root.path()).unwrap();
    let worker = std::thread::spawn(move || {
        assert!(OutputDirectory::open_selected(&pipe).is_err());
        assert!(selected.checked().is_err());
        assert!(FileStamp::read_existing(&parent, pipe.file_name().unwrap()).is_err());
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

#[test]
fn checked_outputs_reject_equal_length_edits_before_finish() {
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path()).unwrap();
    let mut writer = create(&parent, "draft").unwrap();
    writer.write_all(b"ours").unwrap();
    fs::write(writer.path(), b"user").unwrap();
    let sealed = writer.finish().unwrap();
    assert!(sealed.publish_noclobber("image".as_ref()).is_err());
    assert_eq!(fs::read(root.path().join("draft")).unwrap(), b"user");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn unregistered_group_checks_each_image_before_release() {
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path()).unwrap();
    let mut group = Rollback::default();
    for name in ["first", "second"] {
        let mut writer = WritableFile::temporary(&parent, ".image-").unwrap();
        writer.write_all(b"ours").unwrap();
        group
            .publish_copy(&mut writer.finish().unwrap(), name)
            .unwrap();
    }
    fs::write(root.path().join("second"), b"user").unwrap();
    assert!(group.commit_unregistered().is_err());
    assert_eq!(fs::read(root.path().join("second")).unwrap(), b"user");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn failed_callback_preserves_in_place_edits() {
    for unwind in [false, true] {
        let root = tempdir().unwrap();
        let parent = OutputDirectory::open(root.path()).unwrap();
        let path = root.path().join("partial");
        let failure = std::panic::catch_unwind(|| {
            let mut batch = Rollback::default();
            let result: io::Result<()> = batch.write(&parent, "partial", |file| {
                file.write_all(b"mine")?;
                fs::write(&path, b"user")?;
                if unwind {
                    panic!("cancelled");
                }
                Err(io::Error::other("stopped"))
            });
            assert!(result.is_err());
            assert!(batch.prepare().is_err());
        });
        assert_eq!(failure.is_err(), unwind);
        assert_eq!(fs::read(path).unwrap(), b"user");
    }
}

#[cfg(unix)]
#[test]
fn scratch_is_private_even_before_unlink() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempdir().unwrap();
    let scratch = OutputDirectory::open(root.path())
        .unwrap()
        .scratch()
        .unwrap();
    assert_eq!(scratch.metadata().unwrap().permissions().mode() & 0o077, 0);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn only_owned_marker_can_be_replaced() {
    let root = tempdir().unwrap();
    let directory = OutputDirectory::open(root.path()).unwrap();
    let foreign = root.path().join("foreign");
    fs::write(&foreign, b"x").unwrap();
    let (initial, _) = Rollback::default()
        .prepare()
        .unwrap()
        .commit_with_file(&directory, "manifest", |file| file.write_all(b"x"))
        .unwrap();
    let replacement = initial.replacement().unwrap().finish().unwrap();
    let marker = root.path().join("manifest");
    fs::rename(&marker, root.path().join("moved")).unwrap();
    fs::hard_link(&foreign, &marker).unwrap();
    assert!(initial.replace(replacement).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"x");
    assert_eq!(fs::read(foreign).unwrap(), b"x");
}

#[test]
#[ignore = "requires a writable volume without hard links"]
fn publish_copy_on_volume_without_links() {
    let root =
        tempfile::tempdir_in(std::env::var_os("INSV_COPY_VOLUME").expect("set INSV_COPY_VOLUME"))
            .unwrap();
    let directory = OutputDirectory::open(root.path()).unwrap();
    #[cfg(target_os = "macos")]
    for length in 253..=255 {
        let name = "x".repeat(length);
        let mut writer = create(&directory, &name).unwrap();
        writer.write_all(b"abort").unwrap();
        drop(writer);
        assert!(!root.path().join(name).exists());
    }
    for commit in [false, true] {
        let mut writer = WritableFile::temporary(&directory, ".test-").unwrap();
        writer.write_all(b"encoded").unwrap();
        let mut staged = writer.finish().unwrap();
        assert!(fs::hard_link(staged.path(), root.path().join("unexpected")).is_err());
        let mut batch = Rollback::default();
        batch.publish_copy(&mut staged, "copy").unwrap();
        let verified = batch.prepare().unwrap();
        staged.verify().unwrap();
        drop(staged);
        if commit {
            verified.commit().unwrap().verify().unwrap();
        } else {
            drop(verified);
        }
        let mut entries = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        if commit {
            // macOS may independently materialize an AppleDouble companion
            // when applying file metadata to a non-native volume.
            #[cfg(target_os = "macos")]
            if entries.first().is_some_and(|n| n == "._copy") {
                let data = fs::read(root.path().join("._copy")).unwrap();
                assert_eq!(&data[..4], &[0, 5, 22, 7]);
                entries.remove(0);
            }
            assert_eq!(entries, ["copy"]);
        } else {
            assert!(entries.is_empty());
        }
    }
    assert_eq!(fs::read(root.path().join("copy")).unwrap(), b"encoded");
}

#[cfg(windows)]
#[test]
fn active_lease_blocks_parent_rename_only_until_dropped() {
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path())
        .unwrap()
        .create_child("parent".as_ref())
        .unwrap();
    let moved = root.path().join("moved");
    let lease = parent.lease().unwrap();
    assert!(fs::rename(parent.path(), &moved).is_err());
    drop(lease);
    fs::rename(parent.path(), &moved).unwrap();
    assert!(parent.checked().is_err());
}

#[cfg(unix)]
#[test]
fn partial_write_and_buffered_flush_failure_invalidate_the_writer() {
    const CHILD: &str = "INSV_LIMITED_OUTPUT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "staging::tests::partial_write_and_buffered_flush_failure_invalidate_the_writer",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        return;
    }
    let copy_case = std::env::var_os("INSV_COPY_VOLUME").map(|path| {
        let root = tempfile::tempdir_in(path).unwrap();
        let directory = OutputDirectory::open(root.path()).unwrap();
        let mut file = create(&directory, "source").unwrap();
        file.write_all(&[9; 4096]).unwrap();
        (root, file.finish().unwrap())
    });
    // SAFETY: this isolated child runs a single test. Ignore the size-limit
    // signal so write(2) can report its error and pass a live limit structure.
    unsafe {
        assert_ne!(libc::signal(libc::SIGXFSZ, libc::SIG_IGN), libc::SIG_ERR);
        let limit = libc::rlimit {
            rlim_cur: 1024,
            rlim_max: 1024,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path()).unwrap();
    let mut writer = create(&parent, "part").unwrap();
    let mut buffer = io::BufWriter::with_capacity(8192, &mut writer);
    buffer.write_all(&[7; 4096]).unwrap();
    assert!(buffer.flush().is_err());
    drop(buffer);
    let written = fs::read(writer.path()).unwrap();
    assert!(!written.is_empty() && written.len() < 4096);
    assert!(written.iter().all(|&b| b == 7));
    assert!(writer.finish().is_err());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    if let Some((root, mut source)) = copy_case {
        let mut group = Rollback::default();
        let failure = group.publish_copy(&mut source, "copy").unwrap_err();
        assert_eq!(failure.raw_os_error(), Some(libc::EFBIG));
        assert!(group.prepare().is_err());
        assert!(!root.path().join("copy").exists());
        assert_eq!(fs::read(source.path()).unwrap(), [9; 4096]);
        drop(source);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}

#[test]
fn end_seek_cannot_adopt_an_external_append() {
    use std::io::{Seek, SeekFrom};
    let root = tempdir().unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    let mut output = WritableFile::create(&dir, "movie.part".as_ref()).unwrap();
    output.write_all(b"movie").unwrap();
    assert_eq!(output.seek(SeekFrom::End(-1)).unwrap(), 4);
    let path = output.path().to_owned();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"other")
        .unwrap();
    assert!(output.seek(SeekFrom::End(0)).is_err());
    assert!(output.write_all(b"trailer").is_err());
    assert!(output.finish().is_err());
    assert_eq!(fs::read(path).unwrap(), b"movieother");
}

#[test]
fn preserves_changed_seekable_lengths_on_finish_and_abort() {
    use std::io::{Seek, SeekFrom};
    let root = tempdir().unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    for finish in [false, true] {
        for changed in [b"abc".as_slice(), b"abcde-extra"] {
            let mut file = WritableFile::create(&dir, "video.part".as_ref()).unwrap();
            file.write_all(b"01cde").unwrap();
            file.rewind().unwrap();
            file.write_all(b"ab").unwrap();
            file.seek(SeekFrom::Start(32)).unwrap();
            fs::write(file.path(), changed).unwrap();
            if finish {
                assert!(file.finish().is_err());
            } else {
                drop(file);
            }
            let path = root.path().join("video.part");
            assert_eq!(fs::read(&path).unwrap(), changed);
            fs::remove_file(path).unwrap();
        }
    }
    let mut file = WritableFile::create(&dir, "backpatch".as_ref()).unwrap();
    file.write_all(b"01cde").unwrap();
    file.rewind().unwrap();
    file.write_all(b"ab").unwrap();
    file.seek(SeekFrom::Start(32)).unwrap();
    let sealed = file.finish().unwrap();
    assert_eq!(fs::read(sealed.path()).unwrap(), b"abcde");
    drop(sealed);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn rollback_never_removes_child_with_dot_underscore_entries() {
    let root = tempdir().unwrap();
    let mut batch = Rollback::default();
    let dir = create_dir(&mut batch, &root.path().join("folder")).unwrap();
    let sibling = create_dir(&mut batch, &root.path().join("empty")).unwrap();
    let unrelated = dir.path().join("._unrelated");
    fs::write(&unrelated, b"preserve").unwrap();
    drop(batch);
    dir.checked().unwrap();
    assert!(!sibling.path().exists());
    assert_eq!(fs::read(unrelated).unwrap(), b"preserve");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires macOS exFAT storage"]
fn exfat_preserves_companion_collisions() {
    let root = tempfile::tempdir_in(std::env::var_os("INSV_COPY_VOLUME").unwrap()).unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    let unrelated = root.path().join("._frame.png");
    fs::write(&unrelated, b"preserve").unwrap();
    assert!(create(&dir, "frame.png").is_err());
    assert!(dir.create_child("frame.png".as_ref()).is_err());
    let mut source = create(&dir, "source").unwrap().finish().unwrap();
    let mut group = Rollback::default();
    assert!(group.publish_copy(&mut source, "frame.png").is_err());
    drop(group);
    drop(source);
    assert!(!root.path().join("frame.png").exists());
    assert_eq!(fs::read(unrelated).unwrap(), b"preserve");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires macOS exFAT storage"]
fn exfat_rollback_preserves_edited_companion() {
    let root = tempfile::tempdir_in(std::env::var_os("INSV_COPY_VOLUME").unwrap()).unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    let mut group = Rollback::default();
    group
        .write(&dir, "frame.png", |f| f.write_all(b"frame"))
        .unwrap();
    let companion = root.path().join("._frame.png");
    fs::write(&companion, b"preserve").unwrap();
    drop(group);
    assert_eq!(fs::read(companion).unwrap(), b"preserve");
    assert_eq!(fs::read(root.path().join("frame.png")).unwrap(), b"frame");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires macOS exFAT storage"]
fn exfat_changed_companions_preserve_only_affected_entries() {
    let root = tempfile::tempdir_in(std::env::var_os("INSV_COPY_VOLUME").unwrap()).unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    let mut writer = create(&dir, "source").unwrap();
    writer.write_all(b"frame").unwrap();
    let mut source = writer.finish().unwrap();
    let mut group = Rollback::default();
    group.publish_copy(&mut source, "preserve").unwrap();
    group.publish_copy(&mut source, "remove").unwrap();
    let changed = group.create_directory(&dir, "folder").unwrap();
    let empty = group.create_directory(&dir, "empty").unwrap();
    let companion = root.path().join("._preserve");
    let modified = companion.metadata().unwrap().modified().unwrap();
    let mut bytes = fs::read(&companion).unwrap();
    bytes[0] ^= 1;
    fs::write(&companion, &bytes).unwrap();
    File::options()
        .write(true)
        .open(&companion)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let directory_companion = root.path().join("._folder");
    fs::rename(&directory_companion, root.path().join("._saved")).unwrap();
    fs::write(&directory_companion, b"unrelated").unwrap();
    drop(group);
    drop(source);
    assert_eq!(fs::read(companion).unwrap(), bytes);
    assert_eq!(fs::read(root.path().join("preserve")).unwrap(), b"frame");
    assert_eq!(fs::read(directory_companion).unwrap(), b"unrelated");
    changed.checked().unwrap();
    assert!(!empty.path().exists());
    for name in ["empty", "remove", "source"] {
        assert!(!root.path().join(name).exists());
        assert!(!root.path().join(format!("._{name}")).exists());
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires macOS exFAT storage"]
fn exfat_refuses_unsupported_publication_without_a_marker() {
    let root = tempfile::tempdir_in(std::env::var_os("INSV_COPY_VOLUME").unwrap()).unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    fs::write(root.path().join("keep"), b"unrelated").unwrap();
    let mut group = Rollback::default();
    group
        .write(&dir, "raw", |f| f.write_all(b"payload"))
        .unwrap();
    let Err(error) = group
        .prepare()
        .unwrap()
        .commit_with_file(&dir, "manifest.json", |file| file.write_all(b"marker"))
    else {
        panic!("unsupported rename succeeded");
    };
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert!(error.to_string().contains("APFS"));
    for name in ["raw", "._raw", "manifest.json", "._manifest.json"] {
        assert!(!root.path().join(name).exists());
    }
    assert_eq!(fs::read(root.path().join("keep")).unwrap(), b"unrelated");
    assert!(fs::read_dir(root.path()).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("insv-marker")));
}

#[test]
fn cancellation_between_still_verifications_removes_only_unchanged_outputs() {
    let root = tempdir().unwrap();
    let dir = OutputDirectory::open(root.path()).unwrap();
    let mut group = Rollback::default();
    for name in ["first", "second", "third"] {
        group
            .write(&dir, name, |f| f.write_all(b"encoded"))
            .unwrap();
    }
    let mut checks = 0;
    let result = group.commit_with_checkpoints(
        || {
            checks += 1;
            if checks == 3 {
                fs::write(root.path().join("third"), b"preserve").unwrap();
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        },
        std::convert::identity,
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(checks, 3);
    assert_eq!(fs::read(root.path().join("third")).unwrap(), b"preserve");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn cancellation_after_marker_write_rolls_back_and_allows_retry() {
    let root = tempdir().unwrap();
    let parent = OutputDirectory::open(root.path()).unwrap();
    fs::write(root.path().join("keep"), b"foreign").unwrap();
    for cancel in [true, false] {
        let mut group = Rollback::default();
        let dir = group.create_directory(&parent, "metashape").unwrap();
        group
            .write(&dir, "raw", |file| file.write_all(b"data"))
            .unwrap();
        let flag = std::sync::atomic::AtomicBool::new(false);
        let result = group.commit_marker(
            &dir,
            "manifest.json",
            &flag,
            || io::Error::from(io::ErrorKind::Interrupted),
            |file| {
                file.write_all(b"partial")?;
                let private = fs::read_dir(dir.path())?
                    .find_map(|entry| {
                        let path = entry.unwrap().path();
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with(".insv-marker-")
                            .then_some(path)
                    })
                    .unwrap();
                assert_eq!(fs::read(private)?, b"partial");
                flag.store(cancel, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            },
        );
        if cancel {
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
            assert!(!dir.path().exists());
        } else {
            result.unwrap();
            assert_eq!(
                fs::read(dir.path().join("manifest.json")).unwrap(),
                b"partial"
            );
        }
        assert_eq!(fs::read(root.path().join("keep")).unwrap(), b"foreign");
    }
}
