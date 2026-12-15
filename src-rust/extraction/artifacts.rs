//! Private extraction trees require a closed inventory in addition to ordinary
//! output receipts. Writers own cleanup until a sealed file enters the tree.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Component, Path, PathBuf};

use crate::error::io_error;
use crate::staging::{ActiveFile, FileStamp, OutputDirectory, SealedFile, WritableFile};
use crate::{Error, Result};

enum Artifact {
    Writing(ActiveFile),
    Finished(FileStamp),
}

pub(super) struct Artifacts {
    pub(super) root: PathBuf,
    directories: BTreeMap<PathBuf, OutputDirectory>,
    files: BTreeMap<PathBuf, Artifact>,
}

impl Artifacts {
    pub(super) fn new(root: OutputDirectory) -> Self {
        let path = root.path().to_owned();
        Self {
            root: path.clone(),
            directories: BTreeMap::from([(path, root)]),
            files: BTreeMap::new(),
        }
    }

    pub(super) fn directory(&self) -> &OutputDirectory {
        &self.directories[&self.root]
    }

    pub(super) fn create_input(&self, name: &Path) -> Result<Self> {
        self.directory()
            .create_child(name.as_os_str())
            .map(Self::new)
            .map_err(|e| io_error(self.root.join(name), e))
    }

    #[cfg(test)]
    pub(super) fn fixture(path: &Path) -> Self {
        fs::create_dir_all(path).unwrap();
        Self::new(OutputDirectory::open(path).unwrap())
    }

    fn parent(&self, path: &Path) -> Result<&OutputDirectory> {
        path.parent()
            .and_then(|parent| self.directories.get(parent))
            .ok_or_else(|| unexpected(path))
    }

    /// Create missing components exclusively and bind the writer before
    /// returning control to an interruptible extraction phase.
    pub(super) fn create(&mut self, relative: &Path) -> Result<WritableFile> {
        if !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
        {
            return Err(unexpected(relative));
        }
        let mut path = self.root.clone();
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            path.push(component);
            if components.peek().is_none() {
                if self.files.contains_key(&path) {
                    return Err(unexpected(&path));
                }
                let file = WritableFile::create(self.parent(&path)?, component.as_os_str())
                    .map_err(|e| io_error(&path, e))?;
                self.files.insert(path, Artifact::Writing(file.active()));
                return Ok(file);
            }
            if !self.directories.contains_key(&path) {
                let directory = self
                    .parent(&path)?
                    .create_child(component.as_os_str())
                    .map_err(|e| io_error(&path, e))?;
                self.directories.insert(path.clone(), directory);
            }
        }
        Err(unexpected(relative))
    }

    /// Never infer completion from a path. The reservation must be consumed
    /// directly or reclaimed after the muxer and its stream have closed.
    pub(super) fn register(&mut self, sealed: SealedFile) -> Result<()> {
        let path = sealed.path();
        let entry = self.files.get_mut(path).ok_or_else(|| unexpected(path))?;
        if !matches!(entry, Artifact::Writing(key) if key.completed_by(&sealed)) {
            return Err(unexpected(path));
        }
        *entry = Artifact::Finished(sealed.into_receipt());
        Ok(())
    }

    pub(super) fn finish(&mut self, file: WritableFile) -> Result<()> {
        let sealed = file.finish().map_err(|e| io_error(&self.root, e))?;
        self.register(sealed)
    }

    pub(super) fn finish_buffered(&mut self, writer: BufWriter<WritableFile>) -> Result<()> {
        let file = writer
            .into_inner()
            .map_err(|e| io_error(&self.root, e.into_error()))?;
        self.finish(file)
    }

    pub(super) fn require_finished(&self) -> Result<()> {
        for (path, entry) in &self.files {
            if matches!(entry, Artifact::Writing(_)) {
                return Err(unexpected(path));
            }
        }
        Ok(())
    }

    pub(super) fn open(&self, path: &Path) -> Result<(File, &FileStamp)> {
        let Some(Artifact::Finished(stamp)) = self.files.get(path) else {
            return Err(unexpected(path));
        };
        let name = path.file_name().ok_or_else(|| unexpected(path))?;
        stamp
            .open(self.parent(path)?, name)
            .map(|file| (file, stamp))
            .map_err(|e| io_error(path, e))
    }

    /// A failed optional muxer drops its own reservation. Retire the slot
    /// only if the name really was released, never unlink a new occupant.
    pub(super) fn discard(&mut self, relative: &Path) -> Result<()> {
        let path = self.root.join(relative);
        self.parent(&path)?
            .checked()
            .map_err(|e| io_error(&path, e))?;
        if !matches!(self.files.get(&path), Some(Artifact::Writing(_))) {
            return Err(unexpected(&path));
        }
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.files.remove(&path);
                Ok(())
            }
            Err(e) => Err(io_error(&path, e)),
            Ok(_) => Err(unexpected(&path)),
        }
    }

    /// A published tree is closed to extra entries, even in empty directories.
    pub(super) fn verify(&self, inputs: &[Self]) -> Result<()> {
        let roots: BTreeSet<_> = inputs.iter().map(|input| &input.root).collect();
        for (path, directory) in &self.directories {
            directory.checked().map_err(|e| io_error(path, e))?;
            for entry in fs::read_dir(path).map_err(|e| io_error(path, e))? {
                let child = entry.map_err(|e| io_error(path, e))?.path();
                if !self.directories.contains_key(&child)
                    && !self.files.contains_key(&child)
                    && !roots.contains(&child)
                {
                    return Err(unexpected(&child));
                }
            }
        }
        for (path, entry) in &self.files {
            match entry {
                Artifact::Writing(key) => key.verify(path),
                Artifact::Finished(stamp) => stamp.verify(path),
            }
            .map_err(|e| io_error(path, e))?;
        }
        for input in inputs {
            input.verify(&[])?;
        }
        Ok(())
    }

    /// All generated components already fit at the staging location. The
    /// common prefix changes at publication, so a single longest member tests
    /// the new path budget for every file and directory, including inputs.
    pub(super) fn check_relocation(
        &self,
        inputs: &[Self],
        target: &Path,
        resolved: &Path,
    ) -> Result<()> {
        let members = std::iter::once(self)
            .chain(inputs)
            .flat_map(|inventory| inventory.directories.keys().chain(inventory.files.keys()));
        if let Some(path) = members.max_by_key(|path| crate::staging::path_len(path)) {
            let relative = path
                .strip_prefix(&self.root)
                .map_err(|_| unexpected(path))?;
            if !relative.as_os_str().is_empty() {
                crate::staging::check_vacant(target, resolved, relative)
                    .map_err(|e| io_error(resolved.join(relative), e))?;
            }
        }
        Ok(())
    }

    /// Existing Windows targets retain their original directory. Borrow the
    /// complete inventory for verified child moves and reverse recovery.
    #[cfg(any(windows, test))]
    pub(super) fn tree<'a>(&'a self, inputs: &'a [Self]) -> io::Result<crate::staging::Tree<'a>> {
        let mut tree = crate::staging::Tree::new(&self.root, "manifest.json".as_ref());
        for inventory in std::iter::once(self).chain(inputs) {
            for (path, directory) in &inventory.directories {
                if path != &self.root {
                    tree.directory(directory)?;
                }
            }
            for (path, artifact) in &inventory.files {
                let Artifact::Finished(stamp) = artifact else {
                    return Err(io::Error::other("unfinished extraction artifact"));
                };
                tree.file(path, stamp)?;
            }
        }
        Ok(tree)
    }

    /// Writers clean their own partial entries. A changed file or ancestor
    /// blocks its own removal, never the cleanup of independent siblings.
    /// Report the first failure when retiring a required sequence input.
    pub(super) fn remove_verified(&mut self) -> Result<()> {
        let mut result = Ok(());
        while let Some((path, entry)) = self.files.pop_last() {
            let Artifact::Finished(stamp) = entry else {
                continue;
            };
            let removal = self.parent(&path).and_then(|parent| {
                let name = path.file_name().ok_or_else(|| unexpected(&path))?;
                stamp.remove(parent, name).map_err(|e| io_error(&path, e))
            });
            result = result.and(removal);
        }
        while let Some((path, directory)) = self.directories.pop_last() {
            result = result.and(directory.remove_empty().map_err(|e| io_error(path, e)));
        }
        result
    }
}

fn unexpected(path: &Path) -> Error {
    Error::Media(format!(
        "unexpected or replaced extraction artifact: {}",
        path.display()
    ))
}

#[cfg(test)]
#[test]
fn directory_removal_rechecks_hidden_entries_after_verification() {
    let root = tempfile::tempdir().unwrap();
    let mut inventory = Artifacts::fixture(&root.path().join("staging"));
    inventory.verify(&[]).unwrap();
    let path = inventory.root.join("._foreign");
    fs::write(&path, b"unrelated").unwrap();
    assert!(inventory.remove_verified().is_err());
    assert_eq!(fs::read(path).unwrap(), b"unrelated");
}
