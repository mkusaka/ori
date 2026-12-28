use super::Kind;
use fori_core::{HashKind, Id, Result};

/// Reachability in one checked-out submodule, not the superproject.
pub trait Submodule<H: HashKind> {
    fn contains(&self, commit: Id<H>) -> Result<bool>;
    fn is_ancestor(&self, old: Id<H>, new: Id<H>) -> Result<bool>;
    fn has_common_merge(&self, ours: Id<H>, theirs: Id<H>) -> Result<bool>;
}

pub(super) fn merge<H: HashKind>(
    repo: Option<&dyn Submodule<H>>,
    base: Option<Id<H>>,
    ours: Id<H>,
    theirs: Id<H>,
    virtual_base: bool,
) -> Result<(Option<Id<H>>, Kind)> {
    let Some(repo) = repo else {
        return Ok((None, Kind::SubmoduleNotInitialized));
    };
    let Some(base) = base else {
        return Ok((None, Kind::SubmoduleNoBase));
    };
    for id in [base, ours, theirs] {
        if !repo.contains(id)? {
            return Ok((None, Kind::SubmoduleMissingHistory));
        }
    }
    for side in [ours, theirs] {
        if !repo.is_ancestor(base, side)? {
            return Ok((None, Kind::SubmoduleRewind));
        }
    }
    for (old, new) in [(ours, theirs), (theirs, ours)] {
        if repo.is_ancestor(old, new)? {
            return Ok((Some(new), Kind::SubmoduleFastForward));
        }
    }
    let kind = if !virtual_base && repo.has_common_merge(ours, theirs)? {
        Kind::SubmoduleResolution
    } else {
        Kind::SubmoduleConflict
    };
    Ok((None, kind))
}
