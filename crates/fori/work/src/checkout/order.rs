//! Decisions at the boundaries between verified observations and file effects.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disk {
    Missing,
    Clean,
    Modified,
    Untracked,
    Ignored,
    /// All children have their own removal decisions; no other contents remain.
    VacatedDirectory,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Staged,
    Modified,
    Untracked,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Ok <==> disk is Missing || disk is Clean || disk is VacatedDirectory || (disk is Ignored && overwrite_ignored),
        (disk is Modified) ==> ret == Err(Refusal::Modified),
        (disk is Untracked || (disk is Ignored && !overwrite_ignored)) ==> ret == Err(Refusal::Untracked),
))]
#[inline]
pub(super) fn protect(disk: Disk, overwrite_ignored: bool) -> Result<(), Refusal> {
    match disk {
        Disk::Modified => Err(Refusal::Modified),
        Disk::Untracked => Err(Refusal::Untracked),
        Disk::Ignored if !overwrite_ignored => Err(Refusal::Untracked),
        _ => Ok(()),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires checked is Ok ==> next.requires(()),
    ensures checked is Err ==> ret == Err(checked->Err_0),
        checked is Ok ==> next.ensures((), ret),
))]
#[inline]
pub(super) fn after<E, T>(checked: Result<(), E>, next: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    checked?;
    next()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == ((!local || published) && (opened || (published && deletion))),
))]
#[inline]
pub(super) fn release(local: bool, published: bool, opened: bool, deletion: bool) -> bool {
    (!local || published) && (opened || (published && deletion))
}
