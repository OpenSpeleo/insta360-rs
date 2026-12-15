//! Preserve directory selection across preflight, asynchronous work and retries.
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::io_error;
use crate::staging::{DirectoryPlan, FileStamp, OutputDirectory, SealedFile};
use crate::{Error, Result};

/// A movie destination bound to the original folder before work begins.
/// Missing folders are created only after media preparation succeeds.
pub struct VideoDestination {
    path: PathBuf,
    directory: DirectoryPlan,
}

// file_name strips trailing separators and "." components. Reject them
// instead of silently selecting a movie under a different spelling.
fn movie_name(path: &Path) -> Option<&OsStr> {
    path.file_name().filter(|name| {
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    })
}

impl VideoDestination {
    /// Capture the selected parent without reserving or creating the movie.
    pub fn new(path: &Path) -> Result<Self> {
        if movie_name(path).is_none() {
            return Err(Error::InvalidMedia("movie output must name a file".into()));
        }
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        Ok(Self {
            path: path.to_owned(),
            directory: DirectoryPlan::new(parent).map_err(|error| io_error(parent, error))?,
        })
    }

    /// Original movie path for reporting.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn name(&self) -> &OsStr {
        self.path.file_name().expect("validated movie name")
    }

    /// Share the movie parent selection with a later sibling export.
    pub fn directory(&self) -> &DirectoryPlan {
        &self.directory
    }
}

/// A completed movie with a read-only cursor. The SDK binds the receipt before
/// publishing a new movie or on first opening an existing movie for sampling.
/// Verify before and after using the movie in another job.
pub struct PublishedVideo {
    file: File,
    path: PathBuf,
    parent: OutputDirectory,
    stamp: FileStamp,
}

impl PublishedVideo {
    /// Select an existing regular movie once for standalone sampling. This
    /// read-only selection confers no right to replace or delete the file.
    pub fn open_existing(path: &Path) -> io::Result<Self> {
        let name = movie_name(path).ok_or(io::ErrorKind::InvalidInput)?;
        let parent =
            OutputDirectory::open_selected(path.parent().unwrap_or_else(|| Path::new(".")))?;
        let (file, stamp) = FileStamp::read_existing(&parent, name)?;
        Ok(Self {
            file,
            stamp,
            parent,
            path: path.to_owned(),
        })
    }

    pub(super) fn publish(staged: SealedFile, name: &OsStr) -> Result<Self> {
        let parent = staged.parent().clone();
        let path = parent.path().join(name);
        let file = staged.reader().map_err(|e| publication_error(&path, e))?;
        let stamp = staged.stamp().clone();
        staged
            .publish_noclobber(name)
            .map_err(|e| publication_error(&path, e))?;
        Ok(Self {
            stamp,
            file,
            path,
            parent,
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

pub(super) fn publication_error(output: &Path, error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::AlreadyExists => Error::InvalidMedia(format!(
            "refusing to overwrite existing output {}",
            output.display()
        )),
        std::io::ErrorKind::Other => Error::Media(error.to_string()),
        _ => crate::error::io_error(output, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_movie_requires_a_file_name_without_a_trailing_directory_component() {
        for name in ["", ".", "..", "movie.mp4/", "movie.mp4/."] {
            assert!(VideoDestination::new(Path::new(name)).is_err());
        }
    }

    #[test]
    fn deferred_creation_rejects_an_inserted_directory() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        let leaf = child.join("leaf");
        let directory = DirectoryPlan::new(&leaf).unwrap();
        assert!(!child.exists());
        fs::create_dir(&child).unwrap();
        assert!(directory.prepare().is_err());
        assert!(!leaf.exists());
    }

    #[test]
    fn deferred_creation_preserves_the_selected_parent_across_retries() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested/folder");
        let directory = DirectoryPlan::new(&path).unwrap();
        assert_eq!(directory.prepare().unwrap().path(), path);
        directory.prepare().unwrap();
        fs::rename(&path, root.path().join("moved")).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(directory.prepare().is_err());
    }
}
