//! The only mutating primitives for named outputs. Every operation takes an
//! acquired parent and a single component. Verification and mutation are not
//! one indivisible operation against concurrent changes to the final entry.
use super::{replaced, FileKey};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io;
use std::path::{Component, Path};

#[cfg(unix)]
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(super) use macos::Companion;

#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Companion {}

#[cfg(not(target_os = "macos"))]
impl Companion {
    pub(super) fn capture(_: &Lease, _: &OsStr) -> io::Result<Self> {
        Ok(Self::default())
    }
}

#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
pub(super) mod windows_tree;
#[cfg(windows)]
pub(super) use windows::*;

pub(super) fn validate(name: &OsStr) -> io::Result<()> {
    if !matches!(Path::new(name).components().next(), Some(Component::Normal(part)) if part == name)
        || name.as_encoded_bytes().contains(&0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one file name",
        ));
    }
    #[cfg(windows)]
    windows::validate_windows(name)?;
    Ok(())
}

/// Compare generated paths in the units used by native lookup.
pub(crate) fn path_len(path: &Path) -> usize {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().count()
    }
    #[cfg(unix)]
    path.as_os_str().len()
}

/// A descriptor-relative operation can succeed even when the resulting name
/// cannot be used by a receipt or a caller. Ask the OS to resolve the complete
/// spelling, including any link expansion. Creation must still be exclusive.
pub(super) fn check_vacant_path(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
    }
}

pub(crate) fn check_vacant(parent: &Path, resolved: &Path, relative: &Path) -> io::Result<()> {
    check_vacant_path(&parent.join(relative))?;
    if parent.as_os_str() != resolved.as_os_str() {
        check_vacant_path(&resolved.join(relative))?;
    }
    Ok(())
}

pub(super) fn ordinary(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 == 0
    }
    #[cfg(unix)]
    {
        !m.is_symlink()
    }
}

#[cfg(unix)]
pub(super) fn key(_file: &File, m: &Metadata) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok((m.dev(), m.ino()))
}

#[cfg(unix)]
pub(super) fn entry(path: &Path) -> io::Result<FileKey> {
    entry_from_metadata(path, &path.symlink_metadata()?)
}

pub(super) fn entry_from_metadata(path: &Path, metadata: &Metadata) -> io::Result<FileKey> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        Ok(FileKey {
            id: (metadata.dev(), metadata.ino()),
            created: metadata.created().ok(),
        })
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        entry(path)
    }
}

#[cfg(unix)]
fn read_at(parent: impl rustix::fd::AsFd, path: &Path) -> io::Result<File> {
    Ok(fs::openat(
        parent,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?
    .into())
}

#[cfg(unix)]
pub(super) fn open_readonly(path: &Path) -> io::Result<File> {
    read_at(fs::CWD, path)
}

#[cfg(unix)]
pub(super) struct Lease(File);

#[cfg(unix)]
impl Lease {
    pub(super) fn acquire(path: &Path, key: &FileKey) -> io::Result<Self> {
        let file = File::from(fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?);
        if FileKey::read(&file)? != *key {
            return Err(replaced(path));
        }
        Ok(Self(file))
    }

    pub(super) fn create(&self, name: &OsStr) -> io::Result<File> {
        validate(name)?;
        #[cfg(target_os = "macos")]
        self.vacant_companion(name)?;
        Ok(fs::openat(
            &self.0,
            name,
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_raw_mode(0o666),
        )?
        .into())
    }

    pub(super) fn scratch(&self) -> io::Result<File> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let file_name = format!(
                ".insv-scratch-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let name = OsStr::new(&file_name);
            #[cfg(target_os = "macos")]
            match self.vacant_companion(name) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            }
            match fs::openat(
                &self.0,
                name,
                OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::from_raw_mode(0o600),
            ) {
                Ok(fd) => {
                    let file = File::from(fd);
                    let companion = Companion::capture(self, name)?;
                    let original = fs::fstat(&file)?;
                    let entry = fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
                    if (original.st_dev, original.st_ino) != (entry.st_dev, entry.st_ino) {
                        return Err(replaced(Path::new(name)));
                    }
                    self.remove(name, false, &companion)?;
                    return Ok(file);
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::other("could not reserve scratch file"))
    }

    pub(super) fn read(&self, name: &OsStr) -> io::Result<File> {
        validate(name)?;
        let file = read_at(&self.0, Path::new(name))?;
        if !file.metadata()?.is_file() {
            return Err(replaced(Path::new(name)));
        }
        Ok(file)
    }

    pub(super) fn mkdir(&self, name: &OsStr) -> io::Result<()> {
        validate(name)?;
        #[cfg(target_os = "macos")]
        self.vacant_companion(name)?;
        Ok(fs::mkdirat(&self.0, name, Mode::from_raw_mode(0o777))?)
    }

    pub(super) fn remove(&self, name: &OsStr, dir: bool, companion: &Companion) -> io::Result<()> {
        validate(name)?;
        #[cfg(target_os = "macos")]
        companion.verify(self, name)?;
        #[cfg(not(target_os = "macos"))]
        let _ = companion;
        Ok(fs::unlinkat(
            &self.0,
            name,
            if dir {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )?)
    }

    pub(super) fn link(&self, source: &OsStr, dest: &OsStr) -> io::Result<()> {
        validate(source)?;
        validate(dest)?;
        #[cfg(target_os = "macos")]
        {
            self.vacant_companion(dest)?;
            // A linked destination inherits the source receipt. Fall back
            // to a checked copy if they cannot share an absence receipt.
            if self.vacant_companion(source).is_err() {
                return Err(io::ErrorKind::Unsupported.into());
            }
        }
        Ok(fs::linkat(
            &self.0,
            source,
            &self.0,
            dest,
            AtFlags::empty(),
        )?)
    }

    pub(super) fn rename(&self, source: &OsStr, dest: &OsStr, replace: bool) -> io::Result<()> {
        validate(source)?;
        validate(dest)?;
        #[cfg(target_os = "macos")]
        {
            self.require_publication()?;
            self.vacant_companion(source)?;
            self.vacant_companion(dest)?;
        }
        if replace {
            fs::renameat(&self.0, source, &self.0, dest)?;
        } else {
            let result = fs::renameat_with(&self.0, source, &self.0, dest, RenameFlags::NOREPLACE);
            #[cfg(target_os = "macos")]
            let result = result.map_err(macos::publication_error);
            result?;
        }
        Ok(())
    }

    pub(super) fn tree(
        &self,
        source: &OsStr,
        dest: &OsStr,
        existing: Option<&super::OutputDirectory>,
    ) -> io::Result<()> {
        self.rename(source, dest, existing.is_some())
    }
}
