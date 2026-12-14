//! Private extraction trees have exclusive membership. Both the shared output
//! and each per-input tree use the same creation, consumption and removal rules.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

use crate::error::io_error;
use crate::staging::{verify_file, FileKey, FileStamp, OutputDirectory};
use crate::{Error, Result};

/// Pin the bounded number of shared writers. The per-input box and telemetry
/// counts can be very large and require compact identities instead.
enum Identity {
    Open(File),
    Compact(FileKey),
    Finished(FileStamp),
}

impl Identity {
    fn check(&self, path: &Path) -> Result<()> {
        match self {
            Self::Open(file) => verify_file(path, file).map_err(|e| io_error(path, e)),
            Self::Compact(_) => self.open(path).map(drop),
            Self::Finished(stamp) => stamp.verify(path).map_err(|e| io_error(path, e)),
        }
    }

    fn open(&self, path: &Path) -> Result<File> {
        if !path
            .symlink_metadata()
            .map_err(|e| io_error(path, e))?
            .is_file()
        {
            return Err(unexpected(path));
        }
        let file = File::open(path).map_err(|e| io_error(path, e))?;
        let matches = match self {
            Self::Open(original) => {
                FileKey::read(original).map_err(|e| io_error(path, e))?
                    == FileKey::read(&file).map_err(|e| io_error(path, e))?
            }
            Self::Compact(original) => {
                *original == FileKey::read(&file).map_err(|e| io_error(path, e))?
            }
            Self::Finished(stamp) => {
                *stamp == FileStamp::capture(&file).map_err(|e| io_error(path, e))?
            }
        };
        if !matches {
            return Err(unexpected(path));
        }
        Ok(file)
    }
}

pub(super) struct Artifacts {
    pub(super) root: PathBuf,
    ancestors: Vec<OutputDirectory>,
    directories: BTreeMap<PathBuf, OutputDirectory>,
    files: BTreeMap<PathBuf, Identity>,
    pin_files: bool,
}

impl Artifacts {
    fn new(root: OutputDirectory, ancestors: Vec<OutputDirectory>, pin_files: bool) -> Self {
        let path = root.path().to_owned();
        Self {
            root: path.clone(),
            ancestors,
            directories: BTreeMap::from([(path, root)]),
            files: BTreeMap::new(),
            pin_files,
        }
    }

    pub(super) fn shared(path: &Path, parent: OutputDirectory) -> Result<Self> {
        Ok(Self::new(
            OutputDirectory::open(path).map_err(|e| io_error(path, e))?,
            vec![parent],
            true,
        ))
    }

    pub(super) fn create_input(&self, name: &Path) -> Result<Self> {
        let mut components = name.components();
        let (Some(Component::Normal(part)), None) = (components.next(), components.next()) else {
            return Err(unexpected(name));
        };
        self.check_directory(&self.root)?;
        let path = self.root.join(part);
        fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
        let mut ancestors = self.ancestors.clone();
        ancestors.push(self.directories[&self.root].clone());
        Ok(Self::new(
            OutputDirectory::open(&path).map_err(|e| io_error(&path, e))?,
            ancestors,
            false,
        ))
    }

    #[cfg(test)]
    pub(super) fn fixture(path: &Path) -> Self {
        fs::create_dir_all(path).unwrap();
        Self::new(OutputDirectory::open(path).unwrap(), Vec::new(), false)
    }

    fn check_directory(&self, path: &Path) -> Result<()> {
        if path == self.root {
            for ancestor in &self.ancestors {
                ancestor
                    .checked()
                    .map_err(|e| io_error(ancestor.path(), e))?;
            }
        }
        self.directories
            .get(path)
            .ok_or_else(|| unexpected(path))?
            .checked()
            .map(drop)
            .map_err(|e| io_error(path, e))
    }

    fn check_parents(&self, path: &Path) -> Result<()> {
        let relative = path
            .strip_prefix(&self.root)
            .map_err(|_| unexpected(path))?;
        let mut parent = self.root.clone();
        self.check_directory(&parent)?;
        for part in relative
            .parent()
            .ok_or_else(|| unexpected(path))?
            .components()
        {
            parent.push(part);
            self.check_directory(&parent)?;
        }
        Ok(())
    }

    /// Every new component must be vacant. Reuse only a pinned parent.
    pub(super) fn create(&mut self, relative: &Path) -> Result<File> {
        if !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
        {
            return Err(unexpected(relative));
        }
        let mut path = self.root.clone();
        self.check_directory(&path)?;
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            path.push(component);
            if components.peek().is_none() {
                let file = File::create_new(&path).map_err(|e| io_error(&path, e))?;
                let identity = if self.pin_files {
                    file.try_clone().map(Identity::Open)
                } else {
                    FileKey::read(&file).map(Identity::Compact)
                }
                .map_err(|e| io_error(&path, e))?;
                self.files.insert(path, identity);
                return Ok(file);
            }
            if self.directories.contains_key(&path) {
                self.check_directory(&path)?;
            } else {
                fs::create_dir(&path).map_err(|e| io_error(&path, e))?;
                let directory = OutputDirectory::open(&path).map_err(|e| io_error(&path, e))?;
                self.directories.insert(path.clone(), directory);
            }
        }
        Err(unexpected(relative))
    }

    /// Once a writer closes, capture its size and modification time through
    /// the original identity. Never refresh an existing receipt from disk.
    pub(super) fn finish(&mut self, relative: &Path) -> Result<()> {
        let path = self.root.join(relative);
        self.check_parents(&path)?;
        let identity = self.files.get_mut(&path).ok_or_else(|| unexpected(&path))?;
        if matches!(identity, Identity::Finished(_)) {
            return Err(unexpected(&path));
        }
        let file = identity.open(&path)?;
        if matches!(identity, Identity::Open(_)) {
            // Release the last writable handle before sampling Windows times.
            *identity = Identity::Compact(FileKey::read(&file).map_err(|e| io_error(&path, e))?);
        }
        *identity = Identity::Finished(FileStamp::capture(&file).map_err(|e| io_error(&path, e))?);
        Ok(())
    }

    /// Box and record writers can number in the hundreds of thousands.
    /// Record their receipts directly instead of reopening each path.
    pub(super) fn finish_record(&mut self, relative: &Path, writer: File) -> Result<()> {
        #[cfg(unix)]
        {
            let path = self.root.join(relative);
            let identity = self.files.get_mut(&path).ok_or_else(|| unexpected(&path))?;
            let key = FileKey::read(&writer).map_err(|e| io_error(&path, e))?;
            if !matches!(identity, Identity::Compact(original) if *original == key) {
                return Err(unexpected(&path));
            }
            *identity =
                Identity::Finished(FileStamp::capture(&writer).map_err(|e| io_error(&path, e))?);
            Ok(())
        }
        #[cfg(not(unix))]
        {
            // Windows can defer updating the timestamp until the writer closes.
            drop(writer);
            self.finish(relative)
        }
    }

    pub(super) fn require_finished(&self) -> Result<()> {
        for (path, identity) in &self.files {
            if !matches!(identity, Identity::Finished(_)) {
                return Err(unexpected(path));
            }
        }
        Ok(())
    }

    pub(super) fn open(&self, path: &Path) -> Result<File> {
        self.check_parents(path)?;
        self.files
            .get(path)
            .filter(|entry| matches!(entry, Identity::Finished(_)))
            .ok_or_else(|| unexpected(path))?
            .open(path)
    }

    pub(super) fn discard(&mut self, relative: &Path) -> Result<()> {
        let path = self.root.join(relative);
        self.check_parents(&path)?;
        self.files
            .get(&path)
            .ok_or_else(|| unexpected(&path))?
            .check(&path)?;
        fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
        self.files.remove(&path);
        Ok(())
    }

    /// A published tree is closed to extra entries, even in empty directories.
    pub(super) fn verify(&self, inputs: &[Self]) -> Result<()> {
        for directory in self.directories.keys() {
            self.check_directory(directory)?;
            for entry in fs::read_dir(directory).map_err(|e| io_error(directory, e))? {
                let path = entry.map_err(|e| io_error(directory, e))?.path();
                if !self.directories.contains_key(&path)
                    && !self.files.contains_key(&path)
                    && !inputs.iter().any(|input| input.root == path)
                {
                    return Err(unexpected(&path));
                }
            }
        }
        for (path, original) in &self.files {
            original.check(path)?;
        }
        for input in inputs {
            input.verify(&[])?;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn release_children(&mut self) {
        self.directories.retain(|path, _| path == &self.root);
        self.files.clear();
    }

    /// After verifying the complete inventory, unlink only registered files.
    /// An entry added mid-cleanup makes remove_dir fail and is left in place.
    pub(super) fn remove_verified(&mut self) -> Result<()> {
        self.check_directory(&self.root)?;
        for (path, original) in &self.files {
            self.check_parents(path)?;
            original.check(path)?;
            fs::remove_file(path).map_err(|e| io_error(path, e))?;
        }
        self.files.clear();
        while let Some((path, directory)) = self.directories.pop_last() {
            if path != self.root {
                self.check_parents(&path)?;
            }
            directory.checked().map_err(|e| io_error(&path, e))?;
            drop(directory);
            fs::remove_dir(&path).map_err(|e| io_error(&path, e))?;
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
