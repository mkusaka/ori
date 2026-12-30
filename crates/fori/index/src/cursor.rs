//! Cursor positions are ordinals. Only a successful row read consumes one.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (target <= count),
        *final(position) == if target <= count { target } else { *old(position) },
))]
#[inline]
pub(super) fn seek(position: &mut usize, count: usize, target: usize) -> bool {
    if target > count {
        return false;
    }
    *position = target;
    true
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires *old(position) <= count,
        *old(position) < count ==> read.requires((*old(position),)),
    ensures
        *final(position) <= count,
        *old(position) == count ==> ret == Ok(None) && *final(position) == count,
        *old(position) < count ==> match ret {
            Ok(Some(row)) => read.ensures((*old(position),), Ok(row)) && *final(position) == *old(position) + 1,
            Ok(None) => false,
            Err(error) => read.ensures((*old(position),), Err(error)) && *final(position) == *old(position),
        },
))]
#[inline]
pub(super) fn advance<T, E, F: FnOnce(usize) -> Result<T, E>>(
    position: &mut usize,
    count: usize,
    read: F,
) -> Result<Option<T>, E> {
    if *position == count {
        return Ok(None);
    }
    let row = read(*position)?;
    *position += 1;
    Ok(Some(row))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires actual == stage ==> same_path.requires(()),
    ensures actual != stage ==> !ret,
        actual == stage ==> same_path.ensures((), ret),
))]
#[inline]
pub(super) fn exact(actual: u8, stage: u8, same_path: impl FnOnce() -> bool) -> bool {
    actual == stage && same_path()
}
