//! Prefix decisions shared across consecutive index rows.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires prefix != 0 ==> shared.requires((prefix,)),
    ensures
        prefix == 0 ==> ret == 0 && *final(depth) == *old(depth),
        prefix != 0 ==> (ret == prefix && *final(depth) == *old(depth) && shared.ensures((prefix,), true)) ||
            (ret == 0 && *final(depth) == 0 && shared.ensures((prefix,), false)),
))]
#[inline]
pub(super) fn reuse(prefix: usize, depth: &mut usize, shared: impl FnOnce(usize) -> bool) -> usize {
    if prefix != 0 && !shared(prefix) {
        *depth = 0;
        return 0;
    }
    prefix
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires sparse && prev@.len() > 0 && prev@.last() == 47 ==> starts.requires(()),
    ensures
        ret ==> sparse && prev@.len() > 0 && prev@.last() == 47,
        sparse && prev@.len() > 0 && prev@.last() == 47 ==> starts.ensures((), ret),
))]
#[inline]
pub(super) fn overlap(sparse: bool, prev: &[u8], starts: impl FnOnce() -> bool) -> bool {
    sparse && matches!(prev.last(), Some(b'/')) && starts()
}
