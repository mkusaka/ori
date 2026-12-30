//! Expand one v4 field into the name arena, preserving all earlier spans.
use super::{compressed, name::Failure};
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    proof fn remaining(s: Seq<u8>, acc: int)
        ensures super::varint::parse(s, acc).1.len() <= s.len(),
        decreases s.len(),
    {
        reveal_with_fuel(super::varint::parse, 2);
        if s.len() > 0 { remaining(s.skip(1), acc * 128 + s[0] as int % 128 + 1); }
    }

    pub(super) proof fn delimiter(s: Seq<u8>)
        requires s.len() <= usize::MAX,
        ensures compressed::first(s, compressed::zero(s)),
        decreases s.len(),
    {
        if s.len() == 0 {
            compressed::unique(s, None);
        } else if s[0] == 0 {
            compressed::unique(s, Some(0));
        } else {
            let tail = s.skip(1);
            delimiter(tail);
            let n = compressed::zero(tail);
            let end = if n is Some { n->Some_0 + 1 } else { s.len() as int };
            assert forall|i: int| 0 <= i < end implies #[trigger] s[i] != 0 by {
                if i > 0 { assert(s[i] == tail[i-1]); }
            }
            if n is Some {
                assert(s[end] == tail[end-1]);
                compressed::unique(s, Some(end as usize));
            } else {
                compressed::unique(s, None);
            }
        }
    }

    pub(super) open spec fn step(input: Seq<u8>, rest: Seq<u8>, before: Seq<u8>, after: Seq<u8>,
        previous: usize, limit: usize, expected: usize, result: Result<(usize, usize), Failure>) -> bool {
        let start = before.len() as usize;
        match result {
            Err(e) => before == after && compressed::outcome(input, start, previous, limit, expected, Err(e), rest),
            Ok((at, len)) => {
                &&& at == before.len()
                &&& after.len() == at + len <= limit
                &&& after.take(at as int) == before
                &&& previous <= at
                &&& expected == if len < 4095 { len } else { 4095usize }
                &&& ({
                    let (strip, tail) = super::varint::parse(input, 0);
                    let end = compressed::zero(tail);
                    &&& strip is Some && strip->Some_0 <= previous
                    &&& end is Some && rest == tail.skip(end->Some_0 + 1)
                    &&& after == before + before.subrange(at - previous, at - strip->Some_0) +
                        tail.take(end->Some_0 as int)
                })
            },
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires old(names)@.len() <= limit,
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
        forall|v: &mut Vec<u8>, r: Range<usize>| r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= limit
            ==> #[trigger] copy.requires((v, r)),
        forall|v: &mut Vec<u8>, r: Range<usize>| #[trigger] copy.ensures((v, r), ()) &&
            r.start <= r.end <= v@.len() && v@.len() + r.end - r.start <= limit ==>
            final(v)@ == v@ + v@.subrange(r.start as int, r.end as int),
    ensures step((*old(data))@, (*final(data))@, old(names)@, final(names)@, previous, limit, expected, ret),
))]
#[inline(always)]
pub(super) fn expand(
    data: &mut &[u8],
    names: &mut Vec<u8>,
    previous: usize,
    limit: usize,
    expected: usize,
    find: impl FnOnce(&[u8]) -> Option<usize>,
    copy: impl FnOnce(&mut Vec<u8>, Range<usize>),
) -> Result<(usize, usize), Failure> {
    #[cfg(verus_only)]
    let _ = data.len();
    let start = names.len();
    let parts = compressed::read(data, start, previous, limit, expected, find)?;
    #[cfg(verus_only)]
    proof! {
        let s = (*old(data))@;
        remaining(s, 0);
        delimiter(super::varint::parse(s, 0).1);
        assert(parts.len == parts.prefix.end - parts.prefix.start + parts.suffix@.len());
    }
    copy(names, parts.prefix);
    names.extend_from_slice(parts.suffix);
    #[cfg(verus_only)]
    proof! {
        assert(names@.take(start as int) =~= old(names)@);
        assert(names@.len() == start + parts.len);
        assert(names@ == old(names)@ + old(names)@.subrange(parts.prefix.start as int,
            parts.prefix.end as int) + parts.suffix@);
    }
    Ok((start, parts.len))
}
