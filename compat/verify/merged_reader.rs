//! F111: consume one row of a completed expansion without supplying its end.
use super::{Flags, StatData, compress, compressed, fixed, flags, header, row, stat_words, uncompressed, varint, varint_inverse};
use super::{arena, name};
use std::ops::Range;
use vstd::prelude::*;
verus! {

pub(super) fn word(a: [u8; 4]) -> (n: u32)
    ensures n == stat_words::be(a@, 0),
{
    a[0] as u32 * 0x1000000 + a[1] as u32 * 0x10000 + a[2] as u32 * 256 + a[3] as u32
}

pub(super) fn zero(s: &[u8]) -> (n: Option<usize>)
    ensures compressed::first(s@, n),
{
    let mut i = 0usize;
    while i < s.len()
        invariant i <= s.len(), forall|k: int| 0 <= k < i ==> #[trigger] s@[k] != 0,
        decreases s.len() - i,
    {
        if s[i] == 0 { return Some(i); }
        i += 1;
    }
    None
}

pub(super) open spec fn clean(path: Seq<u8>) -> bool {
    &&& path.len() <= usize::MAX / 2
    &&& forall|i: int| 0 <= i < path.len() ==> #[trigger] path[i] != 0
}

pub(super) open spec fn persisted(bits: u16, extra: u16, flags: Flags, stage: u8) -> bool {
    &&& (bits >> 12) & 3 == stage as u16
    &&& (bits & 0x8000 != 0) == flags.assume_valid
    &&& (extra & 0x4000 != 0) == flags.skip_worktree
    &&& (extra & 0x2000 != 0) == flags.intent_to_add
}

// Only the hash width is supplied to the fixed reader. The primary flag
// word determines whether the two extra bytes belong to this header.
pub(super) fn fixed_fields<'a>(disk: &'a [u8], width: u8, h: Ghost<Seq<u8>>, tail: Ghost<Seq<u8>>,
    stat: Ghost<(StatData, u32)>, id: Ghost<Seq<u8>>, flags: Ghost<Flags>, stage: Ghost<u8>, len: Ghost<usize>)
    -> (r: (&'a [u8], usize, u16, u16))
    requires disk@ == h@ + tail@, width == id@.len(), row::header(h@, stat@, id@, flags@, stage@, len@),
    ensures r.0@ == tail@, r.1 == if len@ < 4095 { len@ } else { 4095usize },
        persisted(r.2, r.3, flags@, stage@),
{
    let mut cursor = disk;
    let result = header::read(&mut cursor, width as usize, word);
    proof {
        let i = 40 + width as int;
        assert(disk@.take(40) =~= h@.take(40));
        assert(disk@.subrange(40, i) =~= id@);
        assert(fixed::word(disk@, i) == fixed::word(h@, i));
        if flags@.skip_worktree || flags@.intent_to_add {
            assert(fixed::word(disk@, i+2) == fixed::word(h@, i+2));
        }
    }
    assert(result is Ok);
    let fields = result.ok().unwrap();
    assert(fields.id@ == id@ && fields.stat == stat@.0 && fields.mode == stat@.1);
    assert((fields.bits >> 12) & 3 == stage@ as u16);
    let got = flags::decode(fields.bits, fields.extra, false);
    assert(got.assume_valid == flags@.assume_valid);
    assert(got.skip_worktree == flags@.skip_worktree && got.intent_to_add == flags@.intent_to_add);
    assert(cursor@ =~= tail@);
    (cursor, flags::expected(fields.bits), fields.bits, fields.extra)
}

pub(super) fn plain<'a>(tail: &'a [u8], header: usize, expected: usize,
    field: Ghost<Seq<u8>>, path: Ghost<Seq<u8>>, following: Ghost<Seq<u8>>) -> (r: (&'a [u8], usize))
    requires tail@ == field@ + following@, header + tail.len() <= usize::MAX,
        row::name(field@, header as int, path@, None), clean(path@),
        expected == if path@.len() < 4095 { path@.len() } else { 4095nat },
    ensures r.0@ == following@, r.1 == path@.len(),
{
    let mut cursor = tail;
    let got = uncompressed::read(&mut cursor, expected, header, || -> (n: Option<usize>)
        ensures compressed::first(tail@, n), { zero(tail) });
    proof {
        let len = path@.len() as usize;
        assert(tail@.take(len as int) =~= path@);
        assert forall|i: int| len <= i < field@.len() implies #[trigger] tail@[i] == 0 by {
            assert(tail@[i] == field@[i]);
        }
        assert forall|i: int| 0 <= i < len implies #[trigger] tail@[i] != 0 by {
            assert(tail@[i] == path@[i]);
        }
        assert(uncompressed::accepts(tail@, expected, header, len));
        assert(got == Some(len));
        assert(cursor@ =~= following@);
    }
    (cursor, got.unwrap())
}

proof fn strip(input: Seq<u8>, previous: Seq<u8>, path: Seq<u8>, following: Seq<u8>, n: int)
    requires previous.len() <= usize::MAX, clean(path), compress::shared(previous, path, false, n),
        input == (varint::encoded(previous.len()-n, 0) + path.skip(n)).push(0) + following,
    ensures ({
        let (removed, tail) = varint::parse(input, 0);
        &&& removed == Some((previous.len()-n) as usize)
        &&& compressed::zero(tail) == Some((path.len()-n) as usize)
        &&& tail.take(path.len()-n) == path.skip(n)
        &&& tail.skip(path.len()-n+1) == following
        &&& previous.take(n) + path.skip(n) == path
    }),
{
    let suffix = path.skip(n);
    let rest = suffix.push(0) + following;
    assert(input =~= varint::encoded(previous.len()-n, 0) + rest);
    varint_inverse::inverse(previous.len()-n, 0, rest);
    assert forall|i: int| 0 <= i < suffix.len() implies #[trigger] rest[i] != 0 by {
        assert(rest[i] == path[n+i]);
    }
    assert(rest[suffix.len() as int] == 0);
    compressed::unique(rest, Some(suffix.len() as usize));
    assert(rest.take(suffix.len() as int) =~= suffix);
    assert(rest.skip(suffix.len() as int + 1) =~= following);
    assert(previous.take(n) + suffix =~= path);
}

pub(super) fn v4<'a>(tail: &'a [u8], previous: usize, expected: usize, prior: Ghost<&[u8]>,
    field: Ghost<Seq<u8>>, path: Ghost<Seq<u8>>, following: Ghost<Seq<u8>>) -> (r: (&'a [u8], usize))
    requires tail@ == field@ + following@, previous == prior@.len() <= usize::MAX / 2,
        row::name(field@, 0, path@, Some((prior@, false))), clean(path@),
        expected == if path@.len() < 4095 { path@.len() } else { 4095nat },
    ensures r.0@ == following@, r.1 == path@.len(),
{
    let mut cursor = tail;
    let result = compressed::read(&mut cursor, previous, previous, usize::MAX, expected, zero);
    proof {
        let n = choose|n: int| #[trigger] compress::shared(prior@@, path@, false, n) &&
            field@ == (varint::encoded(previous - n, 0) + path@.skip(n)).push(0);
        strip(tail@, prior@@, path@, following@, n);
        let suffix = path@.skip(n);
        assert(result is Ok);
        let p = result->Ok_0;
        assert(p.prefix.start == 0 && p.prefix.end == n);
        assert(p.suffix@ =~= suffix);
        assert(prior@@.take(n) + p.suffix@ =~= path@);
    }
    (cursor, result.ok().unwrap().len)
}

// Checked witness for the native prefix copy in Layout::read.
fn append(out: &mut Vec<u8>, r: Range<usize>)
    requires r.start <= r.end <= old(out)@.len(), old(out)@.len() + r.end - r.start <= usize::MAX,
    ensures final(out)@ == old(out)@ + old(out)@.subrange(r.start as int, r.end as int),
{
    let ghost v = *old(out);
    let mut i = r.start;
    while i < r.end
        invariant r.start <= i <= r.end <= v@.len(), v@.len() + r.end - r.start <= usize::MAX,
            out@ == v@ + v@.subrange(r.start as int, i as int),
        decreases r.end - i,
    {
        let b = out[i];
        assert(b == v@[i as int]);
        out.push(b);
        i += 1;
        assert(out@ =~= v@ + v@.subrange(r.start as int, i as int));
    }
}

pub(super) fn store<'a>(tail: &'a [u8], names: &mut Vec<u8>, previous: usize, limit: usize, expected: usize,
    prior: Ghost<&[u8]>, field: Ghost<Seq<u8>>, path: Ghost<Seq<u8>>, following: Ghost<Seq<u8>>)
    -> (r: (&'a [u8], Result<(usize, usize), name::Failure>))
    requires tail@ == field@ + following@, previous == prior@.len() <= old(names)@.len() <= limit,
        old(names)@.skip(old(names)@.len() - previous) == prior@@,
        row::name(field@, 0, path@, Some((prior@, false))), clean(path@),
        expected == if path@.len() < 4095 { path@.len() } else { 4095nat },
    ensures r.0@ == following@,
        if old(names)@.len() + path@.len() <= limit {
            r.1 == Ok((old(names)@.len() as usize, path@.len() as usize)) && final(names)@ == old(names)@ + path@
        } else {
            r.1 == Err(name::Failure::Limit) && final(names)@ == old(names)@
        },
{
    let mut cursor = tail;
    let result = arena::expand(&mut cursor, names, previous, limit, expected, zero, append);
    proof {
        let n = choose|n: int| #[trigger] compress::shared(prior@@, path@, false, n) &&
            field@ == (varint::encoded(previous - n, 0) + path@.skip(n)).push(0);
        strip(tail@, prior@@, path@, following@, n);
        if result is Ok {
            let at = old(names)@.len() - previous;
            assert(old(names)@.subrange(at, at+n) =~= prior@@.take(n));
            assert(names@ =~= old(names)@ + path@);
        }
    }
    (cursor, result)
}
}
