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
pub enum Mode {
    IndexOnly,
    Protect { overwrite_ignored: bool },
    Discard,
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

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn allowed(mode: Mode, disk: Disk) -> bool {
        match mode {
            Mode::Protect { overwrite_ignored } =>
                disk is Missing || disk is Clean || disk is VacatedDirectory || (disk is Ignored && overwrite_ignored),
            _ => true,
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == Ok(true) ==> !keep && allowed(mode, disk),
        keep ==> ret == Ok(false),
        !keep && same ==> ret == Ok(mode is Discard && present && !(disk is Clean)),
        !keep && !same ==> (ret == Ok(true) <==> allowed(mode, disk)),
))]
#[inline]
pub(super) fn admit(mode: Mode, disk: Disk, keep: bool, same: bool, present: bool) -> Result<bool, Refusal> {
    if keep {
        return Ok(false);
    }
    if same {
        return Ok(matches!(mode, Mode::Discard) && present && !matches!(disk, Disk::Clean));
    }
    if let Mode::Protect { overwrite_ignored } = mode {
        protect(disk, overwrite_ignored)?;
    }
    Ok(true)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> count <= files.len(),
        ret is Some ==> ret->Some_0.0@ == files@.take(count as int) && ret->Some_0.1@ == files@.skip(count as int),
))]
#[inline]
pub(super) fn prefix<T>(files: &[T], count: usize) -> Option<(&[T], &[T])> {
    files.split_at_checked(count)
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
