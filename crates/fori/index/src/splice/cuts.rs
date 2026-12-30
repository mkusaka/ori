//! Compile cuts in original row coordinates into consecutive output pieces.
use super::plan::{self, Piece, Source};
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(crate) struct Cut<T> {
    pub range: Range<usize>,
    pub entry: Option<T>,
    pub smudge: bool,
}

#[cfg(verus_only)]
verus! {
    pub(crate) type Prefix<T> = (Seq<Piece<T>>, int, usize);

    pub(crate) open spec fn gap<T>(p: Prefix<T>, end: usize) -> Prefix<T> {
        if p.2 < end {
            (p.0.push(Piece { first: p.1 as usize, source: Source::Raw(p.2..end) }), p.1 + end - p.2, end)
        } else { p }
    }

    pub(crate) open spec fn prefix<T>(cuts: Seq<Cut<T>>, i: int) -> Prefix<T>
        decreases i,
    {
        if i <= 0 { (Seq::empty(), 0, 0) }
        else {
            let p = prefix(cuts, i - 1);
            let c = cuts[i - 1];
            if c.smudge && c.range.start < p.2 { p }
            else {
                let q = gap(p, c.range.start);
                let next = if c.range.end > p.2 { c.range.end } else { p.2 };
                match c.entry {
                    None => (q.0, q.1, next),
                    Some(e) => (q.0.push(Piece { first: q.1 as usize, source: Source::Changed(e) }), q.1 + 1, next),
                }
            }
        }
    }

    #[verifier::prophetic]
    pub(crate) open spec fn flagged<T, F: Fn(&Source<T>) -> bool>(v: Seq<Piece<T>>, f: F, flag: bool) -> bool {
        flag == exists|i: int| 0 <= i < v.len() && #[trigger] f.ensures((&v[i].source,), true)
    }

    proof fn extend<T, F: Fn(&Source<T>) -> bool>(v: Seq<Piece<T>>, f: F, old_flag: bool, p: Piece<T>, flag: bool)
        requires flagged(v, f, old_flag), flag == (old_flag || f.ensures((&p.source,), true)),
        ensures flagged(v.push(p), f, flag),
    {
        if old_flag {
            let i = choose|i: int| 0 <= i < v.len() && #[trigger] f.ensures((&v[i].source,), true);
            assert(v.push(p)[i] == v[i]);
        } else if flag {
            assert(v.push(p)[v.len() as int] == p);
        } else {
            assert forall|i: int| 0 <= i < v.push(p).len() implies !#[trigger] f.ensures((&v.push(p)[i].source,), true) by {
                if i < v.len() { assert(v.push(p)[i] == v[i]); }
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires extended.requires((&source,)),
        extended.ensures((&source,), true) ==> !extended.ensures((&source,), false),
        flagged(old(pieces)@, *extended, flag), plan::valid(old(pieces)@, *old(count)),
        0 < plan::width(source), *old(count) + plan::width(source) <= usize::MAX,
    ensures ret is Some, flagged(final(pieces)@, *extended, ret->Some_0),
        plan::valid(final(pieces)@, *final(count)),
        final(pieces)@ == old(pieces)@.push(Piece { first: *old(count), source }),
        *final(count) == *old(count) + plan::width(source),
))]
#[inline]
fn append<T>(
    pieces: &mut Vec<Piece<T>>,
    count: &mut usize,
    flag: bool,
    source: Source<T>,
    extended: &impl Fn(&Source<T>) -> bool,
) -> Option<bool> {
    let promoted = flag || extended(&source);
    #[cfg(verus_only)]
    proof! { extend(pieces@, *extended, flag, Piece { first: *count, source }, promoted); }
    plan::push(pieces, count, source)?;
    Some(promoted)
}

type Built<T> = (Vec<Piece<T>>, usize, bool);

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: int| 0 <= i < cuts.len() ==> (#[trigger] cuts@[i]).range.start <= cuts@[i].range.end <= len,
        len + cuts.len() <= usize::MAX,
        forall|s: &Source<T>| #[trigger] extended.requires((s,)),
        forall|s: &Source<T>| #[trigger] extended.ensures((s,), true) ==> !extended.ensures((s,), false),
    ensures ret is Some, ({
        let p = gap(prefix(cuts@, cuts.len() as int), len);
        let (pieces, count, flag) = ret->Some_0;
        pieces@ == p.0 && count == p.1 && plan::valid(pieces@, count) && flagged(pieces@, extended, flag)
    }),
))]
#[inline]
pub(super) fn build<T: Copy>(cuts: &[Cut<T>], len: usize, extended: impl Fn(&Source<T>) -> bool) -> Option<Built<T>> {
    let mut pieces = Vec::new();
    let mut count = 0;
    let mut flag = false;
    let mut next = 0;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= cuts.len(), next <= len, count <= next + i, len + cuts.len() <= usize::MAX,
            forall|j: int| 0 <= j < cuts.len() ==> (#[trigger] cuts@[j]).range.start <= cuts@[j].range.end <= len,
            forall|s: &Source<T>| #[trigger] extended.requires((s,)),
            forall|s: &Source<T>| #[trigger] extended.ensures((s,), true) ==> !extended.ensures((s,), false),
            plan::valid(pieces@, count), flagged(pieces@, extended, flag),
            (pieces@, count as int, next) == prefix(cuts@, i as int),
        decreases cuts.len() - i,
    ))]
    while i < cuts.len() {
        let cut = &cuts[i];
        i += 1;
        let Some(after) = plan::advance(next, cut.range.start, cut.range.end, cut.smudge) else {
            continue;
        };
        if next < cut.range.start {
            let raw = Source::Raw(next..cut.range.start);
            flag = append(&mut pieces, &mut count, flag, raw, &extended)?;
        }
        next = after;
        if let Some(e) = cut.entry {
            let changed = Source::Changed(e);
            flag = append(&mut pieces, &mut count, flag, changed, &extended)?;
        }
    }
    if next < len {
        let tail = Source::Raw(next..len);
        flag = append(&mut pieces, &mut count, flag, tail, &extended)?;
    }
    Some((pieces, count, flag))
}
