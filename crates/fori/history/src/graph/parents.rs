//! Parent positions are global; EDGE indices are local four-byte word indices.
use super::bounds;
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const NONE: u32 = 0x7000_0000;
#[cfg_attr(verus_only, verus_verify)]
pub(super) const HIGH: u32 = 0x8000_0000;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn shape(first: u32, second: u32) -> bool {
        ||| first == 0x7000_0000 && second == 0x7000_0000
        ||| first < 0x7000_0000 && (second <= 0x7000_0000 || second >= 0x8000_0000)
    }

    pub(super) open spec fn legal(parent: int, start: int, local: int, end: int) -> bool {
        parent < end && parent != start + local
    }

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

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == shape(first, second),
))]
#[inline]
pub(super) fn header(first: u32, second: u32) -> bool {
    !(first > NONE || (first == NONE && second != NONE) || (second > NONE && second < HIGH))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == !legal(parent as int, start as int, local as int, end as int),
))]
#[inline]
pub(super) fn invalid(parent: usize, start: usize, local: usize, end: usize) -> bool {
    parent >= end || Some(parent) == start.checked_add(local)
}

// Only a complete layer scan can require consecutive ownership of EDGE words.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures if second < 0x8000_0000 { ret == Some(cursor) } else {
        &&& (ret is Some <==> second - 0x8000_0000 == cursor && cursor + bytes / 4 <= usize::MAX)
        &&& ret is Some ==> ret->Some_0 == cursor + bytes / 4
    },
))]
#[inline]
pub(super) fn advance(cursor: usize, second: u32, bytes: usize) -> Option<usize> {
    if second < HIGH {
        return Some(cursor);
    }
    if position(second) as usize != cursor {
        return None;
    }
    cursor.checked_add(bytes / 4)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (4 * cursor == bytes),
))]
#[inline]
pub(super) fn complete(cursor: usize, bytes: usize) -> bool {
    cursor.checked_mul(4) == Some(bytes)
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

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> start + count < 0x7000_0000,
        ret is Some ==> ret->Some_0 == start + count,
))]
#[inline]
pub(super) fn slot(start: usize, count: usize) -> Option<u32> {
    let pos = start.checked_add(count)?;
    if pos < NONE as usize { Some(pos as u32) } else { None }
}

// Discovery admitted the same number of positions before sorting.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires start + rank < 0x7000_0000,
    ensures ret == start + rank,
))]
#[inline]
pub(super) fn sorted(start: usize, rank: usize) -> u32 {
    (start + rank) as u32
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires pos >= start ==> lookup.requires((((pos - start) as usize),)),
    ensures pos < start ==> ret == Some(pos),
        pos >= start ==> lookup.ensures((((pos - start) as usize),), ret),
))]
#[inline]
pub(super) fn translate(start: usize, pos: u32, lookup: impl FnOnce(usize) -> Option<u32>) -> Option<u32> {
    match local(start, pos as usize) {
        Some(i) => lookup(i),
        None => Some(pos),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let n = if count > 2 { count - 1 } else { 0int };
        &&& ret is Some <==> total + n <= usize::MAX
        &&& ret is Some ==> ret->Some_0 == total + n
    }),
))]
#[inline]
pub(super) fn extend(total: usize, count: usize) -> Option<usize> {
    if count > 2 { total.checked_add(count - 1) } else { Some(total) }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires pos < 0x8000_0000,
    ensures ret == 0x8000_0000 + pos,
))]
#[inline]
pub(super) fn tagged(pos: u32) -> u32 {
    #[cfg(verus_only)]
    proof! {
        assert((pos | 0x8000_0000u32) == add(pos, 0x8000_0000u32)) by (bit_vector)
            requires pos < 0x8000_0000u32;
    }
    pos | HIGH
}

// The pointer counts preceding words, not bytes or parent lists.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires total < 0x8000_0000,
    ensures ret is Some <==> remaining / 4 <= total,
        ret is Some ==> ret->Some_0 == 0x8000_0000 + total - remaining / 4,
))]
#[inline]
pub(super) fn pointer(total: usize, remaining: usize) -> Option<u32> {
    let index = total.checked_sub(remaining / 4)?;
    Some(tagged(index as u32))
}
