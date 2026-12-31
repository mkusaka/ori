//! Local chunk offsets and row windows in one commit-graph layer.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const PAGE: usize = 4096;
#[cfg_attr(verus_only, verus_verify)]
pub(super) const OVERLAP: usize = 64;

#[cfg(verus_only)]
verus! {
    #[verifier::opaque]
    pub(super) open spec fn be(s: Seq<u8>, i: int) -> int {
        s[i] as int * 72057594037927936 + s[i+1] as int * 281474976710656
        + s[i+2] as int * 1099511627776 + s[i+3] as int * 4294967296
        + s[i+4] as int * 16777216 + s[i+5] as int * 65536 + s[i+6] as int * 256 + s[i+7] as int
    }

    pub(super) open spec fn at(s: Seq<u8>, i: int) -> int {
        if i < 0 { 8 + s.len() as int } else { be(s, 12*i+4) }
    }

    pub(super) open spec fn step(s: Seq<u8>, i: int, end: int) -> bool {
        at(s, i-1) <= at(s, i) <= end
    }

    pub(super) open spec fn valid(s: Seq<u8>, count: int, end: int) -> bool {
        &&& s.len() == (count+1)*12
        &&& at(s, count) == end
        &&& forall|i: int| 0 <= i <= count ==> #[trigger] step(s, i, end)
        &&& s[12*count] == 0 && s[12*count+1] == 0 && s[12*count+2] == 0 && s[12*count+3] == 0
    }

    #[verifier::prophetic]
    pub(super) open spec fn reader<F: Fn(&[u8]) -> Option<u64>>(read: F) -> bool {
        &&& forall|s: &[u8]| s@.len() >= 8 ==> #[trigger] read.requires((s,))
        &&& forall|s: &[u8], r: Option<u64>| s@.len() >= 8 && #[trigger] read.ensures((s,), r)
            ==> r is Some && r->Some_0 == be(s@, 0)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == 8 + 12 * (count as int + 1),
))]
#[inline]
pub(super) fn start(count: u8) -> usize {
    8 + 12 * (usize::from(count) + 1)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reader(read),
    ensures ({
        let n = 8 + 12 * (count as int + 1);
        &&& (ret is Some <==> bytes@.len() >= n && valid(bytes@.subrange(8, n), count as int, end as int))
        &&& ret is Some ==> ret->Some_0@ == bytes@.subrange(8, n)
    }),
))]
#[inline]
pub(super) fn table(bytes: &[u8], count: u8, end: usize, read: impl Fn(&[u8]) -> Option<u64>) -> Option<&[u8]> {
    let mut from = start(count);
    let (header, _) = bytes.split_at_checked(from)?;
    let (_, table) = header.split_at(8);
    let mut rest = table;
    #[cfg(verus_only)]
    let mut pos = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant reader(read), table@ == bytes@.subrange(8, 8 + 12 * (count as int + 1)),
            bytes@.len() >= 8 + 12 * (count as int + 1),
            table@.len() == 12 * (count as int + 1),
            pos <= table@.len(), pos % 12 == 0, rest@ == table@.skip(pos as int),
            from == at(table@, pos / 12 - 1),
            forall|i: int| 0 <= i < pos / 12 ==> #[trigger] step(table@, i, end as int),
        decreases table@.len() - pos,
    ))]
    while !rest.is_empty() {
        let (entry, tail) = rest.split_at_checked(12)?;
        let (_, data) = entry.split_at(4);
        let next = read(data)?;
        #[cfg(verus_only)]
        proof! {
            assert(next == at(table@, pos as int / 12)) by { reveal(be); }
            assert(valid(table@, count as int, end as int) ==> step(table@, pos as int / 12, end as int));
        }
        if next < from as u64 || next > end as u64 {
            return None;
        }
        #[cfg(verus_only)]
        proof! { assert(step(table@, pos as int / 12, end as int)); }
        from = next as usize;
        rest = tail;
        #[cfg(verus_only)]
        {
            pos += 12;
            proof! { assert(rest@ =~= table@.skip(pos as int)); }
        }
    }
    let (_, last) = table.split_at_checked(table.len() - 12)?;
    let (last, _) = last.split_at_checked(4)?;
    let tag = [last[0], last[1], last[2], last[3]];
    if from != end || tag != [0; 4] {
        return None;
    }
    Some(table)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reader(read),
    ensures ({
        let a = be(pair@, 4);
        let b = be(pair@, 16);
        &&& (ret is Some <==> pair@.len() >= 24 && a <= usize::MAX && b <= usize::MAX)
        &&& ret is Some ==> ret->Some_0.start == a && ret->Some_0.end == b
    }),
))]
#[inline]
pub(super) fn span(pair: &[u8], read: impl Fn(&[u8]) -> Option<u64>) -> Option<Range<usize>> {
    let (pair, _) = pair.split_at_checked(24)?;
    let (_, first) = pair.split_at(4);
    let (_, next) = pair.split_at(16);
    #[cfg(verus_only)]
    proof! {
        reveal(be);
        assert(be(first@, 0) == be(pair@, 4));
        assert(be(next@, 0) == be(pair@, 16));
    }
    Some(usize::try_from(read(first)?).ok()?..usize::try_from(read(next)?).ok()?)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == 4160 - start % 4096,
))]
#[inline]
pub(super) fn record_limit(start: usize) -> usize {
    PAGE + OVERLAP - start % PAGE
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let a = chunk.start + index * width;
        let b = a + width;
        &&& (ret is Some <==> b <= chunk.end)
        &&& ret is Some ==> ret->Some_0.start == a && ret->Some_0.end == b
    }),
))]
#[inline]
pub(super) fn row(chunk: &Range<usize>, index: usize, width: usize) -> Option<Range<usize>> {
    let start = chunk.start.checked_add(index.checked_mul(width)?)?;
    let end = start.checked_add(width)?;
    (end <= chunk.end).then_some(start..end)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let a = chunk.start + rows.start * width;
        let b = chunk.start + rows.end * width;
        &&& (ret is Some <==> a < b <= chunk.end && (!paged || a / 4096 == (b-width) / 4096))
        &&& ret is Some ==> ret->Some_0.start == a && ret->Some_0.end == b
    }),
))]
#[inline]
pub(super) fn window(chunk: &Range<usize>, rows: Range<usize>, width: usize, paged: bool) -> Option<Range<usize>> {
    let start = chunk.start.checked_add(rows.start.checked_mul(width)?)?;
    let end = chunk.start.checked_add(rows.end.checked_mul(width)?)?;
    if start >= end || end > chunk.end {
        return None;
    }
    #[cfg(verus_only)]
    proof! {
        assert(rows.end > 0);
        assert(rows.end * width >= width) by (nonlinear_arith)
            requires rows.end > 0, width >= 0;
    }
    if paged && start / PAGE != (end - width) / PAGE {
        return None;
    }
    Some(start..end)
}
