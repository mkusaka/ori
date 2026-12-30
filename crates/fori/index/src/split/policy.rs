//! Only newly added names count towards the split index rollover threshold.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires !linked ==> sparse.requires(()),
        !linked && sparse.ensures((), false) ==> null.requires(()),
    ensures linked ==> !ret,
        !linked ==> (sparse.ensures((), true) && !ret) ||
            (sparse.ensures((), false) && null.ensures((), !ret)),
))]
#[inline]
pub(super) fn plain(linked: bool, sparse: impl FnOnce() -> bool, null: impl FnOnce() -> bool) -> bool {
    !linked && !sparse() && !null()
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires rows <= u32::MAX, percent <= 100,
        percent != 0 && base is Some ==> compare.requires((base->Some_0,)),
    ensures
        percent == 0 || base is None ==> ret == Ok(None),
        percent != 0 && base is Some ==> (
            (ret is Err && compare.ensures((base->Some_0,), Err(ret->Err_0))) ||
            exists|id: T, added: u32| #[trigger] compare.ensures((base->Some_0,), Ok((id, added))) &&
                ret == Ok(if added * 100 <= rows * percent { Some(id) } else { None })
        ),
))]
#[inline]
pub(super) fn select<B, T, E>(
    base: Option<B>,
    rows: usize,
    percent: u8,
    compare: impl FnOnce(B) -> Result<(T, u32), E>,
) -> Result<Option<T>, E> {
    let Some(base) = base else { return Ok(None) };
    if percent == 0 {
        return Ok(None);
    }
    let (id, added) = compare(base)?;
    #[cfg(verus_only)]
    proof! {
        assert(rows * percent <= u64::MAX) by (nonlinear_arith)
            requires rows <= u32::MAX, percent <= 100;
    }
    Ok((added as u64 * 100 <= rows as u64 * percent as u64).then_some(id))
}
