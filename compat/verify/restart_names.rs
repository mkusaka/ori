//! F126: compare sequential v4 expansion with a restart at an empty arena.
use super::{arena_roundtrip::{Field, clean, decode, increasing, names, one, serialize},
    compressed, name, varint};
use vstd::prelude::*;

verus! {

// No prior path or prior length is available at an isolated block start.
fn first<'a>(input: &'a [u8], limit: usize, find: impl Fn(&[u8]) -> Option<usize>)
    -> (ret: (usize, Result<Vec<u8>, name::Failure>, &'a [u8]))
    requires varint::parse(input@, 0).0 is Some,
        compressed::zero(varint::parse(input@, 0).1) is Some,
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures ({
        let (strip, tail) = varint::parse(input@, 0);
        let len = compressed::zero(tail)->Some_0;
        &&& Some(ret.0) == strip
        &&& ret.2@ == tail.skip(len + 1)
        &&& if len <= limit {
            ret.1 is Ok && ret.1->Ok_0@ == tail.take(len as int)
        } else { ret.1 == Err(name::Failure::Limit) }
    }),
{
    let mut tail = input;
    let strip = varint::decode(&mut tail).unwrap();
    let end = find(tail);
    proof { compressed::unique(tail@, end); }
    let len = end.unwrap();
    assert(len < tail.len());
    let (_, rest) = tail.split_at(len + 1);
    if let Err(error) = name::expanded(0, 0, 0, len, limit) {
        return (strip, Err(error), rest);
    }
    let suffix = name::path(tail, 0, len).unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(suffix);
    assert(out@ =~= tail@.take(len as int));
    (strip, Ok(out), rest)
}

// Account for earlier rows once. A fresh block does not get a fresh
// image-sized budget, even when its first name is entirely literal.
fn block(prefix: &mut Vec<u8>, previous: &[u8], rows: &[Field], limit: usize,
    find: impl Fn(&[u8]) -> Option<usize> + Copy) -> (ret: (Vec<u8>, usize))
    requires previous.len() <= old(prefix)@.len() <= limit,
        old(prefix)@.skip(old(prefix)@.len() - previous.len()) == previous@,
        rows.len() > 0, rows@[0].restart,
        forall|j: int| 0 <= j < rows.len() ==> clean(#[trigger] rows@[j].path@),
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures ret.1 <= rows.len(), ret.0@ == names(rows@, ret.1 as int),
        final(prefix)@ == old(prefix)@ + ret.0@, final(prefix)@.len() <= limit,
        ret.1 < rows.len() ==> old(prefix)@.len() + names(rows@, ret.1 + 1).len() > limit,
        ret.1 == rows.len() <==> old(prefix)@.len() + names(rows@, rows.len() as int).len() <= limit,
{
    let available = limit - prefix.len();
    let row = &rows[0];
    let (wire, n) = serialize(previous, row);
    let full = one(prefix, previous, row, limit, &wire, n, find);
    proof {
        assert(n@ == 0);
        decode(wire@, previous@, row.path@, true, row.following@, 0);
        assert(row.path@.skip(0) =~= row.path@);
    }
    let (strip, isolated, rest) = first(&wire, available, find);
    assert(strip == previous.len());
    assert(rest@ == row.following@);
    let Ok(mut local) = isolated else {
        assert(full == Err(name::Failure::Limit));
        proof { increasing(rows@, 1, rows.len() as int); }
        assert(old(prefix)@ + Seq::empty() =~= old(prefix)@);
        return (Vec::new(), 0);
    };
    assert(full == Ok((old(prefix)@.len() as usize, local.len())));
    assert(local@ =~= row.path@);
    proof { reveal_with_fuel(names, 2); }
    assert(names(rows@, 1) =~= local@);
    let mut i = 1usize;
    while i < rows.len()
        invariant 1 <= i <= rows.len(), old(prefix)@.len() + available == limit,
            prefix@ == old(prefix)@ + local@, local.len() <= available,
            local@ == names(rows@, i as int),
            forall|j: int| 0 <= j < rows.len() ==> clean(#[trigger] rows@[j].path@),
            forall|s: &[u8]| #[trigger] find.requires((s,)),
            forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
        decreases rows.len() - i,
    {
        let prior = rows[i-1].path;
        let row = &rows[i];
        assert(local@.skip(local.len() - prior.len()) =~= prior@);
        assert(prefix@.skip(prefix.len() - prior.len()) =~= prior@);
        let (wire, shared) = serialize(prior, row);
        let start = local.len();
        let full = one(prefix, prior, row, limit, &wire, shared, find);
        let isolated = one(&mut local, prior, row, available, &wire, shared, find);
        let Ok((at, len)) = isolated else {
            assert(full == Err(name::Failure::Limit));
            proof { increasing(rows@, i + 1, rows.len() as int); }
            return (local, i);
        };
        assert(at == start && full == Ok(((old(prefix)@.len() + at) as usize, len)));
        assert(prefix@ =~= old(prefix)@ + local@);
        assert(local@ == names(rows@, i + 1));
        i += 1;
    }
    (local, i)
}
}
