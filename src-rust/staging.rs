//! Ownership of INSV output files across encoding, publication and rollback.
//!
//! Keep live handles for bounded sets. Use compact receipts for large batches.
//! A path is checked again before a destructive operation. These checks detect
//! displacement between operations, but cannot serialize concurrent renames.
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use same_file::Handle;
use tempfile::{NamedTempFile, TempPath};

mod rollback;
pub use rollback::{RetainedOutputs, Rollback, VerifiedOutputs};

fn replaced(path: &Path) -> io::Error {
    io::Error::other(format!("staging path was replaced: {}", path.display()))
}

fn handle(file: &File) -> io::Result<Handle> {
    Handle::from_file(file.try_clone()?)
}

fn require_file(path: &Path) -> io::Result<()> {
    if path.symlink_metadata()?.is_file() {
        Ok(())
    } else {
        Err(replaced(path))
    }
}

/// Verify a regular directory entry against a still-open output. A symlink
/// back to the same file is a different entry and must never be published.
pub fn verify_file(path: &Path, file: &File) -> io::Result<()> {
    require_file(path)?;
    if Handle::from_path(path)? == handle(file)? {
        Ok(())
    } else {
        Err(replaced(path))
    }
}

/// The stable part of an identity, even while a writer is changing the file.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileKey {
    #[cfg(unix)]
    id: (u64, u64),
    #[cfg(not(unix))]
    id: u64,
    created: Option<SystemTime>,
}

impl FileKey {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        Self::with_metadata(file, &file.metadata()?)
    }

    #[cfg(unix)]
    fn unix_id(metadata: &Metadata) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    }

    pub(crate) fn with_metadata(_file: &File, metadata: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        let id = Self::unix_id(metadata);
        #[cfg(not(unix))]
        let id = {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            handle(_file)?.hash(&mut hash);
            hash.finish()
        };
        Ok(Self {
            id,
            created: metadata.created().ok(),
        })
    }
}

/// Compact receipt for a *finished* output. A change to length, modification
/// time or file identity prevents rollback of that entry.
/// Serialized receipts are for private, same-job journals only. They grant
/// no deletion rights and are neither content hashes nor portable file IDs.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileStamp {
    key: FileKey,
    modified: SystemTime,
    length: u64,
}

impl FileStamp {
    /// Capture from the writer's handle after flushing buffered writes.
    pub fn capture(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("expected a regular output file"));
        }
        Ok(Self {
            key: FileKey::with_metadata(file, &metadata)?,
            modified: metadata.modified()?,
            length: metadata.len(),
        })
    }

    /// Check that the completed file still occupies this regular directory entry.
    pub fn verify(&self, path: &Path) -> io::Result<()> {
        // On Unix a single lstat contains the complete receipt, including
        // for very large batches. Other platforms use the open-file identity.
        #[cfg(unix)]
        let matches = {
            let m = path.symlink_metadata()?;
            m.is_file()
                && self.key.id == FileKey::unix_id(&m)
                && self.key.created == m.created().ok()
                && self.modified == m.modified()?
                && self.length == m.len()
        };
        #[cfg(not(unix))]
        let matches = {
            require_file(path)?;
            Self::capture(&File::open(path)?)? == *self
        };
        if !matches {
            return Err(replaced(path));
        }
        Ok(())
    }
}

/// Compact identity for a prepared directory. Adding files does not change it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryStamp(FileKey);

impl DirectoryStamp {
    /// Record a real directory, excluding links at the final component.
    pub fn capture(path: &Path) -> io::Result<Self> {
        OutputDirectory::open(path)?.stamp()
    }

    /// Reject a missing, substituted or redirected directory.
    pub fn verify(&self, path: &Path) -> io::Result<()> {
        if Self::capture(path)? == *self {
            Ok(())
        } else {
            Err(replaced(path))
        }
    }
}

/// A bounded directory lease for creating files under the selected parent.
#[derive(Clone, Debug)]
pub struct OutputDirectory {
    path: PathBuf,
    handle: std::sync::Arc<Handle>,
    follow_selected_link: bool,
}

impl OutputDirectory {
    /// Pin a real directory created or prepared by the export.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::acquire(path, false)
    }

    /// Pin an explicitly selected parent. A user-selected link may continue
    /// resolving to its original directory. Generated children never follow links.
    pub fn open_selected(path: &Path) -> io::Result<Self> {
        Self::acquire(path, true)
    }

    // same_file opens a path for reading on Unix. Reject non-directories
    // first so a named pipe cannot block selection, rechecks or cleanup.
    fn directory_handle(path: &Path, follow_selected_link: bool) -> io::Result<Handle> {
        let metadata = if follow_selected_link {
            path.metadata()?
        } else {
            path.symlink_metadata()?
        };
        if !metadata.is_dir() {
            return Err(replaced(path));
        }
        Handle::from_path(path)
    }

    fn acquire(path: &Path, follow_selected_link: bool) -> io::Result<Self> {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let handle = Self::directory_handle(path, follow_selected_link)?;
        if !handle.as_file().metadata()?.is_dir() {
            return Err(replaced(path));
        }
        Ok(Self {
            path: path.to_owned(),
            handle: std::sync::Arc::new(handle),
            follow_selected_link,
        })
    }

    fn stamp(&self) -> io::Result<DirectoryStamp> {
        FileKey::read(self.handle.as_file()).map(DirectoryStamp)
    }

    /// Original path for diagnostics and relative names.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Revalidate the original directory immediately before using its name.
    pub fn checked(&self) -> io::Result<&Path> {
        if Self::directory_handle(&self.path, self.follow_selected_link)? != *self.handle {
            return Err(io::Error::other(format!(
                "output directory was replaced: {}",
                self.path.display()
            )));
        }
        Ok(&self.path)
    }

    /// Exclusively create one immediate child. Nested paths must be resolved
    /// one verified directory at a time.
    pub fn create_file(&self, name: &str) -> io::Result<File> {
        File::create_new(self.child(name)?)
    }

    fn child(&self, name: &str) -> io::Result<PathBuf> {
        let mut parts = Path::new(name).components();
        if !matches!(parts.next(), Some(Component::Normal(part)) if part == name)
            || parts.next().is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected one file name",
            ));
        }
        Ok(self.checked()?.join(name))
    }
}

/// An exclusively created temporary file whose name and parent remain pinned.
pub struct StagedFile {
    path: Option<TempPath>,
    original: File,
    parent: OutputDirectory,
}

impl StagedFile {
    /// Reserve an unused temporary name. Write through the returned open file.
    pub fn create(path: &Path) -> io::Result<(Self, File)> {
        let mut temporary = TempPath::try_from_path(path)?;
        temporary.disable_cleanup(true);
        let parent = OutputDirectory::open_selected(parent_of(&temporary)?)?;
        let file = File::create_new(&temporary)?;
        Self::new(temporary, file, parent)
    }

    /// Transfer cleanup from tempfile to the checked guard before any fallible work.
    pub fn from_tempfile(mut file: NamedTempFile) -> io::Result<(Self, File)> {
        file.disable_cleanup(true);
        let (file, path) = file.into_parts();
        let parent = OutputDirectory::open_selected(parent_of(&path)?)?;
        Self::new(path, file, parent)
    }

    fn new(path: TempPath, file: File, parent: OutputDirectory) -> io::Result<(Self, File)> {
        let guard = Self {
            path: Some(path),
            original: file,
            parent,
        };
        guard.verify()?;
        let writer = guard.original.try_clone()?;
        Ok((guard, writer))
    }

    /// Original parent for rollback of a bounded group of published links.
    pub(crate) fn parent(&self) -> &OutputDirectory {
        &self.parent
    }

    /// Temporary name for a checked same-directory link or diagnostic.
    pub fn path(&self) -> &Path {
        self.path.as_deref().expect("unpublished temporary file")
    }

    /// Verify both the parent directory and the file's current entry.
    pub fn verify(&self) -> io::Result<()> {
        self.parent.checked()?;
        verify_file(self.path(), &self.original)
    }

    fn verify_destination(&self, output: &Path) -> io::Result<()> {
        self.verify()?;
        if OutputDirectory::directory_handle(parent_of(output)?, true)? != *self.parent.handle {
            return Err(replaced(output));
        }
        Ok(())
    }

    /// Sync and atomically replace an existing marker identified by its live
    /// handle. Flush user-space buffers and verify application-specific content
    /// first. The filesystem checks and rename are separate operations.
    pub fn replace_verified(mut self, output: &Path, original: &File) -> io::Result<()> {
        self.original.sync_all()?;
        self.verify_destination(output)?;
        verify_file(output, original)?;
        fs::rename(self.path(), output)?;
        self.path.take();
        Ok(())
    }

    /// Publish into a vacant name while keeping the guard responsible for
    /// cleanup when publication fails.
    pub fn publish_noclobber(mut self, output: &Path) -> io::Result<()> {
        self.verify_destination(output)?;
        let path = self.path.take().expect("unpublished temporary file");
        if let Err(error) = path.persist_noclobber(output) {
            self.path = Some(error.path);
            return Err(error.error);
        }
        Ok(())
    }

    pub(crate) fn reader(&self) -> io::Result<File> {
        // Independent read-only cursor for the next processing stage. Check
        // against the writer before transferring the temporary name.
        self.verify()?;
        let reader = File::open(self.path())?;
        if handle(&reader)? != handle(&self.original)? {
            return Err(replaced(self.path()));
        }
        Ok(reader)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if self.path.is_some() && self.verify().is_ok() {
            let _ = fs::remove_file(self.path());
        }
    }
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Ok(Path::new(".")),
        Some(p) => Ok(p),
        None => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output must name a file",
        )),
    }
}

#[cfg(test)]
mod tests;
