//! Parent positions are global; EDGE indices are local four-byte word indices.
use super::bounds;
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn remaining(end: int, start: int) -> int {
        if end < start { 0 } else { (end-start)/4 }
    }

    pub(super) open spec fn capacity(start: int) -> int {
        (4160 - start % 4096) / 4
    }

    pub(super) open spec fn available(end: int, start: int, paged: bool) -> int {
        let n = remaining(end, start);
        if paged && n > capacity(start) { capacity(start) } else { n }
    }

    pub(super) open spec fn marked(s: Seq<[u8; 4]>, i: int) -> bool {
        0 <= i < s.len() && s[i][0] >= 128
    }

    pub(super) open spec fn clear(s: Seq<[u8; 4]>, n: int) -> bool {
        forall|i: int| 0 <= i < n ==> !#[trigger] marked(s, i)
    }
}

// The flag distinguishes a missing terminator from exhaustion of one page.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let a = chunk.start + 4 * index;
        let n = available(chunk.end as int, a, paged);
        &&& (ret is Some <==> a <= usize::MAX)
        &&& ret is Some ==> {
            let (range, complete) = ret->Some_0;
            &&& range.start == a && range.end == a + 4*n
            &&& (complete <==> n == remaining(chunk.end as int, a))
            &&& n > 0 ==> range.end <= chunk.end
            &&& paged ==> range.end - range.start <= 4160 - a % 4096
        }
    }),
))]
#[inline]
pub(super) fn view(chunk: &Range<usize>, index: usize, paged: bool) -> Option<(Range<usize>, bool)> {
    let start = chunk.start.checked_add(index.checked_mul(4)?)?;
    let remaining = chunk.end.saturating_sub(start) / 4;
    let available = if paged { remaining.min(bounds::record_limit(start) / 4) } else { remaining };
    Some((start..start + available * 4, available == remaining))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires words@.len() * 4 <= usize::MAX,
    ensures match ret {
        None => clear(words@, words@.len() as int),
        Some(bytes) => {
            let n = bytes as int / 4;
            &&& 1 <= n <= words@.len() && bytes == 4*n
            &&& clear(words@, n-1) && marked(words@, n-1)
        },
    },
))]
#[inline]
pub(super) fn list(words: &[[u8; 4]]) -> Option<usize> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= words@.len(), words@.len() * 4 <= usize::MAX, clear(words@, i as int),
        decreases words@.len() - i,
    ))]
    while i < words.len() {
        #[cfg(test)]
        super::EDGE_WORDS.set(super::EDGE_WORDS.get() + 1);
        // The terminator is the high bit of a big-endian word.
        if words[i][0] >= 128 {
            return Some((i + 1) * 4);
        }
        i += 1;
    }
    None
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == word % 0x8000_0000,
))]
#[inline]
pub(super) fn position(word: u32) -> u32 {
    #[cfg(verus_only)]
    proof! { assert((word & 0x7fff_ffffu32) == word % 0x8000_0000u32) by (bit_vector); }
    word & 0x7fff_ffff
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (end <= pos),
))]
#[inline]
pub(super) fn before(end: usize, pos: usize) -> bool {
    end <= pos
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> start <= pos,
        ret is Some ==> start + ret->Some_0 == pos,
))]
#[inline]
pub(super) fn local(start: usize, pos: usize) -> Option<usize> {
    pos.checked_sub(start)
}
