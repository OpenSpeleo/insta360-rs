//! Darwin may create, overwrite or remove a ._ sibling as part of an ordinary
//! mutation. Check the sibling via the same parent descriptor. The preflight,
//! mutation and immediate capture are still distinct operations.
use super::{fs, replaced, AtFlags, FileKey, Lease};
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::staging) struct Companion(Option<Arc<Receipt>>);

#[derive(Debug, PartialEq, Eq)]
struct Receipt {
    key: FileKey,
    length: u64,
    modified: SystemTime,
    digest: [u8; 32],
}

fn sibling(name: &OsStr) -> OsString {
    let mut sibling = OsString::from("._");
    sibling.push(name);
    sibling
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "This volume cannot safely publish the output. Choose an APFS folder on your Mac.",
    )
}

impl Lease {
    pub(in crate::staging) fn require_publication(&self) -> io::Result<()> {
        // macOS exFAT lacks RENAME_EXCL and can materialize extra entries
        // inside a closed extraction tree. Ordinary image copies still work.
        let volume = fs::fstatfs(&self.0)?;
        let name = volume.f_fstypename.map(|c| c as u8);
        if name.starts_with(b"exfat\0") {
            return Err(unsupported());
        }
        Ok(())
    }

    pub(super) fn vacant_companion(&self, name: &OsStr) -> io::Result<()> {
        let sibling = sibling(name);
        match fs::statat(&self.0, &sibling, AtFlags::SYMLINK_NOFOLLOW) {
            // The generated companion can exceed NAME_MAX even when the
            // actual leaf is legal. This lookup is a single component.
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NAMETOOLONG) => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "Refusing to overwrite macOS companion {}",
                    sibling.to_string_lossy()
                ),
            )),
        }
    }
}

impl Companion {
    pub(in crate::staging) fn capture(parent: &Lease, name: &OsStr) -> io::Result<Self> {
        // Never hash an arbitrary resource fork or keep a descriptor per image.
        const LIMIT: u64 = 64 * 1024;
        let name = sibling(name);
        let file = match parent.read(&name) {
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error()) =>
            {
                return Ok(Self::default());
            }
            result => result?,
        };
        let metadata = file.metadata()?;
        let length = metadata.len();
        if length > LIMIT {
            return Err(unsupported());
        }
        let mut bytes = vec![0; length as usize];
        (&file).read_exact(&mut bytes)?;
        let modified = metadata.modified()?;
        let key = FileKey::with_metadata(&file, &metadata)?;
        let end = file.metadata()?;
        let entry = fs::statat(&parent.0, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        if end.len() != length
            || end.modified()? != modified
            || (entry.st_dev as u64, entry.st_ino) != key.id
        {
            return Err(replaced(Path::new(&name)));
        }
        Ok(Self(Some(Arc::new(Receipt {
            key,
            length,
            modified,
            digest: Sha256::digest(bytes).into(),
        }))))
    }

    pub(super) fn verify(&self, parent: &Lease, name: &OsStr) -> io::Result<()> {
        if self.0.is_none() {
            return parent.vacant_companion(name);
        }
        if *self != Self::capture(parent, name)? {
            return Err(replaced(Path::new(&sibling(name))));
        }
        Ok(())
    }
}

pub(super) fn publication_error(error: rustix::io::Errno) -> io::Error {
    if error == rustix::io::Errno::NOTSUP {
        return unsupported();
    }
    error.into()
}
