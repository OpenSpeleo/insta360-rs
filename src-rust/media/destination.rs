//! Preserve directory selection across preflight, asynchronous work and retries.
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::io_error;
use crate::staging::{FileStamp, OutputDirectory, StagedFile};
use crate::Result;

/// A movie destination bound to the original folder before work begins.
/// Missing folders are created only after media preparation succeeds.
pub struct VideoDestination {
    pub(super) path: PathBuf,
    pub(super) directory: ExportDirectory,
}

impl VideoDestination {
    /// Capture the selected parent without reserving or creating the movie.
    pub fn new(path: &Path) -> Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            directory: ExportDirectory::new(path.parent().unwrap_or_else(|| Path::new(".")))?,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

// Keep the nearest existing ancestor open. Each missing child must still be
// vacant when created. Never follow a link installed in the intervening time.
pub(super) struct ExportDirectory {
    opened: OutputDirectory,
    missing: Vec<PathBuf>,
}

impl ExportDirectory {
    pub(super) fn new(mut path: &Path) -> Result<Self> {
        let mut missing = Vec::new();
        loop {
            match OutputDirectory::open_selected(path) {
                Ok(opened) => return Ok(Self { opened, missing }),
                Err(e) if e.kind() == io::ErrorKind::NotFound && path.file_name().is_some() => {
                    missing.push(path.to_owned());
                    path = path.parent().expect("a named child has a parent");
                }
                Err(e) => return Err(io_error(path, e)),
            }
        }
    }

    pub(super) fn prepare(&mut self) -> Result<&OutputDirectory> {
        self.opened
            .checked()
            .map_err(|e| io_error(self.opened.path(), e))?;
        while let Some(path) = self.missing.last() {
            self.opened = fs::create_dir(path)
                .and_then(|()| OutputDirectory::open(path))
                .map_err(|e| io_error(path, e))?;
            self.missing.pop();
        }
        Ok(&self.opened)
    }
}

/// A completed movie with an independent read-only cursor and a receipt taken
/// before publication. Verify before and after using the movie in another job.
pub struct PublishedVideo {
    file: File,
    path: PathBuf,
    parent: OutputDirectory,
    stamp: FileStamp,
}

impl PublishedVideo {
    pub(super) fn capture(staged: &StagedFile, output: &Path) -> io::Result<Self> {
        let file = staged.reader()?;
        Ok(Self {
            stamp: FileStamp::capture(&file)?,
            file,
            path: output.to_owned(),
            parent: staged.parent().clone(),
        })
    }

    /// Read from the original file without reopening a potentially different path.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Reject a changed parent, file identity, length or modification time.
    pub fn verify(&self) -> io::Result<()> {
        self.parent.checked()?;
        self.stamp.verify(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_creation_rejects_an_inserted_directory() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        let leaf = child.join("leaf");
        let mut directory = ExportDirectory::new(&leaf).unwrap();
        assert!(!child.exists());
        fs::create_dir(&child).unwrap();
        assert!(directory.prepare().is_err());
        assert!(!leaf.exists());
    }

    #[test]
    fn deferred_creation_preserves_the_selected_parent_across_retries() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested/folder");
        let mut directory = ExportDirectory::new(&path).unwrap();
        assert_eq!(directory.prepare().unwrap().path(), path);
        directory.prepare().unwrap();
        fs::rename(&path, root.path().join("moved")).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(directory.prepare().is_err());
    }
}
