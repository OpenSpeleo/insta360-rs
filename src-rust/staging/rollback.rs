//! A group has destructive authority only until a successful consuming commit.
use super::{replaced, FileStamp, OutputDirectory, OutputWriter, SealedFile, WritableFile};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Compact, non-deleting receipts for outputs referenced by later stages.
#[derive(Default)]
pub struct RetainedOutputs {
    parents: BTreeMap<PathBuf, OutputDirectory>,
    files: Vec<(PathBuf, FileStamp)>,
    incomplete: bool,
}

impl RetainedOutputs {
    fn bind(&mut self, parent: &OutputDirectory) -> io::Result<()> {
        for ancestor in parent.path().ancestors() {
            if let Some(d) = self.parents.get(ancestor) {
                // The operation checks its own parent. A different selection
                // must also satisfy the earlier binding for this path.
                if !d.same_selection(parent) {
                    d.checked()?;
                }
            }
        }
        self.parents
            .entry(parent.path().to_owned())
            .or_insert_with(|| parent.clone());
        Ok(())
    }

    fn record(&mut self, file: SealedFile) {
        self.files
            .push((file.path().to_owned(), file.into_receipt()));
    }

    /// Retain a finished sidecar without creating a rollback authority.
    pub fn retain(&mut self, file: SealedFile) -> io::Result<()> {
        self.bind(file.parent())?;
        file.verify()?;
        self.record(file);
        Ok(())
    }

    /// Create a content-checked sidecar, poisoning the set on interruption.
    pub fn write<T, E: From<io::Error>>(
        &mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut OutputWriter<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let prior = std::mem::replace(&mut self.incomplete, true);
        self.bind(directory)?;
        let mut file = WritableFile::checked_content(directory, OsStr::new(name))?;
        let result = write(&mut OutputWriter(&mut file))?;
        let sealed = file.finish()?;
        self.record(sealed);
        self.incomplete = prior;
        Ok(result)
    }

    /// Check every parent and file once, independent of the number of siblings.
    pub fn verify(&self) -> io::Result<()> {
        self.verify_with(|| Ok(()), std::convert::identity)
    }

    fn verify_with<E>(
        &self,
        mut checkpoint: impl FnMut() -> Result<(), E>,
        error: impl Fn(io::Error) -> E,
    ) -> Result<(), E> {
        if self.incomplete {
            return Err(error(io::Error::other("incomplete output write")));
        }
        for parent in self.parents.values() {
            checkpoint()?;
            parent.checked().map_err(&error)?;
        }
        for (path, stamp) in &self.files {
            checkpoint()?;
            stamp.verify(path).map_err(&error)?;
        }
        checkpoint()
    }
}

/// Undo only unchanged public entries, in reverse creation order.
#[derive(Default)]
#[must_use = "dropping an uncommitted group rolls back its unchanged outputs"]
pub struct Rollback {
    entries: RetainedOutputs,
    created: Vec<OutputDirectory>,
}

impl Rollback {
    /// Bind the group to an existing prepared directory without owning it.
    pub fn for_directory(parent: &OutputDirectory) -> Self {
        let mut batch = Self::default();
        batch
            .entries
            .parents
            .insert(parent.path().to_owned(), parent.clone());
        batch
    }

    /// Create a new immediate child and own it until commit.
    pub fn create_directory(
        &mut self,
        parent: &OutputDirectory,
        name: &str,
    ) -> io::Result<OutputDirectory> {
        self.entries.bind(parent)?;
        let path = parent.path().join(name);
        if self.entries.parents.contains_key(&path) {
            return Err(replaced(&path));
        }
        let dir = parent.create_child(OsStr::new(name))?;
        self.created.push(dir.clone());
        self.entries.parents.insert(path, dir.clone());
        Ok(dir)
    }

    /// Write a sidecar under rollback protection without exposing a raw writer.
    pub fn write<T, E: From<io::Error>>(
        &mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut OutputWriter<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        self.entries.write(directory, name, write)
    }

    /// Transfer a sealed sibling to a vacant name under rollback protection.
    pub fn publish(&mut self, file: SealedFile, name: &OsStr) -> io::Result<()> {
        let prior = std::mem::replace(&mut self.entries.incomplete, true);
        self.entries.bind(file.parent())?;
        let published = file.move_to(name)?;
        self.entries.record(published);
        self.entries.incomplete = prior;
        Ok(())
    }

    /// Publish one copy. A successful link inherits its sealed receipt, never
    /// a new baseline. Register it before the next fallible operation.
    pub fn publish_copy(&mut self, file: &mut SealedFile, name: &str) -> io::Result<()> {
        let prior = std::mem::replace(&mut self.entries.incomplete, true);
        self.entries.bind(file.parent())?;
        let destination = file.parent().path().join(name);
        let name = OsStr::new(name);
        if file.try_link(name)? {
            self.entries.files.push((destination, file.stamp().clone()));
        } else {
            self.copy(file, name)?;
        }
        self.entries.incomplete = prior;
        Ok(())
    }

    fn copy(&mut self, source: &SealedFile, name: &OsStr) -> io::Result<()> {
        let mut reader = source.reader()?.take(source.stamp().length);
        let mut output = WritableFile::checked_content(source.parent(), name)?;
        let count = io::copy(&mut reader, &mut output)?;
        let copied = output.finish()?;
        if count != source.stamp().length
            || source
                .stamp()
                .digest
                .is_some_and(|d| Some(d) != copied.stamp().digest)
        {
            return Err(replaced(source.path()));
        }
        source.verify()?;
        copied.verify()?;
        self.entries.record(copied);
        Ok(())
    }

    /// Check the group without transferring authority.
    pub fn verify(&self) -> io::Result<()> {
        self.entries.verify()
    }

    /// Freeze a validated set. Failed registration still rolls back.
    pub fn prepare(self) -> io::Result<VerifiedOutputs> {
        self.verify()?;
        Ok(VerifiedOutputs(self))
    }

    /// Validate dependencies, write the initial marker privately and recheck
    /// the group before publication. Poll cancellation throughout both checks.
    pub fn commit_marker<E: From<io::Error>>(
        self,
        directory: &OutputDirectory,
        name: &str,
        cancel: &AtomicBool,
        cancelled: impl Fn() -> E,
        write: impl FnOnce(&mut OutputWriter<'_>) -> Result<(), E>,
    ) -> Result<(super::PublishedMarker, RetainedOutputs), E> {
        let checkpoint = || {
            if cancel.load(Ordering::Relaxed) {
                Err(cancelled())
            } else {
                Ok(())
            }
        };
        self.entries.verify_with(checkpoint, E::from)?;
        VerifiedOutputs(self).commit_with_file_checked(directory, name, write, checkpoint)
    }

    /// Verify and release a group in one pass when no registration is needed.
    /// Use prepare and VerifiedOutputs::commit around any fallible callback.
    pub fn commit_unregistered(self) -> io::Result<()> {
        self.commit_with_checkpoints(|| Ok(()), std::convert::identity)
    }

    pub(crate) fn commit_with_checkpoints<E>(
        self,
        checkpoint: impl FnMut() -> Result<(), E>,
        error: impl Fn(io::Error) -> E,
    ) -> Result<(), E> {
        self.entries.verify_with(checkpoint, error)?;
        VerifiedOutputs(self).retain();
        Ok(())
    }
}

/// A validated set with one consuming, fallible commit.
#[must_use = "dropping a prepared group still rolls back its unchanged outputs"]
pub struct VerifiedOutputs(Rollback);
impl VerifiedOutputs {
    /// Exact files in registration order, including each overlap copy.
    pub fn files(&self) -> &[(PathBuf, FileStamp)] {
        &self.0.entries.files
    }

    /// Original resolved destination for relative metadata references.
    pub fn relative_path(
        &self,
        root: &OutputDirectory,
        path: &std::path::Path,
    ) -> io::Result<PathBuf> {
        let parent = path
            .parent()
            .and_then(|p| self.0.entries.parents.get(p))
            .ok_or_else(|| replaced(path))?;
        let dir = parent
            .resolved()
            .strip_prefix(root.resolved())
            .map_err(|_| replaced(path))?;
        Ok(dir.join(path.file_name().ok_or_else(|| replaced(path))?))
    }

    /// Recheck after registration, then relinquish rollback rights.
    pub fn commit(self) -> io::Result<RetainedOutputs> {
        self.0.verify()?;
        Ok(self.retain())
    }

    fn retain(mut self) -> RetainedOutputs {
        self.0.created.clear();
        std::mem::take(&mut self.0.entries)
    }

    /// Stage the initial marker privately and validate dependencies again
    /// after the callback. Keep rollback armed through the last verification.
    pub fn commit_with_file<E: From<io::Error>>(
        self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut OutputWriter<'_>) -> Result<(), E>,
    ) -> Result<(super::PublishedMarker, RetainedOutputs), E> {
        self.commit_with_file_checked(directory, name, write, || Ok(()))
    }

    fn commit_with_file_checked<E: From<io::Error>>(
        mut self,
        directory: &OutputDirectory,
        name: &str,
        write: impl FnOnce(&mut OutputWriter<'_>) -> Result<(), E>,
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<(super::PublishedMarker, RetainedOutputs), E> {
        let mut marker = WritableFile::temporary(directory, ".insv-marker-")?;
        write(&mut OutputWriter(&mut marker))?;
        let marker = marker.finish()?;
        let authority = super::PublishedMarker::prepare(&marker, name)?;
        self.0.entries.bind(directory)?;
        self.0.entries.verify_with(&mut checkpoint, E::from)?;
        let published = marker.move_to_checked(OsStr::new(name), checkpoint)?;
        self.0.entries.record(published);
        Ok((authority, self.retain()))
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        for (path, stamp) in self.entries.files.iter().rev() {
            if let (Some(parent), Some(name)) = (
                path.parent().and_then(|p| self.entries.parents.get(p)),
                path.file_name(),
            ) {
                let _ = stamp.remove(parent, name);
            }
        }
        for dir in self.created.iter().rev() {
            let _ = dir.remove_empty();
        }
    }
}
