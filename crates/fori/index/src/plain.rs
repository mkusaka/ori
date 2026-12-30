//! Uncompressed index names, including the mandatory zero terminator.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires expected <= 4095, expected == 4095 ==> find.requires(()),
    ensures expected < 4095 ==> ret == Some(expected),
        expected == 4095 ==> exists|found: Option<usize>| #[trigger] find.ensures((), found) &&
            ret == if found is Some && found->Some_0 >= 4095 { found } else { None },
))]
#[inline]
pub(super) fn length(expected: usize, find: impl FnOnce() -> Option<usize>) -> Option<usize> {
    if expected == 4095 {
        match find() {
            Some(n) if n >= 4095 => Some(n),
            _ => None,
        }
    } else {
        Some(expected)
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires start <= old(out)@.len(),
    ensures ({
        let end = old(out)@.len() + path@.len();
        let pad = 8 - (end - start) % 8;
        &&& final(out)@.len() == end + pad
        &&& final(out)@.take(end as int) == old(out)@ + path@
        &&& forall|i: int| end <= i < final(out)@.len() ==> #[trigger] final(out)@[i] == 0
    }),
))]
#[inline]
pub(super) fn write(out: &mut Vec<u8>, start: usize, path: &[u8]) {
    out.extend_from_slice(path);
    let pad = 8 - ((out.len() - start) % 8);
    out.extend_from_slice(&[0; 8][..pad]);
}
