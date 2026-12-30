//! Resolve a v4 name before growing the expanded name arena.
use super::{name, name::Failure, varint};
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Parts<'a> {
    pub(super) prefix: Range<usize>,
    pub(super) suffix: &'a [u8],
    pub(super) len: usize,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn first(s: Seq<u8>, n: Option<usize>) -> bool {
        let end = if n is Some { n->Some_0 as int } else { s.len() as int };
        &&& n is Some ==> end < s.len() && s[end] == 0
        &&& forall|i: int| 0 <= i < end ==> #[trigger] s[i] != 0
    }

    pub(super) open spec fn zero(s: Seq<u8>) -> Option<usize> {
        choose|n: Option<usize>| first(s, n)
    }

    pub(super) proof fn unique(s: Seq<u8>, a: Option<usize>)
        requires first(s, a),
        ensures a == zero(s),
    {
        let b = zero(s);
        assert(first(s, b));
        if a is Some { assert(s[a->Some_0 as int] == 0); }
        if b is Some { assert(s[b->Some_0 as int] == 0); }
    }

    pub(super) open spec fn outcome(input: Seq<u8>, used: usize, previous: usize, limit: usize,
        expected: usize, result: Result<Parts, Failure>, rest: Seq<u8>) -> bool {
        let (strip, tail) = varint::parse(input, 0);
        if strip is None || strip->Some_0 > previous {
            result == Err(Failure::Invalid) && rest == tail
        } else {
            let keep = previous - strip->Some_0;
            match zero(tail) {
                None => result == Err(Failure::Invalid) && rest == tail,
                Some(i) => {
                    let len = keep + i;
                    &&& rest == tail.skip(i + 1)
                    &&& (result == Err(Failure::Limit) <==> len <= usize::MAX && used + len > limit)
                    &&& (result is Ok <==> previous <= used && used + len <= limit &&
                        expected == if len < 4095 { len } else { 4095int })
                    &&& result is Ok ==> ({
                        let p = result->Ok_0;
                        &&& p.prefix.start == used - previous
                        &&& p.prefix.end == used - previous + keep
                        &&& p.prefix.end <= used
                        &&& p.suffix@ == tail.take(i as int)
                        &&& p.len == len
                    })
                },
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires used <= limit,
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> first(s@, n),
    ensures outcome((*old(data))@, used, previous, limit, expected, ret, (*final(data))@),
))]
#[inline(always)]
pub(super) fn read<'a>(
    data: &mut &'a [u8],
    used: usize,
    previous: usize,
    limit: usize,
    expected: usize,
    find: impl FnOnce(&[u8]) -> Option<usize>,
) -> Result<Parts<'a>, Failure> {
    let strip = varint::decode(data).ok_or(Failure::Invalid)?;
    let keep = previous.checked_sub(strip).ok_or(Failure::Invalid)?;
    let end = find(data);
    #[cfg(verus_only)]
    proof! { unique((*data)@, end); }
    let (suffix, tail) = data.split_at_checked(end.ok_or(Failure::Invalid)?).ok_or(Failure::Invalid)?;
    let (_, rest) = tail.split_first().ok_or(Failure::Invalid)?;
    #[cfg(verus_only)]
    proof! { assert(rest@ =~= (*data)@.skip(suffix@.len() as int + 1)); }
    *data = rest;
    let (prefix, len) = name::expanded(used, previous, keep, suffix.len(), limit)?;
    if len.min(4095) != expected {
        return Err(Failure::Invalid);
    }
    Ok(Parts { prefix, suffix, len })
}
