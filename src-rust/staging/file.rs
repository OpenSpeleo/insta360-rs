//! Linear reservation, completion, and transfer of cleanup responsibility.
#[cfg(windows)]
use super::FileKey;
use super::{platform, replaced, FileStamp, OutputDirectory};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

#[derive(Debug)]
struct Reservation {
    parent: OutputDirectory,
    path: PathBuf,
    active: ActiveFile,
    companion: platform::Companion,
    hash: Option<Sha256>,
    armed: bool,
    finished: Option<FileStamp>,
    linked: Option<PathBuf>,
}

impl Reservation {
    fn name(&self) -> &OsStr {
        self.path.file_name().expect("validated child")
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(lease) = self.parent.lease() else {
            return;
        };
        // A temporary alias of an edited public image can be released while
        // preserving the public name. Never delete its only surviving entry.
        if let Some(stamp) = &self.finished {
            if stamp.key.verify(&self.path).is_err() {
                return;
            }
            if !self
                .linked
                .as_ref()
                .is_some_and(|p| stamp.key.verify(p).is_ok())
                && stamp.verify(&self.path).is_err()
            {
                return;
            }
        } else {
            let Some(file) = self.active.0.upgrade() else {
                return;
            };
            let digest = self.hash.take().map(|h| h.finalize().into());
            let Ok(stamp) = file.capture(digest, &self.companion) else {
                return;
            };
            if stamp.verify(&self.path).is_err() {
                return;
            }
        }
        let _ = lease.remove(self.name(), false, &self.companion);
    }
}

// Compare actual size with the extent of successful writes, even for
// seekable outputs whose contents are deliberately not hashed.
#[derive(Debug)]
struct Writer {
    file: File,
    length: AtomicU64,
}

impl Writer {
    fn capture(
        &self,
        digest: Option<[u8; 32]>,
        companion: &platform::Companion,
    ) -> io::Result<FileStamp> {
        let stamp = FileStamp::capture(&self.file, digest, companion)?;
        if stamp.length != self.length.load(Ordering::Relaxed) {
            return Err(io::Error::other("output length changed during writing"));
        }
        Ok(stamp)
    }
}

/// Non-owning inventory entry. Some filesystems assign an inode only on
/// first allocation, so the live handle, not its empty-file ID, is authoritative.
#[derive(Debug, Clone)]
pub(crate) struct ActiveFile(Weak<Writer>);
impl ActiveFile {
    pub(crate) fn verify(&self, path: &Path) -> io::Result<()> {
        let file = self.0.upgrade().ok_or_else(|| replaced(path))?;
        if file.file.metadata()?.len() != file.length.load(Ordering::Relaxed) {
            return Err(replaced(path));
        }
        super::verify_file(path, &file.file)
    }
    pub(crate) fn completed_by(&self, file: &SealedFile) -> bool {
        self.0.ptr_eq(&file.0.active.0)
    }
}

/// A unique output writer. No clone, raw descriptor, or writable file escapes.
#[derive(Debug)]
pub struct WritableFile {
    // Drop the reservation while the handle is still live on interruption.
    reservation: Reservation,
    writer: Arc<Writer>,
    position: u64,
    failed: bool,
}

impl WritableFile {
    /// Reserve one name in the original directory. Use for seekable media.
    pub fn create(parent: &OutputDirectory, name: &OsStr) -> io::Result<Self> {
        let lease = parent.vacant_lease(name)?;
        let file = lease.create(name)?;
        let companion = platform::Companion::capture(&lease, name)?;
        let writer = Arc::new(Writer {
            file,
            length: AtomicU64::new(0),
        });
        let reservation = Reservation {
            parent: parent.clone(),
            path: parent.path().join(name),
            active: ActiveFile(Arc::downgrade(&writer)),
            companion,
            hash: None,
            armed: true,
            finished: None,
            linked: None,
        };
        Ok(Self {
            writer,
            position: 0,
            reservation,
            failed: false,
        })
    }

    /// Reserve a sequential file whose receipt must include SHA-256.
    pub fn checked_content(parent: &OutputDirectory, name: &OsStr) -> io::Result<Self> {
        let mut output = Self::create(parent, name)?;
        output.reservation.hash = Some(Sha256::new());
        Ok(output)
    }

    /// Reserve a unique, content-checked sibling for a group or marker.
    pub fn temporary(parent: &OutputDirectory, prefix: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("{prefix}{}-{number}.tmp", std::process::id());
            match Self::checked_content(parent, OsStr::new(&name)) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(io::Error::other("could not reserve temporary output"))
    }

    /// The originally reserved name, for reporting.
    pub fn path(&self) -> &Path {
        &self.reservation.path
    }
    pub(crate) fn active(&self) -> ActiveFile {
        self.reservation.active.clone()
    }

    /// Request storage synchronization before completion.
    pub fn sync_all(&mut self) -> io::Result<()> {
        let result = self.writer.file.sync_all();
        self.failed |= result.is_err();
        result
    }

    /// Consume the only writer and bind the completed attributes and optional
    /// digest before a name can be published. A failed write poisons this file.
    pub fn finish(mut self) -> io::Result<SealedFile> {
        self.flush()?;
        if self.failed {
            return Err(io::Error::other("incomplete output write"));
        }
        let digest = self.reservation.hash.clone().map(|h| h.finalize().into());
        let stamp = self.writer.capture(digest, &self.reservation.companion)?;
        #[cfg(windows)]
        let stamp = {
            // Last-write time may only stabilize when the last writer closes.
            let reader = self
                .reservation
                .parent
                .lease()?
                .read(self.reservation.name())?;
            if FileKey::read(&reader)? != stamp.key {
                return Err(replaced(self.path()));
            }
            drop(self.writer);
            let closed = FileStamp::capture(&reader, digest, &self.reservation.companion)?;
            if closed.key != stamp.key || closed.length != stamp.length {
                return Err(replaced(&self.reservation.path));
            }
            closed
        };
        self.reservation.finished = Some(stamp);
        self.reservation.hash = None;
        let sealed = SealedFile(self.reservation);
        sealed.attributes()?;
        Ok(sealed)
    }
}

impl Write for WritableFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::other("incomplete output write"));
        }
        let result = (&self.writer.file).write(bytes);
        match &result {
            Ok(0) if !bytes.is_empty() => self.failed = true,
            Ok(n) => {
                if *n != 0 {
                    self.position += *n as u64;
                    self.writer
                        .length
                        .fetch_max(self.position, Ordering::Relaxed);
                }
                if let Some(hash) = &mut self.reservation.hash {
                    hash.update(&bytes[..*n])
                }
            }
            Err(_) => self.failed = true,
        }
        result
    }
    fn flush(&mut self) -> io::Result<()> {
        let result = (&self.writer.file).flush();
        self.failed |= result.is_err();
        result
    }
}

impl Seek for WritableFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let result = if self.reservation.hash.is_some() {
            Err(io::Error::other("digest writer requires sequential writes"))
        } else {
            (&self.writer.file).seek(pos).and_then(|position| {
                // An end-relative seek observes the actual file size. Do not
                // let a later trailer write adopt an external append or cut.
                if let SeekFrom::End(offset) = pos {
                    let length = self.writer.length.load(Ordering::Relaxed);
                    if length.checked_add_signed(offset) != Some(position) {
                        self.reservation.armed = false;
                        return Err(replaced(self.path()));
                    }
                }
                self.position = position;
                Ok(position)
            })
        };
        self.failed |= result.is_err();
        result
    }
}

/// A completed output. Dropping an unpublished guard removes only its unchanged entry.
#[derive(Debug)]
pub struct SealedFile(Reservation);

impl SealedFile {
    /// The completed temporary name.
    pub fn path(&self) -> &Path {
        &self.0.path
    }
    pub(crate) fn parent(&self) -> &OutputDirectory {
        &self.0.parent
    }
    pub(crate) fn stamp(&self) -> &FileStamp {
        self.0.finished.as_ref().expect("finished writer")
    }
    pub(crate) fn into_receipt(mut self) -> FileStamp {
        self.0.armed = false;
        self.0.finished.take().expect("finished writer")
    }
    fn attributes(&self) -> io::Result<()> {
        self.parent().checked()?;
        self.stamp().attributes(self.path())
    }
    /// Reject a changed entry, ancestor, or content digest.
    pub fn verify(&self) -> io::Result<()> {
        self.parent().checked()?;
        self.stamp().verify(self.path())
    }
    /// Independent read-only cursor, checked against the writer's receipt.
    pub fn reader(&self) -> io::Result<File> {
        self.stamp().open(self.parent(), self.0.name())
    }

    pub(super) fn try_link(&mut self, name: &OsStr) -> io::Result<bool> {
        let lease = self.parent().vacant_lease(name)?;
        // Acquiring the lease just verified the whole parent chain.
        self.stamp().verify(self.path())?;
        match lease.link(self.0.name(), name) {
            Ok(()) => {
                self.0.linked = Some(self.parent().path().join(name));
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
            // Only a link failure can select exclusive copy, never a failed
            // check of the source or selection.
            Err(_) => Ok(false),
        }
    }

    pub(super) fn move_to(self, name: &OsStr) -> io::Result<Self> {
        self.move_to_checked(name, || Ok(()))
    }

    pub(super) fn move_to_checked<E: From<io::Error>>(
        mut self,
        name: &OsStr,
        checkpoint: impl FnOnce() -> Result<(), E>,
    ) -> Result<Self, E> {
        let lease = self.parent().vacant_lease(name)?;
        let path = self.parent().path().join(name);
        // Acquiring the lease just verified the whole parent chain.
        self.stamp().verify(self.path())?;
        checkpoint()?;
        lease.rename(self.0.name(), name, false)?;
        self.0.path = path;
        self.verify()?;
        Ok(self)
    }

    /// Move into a vacant name, never replacing an existing output.
    pub fn publish_noclobber(self, name: &OsStr) -> io::Result<()> {
        self.move_to(name)?.into_receipt();
        Ok(())
    }
}

/// Unique authority for one replacement of a marker published by this group.
/// No path, arbitrary file handle or deserialized receipt can create this token.
pub struct PublishedMarker {
    directory: OutputDirectory,
    name: String,
    original: File,
    stamp: FileStamp,
}

impl PublishedMarker {
    pub(super) fn prepare(file: &SealedFile, name: &str) -> io::Result<Self> {
        platform::validate(OsStr::new(name))?;
        Ok(Self {
            directory: file.parent().clone(),
            name: name.to_owned(),
            original: file.reader()?,
            stamp: file.stamp().clone(),
        })
    }

    /// Prepare a private sibling with the original marker permissions.
    pub fn replacement(&self) -> io::Result<WritableFile> {
        let file = WritableFile::temporary(&self.directory, ".insv-marker-")?;
        file.writer
            .file
            .set_permissions(self.original.metadata()?.permissions())?;
        Ok(file)
    }

    /// Consume the authority after all dependency checks. Rename is the
    /// last fallible operation. Name checks and rename are separate syscalls.
    pub fn replace(self, mut replacement: SealedFile) -> io::Result<()> {
        let lease = self.directory.lease()?;
        let path = self.directory.path().join(&self.name);
        if !self.directory.same_selection(replacement.parent())
            || replacement.stamp().digest.is_none()
            || path == replacement.path()
        {
            return Err(replaced(&path));
        }
        replacement.verify()?;
        self.stamp.verify(&path)?;
        lease.rename(replacement.0.name(), OsStr::new(&self.name), true)?;
        replacement.0.armed = false;
        Ok(())
    }
}

/// Borrowed sequential access for a rollback callback. The reservation itself
/// cannot be swapped out or cloned through this view.
pub struct OutputWriter<'a>(pub(super) &'a mut WritableFile);
impl Write for OutputWriter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl OutputWriter<'_> {
    /// SHA-256 of the sequential bytes accepted so far, for sidecar references.
    pub fn sha256(&self) -> [u8; 32] {
        self.0
            .reservation
            .hash
            .clone()
            .expect("content-checked writer")
            .finalize()
            .into()
    }
}

impl OutputDirectory {
    /// Create private seekable scratch space in the selected directory.
    /// There is no name to publish or to remove later by path.
    pub fn scratch(&self) -> io::Result<File> {
        self.lease()?.scratch()
    }
}
