//! IEOT output blocks and v4 prefix boundaries.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures (ret == 0) == (entries <= 1 || count <= 1),
        ret > 0 ==> ret <= entries,
        ret > 0 ==> ret == (entries - 1) / (if count < entries { count as int } else { entries as int }) + 1,
))]
#[inline]
pub(super) fn width(entries: usize, count: usize) -> usize {
    let count = count.min(entries);
    if count > 1 {
        #[cfg(verus_only)]
        proof! {
            vstd::arithmetic::div_mod::lemma_div_is_ordered_by_denominator((entries - 1) as int, 1, count as int);
        }
        (entries - 1) / count + 1
    } else {
        0
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        width == 0 ==> ret == (len, false),
        width > 0 ==> ret.1 == (first % width == 0),
        width > 0 ==> ret.0 == if len < width - first % width { len as int } else { width - first % width },
        ret.0 <= len,
        len > 0 ==> ret.0 > 0,
))]
#[inline]
pub(super) fn run(width: usize, first: usize, len: usize) -> (usize, bool) {
    if width == 0 {
        return (len, false);
    }
    let within = first % width;
    (len.min(width - within), within == 0)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> first <= entries,
        ret is Some ==> ret->Some_0 == if width < entries - first { width as int } else { entries - first },
))]
#[inline]
pub(super) fn rows(width: usize, entries: usize, first: usize) -> Option<usize> {
    Some(width.min(entries.checked_sub(first)?))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures !ret <==> same_previous && (first == 0 || restart == was_restart),
))]
#[inline]
pub(crate) fn rewrite(same_previous: bool, first: usize, restart: bool, was_restart: bool) -> bool {
    !same_previous || (restart != was_restart && first != 0)
}
