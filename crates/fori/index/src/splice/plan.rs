//! Output ordinals partition the plan; raw sources retain their original ordinals.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(crate) enum Source<T> {
    Raw(Range<usize>),
    Changed(T),
}

#[cfg_attr(verus_only, verus_verify)]
pub(crate) struct Piece<T> {
    pub first: usize,
    pub source: Source<T>,
}

#[cfg(verus_only)]
verus! {
    pub(crate) open spec fn width<T>(source: Source<T>) -> int {
        match source {
            Source::Raw(r) => r.end - r.start,
            Source::Changed(_) => 1,
        }
    }

    pub(crate) open spec fn cell<T>(pieces: Seq<Piece<T>>, count: usize, i: int) -> bool {
        let p = pieces[i];
        &&& i == 0 ==> p.first == 0
        &&& width(p.source) > 0
        &&& p.first + width(p.source) == if i+1 < pieces.len() { pieces[i+1].first } else { count }
    }

    pub(crate) open spec fn valid<T>(pieces: Seq<Piece<T>>, count: usize) -> bool {
        &&& pieces.len() == 0 ==> count == 0
        &&& forall|i: int| 0 <= i < pieces.len() ==> #[trigger] cell(pieces, count, i)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires valid(old(pieces)@, *old(count)), width(source) > 0,
    ensures ret is Some <==> *old(count) + width(source) <= usize::MAX,
        valid(final(pieces)@, *final(count)),
        ret is None ==> final(pieces)@ == old(pieces)@ && *final(count) == *old(count),
        ret is Some ==> final(pieces)@ == old(pieces)@.push(Piece { first: *old(count), source }) &&
            *final(count) == *old(count) + width(source),
))]
#[inline]
pub(super) fn push<T>(pieces: &mut Vec<Piece<T>>, count: &mut usize, source: Source<T>) -> Option<()> {
    let len = match &source {
        Source::Raw(range) => range.end - range.start,
        Source::Changed(_) => 1,
    };
    let first = *count;
    *count = first.checked_add(len)?;
    pieces.push(Piece { first, source });
    #[cfg(verus_only)]
    proof! {
        assert forall|i: int| 0 <= i < pieces@.len() implies #[trigger] cell(pieces@, *count, i) by {
            if i < old(pieces)@.len() { assert(cell(old(pieces)@, first, i)); }
        }
    }
    Some(())
}

// A smudge for an already replaced or deleted source row must not restore it.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end,
    ensures ret is None <==> smudge && start < next,
        ret is Some ==> ret->Some_0 == if end > next { end } else { next },
        next < start ==> ret == Some(end),
))]
#[inline]
pub(super) fn advance(next: usize, start: usize, end: usize, smudge: bool) -> Option<usize> {
    if smudge && start < next {
        return None;
    }
    Some(next.max(end))
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (first <= n)))]
#[inline]
pub(super) fn before(first: usize, n: usize) -> bool {
    first <= n
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> 0 < split <= pieces.len(),
        ret is Some ==> *ret->Some_0 == pieces@[split - 1],
))]
#[inline]
pub(super) fn select<T>(pieces: &[Piece<T>], split: usize) -> Option<&Piece<T>> {
    pieces.get(split.checked_sub(1)?)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires piece.first <= n < piece.first + width(piece.source),
        match piece.source {
            Source::Raw(r) => row.requires(((r.start + (n - piece.first)) as usize,)),
            Source::Changed(_) => true,
        },
    ensures match piece.source {
        Source::Changed(e) => ret == Ok(e),
        Source::Raw(r) => exists|i: usize| r.start <= i < r.end && i - r.start == n - piece.first &&
            #[trigger] row.ensures((i,), ret),
    },
))]
#[inline]
pub(super) fn entry<T: Copy, E>(piece: &Piece<T>, n: usize, row: impl FnOnce(usize) -> Result<T, E>) -> Result<T, E> {
    match &piece.source {
        Source::Raw(range) => row(range.start + (n - piece.first)),
        Source::Changed(e) => Ok(*e),
    }
}
