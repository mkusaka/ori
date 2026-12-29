//! Worktree ownership decisions. Metadata reads stay with the caller.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires path is Ok && pin is Ok ==> id.requires((&(path->Ok_0),)) && id.requires((&(pin->Ok_0),)),
    ensures
        ret ==> path is Ok && pin is Ok,
        path is Ok && pin is Ok ==> exists|a: (u64, u64), b: (u64, u64)|
            id.ensures((&(path->Ok_0),), a) && id.ensures((&(pin->Ok_0),), b) && ret == (a == b),
))]
#[inline]
pub(super) fn same<M, E, F: Fn(&M) -> (u64, u64)>(path: &Result<M, E>, pin: &Result<M, E>, id: F) -> bool {
    match (path, pin) {
        (Ok(a), Ok(b)) => {
            let (dev, ino) = id(a);
            let (device, inode) = id(b);
            dev == device && ino == inode
        }
        _ => false,
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        registration ==> root.requires(()),
        registration && root.ensures((), true) ==> lock.requires(()),
        registration && root.ensures((), true) && lock.ensures((), true) ==> link.requires(()),
    ensures
        ret ==> registration && root.ensures((), true) && lock.ensures((), true) && link.ensures((), true),
        !ret ==> !registration || root.ensures((), false) || lock.ensures((), false) || link.ensures((), false),
))]
#[inline]
pub(super) fn pending<R, L, G>(registration: bool, root: R, lock: L, link: G) -> bool
where
    R: FnOnce() -> bool,
    L: FnOnce() -> bool,
    G: FnOnce() -> bool,
{
    registration && root() && lock() && link()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires force < 2 ==> locked.requires(()),
    ensures
        force >= 2 ==> ret == Ok(false),
        force < 2 ==> locked.ensures((), ret),
))]
#[inline]
pub(crate) fn blocked<E, F: FnOnce() -> Result<bool, E>>(force: u8, locked: F) -> Result<bool, E> {
    Ok(force < 2 && locked()?)
}

#[test]
fn a_missing_or_replaced_pin_never_matches() {
    let original = Ok::<_, ()>((1, 2));
    let id = |pair: &(u64, u64)| *pair;
    assert!(same(&original, &original, id));
    assert!(!same(&Ok((2, 2)), &original, id));
    assert!(!same(&Ok((1, 3)), &original, id));
    assert!(!same(&Err(()), &original, id));
    assert!(!same(&original, &Err(()), id));
    assert!(!same(&Err(()), &Err(()), id));
}

#[test]
fn stop_at_the_first_changed_pin() {
    let unexpected = || panic!("unexpected metadata read");
    assert!(!pending(false, unexpected, unexpected, unexpected));
    assert!(!pending(true, || false, unexpected, unexpected));
    assert!(!pending(true, || true, || false, unexpected));
    assert!(!pending(true, || true, || true, || false));
    assert!(pending(true, || true, || true, || true));
}

#[test]
fn only_double_force_skips_the_lock_probe() {
    for force in [0, 1] {
        assert_eq!(blocked(force, || Ok::<_, u8>(true)), Ok(true));
        assert_eq!(blocked(force, || Ok::<_, u8>(false)), Ok(false));
        assert_eq!(blocked(force, || Err(7)), Err(7));
    }
    assert_eq!(blocked::<u8, _>(2, || panic!("unexpected lock read")), Ok(false));
}
