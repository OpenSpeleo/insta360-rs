//! Per-input artifacts are numerous. Keep directory handles and compact file
//! identities, and release the inventory after bundling each sequence input.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

use crate::error::io_error;
use crate::{Error, Result};

pub(super) struct InputArtifacts {
    pub(super) root: PathBuf,
    directories: BTreeMap<PathBuf, same_file::Handle>,
    files: BTreeMap<PathBuf, crate::stream::FileKey>,
}

impl InputArtifacts {
    pub(super) fn new(root: &Path) -> Result<Self> {
        let handle = same_file::Handle::from_path(root).map_err(|e| io_error(root, e))?;
        Ok(Self {
            root: root.to_owned(),
            directories: BTreeMap::from([(root.to_owned(), handle)]),
            files: BTreeMap::new(),
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(root: &Path) -> Self {
        fs::create_dir_all(root).unwrap();
        Self::new(root).unwrap()
    }

    // Never adopt a directory encountered under an input. A previously used
    // parent must still be ours, and every new parent must be a vacant name.
    pub(super) fn create(&mut self, relative: &Path) -> Result<File> {
        let mut path = self.root.clone();
        crate::staging::verify(&path, &self.directories[&path])?;
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(unexpected(relative));
            };
            path.push(name);
            if components.peek().is_none() {
                let file = File::create_new(&path).map_err(|e| io_error(&path, e))?;
                self.files
                    .insert(path.clone(), crate::stream::FileKey::read(&file, &path)?);
                return Ok(file);
            }
            if let Some(original) = self.directories.get(&path) {
                crate::staging::verify(&path, original)?;
            } else {
                fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
                let handle = same_file::Handle::from_path(&path).map_err(|e| io_error(&path, e))?;
                self.directories.insert(path.clone(), handle);
            }
        }
        Err(unexpected(relative))
    }

    pub(super) fn open(&self, path: &Path) -> Result<File> {
        let original = self.files.get(path).ok_or_else(|| unexpected(path))?;
        let metadata = path.symlink_metadata().map_err(|e| io_error(path, e))?;
        if !metadata.is_file() {
            return Err(unexpected(path));
        }
        let file = File::open(path).map_err(|e| io_error(path, e))?;
        if crate::stream::FileKey::read(&file, path)? != *original {
            return Err(unexpected(path));
        }
        Ok(file)
    }

    pub(super) fn discard(&mut self, relative: &Path) -> Result<()> {
        let path = self.root.join(relative);
        drop(self.open(&path)?);
        fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
        self.files.remove(&path);
        Ok(())
    }

    pub(super) fn verify(&self) -> Result<()> {
        for (directory, original) in &self.directories {
            crate::staging::verify(directory, original)?;
            for entry in fs::read_dir(directory).map_err(|e| io_error(directory, e))? {
                let path = entry.map_err(|e| io_error(directory, e))?.path();
                if !self.directories.contains_key(&path) && !self.files.contains_key(&path) {
                    return Err(unexpected(&path));
                }
            }
        }
        for path in self.files.keys() {
            drop(self.open(path)?);
        }
        Ok(())
    }
}

fn unexpected(path: &Path) -> Error {
    Error::Media(format!(
        "unexpected or replaced extraction artifact: {}",
        path.display()
    ))
}
