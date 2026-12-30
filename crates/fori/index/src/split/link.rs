//! A split link is a base identifier followed by zero or two bitmaps.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> width <= data@.len(),
        ret is Some ==> (ret->Some_0).0@ == data@.take(width as int) &&
            (ret->Some_0).1@ == data@.skip(width as int),
))]
#[inline]
pub(super) fn parts(data: &[u8], width: usize) -> Option<(&[u8], &[u8])> {
    data.split_at_checked(width)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires equal ==> nested.requires(()),
    ensures ret ==> equal, equal ==> nested.ensures((), !ret),
))]
#[inline]
pub(super) fn accepts(equal: bool, nested: impl FnOnce() -> bool) -> bool {
    equal && !nested()
}

type Maps = (Vec<u64>, Vec<u64>);

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|s: &[u8]| #[trigger] read.requires((s,)),
    ensures
        input@.len() == 0 ==> ret is Ok && ret->Ok_0 is Some &&
            ((ret->Ok_0)->Some_0).0@.len() == 0 && ((ret->Ok_0)->Some_0).1@.len() == 0,
        input@.len() > 0 ==> (ret is Err && read.ensures((input,), Err(ret->Err_0))) ||
            exists|deleted: Vec<u64>, rest: &[u8]| #[trigger] read.ensures((input,), Ok((deleted, rest))) && (
                (ret is Err && read.ensures((rest,), Err(ret->Err_0))) ||
                exists|replaced: Vec<u64>, tail: &[u8]| #[trigger] read.ensures((rest,), Ok((replaced, tail))) &&
                    ret == Ok(if tail@.len() == 0 { Some((deleted, replaced)) } else { None })
            ),
))]
#[inline]
pub(super) fn maps<'a, E>(
    input: &'a [u8],
    read: impl Fn(&'a [u8]) -> Result<(Vec<u64>, &'a [u8]), E>,
) -> Result<Option<Maps>, E> {
    if input.is_empty() {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    let (deleted, rest) = read(input)?;
    let (replaced, tail) = read(rest)?;
    if !tail.is_empty() {
        return Ok(None);
    }
    Ok(Some((deleted, replaced)))
}
