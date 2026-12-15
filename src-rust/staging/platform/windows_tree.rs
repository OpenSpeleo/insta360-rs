//! Windows cannot rename a directory over an existing directory. Leave that
//! exact empty destination in place and move verified children without replace.
//! Readers may see a partial tree. Its completion marker always moves last.
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use super::{entry, ordinary, replaced, validate, Lease};
use crate::staging::{FileStamp, OutputDirectory};

#[derive(Debug, thiserror::Error)]
#[error("publication failed ({error}) and recovery was incomplete. Check {staging} and {target} before retrying")]
struct IncompleteRecovery {
    error: io::Error,
    staging: std::path::PathBuf,
    target: std::path::PathBuf,
}

enum Receipt<'a> {
    Directory(&'a OutputDirectory),
    File(&'a FileStamp),
}

/// One top-level move including all its descendants. Borrow the existing
/// receipts instead of refreshing them from the filesystem before recovery.
#[derive(Default)]
struct Group<'a>(Vec<(&'a Path, Receipt<'a>)>);

impl Group<'_> {
    fn verify(&self, root: &Path) -> io::Result<()> {
        let mut remaining = self.0.len() - 1;
        for (relative, receipt) in &self.0 {
            let path = root.join(relative);
            match receipt {
                Receipt::File(stamp) => stamp.verify(&path)?,
                Receipt::Directory(directory) => {
                    let metadata = path.symlink_metadata()?;
                    if !metadata.is_dir()
                        || !ordinary(&metadata)
                        || entry(&path)? != *directory.key()
                    {
                        return Err(replaced(&path));
                    }
                    // Every expected member must be present. Count actual
                    // children too so an extra file blocks moving this subtree.
                    for child in fs::read_dir(&path)? {
                        child?;
                        remaining = remaining.checked_sub(1).ok_or_else(|| replaced(&path))?;
                    }
                }
            }
        }
        if remaining != 0 {
            return Err(replaced(root));
        }
        Ok(())
    }
}

pub(crate) struct Tree<'a> {
    root: &'a Path,
    marker: &'a OsStr,
    children: BTreeMap<&'a OsStr, Group<'a>>,
}

impl<'a> Tree<'a> {
    pub(crate) fn recovery_incomplete(error: &io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(|e| e.is::<IncompleteRecovery>())
    }

    pub(crate) fn new(root: &'a Path, marker: &'a OsStr) -> Self {
        Self {
            root,
            marker,
            children: BTreeMap::new(),
        }
    }

    pub(crate) fn directory(&mut self, directory: &'a OutputDirectory) -> io::Result<()> {
        self.insert(directory.path(), Receipt::Directory(directory))
    }

    pub(crate) fn file(&mut self, path: &'a Path, stamp: &'a FileStamp) -> io::Result<()> {
        self.insert(path, Receipt::File(stamp))
    }

    fn insert(&mut self, path: &'a Path, receipt: Receipt<'a>) -> io::Result<()> {
        let relative = path.strip_prefix(self.root).map_err(|_| replaced(path))?;
        for part in relative.iter() {
            validate(part)?;
        }
        let name = relative.iter().next().ok_or_else(|| replaced(path))?;
        self.children
            .entry(name)
            .or_default()
            .0
            .push((relative, receipt));
        Ok(())
    }

    pub(crate) fn publish(
        mut self,
        source: &OutputDirectory,
        destination: &OutputDirectory,
    ) -> io::Result<()> {
        let from = Root::hold(source)?;
        let to = Root::hold(destination)?;
        from.check_count(self.children.len())?;
        to.check_count(0)?;
        let marker = self
            .children
            .remove(self.marker)
            .ok_or_else(|| replaced(self.root))?;
        if !matches!(marker.0.as_slice(), [(_, Receipt::File(_))]) {
            return Err(replaced(self.root));
        }
        let mut moved = Vec::with_capacity(self.children.len());
        let result = (|| {
            for (&name, group) in &self.children {
                from.move_group(name, group, &to)?;
                moved.push((name, group));
            }
            from.check_count(1)?;
            to.check_count(moved.len())?;
            for (_, group) in &moved {
                group.verify(destination.resolved())?;
            }
            from.move_group(self.marker, &marker, &to)
        })();
        if let Err(error) = result {
            return Err(from.recover(&to, moved, error));
        }
        // The marker move was the commit point. Only best-effort removal of
        // the now-empty staging directory remains, after releasing its lease.
        drop(from);
        let _ = source.remove_empty();
        Ok(())
    }
}

struct Root<'a> {
    directory: &'a OutputDirectory,
    _lease: Lease,
}

impl<'a> Root<'a> {
    fn hold(directory: &'a OutputDirectory) -> io::Result<Self> {
        Ok(Self {
            directory,
            _lease: directory.lease()?,
        })
    }

    fn check_count(&self, expected: usize) -> io::Result<()> {
        let path = self.directory.resolved();
        let mut entries = fs::read_dir(path)?;
        for _ in 0..expected {
            entries.next().ok_or_else(|| replaced(path))??;
        }
        if entries.next().is_some() {
            return Err(replaced(path));
        }
        Ok(())
    }

    fn recover(
        &self,
        target: &Self,
        moved: Vec<(&OsStr, &Group<'_>)>,
        error: io::Error,
    ) -> io::Error {
        let mut incomplete = false;
        for (name, group) in moved.into_iter().rev() {
            if target.move_group(name, group, self).is_err() {
                incomplete = true;
            }
        }
        if incomplete {
            io::Error::other(IncompleteRecovery {
                error,
                staging: self.directory.path().to_owned(),
                target: target.directory.path().to_owned(),
            })
        } else {
            error
        }
    }

    fn move_group(&self, name: &OsStr, group: &Group<'_>, to: &Self) -> io::Result<()> {
        self.directory.checked()?;
        to.directory.checked()?;
        group.verify(self.directory.resolved())?;
        #[cfg(windows)]
        super::windows::move_new(
            &self.directory.resolved().join(name),
            &to.directory.resolved().join(name),
        )?;
        // Exercise the same recovery algorithm on Unix using a real exclusive
        // cross-directory rename. Production Unix publication moves the root.
        #[cfg(all(unix, test))]
        rustix::fs::renameat_with(
            &self._lease.0,
            name,
            &to._lease.0,
            name,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::staging::WritableFile;
    use std::io::Write;

    #[test]
    fn recovery_never_overwrites_or_moves_a_changed_subtree() {
        for collision in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let parent = OutputDirectory::open(temp.path()).unwrap();
            let staging = parent.create_child("staging".as_ref()).unwrap();
            let target = parent.create_child("target".as_ref()).unwrap();
            let name = OsStr::new("input");
            let input = staging.create_child(name).unwrap();
            let mut writer = WritableFile::create(&input, "raw".as_ref()).unwrap();
            writer.write_all(b"original").unwrap();
            let receipt = writer.finish().unwrap().into_receipt();
            let source = staging.path().join("input/raw");
            let dest = target.path().join("input/raw");
            let mut tree = Tree::new(staging.path(), "marker".as_ref());
            tree.directory(&input).unwrap();
            tree.file(&source, &receipt).unwrap();
            let group = &tree.children[name];
            let from = Root::hold(&staging).unwrap();
            let to = Root::hold(&target).unwrap();
            from.move_group(name, group, &to).unwrap();
            if collision {
                // A new *empty* directory would be clobbered by Unix rename.
                fs::create_dir(input.path()).unwrap();
            } else {
                fs::write(&dest, b"edited").unwrap();
            }
            let failure = from.check_count(2).unwrap_err();
            let error = from.recover(&to, vec![(name, group)], failure);
            assert!(Tree::recovery_incomplete(&error));
            if collision {
                assert_eq!(fs::read_dir(input.path()).unwrap().count(), 0);
                assert_eq!(fs::read(&dest).unwrap(), b"original");
            } else {
                assert!(!input.path().exists());
                assert_eq!(fs::read(&dest).unwrap(), b"edited");
            }
            assert!(!target.path().join("marker").exists());
            target.checked().unwrap();
        }
    }
}
