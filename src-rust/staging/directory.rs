//! Selections are compact and immutable. Only the active operation leases a
//! directory handle. A deferred child is created once across clones and retries.
use super::{
    platform::{self, Lease},
    replaced, FileKey,
};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Selection {
    path: PathBuf,
    absolute: PathBuf,
    resolved: PathBuf,
    chain: BTreeMap<PathBuf, FileKey>,
    key: FileKey,
}

/// A prepared directory, including the original spelling and ancestor identities.
#[derive(Debug, Clone)]
pub struct OutputDirectory(Arc<Selection>, platform::Companion);

fn actual(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        // lstat("link/") follows the link. Inspect the leaf itself, including
        // for "link/.", while preserving the caller's spelling in Selection.
        path.components().as_path()
    }
}

impl OutputDirectory {
    /// Select an existing real directory. Generated children reject redirects.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::select(path, false)
    }

    /// Select a user-chosen folder, including a link to a directory.
    pub fn open_selected(path: &Path) -> io::Result<Self> {
        Self::select(path, true)
    }

    fn select(path: &Path, links: bool) -> io::Result<Self> {
        let selected = actual(path);
        let first = platform::entry(selected)?;
        Self::bind(path, links, first)
    }

    fn bind(path: &Path, links: bool, first: FileKey) -> io::Result<Self> {
        let selected = actual(path);
        let metadata = selected.symlink_metadata()?;
        if !links && !platform::ordinary(&metadata) {
            return Err(replaced(path));
        }
        let absolute = std::path::absolute(selected)?;
        let resolved = selected.canonicalize()?;
        if !resolved.metadata()?.is_dir() {
            return Err(replaced(path));
        }
        let key = platform::entry(&resolved)?;
        // Canonicalization hides links between the selected spelling and
        // the endpoint. Bind every such hop and its ancestors as well.
        let mut chain = BTreeMap::new();
        // Bound a changing route even after the initial canonicalization.
        // This exceeds the native expansion limits on all supported systems.
        let mut remaining_links = 64_u8;
        let mut pending = vec![resolved.clone(), absolute.clone()];
        while let Some(route) = pending.pop() {
            for part in actual(&route).ancestors() {
                if chain.contains_key(part) {
                    break; // The rest of this route has already been recorded.
                }
                let metadata = part.symlink_metadata()?;
                chain.insert(
                    part.to_owned(),
                    platform::entry_from_metadata(part, &metadata)?,
                );
                if !platform::ordinary(&metadata) {
                    remaining_links = remaining_links
                        .checked_sub(1)
                        .ok_or_else(|| replaced(part))?;
                    let target = std::fs::read_link(part)?;
                    let parent = part.parent().ok_or_else(|| replaced(part))?;
                    pending.push(parent.join(target));
                }
            }
        }
        if chain.get(&absolute) != Some(&first)
            || (!links && (key != first || !platform::ordinary(&selected.symlink_metadata()?)))
        {
            return Err(replaced(path));
        }
        let directory = Self(
            Arc::new(Selection {
                path: path.to_owned(),
                absolute,
                resolved,
                chain,
                key,
            }),
            platform::Companion::default(),
        );
        directory.lease()?;
        Ok(directory)
    }

    pub(super) fn same_selection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Original spelling for reporting and relative records.
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Recheck the entire selection. Mutations acquire their own verified lease.
    pub fn checked(&self) -> io::Result<&Path> {
        if std::path::absolute(actual(self.path()))? != self.0.absolute {
            return Err(replaced(self.path()));
        }
        for (path, key) in &self.0.chain {
            if platform::entry(path)? != *key {
                return Err(replaced(path));
            }
        }
        if self.0.absolute != self.0.resolved
            && actual(self.path()).canonicalize()? != self.0.resolved
        {
            return Err(replaced(self.path()));
        }
        Ok(self.path())
    }

    pub(super) fn lease(&self) -> io::Result<Lease> {
        let lease = Lease::acquire(&self.0.resolved, &self.0.key)?;
        self.checked()?;
        Ok(lease)
    }

    pub(super) fn vacant_lease(&self, name: &OsStr) -> io::Result<Lease> {
        platform::validate(name)?;
        let lease = self.lease()?;
        platform::check_vacant(self.path(), self.resolved(), Path::new(name))?;
        Ok(lease)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn require_publication(&self) -> io::Result<()> {
        self.lease()?.require_publication()
    }

    /// Create an immediate child exclusively and preserve the selected parent.
    pub fn create_child(&self, name: &OsStr) -> io::Result<Self> {
        let lease = self.vacant_lease(name)?;
        // Binding the child also looks up its absolute spelling. A short
        // relative link may start in a much deeper working directory.
        if self.path().is_relative() && self.0.absolute != self.0.resolved {
            platform::check_vacant_path(&self.0.absolute.join(name))?;
        }
        lease.mkdir(name)?;
        let companion = platform::Companion::capture(&lease, name)?;
        let mut child = self.child_directory(name)?;
        child.1 = companion;
        Ok(child)
    }

    /// Bind an existing direct child without accepting links.
    pub fn child_directory(&self, name: &OsStr) -> io::Result<Self> {
        self.child(name, None)
    }

    fn child(&self, name: &OsStr, within: Option<&Self>) -> io::Result<Self> {
        platform::validate(name)?;
        self.checked()?;
        let child = Self::select(&self.path().join(name), within.is_some())?;
        if let Some(root) = within {
            root.checked()?;
            if !child.0.resolved.starts_with(&root.0.resolved) {
                return Err(replaced(child.path()));
            }
        }
        self.checked()?;
        Ok(child)
    }

    fn parent_lease(&self) -> io::Result<Lease> {
        let parent = self
            .0
            .resolved
            .parent()
            .ok_or_else(|| replaced(self.path()))?;
        let key = self.0.chain.get(parent).ok_or_else(|| replaced(parent))?;
        let lease = Lease::acquire(parent, key)?;
        self.checked()?;
        Ok(lease)
    }

    pub(crate) fn remove_empty(&self) -> io::Result<()> {
        // Darwin rmdir may remove dot-underscore entries that appeared
        // since the last inventory check. Never delegate the emptiness test.
        if std::fs::read_dir(self.checked()?)?
            .next()
            .transpose()?
            .is_some()
        {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
        self.parent_lease()?.remove(
            self.0
                .resolved
                .file_name()
                .ok_or_else(|| replaced(self.path()))?,
            true,
            &self.1,
        )
    }

    #[cfg(any(windows, test))]
    pub(super) fn key(&self) -> &FileKey {
        &self.0.key
    }

    /// Resolved reporting path. Use the selection itself for mutations.
    pub fn resolved(&self) -> &Path {
        &self.0.resolved
    }

    pub(crate) fn publish_tree(
        &self,
        target: &Path,
        original: Option<&Self>,
        #[cfg(windows)] tree: Option<super::Tree<'_>>,
    ) -> io::Result<()> {
        let lease = self.parent_lease()?;
        if target.parent() != self.path().parent() {
            return Err(replaced(target));
        }
        if let Some(directory) = original {
            if directory.checked()? != target || std::fs::read_dir(target)?.next().is_some() {
                return Err(replaced(target));
            }
            #[cfg(windows)]
            lease.require_stable_moves()?;
            #[cfg(windows)]
            return tree
                .ok_or_else(|| replaced(target))?
                .publish(self, directory);
        }
        lease.tree(
            self.path()
                .file_name()
                .ok_or_else(|| replaced(self.path()))?,
            target.file_name().ok_or_else(|| replaced(target))?,
            original,
        )
    }
}

#[derive(Debug)]
enum Plan {
    Existing(OutputDirectory),
    Missing(DirectoryPlan),
}

/// A directory selected before rendering. An absent component must still be
/// vacant at first use. All clones share the resulting identity.
#[derive(Clone, Debug)]
pub struct DirectoryPlan {
    path: PathBuf,
    state: Arc<Mutex<Plan>>,
}

impl DirectoryPlan {
    /// Capture a selected root or its nearest existing ancestor without creating it.
    pub fn new(path: &Path) -> io::Result<Self> {
        let state = match platform::entry(actual(path)) {
            Ok(key) => Plan::Existing(OutputDirectory::bind(path, true, key)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound && path.file_name().is_some() => {
                Plan::Missing(Self::new(path.parent().ok_or_else(|| replaced(path))?)?)
            }
            Err(e) => return Err(e),
        };
        Ok(Self {
            path: path.to_owned(),
            state: Arc::new(Mutex::new(state)),
        })
    }

    /// Original selected path, including relative names.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Plan a generated directory without admitting redirects.
    pub fn child(&self, name: &OsStr) -> io::Result<Self> {
        self.plan(name, None)
    }

    /// Allow an existing camera link only if it resolves inside the original root.
    pub fn camera_child(&self, name: &OsStr, root: &Self) -> io::Result<Self> {
        self.plan(name, Some(root))
    }

    pub(crate) fn existing(&self) -> io::Result<Option<OutputDirectory>> {
        match &*self.state.lock().map_err(|_| replaced(self.path()))? {
            Plan::Existing(d) => {
                d.checked()?;
                Ok(Some(d.clone()))
            }
            Plan::Missing(_) => Ok(None),
        }
    }

    fn plan(&self, name: &OsStr, root: Option<&Self>) -> io::Result<Self> {
        platform::validate(name)?;
        let path = self.path.join(name);
        let state = if let Some(parent) = self.existing()? {
            match platform::entry(&path) {
                Ok(key) => {
                    let root = root
                        .map(|r| r.existing()?.ok_or_else(|| replaced(r.path())))
                        .transpose()?;
                    let child = parent.child(name, root.as_ref())?;
                    if child.0.chain.get(&child.0.absolute) != Some(&key) {
                        return Err(replaced(&path));
                    }
                    Plan::Existing(child)
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Plan::Missing(self.clone()),
                Err(e) => return Err(e),
            }
        } else {
            Plan::Missing(self.clone())
        };
        Ok(Self {
            path,
            state: Arc::new(Mutex::new(state)),
        })
    }

    /// Create missing components exclusively, or recheck the original selection.
    pub fn prepare(&self) -> io::Result<OutputDirectory> {
        let mut state = self.state.lock().map_err(|_| replaced(self.path()))?;
        match &*state {
            Plan::Existing(d) => {
                d.checked()?;
                Ok(d.clone())
            }
            Plan::Missing(parent) => {
                let directory = parent
                    .prepare()?
                    .create_child(self.path.file_name().ok_or_else(|| replaced(self.path()))?)?;
                *state = Plan::Existing(directory.clone());
                Ok(directory)
            }
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn selection_does_not_adopt_a_redirect_between_observation_and_binding() {
    let root = tempfile::tempdir().unwrap();
    let segment = root.path().join("segment");
    std::fs::create_dir(&segment).unwrap();
    let first = platform::entry(&segment).unwrap();
    std::fs::rename(&segment, root.path().join("original")).unwrap();
    std::os::unix::fs::symlink(root.path(), &segment).unwrap();
    for links in [false, true] {
        assert!(OutputDirectory::bind(&segment, links, first.clone()).is_err());
    }
}
