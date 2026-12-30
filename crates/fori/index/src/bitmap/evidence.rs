//! Monitor bits are dirty when set and meaningful only for their original image.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (owner == image && pos < count),
))]
#[inline]
pub(crate) fn owns(owner: u32, count: usize, image: u32, pos: usize) -> bool {
    owner == image && pos < count
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (owner == image && count == rows),
))]
#[inline]
pub(crate) fn applies(owner: u32, count: usize, image: u32, rows: usize) -> bool {
    owner == image && count == rows
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(words)@.len() == old(words)@.len(),
        forall|i: int| 0 <= i < final(words)@.len() ==> #[trigger] final(words)@[i] ==
            if i < before@.len() { before@[i] } else { 0u64 },
))]
#[inline]
pub(super) fn inherit(words: &mut [u64], before: &[u64]) {
    let n = words.len().min(before.len());
    let mut i = n;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            n <= i <= words@.len() == old(words)@.len(),
            forall|j: int| n <= j < i ==> #[trigger] words@[j] == 0,
        decreases words@.len() - i,
    ))]
    while i < words.len() {
        words[i] = 0;
        i += 1;
    }
    words[..n].copy_from_slice(&before[..n]);
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> pos / 64 < old(words)@.len(),
        final(words)@.len() == old(words)@.len(),
        forall|i: int| 0 <= i < old(words)@.len() ==> #[trigger] final(words)@[i] ==
            if i != pos / 64 { old(words)@[i] }
            else if dirty { old(words)@[i] | (1u64 << (pos % 64)) }
            else { old(words)@[i] & !(1u64 << (pos % 64)) },
))]
#[inline]
pub(super) fn update(words: &mut [u64], pos: usize, dirty: bool) -> Option<()> {
    let word = words.get_mut(pos / 64)?;
    let mask = 1u64 << (pos % 64);
    if dirty {
        *word |= mask;
    } else {
        *word &= !mask;
    }
    Some(())
}
