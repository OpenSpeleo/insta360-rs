//! Public outputs may coexist with user files. Only undo the exact entries
//! registered by this job. Retained checkpoints have no deletion authority.
use super::{
    handle, parent_of, replaced, verify_file, DirectoryStamp, FileStamp, OutputDirectory,
    StagedFile,
};
use same_file::Handle;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Compact, non-deleting receipts for files referenced by later output stages.
#[derive(Default)]
pub struct RetainedOutputs {
    parents: BTreeMap<PathBuf, OutputDirectory>,
    directories: BTreeMap<PathBuf, DirectoryStamp>,
    files: Vec<(PathBuf, FileStamp)>,
    incomplete: bool,
}

impl RetainedOutputs {
    /// Register an output through its live handle, after finishing writes.
    pub fn track_file(&mut self, path: &Path, file: &File) -> io::Result<()> {
        let parent = parent_of(path)?;
        if !self.has_directory(parent) {
            self.bind(&OutputDirectory::open(parent)?)?;
        }
        self.check_parent(parent)?;
        verify_file(path, file)?;
        self.files
            .push((path.to_owned(), FileStamp::capture(file)?));
        Ok(())
    }

    /// Exclusively create a file and register its final or partially written
    /// state even if the writer returns an error or unwinds. Incomplete writes
    /// prevent verification of the set.
    pub fn write<T, E: From<io::Error>>(
        &mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<T, E>,
    ) -> Result<T, E> {
        self.bind(directory)?;
        let mut pending = Pending {
            file: directory.create_file(name)?,
            path: directory.path().join(name),
            entries: Some(self),
        };
        // A callback may replace a &mut File. Only the originally reserved
        // handle can grant rollback rights, including during unwinding.
        let mut writer = pending.file.try_clone()?;
        let result = write(&mut writer);
        if result.is_ok() && Handle::from_file(writer)? != handle(&pending.file)? {
            return Err(replaced(&pending.path).into());
        }
        pending.register(result.is_ok())?;
        result
    }

    fn has_directory(&self, path: &Path) -> bool {
        self.directories.contains_key(path) || self.parents.contains_key(path)
    }

    // A fresh lease at a displaced path cannot supersede a prior receipt.
    // Walk only the ancestors of this entry, never its siblings or the file
    // inventory. The same check protects both creation and rollback.
    fn check_ancestry(&self, path: &Path) -> io::Result<()> {
        for ancestor in path.ancestors() {
            let ancestor = if ancestor.as_os_str().is_empty() {
                Path::new(".")
            } else {
                ancestor
            };
            if let Some(parent) = self.parents.get(ancestor) {
                parent.checked()?;
            } else if let Some(directory) = self.directories.get(ancestor) {
                directory.verify(ancestor)?;
            }
        }
        Ok(())
    }

    fn bind(&mut self, directory: &OutputDirectory) -> io::Result<()> {
        let path = directory.path();
        self.check_ancestry(path)?;
        if !self.has_directory(path) {
            self.parents.insert(path.to_owned(), directory.clone());
        }
        Ok(())
    }

    // A displaced sibling cannot invalidate an independent parent's receipt.
    fn check_parent(&self, path: &Path) -> io::Result<()> {
        if !self.has_directory(path) {
            return Err(io::Error::other("unregistered output directory"));
        }
        self.check_ancestry(path)
    }

    /// Verify every directory and file before publishing a reference to the set.
    pub fn verify(&self) -> io::Result<()> {
        if self.incomplete {
            return Err(io::Error::other("incomplete output write"));
        }
        for (path, stamp) in &self.directories {
            stamp.verify(path)?;
        }
        for parent in self.parents.values() {
            parent.checked()?;
        }
        for (path, stamp) in &self.files {
            stamp.verify(path)?;
        }
        Ok(())
    }
}

/// Undo an unfinished group of outputs in reverse creation order.
/// Only still-owned, unchanged files and empty owned directories are removed.
#[derive(Default)]
#[must_use = "dropping an uncommitted group rolls back its unchanged outputs"]
pub struct Rollback {
    // Keep the small linked group open through registration and rollback.
    linked: Vec<File>,
    entries: RetainedOutputs,
}

impl Rollback {
    /// Bind a batch to its selected directory without taking ownership of it.
    pub fn for_directory(parent: &OutputDirectory) -> Self {
        let mut batch = Self::default();
        batch
            .entries
            .parents
            .insert(parent.path().to_owned(), parent.clone());
        batch
    }

    /// Publish one member of a bounded group alongside its temporary file.
    /// On volumes without hard links, reserve a vacant name and copy from the
    /// verified reader. Both paths participate in the same rollback.
    pub fn publish_copy(&mut self, staged: &StagedFile, name: &str) -> io::Result<()> {
        staged.verify()?;
        let parent = staged.parent();
        let destination = parent.child(name)?;
        self.entries.bind(parent)?;
        let original = staged.original.try_clone()?;
        let published = match fs::hard_link(staged.path(), &destination) {
            Ok(()) => {
                self.entries.track_file(&destination, &original)?;
                original
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {
                let mut reader = staged.reader()?;
                self.write(parent, name, |out| {
                    io::copy(&mut reader, out)?;
                    out.flush()?;
                    out.try_clone()
                })?
            }
        };
        self.linked.push(published);
        Ok(())
    }

    /// Create a new directory. The first directory pins its existing parent.
    /// Use that parent or a registered directory for each subsequent child,
    /// keeping the same spelling so all ancestors can be checked on rollback.
    pub fn create_directory(&mut self, path: &Path) -> io::Result<OutputDirectory> {
        if self.entries.has_directory(path) {
            return Err(replaced(path));
        }
        let parent = parent_of(path)?;
        if self.entries.parents.is_empty() && self.entries.directories.is_empty() {
            self.entries
                .bind(&OutputDirectory::open_selected(parent)?)?;
        }
        self.entries.check_parent(parent)?;
        fs::create_dir(path)?;
        let directory = OutputDirectory::open(path)?;
        self.entries
            .directories
            .insert(path.to_owned(), directory.stamp()?);
        Ok(directory)
    }

    pub(crate) fn track(&mut self, path: PathBuf, stamp: FileStamp) {
        self.entries.files.push((path, stamp));
    }

    /// Exclusively create a file and register its final or partially written
    /// state even if the writer returns an error or unwinds. An interrupted
    /// write keeps the group under rollback protection and prevents preparation.
    pub fn write<T, E: From<io::Error>>(
        &mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<T, E>,
    ) -> Result<T, E> {
        self.entries.write(directory, name, write)
    }

    /// Check the entire group immediately before committing.
    pub fn verify(&self) -> io::Result<()> {
        self.entries.verify()
    }

    /// Freeze the set after validation. The guard still rolls back if the
    /// application cannot register these outputs or receives cancellation.
    pub fn prepare(self) -> io::Result<VerifiedOutputs> {
        self.verify()?;
        Ok(VerifiedOutputs(self))
    }
}

/// A validated output set awaiting its application's final publication step.
#[must_use = "dropping the guard still rolls back the group"]
pub struct VerifiedOutputs(Rollback);

impl VerifiedOutputs {
    /// The validated files in registration order, for recording the exact
    /// published entries without opening the paths again.
    pub fn files(&self) -> &[(PathBuf, FileStamp)] {
        &self.0.entries.files
    }

    /// Complete the batch and retain non-deleting receipts if needed.
    pub fn commit(mut self) -> RetainedOutputs {
        std::mem::take(&mut self.0.entries)
    }

    /// Write a final marker only after verifying its dependencies. A failed
    /// write leaves the marker and dependencies under rollback protection.
    pub fn commit_with_file<T, E: From<io::Error>>(
        mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<T, E>,
    ) -> Result<(T, RetainedOutputs), E> {
        let result = self.0.write(directory, name, write)?;
        // The marker writer can run arbitrary code after preparation. Do not
        // commit a reference to a dependency changed during that callback.
        self.0.verify()?;
        Ok((result, self.commit()))
    }
}

struct Pending<'a> {
    file: File,
    path: PathBuf,
    entries: Option<&'a mut RetainedOutputs>,
}

impl Pending<'_> {
    fn register(&mut self, complete: bool) -> io::Result<()> {
        if let Some(entries) = self.entries.take() {
            let registered = entries.track_file(&self.path, &self.file);
            entries.incomplete |= !complete || registered.is_err();
            registered?;
        }
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let _ = self.register(false);
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        for (path, original) in self.entries.files.iter().rev() {
            if parent_of(path)
                .and_then(|p| self.entries.check_parent(p))
                .is_ok()
                && original.verify(path).is_ok()
            {
                let _ = fs::remove_file(path);
            }
        }
        for path in self.entries.directories.keys().rev() {
            if self.entries.check_ancestry(path).is_ok() {
                let _ = fs::remove_dir(path);
            }
        }
    }
}
