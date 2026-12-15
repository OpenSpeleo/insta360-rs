//! Ownership and publication for INSV exports. Only a finished writer yields
//! a publishable file. Receipts alone never confer deletion authority.
//!
//! ```compile_fail,E0599
//! use insta360_rs::staging::WritableFile;
//! fn unfinished(file: WritableFile) { file.publish_noclobber("movie.mp4".as_ref()); }
//! ```
//! ```compile_fail,E0599
//! use insta360_rs::staging::SealedFile;
//! use std::io::Write;
//! fn edited(mut file: SealedFile) { file.write_all(b"changed"); }
//! ```
//! ```compile_fail,E0599
//! use insta360_rs::staging::WritableFile;
//! fn escaped(file: &WritableFile) { file.try_clone(); }
//! ```
//! ```compile_fail,E0382
//! use insta360_rs::staging::VerifiedOutputs;
//! fn duplicate(outputs: VerifiedOutputs) { outputs.commit(); outputs.commit(); }
//! ```
//! ```compile_fail,E0308
//! use insta360_rs::staging::WritableFile;
//! fn bypass(path: &std::path::Path) { WritableFile::create(path, "part".as_ref()); }
//! ```
//! ```compile_fail,E0308
//! use insta360_rs::staging::{PublishedMarker,SealedFile};
//! fn overwrite(file: std::fs::File, replacement: SealedFile) {
//!     PublishedMarker::replace(file,replacement);
//! }
//! ```
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

mod directory;
mod file;
mod platform;
mod rollback;
pub use directory::{DirectoryPlan, OutputDirectory};
pub(crate) use file::ActiveFile;
pub use file::{OutputWriter, PublishedMarker, SealedFile, WritableFile};
#[cfg(any(windows, test))]
pub(crate) use platform::windows_tree::Tree;
pub(crate) use platform::{check_vacant, path_len};
pub use rollback::{RetainedOutputs, Rollback, VerifiedOutputs};

fn replaced(path: &Path) -> io::Error {
    io::Error::other(format!("staging path was replaced: {}", path.display()))
}

/// Verify a regular entry against a live file, rejecting links and special files.
pub fn verify_file(path: &Path, file: &File) -> io::Result<()> {
    FileKey::read(file)?.verify(path)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileKey {
    #[cfg(windows)]
    id: (u64, [u8; 16]),
    #[cfg(unix)]
    id: (u64, u64),
    #[cfg(unix)]
    created: Option<SystemTime>,
}

impl FileKey {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        Self::with_metadata(file, &file.metadata()?)
    }
    pub(crate) fn with_metadata(file: &File, metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            id: platform::key(file, metadata)?,
            #[cfg(unix)]
            created: metadata.created().ok(),
        })
    }
    pub(crate) fn verify(&self, path: &Path) -> io::Result<()> {
        let m = path.symlink_metadata()?;
        if !m.is_file()
            || !platform::ordinary(&m)
            || platform::entry_from_metadata(path, &m)? != *self
        {
            return Err(replaced(path));
        }
        Ok(())
    }
}

/// A compact, non-deleting receipt for private, same-job journals.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileStamp {
    key: FileKey,
    modified: SystemTime,
    pub(crate) length: u64,
    digest: Option<[u8; 32]>,
    // A deserialized journal entry never grants cleanup authority.
    #[serde(skip)]
    companion: platform::Companion,
}

impl FileStamp {
    /// Bind an existing media input to one read-only cursor. Only an active
    /// output reservation can ever use a receipt for cleanup.
    pub(crate) fn read_existing(
        parent: &OutputDirectory,
        name: &OsStr,
    ) -> io::Result<(File, Self)> {
        let file = parent.lease()?.read(name)?;
        let stamp = Self::capture(&file, None, &platform::Companion::default())?;
        stamp.attributes(&parent.path().join(name))?;
        Ok((file, stamp))
    }

    fn capture(
        file: &File,
        digest: Option<[u8; 32]>,
        companion: &platform::Companion,
    ) -> io::Result<Self> {
        let m = file.metadata()?;
        if !m.is_file() || !platform::ordinary(&m) {
            return Err(io::Error::other("expected regular file"));
        }
        Ok(Self {
            key: FileKey::with_metadata(file, &m)?,
            modified: m.modified()?,
            length: m.len(),
            digest,
            companion: companion.clone(),
        })
    }

    /// SHA-256 of the bytes supplied to a content-checked writer.
    pub fn sha256(&self) -> Option<[u8; 32]> {
        self.digest
    }

    fn attributes(&self, path: &Path) -> io::Result<()> {
        let m = path.symlink_metadata()?;
        if !m.is_file()
            || !platform::ordinary(&m)
            || m.len() != self.length
            || m.modified()? != self.modified
            || platform::entry_from_metadata(path, &m)? != self.key
        {
            return Err(replaced(path));
        }
        Ok(())
    }

    fn check_bytes(&self, path: &Path, file: &File) -> io::Result<()> {
        if let Some(expected) = self.digest {
            let mut hash = Sha256::new();
            let mut reader = file.take(self.length);
            let mut buffer = [0; 65536];
            loop {
                let size = reader.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                hash.update(&buffer[..size]);
            }
            if <[u8; 32]>::from(hash.finalize()) != expected
                || Self::capture(file, self.digest, &self.companion)? != *self
            {
                return Err(replaced(path));
            }
            self.attributes(path)?;
        }
        Ok(())
    }

    /// Verify the regular entry, including its content when a digest was promised.
    pub fn verify(&self, path: &Path) -> io::Result<()> {
        self.attributes(path)?;
        if self.digest.is_some() {
            let file = platform::open_readonly(path)?;
            if Self::capture(&file, self.digest, &self.companion)? != *self {
                return Err(replaced(path));
            }
            self.check_bytes(path, &file)?;
        }
        Ok(())
    }

    pub(crate) fn open(&self, parent: &OutputDirectory, name: &OsStr) -> io::Result<File> {
        let file = parent.lease()?.read(name)?;
        let path = parent.path().join(name);
        if Self::capture(&file, self.digest, &self.companion)? != *self {
            return Err(replaced(&path));
        }
        self.attributes(&path)?;
        self.check_bytes(&path, &file)?;
        if self.digest.is_some() {
            use std::io::Seek;
            (&file).rewind()?;
        }
        Ok(file)
    }

    pub(crate) fn remove(&self, parent: &OutputDirectory, name: &OsStr) -> io::Result<()> {
        let lease = parent.lease()?;
        platform::validate(name)?;
        self.verify(&parent.path().join(name))?;
        lease.remove(name, false, &self.companion)
    }
}

#[cfg(test)]
pub(crate) mod tests;

/// ```compile_fail,E0308
/// use insta360_rs::staging::OutputWriter;
/// fn substitute(writer: &mut OutputWriter<'_>, other: std::fs::File) {
///     *writer = other;
/// }
/// ```
#[cfg(doctest)]
struct WriterSubstitution;
