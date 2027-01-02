//! Resolve one index path, then apply the worktree observation to the result.
#[cfg(verus_only)]
use super::order::allowed;
use super::order::{Disk, Mode, Refusal, admit};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug)]
pub enum Trees<T> {
    One,
    Two { old: Option<T>, initial: bool },
    Three { base: Option<T>, ours: Option<T>, ours_directory: bool, theirs_directory: bool, aggressive: bool },
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change<T> {
    Keep,
    Replace(Option<T>),
    Conflict { base: Option<T>, ours: Option<T>, theirs: Option<T> },
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn exact<T, F: Fn(Option<T>, Option<T>) -> bool>(same: F) -> bool {
        &&& forall|a: Option<T>, b: Option<T>| #[trigger] same.requires((a, b))
        &&& forall|a: Option<T>, b: Option<T>, r: bool| #[trigger] same.ensures((a, b), r) ==> (r <==> a == b)
    }

    pub(super) open spec fn forward<T>(index_base: Option<T>, ours: Option<T>, target: Option<T>, directory: bool) -> bool {
        target is Some && !directory && ours == index_base && ours != target
    }

    pub(super) open spec fn initial_put<T>(initial: bool, index: Option<T>, target: Option<T>) -> bool {
        initial && index is None && target is Some
    }

    // When changing an index row, require the expected old row or the
    // explicit exceptions that already have the correct staged result.
    pub(super) open spec fn resolved<T>(trees: Trees<T>, index: Option<T>, target: Option<T>, change: Change<T>) -> bool {
        change is Keep || match trees {
            Trees::One => change == Change::Replace(target),
            Trees::Two { old, initial } => (index == old || initial_put(initial, index, target)) &&
                change == Change::Replace(target),
            Trees::Three { base, ours, ours_directory, theirs_directory, aggressive } => {
                let ff = forward(base, ours, target, ours_directory);
                &&& index is None || index == ours || ff && index == target
                &&& match change {
                    Change::Keep => true,
                    Change::Conflict { base: b, ours: a, theirs: t } => b == base && a == ours && t == target,
                    Change::Replace(next) => (ff && next == target) ||
                        (ours is Some && (ours == target || !theirs_directory && base == target) && next == ours) ||
                        (aggressive && next is None &&
                            (ours is None && (target is None || target == base) || target is None && ours == base)),
                }
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires exact(*same),
    ensures ret is Ok ==> resolved(trees, index, target, ret->Ok_0),
        match trees {
            Trees::Two { old, initial } => !initial_put(initial, index, target) &&
                (old == target || index == target) ==> ret == Ok(Change::Keep),
            Trees::Three { base, ours, ours_directory, .. } =>
                index is Some && index != ours && !(forward(base, ours, target, ours_directory) && index == target)
                    ==> ret == Err(Refusal::Staged),
            _ => true,
        },
))]
#[inline]
fn resolve<T: Copy>(
    trees: Trees<T>,
    index: Option<T>,
    target: Option<T>,
    same: &impl Fn(Option<T>, Option<T>) -> bool,
) -> Result<Change<T>, Refusal> {
    match trees {
        Trees::One => Ok(Change::Replace(target)),
        Trees::Two { old, initial } => {
            if initial && index.is_none() && target.is_some() {
                Ok(Change::Replace(target))
            } else if same(old, target) || same(index, target) {
                Ok(Change::Keep)
            } else if same(index, old) {
                Ok(Change::Replace(target))
            } else {
                Err(Refusal::Staged)
            }
        }
        Trees::Three { base, ours, ours_directory, theirs_directory, aggressive } => {
            let forward = target.is_some() && !ours_directory && same(ours, base) && !same(ours, target);
            if index.is_some() && !same(index, ours) && !(forward && same(index, target)) {
                return Err(Refusal::Staged);
            }
            if forward {
                Ok(Change::Replace(target))
            } else if ours.is_some() && (same(ours, target) || (!theirs_directory && same(base, target))) {
                Ok(Change::Replace(ours))
            } else if base.is_none() && ours.is_none() && target.is_none() {
                Ok(Change::Keep)
            } else if aggressive
                && ((ours.is_none() && (target.is_none() || same(target, base)))
                    || (target.is_none() && same(ours, base)))
            {
                Ok(Change::Replace(None))
            } else {
                Ok(Change::Conflict { base, ours, theirs: target })
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires exact(same),
    ensures ret is Ok ==> resolved(trees, index, target, ret->Ok_0),
        ret is Ok && !(ret->Ok_0 is Keep) ==> allowed(mode, disk),
        ret == Ok(Change::Replace(index)) ==>
            mode is Discard && index is Some && !(disk is Clean),
))]
#[inline]
pub(super) fn decide<T: Copy>(
    trees: Trees<T>,
    index: Option<T>,
    target: Option<T>,
    mode: Mode,
    disk: Disk,
    same: impl Fn(Option<T>, Option<T>) -> bool,
) -> Result<Change<T>, Refusal> {
    let change = resolve(trees, index, target, &same)?;
    let (keep, same, present) = match change {
        Change::Keep => (true, false, false),
        Change::Replace(next) => (false, same(index, next), next.is_some()),
        Change::Conflict { .. } => (false, false, false),
    };
    if admit(mode, disk, keep, same, present)? { Ok(change) } else { Ok(Change::Keep) }
}
