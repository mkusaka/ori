//! Identity and retry decisions for temporary files and lock cleanup.
#[cfg(verus_only)]
use vstd::prelude::*;

// statat may supply a signed device number, while MetadataExt uses u64.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (device == expected.0 && inode == expected.1),
))]
#[inline]
pub(super) fn same(device: i128, inode: u64, expected: (u64, u64)) -> bool {
    device == i128::from(expected.0) && inode == expected.1
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !original && editable ==> moved.requires(()),
    ensures
        original ==> ret,
        !original && !editable ==> !ret,
        !original && editable ==> moved.ensures((), !ret),
))]
#[inline]
pub(super) fn may_unlink<F: FnOnce() -> bool>(original: bool, editable: bool, moved: F) -> bool {
    original || (editable && !moved())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        first is Err ==> transient.requires((&(first->Err_0),)),
        first is Err && transient.ensures((&(first->Err_0),), true) ==> retry.requires(()),
    ensures
        first is Ok ==> ret == first,
        first is Err ==> ((transient.ensures((&(first->Err_0),), false) && ret == first)
            || (transient.ensures((&(first->Err_0),), true) && retry.ensures((), ret))),
))]
#[inline]
pub(super) fn inspect<T, E, F, R>(first: Result<T, E>, transient: F, retry: R) -> Result<T, E>
where
    F: FnOnce(&E) -> bool,
    R: FnOnce() -> Result<T, E>,
{
    match first {
        Ok(value) => Ok(value),
        Err(error) if transient(&error) => retry(),
        Err(error) => Err(error),
    }
}

#[test]
fn replacements_need_an_editable_name_in_the_same_directory() {
    let unexpected = || panic!("unexpected parent lookup");
    assert!(may_unlink(true, false, unexpected));
    assert!(may_unlink(true, true, unexpected));
    assert!(!may_unlink(false, false, unexpected));
    assert!(may_unlink(false, true, || false));
    assert!(!may_unlink(false, true, || true));
    assert!(!same(-1, 9, (u64::MAX, 9)));
    assert!(!same(1, 10, (1, 9)));
    assert!(same(i128::from(u64::MAX), 9, (u64::MAX, 9)));
}

#[test]
fn only_transient_errors_get_one_more_read() {
    let unexpected = || -> Result<u8, u8> { panic!("unexpected retry") };
    assert_eq!(inspect(Ok(7), |_| panic!("unexpected error"), unexpected), Ok(7));
    assert_eq!(inspect(Err(1), |_| false, unexpected), Err(1));
    assert_eq!(inspect(Err(2), |e| *e == 2, || Ok(8)), Ok(8));
    assert_eq!(inspect::<u8, _, _, _>(Err(2), |_| true, || Err(3)), Err(3));
}
