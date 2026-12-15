//! Hold the resolved path's ancestors without FILE_SHARE_DELETE during a
//! mutation. Regular output handles allow rename so the muxer's reader survives.
use super::{io, ordinary, replaced, validate, File, FileKey, Metadata, OsStr, Path};
use std::fs;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use windows_sys::Win32::Storage::FileSystem::{
    FileIdInfo, GetFileInformationByHandleEx, GetVolumeInformationByHandleW, MoveFileW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

pub(in crate::staging) fn validate_windows(name: &OsStr) -> io::Result<()> {
    let text = name.to_string_lossy();
    if text.contains(':') || text.ends_with([' ', '.']) {
        return Err(replaced(Path::new(name)));
    }
    Ok(())
}

// ReFS requires all 128 bits. A volume without usable FileIdInfo must
// fail before creating an output. Creation time can be inherited on rename.
pub(in crate::staging) fn key(file: &File, _: &Metadata) -> io::Result<(u64, [u8; 16])> {
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: borrowed live handle and correctly sized writable output buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful query initialized FILE_ID_INFO.
    let info = unsafe { info.assume_init() };
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn options() -> fs::OpenOptions {
    let mut options = File::options();
    options
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

pub(in crate::staging) fn entry(path: &Path) -> io::Result<FileKey> {
    FileKey::read(&options().open(path)?)
}

pub(in crate::staging) fn open_readonly(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(in crate::staging) struct Lease {
    root: PathBuf,
    _guards: Vec<File>,
}

pub(super) fn move_new(source: &Path, dest: &Path) -> io::Result<()> {
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let source = wide(source);
    let dest = wide(dest);
    // SAFETY: validated single components under canonical directories form
    // two NUL-terminated buffers alive for this synchronous no-replace move.
    if unsafe { MoveFileW(source.as_ptr(), dest.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Lease {
    pub(in crate::staging) fn acquire(path: &Path, key: &FileKey) -> io::Result<Self> {
        let mut guards = Vec::new();
        for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let file = options()
                .access_mode(windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(p)?;
            let m = file.metadata()?;
            if !ordinary(&m) || !m.is_dir() || (p == path && FileKey::read(&file)? != *key) {
                return Err(replaced(p));
            }
            guards.push(file);
        }
        Ok(Self {
            root: path.to_owned(),
            _guards: guards,
        })
    }
    /// Moving across parents can change an allocation-based ID on FAT.
    /// Refuse before moving the first child when recovery cannot prove ownership.
    pub(in crate::staging) fn require_stable_moves(&self) -> io::Result<()> {
        let file = self._guards.last().ok_or_else(|| replaced(&self.root))?;
        let mut name = [0u16; 64];
        // SAFETY: the live directory handle and filesystem name buffer are
        // valid throughout the call. Unrequested optional outputs are null.
        if unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let volume = String::from_utf16_lossy(&name[..end]);
        if !volume.eq_ignore_ascii_case("ntfs") && !volume.eq_ignore_ascii_case("refs") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Choose a new extraction folder or an empty folder on NTFS or ReFS",
            ));
        }
        Ok(())
    }

    fn child(&self, name: &OsStr) -> io::Result<PathBuf> {
        validate(name)?;
        Ok(self.root.join(name))
    }
    pub(in crate::staging) fn create(&self, name: &OsStr) -> io::Result<File> {
        File::create_new(self.child(name)?)
    }
    pub(in crate::staging) fn read(&self, name: &OsStr) -> io::Result<File> {
        let path = self.child(name)?;
        let file = open_readonly(&path)?;
        let m = file.metadata()?;
        if !m.is_file() || !ordinary(&m) {
            return Err(replaced(&path));
        }
        Ok(file)
    }
    pub(in crate::staging) fn mkdir(&self, name: &OsStr) -> io::Result<()> {
        fs::create_dir(self.child(name)?)
    }
    pub(in crate::staging) fn remove(
        &self,
        name: &OsStr,
        dir: bool,
        _: &super::Companion,
    ) -> io::Result<()> {
        if dir {
            fs::remove_dir(self.child(name)?)
        } else {
            fs::remove_file(self.child(name)?)
        }
    }
    pub(in crate::staging) fn link(&self, source: &OsStr, dest: &OsStr) -> io::Result<()> {
        fs::hard_link(self.child(source)?, self.child(dest)?)
    }
    pub(in crate::staging) fn rename(
        &self,
        source: &OsStr,
        dest: &OsStr,
        replace: bool,
    ) -> io::Result<()> {
        let from = self.child(source)?;
        let to = self.child(dest)?;
        if replace {
            fs::rename(from, to)
        } else {
            move_new(&from, &to)
        }
    }
    pub(in crate::staging) fn tree(
        &self,
        source: &OsStr,
        dest: &OsStr,
        existing: Option<&crate::staging::OutputDirectory>,
    ) -> io::Result<()> {
        if existing.is_some() {
            return Err(replaced(&self.child(dest)?));
        }
        self.rename(source, dest, false)
    }
}

impl Lease {
    pub(in crate::staging) fn scratch(&self) -> io::Result<File> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let name = format!(
                ".insv-scratch-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            match File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(self.root.join(name))
            {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(io::Error::other("could not reserve scratch file"))
    }
}
