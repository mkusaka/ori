use super::{Change, files, parse::Patch};
use fori_core::{Error, Result};
use std::{collections::HashSet, path::Path};

pub(super) fn parents(name: &[u8]) -> impl Iterator<Item = &[u8]> {
    name.iter().enumerate().filter(|(_, b)| **b == b'/').map(|(at, _)| name.split_at(at).0)
}

// A rename can move a file into or out of a directory of the same name.
// Use the whole patch set to identify obstructions; a failed hunk must
// never authorize removal, so verify the final plan independently.
#[derive(Default)]
pub(super) struct Removals<'a> {
    files: HashSet<&'a [u8]>,
    dirs: HashSet<&'a [u8]>,
}
impl<'a> Removals<'a> {
    pub(super) fn planned(patches: &'a [Patch<'_>]) -> Self {
        Self::paths(patches.iter().filter(|p| !p.copy && p.old != p.new).filter_map(|p| p.old.as_deref()))
    }
    pub(super) fn paths(names: impl Iterator<Item = &'a [u8]>) -> Self {
        let mut result = Self::default();
        for name in names {
            result.files.insert(name);
            result.dirs.extend(parents(name));
        }
        result
    }
    pub(super) fn clears(&self, path: &[u8]) -> bool {
        self.dirs.contains(path) || parents(path).any(|name| self.files.contains(name))
    }
}

/// Each occupied destination in a rename cycle has exactly one source.
/// Do not let a duplicate destination or a partial chain bypass checks.
pub(super) fn permutation(patches: &[Patch<'_>]) -> bool {
    if patches.len() < 2 || !patches.iter().all(|p| p.rename && !p.copy && p.old != p.new) {
        return false;
    }
    let mut sources: HashSet<_> = patches.iter().filter_map(|p| p.old.as_deref()).collect();
    sources.len() == patches.len() && patches.iter().all(|p| p.new.as_deref().is_some_and(|name| sources.remove(name)))
}

pub(super) fn check(root: &Path, changes: &[Change]) -> Result<()> {
    let mut deleted = HashSet::new();
    let mut dirs = HashSet::new();
    let mut written = HashSet::new();
    for change in changes {
        if change.result.is_none() {
            deleted.insert(change.name.as_slice());
            dirs.extend(parents(&change.name));
        } else {
            written.insert(change.name.as_slice());
        }
    }
    for change in changes.iter().filter(|change| change.result.is_some()) {
        let name = change.name.as_slice();
        if parents(name).any(|p| written.contains(p)) {
            return Err(Error::invalid("patch writes both a file and its child"));
        }
        if dirs.contains(name) {
            files::check_directory(root, name, &deleted, &dirs)?;
        }
    }
    Ok(())
}
